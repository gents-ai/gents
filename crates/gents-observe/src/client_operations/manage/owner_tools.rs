use std::collections::{BTreeMap, BTreeSet};

use acp::nac::{NodePermission, PermissionVia};
use anyhow::{Context, Result};
use gents_documents::patch::{SelfConfigPatch, SelfConfigTarget};
use gents_documents::views::agents::AgentList;
use gents_documents::views::config::{AgentContextList, NodeList, ToolsList};
use gents_documents::{read_desired_state_document_in_txn, read_desired_state_documents_in_txn};
use gents_protocol::operations::agent::{AgentToolsError, AgentToolsInput, OwnerToolsRefusal};
use gents_store::collection::Collection;
use gents_store::config_client::{ConfigAccess, ConfigClientError, TransactionFailure};
use gents_store::local::{ProjectedOperationSource, ToolSourcePolicy};
use serde_json::Value;

pub async fn select_agent_tools_on(
    access: &ConfigAccess,
    input: &AgentToolsInput<'_>,
    ceiling: &dyn ToolSourcePolicy,
) -> Result<String> {
    let node = input.node_did;
    let result = access
        .transact_signed_conflict_rebuild("client.agent.tools", |txn| {
            Box::pin(async move {
                let agents = txn.read_view(&AgentList::new(node)).await?;
                let agent = agents
                    .iter()
                    .find(|row| row.agent.agent_did == input.agent_did)
                    .ok_or_else(|| AgentToolsError::MissingAgent(input.agent_did.to_owned()))?;
                let context = agent
                    .agent
                    .context_id
                    .as_deref()
                    .filter(|id| !id.trim().is_empty())
                    .ok_or(AgentToolsError::MissingContext)?;
                let references = agents
                    .iter()
                    .filter(|row| row.agent.context_id.as_deref() == Some(context))
                    .count();
                AgentToolsInput::check_context(context, references)?;
                if txn
                    .read_view(&ToolsList::new(node).id(input.tools_id))
                    .await?
                    .is_empty()
                {
                    return Err(AgentToolsError::MissingTools {
                        tools: input.tools_id.to_owned(),
                        node: node.to_owned(),
                    }
                    .into());
                }
                let patches = [(
                    SelfConfigTarget::AgentContext,
                    context.to_owned(),
                    vec![("tools_id".to_owned(), Some(Value::from(input.tools_id)))],
                )];
                super::principal::patch_config_components_in_txn(txn, node, None, &patches).await?;
                Ok::<_, anyhow::Error>(context.to_owned())
            })
        })
        .await;
    match result {
        Err(error) if projection_denied(&error) => {
            let candidates = [Candidate {
                agent_did: input.agent_did.to_owned(),
                tools_id: input.tools_id.to_owned(),
                tools_value: None,
                clearing: false,
                context_id: None,
            }];
            match refusal_for_error(access, node, &candidates, &error, Some(ceiling)).await {
                Some(refusal) => Err(failure(refusal, error)),
                None => Err(error),
            }
        }
        other => other,
    }
}

pub(super) fn projection_denied(error: &anyhow::Error) -> bool {
    TransactionFailure::config_client_error(error)
        .is_some_and(ConfigClientError::is_source_projection_denied)
}

pub(super) fn failure(refusal: OwnerToolsRefusal, error: anyhow::Error) -> anyhow::Error {
    gents_protocol::operations::agent::OwnerToolsFailure {
        refusal,
        source: gents_protocol::error_chain::PassedThrough::new(error),
    }
    .into()
}

#[derive(Clone)]
pub(super) struct Candidate {
    agent_did: String,
    context_id: Option<String>,
    tools_id: String,
    tools_value: Option<Value>,
    clearing: bool,
}

struct CandidateFacts {
    agent_did: String,
    tools_id: String,
    changes: Vec<(NodePermission, bool, bool)>,
    edit: bool,
    clearing: bool,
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
    let context_id = context_id.unwrap_or_default().trim();
    let tools_id = match tools_override {
        Some(value) => selected_tools(value).unwrap_or_default(),
        None if context_id.is_empty() => String::new(),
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
            .ok()?
            .unwrap_or_default(),
    };
    Some(Candidate {
        agent_did: agent_did.to_owned(),
        context_id: Some(context_id.to_owned()),
        clearing: tools_id.is_empty(),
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
                    let Some(tools_id) = after_tools.or(before_tools) else {
                        continue;
                    };
                    let tools_id = tools_id.to_owned();
                    let tools_value = tools_overrides.get(&tools_id).cloned();
                    candidates.insert(
                        (agent_did.clone(), tools_id.clone()),
                        Candidate {
                            agent_did,
                            context_id: after_context,
                            tools_id,
                            tools_value,
                            clearing: after_tools.is_none(),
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
    ceiling: Option<&dyn ToolSourcePolicy>,
) -> Option<OwnerToolsRefusal> {
    if candidates.is_empty() || !projection_denied(error) {
        return None;
    }

    let (owner_did, facts) = match load_facts(access, node_did, candidates, ceiling).await {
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
    if actor.as_str() == owner_did || identity::Did::new(owner_did.clone()).is_err() {
        return None;
    }
    let has_operation =
        |permission: NodePermission| held.iter().any(|grant| grant.permission == permission);
    facts.into_iter().find_map(|facts| {
        let mut missing = facts
            .changes
            .into_iter()
            .filter(|&(permission, before, after)| {
                missing_grant(permission, before, after, has_operation)
            })
            .map(|(permission, _, _)| permission.as_str().to_owned())
            .collect::<Vec<_>>();
        missing.sort();
        missing.dedup();
        (!missing.is_empty()).then(|| {
            let mut refusal = OwnerToolsRefusal::new(
                node_did,
                owner_did.clone(),
                facts.agent_did,
                facts.tools_id,
                missing,
            );
            if facts.edit {
                refusal.command = OwnerToolsRefusal::EDIT_COMMAND.to_owned();
            } else if facts.clearing {
                refusal.command.clear();
            }
            refusal
        })
    })
}

fn missing_grant<F>(permission: NodePermission, before: bool, after: bool, holds: F) -> bool
where
    F: Fn(NodePermission) -> bool,
{
    before != after
        && (permission.is_admin_class()
            || !holds(NodePermission::NacRelationAdd)
            || !holds(NodePermission::NacRelationDelete)
            || !holds(permission))
}

async fn load_facts(
    access: &ConfigAccess,
    node_did: &str,
    candidates: &[Candidate],
    ceiling: Option<&dyn ToolSourcePolicy>,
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
                let agents = txn.read_view(&AgentList::new(node_did)).await?;
                let contexts = txn.read_view(&AgentContextList::new(node_did)).await?;
                let mut facts = Vec::with_capacity(candidates.len());
                for candidate in candidates {
                    let old_context = agents
                        .iter()
                        .find(|row| row.agent.agent_did == candidate.agent_did)
                        .and_then(|row| row.agent.context_id.as_deref());
                    let old_id = contexts
                        .iter()
                        .find(|row| Some(row.document.context_id.as_str()) == old_context)
                        .and_then(|row| row.document.tools_id.as_deref());
                    let next_id = (!candidate.clearing).then_some(candidate.tools_id.as_str());
                    let agent = gents_documents::read_desired_state_record_in_txn(
                        txn,
                        Collection::Agent,
                        node_did,
                        &candidate.agent_did,
                    )
                    .await?;
                    let mut before = sources(txn, node_did, old_id, None, ceiling).await?;
                    let mut after = sources(
                        txn,
                        node_did,
                        next_id,
                        candidate.tools_value.as_ref(),
                        ceiling,
                    )
                    .await?;
                    if agent.as_ref().is_some_and(|(_, row)| {
                        gents_store::local::tenant_projection::is_tenant_bounded_agent_row(row)
                    }) {
                        before.retain(
                            gents_store::local::tenant_projection::tenant_bounded_operation_allowed,
                        );
                        after.retain(
                            gents_store::local::tenant_projection::tenant_bounded_operation_allowed,
                        );
                    }
                    let same = old_id == next_id
                        && candidate
                            .context_id
                            .as_deref()
                            .is_none_or(|id| Some(id) == old_context);
                    let mut changes = Vec::new();
                    for source in &before {
                        changes.push((source.permission, true, same && after.contains(source)));
                    }
                    for source in &after {
                        changes.push((source.permission, same && before.contains(source), true));
                    }
                    facts.push(CandidateFacts {
                        agent_did: candidate.agent_did.clone(),
                        tools_id: next_id.or(old_id).unwrap_or_default().to_owned(),
                        changes,
                        edit: candidate.tools_value.is_some() && !candidate.clearing,
                        clearing: candidate.clearing,
                    });
                }
                Ok((owner_did, facts))
            })
        })
        .await
}

async fn sources(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    node: &str,
    id: Option<&str>,
    replacement: Option<&Value>,
    policy: Option<&dyn ToolSourcePolicy>,
) -> Result<Vec<ProjectedOperationSource>> {
    let Some(id) = id else { return Ok(Vec::new()) };
    let stored;
    let tools = match replacement {
        Some(value) => value,
        None => {
            stored = read_desired_state_document_in_txn(txn, Collection::Tools, node, id)
                .await?
                .context("selected Tools document is missing")?;
            &stored
        }
    };
    let ids = gents_session::surface_root::tool_operations::selected_surfaces(node, tools)
        .context("cannot resolve Tools surfaces")?;
    let refs = ids.iter().map(String::as_str).collect::<Vec<_>>();
    let surfaces = if refs.is_empty() {
        Vec::new()
    } else {
        read_desired_state_documents_in_txn(txn, Collection::DatastoreToolSurface, node, &refs)
            .await?
            .into_values()
            .collect()
    };
    if let Some(policy) = policy {
        return policy.node_operation_sources(tools, &surfaces);
    }
    gents_session::surface_root::tool_operations::configured_sources(tools, &surfaces)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owner_tools_missing_grants_match_projection() {
        for case in gents_lean_vocab::families::household_a_owner_tool_missing::cases() {
            let input = &case.input;
            let permission = NodePermission::all()
                .iter()
                .copied()
                .find(|p| p.as_str() == input.permission)
                .unwrap();
            let observed = missing_grant(permission, input.before, input.after, |p| {
                input.held.iter().any(|name| name == p.as_str())
            });
            case.check(observed);
        }
    }

    #[test]
    fn owner_tools_require_an_exclusive_context() {
        for case in gents_lean_vocab::families::household_a_exclusive_tool_context::cases() {
            let result = AgentToolsInput::check_context("context", case.input as usize);
            case.check(result.is_ok());
        }
    }
}
