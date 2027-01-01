use super::{
    append_inference_selection, ensure_inference_available, resolve_inference,
    DocumentResolveContext, DocumentRuntimeView, InferenceResolveError,
};
use anyhow::{anyhow, Result};
use defra_node::Node as EmbeddedNode;
use gents_documents::Agent as AgentDocument;
use rapidhash::{HashMapExt, RapidHashMap, RapidHashSet};
use std::sync::Arc;

use crate::runtime::agent::tool_selection_from_document;
use gents_automation::triggers::runtime_snapshot::UnavailableAgent;
use gents_documents::AgentToolConfig;
use gents_session::surface_root::selection::ResolvedToolSelection;
use gents_tools::surface::{AgentWithTools, ToolSurface};

type AgentContextDocuments = (
    Option<gents_documents::AgentContext>,
    Option<gents_documents::CompactionConfig>,
    Option<gents_inference::resolved::ResolvedInference>,
    ResolvedToolSelection,
    AgentToolConfig,
);

pub(super) async fn backend_admission_configs(
    context: &DocumentResolveContext,
    view: &DocumentRuntimeView,
) -> Result<(
    RapidHashMap<String, gents_inference::admission::BackendAdmissionConfig>,
    RapidHashMap<String, gents_inference::backends::health::BackendHealthSnapshot>,
)> {
    let measured_health = context.backend_health.snapshot().await;
    let mut backend_admission_configs = RapidHashMap::new();
    for record in view.backends.values() {
        let backend = &record.value;
        if let Some(observation) = view.backend_observations.get(&backend.backend_id) {
            backend_admission_configs.insert(
                backend.backend_id.clone(),
                gents_inference::admission::BackendAdmissionConfig::from_backend(
                    backend,
                    observation,
                )?
                .with_measured_unhealthy(
                    measured_health
                        .get(&backend.backend_id)
                        .and_then(|health| health.state_for(backend))
                        .is_some_and(|state| state.blocks_routing()),
                ),
            );
        }
    }
    Ok((backend_admission_configs, measured_health))
}

pub(super) fn agent_context_documents(
    view: &DocumentRuntimeView,
    tenant_id: &str,
    backend_admission_configs: &RapidHashMap<
        String,
        gents_inference::admission::BackendAdmissionConfig,
    >,
    measured_health: &RapidHashMap<
        String,
        gents_inference::backends::health::BackendHealthSnapshot,
    >,
    agent_config: &AgentDocument,
) -> Result<AgentContextDocuments> {
    let scope = view.node.value.node_did.as_str();
    anyhow::ensure!(agent_config.node_did == scope, "agent owner mismatch");
    let context = agent_config
        .context_id
        .as_deref()
        .map(|id| owned_doc!(&view.contexts, tenant_id, id, scope))
        .transpose()?
        .cloned();
    if let Some(context) = &context {
        for id in &context.skill_ids {
            owned_doc!(&view.skills, tenant_id, id.as_str(), scope)?;
        }
    }
    let compaction = context
        .as_ref()
        .and_then(|context| context.compaction_id.as_deref())
        .map(|id| owned_doc!(&view.compactions, tenant_id, id, scope))
        .transpose()?
        .cloned();
    let summary = compaction
        .as_ref()
        .and_then(|config| config.inference_profile_id.as_deref())
        .map(|id| {
            resolve_inference(view, tenant_id, id).map_err(InferenceResolveError::into_detail)
        })
        .transpose()?;
    if let Some(summary) = &summary {
        ensure_inference_available(view, summary, backend_admission_configs, measured_health)
            .map_err(|error| error.detail)?;
    }
    let tools = context
        .as_ref()
        .and_then(|context| context.tools_id.as_deref())
        .map(|id| owned_doc!(&view.tools, tenant_id, id, scope))
        .transpose()?;
    let (tool_selection, agents) = match tools {
        None => (ResolvedToolSelection::default(), AgentToolConfig::default()),
        Some(tools) => {
            tools.validate_stored()?;
            if let Some(remote) = &tools.remote {
                for service in &remote.services {
                    owned_doc!(&view.tool_services, service.mcp_service_id.as_str(), scope)?;
                }
            }

            let mut selected = tool_selection_from_document(tools)?;
            let merged = super::super::merge_surface_tools(tools, tenant_id, view)?;
            selected.query_tools = merged.query_tools;
            selected.write_tools = merged.write_tools;
            selected.update_tools = merged.update_tools;
            selected.delete_tools = merged.delete_tools;
            selected.surface_of_tool = merged.surface_of_tool;
            let agents = AgentToolConfig::from_document_with_targets(
                tools,
                view.agent_targets
                    .values_for_tenant(tenant_id)
                    .map(|record| &record.value),
            )?;
            for target in &agents.targets {
                if target.target_node_did == scope {
                    owned_doc!(&view.agents, target.agent_did.as_str(), scope)?;
                }
            }
            (selected, agents)
        }
    };
    Ok((context, compaction, summary, tool_selection, agents))
}

pub(super) struct AgentConfigurationDocuments {
    pub(super) documents: Vec<gents_inference::resolved::SelectedConfigurationDocument>,
    pub(super) summary_inference_doc_ids: Vec<String>,
}

pub(super) fn agent_configuration_documents(
    view: &DocumentRuntimeView,
    behavior_record: &super::super::DocumentRecord<AgentDocument>,
    inference: &gents_inference::resolved::ResolvedInference,
    summary: Option<&gents_inference::resolved::ResolvedInference>,
    resolved_context: Option<&gents_documents::AgentContext>,
) -> Result<AgentConfigurationDocuments> {
    let mut configuration_documents =
        vec![gents_inference::resolved::SelectedConfigurationDocument {
            collection: gents_store::collection::Collection::Agent,
            version: behavior_record
                .version
                .clone()
                .ok_or_else(|| anyhow!("resolved configuration has no composite version"))?,
            doc_id: behavior_record.doc_id.clone(),
            logical_id: None,
        }];
    let tenant_id = behavior_record.tenant_id.as_str();
    append_inference_selection(view, tenant_id, inference, &mut configuration_documents)?;
    let summary_start = configuration_documents.len();
    if let Some(summary) = summary {
        append_inference_selection(view, tenant_id, summary, &mut configuration_documents)?;
    }
    let summary_inference_doc_ids = configuration_documents[summary_start..]
        .iter()
        .map(|doc| doc.doc_id.clone())
        .collect();
    if let Some(context) = resolved_context {
        let context_record = view
            .contexts
            .get_for_tenant(tenant_id, &context.context_id)
            .ok_or_else(|| anyhow!("resolved AgentContext disappeared"))?;
        configuration_documents.push(gents_inference::resolved::SelectedConfigurationDocument {
            collection: gents_store::collection::Collection::AgentContext,
            version: context_record
                .version
                .clone()
                .ok_or_else(|| anyhow!("resolved configuration has no composite version"))?,
            doc_id: context_record.doc_id.clone(),
            logical_id: None,
        });
        for id in &context.skill_ids {
            let record = view
                .skills
                .get_for_tenant(tenant_id, id)
                .ok_or_else(|| anyhow!("resolved Skill disappeared"))?;
            configuration_documents.push(
                gents_inference::resolved::SelectedConfigurationDocument {
                    collection: gents_store::collection::Collection::Skill,
                    version: record.version.clone().ok_or_else(|| {
                        anyhow!("resolved configuration has no composite version")
                    })?,
                    doc_id: record.doc_id.clone(),
                    logical_id: Some(id.clone()),
                },
            );
        }
        if let Some(id) = &context.compaction_id {
            let record = view
                .compactions
                .get_for_tenant(tenant_id, id)
                .ok_or_else(|| anyhow!("resolved CompactionConfig disappeared"))?;
            configuration_documents.push(
                gents_inference::resolved::SelectedConfigurationDocument {
                    collection: gents_store::collection::Collection::Compaction,
                    version: record.version.clone().ok_or_else(|| {
                        anyhow!("resolved configuration has no composite version")
                    })?,
                    doc_id: record.doc_id.clone(),
                    logical_id: None,
                },
            );
        }
        if let Some(tools_id) = &context.tools_id {
            let tools_record = view
                .tools
                .get_for_tenant(tenant_id, tools_id)
                .ok_or_else(|| anyhow!("resolved Tools disappeared"))?;
            configuration_documents.push(
                gents_inference::resolved::SelectedConfigurationDocument {
                    collection: gents_store::collection::Collection::Tools,
                    version: tools_record.version.clone().ok_or_else(|| {
                        anyhow!("resolved configuration has no composite version")
                    })?,
                    doc_id: tools_record.doc_id.clone(),
                    logical_id: None,
                },
            );
            if let Some(surface_ids) = tools_record
                .value
                .datastore
                .as_ref()
                .and_then(|datastore| datastore.datastore_tool_surface_ids.as_deref())
            {
                let mut seen_surfaces = RapidHashSet::default();
                for surface_id in surface_ids {
                    if !seen_surfaces.insert(surface_id.as_str()) {
                        continue;
                    }
                    let surface_record = view
                        .datastore_tool_surfaces
                        .get_for_tenant(tenant_id, surface_id)
                        .ok_or_else(|| anyhow!("resolved DatastoreToolSurface disappeared"))?;
                    configuration_documents.push(
                        gents_inference::resolved::SelectedConfigurationDocument {
                            collection: gents_store::collection::Collection::DatastoreToolSurface,
                            version: surface_record.version.clone().ok_or_else(|| {
                                anyhow!("resolved configuration has no composite version")
                            })?,
                            doc_id: surface_record.doc_id.clone(),
                            logical_id: Some(surface_id.clone()),
                        },
                    );
                }
            }
        }
    }
    Ok(AgentConfigurationDocuments {
        documents: configuration_documents,
        summary_inference_doc_ids,
    })
}

pub(super) async fn resolve_behavior_surfaces(
    node: &Arc<EmbeddedNode>,
    context: &DocumentResolveContext,
    own_node_did: &str,
    agents: Vec<AgentWithTools>,
    unavailable_agents: &mut RapidHashMap<String, UnavailableAgent>,
) -> Result<Vec<(AgentWithTools, ToolSurface)>> {
    use crate::runtime::agent::runtime::tool_surface_failure::{
        classify_surface_failure, unavailable_from_surface_failure, SurfaceFailureAction,
    };

    let candidate_agent_dids = agents
        .iter()
        .map(|agent_config| agent_config.agent.agent_did.clone())
        .collect::<RapidHashSet<_>>();
    let mut behavior_surfaces = Vec::with_capacity(agents.len());
    for agent_config in agents {
        match agent_config
            .tools
            .resolve_with_available_agent_targets(
                node,
                own_node_did,
                &candidate_agent_dids,
                &*context.plugins,
            )
            .await
        {
            Ok(tool_surface) => behavior_surfaces.push((agent_config, tool_surface)),
            Err(error) => match classify_surface_failure(error.as_ref()) {
                SurfaceFailureAction::RetryWaiting => {
                    return Err(error.context(format!(
                        "resolving tool surface for agent_config {}",
                        agent_config.agent.agent_did
                    )));
                }
                action @ (SurfaceFailureAction::DemoteTransientPublication
                | SurfaceFailureAction::RefusePermanent) => {
                    unavailable_agents.insert(
                        agent_config.agent.agent_did.clone(),
                        unavailable_from_surface_failure(
                            action == SurfaceFailureAction::DemoteTransientPublication,
                            format!(
                                "{}",
                                gents_protocol::error_chain::ErrorChain(error.as_ref())
                            ),
                        ),
                    );
                }
            },
        }
    }

    Ok(behavior_surfaces)
}

pub(super) fn retain_active_agent_targets(
    own_node_did: &str,
    behavior_surfaces: Vec<(AgentWithTools, ToolSurface)>,
) -> (Vec<AgentWithTools>, RapidHashMap<String, Arc<ToolSurface>>) {
    let active_agent_dids = behavior_surfaces
        .iter()
        .map(|(agent_config, _)| agent_config.agent.agent_did.clone())
        .collect::<RapidHashSet<_>>();
    let mut agents = Vec::with_capacity(behavior_surfaces.len());
    let mut tool_surfaces = RapidHashMap::with_capacity(behavior_surfaces.len());
    for (agent_config, mut tool_surface) in behavior_surfaces {
        for target in tool_surface.agent_targets() {
            if target.target_node_did == own_node_did
                && !active_agent_dids.contains(&target.agent_did)
            {
                tracing::warn!(
                    agent_did = %agent_config.agent.agent_did,
                    target_name = %target.name,
                    target_agent_did = %target.agent_did,
                    "dropping LOCAL agent target: target agent is not active \
                     (agent may be disabled or its backend/MCP resolution failed)"
                );
            }
        }
        tool_surface.retain_agent_targets(own_node_did, &active_agent_dids);
        tool_surfaces.insert(agent_config.agent.agent_did.clone(), Arc::new(tool_surface));
        agents.push(agent_config);
    }
    (agents, tool_surfaces)
}

pub(super) fn attach_watcher_identities(
    context: &DocumentResolveContext,
    view: &DocumentRuntimeView,
    unavailable_agents: &mut RapidHashMap<String, UnavailableAgent>,
) {
    // Availability and locally verifiable identity are independent: the watcher
    // must still observe work for an otherwise unrunnable agent. DefraDB
    // answers a disabled agent's request scan without its AgentRequest rows,
    // so scanning as one fails on every pass.
    for (agent_did, reason) in unavailable_agents {
        if reason.public_reason
            == gents_protocol::node_readiness::AgentReadinessUnavailableReason::AgentDisabled
        {
            continue;
        }
        let Some(record) = view.agents.get(agent_did) else {
            continue;
        };
        if record.value.node_did != context.identity.did() {
            continue;
        }
        if let Ok(identity) = gents_store::identity::resolve_agent_identity(
            context.identity.as_ref(),
            &record.value.identity_binding(),
        ) {
            if identity.did() != context.identity.did() {
                reason.watcher_identity = Some(
                    gents_automation::triggers::runtime_snapshot::ResolvedWatcherIdentity(identity),
                );
            }
        }
    }
}
