use super::automation::resolve_automation;
use rapidhash::{HashMapExt, RapidHashMap};
use std::sync::Arc;

use anyhow::{anyhow, Result};
use defra_node::Node as EmbeddedNode;
use gents_protocol::node_readiness::AgentReadinessUnavailableReason;

use gents_automation::triggers::runtime_snapshot::{ResolvedRuntimeSnapshot, UnavailableAgent};
use gents_documents::Agent as AgentDocument;
use gents_inference::admission::BackendAvailability;
use gents_tools::surface::AgentWithTools;

use super::super::runtime::surface_publication::wait_for_reference;
use super::DocumentRuntimeView;

use crate::runtime::agent::{
    agent_config_from_documents, assemble_node_and_agents, AgentBuildError, AgentDocumentInputs,
    AgentFactory, DocumentResolveContext,
};
use gents_store::identity::RuntimeNode;

macro_rules! owned_doc {
    ($map:expr, $id:expr, $owner:expr) => {{
        (|| -> anyhow::Result<_> {
            let id = $id;
            anyhow::ensure!(
                !id.trim().is_empty(),
                "explicit configuration reference is blank"
            );
            let record = $map
                .get(id)
                .ok_or_else(|| anyhow!("missing {} reference {id:?}", stringify!($map)))?;
            anyhow::ensure!(
                record.value.node_did == $owner,
                "foreign configuration reference {id:?}"
            );
            Ok(&record.value)
        })()
    }};
    ($map:expr, $tenant:expr, $id:expr, $owner:expr) => {{
        (|| -> anyhow::Result<_> {
            let id = $id;
            anyhow::ensure!(
                !id.trim().is_empty(),
                "explicit configuration reference is blank"
            );
            let record = $map
                .get_for_tenant($tenant, id)
                .ok_or_else(|| anyhow!("missing {} reference {id:?}", stringify!($map)))?;
            anyhow::ensure!(
                record.value.node_did == $owner,
                "foreign configuration reference {id:?}"
            );
            Ok(&record.value)
        })()
    }};
}

/// An agent_config on a backend this build cannot run is unavailable, not
/// pending: no arriving document repairs it.
#[derive(Debug, thiserror::Error)]
#[error("backend {backend_id} has provider kind {kind} this build does not know")]
struct UnknownKindBackend {
    backend_id: String,
    kind: String,
}

#[derive(Debug, thiserror::Error)]
enum InferenceSelectionError {
    #[error(transparent)]
    UnknownKind(#[from] UnknownKindBackend),
    #[error(fmt = gents_protocol::error_chain::held)]
    Sampling(anyhow::Error),
    #[error(fmt = gents_protocol::error_chain::held)]
    Other(#[from] anyhow::Error),
}

/// First-run setup must remain reachable without a model. Only an explicitly
/// disabled backend permits that unfinished selection; it supplies no runnable
/// agent and becomes invalid if enabled before model selection.
#[derive(Debug, thiserror::Error)]
#[error("disabled backend {backend_id} awaits model selection")]
struct UnselectedDisabledBackend {
    backend_id: String,
}

#[derive(Debug, thiserror::Error)]
enum InferenceResolveError {
    #[error(transparent)]
    Unselected(#[from] UnselectedDisabledBackend),
    #[error(fmt = gents_protocol::error_chain::held)]
    Invalid(#[from] anyhow::Error),
}

impl InferenceResolveError {
    /// Callers downstream of the snapshot downcast the root cause, so the
    /// erased error carries the cause itself rather than this enum.
    fn into_detail(self) -> anyhow::Error {
        match self {
            Self::Unselected(error) => error.into(),
            Self::Invalid(error) => error,
        }
    }
}

struct AgentResolutionError {
    code: AgentReadinessUnavailableReason,
    detail: anyhow::Error,
    awaiting_first_probe: bool,
}

impl AgentResolutionError {
    fn new(code: AgentReadinessUnavailableReason, detail: anyhow::Error) -> Self {
        Self {
            code,
            detail,
            awaiting_first_probe: false,
        }
    }
}

mod resolution;

pub(crate) async fn resolve_document_runtime_snapshot_from_view(
    node: &Arc<EmbeddedNode>,
    context: &DocumentResolveContext,
    view: &DocumentRuntimeView,
) -> Result<ResolvedRuntimeSnapshot> {
    if !view.node.value.enabled {
        anyhow::bail!("node {} is disabled", view.node.value.node_did);
    }

    let default_agent_did = view
        .default_agent_did()
        .map(ToOwned::to_owned)
        .or_else(|| {
            // Pure multi-tenant servers carry per-tenant DefaultAgentSelections
            // without a node-tier default; choose a deterministic enabled tenant
            // agent DID so `NodeReadiness` has a canonical assigned representative.
            view.agents
                .values()
                .filter(|record| !record.tenant_id.is_empty() && record.value.enabled)
                .map(|record| record.value.agent_did.clone())
                .min()
        })
        .unwrap_or_default();

    let node_data = RuntimeNode {
        node_did: view.node.value.node_did.clone(),
        identity: context.identity.clone(),
        default_agent_did: default_agent_did.clone(),
        display_name: view.node.value.display_name.clone(),
        enabled: view.node.value.enabled,
    };

    let (backend_admission_configs, measured_health) =
        resolution::backend_admission_configs(context, view).await?;
    let (mut unavailable_agents, agent_factories) = resolve_agent_factories(
        node,
        context,
        view,
        &backend_admission_configs,
        &measured_health,
    )
    .await?;

    let (principal, agent_results) = assemble_node_and_agents(node_data, agent_factories);

    let mut agents = Vec::<AgentWithTools>::new();
    for result in agent_results {
        match result {
            Ok(agent) => agents.push(agent),
            Err(AgentBuildError { agent_did, error }) => {
                unavailable_agents.insert(
                    agent_did,
                    UnavailableAgent::new(
                        AgentReadinessUnavailableReason::RuntimeConfigurationInvalid,
                        error.to_string(),
                    ),
                );
            }
        }
    }

    let own_node_did = context.identity.did().to_string();
    let behavior_surfaces = resolution::resolve_behavior_surfaces(
        node,
        context,
        &own_node_did,
        agents,
        &mut unavailable_agents,
    )
    .await?;
    let (agents, tool_surfaces) =
        resolution::retain_active_agent_targets(&own_node_did, behavior_surfaces);
    resolution::attach_watcher_identities(context, view, &mut unavailable_agents);

    let automation = resolve_automation(view, &unavailable_agents);
    Ok(ResolvedRuntimeSnapshot::from_parts_with_admission_configs(
        default_agent_did,
        agents,
        tool_surfaces,
        backend_admission_configs,
        unavailable_agents,
    )
    .with_node(principal)
    .with_local_did(context.identity.did().to_string())
    .with_workspace_root_revision(view.workspace_root_revision.clone())
    .with_automation(automation)
    .with_placement_basis(view.placement_basis())
    .with_placement_bodies(view.placement_bodies.clone()))
}

async fn resolve_agent_factories(
    node: &Arc<EmbeddedNode>,
    context: &DocumentResolveContext,
    view: &DocumentRuntimeView,
    backend_admission_configs: &RapidHashMap<
        String,
        gents_inference::admission::BackendAdmissionConfig,
    >,
    measured_health: &RapidHashMap<
        String,
        gents_inference::backends::health::BackendHealthSnapshot,
    >,
) -> Result<(RapidHashMap<String, UnavailableAgent>, Vec<AgentFactory>)> {
    let mut unavailable_agents = RapidHashMap::new();
    let mut agent_factories: Vec<AgentFactory> = Vec::new();
    // Reconcile any durably deferred tenant tool projections (fast-paths in O(1)
    // when Systemstore holds no deferred markers, and still converges after the
    // last tenant agent is deleted).
    if let Err(error) = gents_store::config_client::reconcile_tool_permissions_as_node(
        node,
        context.identity.as_ref(),
    )
    .await
    {
        tracing::warn!(
            error = %gents_protocol::error_chain::ErrorChain(&error),
            "reconciling deferred tenant tool-permission projections during snapshot load failed"
        );
    }

    for behavior_record in view.agents.values() {
        let agent_config = &behavior_record.value;
        let agent_tenant = behavior_record.tenant_id.as_str();
        if !agent_config.enabled {
            unavailable_agents.insert(
                agent_config.agent_did.clone(),
                UnavailableAgent::new(
                    AgentReadinessUnavailableReason::AgentDisabled,
                    format!("agent {} is disabled", agent_config.agent_did),
                ),
            );
            continue;
        }

        let resolved_result: std::result::Result<_, AgentResolutionError> = (|| {
            let inference =
                resolve_inference(view, agent_tenant, &agent_config.inference_profile_id).map_err(
                    |error| {
                        AgentResolutionError::new(
                            match error {
                                InferenceResolveError::Unselected(_) => {
                                    AgentReadinessUnavailableReason::BackendDisabled
                                }
                                InferenceResolveError::Invalid(_) => {
                                    AgentReadinessUnavailableReason::InferenceProfileInvalid
                                }
                            },
                            error.into_detail(),
                        )
                    },
                )?;
            ensure_inference_available(
                view,
                &inference,
                backend_admission_configs,
                measured_health,
            )?;
            let (context, compaction, summary, tools, agents) =
                resolution::agent_context_documents(
                    view,
                    agent_tenant,
                    backend_admission_configs,
                    measured_health,
                    agent_config,
                )
                .map_err(|error| {
                    AgentResolutionError::new(
                        AgentReadinessUnavailableReason::ToolConfigurationInvalid,
                        error,
                    )
                })?;
            Ok((inference, context, compaction, summary, tools, agents))
        })();

        match resolved_result {
            Ok((inference, resolved_context, compaction, summary, tool_selection, agent_tools)) => {
                use crate::runtime::agent::runtime::tool_surface_failure::{
                    tier_lookup_decision, unavailable_from_surface_failure,
                    EffectiveSurfaceDecision,
                };
                let tier_result = gents_store::identity::resolve_agent_tier(
                    node,
                    &agent_config.node_did,
                    &agent_config.agent_did,
                )
                .await;
                let decision = match &tier_result {
                    Ok(tier) => tier_lookup_decision(Ok(
                        tier.is_tenant_bounded() || !agent_tenant.is_empty()
                    )),
                    Err(error) => tier_lookup_decision(Err(error)),
                };
                let (tool_selection, agent_tools) = match decision {
                    EffectiveSurfaceDecision::AdmitFull => (tool_selection, agent_tools),
                    EffectiveSurfaceDecision::AdmitTenantClamped => (
                        gents_session::surface_root::tenant_ceiling::clamp_selection_to_tenant_ceiling(tool_selection),
                        gents_documents::AgentToolConfig::default(),
                    ),
                    EffectiveSurfaceDecision::RetryWaiting => {
                        let error = tier_result.expect_err("retry decision came from tier error");
                        return Err(anyhow::Error::new(error).context(format!(
                            "resolving agent tier for agent_config {}",
                            agent_config.agent_did
                        )));
                    }
                    EffectiveSurfaceDecision::DemoteTransientPublication
                    | EffectiveSurfaceDecision::RefusePermanent => {
                        let error = tier_result.expect_err("refusal decision came from tier error");
                        let diagnostic = format!(
                            "resolving agent tier: {}",
                            gents_protocol::error_chain::ErrorChain(&error)
                        );
                        tracing::error!(
                            agent_did = %agent_config.agent_did,
                            diagnostic = %diagnostic,
                            "agent_config tier lookup failed permanently; refusing agent instead of clamping"
                        );
                        unavailable_agents.insert(
                            agent_config.agent_did.clone(),
                            unavailable_from_surface_failure(
                                decision == EffectiveSurfaceDecision::DemoteTransientPublication,
                                diagnostic,
                            ),
                        );
                        continue;
                    }
                };
                let agent_did = agent_config.agent_did.clone();
                let behavior_value = agent_config.clone();
                let configuration_documents = resolution::agent_configuration_documents(
                    view,
                    behavior_record,
                    &inference,
                    summary.as_ref(),
                    resolved_context.as_ref(),
                )?;
                let summary_inference_doc_ids = configuration_documents.summary_inference_doc_ids;
                let configuration_documents = configuration_documents.documents;
                let configuration_node = Arc::clone(node);
                let tool_ceiling = context.tool_ceiling.clone();
                let skill_ids = resolved_context
                    .as_ref()
                    .map(|context| context.skill_ids.as_slice())
                    .unwrap_or(&[]);
                let oauth_pool = view.oauth_pool_ids(&inference.backend);
                let tenant_skills = sorted_skills_for_tenant(view, agent_tenant);
                let behavior_skills = gents_documents::skills::effective_skills(
                    &tenant_skills,
                    &agent_config.node_did,
                    skill_ids,
                )
                .into_iter()
                .cloned()
                .collect::<Vec<_>>();
                let factory: AgentFactory = Box::new(move |principal| {
                    agent_config_from_documents(
                        principal,
                        AgentDocumentInputs {
                            agent_config: &behavior_value,
                            node: configuration_node,
                            configuration_documents,
                            summary_inference_doc_ids,
                            context: resolved_context.as_ref(),
                            compaction,
                            compaction_inference: summary,
                            inference: &inference,
                            tool_selection,
                            agent_tools,
                            tool_ceiling: &tool_ceiling,
                            skills: behavior_skills,
                            oauth_pool,
                        },
                    )
                    .map_err(|error| AgentBuildError {
                        agent_did: agent_did.clone(),
                        error,
                    })
                });
                agent_factories.push(factory);
            }
            Err(error) => {
                unavailable_agents.insert(
                    agent_config.agent_did.clone(),
                    UnavailableAgent::new(error.code, error.detail.to_string())
                        .with_awaiting_first_probe(error.awaiting_first_probe),
                );
            }
        }
    }
    Ok((unavailable_agents, agent_factories))
}

fn ensure_inference_available(
    view: &DocumentRuntimeView,
    inference: &gents_inference::resolved::ResolvedInference,
    admission_configs: &RapidHashMap<String, gents_inference::admission::BackendAdmissionConfig>,
    measured_health: &RapidHashMap<
        String,
        gents_inference::backends::health::BackendHealthSnapshot,
    >,
) -> std::result::Result<(), AgentResolutionError> {
    use gents_inference::backends::provider::BackendProviderOauthExt;
    let scope = view.node.value.node_did.as_str();
    let backend = &inference.backend;
    let admission = admission_configs.get(&backend.backend_id).ok_or_else(|| {
        AgentResolutionError::new(
            AgentReadinessUnavailableReason::BackendNotConfigured,
            anyhow!("backend {} has no matching observation", backend.backend_id),
        )
    })?;
    let unavailable = match admission.availability() {
        BackendAvailability::Available => None,
        BackendAvailability::Disabled => Some(AgentReadinessUnavailableReason::BackendDisabled),
        BackendAvailability::ProbeNotHealthy | BackendAvailability::MeasuredUnhealthy => Some(
            measured_health
                .get(&backend.backend_id)
                .and_then(|health| health.state_for(backend))
                .and_then(|state| state.readiness_reason())
                .unwrap_or(AgentReadinessUnavailableReason::BackendTemporarilyUnavailable),
        ),
    };
    if admission.availability() != BackendAvailability::Disabled && backend.auth.uses_node_oauth() {
        let Some(provider) = backend.provider_kind.oauth_provider() else {
            return Err(AgentResolutionError::new(
                AgentReadinessUnavailableReason::CredentialsRequired,
                anyhow!("provider has no node OAuth adapter"),
            ));
        };
        if !view.has_oauth_broker {
            let pick = gents_inference::auth::credential::account_pick(&backend.auth).unwrap_or(
                gents_inference::auth::credential::AccountPick::Reference(None),
            );
            if !view.resolves_oauth_credential(provider, pick) {
                return Err(AgentResolutionError::new(
                    AgentReadinessUnavailableReason::CredentialsRequired,
                    anyhow!(
                        "backend {} requires enabled OAuthCredential for {scope}",
                        backend.backend_id
                    ),
                ));
            }
        }
    }
    if let Some(code) = unavailable {
        let mut error = AgentResolutionError::new(
            code,
            anyhow!(
                "backend {} is unavailable: {:?}",
                backend.backend_id,
                admission.availability()
            ),
        );
        error.awaiting_first_probe = admission.awaiting_first_probe()
            && code == AgentReadinessUnavailableReason::BackendTemporarilyUnavailable;
        return Err(error);
    }
    Ok(())
}

pub(super) fn collect_unresolved_behavior_references(
    view: &DocumentRuntimeView,
    tenant_id: &str,
    agent_config: &AgentDocument,
    settling: bool,
    details: &mut Vec<String>,
) {
    let scope = view.node.value.node_did.as_str();
    let check_profile = |id: &str, compaction| {
        if let Err(error) = select_inference_documents(view, tenant_id, id) {
            let sampling = matches!(error, InferenceSelectionError::Sampling(_));
            if wait_for_reference(sampling, compaction, settling) {
                return Err(error);
            }
        }
        Ok(())
    };
    let result: std::result::Result<(), InferenceSelectionError> = (|| {
        if agent_config.node_did != scope {
            return Err(anyhow!("agent owner mismatch").into());
        }
        check_profile(&agent_config.inference_profile_id, false)?;
        if let Some(id) = &agent_config.context_id {
            let context = owned_doc!(&view.contexts, tenant_id, id.as_str(), scope)?;
            if let Some(id) = &context.compaction_id {
                let compaction = owned_doc!(&view.compactions, tenant_id, id.as_str(), scope)?;
                if let Some(id) = &compaction.inference_profile_id {
                    check_profile(id, true)?;
                }
            }
            if let Some(id) = &context.tools_id {
                owned_doc!(&view.tools, tenant_id, id.as_str(), scope)?;
            }
            for id in &context.skill_ids {
                owned_doc!(&view.skills, tenant_id, id.as_str(), scope)?;
            }
        }
        Ok(())
    })();
    if let Err(error) = result {
        if !matches!(error, InferenceSelectionError::UnknownKind(_)) {
            details.push(format!("agent {}: {error:#}", agent_config.agent_did));
        }
    }
}

fn append_inference_selection(
    view: &DocumentRuntimeView,
    tenant_id: &str,
    inference: &gents_inference::resolved::ResolvedInference,
    documents: &mut Vec<gents_inference::resolved::SelectedConfigurationDocument>,
) -> Result<()> {
    use gents_inference::resolved::SelectedConfigurationDocument;
    macro_rules! append_scoped {
        ($map:expr, $id:expr, $collection:expr) => {{
            let record = $map
                .get_for_tenant(tenant_id, $id)
                .ok_or_else(|| anyhow!("resolved inference document disappeared"))?;
            documents.push(SelectedConfigurationDocument {
                collection: $collection,
                version: record
                    .version
                    .clone()
                    .ok_or_else(|| anyhow!("resolved configuration has no composite version"))?,
                doc_id: record.doc_id.clone(),
                logical_id: None,
            });
        }};
    }
    append_scoped!(
        view.inference_profiles,
        &inference.profile.profile_id,
        gents_store::collection::Collection::InferenceProfile
    );
    {
        let record = view
            .backends
            .get(&inference.backend.backend_id)
            .ok_or_else(|| anyhow!("resolved inference document disappeared"))?;
        documents.push(SelectedConfigurationDocument {
            collection: gents_store::collection::Collection::InferenceBackend,
            version: record
                .version
                .clone()
                .ok_or_else(|| anyhow!("resolved configuration has no composite version"))?,
            doc_id: record.doc_id.clone(),
            logical_id: None,
        });
    }
    if let Some(sampling) = &inference.sampling {
        append_scoped!(
            view.inference_sampling,
            &sampling.sampling_id,
            gents_store::collection::Collection::InferenceSampling
        );
    }
    if let Some(execution) = &inference.execution {
        append_scoped!(
            view.inference_execution,
            &execution.execution_id,
            gents_store::collection::Collection::InferenceExecution
        );
    }
    if let Some(retry) = &inference.retry_policy {
        append_scoped!(
            view.inference_retry_policies,
            &retry.retry_policy_id,
            gents_store::collection::Collection::InferenceRetryPolicy
        );
    }
    Ok(())
}

struct SelectedInferenceDocuments<'a> {
    profile: &'a gents_documents::InferenceProfile,
    backend: &'a gents_documents::InferenceBackend,
    sampling: Option<&'a gents_documents::InferenceSampling>,
    execution: Option<&'a gents_documents::InferenceExecution>,
    retry_policy: Option<&'a gents_documents::InferenceRetryPolicy>,
}

/// Resolves the documents one inference selection names, without judging
/// them: only a failure here can be repaired by a document arriving, so this
/// is what the control watcher's visibility gate may wait on; the deeper
/// validation in `resolve_inference` is reported per agent as an
/// `UnavailableAgent` instead of blocking.
fn select_inference_documents<'a>(
    view: &'a DocumentRuntimeView,
    tenant_id: &str,
    id: &str,
) -> std::result::Result<SelectedInferenceDocuments<'a>, InferenceSelectionError> {
    let scope = view.node.value.node_did.as_str();
    let profile = owned_doc!(&view.inference_profiles, tenant_id, id, scope)?;
    if let Some(kind) = view.unknown_kind_backends.get(&profile.backend_id) {
        return Err(UnknownKindBackend {
            backend_id: profile.backend_id.clone(),
            kind: kind.clone(),
        }
        .into());
    }
    let backend = owned_doc!(&view.backends, profile.backend_id.as_str(), scope)?;
    let execution = profile
        .execution_id
        .as_deref()
        .map(|id| owned_doc!(&view.inference_execution, tenant_id, id, scope))
        .transpose()?;
    let retry_policy = execution
        .and_then(|execution| execution.retry_policy_id.as_deref())
        .map(|id| owned_doc!(&view.inference_retry_policies, tenant_id, id, scope))
        .transpose()?;
    let sampling = profile
        .sampling_id
        .as_deref()
        .map(|id| owned_doc!(&view.inference_sampling, tenant_id, id, scope))
        .transpose()
        .map_err(InferenceSelectionError::Sampling)?;
    Ok(SelectedInferenceDocuments {
        profile,
        backend,
        sampling,
        execution,
        retry_policy,
    })
}

fn resolve_inference(
    view: &DocumentRuntimeView,
    tenant_id: &str,
    id: &str,
) -> std::result::Result<gents_inference::resolved::ResolvedInference, InferenceResolveError> {
    let selected = select_inference_documents(view, tenant_id, id).map_err(anyhow::Error::from)?;
    let profile = selected.profile.clone();
    let backend = selected.backend.clone();
    if profile.model_name.trim().is_empty() && !backend.enabled {
        return Err(UnselectedDisabledBackend {
            backend_id: backend.backend_id,
        }
        .into());
    }
    if profile.model_name.trim().is_empty() {
        return Err(anyhow!("profile {} has no model selection", profile.profile_id).into());
    }
    let sampling = selected.sampling.cloned();
    let execution = selected.execution.cloned();
    let retry_policy = selected.retry_policy.cloned();
    let advertised_model = gents_inference::resolved::advertised_model_for_profile(
        &backend,
        &profile,
        view.backend_observations.get(&backend.backend_id),
    )?;
    let resolved = gents_inference::resolved::ResolvedInference {
        backend,
        profile,
        sampling,
        execution,
        retry_policy,
        advertised_model,
    };
    resolved.backend.validate()?;
    resolved.profile.validate()?;
    if let Some(sampling) = &resolved.sampling {
        sampling.validate()?;
    }
    if let Some(execution) = &resolved.execution {
        execution.validate()?;
    }
    if let Some(retry) = &resolved.retry_policy {
        retry.validate()?;
    }
    resolved.context_window()?;
    resolved.max_turns()?;
    resolved.sampling_config()?;
    Ok(resolved)
}

// Skills are the one value vector embedded in ResolvedAgent's Debug value;
// canonicalize before both prompt construction and fingerprinting.
pub(super) fn sorted_skills_for_tenant(
    view: &DocumentRuntimeView,
    tenant_id: &str,
) -> Vec<gents_documents::skills::Skill> {
    let mut skills = view
        .skills
        .values_for_tenant(tenant_id)
        .map(|record| skill_from_document(&record.value))
        .collect::<Vec<_>>();
    skills.sort_by(|left, right| left.skill_id.cmp(&right.skill_id));
    skills
}

fn skill_from_document(doc: &gents_documents::SkillDocument) -> gents_documents::skills::Skill {
    gents_documents::skills::Skill {
        skill_id: doc.skill_id.clone(),
        node_did: doc.node_did.clone(),
        name: doc.name.clone().unwrap_or_default(),
        description: doc.description.clone().unwrap_or_default(),
        instructions: doc.instructions.clone().unwrap_or_default(),
        source_directory: doc.source_directory.clone(),
        tool_refs: doc.tool_refs.clone(),
        covers: doc.covers.clone(),
        display_name: doc.display_name.clone(),
        enabled: doc.enabled,
    }
}
