use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result};
use gents_protocol::schemas::{BuiltInPolicy, HomePolicyIds};
use gents_store::config_client::ConfigAccess;
use gents_store::identity::{ApplicationPolicy, PolicyRefusal};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Lean `Pack.CollectionPolicy.PolicyBindingKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyBindingKind {
    Unbound,
    BuiltInRef,
    DeclaredRef,
    ConcreteRef,
}

/// Lean `Pack.CollectionPolicy.PolicyBindingOutcome`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyBindingOutcome {
    AdmitUnbound,
    AdmitDeclared,
    AdmitConcrete,
    RefuseBuiltIn,
    RefuseUndeclaredPolicy,
    RefuseInvalidPolicy,
    RefuseUndeclaredResource,
}

/// Lean `Pack.CollectionPolicy.admitCollectionPolicy`.
pub fn admit_collection_policy(
    kind: PolicyBindingKind,
    policy_declared: bool,
    policy_admissible: bool,
    resource_declared: bool,
) -> PolicyBindingOutcome {
    match kind {
        PolicyBindingKind::Unbound => PolicyBindingOutcome::AdmitUnbound,
        PolicyBindingKind::BuiltInRef => PolicyBindingOutcome::RefuseBuiltIn,
        PolicyBindingKind::ConcreteRef => PolicyBindingOutcome::AdmitConcrete,
        PolicyBindingKind::DeclaredRef => {
            if !policy_declared {
                PolicyBindingOutcome::RefuseUndeclaredPolicy
            } else if !policy_admissible {
                PolicyBindingOutcome::RefuseInvalidPolicy
            } else if !resource_declared {
                PolicyBindingOutcome::RefuseUndeclaredResource
            } else {
                PolicyBindingOutcome::AdmitDeclared
            }
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CollectionPolicyError {
    #[error("pack {pack} policy {path:?} is not valid JSON: {source}. Nothing was published")]
    Parse {
        pack: String,
        path: String,
        #[source]
        source: serde_json::Error,
    },
    #[error("pack {pack} declares policy {name:?} more than once. Nothing was published")]
    DuplicatePolicy { pack: String, name: String },
    #[error("pack {pack} declares invalid policy {name:?}: {source}. Nothing was published")]
    InvalidPolicy {
        pack: String,
        name: String,
        #[source]
        source: PolicyRefusal,
    },
    #[error(
        "pack {pack} binds collection {collection:?} to built-in runtime policy {reference:?}; \
         runtime policies belong exclusively to Gents built-in collections. Declare an application \
         policy in manifest.policies instead. Nothing was published"
    )]
    BuiltInPolicyRef {
        pack: String,
        collection: String,
        reference: String,
    },
    #[error(
        "pack {pack} binds collection {collection:?} to undeclared policy {name:?}; \
         declare it in manifest.policies. Nothing was published"
    )]
    UndeclaredPolicy {
        pack: String,
        collection: String,
        name: String,
    },
    #[error(
        "pack {pack} binds collection {collection:?} to resource {resource:?}, which declared \
         policy {policy:?} does not define. Nothing was published"
    )]
    UndeclaredResource {
        pack: String,
        collection: String,
        policy: String,
        resource: String,
    },
    #[error("pack {pack} policy {name:?} failed deterministic ID derivation: {detail}")]
    DeterministicId {
        pack: String,
        name: String,
        detail: String,
    },
}

/// Whether `reference` names a built-in runtime policy placeholder (`$household`,
/// `$mailbox`, `$client_journal`, `$tool_file_change`) or any pinned built-in
/// runtime policy ID.
pub fn is_built_in_policy_ref(reference: &str) -> bool {
    let trimmed = reference.trim();
    for policy in BuiltInPolicy::ALL {
        if trimmed == policy.placeholder() {
            return true;
        }
        for ids in [
            HomePolicyIds::node_store(),
            HomePolicyIds::embedded_vera(),
            HomePolicyIds::embedded_vera_transport_v2(),
        ] {
            if trimmed == ids.id(policy) {
                return true;
            }
        }
    }
    false
}

/// One validated application policy declared by a pack.
#[derive(Debug, Clone)]
pub struct DeclaredPackPolicy {
    pub name: String,
    pub yaml: String,
    pub deterministic_id: String,
    pub resources: BTreeSet<String>,
}

/// Validated set of application policies declared by one pack.
#[derive(Debug, Clone, Default)]
pub struct DeclaredPackPolicies {
    by_name: BTreeMap<String, DeclaredPackPolicy>,
}

impl DeclaredPackPolicies {
    /// Parses and validates every policy file declared by a pack before any
    /// registration or schema publication happens.
    pub fn parse(pack: &str, policy_files: &[(String, String)]) -> Result<Self> {
        let mut by_name = BTreeMap::new();
        for (path, raw) in policy_files {
            let policy: ApplicationPolicy =
                serde_json::from_str(raw).map_err(|source| CollectionPolicyError::Parse {
                    pack: pack.to_owned(),
                    path: path.clone(),
                    source,
                })?;
            policy
                .admit()
                .map_err(|source| CollectionPolicyError::InvalidPolicy {
                    pack: pack.to_owned(),
                    name: policy.name.clone(),
                    source,
                })?;
            let deterministic_id = policy.deterministic_policy_id().map_err(|detail| {
                CollectionPolicyError::DeterministicId {
                    pack: pack.to_owned(),
                    name: policy.name.clone(),
                    detail,
                }
            })?;
            let resources = policy
                .resources
                .iter()
                .map(|resource| resource.name.clone())
                .collect();
            let entry = DeclaredPackPolicy {
                name: policy.name.clone(),
                yaml: policy.yaml(),
                deterministic_id,
                resources,
            };
            if by_name.insert(entry.name.clone(), entry).is_some() {
                return Err(CollectionPolicyError::DuplicatePolicy {
                    pack: pack.to_owned(),
                    name: policy.name,
                }
                .into());
            }
        }
        Ok(Self { by_name })
    }

    pub fn is_empty(&self) -> bool {
        self.by_name.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &DeclaredPackPolicy> {
        self.by_name.values()
    }

    pub fn get(&self, name: &str) -> Option<&DeclaredPackPolicy> {
        self.by_name.get(name)
    }

    /// Validates `@policy(...)` directives on every collection in `parsed`
    /// according to Lean `Pack.CollectionPolicy.admitCollectionPolicy`, and
    /// returns the names of declared pack policies referenced by `parsed`.
    pub fn validate_collections(
        &self,
        pack: &str,
        parsed: &[schema::CollectionVersion],
    ) -> Result<BTreeSet<String>> {
        let mut referenced = BTreeSet::new();
        for collection in parsed {
            let value = serde_json::to_value(collection)?;
            let Some(policy) = value.get("Policy").filter(|policy| !policy.is_null()) else {
                let outcome =
                    admit_collection_policy(PolicyBindingKind::Unbound, false, false, false);
                debug_assert_eq!(outcome, PolicyBindingOutcome::AdmitUnbound);
                continue;
            };
            let id = policy
                .get("ID")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim();
            let resource = policy
                .get("ResourceName")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim();

            let (kind, declared_name) = if is_built_in_policy_ref(id) {
                (PolicyBindingKind::BuiltInRef, None)
            } else if let Some(name) = id.strip_prefix('$') {
                (PolicyBindingKind::DeclaredRef, Some(name))
            } else {
                (PolicyBindingKind::ConcreteRef, None)
            };

            let declared_policy = declared_name.and_then(|name| self.by_name.get(name));
            let policy_declared = declared_policy.is_some();
            // Every policy stored in `self.by_name` already passed `ApplicationPolicy::admit()`.
            let policy_admissible = policy_declared;
            let resource_declared =
                declared_policy.is_some_and(|declared| declared.resources.contains(resource));

            match admit_collection_policy(
                kind,
                policy_declared,
                policy_admissible,
                resource_declared,
            ) {
                PolicyBindingOutcome::AdmitUnbound | PolicyBindingOutcome::AdmitConcrete => {}
                PolicyBindingOutcome::AdmitDeclared => {
                    if let Some(name) = declared_name {
                        referenced.insert(name.to_owned());
                    }
                }
                PolicyBindingOutcome::RefuseBuiltIn => {
                    return Err(CollectionPolicyError::BuiltInPolicyRef {
                        pack: pack.to_owned(),
                        collection: collection.name.clone(),
                        reference: id.to_owned(),
                    }
                    .into());
                }
                PolicyBindingOutcome::RefuseUndeclaredPolicy => {
                    return Err(CollectionPolicyError::UndeclaredPolicy {
                        pack: pack.to_owned(),
                        collection: collection.name.clone(),
                        name: declared_name.unwrap_or(id).to_owned(),
                    }
                    .into());
                }
                PolicyBindingOutcome::RefuseInvalidPolicy => {
                    return Err(anyhow::anyhow!(
                        "pack {pack} collection {:?} references an invalid policy",
                        collection.name
                    ));
                }
                PolicyBindingOutcome::RefuseUndeclaredResource => {
                    return Err(CollectionPolicyError::UndeclaredResource {
                        pack: pack.to_owned(),
                        collection: collection.name.clone(),
                        policy: declared_name.unwrap_or(id).to_owned(),
                        resource: resource.to_owned(),
                    }
                    .into());
                }
            }
        }
        Ok(referenced)
    }

    /// Renders `$<policy_name>` placeholders inside `@policy(id: "$<policy_name>", ...)`
    /// using the supplied `policy_ids` map (or deterministic counter-0 IDs when `policy_ids`
    /// is `None`).
    pub fn render_sdl(&self, sdl: &str, policy_ids: Option<&BTreeMap<String, String>>) -> String {
        let mut rendered = sdl.to_owned();
        for (name, policy) in &self.by_name {
            let target_id = policy_ids
                .and_then(|ids| ids.get(name))
                .map(String::as_str)
                .unwrap_or(policy.deterministic_id.as_str());
            rendered = replace_policy_placeholder(&rendered, name, target_id);
        }
        rendered
    }

    /// Registers every policy in `referenced` (or all declared policies if `None`)
    /// through `ConfigAccess::ensure_document_policy` and returns the resolved
    /// `name -> policy_id` map.
    pub async fn register(
        &self,
        access: &ConfigAccess,
        referenced: Option<&BTreeSet<String>>,
    ) -> Result<BTreeMap<String, String>> {
        let mut ids = BTreeMap::new();
        for (name, policy) in &self.by_name {
            if referenced.is_some_and(|set| !set.contains(name)) {
                continue;
            }
            let id = access
                .ensure_document_policy(&policy.yaml)
                .await
                .with_context(|| format!("registering pack document policy {name:?}"))?;
            ids.insert(name.clone(), id);
        }
        Ok(ids)
    }
}

/// Replaces `id: "$<name>"` (and `id:"$<name>"`) inside `@policy(...)` directives
/// without rewriting unrelated string literals.
fn replace_policy_placeholder(sdl: &str, name: &str, id: &str) -> String {
    let placeholder = format!("\"${name}\"");
    let replacement = format!("\"{id}\"");
    let mut out = String::with_capacity(sdl.len());
    let mut cursor = 0;
    while let Some(offset) = sdl[cursor..].find("@policy(") {
        let start = cursor + offset;
        out.push_str(&sdl[cursor..start]);
        let Some(close) = sdl[start..].find(')') else {
            out.push_str(&sdl[start..]);
            return out;
        };
        let end = start + close + 1;
        let directive = &sdl[start..end];
        out.push_str(&directive.replace(&placeholder, &replacement));
        cursor = end;
    }
    out.push_str(&sdl[cursor..]);
    out
}

/// One policy scheduled for registration before schema publication.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedPolicyRegistration {
    pub coordinate: String,
    pub name: String,
    pub yaml: String,
    pub expected_id: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collection_policy_admission_matches_lean_model() {
        gents_lean_vocab::families::pack_collection_policy_admit_collection_policy::replay(|i| {
            admit_collection_policy(
                i.kind,
                i.policy_declared,
                i.policy_admissible,
                i.resource_declared,
            )
        });
    }

    #[test]
    fn placeholder_replacement_stays_inside_policy_directive() {
        let sdl = r#"type PackNote @policy(id: "$PackNotes", resource: "notes") {
  label: String @default(value: "$PackNotes")
}"#;
        let rendered = replace_policy_placeholder(sdl, "PackNotes", "abc123");
        assert!(rendered.contains(r#"@policy(id: "abc123", resource: "notes")"#));
        assert!(rendered.contains(r#"@default(value: "$PackNotes")"#));
    }

    #[test]
    fn built_in_runtime_policy_references_are_detected() {
        for policy in BuiltInPolicy::ALL {
            assert!(is_built_in_policy_ref(policy.placeholder()));
            assert!(is_built_in_policy_ref(
                HomePolicyIds::node_store().id(policy)
            ));
            assert!(is_built_in_policy_ref(
                HomePolicyIds::embedded_vera().id(policy)
            ));
            assert!(is_built_in_policy_ref(
                HomePolicyIds::embedded_vera_transport_v2().id(policy)
            ));
        }
        assert!(!is_built_in_policy_ref("$PackNotes"));
        assert!(!is_built_in_policy_ref("deadbeef"));
    }
}
