use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result};
use gents_protocol::schemas::{BuiltInPolicy, HomePolicyIds};
use gents_store::config_client::ConfigAccess;
use gents_store::identity::{ApplicationPolicy, PolicyIdError, PolicyRefusal};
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
    RefuseBuiltIn,
    RefuseConcrete,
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
        PolicyBindingKind::ConcreteRef => PolicyBindingOutcome::RefuseConcrete,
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
        "pack {pack} binds collection {collection:?} to concrete policy ID {reference:?}; \
         pack collections may only bind to `$<policy_name>` policies declared in \
         manifest.policies. Nothing was published"
    )]
    ConcretePolicyRef {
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
    #[error(
        "pack {pack} policy {name:?} failed deterministic ID derivation: {source}. \
         Nothing was published"
    )]
    DeterministicId {
        pack: String,
        name: String,
        #[source]
        source: PolicyIdError,
    },
    #[error(
        "pack {pack} policy {name:?} registered with ID {actual:?}, which does not match \
         predicted deterministic ID {expected:?}. Nothing was published"
    )]
    RegisteredIdMismatch {
        pack: String,
        name: String,
        expected: String,
        actual: String,
    },
}

/// Whether `reference` names a built-in runtime policy placeholder (`$household`,
/// `$mailbox`, `$client_journal`, `$tool_file_change`) or any pinned built-in
/// runtime policy ID (hex compared case-insensitively).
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
            if trimmed.eq_ignore_ascii_case(ids.id(policy)) {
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
    pub expected_id: String,
    pub resources: BTreeSet<String>,
}

/// Parsed and validated schema SDL after resolving declared pack policy placeholders.
#[derive(Debug)]
pub struct ValidatedPackSdl {
    pub sdl: String,
    pub parsed: Vec<schema::CollectionVersion>,
    pub referenced_policies: BTreeSet<String>,
}

/// Validated set of application policies declared by one pack.
#[derive(Debug, Clone, Default)]
pub struct DeclaredPackPolicies {
    by_name: BTreeMap<String, DeclaredPackPolicy>,
}

impl DeclaredPackPolicies {
    /// Parses and validates every policy file declared by a pack and derives
    /// its deterministic policy ID for `access`'s home ACP provider before any
    /// registration or schema publication happens.
    pub async fn parse_for_access(
        access: &ConfigAccess,
        owner: Option<&str>,
        pack: &str,
        policy_files: &[(String, String)],
    ) -> Result<Self> {
        if policy_files.is_empty() {
            return Ok(Self::default());
        }
        let provider = access.home_provider().await?;
        let creator = access.policy_creator_did(owner);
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
            let expected_id = policy
                .deterministic_policy_id_for(provider, creator.as_deref())
                .map_err(|source| CollectionPolicyError::DeterministicId {
                    pack: pack.to_owned(),
                    name: policy.name.clone(),
                    source,
                })?;
            let resources = policy
                .resources
                .iter()
                .map(|resource| resource.name.clone())
                .collect();
            let entry = DeclaredPackPolicy {
                name: policy.name.clone(),
                yaml: policy.yaml(),
                expected_id,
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
                PolicyBindingOutcome::AdmitUnbound => {}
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
                PolicyBindingOutcome::RefuseConcrete => {
                    return Err(CollectionPolicyError::ConcretePolicyRef {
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
    /// directives using each policy's deterministic predicted ID for the target home.
    pub fn render_sdl(&self, sdl: &str) -> String {
        if self.by_name.is_empty() {
            return sdl.to_owned();
        }
        let replacements: BTreeMap<&str, &str> = self
            .by_name
            .iter()
            .map(|(name, policy)| (name.as_str(), policy.expected_id.as_str()))
            .collect();
        replace_policy_placeholders(sdl, &replacements)
    }

    /// Parses `raw_sdl`, validates every `@policy(...)` directive against this
    /// set of declared policies, renders `$<policy_name>` placeholders into
    /// their deterministic policy IDs for the target home, and returns the
    /// rendered SDL, parsed collections, and referenced policy names.
    pub fn validate_and_render_parsed(
        &self,
        label: &str,
        raw_sdl: &str,
    ) -> Result<ValidatedPackSdl> {
        let raw_parsed =
            query::parse_sdl(raw_sdl).with_context(|| format!("parsing schema SDL {label:?}"))?;
        let referenced_policies = self.validate_collections(label, &raw_parsed)?;
        if self.is_empty() {
            return Ok(ValidatedPackSdl {
                sdl: raw_sdl.to_owned(),
                parsed: raw_parsed,
                referenced_policies,
            });
        }
        let sdl = self.render_sdl(raw_sdl);
        let parsed = query::parse_sdl(&sdl)
            .with_context(|| format!("parsing rendered schema SDL {label:?}"))?;
        Ok(ValidatedPackSdl {
            sdl,
            parsed,
            referenced_policies,
        })
    }

    /// Parses `raw_sdl`, validates every `@policy(...)` directive against this
    /// set of declared policies, and renders `$<policy_name>` placeholders into
    /// their deterministic policy IDs for the target home.
    pub fn validate_and_render_sdl(&self, label: &str, raw_sdl: &str) -> Result<String> {
        self.validate_and_render_parsed(label, raw_sdl)
            .map(|validated| validated.sdl)
    }

    /// Registers every policy in `referenced` (or all declared policies if `None`)
    /// through `ConfigAccess::ensure_document_policy` and verifies each returned ID
    /// matches its deterministic predicted ID, returning the registered `name -> id`
    /// mapping.
    pub async fn register(
        &self,
        access: &ConfigAccess,
        pack: &str,
        referenced: Option<&BTreeSet<String>>,
    ) -> Result<BTreeMap<String, String>> {
        let mut registered_policies = BTreeMap::new();
        for (name, policy) in &self.by_name {
            if referenced.is_some_and(|set| !set.contains(name)) {
                continue;
            }
            let registered = access
                .ensure_document_policy(&policy.yaml)
                .await
                .with_context(|| format!("registering pack document policy {name:?}"))?;
            if !registered.eq_ignore_ascii_case(&policy.expected_id) {
                return Err(CollectionPolicyError::RegisteredIdMismatch {
                    pack: pack.to_owned(),
                    name: name.clone(),
                    expected: policy.expected_id.clone(),
                    actual: registered,
                }
                .into());
            }
            registered_policies.insert(name.clone(), registered);
        }
        Ok(registered_policies)
    }
}

/// Replaces `id: "$<name>"` arguments inside actual GraphQL `@policy(...)` directives
/// while skipping comments (`# ...`), single-line string literals (`"..."`), and block
/// string literals (`"""..."""`).
fn replace_policy_placeholders(sdl: &str, replacements: &BTreeMap<&str, &str>) -> String {
    let bytes = sdl.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0;

    while i < len {
        match bytes[i] {
            b'#' => {
                let start = i;
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
                out.push_str(&sdl[start..i]);
            }
            b'"' => {
                let end = scan_graphql_string(bytes, i);
                out.push_str(&sdl[i..end]);
                i = end;
            }
            b'@' if sdl[i..].starts_with("@policy")
                && !bytes
                    .get(i + 7)
                    .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_') =>
            {
                let start = i;
                let mut j = skip_graphql_trivia(bytes, i + 7);
                if bytes.get(j) != Some(&b'(') {
                    out.push_str(&sdl[start..j]);
                    i = j;
                    continue;
                }
                j += 1;
                out.push_str(&sdl[start..j]);
                i = rewrite_policy_directive_args(sdl, j, replacements, &mut out);
            }
            _ => {
                let ch = sdl[i..].chars().next().expect("valid UTF-8 char boundary");
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    out
}

fn rewrite_policy_directive_args(
    sdl: &str,
    mut i: usize,
    replacements: &BTreeMap<&str, &str>,
    out: &mut String,
) -> usize {
    let bytes = sdl.as_bytes();
    let len = bytes.len();
    let mut depth = 1usize;

    while i < len && depth > 0 {
        match bytes[i] {
            b'#' => {
                let start = i;
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
                out.push_str(&sdl[start..i]);
            }
            b'"' => {
                let end = scan_graphql_string(bytes, i);
                out.push_str(&sdl[i..end]);
                i = end;
            }
            b'(' => {
                depth += 1;
                out.push('(');
                i += 1;
            }
            b')' => {
                depth -= 1;
                out.push(')');
                i += 1;
            }
            b'i' if depth == 1
                && sdl[i..].starts_with("id")
                && !bytes
                    .get(i + 2)
                    .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
                && !i
                    .checked_sub(1)
                    .and_then(|prev| bytes.get(prev))
                    .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_') =>
            {
                let after_ident = skip_graphql_trivia(bytes, i + 2);
                if bytes.get(after_ident) == Some(&b':') {
                    let value_start = skip_graphql_trivia(bytes, after_ident + 1);
                    if bytes.get(value_start) == Some(&b'"')
                        && !sdl[value_start..].starts_with("\"\"\"")
                    {
                        let value_end = scan_graphql_string(bytes, value_start);
                        let inner = &sdl[value_start + 1..value_end - 1];
                        if let Some(target_id) = inner
                            .strip_prefix('$')
                            .and_then(|name| replacements.get(name))
                        {
                            out.push_str(&sdl[i..value_start]);
                            out.push('"');
                            out.push_str(target_id);
                            out.push('"');
                            i = value_end;
                            continue;
                        }
                    }
                }
                out.push('i');
                i += 1;
            }
            _ => {
                let ch = sdl[i..].chars().next().expect("valid UTF-8 char boundary");
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    i
}

fn skip_graphql_trivia(bytes: &[u8], mut i: usize) -> usize {
    let len = bytes.len();
    while i < len {
        match bytes[i] {
            b' ' | b'\t' | b'\r' | b'\n' | b',' => i += 1,
            b'#' => {
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            _ => break,
        }
    }
    i
}

fn scan_graphql_string(bytes: &[u8], start: usize) -> usize {
    let len = bytes.len();
    if start + 2 < len && &bytes[start..start + 3] == b"\"\"\"" {
        let mut i = start + 3;
        while i + 2 < len {
            if bytes[i] == b'\\' && i + 3 < len && &bytes[i + 1..i + 4] == b"\"\"\"" {
                i += 4;
                continue;
            }
            if &bytes[i..i + 3] == b"\"\"\"" {
                return i + 3;
            }
            i += 1;
        }
        return len;
    }
    let mut i = start + 1;
    while i < len {
        match bytes[i] {
            b'\\' => i = (i + 2).min(len),
            b'"' => return i + 1,
            _ => i += 1,
        }
    }
    len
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
        let sdl = r#"# comment @policy(id: "$PackNotes", resource: "notes")
"""block doc @policy(id: "$PackNotes", resource: "notes")"""
type PackNote @policy(id: "$PackNotes", resource: "$PackNotes") {
  label: String @default(value: "@policy(id: \"$PackNotes\")")
  other: String @default(value: "$PackNotes")
}"#;
        let replacements = BTreeMap::from([("PackNotes", "abc123")]);
        let rendered = replace_policy_placeholders(sdl, &replacements);
        assert!(rendered.contains(r#"# comment @policy(id: "$PackNotes", resource: "notes")"#));
        assert!(
            rendered.contains(r#""""block doc @policy(id: "$PackNotes", resource: "notes")""""#)
        );
        assert!(rendered.contains(r#"@policy(id: "abc123", resource: "$PackNotes")"#));
        assert!(rendered.contains(r#"@default(value: "@policy(id: \"$PackNotes\")")"#));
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
                &HomePolicyIds::node_store().id(policy).to_ascii_uppercase()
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

    #[test]
    fn validate_and_render_sdl_resolves_declared_policy_and_rejects_undeclared() {
        let policies = DeclaredPackPolicies {
            by_name: BTreeMap::from([(
                "PackNotes".to_owned(),
                DeclaredPackPolicy {
                    name: "PackNotes".to_owned(),
                    yaml: String::new(),
                    expected_id: "deadbeef0123".to_owned(),
                    resources: BTreeSet::from(["notes".to_owned()]),
                },
            )]),
        };
        let valid_sdl =
            r#"type PackNote @policy(id: "$PackNotes", resource: "notes") { body: String }"#;
        let rendered = policies
            .validate_and_render_sdl("notes.graphql", valid_sdl)
            .unwrap();
        assert!(rendered.contains(r#"@policy(id: "deadbeef0123", resource: "notes")"#));

        let undeclared_sdl =
            r#"type PackNote @policy(id: "$Missing", resource: "notes") { body: String }"#;
        let err = policies
            .validate_and_render_sdl("notes.graphql", undeclared_sdl)
            .unwrap_err();
        assert!(err.to_string().contains("undeclared policy"), "{err:#}");
    }
}
