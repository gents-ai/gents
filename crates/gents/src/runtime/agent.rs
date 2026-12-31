use rapidhash::RapidHashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use defra_node::Node as EmbeddedNode;
use nuclei::sync::watch;

use crate::runtime::agent::retry::RetryPolicy;
use gents_automation::triggers::runtime_snapshot::{ResolvedRuntimeSnapshot, UnavailableAgent};
use gents_automation::triggers::snapshot_observer::RuntimeSnapshotObserver;
use gents_documents::inference_defaults::{
    DEFAULT_DEADLINE_DURATION_SECS, DEFAULT_STREAM_LIVENESS_TIMEOUT_SECS,
};
use gents_documents::AgentToolConfig;
use gents_inference::backends::health::{BackendHealthMap, BackendProberOptions};
use gents_inference::backends::registry::backend_fields;
use gents_inference::resolved::{
    ResolvedAgent, DEFAULT_PROVIDER_IDLE_TIMEOUT_SECS, DEFAULT_STREAM_BATCH_MS,
    DEFAULT_TITLE_TIMEOUT_SECS,
};
use gents_session::mcp::health::HealthCheckerOptions;
use gents_session::mcp::pool::McpPool;
use gents_session::surface_root::selection::ResolvedToolSelection;
use gents_store::identity::{NodeIdentity, RuntimeNode};
use gents_toolcalls::call::hook::background_executions::BackgroundExecutionRegistry;
use gents_toolcalls::call::hook::FailurePolicy;
use gents_tools::surface::{AgentToolSurfaceConfig, AgentWithTools, ToolCeiling};

mod builder;
pub(crate) mod daemon;
pub(crate) mod document_view;
pub mod inference_read;
pub(crate) mod loop_stream;
pub(crate) mod output_obligation;
pub(crate) mod principal_assembly;
mod reconcile;
pub mod retry;
mod runtime;
pub mod session_commands;
pub mod session_input_edit;
pub(crate) mod stream_processor;
#[cfg(test)]
mod supervision;
#[cfg(test)]
mod tests;
pub(crate) mod worker_capacity;

pub(crate) use principal_assembly::assemble_node_and_agents;
pub(crate) use principal_assembly::AgentBuildError;
#[cfg(test)]
pub(crate) use reconcile::next_generation;
#[cfg(test)]
pub(crate) use reconcile::SlotFailurePolicy;

pub(crate) use builder::AgentFactory;
#[cfg(test)]
pub(crate) use builder::PendingAgent;
pub use builder::{AgentBuilder, GentsBuilder};
#[cfg(test)]
#[cfg(test)]
pub(crate) async fn process_owned_request_with_model_for_test<M>(
    node: Arc<EmbeddedNode>,
    agent_config: Arc<ResolvedAgent>,
    tool_surface: Arc<gents_tools::surface::ToolSurface>,
    tool_runtime: &gents_tools::surface::ToolRuntimeContext,
    model: M,
    request: gents_protocol::row::AgentRequest,
) -> anyhow::Result<()>
where
    M: gents_loop::provider::ProviderModel,
{
    let allowed_targets =
        gents_tools::surface::resolve_agent_target_descriptions(tool_surface.as_ref());
    let prompt_builder = crate::turn::prompt::LayeredPromptBuilder::new(
        agent_config.as_ref(),
        &tool_surface,
        &allowed_targets,
    );
    let preamble = prompt_builder.preamble().to_string();
    let tool_runtime = tool_runtime.for_agent(&agent_config);
    let loop_tools = Arc::new(tool_surface.build_tools(&tool_runtime).await?);
    let runtime_status = crate::runtime::status::RuntimeStatusHandle::new(
        node.clone(),
        agent_config.node_did().to_string(),
    );
    let request_admission = gents_session::request::admission::AgentRequestAdmissionVerifier::new(
        node.clone(),
        agent_config.node_identity().clone(),
        gents_store::test_support::no_enrollment_authority(),
    );
    let mut daemon = daemon::AgentDaemon::new(daemon::AgentDaemonInit {
        node: node.clone(),
        tool_config: Arc::new(Default::default()),
        agent_config: agent_config.clone(),
        provider_family: None,
        model: Arc::new(model),
        preamble,
        loop_tools,
        prompt_builder,
        hook_failure_policy: FailurePolicy::default(),
        rendered_request_capture_factory: Some(
            gents_inference::rendered_request::defra_rendered_request_capture_factory_for_agent(
                node.clone(),
                agent_config.agent_identity.as_ref(),
            )?,
        ),
        background_tool_registry: gents_toolcalls::call::hook::BackgroundToolRegistry::default(),
        background_execution_registry:
            gents_toolcalls::call::hook::background_executions::BackgroundExecutionRegistry::default(),
        startup_barrier: Arc::new(runtime::StartupBarrier::ready_for_test()),
        runtime_status,
        slot_generation: 1,
        request_admission,
    })?
    .with_tool_surface_runtime_policy(tool_surface.root_execution_guard().cloned(), None)
    .with_approval_home(tool_runtime.plugin_home().map(std::path::Path::to_path_buf));
    let (_shutdown_tx, shutdown_rx) = watch::channel(false);
    daemon.process_request(request, shutdown_rx).await?;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ProcessLifecycleState {
    Uninitialized,
    Recovering,
    Ready,
    ShuttingDown,
    Shutdown,
}

impl ProcessLifecycleState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Uninitialized => "uninitialized",
            Self::Recovering => "recovering",
            Self::Ready => "ready",
            Self::ShuttingDown => "shuttingDown",
            Self::Shutdown => "shutdown",
        }
    }
}

pub trait ProcessLifecycleObserver: Send + Sync {
    fn on_process_state_change(&self, state: ProcessLifecycleState);
}

#[derive(Clone, Default)]
pub struct DocumentRuntimeOptions {
    pub backend_admission: Option<gents_store::local::backend_protection::BackendAdmission>,
    pub tool_ceiling: ToolCeiling,
    pub mcp_pool: Option<McpPool>,
    pub local_hostname: Option<String>,
    pub local_subnet: Option<String>,
    pub advertised_graphql_url: Option<String>,
    pub retry_policy: RetryPolicy,
    pub hook_failure_policy: FailurePolicy,
    pub health_checker_options: HealthCheckerOptions,
    pub backend_prober_options: BackendProberOptions,
    pub p2p_intervals: gents_p2p::p2p_reconcile::intervals::P2pIntervals,
    pub p2p_network_id: Option<String>,
    /// The host sends tracing to the system log (`gents server --system-log`),
    /// so operator-local startup diagnostics are mirrored to stderr.
    pub system_log: bool,
    /// The pack registry Agents' pack commands resolve from
    /// (`gents server --registry`); `None` is the public registry.
    pub registry_url: Option<String>,
    pub backend_health: Option<BackendHealthMap>,
    pub process_state_observer: Option<Arc<dyn ProcessLifecycleObserver>>,
    pub runtime_snapshot_observer: Option<Arc<dyn RuntimeSnapshotObserver>>,
    #[doc(hidden)]
    pub startup_build_failure_observer:
        Option<Arc<dyn crate::runtime::startup_readiness::StartupBuildFailureObserver>>,
    pub startup_readiness: crate::runtime::startup_readiness::StartupReadinessOptions,
    pub prior_run_observation: Option<gents_protocol::startup_recovery::PriorRunObservation>,
    /// When `true`, run only startup recovery sweeps and cleanup without
    /// opening request admission or spawning agents, triggers, cron, MCP, or
    /// pack services.
    pub recovery_mode: bool,
    pub plugin_home: Option<PathBuf>,
    pub native_executables: gents_tools::native::NativeExecutables,
    pub oauth_broker: Option<gents_inference::auth::credential::OAuthBrokerClient>,
    #[cfg(test)]
    pub(crate) router_dispatch_probe: Option<nuclei::sync::mpsc::UnboundedSender<String>>,
    #[cfg(test)]
    pub(crate) router_stopped_probe: Option<nuclei::sync::watch::Sender<bool>>,
    #[cfg(test)]
    pub(crate) router_restart_policy:
        Option<crate::runtime::agent::runtime::router::supervision::RestartPolicy>,
}

impl DocumentRuntimeOptions {
    #[must_use]
    pub fn with_oauth_broker(
        mut self,
        broker: Option<gents_inference::auth::credential::OAuthBrokerClient>,
    ) -> Self {
        self.oauth_broker = broker;
        self
    }
}

#[derive(Clone)]
pub(crate) struct DocumentResolveContext {
    pub(crate) identity: Arc<dyn NodeIdentity>,
    pub(crate) tool_ceiling: ToolCeiling,
    pub(crate) backend_health: BackendHealthMap,
    pub(crate) plugins: Arc<gents_plugin_exec::executor::PluginExecutor>,
}

impl DocumentResolveContext {
    #[cfg(test)]
    pub(crate) fn for_tests(
        identity: Arc<dyn NodeIdentity>,
        tool_ceiling: ToolCeiling,
        backend_health: BackendHealthMap,
    ) -> Self {
        Self {
            identity,
            tool_ceiling,
            backend_health,
            plugins: Arc::default(),
        }
    }
}

#[derive(Clone)]
pub struct Gents {
    backend_admission: gents_store::local::backend_protection::BackendAdmission,
    usage_cache: Arc<gents_inference::usage_observation::UsageCache>,
    node: Arc<EmbeddedNode>,
    runtime_node: Arc<RuntimeNode>,
    agents: Vec<AgentWithTools>,
    unavailable_agents: RapidHashMap<String, UnavailableAgent>,
    document_runtime_context: Option<DocumentResolveContext>,
    mcp_pool: McpPool,
    local_hostname: String,
    local_subnet: Option<String>,
    advertised_graphql_url: Option<String>,
    retry_policy: RetryPolicy,
    hook_failure_policy: FailurePolicy,
    background_execution_registry: BackgroundExecutionRegistry,
    inference_observations: gents_inference::inference_observation::InferenceObservationRegistry,
    health_checker_options: HealthCheckerOptions,
    backend_prober_options: BackendProberOptions,
    p2p_intervals: gents_p2p::p2p_reconcile::intervals::P2pIntervals,
    p2p_network_id: String,
    system_log: bool,
    registry_url: Option<String>,
    backend_health: BackendHealthMap,
    storage_fault: crate::runtime::storage_fault::StorageFaultObservation,
    process_state_observer: Option<Arc<dyn ProcessLifecycleObserver>>,
    runtime_snapshot_observer: Option<Arc<dyn RuntimeSnapshotObserver>>,
    startup_build_failure_observer:
        Option<Arc<dyn crate::runtime::startup_readiness::StartupBuildFailureObserver>>,
    startup_readiness: crate::runtime::startup_readiness::StartupReadinessOptions,
    prior_run_observation: Option<gents_protocol::startup_recovery::PriorRunObservation>,
    recovery_mode: bool,
    startup_recovery:
        Arc<std::sync::RwLock<Option<gents_protocol::startup_recovery::StartupRecoveryReport>>>,
    #[cfg(test)]
    router_dispatch_probe: Option<nuclei::sync::mpsc::UnboundedSender<String>>,
    #[cfg(test)]
    router_stopped_probe: Option<nuclei::sync::watch::Sender<bool>>,
    #[cfg(test)]
    router_restart_policy:
        Option<crate::runtime::agent::runtime::router::supervision::RestartPolicy>,
    rendered_request_capture_factory:
        Option<gents_inference::rendered_request::RenderedRequestCaptureFactory>,
    enrollment_authority:
        Arc<std::sync::RwLock<Option<gents_p2p::p2p_reconcile::EnrollmentAuthorityHandle>>>,
    operator_tool_root: Option<PathBuf>,
    sandbox_denied_paths: Vec<PathBuf>,
    plugins: Arc<gents_plugin_exec::executor::PluginExecutor>,
    native_executables: gents_tools::native::NativeExecutables,
}

pub(crate) fn plugin_executor(
    home: Option<PathBuf>,
    models: gents_pack::plugin::model_binding::AccessModels<
        gents_store::config_client::ConfigAccess,
    >,
    actor_calls: Option<Arc<gents_pack::actor::PackActorCallRouter>>,
) -> gents_plugin_exec::executor::PluginExecutor {
    let edge = models
        .0
        .local_node()
        .and_then(|node| gents_store::edge_runtime::node_edge(node));
    let mut executor =
        gents_plugin_exec::executor::PluginExecutor::new(home).with_models(Arc::new(models));
    if let Some(edge) = edge {
        executor = executor.with_edge(edge);
    }
    if let Some(router) = actor_calls {
        executor = executor.with_actor_calls(router);
    }
    executor
}

impl Gents {
    pub fn builder() -> GentsBuilder {
        GentsBuilder::new()
    }

    pub async fn from_default_agent_documents(
        node: Arc<EmbeddedNode>,
        identity: Arc<dyn NodeIdentity>,
        options: DocumentRuntimeOptions,
    ) -> anyhow::Result<Self> {
        if node.node_identity_did().is_none() {
            anyhow::bail!(
                "Gents runtime requires an EmbeddedNode configured with a node signing DID"
            );
        }
        if let Some(url) = &options.advertised_graphql_url {
            gents_p2p::p2p_reconcile::endpoint::validate_advertised_graphql_url(url)?;
        }
        let backend_admission = options
            .backend_admission
            .clone()
            .context("fresh backend protection provenance is required")?;
        backend_admission.validate(&node).await?;
        gents_store::schema::catalog::ensure_runtime_owned(node.clone()).await?;
        let backend_health = options.backend_health.clone().unwrap_or_default();
        let plugin_models = gents_pack::plugin::model_binding::AccessModels(
            gents_store::config_client::ConfigAccess::local(node.clone()),
        );
        let actor_calls =
            gents_store::node_extension::attached::<gents_pack::actor::PackActorCallRouter>(&node);
        let usage_cache = Arc::default();
        let plugins = Arc::new(
            plugin_executor(options.plugin_home, plugin_models, actor_calls)
                .with_model_usage(Arc::clone(&usage_cache)),
        );
        gents_inference::auth::credential::attach_node_oauth_broker(&node, options.oauth_broker);
        let document_runtime_context = DocumentResolveContext {
            identity: identity.clone(),
            tool_ceiling: options.tool_ceiling.clone(),
            backend_health: backend_health.clone(),
            plugins: plugins.clone(),
        };
        let resolved_snapshot = {
            let max_store_retries = options
                .retry_policy
                .max_retries
                .max(runtime::tool_surface_failure::STARTUP_INITIAL_STORE_MIN_RETRIES);
            let mut attempt = 0u32;
            loop {
                match resolve_document_runtime_snapshot(&node, &document_runtime_context).await {
                    Ok(snapshot) => break snapshot,
                    Err(error)
                        if gents_store::config_client::is_transient_store_failure_in(
                            error.as_ref(),
                        ) && attempt < max_store_retries =>
                    {
                        let delay = options.retry_policy.delay_for_attempt(attempt);
                        tracing::warn!(
                            attempt = attempt + 1,
                            max_retries = max_store_retries,
                            delay_ms = delay.as_millis() as u64,
                            error = %gents_protocol::error_chain::ErrorChain(error.as_ref()),
                            "transient store failure while resolving initial document runtime snapshot; retrying"
                        );
                        attempt += 1;
                        nuclei::time::sleep(delay).await;
                    }
                    Err(error) => return Err(error),
                }
            }
        };
        let runtime_node = resolved_snapshot
            .node
            .clone()
            .context("resolved document runtime snapshot is missing its node owner")?;
        let default_agent_did = runtime_node.default_agent_did.clone();
        let mut agents = match resolved_snapshot.agents_with_tools() {
            Ok(agents) => agents,
            Err(error) if options.recovery_mode => {
                tracing::warn!(
                    error = %gents_protocol::error_chain::ErrorChain(error.as_ref()),
                    "ignoring unresolvable agent tool surfaces while booting in fenced Recovery Mode"
                );
                Vec::new()
            }
            Err(error) => return Err(error),
        };
        agents.sort_by(|left, right| {
            let left_is_default = left.agent.agent_did == default_agent_did;
            let right_is_default = right.agent.agent_did == default_agent_did;
            right_is_default
                .cmp(&left_is_default)
                .then_with(|| left.agent.agent_did.cmp(&right.agent.agent_did))
        });

        let mcp_pool = options
            .mcp_pool
            .unwrap_or_else(|| McpPool::for_node(&node).with_node_identity(identity.clone()));

        Ok(Self {
            backend_admission,
            usage_cache,
            node,
            runtime_node,
            agents,
            unavailable_agents: resolved_snapshot.unavailable_agents,
            document_runtime_context: Some(document_runtime_context),
            mcp_pool,
            local_hostname: options
                .local_hostname
                .unwrap_or_else(runtime::default_hostname),
            local_subnet: options.local_subnet,
            advertised_graphql_url: options.advertised_graphql_url,
            retry_policy: options.retry_policy,
            hook_failure_policy: options.hook_failure_policy,
            background_execution_registry: BackgroundExecutionRegistry::default()
                .with_task_hook_bash_write(options.tool_ceiling.permits_bash_write()),
            inference_observations: Default::default(),
            health_checker_options: options.health_checker_options,
            backend_prober_options: options.backend_prober_options,
            p2p_intervals: options.p2p_intervals,
            p2p_network_id: options
                .p2p_network_id
                .unwrap_or_else(|| gents_p2p::p2p_reconcile::DEFAULT_NETWORK_ID.to_owned()),
            system_log: options.system_log,
            registry_url: options.registry_url,
            backend_health,
            storage_fault: crate::runtime::storage_fault::StorageFaultObservation::new(),
            process_state_observer: options.process_state_observer,
            runtime_snapshot_observer: options.runtime_snapshot_observer,
            startup_build_failure_observer: options.startup_build_failure_observer,
            startup_readiness: options.startup_readiness,
            prior_run_observation: options.prior_run_observation,
            recovery_mode: options.recovery_mode,
            startup_recovery: Arc::default(),
            #[cfg(test)]
            router_dispatch_probe: options.router_dispatch_probe,
            #[cfg(test)]
            router_stopped_probe: options.router_stopped_probe,
            #[cfg(test)]
            router_restart_policy: options.router_restart_policy,
            // Provider calls require durable rendered input to be fact records.
            rendered_request_capture_factory: None,
            enrollment_authority: Arc::default(),
            operator_tool_root: options.tool_ceiling.root().map(PathBuf::from),
            sandbox_denied_paths: options.tool_ceiling.denied_read_paths().to_vec(),
            plugins,
            native_executables: options.native_executables,
        })
    }

    /// The local database serving authenticated runtime observations.
    pub fn observation_node(&self) -> &Arc<EmbeddedNode> {
        &self.node
    }

    /// Start an operator-authorized observation of a declared pack query as
    /// the authenticated caller DID (`ConfigAccess::local_as`).
    pub async fn watch_ux_data(
        &self,
        access: gents_store::config_client::ConfigAccess,
        request: gents_session::defra_tools::ux_data::UxDataCall,
    ) -> anyhow::Result<gents_session::defra_tools::ux_data::UxDataWatch> {
        gents_session::defra_tools::ux_data::watch_local(self.node.clone(), access, request).await
    }

    pub fn inference_observations(
        &self,
    ) -> &gents_inference::inference_observation::InferenceObservationRegistry {
        &self.inference_observations
    }

    pub fn backend_health(&self) -> BackendHealthMap {
        self.backend_health.clone()
    }

    pub fn storage_fault(&self) -> crate::runtime::storage_fault::StorageFaultObservation {
        self.storage_fault.clone()
    }

    /// Latest structured startup recovery report recorded by this runtime.
    pub fn last_startup_recovery(
        &self,
    ) -> Option<gents_protocol::startup_recovery::StartupRecoveryReport> {
        self.startup_recovery
            .read()
            .ok()
            .and_then(|guard| guard.clone())
    }

    pub(crate) fn record_startup_recovery(
        &self,
        report: gents_protocol::startup_recovery::StartupRecoveryReport,
    ) {
        if let Ok(mut guard) = self.startup_recovery.write() {
            *guard = Some(report);
        }
    }

    pub(crate) fn prior_run_observation(
        &self,
    ) -> Option<gents_protocol::startup_recovery::PriorRunObservation> {
        self.prior_run_observation
    }

    /// Whether this runtime was constructed in fenced Recovery Mode.
    pub fn is_recovery_mode(&self) -> bool {
        self.recovery_mode
    }

    pub fn agents(&self) -> &[AgentWithTools] {
        &self.agents
    }

    /// Returns the resolved runtime node and signing permission boundary.
    /// The node is the durable write author; the runtime node remains the
    /// permission boundary for its agents.
    pub fn runtime_node(&self) -> &RuntimeNode {
        &self.runtime_node
    }

    pub(crate) fn runtime_node_arc(&self) -> Arc<RuntimeNode> {
        Arc::clone(&self.runtime_node)
    }

    pub fn node_did(&self) -> &str {
        &self.runtime_node.node_did
    }

    pub fn usage_cache(&self) -> &Arc<gents_inference::usage_observation::UsageCache> {
        &self.usage_cache
    }

    pub async fn read_usage(
        &self,
        trigger: gents_inference::usage_observation::UsageTrigger,
        provider: Option<&str>,
    ) -> anyhow::Result<Vec<gents_inference::usage_observation::AccountUsageRead>> {
        gents_inference::usage_observation::read_node_usage(
            &self.usage_cache,
            self.node.clone(),
            self.node_did(),
            trigger,
            provider,
            self.usage_cache.endpoints(),
            chrono::Utc::now(),
        )
        .await
    }

    pub fn default_agent_did(&self) -> &str {
        &self.runtime_node.default_agent_did
    }

    pub fn unavailable_agents(&self) -> &RapidHashMap<String, UnavailableAgent> {
        &self.unavailable_agents
    }

    pub fn background_execution_registry(&self) -> BackgroundExecutionRegistry {
        self.background_execution_registry.clone()
    }

    pub fn service_admission(&self) -> gents_store::service::RuntimeServiceAdmission {
        self.background_execution_registry
            .service_admission()
            .clone()
    }

    /// Durable records of spawned background processes in `dir`, which must
    /// belong to this runtime's exclusively locked store; call before the
    /// runtime starts.
    pub fn with_background_process_records(mut self, dir: PathBuf) -> Self {
        self.background_execution_registry =
            self.background_execution_registry.with_process_records(dir);
        self
    }

    /// Durable task hook attempt records in `dir`, which must belong to this
    /// runtime's exclusively locked store. Call before the runtime starts.
    pub fn with_task_hook_records(mut self, dir: PathBuf) -> Self {
        self.background_execution_registry = self
            .background_execution_registry
            .with_task_hook_records(dir);
        self
    }

    /// Resolve the exact operational configuration identity used by the
    /// runtime reconciler, for fencing an external config transaction.
    pub async fn document_runtime_configuration_fingerprint(&self) -> anyhow::Result<String> {
        let context = self
            .document_runtime_context
            .as_ref()
            .context("runtime was not constructed from documents")?;
        Ok(resolve_document_runtime_snapshot(&self.node, context)
            .await?
            .configuration_fingerprint())
    }

    pub(crate) fn registry_url(&self) -> Option<&str> {
        self.registry_url.as_deref()
    }

    pub(crate) fn document_runtime_context(&self) -> Option<&DocumentResolveContext> {
        self.document_runtime_context.as_ref()
    }

    pub(crate) fn native_executables(&self) -> &gents_tools::native::NativeExecutables {
        &self.native_executables
    }

    pub(crate) fn plugins(&self) -> &Arc<gents_plugin_exec::executor::PluginExecutor> {
        &self.plugins
    }

    /// Deterministically retire matching pack-owned native services so the next
    /// tool call launches a fresh process.
    pub async fn recycle_pack_services(&self, plugin: Option<&str>) -> usize {
        self.plugins.recycle_services(plugin).await
    }

    /// The writer of this runtime's plugin store, pinned to the home it
    /// started in.
    pub fn plugin_store_writer(&self) -> Option<gents_pack::plugin::store::StoreWriter> {
        gents_tools::plugin_host::PluginHost::store_writer(&*self.plugins)
    }

    pub(crate) fn operator_tool_root(&self) -> Option<&std::path::Path> {
        self.operator_tool_root.as_deref()
    }

    pub(crate) fn sandbox_denied_paths(&self) -> &[PathBuf] {
        &self.sandbox_denied_paths
    }

    /// The HTTP boundary authenticates `actor` before selecting the native reader.
    pub async fn read_file_inventory(
        &self,
        actor: &str,
        request: &gents_protocol::file_inventory::DirectFileInventoryRequest,
    ) -> anyhow::Result<Option<gents_protocol::file_inventory::FileInventoryObservation>> {
        anyhow::ensure!(
            request.node_did == self.node_did(),
            "file inventory belongs to another runtime"
        );
        let actor = identity::Did::new(actor)?;
        gents_observe::file_inventory::read_direct_inventory(
            &gents_store::config_client::ConfigAccess::local_as(self.node.clone(), actor),
            request,
        )
        .await
    }

    pub async fn run(self, shutdown: watch::Receiver<bool>) -> anyhow::Result<()> {
        runtime::run_agent(self, shutdown).await
    }
}

pub(crate) async fn resolve_document_runtime_snapshot(
    node: &std::sync::Arc<EmbeddedNode>,
    context: &DocumentResolveContext,
) -> anyhow::Result<ResolvedRuntimeSnapshot> {
    let view = document_view::load_document_runtime_view_as(
        node,
        context.identity.did(),
        context.identity.did(),
    )
    .await?;
    document_view::resolve_document_runtime_snapshot_from_view(node, context, &view).await
}

pub(crate) struct AgentDocumentInputs<'a> {
    pub(crate) agent_config: &'a gents_documents::Agent,
    pub(crate) node: Arc<defra_node::Node>,
    pub(crate) configuration_documents:
        Vec<gents_inference::resolved::SelectedConfigurationDocument>,
    pub(crate) summary_inference_doc_ids: Vec<String>,
    pub(crate) context: Option<&'a gents_documents::AgentContext>,
    pub(crate) compaction: Option<gents_documents::CompactionConfig>,
    pub(crate) compaction_inference: Option<gents_inference::resolved::ResolvedInference>,
    pub(crate) inference: &'a gents_inference::resolved::ResolvedInference,
    pub(crate) tool_selection: ResolvedToolSelection,
    pub(crate) agent_tools: AgentToolConfig,
    pub(crate) tool_ceiling: &'a ToolCeiling,
    pub(crate) skills: Vec<gents_documents::skills::Skill>,
    pub(crate) oauth_pool: Vec<String>,
}

pub(crate) fn agent_config_from_documents(
    principal: Arc<RuntimeNode>,
    inputs: AgentDocumentInputs<'_>,
) -> anyhow::Result<AgentWithTools> {
    let AgentDocumentInputs {
        agent_config,
        node,
        configuration_documents,
        summary_inference_doc_ids,
        context,
        compaction,
        compaction_inference,
        inference,
        tool_selection,
        agent_tools,
        tool_ceiling,
        skills,
        oauth_pool,
    } = inputs;
    let execution = inference.execution.clone().unwrap_or_default();
    let retry = inference.retry_policy.clone().unwrap_or_default();
    let stream_batch_ms = positive_duration_secs_or_default(
        execution.stream_batch_ms,
        "stream_batch_ms",
        DEFAULT_STREAM_BATCH_MS,
    )?;
    let deadline_duration_secs = positive_duration_secs_or_default(
        execution.deadline_duration_secs,
        "deadline_duration_secs",
        DEFAULT_DEADLINE_DURATION_SECS,
    )?;
    let liveness_secs = positive_duration_secs_or_default(
        execution.stream_liveness_timeout_secs,
        "stream_liveness_timeout_secs",
        DEFAULT_STREAM_LIVENESS_TIMEOUT_SECS,
    )?;
    anyhow::ensure!(
        liveness_secs < deadline_duration_secs,
        "stream liveness must be shorter than request deadline"
    );
    let provider_idle_secs = positive_duration_secs_or_default(
        execution.provider_idle_timeout_secs,
        "provider_idle_timeout_secs",
        DEFAULT_PROVIDER_IDLE_TIMEOUT_SECS,
    )?;
    let title_secs = positive_duration_secs_or_default(
        execution.title_timeout_secs,
        "title_timeout_secs",
        DEFAULT_TITLE_TIMEOUT_SECS,
    )?;
    let max_total_tokens = execution
        .max_total_tokens
        .map(|limit| {
            anyhow::ensure!(limit > 0, "configured max_total_tokens must be positive");
            Ok::<_, anyhow::Error>(u64::try_from(limit)?)
        })
        .transpose()?;
    if let Some(config) = &compaction {
        config.validate()?;
    }
    let backend = backend_fields(&inference.backend);
    let resolved_max_turns = inference.max_turns()?;
    let max_invalid_tool_calls = inference.max_invalid_tool_calls()?;
    let repeated_tool_failure_limit = inference.repeated_tool_failure_limit()?;
    let max_request_retries = inference.max_request_retries()?;
    anyhow::ensure!(
        agent_config.node_did == principal.node_did,
        "Agent {} belongs to a different runtime node",
        agent_config.agent_did
    );
    let agent_identity = gents_store::identity::resolve_agent_identity(
        principal.identity.as_ref(),
        &agent_config.identity_binding(),
    )?;
    // Evaluated in the order the fallible fields of the former single literal were.
    let actor = identity::Did::new(agent_identity.did())?;
    let context_window = inference.context_window()?;
    let max_output_tokens = inference.max_output_tokens()?;
    let tools = AgentToolSurfaceConfig::from_selection_with_agent_tools(
        &agent_config.agent_did,
        tool_selection,
        tool_ceiling,
        agent_tools,
        Vec::new(),
    )?;
    let agent = ResolvedAgent {
        configuration: gents_inference::resolved::ResolvedConfiguration::Documents(
            gents_inference::resolved::SelectedConfiguration::new(
                node,
                actor,
                configuration_documents,
            )
            .with_summary_inference_doc_ids(summary_inference_doc_ids),
        ),
        profile_id: Some(inference.profile.profile_id.clone()),
        agent_did: agent_config.agent_did.clone(),
        display_name: agent_config.display_name.clone(),
        agent_identity,
        node: principal,
        backend_id: backend.backend_id,
        backend_provider_kind: backend.backend_provider_kind,
        openai_wire_api: backend.openai_wire_api,
        backend_endpoint: backend.backend_endpoint,
        backend_auth: backend.backend_auth,
        claude_platform: backend.claude_platform,
        client_version: backend.client_version,
        model_name: inference.profile.model_name.clone(),
        service_tier: inference.profile.service_tier,
        replay_plaintext_reasoning: inference
            .profile
            .replay_plaintext_reasoning
            .unwrap_or_default(),
        resolved_reasoning_efforts: inference.resolved_reasoning_efforts(),
        context_window,
        max_output_tokens,
        max_turns: resolved_max_turns.value,
        max_turns_provenance: resolved_max_turns.provenance,
        max_total_tokens,
        max_invalid_tool_calls,
        repeated_tool_failure_limit,
        max_request_retries,
        request_workers: agent_config
            .request_workers
            .filter(|&workers| gents_documents::request_workers_valid(workers))
            .and_then(|workers| usize::try_from(workers).ok()),
        wait_cap: agent_config
            .wait_cap
            .filter(|&cap| gents_documents::wait_cap_valid(cap))
            .and_then(|cap| usize::try_from(cap).ok()),
        system_prompt: context
            .and_then(|context| context.system_prompt.clone())
            .unwrap_or_default(),
        message_time_mode: context
            .and_then(|context| context.message_time_mode)
            .unwrap_or_default(),
        compaction,
        compaction_inference,
        stream_batch_ms,
        stream_liveness_timeout: Duration::from_secs(liveness_secs),
        provider_idle_timeout: Duration::from_secs(provider_idle_secs),
        title_timeout: Duration::from_secs(title_secs),
        deadline_duration: Duration::from_secs(deadline_duration_secs),
        completion_retry: retry.completion_retry_fields(),
        sampling: inference.sampling_config()?,
        skills,
        oauth_pool,
    };
    Ok(AgentWithTools::new(agent, tools))
}

fn positive_duration_secs_or_default(
    value: Option<i64>,
    field_name: &str,
    default_secs: u64,
) -> anyhow::Result<u64> {
    match value {
        None => Ok(default_secs),
        Some(value) if value > 0 => u64::try_from(value)
            .map_err(|_| anyhow::anyhow!("{field_name} value {value} is out of range")),
        Some(value) => anyhow::bail!("{field_name} must be positive; got {value}"),
    }
}

pub(crate) fn tool_selection_from_document(
    selection: &gents_documents::Tools,
) -> anyhow::Result<ResolvedToolSelection> {
    ResolvedToolSelection::from_document(selection)
}

pub use loop_stream::REPEATED_TOOL_FAILURE_PREFIX;

#[cfg(test)]
mod conformance {
    use super::ProcessLifecycleState;

    #[test]
    fn process_states_are_the_lean_process_states() {
        gents_lean_vocab::families::process_state_vocabulary::replay(&[
            ProcessLifecycleState::Uninitialized,
            ProcessLifecycleState::Recovering,
            ProcessLifecycleState::Ready,
            ProcessLifecycleState::ShuttingDown,
            ProcessLifecycleState::Shutdown,
        ]);
    }
}
