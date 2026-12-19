use std::sync::Arc;

use defra_node::Node as EmbeddedNode;

use crate::mcp::health::ServiceHealthMap;
use crate::mcp::pool::McpPool;
use crate::native::lsp::LspPool;
use crate::native::NativeExecutables;
use crate::plugin_host::{NoPluginHost, PluginHost};
use gents_session::task_run::{NoTaskRunService, TaskRunService};
use gents_store::identity::NodeIdentity;

#[derive(Clone)]
pub struct ToolRuntimeContext {
    pub usage_cache: Arc<gents_inference::usage_observation::UsageCache>,
    pub(super) node: Arc<EmbeddedNode>,
    pub(super) mcp_pool: McpPool,
    pub lsp_pool: LspPool,
    pub(super) health_map: ServiceHealthMap,
    pub(super) local_hostname: String,
    pub(super) local_subnet: Option<String>,
    pub(super) node_did: String,
    pub(super) identity: Option<Arc<dyn NodeIdentity>>,
    pub(super) agent_identity: Option<Arc<dyn NodeIdentity>>,
    pub(super) configuration: gents_inference::resolved::ResolvedConfiguration,
    pub(super) plugins: Arc<dyn PluginHost>,
    pub(super) tasks: Arc<dyn TaskRunService>,
    pub(super) registry_url: Option<String>,
    pub(super) native_executables: NativeExecutables,
    pub(super) skills: Vec<gents_documents::skills::Skill>,
}

impl ToolRuntimeContext {
    pub fn new(
        node: Arc<EmbeddedNode>,
        mcp_pool: McpPool,
        health_map: ServiceHealthMap,
        local_hostname: impl Into<String>,
        local_subnet: Option<String>,
    ) -> Self {
        Self::new_with_node_did(
            node,
            mcp_pool,
            health_map,
            local_hostname,
            local_subnet,
            "",
            None,
        )
    }

    pub fn new_with_node_did(
        node: Arc<EmbeddedNode>,
        mut mcp_pool: McpPool,
        health_map: ServiceHealthMap,
        local_hostname: impl Into<String>,
        local_subnet: Option<String>,
        node_did: impl Into<String>,
        identity: Option<Arc<dyn NodeIdentity>>,
    ) -> Self {
        if let Some(identity) = identity.as_ref() {
            mcp_pool = mcp_pool.with_node_identity(identity.clone());
        }
        let lsp_pool = LspPool::for_node(&node);
        Self {
            usage_cache: Arc::default(),
            node,
            mcp_pool,
            lsp_pool,
            health_map,
            local_hostname: local_hostname.into(),
            local_subnet,
            node_did: node_did.into(),
            identity,
            agent_identity: None,
            configuration: gents_inference::resolved::ResolvedConfiguration::Static,
            plugins: Arc::new(NoPluginHost),
            tasks: Arc::new(NoTaskRunService),
            registry_url: None,
            native_executables: NativeExecutables::default(),
            skills: Vec::new(),
        }
    }

    pub fn oneshot(node: Arc<EmbeddedNode>) -> Self {
        Self::oneshot_with_node_did(node, "")
    }

    pub fn oneshot_with_node_did(node: Arc<EmbeddedNode>, node_did: impl Into<String>) -> Self {
        let mcp_pool = McpPool::for_node(&node);
        let lsp_pool = LspPool::for_node(&node);
        Self {
            usage_cache: Arc::default(),
            node,
            mcp_pool,
            lsp_pool,
            health_map: ServiceHealthMap::default(),
            local_hostname: "localhost".to_string(),
            local_subnet: None,
            node_did: node_did.into(),
            identity: None,
            agent_identity: None,
            configuration: gents_inference::resolved::ResolvedConfiguration::Static,
            plugins: Arc::new(NoPluginHost),
            tasks: Arc::new(NoTaskRunService),
            registry_url: None,
            native_executables: NativeExecutables::default(),
            skills: Vec::new(),
        }
    }

    pub fn with_usage_cache(
        mut self,
        cache: Arc<gents_inference::usage_observation::UsageCache>,
    ) -> Self {
        self.usage_cache = cache;
        self
    }

    pub fn for_agent(&self, agent: &gents_inference::resolved::ResolvedAgent) -> Self {
        let mut runtime = self.clone();
        runtime.node_did = agent.node_did().to_owned();
        runtime.identity = Some(agent.node_identity().clone());
        runtime.agent_identity = Some(agent.agent_identity().clone());
        runtime.mcp_pool = runtime
            .mcp_pool
            .with_node_identity(agent.node_identity().clone());
        runtime.configuration = agent.configuration.clone();
        runtime.skills = agent.skills.clone();
        runtime
    }

    /// Selects the runtime and held Agent a test builds tools for, as
    /// `for_agent` does from a resolved Agent.
    #[cfg(any(test, feature = "test-fixtures"))]
    pub fn with_agent_for_test(
        mut self,
        runtime: Arc<dyn NodeIdentity>,
        agent: Arc<dyn NodeIdentity>,
    ) -> Self {
        self.identity = Some(runtime);
        self.agent_identity = Some(agent);
        self
    }

    pub fn with_plugins(mut self, plugins: Arc<dyn PluginHost>) -> Self {
        self.plugins = plugins;
        self
    }

    pub fn with_tasks(mut self, tasks: Arc<dyn TaskRunService>) -> Self {
        self.tasks = tasks;
        self
    }

    /// The pack registry the host serves with; `None` is the public registry.
    pub fn with_registry_url(mut self, registry_url: Option<String>) -> Self {
        self.registry_url = registry_url;
        self
    }

    pub fn with_native_executables(mut self, executables: NativeExecutables) -> Self {
        self.native_executables = executables;
        self
    }

    pub fn plugin_store_pin(&self) -> Option<&gents_pack::plugin::store::StoreReadPin> {
        self.plugins.store_pin()
    }

    pub fn plugin_home(&self) -> Option<&std::path::Path> {
        self.plugins.home()
    }

    pub fn node(&self) -> &Arc<EmbeddedNode> {
        &self.node
    }

    pub fn local_hostname(&self) -> &str {
        &self.local_hostname
    }

    pub fn local_subnet(&self) -> Option<&str> {
        self.local_subnet.as_deref()
    }
}
