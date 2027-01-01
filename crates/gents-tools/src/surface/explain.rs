use gents_protocol::tool_names::{
    ASK_TOOL_NAME, CONTEXT_BUDGET_TOOL_NAME, DB_TOOL_NAME, EXTERNAL_IMPORT_TOOL_NAME,
    MEMORY_TOOL_NAME, META_TOOL_NAMES, SESSION_HISTORY_TOOL_NAME,
};
use rapidhash::RapidHashSet;
use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;

use crate::native::{agent_tool_names, background_tool_names};

use super::{AgentToolSurfaceConfig, RuntimeToolAvailability, ToolPolicySurface, ToolSurface};

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ToolSurfaceExplanation {
    pub tool_names: Vec<String>,
    /// The granted tools the model is not shown; `script` reaches them.
    pub hidden_tool_names: Vec<String>,
    pub policy: ToolSurfacePolicyTrace,
    pub included: BTreeMap<String, Vec<String>>,
    pub excluded: BTreeMap<String, Vec<String>>,
    pub unavailable: BTreeMap<String, Vec<String>>,
    pub warnings: Vec<ToolSurfaceWarning>,
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ToolSurfaceWarning {
    pub code: String,
    pub message: String,
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize, PartialEq, Eq, Default)]
pub struct ToolSurfacePolicyTrace {
    pub requested: BTreeMap<String, Vec<String>>,
    pub ceiling: BTreeMap<String, Vec<String>>,
    pub runtime: BTreeMap<String, Vec<String>>,
    pub effective: BTreeMap<String, Vec<String>>,
}

impl ToolSurfaceExplanation {
    #[cfg(test)]
    pub(crate) fn from_resolved(
        config: &AgentToolSurfaceConfig,
        surface: &ToolSurface,
    ) -> ToolSurfaceExplanation {
        Self::from_resolved_with_runtime(config, &RuntimeToolAvailability::all(), surface)
    }

    pub(crate) fn from_resolved_with_runtime(
        config: &AgentToolSurfaceConfig,
        availability: &RuntimeToolAvailability,
        surface: &ToolSurface,
    ) -> ToolSurfaceExplanation {
        let mut builder = ExplanationBuilder::default();

        builder.include_many("host", surface.host_tools.tool_names());
        explain_meta(config, surface, &mut builder);
        explain_goals(config, surface, &mut builder);
        explain_agents(config, surface, &mut builder);
        explain_background(config, surface, &mut builder);
        builder.include_many(
            "custom",
            surface
                .custom_tools
                .iter()
                .map(|tool| tool.name().to_string()),
        );
        explain_builtin_reads(config, surface, &mut builder);
        builder.include_many(
            "write_tools",
            surface
                .write_tools
                .iter()
                .map(|decl| decl.tool_name.clone()),
        );
        builder.include_many(
            "update_tools",
            surface
                .update_tools
                .iter()
                .map(|decl| decl.tool_name.clone()),
        );
        builder.include_many(
            "delete_tools",
            surface
                .delete_tools
                .iter()
                .map(|decl| decl.tool_name.clone()),
        );
        builder.include_many(
            "query_tools",
            surface
                .query_tools
                .iter()
                .map(|decl| decl.tool_name.clone()),
        );

        let tool_names = surface.tool_names();
        if surface.host_tools.tool_names().is_empty()
            && tool_names.iter().any(|name| {
                name == CONTEXT_BUDGET_TOOL_NAME
                    || name == SESSION_HISTORY_TOOL_NAME
                    || name == MEMORY_TOOL_NAME
                    || (name == DB_TOOL_NAME && surface.enable_defra_query)
            })
        {
            builder.warn(
                "host_ceiling_not_global",
                "ToolCeiling currently clamps host-native file/bash/CLI tools only; built-in read tools can still be model-callable.",
            );
        }
        let hidden_tool_names = gents_loop::tool_policy::presentation::hidden_names(
            &tool_names,
            surface.hidden_tool_names(),
        );
        let inert: Vec<&String> = surface
            .hidden_tool_names()
            .iter()
            .filter(|name| !hidden_tool_names.contains(name))
            .collect();
        if !inert.is_empty() {
            builder.warn(
                "hidden_tool_names_inactive",
                format!("hidden_tool_names {inert:?} are shown to the model: each is not on this surface, is a gateway (script, load_skill, process, agent), or script is not on this surface"),
            );
        }
        builder.finish(
            tool_names,
            hidden_tool_names,
            ToolSurfacePolicyTrace {
                requested: policy_summary(config.agent_policy()),
                ceiling: policy_summary(config.ceiling_policy()),
                runtime: policy_summary(&availability.policy),
                effective: policy_summary(&config.static_policy().meet(&availability.policy)),
            },
        )
    }
}

impl AgentToolSurfaceConfig {
    pub fn explain_with_runtime(
        &self,
        mcp_services_online: bool,
        own_node_did: &str,
        active_agent_dids: &RapidHashSet<String>,
    ) -> ToolSurfaceExplanation {
        let availability = RuntimeToolAvailability::for_mcp_presence(mcp_services_online);
        let surface = self.resolve_with_available_agent_targets_for_runtime_availability(
            availability.clone(),
            own_node_did,
            active_agent_dids,
        );
        ToolSurfaceExplanation::from_resolved_with_runtime(self, &availability, &surface)
    }

    pub(crate) fn resolve_with_available_agent_targets_for_runtime_availability(
        &self,
        availability: RuntimeToolAvailability,
        own_node_did: &str,
        active_agent_dids: &RapidHashSet<String>,
    ) -> ToolSurface {
        let mut agent_tools = self.agent_tools().clone();
        agent_tools.targets.retain(|target| {
            target.target_node_did != own_node_did || active_agent_dids.contains(&target.agent_did)
        });
        self.resolve_with_agent_tools_for_runtime_availability(availability, agent_tools)
    }

    pub fn explain_with_runtime_availability(
        &self,
        availability: RuntimeToolAvailability,
        own_node_did: &str,
        active_agent_dids: &RapidHashSet<String>,
    ) -> ToolSurfaceExplanation {
        let surface = self.resolve_with_available_agent_targets_for_runtime_availability(
            availability.clone(),
            own_node_did,
            active_agent_dids,
        );
        ToolSurfaceExplanation::from_resolved_with_runtime(self, &availability, &surface)
    }
}

#[derive(Default)]
struct ExplanationBuilder {
    included: BTreeMap<String, BTreeSet<String>>,
    excluded: BTreeMap<String, BTreeSet<String>>,
    unavailable: BTreeMap<String, BTreeSet<String>>,
    warnings: Vec<ToolSurfaceWarning>,
}

impl ExplanationBuilder {
    fn include_many<I>(&mut self, category: &str, names: I)
    where
        I: IntoIterator<Item = String>,
    {
        for name in names {
            self.insert(category, name, SurfaceStatus::Included);
        }
    }

    fn exclude(&mut self, category: &str, name: impl Into<String>) {
        self.insert(category, name.into(), SurfaceStatus::Excluded);
    }

    fn unavailable(&mut self, category: &str, name: impl Into<String>) {
        self.insert(category, name.into(), SurfaceStatus::Unavailable);
    }

    fn warn(&mut self, code: impl Into<String>, message: impl Into<String>) {
        let code = code.into();
        if self.warnings.iter().any(|warning| warning.code == code) {
            return;
        }
        self.warnings.push(ToolSurfaceWarning {
            code,
            message: message.into(),
        });
    }

    fn finish(
        self,
        tool_names: Vec<String>,
        hidden_tool_names: Vec<String>,
        policy: ToolSurfacePolicyTrace,
    ) -> ToolSurfaceExplanation {
        ToolSurfaceExplanation {
            tool_names,
            hidden_tool_names,
            policy,
            included: into_vec_map(self.included),
            excluded: into_vec_map(self.excluded),
            unavailable: into_vec_map(self.unavailable),
            warnings: self.warnings,
        }
    }

    fn insert(&mut self, category: &str, name: String, status: SurfaceStatus) {
        let map = match status {
            SurfaceStatus::Included => &mut self.included,
            SurfaceStatus::Excluded => &mut self.excluded,
            SurfaceStatus::Unavailable => &mut self.unavailable,
        };
        map.entry(category.to_string()).or_default().insert(name);
    }
}

enum SurfaceStatus {
    Included,
    Excluded,
    Unavailable,
}

fn into_vec_map(map: BTreeMap<String, BTreeSet<String>>) -> BTreeMap<String, Vec<String>> {
    map.into_iter()
        .map(|(category, names)| (category, names.into_iter().collect()))
        .collect()
}

fn explain_meta(
    config: &AgentToolSurfaceConfig,
    surface: &ToolSurface,
    builder: &mut ExplanationBuilder,
) {
    let mut empty_selections = config
        .remote_tools()
        .into_iter()
        .flat_map(|remote| &remote.services)
        .filter(|service| service.tool_names.is_empty())
        .map(|service| service.mcp_service_id.clone())
        .collect::<Vec<_>>();
    empty_selections.sort();
    empty_selections.dedup();
    if !empty_selections.is_empty() {
        builder.warn(
            "mcp_service_has_no_selected_tools",
            format!(
                "No tool_names are selected for MCP services: {}. Empty lists grant no tools in either presentation style; configure exact tool_names in remote.services.",
                empty_selections.join(", "),
            ),
        );
    }
    if surface.include_meta_tools {
        builder.include_many(
            "meta_mcp",
            crate::mcp::meta::presented_tool_names(
                surface.remote_tools.as_ref().unwrap_or(&Default::default()),
                &surface.allowed_mcp_service_ids,
            ),
        );
        if surface.allowed_mcp_service_ids.is_empty() {
            builder.warn(
                "mcp_empty_allowlist_none",
                "allowed_mcp_service_ids is empty, so no MCP service is callable.",
            );
        }
        return;
    }

    let configured = config.remote_tools().map(|remote| {
        crate::mcp::meta::presented_tool_names(remote, config.allowed_mcp_service_ids())
    });
    for name in configured.unwrap_or_else(|| {
        META_TOOL_NAMES
            .iter()
            .map(|name| name.to_string())
            .collect()
    }) {
        if config.meta_tools_requested() {
            builder.unavailable("meta_mcp", name.to_string());
        } else {
            builder.exclude("meta_mcp", name.to_string());
        }
    }
    if config.meta_tools_requested() {
        if config.allowed_mcp_service_ids().is_empty() {
            builder.warn(
                "mcp_empty_allowlist_none",
                "Meta tools are configured on, but allowed_mcp_service_ids grants no MCP service.",
            );
        } else {
            builder.warn(
                "meta_requested_no_online_mcp",
                "Meta tools are configured on, but no node-local enabled ToolServiceRegistry row is currently available.",
            );
        }
    }
}

fn explain_goals(
    config: &AgentToolSurfaceConfig,
    surface: &ToolSurface,
    builder: &mut ExplanationBuilder,
) {
    let name = gents_protocol::goal_names::GOAL_TOOL_NAME;
    if surface.includes_goal_tools() {
        builder.include_many("goal", [name.to_string()]);
    } else if config.goal_tools_requested() {
        builder.unavailable("goal", name);
    } else {
        builder.exclude("goal", name);
    }
}

fn explain_agents(
    config: &AgentToolSurfaceConfig,
    surface: &ToolSurface,
    builder: &mut ExplanationBuilder,
) {
    let included = agent_tool_names(&surface.agent_tools);
    let agent_new_included = surface.agent_tools.agent_new_enabled();
    if !included.is_empty() {
        builder.include_many("agent", included);
    }
    if agent_new_included {
        return;
    }
    if config.agent_tools().agent_new_enabled() {
        builder.warn(
            "agent_targets_unavailable",
            "agent new is configured, but every local target's agent is inactive.",
        );
    } else if !surface.agent_tools.tools_enabled() {
        builder.exclude("agent", gents_protocol::tool_names::AGENT_TOOL_NAME);
    }
}

fn explain_background(
    config: &AgentToolSurfaceConfig,
    surface: &ToolSurface,
    builder: &mut ExplanationBuilder,
) {
    let included = background_tool_names(&surface.background_tools);
    if !included.is_empty() {
        builder.include_many("background_process", included);
    } else if config.background_tools().tools_enabled() {
        builder.unavailable(
            "background_process",
            gents_protocol::tool_names::PROCESS_TOOL_NAME,
        );
    } else {
        builder.exclude(
            "background_process",
            gents_protocol::tool_names::PROCESS_TOOL_NAME,
        );
    }
}

fn explain_builtin_reads(
    config: &AgentToolSurfaceConfig,
    surface: &ToolSurface,
    builder: &mut ExplanationBuilder,
) {
    if surface.enable_context_budget_tool {
        builder.include_many("built_in_read", [CONTEXT_BUDGET_TOOL_NAME.to_string()]);
    } else if config.context_budget_requested() {
        builder.unavailable("built_in_read", CONTEXT_BUDGET_TOOL_NAME);
    } else {
        builder.exclude("built_in_read", CONTEXT_BUDGET_TOOL_NAME);
    }

    if surface.enable_schema_tool {
        builder.include_many("schema", [DB_TOOL_NAME.to_string()]);
    } else {
        builder.exclude("schema", DB_TOOL_NAME);
    }
    if surface.enable_p2p_tool {
        builder.include_many("p2p", [DB_TOOL_NAME.to_string()]);
    } else {
        builder.exclude("p2p", DB_TOOL_NAME);
    }
    if surface.enable_session_history_tool {
        builder.include_many("built_in_read", [SESSION_HISTORY_TOOL_NAME.to_string()]);
    } else {
        builder.exclude("built_in_read", SESSION_HISTORY_TOOL_NAME);
    }
    builder.include_many("question", [ASK_TOOL_NAME.to_string()]);
    if surface.enable_memory_tool {
        builder.include_many("built_in_read", [MEMORY_TOOL_NAME.to_string()]);
    } else {
        builder.exclude("built_in_read", MEMORY_TOOL_NAME);
    }
    if surface.enable_external_import_tool {
        builder.include_many("external_import", [EXTERNAL_IMPORT_TOOL_NAME.to_string()]);
    } else {
        builder.exclude("external_import", EXTERNAL_IMPORT_TOOL_NAME);
    }

    if surface.enable_defra_query {
        builder.include_many("built_in_read", [DB_TOOL_NAME.to_string()]);
        if surface.defra_query_scope.is_unrestricted() {
            builder.warn(
                "defra_query_empty_scope_all",
                "db query has no collection allowlist (scope: all); protected collections and restricted fields remain blocked.",
            );
        }
    } else if config.defra_query_requested() {
        builder.unavailable("built_in_read", DB_TOOL_NAME);
    } else {
        builder.exclude("built_in_read", DB_TOOL_NAME);
    }

    if surface.self_config.enabled {
        builder.include_many(
            "self_config",
            crate::builtin::self_config::self_config_tool_names(&surface.self_config),
        );
    } else if config.self_config_requested() {
        builder.unavailable("self_config", gents_protocol::tool_names::CONFIG_TOOL_NAME);
    } else {
        builder.exclude("self_config", gents_protocol::tool_names::CONFIG_TOOL_NAME);
    }

    if let Some(lsp) = &surface.lsp {
        builder.include_many(
            "lsp",
            [gents_protocol::tool_names::LSP_TOOL_NAME.to_string()],
        );
        let sandbox_note = match (
            lsp.constraints.sandbox,
            gents_session::workspace::sandbox::host_sandbox_backend(),
        ) {
            (crate::native::CommandExecutionMode::Unrestricted, _) => {
                "Under the effective unrestricted execution mode, the server runs unsandboxed and may write outside the tool root."
            }
            (_, gents_session::workspace::sandbox::SandboxBackend::None) => {
                "On hosts without a kernel sandbox (macOS Seatbelt or Linux Landlock), the server cannot be sandboxed under the effective workspace_write mode."
            }
            (
                _,
                gents_session::workspace::sandbox::SandboxBackend::MacosSeatbelt
                | gents_session::workspace::sandbox::SandboxBackend::LinuxLandlock,
            ) => {
                "Under the effective sandboxed execution mode, server writes are confined to the tool root by the host kernel sandbox."
            }
        };
        builder.warn(
            "lsp_host_exec",
            format!(
                "enable_lsp starts host language-server processes (and their descendants) for the built-in catalog. Enabling the tools self-config category can activate any detected catalog server. {sandbox_note}"
            ),
        );
    } else {
        builder.exclude("lsp", gents_protocol::tool_names::LSP_TOOL_NAME);
    }
}

fn policy_summary(policy: &ToolPolicySurface) -> BTreeMap<String, Vec<String>> {
    let mut summary = BTreeMap::new();
    summary.insert(
        "host".to_string(),
        vec![
            format!("file:{:?}", policy.file),
            format!("bash:{:?}", policy.bash.tool),
            format!("bash_mode:{:?}", policy.bash.execution_mode),
            format!("bash_network:{:?}", policy.bash.network_mode),
            format!("bash_allowed:{}", policy.bash.allowed_argv_prefixes.kind()),
        ],
    );
    summary.insert(
        "p2p".to_string(),
        vec![
            format!("read:{}", policy.p2p_read),
            format!("mutate:{}", policy.permits_p2p_mutation()),
        ],
    );
    summary.insert(
        "schema".to_string(),
        vec![format!("enabled:{}", policy.schema_management)],
    );
    summary.insert(
        "built_in_read".to_string(),
        [
            (policy.context_budget, CONTEXT_BUDGET_TOOL_NAME),
            (policy.session_history, SESSION_HISTORY_TOOL_NAME),
            (policy.memory, MEMORY_TOOL_NAME),
            (policy.include_defra_query(), DB_TOOL_NAME),
        ]
        .into_iter()
        .filter_map(|(enabled, name)| enabled.then_some(name.to_string()))
        .collect(),
    );
    summary.insert(
        "query".to_string(),
        vec![
            format!("enabled:{}", policy.defra_query),
            format!("collections:{}", policy.defra_collections.kind()),
        ],
    );
    summary.insert(
        "self_config".to_string(),
        vec![
            format!("enabled:{}", policy.self_config),
            format!("categories:{}", policy.self_config_categories.kind()),
        ],
    );
    summary.insert(
        "meta_mcp".to_string(),
        vec![
            format!("enabled:{}", policy.meta),
            format!("services:{}", policy.mcp_services.kind()),
        ],
    );
    summary.insert(
        "goal".to_string(),
        vec![
            format!("tools:{}", policy.goal_tools),
            format!("create:{}", policy.goal_create),
        ],
    );
    summary.insert(
        "agent".to_string(),
        vec![
            format!("session_messages:{}", policy.session_messages),
            format!("targets:{}", policy.agent_targets.kind()),
        ],
    );
    summary.insert(
        "background_process".to_string(),
        vec![format!("tools:{}", policy.background_tools.kind())],
    );
    summary.insert(
        "skills".to_string(),
        vec![format!("enabled:{}", policy.skills)],
    );
    summary.insert(
        "write_tools".to_string(),
        vec![format!("scope:{}", policy.write_tools.kind())],
    );
    summary.insert(
        "delete_tools".to_string(),
        vec![format!("scope:{}", policy.delete_tools.kind())],
    );
    summary.insert(
        "query_tools".to_string(),
        vec![format!("scope:{}", policy.query_tools.kind())],
    );
    summary
}
