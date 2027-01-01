use rapidhash::RapidHashSet;

use anyhow::Result;
use defra_node::Node as EmbeddedNode;

use crate::native::ToolSet;

use super::build::{
    build_host_tools, dedupe_agent_targets, dedupe_strings, downgrade_bash, downgrade_file_tools,
    enabled_mcp_service_ids, measured_available_mcp_service_ids, HostToolsRequest,
};
use super::modes::ToolCeiling;
use super::policy::{EndpointScope, RuntimeToolAvailability, ToolPolicySurface};
use super::selection::{BackgroundToolConfig, CustomToolFactory, ResolvedToolSelection};
use super::ToolSurface;
use gents_documents::{
    AgentToolConfig, DeleteToolDecl, QueryToolDecl, UpdateToolDecl, WriteToolDecl,
};
use gents_documents::{BashMode, FileToolMode};

#[derive(Clone)]
pub struct AgentToolSurfaceConfig {
    hidden_tool_names: Vec<String>,
    host_tools: ToolSet,
    root_execution_guard: Option<super::RootExecutionGuard>,
    max_instruction_chars: usize,
    enable_meta_tools: bool,
    enable_goal_tools: bool,
    enable_goal_creation: bool,
    allowed_mcp_service_ids: Vec<String>,
    remote_tools: Option<gents_documents::RemoteTools>,
    required_mcp_service_ids: Vec<String>,
    agent_tools: AgentToolConfig,
    background_tools: BackgroundToolConfig,
    /// Selected plugin tools the policy would allow in the background. A
    /// plugin joins `background_tools` only once its installed artifact is
    /// known to import `host_call` (a live script that suspends across its
    /// own tool calls); every other plugin is a finite foreground call, so
    /// selecting one never adds the process tools to an Agent's surface.
    background_plugins: Vec<String>,
    custom_tools: Vec<CustomToolFactory>,
    enable_context_budget_tool: bool,
    enable_session_history_tool: bool,
    enable_memory_tool: bool,
    memory_recall: gents_documents::tool_limits::MemoryRecallLimits,
    enable_external_import_tool: bool,
    enable_schema_tool: bool,
    enable_defra_query: bool,
    defra_query_collections: Vec<String>,
    application_write_collections: Vec<String>,
    write_tools: Vec<WriteToolDecl>,
    update_tools: Vec<UpdateToolDecl>,
    delete_tools: Vec<DeleteToolDecl>,
    query_tools: Vec<QueryToolDecl>,
    surface_of_tool: std::collections::BTreeMap<String, String>,
    plugin_tools: Vec<gents_documents::PluginToolRef>,
    self_config: super::SelfConfigToolConfig,
    agent_policy: ToolPolicySurface,
    ceiling_policy: ToolPolicySurface,
    static_policy: ToolPolicySurface,
    lsp_config: Option<String>,
    lsp_action_timeout: super::BoundedTimeout,
}

impl AgentToolSurfaceConfig {
    pub fn meta_only() -> Self {
        let mut agent_policy = ToolPolicySurface::ceiling_with_host_modes(
            gents_documents::FileToolMode::Off,
            gents_documents::BashMode::Off,
        );
        agent_policy.goal_create = false;
        agent_policy.defra_query = false;
        agent_policy.defra_collections = EndpointScope::none();
        agent_policy.self_config = false;
        agent_policy.schema_management = false;
        agent_policy.p2p_read = false;
        agent_policy.p2p_mutate = false;
        agent_policy.memory = false;
        agent_policy.external_import = false;
        agent_policy.context_budget = false;
        agent_policy.self_config_categories = EndpointScope::none();
        Self {
            hidden_tool_names: Vec::new(),
            host_tools: ToolSet::meta_only(),
            root_execution_guard: None,
            max_instruction_chars: gents_documents::tool_limits::DEFAULT_MAX_INSTRUCTION_CHARS,
            enable_meta_tools: true,
            enable_goal_tools: true,
            enable_goal_creation: false,
            allowed_mcp_service_ids: Vec::new(),
            remote_tools: None,
            required_mcp_service_ids: Vec::new(),
            agent_tools: AgentToolConfig::default(),
            background_tools: BackgroundToolConfig::default(),
            background_plugins: Vec::new(),
            custom_tools: Vec::new(),
            enable_context_budget_tool: false,
            enable_session_history_tool: true,
            enable_memory_tool: false,
            memory_recall: gents_documents::tool_limits::MemoryRecallLimits::default(),
            enable_external_import_tool: false,
            enable_schema_tool: false,
            enable_defra_query: false,
            defra_query_collections: Vec::new(),
            application_write_collections: Vec::new(),
            write_tools: Vec::new(),
            update_tools: Vec::new(),
            delete_tools: Vec::new(),
            query_tools: Vec::new(),
            surface_of_tool: Default::default(),
            plugin_tools: Vec::new(),
            self_config: super::SelfConfigToolConfig::default(),
            agent_policy: agent_policy.clone(),
            ceiling_policy: ToolPolicySurface::ceiling_with_host_modes(
                gents_documents::FileToolMode::Off,
                gents_documents::BashMode::Off,
            ),
            static_policy: agent_policy,
            lsp_config: None,
            lsp_action_timeout: super::BoundedTimeout::lsp_action(None, None),
        }
    }

    pub fn from_selection(
        agent_name: &str,
        selection: ResolvedToolSelection,
        ceiling: &ToolCeiling,
        custom_tools: Vec<CustomToolFactory>,
    ) -> Result<Self> {
        Self::from_selection_with_agent_tools(
            agent_name,
            selection,
            ceiling,
            AgentToolConfig::default(),
            custom_tools,
        )
    }

    pub fn from_tools_document(
        agent_name: &str,
        tools: &gents_documents::Tools,
        ceiling: &ToolCeiling,
        custom_tools: Vec<CustomToolFactory>,
    ) -> Result<Self> {
        Self::from_tools_document_with_surfaces(agent_name, tools, &[], ceiling, custom_tools)
    }

    pub fn from_tools_document_with_surfaces(
        agent_name: &str,
        tools: &gents_documents::Tools,
        surfaces: &[gents_documents::DatastoreToolSurfaceDocument],
        ceiling: &ToolCeiling,
        custom_tools: Vec<CustomToolFactory>,
    ) -> Result<Self> {
        Self::from_tools_documents(agent_name, tools, surfaces, &[], ceiling, custom_tools)
    }

    pub fn from_tools_documents(
        agent_name: &str,
        tools: &gents_documents::Tools,
        surfaces: &[gents_documents::DatastoreToolSurfaceDocument],
        targets: &[gents_documents::AgentTargetDocument],
        ceiling: &ToolCeiling,
        custom_tools: Vec<CustomToolFactory>,
    ) -> Result<Self> {
        Self::from_tools_documents_for_tier(
            agent_name,
            tools,
            surfaces,
            targets,
            ceiling,
            custom_tools,
            false,
        )
    }

    /// Build `AgentToolSurfaceConfig` with optional `TenantToolsCeiling`
    /// enforcement (`SelfConfig.TenantToolsCeiling.effectiveToolSurface`).
    pub fn from_tools_documents_for_tier(
        agent_name: &str,
        tools: &gents_documents::Tools,
        surfaces: &[gents_documents::DatastoreToolSurfaceDocument],
        targets: &[gents_documents::AgentTargetDocument],
        ceiling: &ToolCeiling,
        custom_tools: Vec<CustomToolFactory>,
        enforce_tenant_ceiling: bool,
    ) -> Result<Self> {
        let effective_tools_owned;
        let effective_tools = if enforce_tenant_ceiling {
            effective_tools_owned = super::clamp_tools_to_tenant_ceiling(tools);
            &effective_tools_owned
        } else {
            tools
        };
        let merged = gents_documents::merge_datastore_tool_surfaces(effective_tools, surfaces)?;
        let mut resolved = ResolvedToolSelection::from_document(effective_tools)?;
        resolved.write_tools = merged.write_tools;
        resolved.update_tools = merged.update_tools;
        resolved.delete_tools = merged.delete_tools;
        resolved.query_tools = merged.query_tools;
        resolved.surface_of_tool = merged.surface_of_tool;
        if enforce_tenant_ceiling {
            resolved = super::clamp_selection_to_tenant_ceiling(resolved);
        }
        let effective_agent_tools = if enforce_tenant_ceiling {
            AgentToolConfig::default()
        } else {
            AgentToolConfig::from_document_with_targets(effective_tools, targets)?
        };
        Self::from_selection_with_agent_tools(
            agent_name,
            resolved,
            ceiling,
            effective_agent_tools,
            custom_tools,
        )
    }

    pub fn from_selection_with_agent_tools(
        agent_name: &str,
        selection: ResolvedToolSelection,
        ceiling: &ToolCeiling,
        agent_tools: AgentToolConfig,
        custom_tools: Vec<CustomToolFactory>,
    ) -> Result<Self> {
        let custom_tool_names = custom_tools
            .iter()
            .map(|tool| tool.name().to_string())
            .collect::<Vec<_>>();
        gents_documents::validate_surface_tool_names(
            &selection.write_tools,
            &selection.update_tools,
            &selection.delete_tools,
            &selection.query_tools,
            &selection.cli_tool_names,
            &custom_tool_names,
        )?;
        if selection.enable_lsp {
            gents_documents::LspConfigDocument::parse_operator(selection.lsp_config.as_deref())
                .map_err(|err| anyhow::anyhow!("invalid lsp_config: {err}"))?;
        }
        let agent_policy = ToolPolicySurface::from_selection(&selection, &agent_tools);
        let ceiling_policy = ceiling.policy().clone();
        let static_policy = ToolPolicySurface::effective(
            &agent_policy,
            &ceiling_policy,
            &ToolPolicySurface::runtime_all(),
        );
        let ResolvedToolSelection {
            hidden_tool_names,
            file_tools: requested_file_tools,
            file_tool_root,
            bash: requested_bash,
            command_policy,
            cli_tool_names,
            command_output_limits,
            timeouts,
            file_limits,
            max_instruction_chars,
            enable_meta_tools: _,
            enable_goal_tools: _,
            enable_goal_creation: _,
            allowed_mcp_service_ids,
            remote_tools,
            required_mcp_service_ids,
            backgroundable_tool_names,
            background_limit,
            enable_session_history_tool: _,
            enable_memory_tool,
            memory_recall,
            enable_external_import_tool,
            enable_schema_tool: _,
            enable_p2p_tool: _,
            enable_p2p_mutations: _,
            enable_context_budget,
            enable_defra_query: _,
            defra_query_collections: _,
            application_write_collections,
            write_tools,
            update_tools,
            delete_tools,
            query_tools,
            surface_of_tool,
            enable_self_config: _,
            self_config_categories: _,
            self_config_no_lockout,
            self_config_preview,
            enable_pack_install,
            enable_pack_authority,
            enable_lsp: _,
            lsp_config,
            plugin_tools,
            tenant_bounded,
        } = selection;
        let file_tools = downgrade_file_tools(agent_name, requested_file_tools, static_policy.file);
        let bash = downgrade_bash(agent_name, requested_bash, static_policy.bash.tool);
        let cli_tool_names = static_policy.filter_cli_names(cli_tool_names);
        let root_was_authored = file_tool_root.is_some();
        let host_tools = build_host_tools(HostToolsRequest {
            agent_name,
            file_tools,
            bash,
            command_policy,
            effective_bash: &static_policy.bash,
            file_tool_root: file_tool_root.as_deref(),
            cli_tool_names: &cli_tool_names,
            output_limits: &command_output_limits,
            timeouts: &timeouts,
            file_limits,
            enable_lsp: static_policy.lsp,
            ceiling,
        })?;
        let root_execution_guard = (file_tools != FileToolMode::Off
            || bash != BashMode::Off
            || !cli_tool_names.is_empty()
            || static_policy.lsp)
            .then(|| super::RootExecutionGuard {
                agent_did: agent_name.to_string(),
                selected_root: root_was_authored
                    .then(|| host_tools.read_root().map(ToOwned::to_owned))
                    .flatten(),
                ceiling_root: ceiling.root().map(ToOwned::to_owned),
                node_home: None,
            });

        let effective_allowed_mcp_service_ids =
            effective_string_allowlist(allowed_mcp_service_ids, &static_policy.mcp_services);
        let required_mcp_service_ids = dedupe_strings(required_mcp_service_ids);
        if !required_mcp_service_ids.is_empty() && !static_policy.meta {
            anyhow::bail!(
                "agent {agent_name} requires MCP services but meta tools are disabled by policy"
            );
        }
        for service_id in &required_mcp_service_ids {
            if !static_policy.mcp_services.permits(service_id) {
                anyhow::bail!(
                    "agent {agent_name} requires MCP service {service_id:?}, but the effective tool policy denies it"
                );
            }
            if !effective_allowed_mcp_service_ids.contains(service_id) {
                anyhow::bail!(
                    "agent {agent_name} requires MCP service {service_id:?}, but its MCP allowlist does not permit it"
                );
            }
        }

        let background_allowlist = dedupe_strings(
            static_policy
                .filter_background_tools(backgroundable_tool_names)
                .into_iter()
                .filter_map(|name| match (name.as_str(), bash) {
                    ("bash", BashMode::Off) => None,
                    _ => Some(name),
                })
                .collect(),
        );
        for name in &background_allowlist {
            let allowed_mcp_wrapper = static_policy.meta
                && remote_tools.as_ref().is_some_and(|remote| {
                    remote.services.iter().any(|service| {
                        static_policy.mcp_services.permits(&service.mcp_service_id)
                            && effective_allowed_mcp_service_ids.contains(&service.mcp_service_id)
                            && match service.style {
                                gents_documents::RemoteToolStyle::Discovery => {
                                    name == "call_tool" && !service.background_tool_names.is_empty()
                                }
                                gents_documents::RemoteToolStyle::Flat => {
                                    service.background_tool_names.iter().any(|tool| {
                                        crate::mcp::meta::flat_tool_name(
                                            &service.mcp_service_id,
                                            tool,
                                        ) == *name
                                    })
                                }
                            }
                    })
                });
            let selected_plugin = plugin_tools
                .iter()
                .any(|plugin| plugin.job.is_none() && plugin.tool_name() == name);
            if !allowed_mcp_wrapper
                && !selected_plugin
                && !host_tools.is_backgroundable_tool_name(name)
            {
                anyhow::bail!(
                    "agent {agent_name} backgroundable_tool_names entry {name:?} is not a registered backgroundable tool"
                );
            }
        }

        let (background_plugins, background_allowlist): (Vec<_>, Vec<_>) =
            background_allowlist.into_iter().partition(|name| {
                plugin_tools
                    .iter()
                    .any(|plugin| plugin.job.is_none() && plugin.tool_name() == name)
            });

        let mut effective_agent_targets = dedupe_agent_targets(agent_tools.targets);
        effective_agent_targets.retain(|target| {
            static_policy
                .agent_targets
                .permits(&(target.target_node_did.clone(), target.agent_did.clone()))
        });

        let application_write_collections =
            static_policy.application_write_collections_for_runtime(&application_write_collections);

        Ok(Self {
            hidden_tool_names,
            host_tools,
            root_execution_guard,
            max_instruction_chars,
            enable_meta_tools: static_policy.meta,
            enable_goal_tools: static_policy.include_goal_tools(),
            enable_goal_creation: static_policy.include_goal_creation(),
            allowed_mcp_service_ids: effective_allowed_mcp_service_ids,
            remote_tools,
            required_mcp_service_ids,
            agent_tools: AgentToolConfig {
                targets: effective_agent_targets,
                enabled: static_policy.session_messages,
            },
            background_tools: BackgroundToolConfig {
                allowlist: background_allowlist,
                timeouts: timeouts.background.clone(),
                limit: background_limit,
            },
            background_plugins,
            custom_tools,
            enable_context_budget_tool: static_policy.context_budget && enable_context_budget,
            enable_session_history_tool: static_policy.session_history,
            enable_memory_tool: static_policy.memory && enable_memory_tool,
            memory_recall,
            enable_external_import_tool: static_policy.external_import
                && enable_external_import_tool,
            enable_schema_tool: static_policy.schema_management,
            enable_defra_query: static_policy.include_defra_query(),
            defra_query_collections: static_policy.defra_query_collections_for_runtime(),
            application_write_collections: application_write_collections.clone(),
            write_tools: static_policy.write_decls_for_runtime(&write_tools),
            update_tools: static_policy.update_decls_for_runtime(&update_tools),
            delete_tools: static_policy.delete_decls_for_runtime(&delete_tools),
            query_tools: static_policy.query_decls_for_runtime(&query_tools),
            surface_of_tool,
            plugin_tools: plugin_tools
                .into_iter()
                .filter(|plugin| {
                    static_policy
                        .plugin_tools
                        .permits(&plugin.tool_name().to_string())
                })
                .collect(),
            self_config: super::SelfConfigToolConfig {
                enabled: static_policy.include_self_config(),
                agent_did: agent_name.to_string(),
                memory_enabled: static_policy.memory && enable_memory_tool,
                categories: static_policy.self_config_category_set(),
                no_lockout: self_config_no_lockout,
                preview: self_config_preview,
                enable_pack_install,
                enable_pack_authority,
                write_collections: application_write_collections.into_iter().collect(),
                enable_schema_tool: static_policy.schema_management,
                host_bash_write: static_policy.bash.permits_write(),
                tenant_bounded,
                tenant_catalog_acp: false,
                process_ceiling: super::SelfConfigProcessCeiling {
                    file_mode: ceiling.file_tools(),
                    bash_mode: ceiling.bash(),
                    root: ceiling.root().map(ToOwned::to_owned),
                },
                selected_plugins: Vec::new(),
                ceiling_plugins: match &ceiling_policy.plugin_tools {
                    EndpointScope::All => None,
                    scope => Some(scope.keys().into_iter().collect()),
                },
                registry_url: None,
                plugin_builder: None,
                ux_preview_assets: None,
            },
            agent_policy,
            ceiling_policy,
            static_policy,
            lsp_config,
            lsp_action_timeout: timeouts.lsp_action,
        })
    }

    pub fn host_tools(&self) -> &ToolSet {
        &self.host_tools
    }

    pub fn permits_host_bash_write(&self) -> bool {
        self.static_policy.bash.permits_write()
    }

    /// The workspace instruction text this Agent places in provider context.
    pub fn max_instruction_chars(&self) -> usize {
        self.max_instruction_chars
    }

    pub fn meta_tools_requested(&self) -> bool {
        self.enable_meta_tools
    }

    pub fn goal_tools_requested(&self) -> bool {
        self.enable_goal_tools
    }

    pub fn goal_creation_requested(&self) -> bool {
        self.enable_goal_creation
    }

    pub fn memory_tool_requested(&self) -> bool {
        self.enable_memory_tool
    }

    /// The limits for adding stored memory to a request's context, when the
    /// Agent has the memory tool and asked for injection.
    pub fn memory_injection(&self) -> Option<gents_documents::tool_limits::MemoryRecallLimits> {
        (self.enable_memory_tool && self.memory_recall.inject).then_some(self.memory_recall)
    }

    /// The limits for adding earlier sessions to a request's context, when the
    /// Agent has the sessions tool and asked for either source.
    pub fn session_injection(&self) -> Option<gents_documents::tool_limits::MemoryRecallLimits> {
        (self.enable_session_history_tool
            && (self.memory_recall.inject_sessions || self.memory_recall.inject_imported_sessions))
            .then_some(self.memory_recall)
    }

    pub(crate) fn defra_query_requested(&self) -> bool {
        self.enable_defra_query
    }

    pub(crate) fn self_config_requested(&self) -> bool {
        self.self_config.enabled
    }

    pub(crate) fn context_budget_requested(&self) -> bool {
        self.enable_context_budget_tool
    }

    pub(crate) fn remote_tools(&self) -> Option<&gents_documents::RemoteTools> {
        self.remote_tools.as_ref()
    }

    pub fn allowed_mcp_service_ids(&self) -> &[String] {
        &self.allowed_mcp_service_ids
    }

    pub fn required_mcp_service_ids(&self) -> &[String] {
        &self.required_mcp_service_ids
    }

    pub fn agent_tools(&self) -> &AgentToolConfig {
        &self.agent_tools
    }

    pub(crate) fn background_tools(&self) -> &BackgroundToolConfig {
        &self.background_tools
    }

    pub fn custom_tool_names(&self) -> Vec<String> {
        self.custom_tools
            .iter()
            .map(|tool| tool.name().to_string())
            .collect()
    }

    pub async fn resolve(
        &self,
        node: &std::sync::Arc<EmbeddedNode>,
        node_did: &str,
        plugins: &dyn crate::plugin_host::PluginHost,
    ) -> Result<ToolSurface> {
        self.resolve_with_agent_tools(node, node_did, plugins, AgentToolConfig::default())
            .await
    }

    async fn resolve_with_agent_tools(
        &self,
        node: &std::sync::Arc<EmbeddedNode>,
        node_did: &str,
        plugins: &dyn crate::plugin_host::PluginHost,
        agent_tools: AgentToolConfig,
    ) -> Result<ToolSurface> {
        let available_service_ids = enabled_mcp_service_ids(node, node_did).await?;
        if !self.required_mcp_service_ids.is_empty() {
            let measured_available = measured_available_mcp_service_ids(node, node_did).await?;
            let measured_available = measured_available.iter().collect::<RapidHashSet<_>>();
            let missing = self
                .required_mcp_service_ids
                .iter()
                .filter(|service_id| !measured_available.contains(service_id))
                .cloned()
                .collect::<Vec<_>>();
            if !missing.is_empty() {
                anyhow::bail!(
                    "required MCP services are not measured available: {}",
                    missing.join(", ")
                );
            }
        }
        let availability = RuntimeToolAvailability::from_online_mcp_services(available_service_ids);
        let mut surface =
            self.resolve_with_agent_tools_for_runtime_availability(availability, agent_tools);
        surface.plugin_resolutions = resolve_plugin_identities(plugins, &surface.plugin_tools)?;
        for (plugin, record) in &surface.plugin_resolutions {
            let name = plugin.tool_name();
            if record
                .as_ref()
                .is_some_and(|record| record.declaration.imports_host_call())
                && self
                    .background_plugins
                    .iter()
                    .any(|allowed| allowed == name)
                && !surface
                    .background_tools
                    .allowlist
                    .iter()
                    .any(|allowed| allowed == name)
            {
                surface.background_tools.allowlist.push(name.to_owned());
            }
        }
        Ok(surface)
    }

    #[cfg(test)]
    pub(crate) fn resolve_with_agent_tools_for_mcp_presence(
        &self,
        mcp_services_online: bool,
        agent_tools: AgentToolConfig,
    ) -> ToolSurface {
        self.resolve_with_agent_tools_for_runtime_availability(
            RuntimeToolAvailability::for_mcp_presence(mcp_services_online),
            agent_tools,
        )
    }

    pub fn resolve_with_agent_tools_for_runtime_availability(
        &self,
        availability: RuntimeToolAvailability,
        agent_tools: AgentToolConfig,
    ) -> ToolSurface {
        let effective_policy = self.static_policy.meet(&availability.policy);
        let include_meta_tools = effective_policy.include_meta_tools();
        let include_goal_tools = effective_policy.include_goal_tools();
        let include_goal_creation = effective_policy.include_goal_creation();
        let allowed_mcp_service_ids = effective_string_allowlist(
            self.allowed_mcp_service_ids.clone(),
            &effective_policy.mcp_services,
        );

        let effective_write_collections = effective_policy
            .application_write_collections_for_runtime(&self.application_write_collections);

        ToolSurface {
            withheld_agent_targets: Vec::new(),
            hidden_tool_names: self.hidden_tool_names.clone(),
            host_tools: self.host_tools.clone(),
            root_execution_guard: self.root_execution_guard.clone(),
            include_meta_tools,
            include_goal_tools,
            include_goal_creation,
            allowed_mcp_service_ids,
            remote_tools: self.remote_tools.clone(),
            agent_tools,
            background_tools: self.background_tools.clone(),
            custom_tools: self.custom_tools.clone(),
            enable_context_budget_tool: effective_policy.context_budget
                && self.enable_context_budget_tool,
            enable_session_history_tool: effective_policy.session_history,
            enable_memory_tool: effective_policy.memory && self.enable_memory_tool,
            enable_external_import_tool: effective_policy.external_import
                && self.enable_external_import_tool,
            enable_schema_tool: effective_policy.schema_management,
            enable_p2p_tool: effective_policy.p2p_read,
            enable_p2p_mutations: effective_policy.permits_p2p_mutation(),
            enable_defra_query: effective_policy.include_defra_query(),
            defra_query_scope: effective_policy.defra_query_collection_scope(),
            application_write_collections: effective_write_collections.clone(),
            write_tools: effective_policy.write_decls_for_runtime(&self.write_tools),
            update_tools: effective_policy.update_decls_for_runtime(&self.update_tools),
            delete_tools: effective_policy.delete_decls_for_runtime(&self.delete_tools),
            query_tools: effective_policy.query_decls_for_runtime(&self.query_tools),
            surface_of_tool: self.surface_of_tool.clone(),
            plugin_tools: self
                .plugin_tools
                .iter()
                .filter(|plugin| {
                    effective_policy
                        .plugin_tools
                        .permits(&plugin.tool_name().to_string())
                })
                .cloned()
                .collect(),
            plugin_resolutions: Vec::new(),
            enable_skills: effective_policy.skills,
            self_config: super::SelfConfigToolConfig {
                enabled: effective_policy.include_self_config(),
                memory_enabled: effective_policy.memory && self.enable_memory_tool,
                categories: effective_policy.self_config_category_set(),
                enable_schema_tool: effective_policy.schema_management,
                write_collections: effective_write_collections.into_iter().collect(),
                ..self.self_config.clone()
            },
            lsp: effective_policy.lsp.then_some(()).and_then(|()| {
                let doc =
                    gents_documents::LspConfigDocument::parse_operator(self.lsp_config.as_deref())
                        .unwrap_or_default();
                let servers = crate::native::lsp::merge_catalog(self.lsp_config.as_deref());
                let workspace = self
                    .host_tools
                    .read_root()
                    .map(ToOwned::to_owned)
                    .or_else(|| {
                        self.host_tools
                            .native_tools()
                            .iter()
                            .find_map(|tool| match tool {
                                crate::native::NativeTool::WriteFile { root }
                                | crate::native::NativeTool::EditFile { root }
                                | crate::native::NativeTool::BashUnrestricted { root, .. } => {
                                    Some(root.clone())
                                }
                                _ => None,
                            })
                    })
                    .unwrap_or_else(|| std::path::PathBuf::from("."));
                let overlay = doc
                    .network_mode
                    .as_deref()
                    .and_then(|mode| crate::native::CommandNetworkMode::parse(mode).ok());
                let constraints = crate::native::lsp::constraints_from_effective_policy(
                    &effective_policy,
                    overlay,
                )?;
                Some(crate::native::lsp::LspToolConfig {
                    lsp: true,
                    file: effective_policy.file,
                    digest: crate::native::lsp::config_digest(&workspace, &servers, &constraints),
                    workspace,
                    session_id: String::new(),
                    agent_did: self.self_config.agent_did.clone(),
                    servers,
                    constraints,
                    format_on_write: doc.format_on_write.unwrap_or(false),
                    diagnostics_on_write: doc.diagnostics_on_write.unwrap_or(false),
                    diagnostics_on_edit: doc.diagnostics_on_edit.unwrap_or(false),
                    diagnostics_deduplicate: doc.diagnostics_deduplicate.unwrap_or(false),
                    idle_timeout: doc.idle_timeout(),
                    action_timeout: self.lsp_action_timeout,
                })
            }),
        }
    }

    pub async fn resolve_with_available_agent_targets(
        &self,
        node: &std::sync::Arc<EmbeddedNode>,
        own_node_did: &str,
        active_agent_dids: &RapidHashSet<String>,
        plugins: &dyn crate::plugin_host::PluginHost,
    ) -> Result<ToolSurface> {
        let mut surface = self
            .resolve_with_agent_tools(node, own_node_did, plugins, self.agent_tools.clone())
            .await?;
        surface.retain_agent_targets(own_node_did, active_agent_dids);
        Ok(surface)
    }

    #[cfg(test)]
    pub(crate) fn resolve_with_available_agent_targets_for_mcp_presence(
        &self,
        mcp_services_online: bool,
        own_node_did: &str,
        active_agent_dids: &RapidHashSet<String>,
    ) -> ToolSurface {
        let mut agent_tools = self.agent_tools.clone();
        agent_tools.targets.retain(|target| {
            target.target_node_did != own_node_did || active_agent_dids.contains(&target.agent_did)
        });
        self.resolve_with_agent_tools_for_mcp_presence(mcp_services_online, agent_tools)
    }

    pub(crate) fn agent_policy(&self) -> &ToolPolicySurface {
        &self.agent_policy
    }

    pub(crate) fn ceiling_policy(&self) -> &ToolPolicySurface {
        &self.ceiling_policy
    }

    pub fn static_policy(&self) -> &ToolPolicySurface {
        &self.static_policy
    }

    #[cfg(test)]
    pub(super) fn self_config_config(&self) -> &super::SelfConfigToolConfig {
        &self.self_config
    }
}

impl Default for AgentToolSurfaceConfig {
    fn default() -> Self {
        Self::meta_only()
    }
}

fn resolve_plugin_identities(
    plugins: &dyn crate::plugin_host::PluginHost,
    plugin_tools: &[gents_documents::PluginToolRef],
) -> Result<
    Vec<(
        gents_documents::PluginToolRef,
        Option<gents_pack::plugin::store::InstalledPlugin>,
    )>,
> {
    plugin_tools
        .iter()
        .map(|plugin| {
            let record = match plugins.resolve(&plugin.plugin, plugin.digest.as_deref()) {
                Ok(record) => Some(record),
                Err(error)
                    if gents_pack::plugin::store::PublishedPluginReadError::error_chain_is_busy(
                        error.as_ref(),
                    ) =>
                {
                    return Err(error);
                }
                Err(_) => None,
            };
            Ok((plugin.clone(), record))
        })
        .collect()
}

fn effective_string_allowlist(
    requested: Vec<String>,
    scope: &EndpointScope<String, ()>,
) -> Vec<String> {
    match scope {
        EndpointScope::None => Vec::new(),
        EndpointScope::All => dedupe_strings(requested),
        EndpointScope::Only(keys) => {
            let requested = dedupe_strings(requested);
            requested
                .into_iter()
                .filter(|value| keys.contains_key(value))
                .collect()
        }
    }
}

impl std::fmt::Debug for AgentToolSurfaceConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentToolSurfaceConfig")
            .field("host_tools", &self.host_tools)
            .field("hidden_tool_names", &self.hidden_tool_names)
            .field("max_instruction_chars", &self.max_instruction_chars)
            .field("enable_meta_tools", &self.enable_meta_tools)
            .field("enable_goal_tools", &self.enable_goal_tools)
            .field("enable_goal_creation", &self.enable_goal_creation)
            .field("allowed_mcp_service_ids", &self.allowed_mcp_service_ids)
            .field("remote_tools", &self.remote_tools)
            .field("required_mcp_service_ids", &self.required_mcp_service_ids)
            .field("agent_tools", &self.agent_tools)
            .field("background_tools", &self.background_tools)
            .field("background_plugins", &self.background_plugins)
            .field(
                "custom_tools",
                &self
                    .custom_tools
                    .iter()
                    .map(|tool| tool.name())
                    .collect::<Vec<_>>(),
            )
            .field(
                "enable_context_budget_tool",
                &self.enable_context_budget_tool,
            )
            .field("enable_schema_tool", &self.enable_schema_tool)
            .field(
                "enable_session_history_tool",
                &self.enable_session_history_tool,
            )
            .field("enable_memory_tool", &self.enable_memory_tool)
            .field("memory_recall", &self.memory_recall)
            .field(
                "enable_external_import_tool",
                &self.enable_external_import_tool,
            )
            .field("enable_defra_query", &self.enable_defra_query)
            .field("defra_query_collections", &self.defra_query_collections)
            .field("write_tools", &self.write_tools)
            .field("update_tools", &self.update_tools)
            .field("delete_tools", &self.delete_tools)
            .field("query_tools", &self.query_tools)
            .field("agent_policy", &self.agent_policy)
            .field("ceiling_policy", &self.ceiling_policy)
            .field("static_policy", &self.static_policy)
            .field("lsp_config", &self.lsp_config)
            .finish()
    }
}
