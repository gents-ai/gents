use anyhow::Result;
use defra_node::Node as EmbeddedNode;

use std::sync::Arc;

use gents_documents::AgentToolConfig;
use gents_protocol::request_lifecycle::SessionMessageTarget;
use gents_protocol::session::SessionScope;
use gents_store::config_client::ConfigAccess;

pub async fn target_agent_exists(
    access: &ConfigAccess,
    node_did: &str,
    agent_did: &str,
) -> Result<bool> {
    let node_did = node_did.to_owned();
    let agent_did = agent_did.to_owned();
    access
        .transact_readonly("session_message.target_agent", move |txn| {
            let node_did = node_did.clone();
            let agent_did = agent_did.clone();
            Box::pin(async move {
                Ok(gents_documents::read_desired_state_document_in_txn(
                    txn,
                    gents_store::collection::Collection::Agent,
                    &node_did,
                    &agent_did,
                )
                .await?
                .is_some())
            })
        })
        .await
}

pub async fn load_caller_session_tools(
    node: &Arc<EmbeddedNode>,
    node_did: &str,
    agent_did: &str,
) -> Result<AgentToolConfig> {
    let (_, tools, targets) =
        crate::request::admission::load_request_context(node, node_did, agent_did).await?;
    tools
        .map(|tools| AgentToolConfig::from_document_with_targets(&tools, &targets))
        .transpose()
        .map(Option::unwrap_or_default)
}

/// The one session `session_id` names, on this Node or a target's, that the
/// caller may message.
pub async fn resolve_send_target(
    node: &Arc<EmbeddedNode>,
    caller_node_did: &str,
    caller_agent_did: &str,
    tools: &AgentToolConfig,
    session_id: &str,
) -> Result<Option<SessionMessageTarget>> {
    let mut allowed = crate::session::origin::load_sessions_named(
        &ConfigAccess::local_as(node.clone(), identity::Did::new(caller_agent_did)?),
        session_id,
        caller_agent_did,
    )
    .await?
    .into_iter()
    .filter(|session| session_target_allowed(session, caller_node_did, caller_agent_did, tools));
    let target = allowed.next();
    anyhow::ensure!(
        allowed.next().is_none(),
        "session {session_id} is ambiguous"
    );
    Ok(target.map(|session| SessionMessageTarget {
        node_did: session.node_did,
        agent_did: session.agent_did,
        session_id: session.session_id,
    }))
}

pub fn session_target_allowed(
    session: &gents_protocol::session::AgentSession,
    caller_node_did: &str,
    caller_agent_did: &str,
    tools: &AgentToolConfig,
) -> bool {
    session.requester_did.as_deref() == Some(caller_agent_did)
        && (session.node_did == caller_node_did
            || (session
                .provenance
                .as_ref()
                .is_some_and(|origin| origin.parent_request_doc_id.is_some())
                && tools.allows(&session.node_did, &session.agent_did)))
}

pub fn target_scope(caller_agent_did: &str, target: &SessionMessageTarget) -> SessionScope {
    SessionScope {
        node_did: target.node_did.clone(),
        session_id: target.session_id.clone(),
        requester_did: Some(caller_agent_did.to_owned()),
    }
}

fn summarize_capabilities(tools: &gents_documents::Tools) -> Result<Vec<String>> {
    let selection = crate::surface_root::selection::ResolvedToolSelection::from_document(tools)?;
    let mut caps = Vec::new();
    match selection.file_tools {
        gents_documents::FileToolMode::ReadOnly => caps.push("files:readonly".into()),
        gents_documents::FileToolMode::ReadWrite => caps.push("files:readwrite".into()),
        gents_documents::FileToolMode::Off => {}
    }
    match selection.bash {
        gents_documents::BashMode::ReadOnly => caps.push("bash:readonly".into()),
        gents_documents::BashMode::Unrestricted => {
            let exec_label = selection
                .command_policy
                .as_ref()
                .map(|policy| policy.mode.as_str())
                .unwrap_or("unrestricted");
            caps.push(format!("bash:{exec_label}"));
        }
        gents_documents::BashMode::Off => {}
    }
    if !selection.cli_tool_names.is_empty() {
        caps.push(format!("cli:{}", selection.cli_tool_names.len()));
    }
    if selection.enable_session_history_tool {
        caps.push("sessions".into());
    }
    if selection.enable_memory_tool {
        caps.push("memory".into());
    }
    if selection.enable_external_import_tool {
        caps.push("external_import".into());
    }
    if selection.enable_schema_tool {
        caps.push("schema".into());
    }
    if selection.enable_p2p_tool {
        caps.push("p2p".into());
    }
    if selection.enable_goal_tools {
        caps.push("goals".into());
    }
    if selection.enable_defra_query {
        caps.push("db:query".into());
    }
    if !selection.application_write_collections.is_empty() {
        caps.push("db:mutate".into());
    }
    if tools
        .datastore
        .as_ref()
        .and_then(|datastore| datastore.datastore_tool_surface_ids.as_ref())
        .is_some_and(|ids| !ids.is_empty())
    {
        caps.push("datastore".into());
    }
    if tools.agents.as_ref().and_then(|agents| agents.enabled) == Some(true) {
        caps.push("agent".into());
    }
    if selection.enable_self_config {
        caps.push("self_config".into());
    }
    if !selection.allowed_mcp_service_ids.is_empty() {
        caps.push(format!("mcp:{}", selection.allowed_mcp_service_ids.len()));
    }
    if selection.enable_lsp {
        caps.push("lsp".into());
    }
    let mut plugin_names: Vec<&str> = selection
        .plugin_tools
        .iter()
        .map(gents_documents::PluginToolRef::tool_name)
        .collect();
    plugin_names.sort_unstable();
    plugin_names.dedup();
    for name in plugin_names {
        if name == "web" {
            caps.push("web".into());
        } else {
            caps.push(format!("plugin:{name}"));
        }
    }
    Ok(caps)
}

struct TargetSummary {
    model_name: Option<String>,
    capabilities: Option<Vec<String>>,
}

async fn load_local_target_summaries(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    node_did: &str,
    agent_dids: &[String],
) -> Result<rapidhash::RapidHashMap<String, TargetSummary>> {
    use gents_documents::{
        read_desired_state_documents_in_txn as read_many, Agent, AgentContext, InferenceProfile,
        Tools,
    };
    use gents_store::collection::Collection;

    let agent_id_refs: Vec<&str> = agent_dids.iter().map(String::as_str).collect();
    let raw_agents = read_many(txn, Collection::Agent, node_did, &agent_id_refs).await?;
    let mut agents = rapidhash::RapidHashMap::default();
    let mut profile_ids = std::collections::BTreeSet::new();
    let mut context_ids = std::collections::BTreeSet::new();
    for (id, value) in raw_agents {
        let agent: Agent = serde_json::from_value(value)?;
        if !agent.inference_profile_id.trim().is_empty() {
            profile_ids.insert(agent.inference_profile_id.clone());
        }
        if let Some(context_id) = agent
            .context_id
            .as_deref()
            .filter(|id| !id.trim().is_empty())
        {
            context_ids.insert(context_id.to_owned());
        }
        agents.insert(id, agent);
    }

    let profile_id_refs: Vec<&str> = profile_ids.iter().map(String::as_str).collect();
    let raw_profiles = if profile_id_refs.is_empty() {
        Default::default()
    } else {
        read_many(
            txn,
            Collection::InferenceProfile,
            node_did,
            &profile_id_refs,
        )
        .await?
    };
    let mut profiles = rapidhash::RapidHashMap::default();
    for (id, value) in raw_profiles {
        let profile: InferenceProfile = serde_json::from_value(value)?;
        profiles.insert(id, profile.model_name);
    }

    let context_id_refs: Vec<&str> = context_ids.iter().map(String::as_str).collect();
    let raw_contexts = if context_id_refs.is_empty() {
        Default::default()
    } else {
        read_many(txn, Collection::AgentContext, node_did, &context_id_refs).await?
    };
    let mut contexts = rapidhash::RapidHashMap::default();
    let mut tools_ids = std::collections::BTreeSet::new();
    for (id, value) in raw_contexts {
        let context: AgentContext = serde_json::from_value(value)?;
        if let Some(tools_id) = context
            .tools_id
            .as_deref()
            .filter(|id| !id.trim().is_empty())
        {
            tools_ids.insert(tools_id.to_owned());
        }
        contexts.insert(id, context);
    }

    let tools_id_refs: Vec<&str> = tools_ids.iter().map(String::as_str).collect();
    let raw_tools = if tools_id_refs.is_empty() {
        Default::default()
    } else {
        read_many(txn, Collection::Tools, node_did, &tools_id_refs).await?
    };
    let mut capabilities_by_tools = rapidhash::RapidHashMap::default();
    for (id, value) in raw_tools {
        let tools_doc: Tools = serde_json::from_value(value)?;
        capabilities_by_tools.insert(id, summarize_capabilities(&tools_doc)?);
    }

    let mut summaries = rapidhash::RapidHashMap::default();
    for (agent_did, agent) in agents {
        let model_name = profiles.get(&agent.inference_profile_id).cloned();
        let capabilities = match agent.context_id.as_deref() {
            None => Some(Vec::new()),
            Some(context_id) => {
                contexts
                    .get(context_id)
                    .and_then(|context| match context.tools_id.as_deref() {
                        None => Some(Vec::new()),
                        Some(tools_id) => capabilities_by_tools.get(tools_id).cloned(),
                    })
            }
        };
        summaries.insert(
            agent_did,
            TargetSummary {
                model_name,
                capabilities,
            },
        );
    }
    Ok(summaries)
}

pub async fn agent_list(
    node: &Arc<EmbeddedNode>,
    caller: &gents_protocol::row::AgentRequest,
    tools: &AgentToolConfig,
) -> Result<serde_json::Value> {
    let caller_node_did = caller.node_did.clone();
    let local_agent_dids: Vec<String> = tools
        .targets
        .iter()
        .filter(|target| target.target_node_did == caller_node_did)
        .map(|target| target.agent_did.clone())
        .collect();
    let summaries = if local_agent_dids.is_empty() {
        rapidhash::RapidHashMap::default()
    } else {
        let actor = identity::Did::new(&caller.agent_did)?;
        let owner = caller_node_did.clone();
        ConfigAccess::transact_local_readonly(
            node,
            Some(actor),
            "session_message.agent_list",
            move |txn| {
                let owner = owner.clone();
                let local_agent_dids = local_agent_dids.clone();
                Box::pin(async move {
                    load_local_target_summaries(txn, &owner, &local_agent_dids).await
                })
            },
        )
        .await?
    };

    let agents = tools
        .targets
        .iter()
        .map(|target| {
            let mut row = serde_json::Map::from_iter([
                ("agent".to_owned(), serde_json::json!(target.name)),
                (
                    "node_did".to_owned(),
                    serde_json::json!(target.target_node_did),
                ),
                ("agent_did".to_owned(), serde_json::json!(target.agent_did)),
                (
                    "description".to_owned(),
                    serde_json::json!(target.description),
                ),
            ]);
            if target.target_node_did == caller_node_did {
                if let Some(summary) = summaries.get(&target.agent_did) {
                    if let Some(model_name) = &summary.model_name {
                        row.insert("model_name".to_owned(), serde_json::json!(model_name));
                    }
                    if let Some(capabilities) = &summary.capabilities {
                        row.insert("capabilities".to_owned(), serde_json::json!(capabilities));
                    }
                }
            }
            serde_json::Value::Object(row)
        })
        .collect::<Vec<_>>();
    Ok(serde_json::json!({ "ok": true, "agents": agents }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summarize_capabilities_follows_tool_selection_owner_defaults_and_grants() {
        let default_tools = gents_documents::Tools {
            tools_id: "default-tools".into(),
            node_did: "did:key:zNode".into(),
            ..Default::default()
        };
        assert_eq!(
            summarize_capabilities(&default_tools).unwrap(),
            vec!["sessions", "memory"]
        );

        let zero_tools = gents_documents::Tools {
            tools_id: "zero-tools".into(),
            node_did: "did:key:zNode".into(),
            built_ins: Some(gents_documents::BuiltInTools {
                enable_session_history_tool: Some(false),
                enable_memory_tool: Some(false),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(summarize_capabilities(&zero_tools).unwrap().is_empty());

        let capable = gents_documents::Tools {
            tools_id: "capable-tools".into(),
            node_did: "did:key:zNode".into(),
            host: Some(gents_documents::HostTools {
                files: Some(gents_documents::FileTools {
                    mode: gents_documents::FileToolMode::ReadWrite,
                    ..Default::default()
                }),
                bash: Some(gents_documents::BashTools {
                    mode: gents_documents::BashMode::Unrestricted,
                    execution_mode: Some(
                        gents_loop::tool_policy::CommandExecutionMode::WorkspaceWrite,
                    ),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            built_ins: Some(gents_documents::BuiltInTools {
                enable_external_import_tool: Some(true),
                ..Default::default()
            }),
            integrations: Some(gents_documents::IntegrationTools {
                plugins: Some(vec![gents_documents::PluginToolRef {
                    plugin: "gents/web".into(),
                    digest: None,
                    tool_calls: false,
                    input_fields: Vec::new(),
                    job: None,
                }]),
                ..Default::default()
            }),
            self_config: Some(gents_documents::SelfConfigTools {
                enable_self_config: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(
            summarize_capabilities(&capable).unwrap(),
            vec![
                "files:readwrite",
                "bash:workspace_write",
                "sessions",
                "memory",
                "external_import",
                "self_config",
                "web"
            ]
        );
    }
}
