use gents_documents::{
    BashMode, BuiltInTools, DatastoreTools, FileToolMode, IntegrationTools, SelfConfigTools, Tools,
};

use super::ResolvedToolSelection;

/// Self-config categories permitted for pure-DB `TenantEngineer` agents
/// (Lean `SelfConfig.TenantToolsCeiling.allowedTenantSelfConfigCategories`).
pub const ALLOWED_TENANT_SELF_CONFIG_CATEGORIES: &[&str] =
    &["agent", "tools", "automation", "policy"];

/// Self-config categories restricted to Tier-1 Node-admin (`AdminEngineer`)
/// actors (`SelfConfig.TenantToolsCeiling.nodeOnlySelfConfigCategories`).
pub const NODE_ONLY_SELF_CONFIG_CATEGORIES: &[&str] =
    &["node", "backend", "profile", "mcp_service"];

pub const ENGINEER_MAILBOX_SURFACE_ID: &str = "engineer-mailbox";

/// Validate a candidate `Tools` document against the positive pure-DB
/// `TenantToolsCeiling` allowlist (`SelfConfig.TenantToolsCeiling.tenantToolCeiling`).
/// Returns `Ok(())` iff every privileged host, P2P, external-import, schema,
/// pack, MCP, workflow, mailbox, and node-only self-config field stays inside
/// the tenant ceiling.
pub fn validate_tools_against_tenant_ceiling(tools: &Tools) -> Result<(), Vec<String>> {
    let mut violations = Vec::new();
    if let Some(host) = &tools.host {
        if host
            .files
            .as_ref()
            .is_some_and(|f| f.mode != FileToolMode::Off)
        {
            violations.push("host.files is forbidden by tenant tool ceiling".to_owned());
        }
        if host.bash.as_ref().is_some_and(|b| b.mode != BashMode::Off) {
            violations.push("host.bash is forbidden by tenant tool ceiling".to_owned());
        }
        if !host.cli.is_empty() {
            violations.push("host.cli is forbidden by tenant tool ceiling".to_owned());
        }
        if host.root.is_some() {
            violations.push("host.root is forbidden by tenant tool ceiling".to_owned());
        }
    }
    if tools
        .remote
        .as_ref()
        .is_some_and(|remote| !remote.services.is_empty())
    {
        violations.push("remote.services is forbidden by tenant tool ceiling".to_owned());
    }
    if let Some(agents) = &tools.agents {
        if agents.enabled == Some(true) || !agents.target_ids.is_empty() {
            violations.push("agents delegation is forbidden by tenant tool ceiling".to_owned());
        }
    }
    if let Some(built_ins) = &tools.built_ins {
        if built_ins.enable_external_import_tool == Some(true) {
            violations.push(
                "built_ins.enable_external_import_tool is forbidden by tenant tool ceiling"
                    .to_owned(),
            );
        }
        if built_ins.enable_p2p_tool == Some(true) {
            violations
                .push("built_ins.enable_p2p_tool is forbidden by tenant tool ceiling".to_owned());
        }
        if built_ins.enable_p2p_mutations == Some(true) {
            violations.push(
                "built_ins.enable_p2p_mutations is forbidden by tenant tool ceiling".to_owned(),
            );
        }
        if built_ins.enable_schema_tool == Some(true) {
            violations.push(
                "built_ins.enable_schema_tool is forbidden by tenant tool ceiling".to_owned(),
            );
        }
    }
    if let Some(datastore) = &tools.datastore {
        if datastore.enable_defra_query == Some(true)
            && datastore
                .defra_query_collections
                .as_ref()
                .is_none_or(Vec::is_empty)
        {
            violations.push(
                "datastore.enable_defra_query without explicit collection allowlist is forbidden by tenant tool ceiling"
                    .to_owned(),
            );
        }
        if datastore
            .datastore_tool_surface_ids
            .as_ref()
            .is_some_and(|ids| ids.iter().any(|id| id == ENGINEER_MAILBOX_SURFACE_ID))
        {
            violations.push(
                "datastore.datastore_tool_surface_ids may not bind engineer-mailbox under tenant tool ceiling"
                    .to_owned(),
            );
        }
    }
    if let Some(integrations) = &tools.integrations {
        if integrations.lsp.is_some() {
            violations.push("integrations.lsp is forbidden by tenant tool ceiling".to_owned());
        }
        if let Some(plugins) = &integrations.plugins {
            for plugin in plugins {
                if plugin.job.is_some() {
                    violations.push(format!(
                        "integrations.plugins[{}].job is forbidden by tenant tool ceiling",
                        plugin.plugin
                    ));
                }
                if plugin
                    .digest
                    .as_deref()
                    .is_none_or(|digest| digest.trim().is_empty())
                {
                    violations.push(format!(
                        "integrations.plugins[{}] requires a non-empty pinned digest under tenant tool ceiling",
                        plugin.plugin
                    ));
                }
            }
        }
    }
    if let Some(self_config) = &tools.self_config {
        if self_config.enable_pack_install == Some(true) {
            violations.push(
                "self_config.enable_pack_install is forbidden by tenant tool ceiling".to_owned(),
            );
        }
        if self_config.enable_pack_authority == Some(true) {
            violations.push(
                "self_config.enable_pack_authority is forbidden by tenant tool ceiling".to_owned(),
            );
        }
        if self_config.self_config_no_lockout == Some(false) {
            violations.push(
                "self_config.self_config_no_lockout must remain enabled under tenant tool ceiling"
                    .to_owned(),
            );
        }
        if let Some(categories) = &self_config.self_config_categories {
            for category in categories {
                if !ALLOWED_TENANT_SELF_CONFIG_CATEGORIES.contains(&category.as_str()) {
                    violations.push(format!(
                        "self_config category {category:?} is forbidden by tenant tool ceiling"
                    ));
                }
            }
        } else if self_config.enable_self_config == Some(true) {
            // Unset categories default to core spine including `profile` (node-only!).
            violations.push(
                "self_config.self_config_categories must be explicitly bounded under tenant tool ceiling"
                    .to_owned(),
            );
        }
    }
    if violations.is_empty() {
        Ok(())
    } else {
        Err(violations)
    }
}

/// Positive field-by-field runtime consumption clamp for `Tools`
/// (`SelfConfig.TenantToolsCeiling.clampToTenantCeiling`).
/// Every field is constructed explicitly so newly added privileged fields can
/// never leak through a wildcard record update.
pub fn clamp_tools_to_tenant_ceiling(tools: &Tools) -> Tools {
    let clamped_built_ins = tools.built_ins.as_ref().map(|built_ins| BuiltInTools {
        enable_goal_tools: built_ins.enable_goal_tools,
        enable_goal_creation: match (built_ins.enable_goal_tools, built_ins.enable_goal_creation) {
            (Some(true), Some(true)) => Some(true),
            _ => Some(false),
        },
        enable_session_history_tool: built_ins.enable_session_history_tool,
        enable_memory_tool: built_ins.enable_memory_tool,
        memory_recall: built_ins.memory_recall.clone(),
        enable_external_import_tool: Some(false),
        enable_schema_tool: Some(false),
        enable_p2p_tool: Some(false),
        enable_p2p_mutations: Some(false),
        enable_context_budget: built_ins.enable_context_budget,
    });
    let clamped_datastore = tools.datastore.as_ref().map(|ds| {
        let filtered_surfaces = ds.datastore_tool_surface_ids.as_ref().map(|ids| {
            ids.iter()
                .filter(|id| id.as_str() != ENGINEER_MAILBOX_SURFACE_ID)
                .cloned()
                .collect::<Vec<_>>()
        });
        let has_explicit_query_allowlist = ds
            .defra_query_collections
            .as_ref()
            .is_some_and(|cols| !cols.is_empty());
        DatastoreTools {
            enable_defra_query: Some(
                ds.enable_defra_query == Some(true) && has_explicit_query_allowlist,
            ),
            defra_query_collections: ds.defra_query_collections.clone(),
            datastore_tool_surface_ids: filtered_surfaces,
            write_collections: ds.write_collections.clone(),
        }
    });
    let clamped_integrations = tools.integrations.as_ref().and_then(|integrations| {
        let filtered_plugins = integrations.plugins.as_ref().map(|plugins| {
            plugins
                .iter()
                .filter(|plugin| {
                    plugin.job.is_none()
                        && plugin
                            .digest
                            .as_deref()
                            .is_some_and(|digest| !digest.trim().is_empty())
                })
                .cloned()
                .collect::<Vec<_>>()
        });
        filtered_plugins
            .as_ref()
            .is_some_and(|plugins| !plugins.is_empty())
            .then_some(IntegrationTools {
                lsp: None,
                plugins: filtered_plugins,
            })
    });
    let clamped_self_config = tools.self_config.as_ref().map(|sc| {
        let filtered_categories = sc
            .self_config_categories
            .as_ref()
            .map(|cats| {
                cats.iter()
                    .filter(|cat| ALLOWED_TENANT_SELF_CONFIG_CATEGORIES.contains(&cat.as_str()))
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        SelfConfigTools {
            enable_self_config: Some(
                sc.enable_self_config == Some(true) && !filtered_categories.is_empty(),
            ),
            self_config_categories: Some(filtered_categories),
            self_config_no_lockout: Some(true),
            self_config_preview: sc.self_config_preview,
            enable_pack_install: Some(false),
            enable_pack_authority: Some(false),
        }
    });
    Tools {
        tools_id: tools.tools_id.clone(),
        node_did: tools.node_did.clone(),
        display_name: tools.display_name.clone(),
        host: None,
        remote: None,
        agents: None,
        built_ins: clamped_built_ins,
        datastore: clamped_datastore,
        integrations: clamped_integrations,
        self_config: clamped_self_config,
        tags: tools.tags.clone(),
        hidden_tool_names: tools.hidden_tool_names.clone(),
    }
}

/// Clamp an already-resolved `ResolvedToolSelection` to the pure-DB tenant
/// ceiling (Consumer #2 in the live agent runtime snapshot builder).
pub fn clamp_selection_to_tenant_ceiling(
    selection: ResolvedToolSelection,
) -> ResolvedToolSelection {
    let clamped_categories = selection
        .self_config_categories
        .map(|cats| {
            cats.into_iter()
                .filter(|cat| ALLOWED_TENANT_SELF_CONFIG_CATEGORIES.contains(&cat.as_str()))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let clamped_plugins = selection
        .plugin_tools
        .into_iter()
        .filter(|plugin| {
            plugin.job.is_none()
                && plugin
                    .digest
                    .as_deref()
                    .is_some_and(|digest| !digest.trim().is_empty())
        })
        .collect::<Vec<_>>();
    let has_explicit_query_allowlist = !selection.defra_query_collections.is_empty();
    let filtered_write_tools = selection
        .write_tools
        .into_iter()
        .filter(|tool| {
            selection
                .surface_of_tool
                .get(&tool.tool_name)
                .map(String::as_str)
                != Some(ENGINEER_MAILBOX_SURFACE_ID)
        })
        .collect::<Vec<_>>();
    let filtered_update_tools = selection
        .update_tools
        .into_iter()
        .filter(|tool| {
            selection
                .surface_of_tool
                .get(&tool.tool_name)
                .map(String::as_str)
                != Some(ENGINEER_MAILBOX_SURFACE_ID)
        })
        .collect::<Vec<_>>();
    let filtered_query_tools = selection
        .query_tools
        .into_iter()
        .filter(|tool| {
            selection
                .surface_of_tool
                .get(&tool.tool_name)
                .map(String::as_str)
                != Some(ENGINEER_MAILBOX_SURFACE_ID)
        })
        .collect::<Vec<_>>();
    let filtered_surface_map = selection
        .surface_of_tool
        .into_iter()
        .filter(|(_, surface)| surface != ENGINEER_MAILBOX_SURFACE_ID)
        .collect();
    ResolvedToolSelection {
        hidden_tool_names: selection.hidden_tool_names,
        file_tools: FileToolMode::Off,
        file_tool_root: None,
        bash: BashMode::Off,
        command_policy: None,
        cli_tool_names: Vec::new(),
        command_output_limits: Default::default(),
        timeouts: selection.timeouts,
        file_limits: selection.file_limits,
        max_instruction_chars: selection.max_instruction_chars,
        enable_meta_tools: selection.enable_meta_tools,
        enable_goal_tools: selection.enable_goal_tools,
        enable_goal_creation: selection.enable_goal_tools && selection.enable_goal_creation,
        allowed_mcp_service_ids: Vec::new(),
        remote_tools: None,
        required_mcp_service_ids: Vec::new(),
        backgroundable_tool_names: Vec::new(),
        background_limit: selection.background_limit,
        enable_session_history_tool: selection.enable_session_history_tool,
        enable_memory_tool: selection.enable_memory_tool,
        memory_recall: selection.memory_recall,
        enable_external_import_tool: false,
        enable_schema_tool: false,
        enable_p2p_tool: false,
        enable_p2p_mutations: false,
        enable_context_budget: selection.enable_context_budget,
        enable_defra_query: selection.enable_defra_query && has_explicit_query_allowlist,
        defra_query_collections: selection.defra_query_collections,
        application_write_collections: selection.application_write_collections,
        write_tools: filtered_write_tools,
        update_tools: filtered_update_tools,
        query_tools: filtered_query_tools,
        surface_of_tool: filtered_surface_map,
        enable_self_config: selection.enable_self_config && !clamped_categories.is_empty(),
        self_config_categories: Some(clamped_categories),
        self_config_no_lockout: true,
        self_config_preview: selection.self_config_preview,
        enable_pack_install: false,
        enable_pack_authority: false,
        enable_lsp: false,
        lsp_config: None,
        plugin_tools: clamped_plugins,
        tenant_bounded: true,
    }
}
