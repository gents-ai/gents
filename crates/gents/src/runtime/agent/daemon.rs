use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use gents_loop::provider::DynProviderModel;
#[cfg(test)]
use gents_loop::provider::ProviderModel;
use nuclei::task::JoinError;

/// Tracing target of the daemon's request interruption events; tests observe it by this name.
pub(crate) const TRACING_TARGET: &str = module_path!();

mod attachment_source;
mod auxiliary_tasks;
mod construction;
#[cfg(test)]
mod enrollment_claim_boundary_tests;
#[cfg(test)]
mod failure_reason_tests;
mod in_flight_selection;
mod inference;
mod owned_work;
mod process;
mod request;
#[cfg(test)]
mod request_context_tests;
mod run;
#[cfg(test)]
mod task_hook_tests;
mod terminal;
mod title;
mod tool_rebinding;
pub(in crate::runtime::agent) use tool_rebinding::RebindingSource;
mod wake_input;

#[derive(Debug, thiserror::Error)]
#[error("graceful shutdown could not confirm received provider output was retained: {reason}")]
pub(super) struct ShutdownDrainFailure {
    pub(super) reason: String,
}

impl ShutdownDrainFailure {
    fn occurs_in(error: &anyhow::Error) -> bool {
        error
            .chain()
            .any(|cause| cause.downcast_ref::<Self>().is_some())
    }
}

use super::runtime::StartupBarrier;
use crate::turn::prompt::LayeredPromptBuilder;
use gents_inference::compaction::{ReductionEngine, ReductionOptions};
use gents_inference::resolved::ResolvedAgent;
use gents_observe::observe::runtime_trace::{
    record_current_claim_outcome, record_current_request_outcome,
};
use gents_protocol::row::AgentRequest;
use gents_toolcalls::call::hook::FailurePolicy;

/// Task hooks and workspace write/integration effects must finish before their
/// request terminalizes; only requests without such effects may finish inside
/// the steering gate.
fn permits_natural_finish(request: &AgentRequest, task_owned: bool) -> bool {
    !task_owned
        && gents_session::request::lifecycle::queue::heads_user_turn(request)
        && (request
            .workspace_id
            .as_deref()
            .is_none_or(|id| id.trim().is_empty())
            || request
                .workspace_authority
                .as_deref()
                .and_then(|authority| {
                    gents_session::command_policy::WorkspaceAuthority::parse(authority).ok()
                })
                == Some(gents_session::command_policy::WorkspaceAuthority::ReadOnly))
}

/// Authenticate the exact durable request immediately before claim so a stale
/// queued snapshot never reaches provider execution.
pub(crate) async fn verify_request_at_claim_boundary(
    verifier: &gents_session::request::admission::AgentRequestAdmissionVerifier,
    node: Arc<defra_node::Node>,
    agent_identity: &dyn gents_store::identity::NodeIdentity,
    request: AgentRequest,
) -> Option<(
    AgentRequest,
    Option<gents_session::request::admission::ClientClaimAdmission>,
)> {
    let agent_did = agent_identity.did();
    match verifier
        .verify_fresh_for_claim_with_identity(&request, agent_identity)
        .await
    {
        Ok(verified) => Some(verified),
        Err(error) if error.is_denied() => {
            let reason = format!("request admission denied: {error:#}");
            record_current_claim_outcome("admission_denied");
            record_current_request_outcome("admission_denied");
            if let Err(persist_error) =
                gents_session::request::admission::terminalize_pending_request_rejection(
                    &node,
                    &request.doc_id,
                    &request.node_did,
                    agent_did,
                    agent_identity,
                    &reason,
                    "terminalize_request_admission_rejection",
                )
                .await
            {
                tracing::error!(
                    request_id = %request.request_id,
                    error = %persist_error,
                    "failed to terminalize rejected AgentRequest after bounded retries"
                );
            }
            None
        }
        Err(error) => {
            record_current_claim_outcome("admission_unavailable");
            record_current_request_outcome("admission_retry");
            tracing::warn!(
                request_id = %request.request_id,
                error = %gents_protocol::failure_text::BoundedErrorChain(&error),
                "request admission authority is temporarily unavailable; leaving request pending"
            );
            None
        }
    }
}

pub(super) struct AgentDaemon {
    node: Arc<defra_node::Node>,
    backend_health: Option<gents_inference::backends::health::BackendHealthMap>,
    agent_config: Arc<ResolvedAgent>,
    tool_config: Arc<gents_tools::surface::AgentToolSurfaceConfig>,
    provider_family: Option<String>,
    replay_issuer: Option<gents_loop::claude_messages_body::ReplayIssuer>,
    account_hops: u32,
    compaction_provider_family: Option<String>,
    model: Arc<dyn DynProviderModel>,
    preamble: String,
    loop_tools: Arc<Vec<Box<dyn gents_loop::tool::ToolDyn>>>,
    prompt_builder: LayeredPromptBuilder,
    compactor: Arc<dyn ReductionEngine>,
    compaction_options: ReductionOptions,
    hook_failure_policy: FailurePolicy,
    rendered_request_capture_factory:
        Option<gents_inference::rendered_request::RenderedRequestCaptureFactory>,
    background_tool_registry: gents_toolcalls::call::hook::BackgroundToolRegistry,
    background_execution_registry:
        gents_toolcalls::call::hook::background_executions::BackgroundExecutionRegistry,
    inference_observations: gents_inference::inference_observation::InferenceObservationRegistry,
    remote_tools: Option<gents_documents::RemoteTools>,
    job_tools: rapidhash::RapidHashMap<String, gents_toolcalls::background::job::JobBinding>,
    job_driver: Option<Arc<gents_toolcalls::background::job::driver::JobDriver>>,
    output_obligations: Arc<Vec<(String, gents_documents::WriteToolOutputObligation)>>,
    startup_barrier: Arc<StartupBarrier>,
    runtime_status: crate::runtime::status::RuntimeStatusHandle,
    slot_generation: u64,
    operator_tool_root: Option<PathBuf>,
    sandbox_denied_paths: Vec<PathBuf>,
    approval_home: Option<PathBuf>,
    request_admission: gents_session::request::admission::AgentRequestAdmissionVerifier,
    auxiliary_tasks: auxiliary_tasks::AuxiliaryTasks,
    root_execution_guard: Option<gents_session::surface_root::root_admission::RootExecutionGuard>,
    tool_rebinding: Option<RebindingSource>,
    #[cfg(test)]
    driven_deadline: Option<Arc<nuclei::sync::Notify>>,
}

enum HandleRequestOutcome {
    Completed,
    FailedAfterResponse(anyhow::Error),
    /// The provider stayed unavailable through the transport budget; the
    /// request may wait for it instead of failing.
    BackendUnavailable(anyhow::Error),
    /// The selected provider configuration is unavailable; the request pauses
    /// and may resume on the Agent's reconciled backend once restored.
    ConfigurationUnavailable(anyhow::Error),
    /// A transient store failure (timeout, abandonment, or contention) stopped
    /// execution; the request pauses in a resumable wait instead of failing.
    StoreUnavailable(anyhow::Error),
    /// Graceful runtime shutdown stopped execution after durable partial-turn
    /// drain; the request parks for the next process to resume (or fails
    /// honestly if parking is refused, e.g. while a foreground tool is active).
    Shutdown(anyhow::Error),
    Interrupted(RequestInterruptionSource),
}

#[derive(Clone, Copy)]
enum RequestInterruptionSource {
    Claimed,
    Preparation,
    Inference,
    TaskHook,
}

impl RequestInterruptionSource {
    fn as_str(self) -> &'static str {
        match self {
            Self::Claimed => "claimed",
            Self::Preparation => "preparation",
            Self::Inference => "mid_flight",
            Self::TaskHook => "task_hook",
        }
    }
}

fn auxiliary_task_join_result(joined: std::result::Result<Result<()>, JoinError>) -> Result<()> {
    match joined {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) if ShutdownDrainFailure::occurs_in(&error) => Err(error),
        Ok(Err(error)) => {
            tracing::warn!(error = %gents_protocol::failure_text::BoundedErrorChain(error.as_ref()), "failed to resume owned auxiliary request");
            Ok(())
        }
        Err(error) => Err(anyhow::anyhow!("owned auxiliary task join failed: {error}")),
    }
}

fn managed_agent_access(
    node: &Arc<defra_node::Node>,
    agent_config: &ResolvedAgent,
    agent_did: &str,
) -> Result<gents_store::config_client::ConfigAccess> {
    Ok(
        gents_store::config_client::ConfigAccess::local_managed_agent(
            node.clone(),
            identity::Did::new(agent_did)?,
            agent_config.agent_identity.as_ref(),
        )?,
    )
}

pub(super) struct AgentDaemonInit {
    pub(super) node: Arc<defra_node::Node>,
    pub(super) agent_config: Arc<ResolvedAgent>,
    pub(super) tool_config: Arc<gents_tools::surface::AgentToolSurfaceConfig>,
    pub(super) provider_family: Option<String>,
    pub(super) model: Arc<dyn DynProviderModel>,
    pub(super) preamble: String,
    pub(super) loop_tools: Arc<Vec<Box<dyn gents_loop::tool::ToolDyn>>>,
    pub(super) prompt_builder: LayeredPromptBuilder,
    pub(super) hook_failure_policy: FailurePolicy,
    pub(super) rendered_request_capture_factory:
        Option<gents_inference::rendered_request::RenderedRequestCaptureFactory>,
    pub(super) background_tool_registry: gents_toolcalls::call::hook::BackgroundToolRegistry,
    pub(super) background_execution_registry:
        gents_toolcalls::call::hook::background_executions::BackgroundExecutionRegistry,
    pub(super) startup_barrier: Arc<StartupBarrier>,
    pub(super) runtime_status: crate::runtime::status::RuntimeStatusHandle,
    pub(super) slot_generation: u64,
    pub(super) request_admission: gents_session::request::admission::AgentRequestAdmissionVerifier,
}

#[cfg(test)]
impl AgentDaemonInit {
    pub(super) fn for_test<M>(
        node: &Arc<defra_node::Node>,
        agent_config: Arc<ResolvedAgent>,
        model: M,
    ) -> Self
    where
        M: ProviderModel,
    {
        let prompt_builder = LayeredPromptBuilder::for_agent(
            &agent_config.system_prompt,
            &agent_config.agent_did,
            &[],
            false,
            &[],
        );
        Self {
            node: node.clone(),
            tool_config: Arc::default(),
            provider_family: None,
            model: Arc::new(model),
            preamble: prompt_builder.preamble().to_string(),
            loop_tools: Arc::default(),
            prompt_builder,
            hook_failure_policy: FailurePolicy::default(),
            rendered_request_capture_factory: Some(
                gents_inference::rendered_request::defra_rendered_request_capture_factory_for_agent(
                    node.clone(),
                    agent_config.agent_identity.as_ref(),
                )
                .unwrap(),
            ),
            background_tool_registry: Default::default(),
            background_execution_registry: Default::default(),
            startup_barrier: Arc::new(StartupBarrier::ready_for_test()),
            runtime_status: crate::runtime::status::RuntimeStatusHandle::new(
                node.clone(),
                agent_config.node_did().to_string(),
            ),
            slot_generation: 1,
            request_admission: gents_session::request::admission::AgentRequestAdmissionVerifier::new(
                node.clone(),
                agent_config.node_identity().clone(),
                gents_store::test_support::no_enrollment_authority(),
            ),
            agent_config,
        }
    }
}
