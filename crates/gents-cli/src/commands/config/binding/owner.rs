use std::collections::BTreeSet;

use anyhow::{Context, Result};
use gents_documents::{CallbackHandler, NodeExportConfig};
use gents_store::collection::Collection;
use gents_store::identity::{derive_agent_identity, NodeIdentity};
use rapidhash::RapidHashMap;
use serde_json::Value;

fn document_roots() -> impl Iterator<Item = &'static str> {
    Collection::ALL
        .into_iter()
        .filter_map(|collection| collection.dir_name())
}

pub(super) fn manifest_node_dids(config: &NodeExportConfig) -> Result<BTreeSet<String>> {
    let value = serde_json::to_value(config)?;
    let mut owners = BTreeSet::from([config.node.node_did.clone()]);
    if let Some(selection) = &config.default_agent_selection {
        owners.insert(selection.node_did.clone());
    }
    for root in document_roots() {
        for row in value[root].as_array().into_iter().flatten() {
            owners.insert(
                row["node_did"]
                    .as_str()
                    .context("config owner missing")?
                    .to_owned(),
            );
        }
    }
    owners.retain(|owner| !owner.trim().is_empty());
    Ok(owners)
}

pub(super) fn enforce_manifest_rebind_safety(
    manifest: &NodeExportConfig,
    target_did: &str,
    force_rebind_concrete_did: bool,
) -> Result<()> {
    let concrete_mismatches = manifest_node_dids(manifest)?
        .into_iter()
        .filter(|did| did != target_did)
        .collect::<Vec<_>>();
    if !concrete_mismatches.is_empty() && !force_rebind_concrete_did {
        anyhow::bail!(
            "manifest contains concrete node DID(s) that do not match resolved runtime DID {target_did}: {}; pass --force-rebind-concrete-did to rebind them",
            concrete_mismatches.join(", ")
        );
    }
    Ok(())
}

/// Rebind authored document owners, preserving explicit foreign destinations and
/// all nested host data. This is an operator-requested config rewrite, not a
/// recursive replacement of DIDs or a change to permissions.
pub(super) fn rebind_manifest_node_did(config: &mut NodeExportConfig, target: &str) -> Result<()> {
    anyhow::ensure!(!target.trim().is_empty(), "target owner must not be blank");
    let source_owners = manifest_node_dids(config)?;
    let mut value = serde_json::to_value(&*config)?;
    value["node"]["node_did"] = Value::String(target.to_owned());
    if let Some(selection) = value
        .get_mut("default_agent_selection")
        .filter(|v| v.is_object())
    {
        selection["node_did"] = Value::String(target.to_owned());
    }
    for root in document_roots() {
        for row in value[root].as_array_mut().into_iter().flatten() {
            row["node_did"] = Value::String(target.to_owned());
        }
    }
    let mut rebound: NodeExportConfig = serde_json::from_value(value)?;
    for entry in &mut rebound.agent_targets {
        if source_owners.contains(&entry.target_node_did) {
            entry.target_node_did = target.to_owned();
        }
    }
    *config = rebound;
    Ok(())
}

/// Re-derive locally owned Agent DIDs for `runtime` when a manifest is rebound
/// to a different home key, rewriting every local Agent DID reference while
/// leaving foreign `AgentTarget` entries untouched.
pub(super) fn rebind_manifest_agent_dids(
    config: &mut NodeExportConfig,
    runtime: &dyn NodeIdentity,
) -> Result<()> {
    let target_node_did = runtime.did();
    let mut mapping: RapidHashMap<String, String> = RapidHashMap::default();
    for agent in &mut config.agents {
        if agent.node_did != target_node_did {
            continue;
        }
        let valid_nonce = agent.creation_nonce.len() == 64
            && agent
                .creation_nonce
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
        if !valid_nonce {
            continue;
        }
        let derived = derive_agent_identity(runtime, &agent.creation_nonce)?;
        let derived_did = derived.did().to_owned();
        if derived_did != agent.agent_did {
            mapping.insert(agent.agent_did.clone(), derived_did.clone());
            agent.agent_did = derived_did;
        }
    }
    if mapping.is_empty() {
        return Ok(());
    }
    let remap = |value: &mut String| {
        if let Some(replacement) = mapping.get(value.as_str()) {
            *value = replacement.clone();
        }
    };
    if let Some(selection) = &mut config.default_agent_selection {
        if let Some(default_did) = &mut selection.default_agent_did {
            remap(default_did);
        }
    }
    for target in &mut config.agent_targets {
        if target.target_node_did == target_node_did {
            remap(&mut target.agent_did);
        }
    }
    for binding in &mut config.projection_acp_bindings {
        if let Some(agent_did) = &mut binding.agent_did {
            remap(agent_did);
        }
    }
    for task in &mut config.tasks {
        remap(&mut task.agent_did);
        for reader in &mut task.outcome_readers {
            remap(&mut reader.agent_did);
        }
    }
    for placement in &mut config.repository_placements {
        for reader in &mut placement.readers {
            remap(&mut reader.agent_did);
        }
    }
    for callback in &mut config.callbacks {
        let workspace_agents = match &mut callback.handler {
            CallbackHandler::BuiltIn {
                workspace_agents, ..
            }
            | CallbackHandler::Module {
                workspace_agents, ..
            } => workspace_agents.as_mut(),
            CallbackHandler::Plugin { .. } => None,
        };
        if let Some(selection) = workspace_agents {
            remap(&mut selection.writer_agent_did);
            remap(&mut selection.integrator_agent_did);
            for reader in &mut selection.readers {
                remap(&mut reader.agent_did);
            }
        }
    }
    for binding in &mut config.callback_bindings {
        remap(&mut binding.agent_did);
    }
    for profile in &mut config.voice_profiles {
        if let Some(agent_did) = &mut profile.agent_did {
            remap(agent_did);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rebind_canonical_owners_preserves_foreign_destinations_literals_and_order() {
        let mut config: NodeExportConfig = serde_json::from_value(json!({
            "node": {"node_did": "did:test:source"},
            "contexts": [{"context_id": "ctx", "node_did": "did:test:source",
                "system_prompt": "  did:test:source\n", "skill_ids": ["b", "a"]}],
            "tools": [{"tools_id": "tools", "node_did": "did:test:source"}],
            "agent_targets": [
                {"target_id": "local", "node_did": "did:test:source",
                 "target_node_did": "did:test:source", "agent_did": "b", "name": "local"},
                {"target_id": "remote", "node_did": "did:test:source",
                 "target_node_did": "did:test:remote", "agent_did": "b", "name": "remote"}
            ],
            "inference_profiles": [{"profile_id": "p", "node_did": "did:test:source",
                "backend_id": "backend", "model_name": "model"}]
        }))
        .unwrap();
        assert!(enforce_manifest_rebind_safety(&config, "did:test:target", false).is_err());
        enforce_manifest_rebind_safety(&config, "did:test:target", true).unwrap();
        enforce_manifest_rebind_safety(&config, "did:test:source", false).unwrap();
        rebind_manifest_node_did(&mut config, "did:test:target").unwrap();
        assert_eq!(
            manifest_node_dids(&config).unwrap(),
            BTreeSet::from(["did:test:target".into()])
        );
        assert_eq!(config.agent_targets[0].target_node_did, "did:test:target");
        assert_eq!(config.agent_targets[1].target_node_did, "did:test:remote");
        assert_eq!(
            config.contexts[0].system_prompt.as_deref(),
            Some("  did:test:source\n")
        );
        assert_eq!(config.contexts[0].skill_ids, ["b", "a"]);
        let once = serde_json::to_value(&config).unwrap();
        rebind_manifest_node_did(&mut config, "did:test:target").unwrap();
        assert_eq!(serde_json::to_value(&config).unwrap(), once);
        assert!(rebind_manifest_node_did(&mut config, " ").is_err());
        assert_eq!(serde_json::to_value(&config).unwrap(), once);
    }
}
