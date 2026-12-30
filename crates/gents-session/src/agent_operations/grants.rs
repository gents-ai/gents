use std::collections::BTreeSet;

use anyhow::{Context, Result};
use serde_json::{Map, Value};

use super::documents::read_owned_doc;
use gents_documents::patch::SelfConfigTarget;
use gents_documents::{DatastoreTools, IntegrationTools, SelfConfigTools};
use gents_store::config_client::ConfigApplyTxn;

/// Operator-managed grants carried by a Tools document (Lean
/// `SelfConfig.Grants`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OperatorGrants {
    /// `self_config.enable_pack_install`.
    pub pack_install: bool,
    /// The `policy` self-config category.
    pub policy: bool,
    /// `self_config.enable_pack_authority`.
    pub pack_authority: bool,
    /// `datastore.write_collections` held by this actor (node-owned ceiling).
    pub write_collections: BTreeSet<String>,
    /// True for node Users/operators who may grant any `write_collections`.
    pub all_write_collections: bool,
}

impl OperatorGrants {
    pub fn from_tools_json(tools: &Map<String, Value>) -> Result<Self> {
        let config = match tools.get("self_config") {
            None | Some(Value::Null) => SelfConfigTools::default(),
            Some(group) => serde_json::from_value::<SelfConfigTools>(group.clone())
                .context("Tools.self_config does not decode; its operator grants cannot be read")?,
        };
        let integrations = match tools.get("integrations") {
            None | Some(Value::Null) => IntegrationTools::default(),
            Some(group) => serde_json::from_value::<IntegrationTools>(group.clone()).context(
                "Tools.integrations does not decode; its operator grants cannot be read",
            )?,
        };
        let mut plugin_jobs = BTreeSet::new();
        for plugin in integrations.plugins.into_iter().flatten() {
            if plugin.job.is_none() {
                continue;
            }
            anyhow::ensure!(
                plugin_jobs.insert(plugin.plugin.clone()),
                "Tools.integrations.plugins names {:?} twice; its job grant cannot be read",
                plugin.plugin
            );
        }
        let datastore = match tools.get("datastore") {
            None | Some(Value::Null) => DatastoreTools::default(),
            Some(group) => serde_json::from_value::<DatastoreTools>(group.clone())
                .context("Tools.datastore does not decode; its write grants cannot be read")?,
        };
        let write_collections = datastore
            .write_collections
            .into_iter()
            .flatten()
            .collect::<BTreeSet<_>>();
        Ok(Self {
            pack_install: config.enable_pack_install.unwrap_or(false),
            policy: config
                .self_config_categories
                .iter()
                .flatten()
                .any(|category| category == "policy"),
            pack_authority: config.enable_pack_authority.unwrap_or(false),
            write_collections,
            all_write_collections: false,
        })
    }

    /// The operator grants this candidate carries that neither the stored Tools
    /// nor the holder has. Each grant is bounded on its own.
    pub fn unheld_by(&self, stored: &Self, held: &Self) -> Vec<&'static str> {
        let mut unheld = Vec::new();
        if self.pack_install && !stored.pack_install && !held.pack_install {
            unheld.push("enable_pack_install");
        }
        if self.policy && !stored.policy && !held.policy {
            unheld.push("the policy category");
        }
        if self.pack_authority && !stored.pack_authority && !held.pack_authority {
            unheld.push("enable_pack_authority");
        }
        if !held.all_write_collections
            && self.write_collections.iter().any(|col| {
                !stored.write_collections.contains(col) && !held.write_collections.contains(col)
            })
        {
            unheld.push("datastore.write_collections");
        }
        unheld
    }

    /// Lean `Grants.boundedBy`: every grant is kept from the stored Tools or the holder.
    pub fn bounded_by(&self, stored: &Self, held: &Self) -> bool {
        self.unheld_by(stored, held).is_empty()
    }

    pub fn for_pack_install<'a>(
        &self,
        declared: impl IntoIterator<Item = (&'a str, PackCollectionOwnership)>,
    ) -> Self {
        let mut effective = self.clone();
        if self.pack_authority {
            for (collection, ownership) in declared {
                if pack_authority_write_collection_admitted(self.pack_authority, ownership) {
                    effective.write_collections.insert(collection.to_owned());
                }
            }
        }
        effective
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PackCollectionInputs {
    pub declared_by_this_pack: bool,
    pub published_by_this_pack_in_this_install: bool,
    pub already_live_before_install: bool,
    pub recorded_introduced_by_this_pack: bool,
    pub recorded_declared_by_other_pack: bool,
    pub published_by_other_pack_in_same_graph: bool,
    pub protected_or_managed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PackCollectionOwnership {
    pub pre_existing: bool,
    pub owned_by_this_pack: bool,
    pub owned_by_other_pack: bool,
    pub protected_or_managed: bool,
}

pub fn derive_pack_collection_fact(
    inputs: PackCollectionInputs,
) -> Option<PackCollectionOwnership> {
    if !inputs.declared_by_this_pack {
        return None;
    }
    let pre_existing = inputs.already_live_before_install
        || !inputs.published_by_this_pack_in_this_install
        || inputs.published_by_other_pack_in_same_graph;
    Some(PackCollectionOwnership {
        pre_existing,
        owned_by_this_pack: inputs.recorded_introduced_by_this_pack,
        owned_by_other_pack: inputs.recorded_declared_by_other_pack
            || inputs.published_by_other_pack_in_same_graph,
        protected_or_managed: inputs.protected_or_managed,
    })
}

pub fn pack_authority_write_collection_admitted(
    pack_authority: bool,
    ownership: PackCollectionOwnership,
) -> bool {
    pack_authority
        && !ownership.protected_or_managed
        && !ownership.owned_by_other_pack
        && (!ownership.pre_existing || ownership.owned_by_this_pack)
}

/// Lean `SelfConfig.keepsGrants`; `stored` is `None` when no document is
/// replaced. Unlike [`super::guard_tools_keep_control`] this always runs, from the
/// validate slot.
pub fn guard_tools_keep_grants(
    held: &OperatorGrants,
    stored: Option<&Map<String, Value>>,
    candidate: &Map<String, Value>,
) -> Result<()> {
    let candidate = OperatorGrants::from_tools_json(candidate)?;
    let stored = stored
        .map(OperatorGrants::from_tools_json)
        .transpose()?
        .unwrap_or_default();
    let unheld = candidate.unheld_by(&stored, held);
    if !unheld.is_empty() {
        let datastore_hint = if unheld.contains(&"datastore.write_collections") {
            format!(
                " Or {}.",
                gents_protocol::operations::tools::datastore_tool_surface_write_hint(true)
            )
        } else {
            String::new()
        };
        anyhow::bail!(
            "operator-managed {} cannot be self-granted; this agent does not hold {}. Select Tools without it or ask the operator to grant it.{datastore_hint}",
            unheld.join(", "),
            if unheld.len() == 1 { "it" } else { "them" }
        );
    }
    Ok(())
}

/// Lean `SelfConfig.reselectionKeepsGrants`.
pub fn reselection_keeps_grants(
    held: &OperatorGrants,
    before: Option<&Map<String, Value>>,
    after: Option<&Map<String, Value>>,
) -> Result<()> {
    match after {
        None => Ok(()),
        Some(after) => guard_tools_keep_grants(held, before, after),
    }
}

/// The native side of Lean `SelfConfig.chainKeepsGrants`. An unchanged
/// selection passes without reads (Lean
/// `chain_unchanged_selection_keeps_grants`).
pub async fn guard_reselection_keeps_grants_in_txn(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    held_grants: &OperatorGrants,
    target: SelfConfigTarget,
    stored: Option<&Map<String, Value>>,
    candidate: &Map<String, Value>,
) -> Result<()> {
    let field = match target {
        SelfConfigTarget::AgentContext => "tools_id",
        SelfConfigTarget::Agent => "context_id",
        _ => return Ok(()),
    };
    let selected = |doc: &Map<String, Value>| {
        doc.get(field)
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .map(ToOwned::to_owned)
    };
    let before = stored.and_then(selected);
    let after = selected(candidate);
    if before == after {
        return Ok(());
    }
    let before_tools = selected_tools_in_txn(txn, owner, target, before.as_deref()).await?;
    let after_tools = selected_tools_in_txn(txn, owner, target, after.as_deref()).await?;
    reselection_keeps_grants(held_grants, before_tools.as_ref(), after_tools.as_ref())
        .with_context(|| {
            format!(
                "{field} {:?} selects Tools carrying an operator grant this agent does not hold; select Tools without it or ask the operator to grant it",
                after.as_deref().unwrap_or_default()
            )
        })?;
    if let Some(after_map) = after_tools.as_ref() {
        let is_tenant_scoped = after_map
            .get("tenant_id")
            .and_then(Value::as_str)
            .is_some_and(|tid| !tid.is_empty());
        let caller_is_node_tier = txn
            .caller_may_create_node_tier_config(owner, true)
            .await
            .unwrap_or(false);
        if is_tenant_scoped || !caller_is_node_tier {
            let normalized =
                gents_documents::strip_tenant_metadata(&Value::Object(after_map.clone()));
            let tools: gents_documents::Tools =
                serde_json::from_value(normalized).with_context(|| {
                    format!(
                        "{field} {:?} selects Tools that failed tenant ceiling decode validation",
                        after.as_deref().unwrap_or_default()
                    )
                })?;
            if let Err(violations) =
                crate::surface_root::validate_tools_against_tenant_ceiling(&tools)
            {
                anyhow::bail!(
                    "{field} {:?} selects Tools exceeding the tenant tool ceiling: {}",
                    after.as_deref().unwrap_or_default(),
                    violations.join("; ")
                );
            }
        }
    }
    Ok(())
}

async fn selected_tools_in_txn(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    target: SelfConfigTarget,
    id: Option<&str>,
) -> Result<Option<Map<String, Value>>> {
    let Some(id) = id else {
        return Ok(None);
    };
    match target {
        SelfConfigTarget::AgentContext => tools_by_id_in_txn(txn, owner, id).await,
        _ => context_tools_in_txn(txn, owner, id).await,
    }
}

async fn tools_by_id_in_txn(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    tools_id: &str,
) -> Result<Option<Map<String, Value>>> {
    Ok(
        read_owned_doc(txn, SelfConfigTarget::Tools, owner, tools_id)
            .await?
            .map(|(_, doc)| doc),
    )
}

async fn context_tools_in_txn(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    context_id: &str,
) -> Result<Option<Map<String, Value>>> {
    let Some((_, context)) =
        read_owned_doc(txn, SelfConfigTarget::AgentContext, owner, context_id).await?
    else {
        return Ok(None);
    };
    match context.get("tools_id").and_then(Value::as_str) {
        Some(tools_id) if !tools_id.is_empty() => tools_by_id_in_txn(txn, owner, tools_id).await,
        _ => Ok(None),
    }
}

#[cfg(test)]
mod lean_bound_tests {
    use super::*;

    #[test]
    fn contracts_policy_grant_bound_matches_lean() {
        let grants = |policy: bool| OperatorGrants {
            pack_install: false,
            policy,
            pack_authority: false,
            ..Default::default()
        };
        gents_lean_vocab::families::contracts_policy_grant_bound::replay(|i| {
            grants(i.candidate_policy).bounded_by(&grants(i.stored_policy), &grants(i.held_policy))
        });
    }

    #[test]
    fn contracts_pack_collection_fact_derivation_matches_lean() {
        use gents_lean_vocab::families::contracts_pack_collection_fact_derivation as family;
        family::replay(|i| {
            derive_pack_collection_fact(PackCollectionInputs {
                declared_by_this_pack: i.declared_by_this_pack,
                published_by_this_pack_in_this_install: i.published_by_this_pack_in_this_install,
                already_live_before_install: i.already_live_before_install,
                recorded_introduced_by_this_pack: i.recorded_introduced_by_this_pack,
                recorded_declared_by_other_pack: i.recorded_declared_by_other_pack,
                published_by_other_pack_in_same_graph: i.published_by_other_pack_in_same_graph,
                protected_or_managed: i.protected_or_managed,
            })
            .map(|fact| family::PackCollectionFactWire {
                pre_existing: fact.pre_existing,
                owned_by_this_pack: fact.owned_by_this_pack,
                owned_by_other_pack: fact.owned_by_other_pack,
                protected_or_managed: fact.protected_or_managed,
            })
        });
    }

    #[test]
    fn contracts_pack_authority_write_grant_bound_matches_lean() {
        gents_lean_vocab::families::contracts_pack_authority_write_grant_bound::replay(|i| {
            let collection = "TripPlace";
            let make_grants = |has_write: bool, pack_authority: bool| OperatorGrants {
                pack_authority,
                write_collections: if has_write {
                    BTreeSet::from([collection.to_owned()])
                } else {
                    BTreeSet::new()
                },
                ..Default::default()
            };
            let candidate = make_grants(i.candidate_write, false);
            let stored = make_grants(i.stored_write, false);
            let held = make_grants(i.held_write, i.held_pack_authority);
            let effective = held.for_pack_install(std::iter::once((
                collection,
                PackCollectionOwnership {
                    pre_existing: i.pre_existing,
                    owned_by_this_pack: i.owned_by_this_pack,
                    owned_by_other_pack: i.owned_by_other_pack,
                    protected_or_managed: i.protected_or_managed,
                },
            )));
            candidate.bounded_by(&stored, &effective)
        });
    }

    #[test]
    fn a_non_holder_cannot_select_the_policy_category() {
        let tools = serde_json::json!({"self_config": {
            "enable_self_config": true,
            "self_config_categories": ["agent", "tools", "profile", "policy"],
        }});
        let tools = tools.as_object().unwrap();
        let refused = guard_tools_keep_grants(&OperatorGrants::default(), None, tools)
            .unwrap_err()
            .to_string();
        assert!(refused.contains("the policy category"), "{refused}");
        let holder = OperatorGrants {
            pack_install: false,
            policy: true,
            pack_authority: false,
            ..Default::default()
        };
        guard_tools_keep_grants(&holder, None, tools).unwrap();
    }

    #[test]
    fn a_tools_agent_cannot_self_widen_write_collections_but_can_narrow() {
        let stored = serde_json::json!({"datastore": {"write_collections": ["Note"]}});
        let widened = serde_json::json!({"datastore": {"write_collections": ["Note", "Secret"]}});
        let narrowed = serde_json::json!({"datastore": {"write_collections": []}});

        let refused = guard_tools_keep_grants(
            &OperatorGrants::default(),
            Some(stored.as_object().unwrap()),
            widened.as_object().unwrap(),
        )
        .unwrap_err()
        .to_string();
        assert!(
            refused.contains("datastore.write_collections")
                && refused.contains("DatastoreToolSurface")
                && refused.contains("datastore_tool_surface_ids"),
            "{refused}"
        );

        guard_tools_keep_grants(
            &OperatorGrants::default(),
            Some(stored.as_object().unwrap()),
            narrowed.as_object().unwrap(),
        )
        .unwrap();

        let operator = OperatorGrants {
            all_write_collections: true,
            ..Default::default()
        };
        guard_tools_keep_grants(
            &operator,
            Some(stored.as_object().unwrap()),
            widened.as_object().unwrap(),
        )
        .unwrap();
    }
}
