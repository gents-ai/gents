use rapidhash::{HashSetExt, RapidHashSet};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use defra_node::Node as EmbeddedNode;
use gents_loop::tool::ToolDyn;

pub(crate) type AgentFactory = Box<
    dyn FnOnce(Arc<RuntimeNode>) -> std::result::Result<AgentWithTools, AgentBuildError> + Send,
>;

use super::{assemble_node_and_agents, runtime, AgentBuildError, Gents, ProcessLifecycleObserver};
use crate::runtime::agent::retry::RetryPolicy;
use gents_documents::inference_defaults::{
    DEFAULT_DEADLINE_DURATION_SECS, DEFAULT_STREAM_LIVENESS_TIMEOUT_SECS,
};
use gents_documents::{BashMode, FileToolMode};
use gents_inference::admission::BackendAdmissionConfig;
#[cfg(test)]
use gents_inference::backends::provider::BackendProviderKind;
use gents_inference::backends::registry::backend_fields;
use gents_inference::backends::registry::lookup_backend;
use gents_inference::compaction::CompactionStrategy;
use gents_inference::resolved::{
    ResolvedAgent, SamplingConfig, DEFAULT_COMPACTION_THRESHOLD, DEFAULT_CONTEXT_WINDOW,
    DEFAULT_MAX_OUTPUT_TOKENS, DEFAULT_MAX_TURNS, DEFAULT_MODEL_NAME,
    DEFAULT_PROVIDER_IDLE_TIMEOUT_SECS, DEFAULT_STREAM_BATCH_MS, DEFAULT_TITLE_TIMEOUT_SECS,
};
use gents_loop::completion_retry::CompletionRetryProfileFields;
use gents_session::mcp::health::HealthCheckerOptions;
use gents_session::mcp::pool::McpPool;
use gents_session::surface_root::selection::{CustomToolFactory, ResolvedToolSelection};
use gents_store::identity::{NodeIdentity, RuntimeNode};
use gents_toolcalls::call::hook::background_executions::BackgroundExecutionRegistry;
use gents_toolcalls::call::hook::FailurePolicy;
use gents_tools::surface::{AgentToolSurfaceConfig, AgentWithTools, ToolCeiling};

#[cfg(test)]
const TEST_DEFAULT_BACKEND_ENDPOINT: &str = "http://localhost:8000/v1";

#[derive(Default)]
pub struct GentsBuilder {
    backend_admission: Option<gents_store::local::backend_protection::BackendAdmission>,
    node: Option<Arc<EmbeddedNode>>,
    identity: Option<Arc<dyn NodeIdentity>>,
    default_agent_did: Option<String>,
    tool_ceiling: ToolCeiling,
    mcp_pool: Option<McpPool>,
    local_hostname: Option<String>,
    local_subnet: Option<String>,
    retry_policy: RetryPolicy,
    hook_failure_policy: FailurePolicy,
    health_checker_options: HealthCheckerOptions,
    process_state_observer: Option<Arc<dyn ProcessLifecycleObserver>>,
    rendered_request_capture_factory:
        Option<gents_inference::rendered_request::RenderedRequestCaptureFactory>,
    agents: Vec<PendingAgent>,
    backend_health: gents_inference::backends::health::BackendHealthMap,
    plugin_home: Option<std::path::PathBuf>,
    recovery_mode: bool,
}

impl GentsBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn node(mut self, node: Arc<EmbeddedNode>) -> Self {
        self.node = Some(node);
        self
    }

    pub fn backend_admission(
        mut self,
        admission: gents_store::local::backend_protection::BackendAdmission,
    ) -> Self {
        self.backend_admission = Some(admission);
        self
    }

    pub fn identity(mut self, identity: Arc<dyn NodeIdentity>) -> Self {
        self.identity = Some(identity);
        self
    }

    #[cfg(test)]
    pub(crate) fn backend_health(
        mut self,
        backend_health: gents_inference::backends::health::BackendHealthMap,
    ) -> Self {
        self.backend_health = backend_health;
        self
    }

    pub fn default_agent_did(mut self, agent_did: impl Into<String>) -> Self {
        self.default_agent_did = Some(agent_did.into());
        self
    }

    pub fn tool_ceiling(mut self, tool_ceiling: ToolCeiling) -> Self {
        self.tool_ceiling = tool_ceiling;
        self
    }

    pub fn plugin_home(mut self, home: impl Into<std::path::PathBuf>) -> Self {
        self.plugin_home = Some(home.into());
        self
    }

    pub fn recovery_mode(mut self, enabled: bool) -> Self {
        self.recovery_mode = enabled;
        self
    }

    pub fn mcp_pool(mut self, mcp_pool: McpPool) -> Self {
        self.mcp_pool = Some(mcp_pool);
        self
    }

    pub fn local_hostname(mut self, local_hostname: impl Into<String>) -> Self {
        self.local_hostname = Some(local_hostname.into());
        self
    }

    pub fn local_subnet(mut self, local_subnet: impl Into<String>) -> Self {
        self.local_subnet = Some(local_subnet.into());
        self
    }

    pub fn retry_policy(mut self, retry_policy: RetryPolicy) -> Self {
        self.retry_policy = retry_policy;
        self
    }

    pub fn hook_failure_policy(mut self, hook_failure_policy: FailurePolicy) -> Self {
        self.hook_failure_policy = hook_failure_policy;
        self
    }

    pub fn health_checker_options(mut self, options: HealthCheckerOptions) -> Self {
        self.health_checker_options = options;
        self
    }

    pub fn process_state_observer(mut self, observer: Arc<dyn ProcessLifecycleObserver>) -> Self {
        self.process_state_observer = Some(observer);
        self
    }

    #[doc(hidden)]
    pub fn fail_rendered_request_capture_for_test(mut self, message: impl Into<String>) -> Self {
        let message = Arc::new(message.into());
        self.rendered_request_capture_factory = Some(Arc::new(move |_context| {
            let message = Arc::clone(&message);
            Arc::new(move |_rendered| {
                let message = Arc::clone(&message);
                Box::pin(async move {
                    Err(gents_loop::rendered_request::RenderedRequestError::Sink(
                        message.as_str().into(),
                    ))
                })
            })
        }));
        self
    }

    pub fn agent(self, name: impl Into<String>) -> AgentBuilder {
        AgentBuilder {
            agent: self,
            pending_agent: PendingAgent::new(name),
        }
    }

    pub async fn build(self) -> Result<Gents> {
        let node = self
            .node
            .ok_or_else(|| anyhow!("Gents builder is missing node"))?;
        let backend_admission = self
            .backend_admission
            .context("fresh backend protection provenance is required")?;
        backend_admission.validate(&node).await?;
        let identity = self
            .identity
            .ok_or_else(|| anyhow!("Gents builder is missing identity"))?;
        if node.node_identity_did().is_none() {
            anyhow::bail!(
                "Gents runtime requires an EmbeddedNode configured with a node signing DID"
            );
        }
        if self.agents.is_empty() {
            anyhow::bail!("Gents builder requires at least one agent");
        }

        let mut pending_agents = self.agents;
        for agent in &mut pending_agents {
            if agent.identity_binding.is_none() {
                agent.identity_binding = Some(gents_store::identity::provision_agent_identity(
                    identity.as_ref(),
                )?);
            }
        }
        let agent_names = pending_agents
            .iter()
            .map(|agent| {
                agent
                    .identity_binding
                    .as_ref()
                    .map(|binding| binding.agent_did.clone())
                    .ok_or_else(|| anyhow!("agent identity was not provisioned"))
            })
            .collect::<Result<Vec<_>>>()?;
        let default_agent_did = self
            .default_agent_did
            .clone()
            .unwrap_or_else(|| agent_names[0].clone());
        if !agent_names.iter().any(|name| name == &default_agent_did) {
            anyhow::bail!(
                "default agent {} is not present in builder agents",
                default_agent_did
            );
        }
        let duplicates = find_duplicates(&agent_names);
        if !duplicates.is_empty() {
            anyhow::bail!(
                "duplicate agent DIDs in builder: {}",
                duplicates.into_iter().collect::<Vec<_>>().join(", ")
            );
        }

        let mut agent_factories: Vec<AgentFactory> = Vec::with_capacity(pending_agents.len());
        for agent_config in pending_agents {
            let factory = agent_config
                .into_factory(
                    &node,
                    identity.did(),
                    &self.tool_ceiling,
                    &self.backend_health,
                )
                .await?;
            agent_factories.push(factory);
        }

        let node_data = RuntimeNode {
            node_did: identity.did().to_string(),
            identity: identity.clone(),
            default_agent_did: default_agent_did.clone(),
            display_name: None,
            enabled: true,
        };

        let (principal, agent_results) = assemble_node_and_agents(node_data, agent_factories);

        let mut agents = Vec::with_capacity(agent_results.len());
        for result in agent_results {
            let agent_arc = result.map_err(|e| {
                anyhow::anyhow!("agent '{}' build failed: {}", e.agent_did, e.error)
            })?;
            agents.push(agent_arc);
        }
        agents.sort_by(|left, right| {
            let left_is_default = left.agent.agent_did == default_agent_did;
            let right_is_default = right.agent.agent_did == default_agent_did;
            right_is_default
                .cmp(&left_is_default)
                .then_with(|| left.agent.agent_did.cmp(&right.agent.agent_did))
        });

        let plugin_node = node.clone();
        let mcp_pool = self.mcp_pool.unwrap_or_else(|| {
            McpPool::for_node(&plugin_node).with_node_identity(identity.clone())
        });

        let usage_cache = Arc::default();
        Ok(Gents {
            backend_admission,
            usage_cache: Arc::clone(&usage_cache),
            node,
            runtime_node: principal,
            agents,
            unavailable_agents: Default::default(),
            document_runtime_context: None,
            mcp_pool,
            local_hostname: self
                .local_hostname
                .unwrap_or_else(runtime::default_hostname),
            local_subnet: self.local_subnet,
            advertised_graphql_url: None,
            retry_policy: self.retry_policy,
            hook_failure_policy: self.hook_failure_policy,
            background_execution_registry: BackgroundExecutionRegistry::default()
                .with_task_hook_bash_write(self.tool_ceiling.permits_bash_write()),
            inference_observations: Default::default(),
            health_checker_options: self.health_checker_options,
            backend_prober_options:
                gents_inference::backends::health::BackendProberOptions::default(),
            p2p_intervals: Default::default(),
            p2p_network_id: gents_p2p::p2p_reconcile::DEFAULT_NETWORK_ID.to_owned(),
            system_log: false,
            registry_url: None,
            backend_health: self.backend_health,
            storage_fault: crate::runtime::storage_fault::StorageFaultObservation::new(),
            process_state_observer: self.process_state_observer,
            runtime_snapshot_observer: None,
            startup_build_failure_observer: None,
            startup_readiness: Default::default(),
            prior_run_observation: None,
            recovery_mode: self.recovery_mode,
            startup_recovery: Arc::default(),
            #[cfg(test)]
            router_dispatch_probe: None,
            #[cfg(test)]
            router_stopped_probe: None,
            #[cfg(test)]
            router_restart_policy: None,
            rendered_request_capture_factory: self.rendered_request_capture_factory,
            enrollment_authority: Arc::default(),
            operator_tool_root: self.tool_ceiling.root().map(std::path::PathBuf::from),
            sandbox_denied_paths: self.tool_ceiling.denied_read_paths().to_vec(),
            plugins: {
                let actor_calls = gents_store::node_extension::attached::<
                    gents_pack::actor::PackActorCallRouter,
                >(&plugin_node);
                Arc::new(
                    crate::runtime::agent::plugin_executor(
                        self.plugin_home,
                        gents_pack::plugin::model_binding::AccessModels(
                            gents_store::config_client::ConfigAccess::local(plugin_node),
                        ),
                        actor_calls,
                    )
                    .with_model_usage(usage_cache),
                )
            },
            native_executables: Default::default(),
        })
    }
}

pub struct AgentBuilder {
    agent: GentsBuilder,
    pending_agent: PendingAgent,
}

impl AgentBuilder {
    pub fn identity_binding(
        mut self,
        binding: gents_protocol::agent_identity::AgentIdentityBinding,
    ) -> Self {
        self.pending_agent.identity_binding = Some(binding);
        self
    }

    pub fn backend_id(mut self, backend_id: impl Into<String>) -> Self {
        self.pending_agent.backend_id = Some(backend_id.into());
        self
    }

    pub fn model_name(mut self, model_name: impl Into<String>) -> Self {
        self.pending_agent.model_name = model_name.into();
        self
    }

    pub fn sampling(mut self, sampling: SamplingConfig) -> Self {
        self.pending_agent.sampling = sampling;
        self
    }

    pub fn system_prompt(mut self, system_prompt: impl Into<String>) -> Self {
        self.pending_agent.system_prompt = system_prompt.into();
        self
    }

    pub fn context_window(mut self, context_window: usize) -> Self {
        self.pending_agent.context_window = context_window;
        self
    }

    pub fn max_output_tokens(mut self, max_output_tokens: usize) -> Self {
        self.pending_agent.max_output_tokens = max_output_tokens;
        self
    }

    pub fn max_turns(mut self, max_turns: usize) -> Self {
        self.pending_agent.max_turns = max_turns;
        self.pending_agent.max_turns_explicit = true;
        self
    }

    pub fn enable_file_tools(mut self, mode: FileToolMode) -> Self {
        self.pending_agent.tool_selection.file_tools = mode;
        self
    }

    pub fn enable_bash(mut self, mode: BashMode) -> Self {
        self.pending_agent.tool_selection.bash = mode;
        self
    }

    pub fn cli_tools<I, S>(mut self, cli_tool_names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.pending_agent.tool_selection.cli_tool_names =
            cli_tool_names.into_iter().map(Into::into).collect();
        self
    }

    pub fn enable_meta_tools(mut self, enable_meta_tools: bool) -> Self {
        self.pending_agent.tool_selection.enable_meta_tools = enable_meta_tools;
        self
    }

    pub fn enable_goal_tools(mut self, enable_goal_tools: bool) -> Self {
        self.pending_agent.tool_selection.enable_goal_tools = enable_goal_tools;
        self
    }

    pub fn enable_goal_creation(mut self, enable_goal_creation: bool) -> Self {
        self.pending_agent.tool_selection.enable_goal_creation = enable_goal_creation;
        self
    }

    pub fn enable_defra_query(mut self, enable_defra_query: bool) -> Self {
        self.pending_agent.tool_selection.enable_defra_query = enable_defra_query;
        self
    }

    pub fn enable_self_config(mut self, enable_self_config: bool) -> Self {
        self.pending_agent.tool_selection.enable_self_config = enable_self_config;
        self
    }

    pub fn self_config_categories<I, S>(mut self, categories: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.pending_agent.tool_selection.self_config_categories =
            Some(categories.into_iter().map(Into::into).collect());
        self
    }

    pub fn self_config_no_lockout(mut self, no_lockout: bool) -> Self {
        self.pending_agent.tool_selection.self_config_no_lockout = no_lockout;
        self
    }

    pub fn self_config_preview(mut self, preview: bool) -> Self {
        self.pending_agent.tool_selection.self_config_preview = preview;
        self
    }

    pub fn enable_context_budget(mut self, enable_context_budget: bool) -> Self {
        self.pending_agent.tool_selection.enable_context_budget = enable_context_budget;
        self
    }

    pub fn enable_session_history_tool(mut self, enable_session_history_tool: bool) -> Self {
        self.pending_agent
            .tool_selection
            .enable_session_history_tool = enable_session_history_tool;
        self
    }

    pub fn defra_query_collections<I, S>(mut self, collections: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.pending_agent.tool_selection.defra_query_collections =
            collections.into_iter().map(Into::into).collect();
        self
    }

    pub fn allowed_mcp_service_ids<I, S>(mut self, service_ids: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.pending_agent.tool_selection.allowed_mcp_service_ids =
            service_ids.into_iter().map(Into::into).collect();
        self
    }

    pub fn custom_tool<T>(mut self, tool: T) -> Self
    where
        T: ToolDyn + Clone + Send + Sync + 'static,
    {
        self.pending_agent
            .custom_tools
            .push(CustomToolFactory::from_tool(tool));
        self
    }

    pub fn compaction_threshold(mut self, compaction_threshold: f64) -> Self {
        self.pending_agent.compaction_threshold = compaction_threshold;
        self
    }

    pub fn compaction_strategy(mut self, compaction_strategy: CompactionStrategy) -> Self {
        self.pending_agent.compaction_strategy = compaction_strategy;
        self
    }

    pub fn stream_batch_ms(mut self, stream_batch_ms: u64) -> Self {
        self.pending_agent.stream_batch_ms = stream_batch_ms;
        self
    }

    pub fn stream_liveness_timeout_secs(mut self, stream_liveness_timeout_secs: u64) -> Self {
        self.pending_agent.stream_liveness_timeout =
            Duration::from_secs(stream_liveness_timeout_secs);
        self
    }

    pub fn provider_idle_timeout_secs(mut self, provider_idle_timeout_secs: u64) -> Self {
        self.pending_agent.provider_idle_timeout = Duration::from_secs(provider_idle_timeout_secs);
        self
    }

    pub fn title_timeout_secs(mut self, title_timeout_secs: u64) -> Self {
        self.pending_agent.title_timeout = Duration::from_secs(title_timeout_secs);
        self
    }

    pub fn deadline_duration_secs(mut self, deadline_duration_secs: u64) -> Self {
        self.pending_agent.deadline_duration = Duration::from_secs(deadline_duration_secs);
        self
    }

    pub fn completion_retry(mut self, completion_retry: CompletionRetryProfileFields) -> Self {
        self.pending_agent.completion_retry = completion_retry;
        self
    }

    pub fn done(mut self) -> GentsBuilder {
        self.agent.agents.push(self.pending_agent);
        self.agent
    }
}

fn find_duplicates(values: &[String]) -> RapidHashSet<String> {
    let mut seen = RapidHashSet::new();
    let mut duplicates = RapidHashSet::new();
    for value in values {
        if !seen.insert(value.clone()) {
            duplicates.insert(value.clone());
        }
    }
    duplicates
}

#[derive(Clone)]
pub(crate) struct PendingAgent {
    name: String,
    identity_binding: Option<gents_protocol::agent_identity::AgentIdentityBinding>,
    backend_id: Option<String>,
    #[cfg(test)]
    backend_endpoint: String,
    model_name: String,
    context_window: usize,
    max_output_tokens: usize,
    max_turns: usize,
    max_turns_explicit: bool,
    system_prompt: String,
    tool_selection: ResolvedToolSelection,
    custom_tools: Vec<CustomToolFactory>,
    compaction_threshold: f64,
    compaction_strategy: CompactionStrategy,
    stream_batch_ms: u64,
    stream_liveness_timeout: Duration,
    provider_idle_timeout: Duration,
    title_timeout: Duration,
    deadline_duration: Duration,
    completion_retry: CompletionRetryProfileFields,
    sampling: SamplingConfig,
    skills: Vec<gents_documents::skills::Skill>,
}

impl PendingAgent {
    pub(crate) fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            identity_binding: None,
            backend_id: None,
            #[cfg(test)]
            backend_endpoint: TEST_DEFAULT_BACKEND_ENDPOINT.to_string(),
            model_name: DEFAULT_MODEL_NAME.to_string(),
            context_window: DEFAULT_CONTEXT_WINDOW,
            max_output_tokens: DEFAULT_MAX_OUTPUT_TOKENS,
            max_turns: DEFAULT_MAX_TURNS,
            max_turns_explicit: false,
            system_prompt: String::new(),
            tool_selection: ResolvedToolSelection::default(),
            custom_tools: Vec::new(),
            compaction_threshold: DEFAULT_COMPACTION_THRESHOLD,
            compaction_strategy: CompactionStrategy::StripThenSummarize,
            stream_batch_ms: DEFAULT_STREAM_BATCH_MS,
            stream_liveness_timeout: Duration::from_secs(DEFAULT_STREAM_LIVENESS_TIMEOUT_SECS),
            provider_idle_timeout: Duration::from_secs(DEFAULT_PROVIDER_IDLE_TIMEOUT_SECS),
            title_timeout: Duration::from_secs(DEFAULT_TITLE_TIMEOUT_SECS),
            deadline_duration: Duration::from_secs(DEFAULT_DEADLINE_DURATION_SECS),
            completion_retry: CompletionRetryProfileFields::default(),
            sampling: SamplingConfig::default(),
            skills: Vec::new(),
        }
    }

    async fn into_factory(
        self,
        node: &Arc<EmbeddedNode>,
        node_did: &str,
        tool_ceiling: &ToolCeiling,
        backend_health: &gents_inference::backends::health::BackendHealthMap,
    ) -> Result<AgentFactory> {
        let backend_id = self
            .backend_id
            .as_deref()
            .ok_or_else(|| anyhow!("agent '{}' is missing backend_id", self.name))?
            .to_string();
        let backend = lookup_backend(node, node_did, &backend_id)
            .await?
            .ok_or_else(|| {
                anyhow!(
                    "agent '{}' references missing backend {}",
                    self.name,
                    backend_id
                )
            })?;
        let observation = gents_inference::backends::registry::lookup_backend_observation(
            node,
            node_did,
            &backend_id,
        )
        .await?
        .ok_or_else(|| anyhow!("backend {} disappeared during assembly", backend_id))?;
        let admission_config = BackendAdmissionConfig::from_backend(&backend, &observation)?
            .with_measured_unhealthy(
                backend_health
                    .get(&backend_id)
                    .await
                    .and_then(|health| health.state_for(&backend))
                    .is_some_and(|state| state.blocks_routing()),
            );
        if !admission_config.is_available() {
            anyhow::bail!(
                "agent '{}' backend {} is unavailable (enabled={} probe_status={} measured_unhealthy={})",
                self.name,
                backend_id,
                backend.enabled,
                admission_config.probe_status,
                admission_config.measured_unhealthy,
            );
        }

        let agent_name = self.name.clone();
        let backend_fields = backend_fields(&backend);
        let tool_ceiling = tool_ceiling.clone();

        Ok(Box::new(move |principal| {
            self.build_with_resolved_backend(principal, backend_fields, &tool_ceiling)
                .map_err(|error| AgentBuildError {
                    agent_did: agent_name,
                    error,
                })
        }))
    }

    fn build_with_resolved_backend(
        self,
        principal: Arc<RuntimeNode>,
        backend_fields: gents_inference::backends::registry::BackendFields,
        tool_ceiling: &ToolCeiling,
    ) -> Result<AgentWithTools> {
        let agent_name = self.name.clone();
        self.sampling.validate_for_provider(
            backend_fields.backend_provider_kind,
            backend_fields.openai_wire_api,
        )?;

        let compaction = gents_documents::CompactionConfig {
            compaction_id: self.name.clone(),
            node_did: principal.node_did.clone(),
            display_name: None,
            strategy: self.compaction_strategy,
            threshold: Some(self.compaction_threshold),
            keep_recent_tokens: None,
            tool_result_max_chars: None,
            summary_max_output_tokens: None,
            summary_file_list_max: None,
            inference_profile_id: None,
            prune_mode: Default::default(),
            prune_cache_ttl_seconds: None,
            tags: Vec::new(),
        };
        compaction.validate()?;
        let binding = self
            .identity_binding
            .as_ref()
            .ok_or_else(|| anyhow!("agent {agent_name:?} identity was not provisioned"))?;
        let agent_identity =
            gents_store::identity::resolve_agent_identity(principal.identity.as_ref(), binding)?;
        let tools = AgentToolSurfaceConfig::from_selection(
            &binding.agent_did,
            self.tool_selection,
            tool_ceiling,
            self.custom_tools,
        )?;
        let agent = ResolvedAgent {
            configuration: gents_inference::resolved::ResolvedConfiguration::Static,
            profile_id: None,
            agent_did: binding.agent_did.clone(),
            display_name: (!agent_name.trim().is_empty() && !agent_name.starts_with("did:"))
                .then(|| agent_name.clone()),
            agent_identity,
            node: principal,
            backend_id: backend_fields.backend_id,
            backend_provider_kind: backend_fields.backend_provider_kind,
            openai_wire_api: backend_fields.openai_wire_api,
            backend_endpoint: backend_fields.backend_endpoint,
            backend_auth: backend_fields.backend_auth,
            claude_platform: backend_fields.claude_platform,
            client_version: backend_fields.client_version,
            model_name: self.model_name,
            service_tier: None,
            replay_plaintext_reasoning: false,
            resolved_reasoning_efforts: None,
            context_window: self.context_window,
            max_output_tokens: self.max_output_tokens,
            max_turns: self.max_turns,
            max_turns_provenance: if self.max_turns_explicit {
                gents_inference::resolved::MaxTurnsProvenance::BuilderOverride
            } else {
                gents_inference::resolved::MaxTurnsProvenance::Default
            },
            message_time_mode: Default::default(),
            system_prompt: self.system_prompt,
            compaction: Some(compaction),
            compaction_inference: None,
            max_total_tokens: None,
            max_invalid_tool_calls: gents_loop::loop_stream::DEFAULT_MAX_INVALID_TOOL_CALLS,
            repeated_tool_failure_limit:
                gents_loop::loop_stream::DEFAULT_REPEATED_TOOL_FAILURE_LIMIT,
            max_request_retries: gents_documents::inference_defaults::DEFAULT_REQUEST_MAX_RETRIES,
            request_workers: None,
            wait_cap: None,
            stream_batch_ms: self.stream_batch_ms,
            stream_liveness_timeout: self.stream_liveness_timeout,
            provider_idle_timeout: self.provider_idle_timeout,
            title_timeout: self.title_timeout,
            deadline_duration: self.deadline_duration,
            completion_retry: self.completion_retry,
            sampling: self.sampling,
            skills: self.skills,
            oauth_pool: Vec::new(),
        };
        Ok(AgentWithTools::new(agent, tools))
    }
}

#[cfg(test)]
impl PendingAgent {
    pub(crate) fn with_identity_binding_for_test(
        mut self,
        binding: gents_protocol::agent_identity::AgentIdentityBinding,
    ) -> Self {
        self.identity_binding = Some(binding);
        self
    }

    pub(crate) fn with_tool_selection_for_test(
        mut self,
        tool_selection: ResolvedToolSelection,
    ) -> Self {
        self.tool_selection = tool_selection;
        self
    }

    pub(crate) fn build_with_identity_for_test<I>(self, identity: I) -> AgentWithTools
    where
        I: NodeIdentity + 'static,
    {
        self.build_with_identity_arc_for_test(Arc::new(identity))
    }

    pub(crate) fn build_with_identity_arc_for_test(
        self,
        identity: Arc<dyn NodeIdentity>,
    ) -> AgentWithTools {
        self.build_with_identity_and_ceiling_for_test(identity, &ToolCeiling::meta_only())
    }

    pub(crate) fn build_with_identity_and_ceiling_for_test(
        mut self,
        identity: Arc<dyn NodeIdentity>,
        tool_ceiling: &ToolCeiling,
    ) -> AgentWithTools {
        let backend_id = self.backend_id.clone();
        let backend_endpoint = self.backend_endpoint.clone();
        let binding = self.identity_binding.get_or_insert_with(|| {
            gents_store::identity::provision_agent_identity(identity.as_ref()).unwrap()
        });
        let agent_did = binding.agent_did.clone();
        let principal = Arc::new(RuntimeNode {
            node_did: identity.did().to_string(),
            identity,
            default_agent_did: agent_did,
            display_name: None,
            enabled: true,
        });
        self.build_with_resolved_backend(
            principal,
            gents_inference::backends::registry::BackendFields {
                backend_id,
                backend_provider_kind: BackendProviderKind::OpenAiCompatible,
                openai_wire_api: gents_loop::openai_wire::OpenAiWireApi::effective_for_provider(
                    BackendProviderKind::OpenAiCompatible,
                    None,
                ),
                backend_endpoint,
                backend_auth: gents_documents::BackendAuth::Unauthenticated,
                claude_platform: None,
                client_version: None,
            },
            tool_ceiling,
        )
        .unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_inference::resolved::{MaxTurnsProvenance, DEFAULT_MAX_TURNS};

    #[test]
    fn builder_max_turns_resolves_to_a_programmatic_provenance() {
        let agent_config = GentsBuilder::default()
            .agent("general")
            .max_turns(40)
            .pending_agent
            .build_with_identity_for_test(gents_store::test_support::test_identity(
                "builder-max-turns-explicit",
            ));

        assert_eq!(agent_config.agent.max_turns, 40);
        assert_eq!(
            agent_config.agent.max_turns_provenance,
            MaxTurnsProvenance::BuilderOverride
        );
        let message = agent_config.agent.max_turns_provenance.describe();
        assert!(
            !message.contains("AgentBuilder"),
            "provenance must not leak Rust internals: {message}"
        );
        assert!(
            message.contains("overridden programmatically"),
            "a programmatic limit must say so plainly: {message}"
        );
        assert!(
            message.contains("no InferenceExecution document"),
            "a builder-configured limit has no owning document to edit: {message}"
        );
    }

    #[test]
    fn builder_without_max_turns_resolves_to_the_built_in_default() {
        let agent_config = GentsBuilder::default()
            .agent("general")
            .pending_agent
            .build_with_identity_for_test(gents_store::test_support::test_identity(
                "builder-max-turns-default",
            ));

        assert_eq!(agent_config.agent.max_turns, DEFAULT_MAX_TURNS);
        assert_eq!(
            agent_config.agent.max_turns_provenance,
            MaxTurnsProvenance::Default
        );
        let message = agent_config.agent.max_turns_provenance.describe();
        assert!(
            !message.contains("AgentBuilder"),
            "a default limit must not leak Rust internals: {message}"
        );
        assert!(
            message.contains("InferenceExecution")
                && message.contains(r#"config ["help","execution"]"#),
            "a default limit must point to InferenceExecution via config: {message}"
        );
    }
}
