use std::collections::{BTreeMap, BTreeSet};

use acp::nac::{NodePermission, PermissionVia};
use anyhow::{Context, Result};
use gents_documents::patch::{SelfConfigPatch, SelfConfigTarget};
use gents_documents::views::agents::AgentList;
use gents_documents::views::config::{AgentContextList, NodeList, ToolsList};
use gents_documents::{
    read_desired_state_document_in_txn, read_desired_state_documents_in_txn, strip_tenant_metadata,
    DatastoreToolSurfaceDocument, Tools,
};
use gents_protocol::operations::agent::OwnerToolsRefusal;
use gents_store::collection::Collection;
use gents_store::config_client::{ConfigAccess, ConfigClientError, TransactionFailure};
use serde_json::Value;

pub(super) fn projection_denied(error: &anyhow::Error) -> bool {
    TransactionFailure::config_client_error(error)
        .is_some_and(ConfigClientError::is_source_projection_denied)
}

pub(super) fn failure(refusal: OwnerToolsRefusal, error: anyhow::Error) -> anyhow::Error {
    gents_protocol::operations::agent::OwnerToolsFailure {
        refusal,
        source: gents_protocol::error_chain::PassedThrough::new(error.into_boxed_dyn_error()),
    }
    .into()
}

#[derive(Clone)]
pub(super) struct Candidate {
    agent_did: String,
    tools_id: String,
    tools_value: Option<Value>,
}

struct CandidateFacts {
    agent_did: String,
    tools_id: String,
    permissions: Vec<NodePermission>,
}

fn selected_tools(value: &serde_json::Value) -> Option<String> {
    value
        .as_str()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
}

fn last_patch_value<'a>(
    patch: &'a SelfConfigPatch,
    field: &str,
) -> Option<&'a Option<serde_json::Value>> {
    patch
        .iter()
        .rev()
        .find(|(name, _)| name == field)
        .map(|(_, value)| value)
}

fn apply_patch(mut value: Value, patch: &SelfConfigPatch) -> Option<Value> {
    let object = value.as_object_mut()?;
    for (field, replacement) in patch {
        match replacement {
            Some(value) => {
                object.insert(field.clone(), value.clone());
            }
            None => {
                object.remove(field);
            }
        }
    }
    Some(value)
}

pub(super) async fn agent_save_candidate(
    access: &ConfigAccess,
    node_did: &str,
    agent_did: &str,
    context_id: Option<&str>,
    tools_override: Option<&serde_json::Value>,
) -> Option<Candidate> {
    let context_id = context_id?.trim();
    if context_id.is_empty() {
        return None;
    }
    let tools_id = match tools_override {
        Some(value) => selected_tools(value)?,
        None => access
            .transact_readonly("client.agent.owner_tools.read", |txn| {
                let context_id = context_id.to_owned();
                Box::pin(async move {
                    let context = txn
                        .read_view(&AgentContextList::new(node_did).id(context_id))
                        .await?
                        .into_iter()
                        .next();
                    Ok::<_, anyhow::Error>(context.and_then(|row| row.document.tools_id))
                })
            })
            .await
            .ok()
            .flatten()?,
    };
    Some(Candidate {
        agent_did: agent_did.to_owned(),
        tools_id,
        tools_value: None,
    })
}

pub(super) async fn patch_candidates(
    access: &ConfigAccess,
    node_did: &str,
    patches: &[(SelfConfigTarget, String, SelfConfigPatch)],
) -> Result<Vec<Candidate>> {
    access
        .transact_readonly("client.components.owner_tools.read", |txn| {
            Box::pin(async move {
                let agents = txn.read_view(&AgentList::new(node_did)).await?;
                let contexts = txn.read_view(&AgentContextList::new(node_did)).await?;
                let tools_by_context: BTreeMap<String, Option<String>> = contexts
                    .into_iter()
                    .map(|row| (row.document.context_id, row.document.tools_id))
                    .collect();
                let context_by_agent: BTreeMap<String, Option<String>> = agents
                    .into_iter()
                    .map(|row| (row.agent.agent_did, row.agent.context_id))
                    .collect();
                let mut context_after_patch = context_by_agent.clone();
                let mut tools_after_patch = tools_by_context.clone();
                let mut changed_agents = BTreeSet::new();
                let mut changed_contexts = BTreeSet::new();
                let mut changed_tools = BTreeSet::new();
                let mut tools_overrides = BTreeMap::new();

                for (target, id, patch) in patches {
                    match target {
                        SelfConfigTarget::AgentContext => {
                            changed_contexts.insert(id.clone());
                            if let Some(value) = last_patch_value(patch, "tools_id") {
                                let next = value.as_ref().and_then(selected_tools);
                                tools_after_patch.insert(id.clone(), next);
                            }
                        }
                        SelfConfigTarget::Agent => {
                            changed_agents.insert(id.clone());
                            if let Some(value) = last_patch_value(patch, "context_id") {
                                let next = value.as_ref().and_then(selected_tools);
                                context_after_patch.insert(id.clone(), next);
                            }
                        }
                        SelfConfigTarget::Tools => {
                            let Some(row) = txn
                                .read_view(&ToolsList::new(node_did).id(id))
                                .await?
                                .into_iter()
                                .next()
                            else {
                                continue;
                            };
                            if let Some(value) =
                                apply_patch(serde_json::to_value(row.document)?, patch)
                            {
                                tools_overrides.insert(id.clone(), value);
                                changed_tools.insert(id.clone());
                            }
                        }
                        _ => {}
                    }
                }

                let mut candidates = BTreeMap::new();
                for (agent_did, before_context) in context_by_agent {
                    let after_context = context_after_patch.get(&agent_did).cloned().flatten();
                    let before_tools = before_context
                        .as_deref()
                        .and_then(|context| tools_by_context.get(context))
                        .and_then(Option::as_deref);
                    let after_tools = after_context
                        .as_deref()
                        .and_then(|context| tools_after_patch.get(context))
                        .and_then(Option::as_deref);
                    let affected = changed_agents.contains(&agent_did)
                        || before_context
                            .as_ref()
                            .is_some_and(|context| changed_contexts.contains(context))
                        || after_context
                            .as_ref()
                            .is_some_and(|context| changed_contexts.contains(context))
                        || before_tools.is_some_and(|tools| changed_tools.contains(tools))
                        || after_tools.is_some_and(|tools| changed_tools.contains(tools));
                    if !affected {
                        continue;
                    }
                    let Some(tools_id) = after_tools else {
                        continue;
                    };
                    let tools_id = tools_id.to_owned();
                    let tools_value = tools_overrides.get(&tools_id).cloned();
                    candidates.insert(
                        (agent_did.clone(), tools_id.clone()),
                        Candidate {
                            agent_did,
                            tools_id,
                            tools_value,
                        },
                    );
                }
                Ok(candidates.into_values().collect())
            })
        })
        .await
}

pub(super) async fn refusal_for_error(
    access: &ConfigAccess,
    node_did: &str,
    candidates: &[Candidate],
    error: &anyhow::Error,
) -> Option<OwnerToolsRefusal> {
    if candidates.is_empty() || !projection_denied(error) {
        return None;
    }

    let (owner_did, facts) = match load_facts(access, node_did, candidates).await {
        Ok(facts) => facts,
        Err(error) => {
            tracing::warn!(
                node_did,
                error = %gents_protocol::error_chain::ErrorChain(error.as_ref()),
                "could not explain a source-projection refusal"
            );
            return None;
        }
    };

    let actor = identity::Did::new(access.actor_did()?).ok()?;
    let held = match access.explain_node_subject(&actor).await {
        Ok(held) => held,
        Err(error) => {
            tracing::warn!(node_did, %error, "could not observe the actor's node grants");
            return None;
        }
    };
    if held
        .iter()
        .any(|grant| matches!(grant.via, PermissionVia::Owner | PermissionVia::Admin))
    {
        return None;
    }
    let has_operation =
        |permission: NodePermission| held.iter().any(|grant| grant.permission == permission);
    let can_change_relations = has_operation(NodePermission::NacRelationAdd)
        && has_operation(NodePermission::NacRelationDelete);

    facts.into_iter().find_map(|facts| {
        let missing = facts
            .permissions
            .into_iter()
            .filter(|permission| {
                permission.is_admin_class() || !can_change_relations || !has_operation(*permission)
            })
            .map(|permission| permission.as_str().to_owned())
            .collect::<Vec<_>>();
        (!missing.is_empty()).then(|| {
            OwnerToolsRefusal::new(
                node_did,
                owner_did.clone(),
                facts.agent_did,
                facts.tools_id,
                missing,
            )
        })
    })
}

async fn load_facts(
    access: &ConfigAccess,
    node_did: &str,
    candidates: &[Candidate],
) -> Result<(String, Vec<CandidateFacts>)> {
    access
        .transact_readonly("client.owner_tools.read", |txn| {
            Box::pin(async move {
                let owner_did = txn
                    .read_view(&NodeList::new(node_did).limit(1))
                    .await?
                    .into_iter()
                    .next()
                    .map(|row| row.document)
                    .context("runtime Node document is missing")?
                    .created_by
                    .filter(|did| !did.trim().is_empty())
                    .context("runtime Node has no recorded owner")?;
                let mut facts = Vec::with_capacity(candidates.len());
                for candidate in candidates {
                    let tools = match &candidate.tools_value {
                        Some(value) => value.clone(),
                        None => {
                            let Some(value) = read_desired_state_document_in_txn(
                                txn,
                                Collection::Tools,
                                node_did,
                                &candidate.tools_id,
                            )
                            .await?
                            else {
                                continue;
                            };
                            value
                        }
                    };
                    let mut surface_ids =
                        gents_documents::references_of(Collection::Tools, &tools, node_did)
                            .unwrap_or_default()
                            .into_iter()
                            .filter(|reference| {
                                reference.collection == Collection::DatastoreToolSurface
                            })
                            .map(|reference| reference.id)
                            .filter(|id| !id.is_empty())
                            .collect::<Vec<_>>();
                    surface_ids.sort();
                    surface_ids.dedup();
                    let surface_refs: Vec<&str> = surface_ids.iter().map(String::as_str).collect();
                    let surfaces = if surface_refs.is_empty() {
                        Vec::new()
                    } else {
                        read_desired_state_documents_in_txn(
                            txn,
                            Collection::DatastoreToolSurface,
                            node_did,
                            &surface_refs,
                        )
                        .await?
                        .into_values()
                        .collect()
                    };
                    let tools = serde_json::from_value::<Tools>(strip_tenant_metadata(&tools))?;
                    let surfaces = surfaces
                        .iter()
                        .filter_map(|surface| {
                            serde_json::from_value::<DatastoreToolSurfaceDocument>(
                                strip_tenant_metadata(surface),
                            )
                            .ok()
                        })
                        .collect::<Vec<_>>();
                    let mut permissions: Vec<NodePermission> =
                        gents_session::surface_root::configured_node_operation_sources(
                            &tools, &surfaces,
                        )?
                        .into_iter()
                        .map(|source| source.permission)
                        .collect();
                    permissions.sort_by_key(|permission| permission.as_str());
                    permissions.dedup_by_key(|permission| permission.as_str());
                    facts.push(CandidateFacts {
                        agent_did: candidate.agent_did.clone(),
                        tools_id: candidate.tools_id.clone(),
                        permissions,
                    });
                }
                Ok((owner_did, facts))
            })
        })
        .await
}
