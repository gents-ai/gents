use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;

use super::{auxiliary_tasks, AgentDaemon, AgentDaemonInit};
use gents_inference::compaction::{ProviderReductionEngine, ReductionEngine, ReductionOptions};
use gents_loop::provider::ProviderModel;

impl<M> AgentDaemon<M>
where
    M: ProviderModel,
{
    pub(in crate::runtime::agent) fn new(init: AgentDaemonInit<M>) -> Result<Self> {
        let AgentDaemonInit {
            node,
            agent_config,
            tool_config,
            provider_family,
            model,
            preamble,
            loop_tools,
            prompt_builder,
            hook_failure_policy,
            rendered_request_capture_factory,
            background_tool_registry,
            background_execution_registry,
            startup_barrier,
            runtime_status,
            slot_generation,
            request_admission,
        } = init;
        let mut compaction_config = crate::turn::completion_factory::loop_config(
            agent_config.as_ref(),
            preamble.clone(),
            0,
            gents_inference::rendered_request::CaptureScopeKind::Compaction,
        );
        compaction_config.max_turns = 1;
        let compactor = Arc::new(ProviderReductionEngine::new(
            model.clone(),
            compaction_config,
        ));
        let compaction_options =
            gents_inference::compaction::reduction_options_for_agent(&agent_config)?;

        Ok(Self {
            node,
            backend_health: None,
            agent_config,
            tool_config,
            provider_family: provider_family.clone(),
            replay_issuer: None,
            account_hops: 0,
            compaction_provider_family: provider_family,
            model,
            preamble,
            loop_tools,
            prompt_builder,
            compactor,
            compaction_options,
            hook_failure_policy,
            rendered_request_capture_factory,
            background_tool_registry,
            background_execution_registry,
            inference_observations: Default::default(),
            remote_tools: None,
            job_tools: Default::default(),
            job_driver: None,
            output_obligations: Arc::new(Vec::new()),
            startup_barrier,
            runtime_status,
            slot_generation,
            operator_tool_root: None,
            sandbox_denied_paths: Vec::new(),
            approval_home: None,
            request_admission,
            root_execution_guard: None,
            tool_rebinding: None,
            auxiliary_tasks: auxiliary_tasks::AuxiliaryTasks::default(),
            #[cfg(test)]
            driven_deadline: None,
        })
    }

    /// The request deadline of every drive is reached when `cut` is
    /// notified, not by the clock: a test drives the cut once it has observed
    /// the steps the cut must follow (TLA+ `WallClockBound` `"driven"`).
    #[cfg(test)]
    pub(in crate::runtime::agent) fn with_driven_deadline(
        mut self,
        cut: Arc<nuclei::sync::Notify>,
    ) -> Self {
        self.driven_deadline = Some(cut);
        self
    }

    #[cfg(test)]
    pub(in crate::runtime::agent) fn driven_deadline(&self) -> Option<&nuclei::sync::Notify> {
        self.driven_deadline.as_deref()
    }

    #[cfg(not(test))]
    pub(in crate::runtime::agent) fn driven_deadline(&self) -> Option<&nuclei::sync::Notify> {
        None
    }

    pub(in crate::runtime::agent) fn with_inference_observations(
        mut self,
        registry: gents_inference::inference_observation::InferenceObservationRegistry,
    ) -> Self {
        self.inference_observations = registry;
        self
    }

    pub(in crate::runtime::agent) fn with_backend_health(
        mut self,
        health: gents_inference::backends::health::BackendHealthMap,
    ) -> Self {
        self.backend_health = Some(health);
        self
    }

    pub(in crate::runtime::agent) fn with_compactor(
        mut self,
        compactor: Arc<dyn ReductionEngine>,
        provider_family: String,
    ) -> Self {
        self.compactor = compactor;
        self.compaction_provider_family = Some(provider_family);
        self
    }

    pub(in crate::runtime::agent) fn with_replay_issuer(
        mut self,
        issuer: Option<gents_loop::claude_messages_body::ReplayIssuer>,
    ) -> Self {
        self.replay_issuer = issuer;
        self
    }

    pub(in crate::runtime::agent) fn with_account_hops(mut self, account_hops: u32) -> Self {
        self.account_hops = account_hops;
        self
    }

    pub(in crate::runtime::agent) fn with_operator_tool_root(
        mut self,
        root: Option<PathBuf>,
    ) -> Self {
        self.request_admission = self.request_admission.with_operator_tool_root(root.clone());
        self.operator_tool_root = root;
        self
    }

    pub(in crate::runtime::agent) fn with_sandbox_denied_paths(
        mut self,
        paths: Vec<PathBuf>,
    ) -> Self {
        self.sandbox_denied_paths = paths;
        self
    }

    pub(in crate::runtime::agent) fn with_approval_home(mut self, home: Option<PathBuf>) -> Self {
        self.approval_home = home;
        self
    }

    pub(in crate::runtime::agent) fn with_root_execution_guard(
        mut self,
        guard: Option<gents_session::surface_root::root_admission::RootExecutionGuard>,
    ) -> Self {
        self.root_execution_guard = guard;
        self
    }

    /// Lets a request whose config call commits its own Tools rebind to the
    /// generation holding the change from its next turn.
    pub(in crate::runtime::agent) fn with_tool_rebinding(
        mut self,
        source: super::RebindingSource,
    ) -> Self {
        self.tool_rebinding = Some(source);
        self
    }

    pub(in crate::runtime::agent) fn with_tool_surface_runtime_policy(
        self,
        guard: Option<gents_session::surface_root::root_admission::RootExecutionGuard>,
        operator_root: Option<PathBuf>,
    ) -> Self {
        self.with_root_execution_guard(guard)
            .with_operator_tool_root(operator_root)
    }

    /// The Claude request context a compaction summary call carries, when the backend is Claude's.
    pub(in crate::runtime::agent) async fn compaction_provider_params(
        &self,
        request: &gents_protocol::row::AgentRequest,
    ) -> Result<Option<serde_json::Value>> {
        let context = crate::claude_request_context::for_request(
            &gents_store::config_client::ConfigAccess::local_as(
                self.node.clone(),
                identity::Did::new(request.agent_did.clone())?,
            ),
            &self.agent_config,
            request,
            gents_claude::origin::Kind::Compaction,
        )
        .await?;
        context
            .as_ref()
            .map(crate::claude_request_context::compaction_params)
            .transpose()
    }

    pub(in crate::runtime::agent) fn compaction_options_for_request(
        &self,
        deadline: Option<chrono::DateTime<chrono::Utc>>,
        aggregate_token_budget: Option<crate::runtime::agent::loop_stream::AggregateTokenBudget>,
        sampling_seed: Option<i64>,
        context_calibration: crate::turn::provider_input::budget::ContextCalibration,
        provider_params: Option<serde_json::Value>,
    ) -> ReductionOptions {
        ReductionOptions {
            deadline,
            aggregate_token_budget,
            sampling_seed,
            provider_params,
            context_calibration: Some(context_calibration),
            ..self.compaction_options.clone()
        }
    }

    pub(in crate::runtime::agent) fn with_remote_tools(
        mut self,
        tools: Option<gents_documents::RemoteTools>,
    ) -> Self {
        self.remote_tools = tools;
        self
    }

    pub(in crate::runtime::agent) fn with_job_tools(
        mut self,
        job_tools: rapidhash::RapidHashMap<String, gents_toolcalls::background::job::JobBinding>,
    ) -> Self {
        self.job_tools = job_tools;
        self
    }

    pub(in crate::runtime::agent) fn with_job_driver(
        mut self,
        driver: Arc<gents_toolcalls::background::job::driver::JobDriver>,
    ) -> Self {
        self.job_driver = Some(driver);
        self
    }

    pub(in crate::runtime::agent) fn with_output_obligations(
        mut self,
        obligations: Vec<(String, gents_documents::WriteToolOutputObligation)>,
    ) -> Self {
        self.output_obligations = Arc::new(obligations);
        self
    }
}
