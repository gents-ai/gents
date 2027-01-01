use gents_store::local::ProjectedOperationSource;
mod agent_with_tools;
mod behavior_config;
mod build;
mod explain;
mod modes;
mod output_budget;
mod pack_readers;
mod policy;
pub(crate) use gents_session::surface_root::presets;
mod publication;
pub(crate) use gents_session::surface_root::root_admission;
pub(crate) use gents_session::surface_root::root_publication;
mod runtime_context;
pub(crate) use gents_session::surface_root::selection;
mod source_policy;
pub mod starter_recipes;
#[cfg(test)]
mod tenant_ceiling;
pub(crate) use gents_session::surface_root::timeouts;

pub use agent_with_tools::AgentWithTools;
pub use behavior_config::AgentToolSurfaceConfig;
pub use build::measured_available_mcp_service_ids;
pub use build::measured_mcp_services_for_access;
pub use explain::{ToolSurfaceExplanation, ToolSurfaceWarning};
use gents_protocol::tool_names::{
    ASK_TOOL_NAME, CONTEXT_BUDGET_TOOL_NAME, DB_TOOL_NAME, EXTERNAL_IMPORT_TOOL_NAME,
    MEMORY_TOOL_NAME, SESSION_HISTORY_TOOL_NAME,
};
pub(crate) use gents_session::surface_root::configured_tool_selection;
use gents_session::surface_root::tenant_ceiling::{
    clamp_selection_to_tenant_ceiling, clamp_tools_to_tenant_ceiling,
};
pub use modes::ToolCeiling;
pub use output_budget::configured_output_budget;
pub use policy::{configured_defra_query_scope, configured_self_config_category_set};
pub use policy::{
    EndpointScope, RuntimeToolAvailability, ToolPolicyBash, ToolPolicySurface, ToolPolicyVersion,
    TOOL_POLICY_V1,
};
pub use publication::{
    publication_guard_until, PLUGIN_PUBLICATION_WAIT_EVENT_TARGET, PUBLICATION_WAIT,
};

/// Capability-layer policy for tool results that stay verbatim even behind the
/// sticky pruning cursor (Lean `Compaction.PruneCursor.preserveResultGate`'s
/// `protectedTool` input). Core stays capability-agnostic; plugin gateways such
/// as `script` inherit protection from host-observed child `AgentToolCall` rows.
pub fn is_prune_protected_tool(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "load_skill" | gents_protocol::goal_names::GOAL_TOOL_NAME | MEMORY_TOOL_NAME
    )
}

pub(crate) fn configured_node_operation_sources(
    tools: &gents_documents::Tools,
    surfaces: &[gents_documents::DatastoreToolSurfaceDocument],
    ceiling: &ToolCeiling,
) -> anyhow::Result<Vec<ProjectedOperationSource>> {
    let selection = configured_tool_selection(tools, surfaces)?;
    let agents = AgentToolConfig::from_document(tools)?;
    let mut policy =
        policy::ToolPolicySurface::from_selection(&selection, &agents).meet(ceiling.policy());
    if policy
        .delete_decls_for_runtime(&selection.delete_tools)
        .is_empty()
    {
        policy.delete_tools = EndpointScope::none();
    }
    Ok(policy.covered_node_operation_sources(selection.enable_pack_install))
}
pub(crate) fn configured_plugin_refs(
    tools: &gents_documents::Tools,
    ceiling: &ToolCeiling,
) -> anyhow::Result<Vec<gents_documents::PluginToolRef>> {
    let selection = selection::ResolvedToolSelection::from_document(tools)?;
    let agents = AgentToolConfig::from_document(tools)?;
    let policy =
        policy::ToolPolicySurface::from_selection(&selection, &agents).meet(ceiling.policy());
    Ok(selection
        .plugin_tools
        .into_iter()
        .filter(|plugin| policy.plugin_tools.permits(&plugin.tool_name().to_owned()))
        .collect())
}

#[cfg(any(test, feature = "test-fixtures"))]
pub use pack_readers::FAIL_GRANTS_FOR;
pub use pack_readers::{
    grant_pack_root_readers, grant_reader_command, pack_root_readers, planned_root_agents,
    publish_root_command, root_review, PackRootReader, PackRoots,
};
pub(crate) use root_admission::{
    agents_tool_root_readers, canonicalize_tools_root, load_workspace_root_policy_in_txn,
    published_root_docs_covering_in_txn, reader_grant_step, reader_grant_step_for,
    tool_root_reader, RootAccessVisibility, RootExecutionGuard, ToolRootReader,
};
#[cfg(test)]
use root_admission::{
    tool_root_refusal, tool_surface_reason, RootDenialKind, RootPublishing, ToolRootRefusal,
};
pub(crate) use root_publication::{
    ensure_workspace_root_if_absent_with_readers, grant_workspace_root_reader,
};
pub use runtime_context::ToolRuntimeContext;
pub(crate) use selection::{BackgroundToolConfig, CustomToolFactory, ResolvedToolSelection};
pub(crate) use timeouts::BoundedTimeout;

use rapidhash::{HashMapExt, RapidHashMap, RapidHashSet};
use std::path::PathBuf;

use anyhow::{Context, Result};
#[cfg(test)]
use gents_documents::{BashMode, FileToolMode};
use gents_loop::tool::ToolDyn;

use crate::builtin::defra_query::{build_defra_query_tool, BoundedQueryTool, CollectionScope};
use crate::builtin::defra_write::{BoundedDeleteTool, BoundedUpdateTool, BoundedWriteTool};
use crate::mcp::meta::build_meta_tools;
use crate::native::{
    agent_tool_names, background_tool_names, build_agent_tools, build_background_tools,
    build_context_budget_tool, build_goal_tools, build_session_history_tool, CliToolConfig,
    ToolSet,
};
use gents_documents::{
    AgentTargetDocument, AgentToolConfig, DeleteToolDecl, QueryToolDecl, UpdateToolDecl,
    WriteToolDecl,
};

/// Timeout of every built-in CLI registration; `CliTool.timeout_secs` overrides it per agent.
const DEFAULT_CLI_TIMEOUT_SECS: u64 = 10;

#[derive(Clone)]
pub struct ToolSurface {
    hidden_tool_names: Vec<String>,
    host_tools: ToolSet,
    root_execution_guard: Option<RootExecutionGuard>,
    include_meta_tools: bool,
    include_goal_tools: bool,
    include_goal_creation: bool,
    allowed_mcp_service_ids: Vec<String>,
    remote_tools: Option<gents_documents::RemoteTools>,
    agent_tools: AgentToolConfig,
    /// Selected local agent targets left out because the generation does not
    /// run their agent ([`Self::retain_agent_targets`]).
    withheld_agent_targets: Vec<AgentTargetDocument>,
    background_tools: BackgroundToolConfig,
    custom_tools: Vec<CustomToolFactory>,
    pub(crate) enable_context_budget_tool: bool,
    pub(crate) enable_session_history_tool: bool,
    pub(crate) enable_memory_tool: bool,
    pub(crate) enable_external_import_tool: bool,
    pub(crate) enable_schema_tool: bool,
    pub(crate) enable_p2p_tool: bool,
    pub(crate) enable_p2p_mutations: bool,
    pub(crate) enable_defra_query: bool,
    pub(crate) defra_query_scope: CollectionScope,
    pub(crate) application_write_collections: Vec<String>,
    pub(crate) write_tools: Vec<WriteToolDecl>,
    pub(crate) update_tools: Vec<UpdateToolDecl>,
    pub(crate) delete_tools: Vec<DeleteToolDecl>,
    pub(crate) query_tools: Vec<QueryToolDecl>,
    pub(crate) surface_of_tool: std::collections::BTreeMap<String, String>,
    pub(crate) plugin_tools: Vec<gents_documents::PluginToolRef>,
    /// The plugin tools above resolved against the host plugin store when the
    /// surface was resolved. It feeds the runtime configuration fingerprint and
    /// slot comparison through this struct's Debug, so installing, removing or
    /// replacing a plugin re-admits an Agent whose build failed on the missing
    /// tool. `None` records a not-installed or pin-mismatched plugin and never
    /// makes an Agent unavailable: building tools stays the fail-closed gate.
    pub(crate) plugin_resolutions: Vec<(
        gents_documents::PluginToolRef,
        Option<gents_pack::plugin::store::InstalledPlugin>,
    )>,
    pub(crate) enable_skills: bool,
    pub(crate) self_config: SelfConfigToolConfig,
    pub(crate) lsp: Option<crate::native::lsp::LspToolConfig>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SelfConfigToolConfig {
    pub enabled: bool,
    pub agent_did: String,
    /// Whether the Agent's Tools enable the memory tool, which an experience
    /// argument on a config write requires.
    pub memory_enabled: bool,
    pub categories: std::collections::BTreeSet<String>,
    pub no_lockout: bool,
    pub preview: bool,
    pub enable_pack_install: bool,
    pub enable_pack_authority: bool,
    pub write_collections: std::collections::BTreeSet<String>,
    /// Whether the Agent's Tools enable the schema tool, which installing a
    /// lens or a view source needs.
    pub enable_schema_tool: bool,
    /// Whether the Agent's effective tool surface grants `host.bash` write
    /// access (`BashMode::Unrestricted` with a write-capable execution mode).
    pub host_bash_write: bool,
    pub process_ceiling: SelfConfigProcessCeiling,
    /// The request's selected plugin tools, which `config plugin run` calls
    /// as the agent's own tool call would.
    pub selected_plugins: Vec<gents_documents::PluginToolRef>,
    /// The plugin tool names the process ceiling admits; `None` when it
    /// admits every plugin. `config plugin run` calls no plugin outside it,
    /// selected or not: an installed plugin runs with its installed grants.
    pub ceiling_plugins: Option<std::collections::BTreeSet<String>>,
    /// The pack registry the host serves with (`gents server --registry`);
    /// `None` is the public registry. Never taken from a tool call.
    pub registry_url: Option<String>,
    pub plugin_builder: Option<PathBuf>,
    /// The built page `ux preview` renders in (`gents server
    /// --ux-preview-assets`); `None` looks beside this build.
    pub ux_preview_assets: Option<PathBuf>,
    /// True when the agent is bounded by `TenantToolsCeiling` (non-Node-admin).
    pub tenant_bounded: bool,
    /// Initial native ACP `tenants#manage_agents` observation for tool
    /// definition rendering (`Tool::call` re-observes on every invocation).
    pub tenant_catalog_acp: bool,
}

pub(crate) use gents_session::surface_root::{
    resolve_effective_tool_root, SelfConfigProcessCeiling,
};

impl ToolSurface {
    pub fn root_execution_guard(&self) -> Option<&RootExecutionGuard> {
        self.root_execution_guard.as_ref()
    }

    pub fn source_fill_fields(&self) -> std::collections::BTreeSet<String> {
        self.write_tools
            .iter()
            .flat_map(|decl| decl.fields.iter())
            .chain(self.update_tools.iter().flat_map(|decl| decl.fields.iter()))
            .chain(self.delete_tools.iter().flat_map(|decl| decl.fields.iter()))
            .chain(
                self.query_tools
                    .iter()
                    .flat_map(|decl| decl.filter_fields.iter()),
            )
            .chain(
                self.plugin_tools
                    .iter()
                    .flat_map(|plugin| plugin.input_fields.iter()),
            )
            .filter_map(|field| match &field.fill {
                Some(gents_documents::WriteToolFieldFill::SourceField(source)) => {
                    Some(source.clone())
                }
                _ => None,
            })
            .collect()
    }

    pub fn output_obligations(&self) -> Vec<(String, gents_documents::WriteToolOutputObligation)> {
        self.write_tools
            .iter()
            .filter_map(|decl| {
                decl.output_obligation
                    .clone()
                    .map(|obligation| (decl.tool_name.clone(), obligation))
            })
            .chain(self.update_tools.iter().filter_map(|decl| {
                decl.output_obligation
                    .clone()
                    .map(|obligation| (decl.tool_name.clone(), obligation))
            }))
            .collect()
    }

    pub fn host_tools(&self) -> &ToolSet {
        &self.host_tools
    }

    pub fn includes_meta_tools(&self) -> bool {
        self.include_meta_tools
    }

    pub fn includes_goal_tools(&self) -> bool {
        self.include_goal_tools
    }

    pub fn includes_goal_creation(&self) -> bool {
        self.include_goal_tools && self.include_goal_creation
    }

    pub fn includes_skills(&self) -> bool {
        self.enable_skills
    }

    pub fn remote_tools(&self) -> Option<&gents_documents::RemoteTools> {
        self.remote_tools.as_ref()
    }

    pub fn allowed_mcp_service_ids(&self) -> &[String] {
        &self.allowed_mcp_service_ids
    }

    /// A surface without plugin tools does not depend on plugin publication.
    pub fn has_plugin_tools(&self) -> bool {
        !self.plugin_tools.is_empty()
    }

    pub fn plugin_resolutions(
        &self,
    ) -> &[(
        gents_documents::PluginToolRef,
        Option<gents_pack::plugin::store::InstalledPlugin>,
    )] {
        &self.plugin_resolutions
    }

    pub fn agent_targets(&self) -> &[AgentTargetDocument] {
        if self.agent_tools.enabled {
            &self.agent_tools.targets
        } else {
            &[]
        }
    }

    pub fn background_tools(&self) -> &BackgroundToolConfig {
        &self.background_tools
    }

    pub fn retain_agent_targets(
        &mut self,
        own_node_did: &str,
        active_agent_dids: &RapidHashSet<String>,
    ) {
        let (kept, withheld) = std::mem::take(&mut self.agent_tools.targets)
            .into_iter()
            .partition(|target| {
                target.target_node_did != own_node_did
                    || active_agent_dids.contains(&target.agent_did)
            });
        self.agent_tools.targets = kept;
        self.withheld_agent_targets.extend(withheld);
    }

    /// The selected agent targets [`Self::agent_targets`] leaves out because
    /// their agent does not run.
    pub fn withheld_agent_targets(&self) -> &[AgentTargetDocument] {
        if self.agent_tools.enabled {
            &self.withheld_agent_targets
        } else {
            &[]
        }
    }

    /// The names the model is shown: [`Self::tool_names`] without those
    /// `build_tools` hides.
    pub fn advertised_tool_names(&self) -> Vec<String> {
        let names = self.tool_names();
        let hidden =
            gents_loop::tool_policy::presentation::hidden_names(&names, &self.hidden_tool_names);
        names
            .into_iter()
            .filter(|name| !hidden.contains(name))
            .collect()
    }

    /// The names currently hidden from direct tool calls and reachable through
    /// `script` (Lean `ToolPresentation.effectiveHidden`).
    pub fn effective_hidden_tool_names(&self) -> Vec<String> {
        let names = self.tool_names();
        gents_loop::tool_policy::presentation::hidden_names(&names, &self.hidden_tool_names)
    }

    pub fn hidden_tool_names(&self) -> &[String] {
        &self.hidden_tool_names
    }

    pub fn tool_names(&self) -> Vec<String> {
        let mut names = self.host_tools.tool_names();
        if self.include_meta_tools {
            names.extend(crate::mcp::meta::presented_tool_names(
                self.remote_tools.as_ref().unwrap_or(&Default::default()),
                &self.allowed_mcp_service_ids,
            ));
        }
        names.extend(agent_tool_names(&self.agent_tools));
        names.extend(background_tool_names(&self.background_tools));
        names.extend(self.custom_tools.iter().map(|tool| tool.name().to_string()));
        if self.enable_context_budget_tool {
            names.push(CONTEXT_BUDGET_TOOL_NAME.to_string());
        }
        if self.enable_schema_tool
            || self.enable_p2p_tool
            || self.enable_defra_query
            || !self.application_write_collections.is_empty()
        {
            names.push(DB_TOOL_NAME.to_string());
        }
        if self.enable_session_history_tool {
            names.push(SESSION_HISTORY_TOOL_NAME.to_string());
        }
        names.push(ASK_TOOL_NAME.to_string());
        if self.enable_memory_tool {
            names.push(MEMORY_TOOL_NAME.to_string());
        }
        if self.enable_external_import_tool {
            names.push(EXTERNAL_IMPORT_TOOL_NAME.to_string());
        }
        if self.lsp.is_some() {
            names.push(gents_protocol::tool_names::LSP_TOOL_NAME.to_string());
        }
        if self.include_goal_tools {
            names.push(gents_protocol::goal_names::GOAL_TOOL_NAME.to_string());
        }
        names.extend(crate::builtin::self_config::self_config_tool_names(
            &self.self_config,
        ));
        for decl in &self.write_tools {
            if decl.is_well_formed() {
                names.push(decl.tool_name.clone());
            }
        }
        for decl in &self.update_tools {
            if decl.is_well_formed() {
                names.push(decl.tool_name.clone());
            }
        }
        for decl in &self.delete_tools {
            if decl.is_well_formed() {
                names.push(decl.tool_name.clone());
            }
        }
        for decl in &self.query_tools {
            if decl.is_well_formed() {
                names.push(decl.tool_name.clone());
            }
        }
        names.extend(
            self.plugin_tools
                .iter()
                .map(|plugin| plugin.tool_name().to_string()),
        );
        build::dedupe_strings(names)
    }

    #[cfg(test)]
    pub(crate) fn lsp_config(&self) -> Option<&crate::native::lsp::LspToolConfig> {
        self.lsp.as_ref()
    }

    pub async fn build_tools(&self, runtime: &ToolRuntimeContext) -> Result<Vec<Box<dyn ToolDyn>>> {
        self.build_tools_until(runtime, nuclei::time::Instant::now() + PUBLICATION_WAIT)
            .await
    }

    /// [`Self::build_tools`], waiting for an installer that holds the plugin
    /// store until `publication_deadline`.
    pub async fn build_tools_until(
        &self,
        runtime: &ToolRuntimeContext,
        publication_deadline: nuclei::time::Instant,
    ) -> Result<Vec<Box<dyn ToolDyn>>> {
        if let Some(guard) = &self.root_execution_guard {
            let agent = runtime
                .agent_identity
                .as_deref()
                .context("workspace root requires a held Agent identity")?;
            // The runtime's home belongs to the run, not to the parsed document:
            // a refusal names it so a grant is applied to this node's home.
            let mut guard = guard.clone();
            guard.node_home = runtime.plugin_home().map(std::path::Path::to_path_buf);
            guard.validate(&runtime.node, agent).await?;
        }
        self.build_admitted_tools(runtime, publication_deadline)
            .await
    }

    /// [`Self::build_tools`] once the root guard has admitted the root:
    /// the host, self-config, plugin and remote tools the document selects.
    async fn build_admitted_tools(
        &self,
        runtime: &ToolRuntimeContext,
        publication_deadline: nuclei::time::Instant,
    ) -> Result<Vec<Box<dyn ToolDyn>>> {
        let writethrough = self.lsp.as_ref().map(|config| {
            crate::native::lsp::LspWritethrough::new(runtime.lsp_pool.clone(), config.clone())
        });
        let mut tools = self
            .host_tools
            .build_native_tools_with_writethrough(writethrough, &runtime.native_executables)?;
        let skill_pointers = std::sync::Arc::new(crate::skill_pointer::SkillPointers::new(
            if self.enable_skills {
                runtime.skills.clone()
            } else {
                Vec::new()
            },
        ));
        if self.include_meta_tools {
            tools.extend(
                build_meta_tools(crate::mcp::meta::MetaToolContext {
                    node: runtime.node.clone(),
                    mcp_pool: runtime.mcp_pool.clone(),
                    health: runtime.health_map.clone(),
                    local_hostname: runtime.local_hostname.clone(),
                    local_subnet: runtime.local_subnet.clone(),
                    node_did: runtime.node_did.clone(),
                    actor: identity::Did::new(
                        runtime
                            .agent_identity
                            .as_ref()
                            .context("MCP tools require the selected agent identity")?
                            .did(),
                    )?,
                    allowed_mcp_service_ids: self.allowed_mcp_service_ids.clone(),
                    remote_tools: self.remote_tools.clone().unwrap_or_default(),
                    configuration: runtime.configuration.clone(),
                })
                .await?,
            );
        }
        tools.extend(build_agent_tools(self.agent_tools.clone()));
        tools.extend(build_background_tools(self.background_tools.clone()));
        for tool in &self.custom_tools {
            tools.push(tool.build()?);
        }
        if self.enable_context_budget_tool {
            tools.push(build_context_budget_tool(
                runtime.node.clone(),
                runtime.node_did.clone(),
            ));
        }
        let holds_tools = self.self_config.enabled && self.self_config.categories.contains("tools");
        let schema_delegate = if self.enable_schema_tool {
            let agent = runtime
                .agent_identity
                .as_ref()
                .context("schema tools require the selected agent identity")?;
            anyhow::ensure!(
                agent.did() != runtime.node_did,
                "schema tools cannot use the runtime node identity"
            );
            Some(
                crate::builtin::schema_help::SchemaTool::for_managed_agent(
                    runtime.node.clone(),
                    &runtime.node_did,
                    runtime.plugin_home(),
                    agent.as_ref(),
                )?
                .with_tools_category(holds_tools)
                .with_skill_pointers(skill_pointers.clone()),
            )
        } else {
            None
        };
        let p2p_delegate = if self.enable_p2p_tool {
            let mut tool = crate::builtin::p2p::P2pTool::new(
                runtime.node.clone(),
                runtime.identity.clone(),
                runtime.agent_identity.clone(),
                self.enable_p2p_mutations,
            );
            if let Some(agent) = runtime
                .agent_identity
                .as_ref()
                .filter(|agent| agent.did() != runtime.node_did)
            {
                tool = tool.with_approver(
                    gents_store::config_client::ConfigAccess::local_managed_agent(
                        runtime.node.clone(),
                        identity::Did::new(agent.did())?,
                        agent.as_ref(),
                    )?,
                );
            }
            Some(tool)
        } else {
            None
        };
        if self.enable_session_history_tool {
            tools.push(build_session_history_tool(
                runtime.node.clone(),
                runtime.node_did.clone(),
                identity::Did::new(
                    runtime
                        .agent_identity
                        .as_ref()
                        .context("model tools require the selected agent identity")?
                        .did(),
                )?,
            ));
        }
        if let Some(agent) = runtime
            .agent_identity
            .as_ref()
            .filter(|agent| agent.did() != runtime.node_did)
        {
            tools.push(Box::new(gents_session::session::question::AskTool::new(
                runtime.node.clone(),
                gents_store::config_client::ConfigAccess::local_managed_agent(
                    runtime.node.clone(),
                    identity::Did::new(agent.did())?,
                    agent.as_ref(),
                )?,
            )) as Box<dyn ToolDyn>);
        }
        if self.enable_memory_tool {
            if let Some(agent) = runtime
                .agent_identity
                .as_ref()
                .filter(|agent| agent.did() != runtime.node_did)
            {
                tools.push(
                    crate::memory::build_memory_tool(
                        runtime.node.clone(),
                        runtime.node_did.clone(),
                        agent.did().to_owned(),
                        agent.as_ref(),
                    )
                    .await?,
                );
            }
        }
        if self.enable_external_import_tool {
            if let Some(agent) = runtime
                .agent_identity
                .as_ref()
                .filter(|agent| agent.did() != runtime.node_did)
            {
                tools.push(crate::external_import::external_import_tool(
                    runtime.node.clone(),
                    runtime.node_did.clone(),
                    agent.did().to_owned(),
                    agent.as_ref(),
                )?);
            }
        }
        let datastore_actor = if self.enable_defra_query
            || !self.application_write_collections.is_empty()
            || !self.query_tools.is_empty()
            || !self.write_tools.is_empty()
            || !self.update_tools.is_empty()
            || !self.delete_tools.is_empty()
        {
            let identity = runtime
                .agent_identity
                .as_ref()
                .context("datastore tools require the selected agent identity")?;
            anyhow::ensure!(
                identity.did() != runtime.node_did,
                "datastore tools cannot use the runtime node identity"
            );
            Some(identity::Did::new(identity.did().to_owned())?)
        } else {
            None
        };
        let db_caller = runtime
            .agent_identity
            .as_ref()
            .filter(|agent| agent.did() != runtime.node_did)
            .map(|agent| {
                Ok::<_, anyhow::Error>((
                    gents_store::config_client::ConfigAccess::local_managed_agent(
                        runtime.node.clone(),
                        identity::Did::new(agent.did())?,
                        agent.as_ref(),
                    )?,
                    runtime.node_did.clone(),
                    agent.did().to_owned(),
                ))
            })
            .transpose()?;
        let query_delegate = if self.enable_defra_query {
            let mut query = build_defra_query_tool(
                runtime.node.clone(),
                self.defra_query_scope.clone(),
                datastore_actor.clone().expect("query actor was validated"),
                holds_tools,
            )
            .with_node_did(&runtime.node_did)
            .with_schema_tool(self.enable_schema_tool)
            .with_tenant_bounded(self.self_config.tenant_bounded)
            .with_write_collections(self.application_write_collections.clone());
            if let Some((access, _, _)) = &db_caller {
                query = query.with_caller_access(access.clone());
            }
            Some(query)
        } else {
            None
        };
        let mutate_delegate: Option<std::sync::Arc<dyn ToolDyn>> =
            if !self.application_write_collections.is_empty() {
                Some(std::sync::Arc::from(
                    runtime.plugins.application_write_tool(
                        gents_store::config_client::ConfigAccess::local_managed_agent(
                            runtime.node.clone(),
                            datastore_actor.clone().expect("write actor was validated"),
                            runtime
                                .agent_identity
                                .as_ref()
                                .context("write tool Agent identity missing")?
                                .as_ref(),
                        )?,
                        self.application_write_collections.iter().cloned().collect(),
                        datastore_actor.clone(),
                        crate::plugin_host::DbWriteCapabilities {
                            query_scope: if self.enable_defra_query {
                                self.defra_query_scope.clone()
                            } else {
                                crate::builtin::defra_query::CollectionScope::none()
                            },
                            has_schema: self.enable_schema_tool,
                            holds_tools,
                        },
                    )?,
                ))
            } else {
                None
            };
        if schema_delegate.is_some()
            || query_delegate.is_some()
            || mutate_delegate.is_some()
            || p2p_delegate.is_some()
        {
            let mut db = crate::builtin::db::DbTool::new()
                .with_tools_category(holds_tools)
                .with_tenant_bounded(self.self_config.tenant_bounded)
                .with_skill_pointers(skill_pointers.clone());
            if let Some((access, node_did, agent_did)) = db_caller {
                db = db.with_caller(access, node_did, agent_did);
            }
            if let Some(schema) = schema_delegate {
                db = db.with_schema(schema);
            }
            if let Some(query) = query_delegate {
                db = db.with_query(query);
            }
            if let Some(mutate) = mutate_delegate {
                db = db.with_mutate(mutate);
            }
            if let Some(p2p) = p2p_delegate {
                db = db.with_p2p(p2p);
            }
            tools.push(Box::new(db));
        }
        if let Some(lsp) = &self.lsp {
            tools.push(Box::new(
                crate::native::lsp::LspTool::new(lsp.clone(), runtime.lsp_pool.clone())?
                    .with_native_executables(runtime.native_executables.clone()),
            ));
        }
        if self.include_goal_tools {
            tools.extend(build_goal_tools(self.include_goal_creation));
        }
        let node_binding = if self.self_config.enabled
            && gents_protocol::schemas::IDENTITY_POLICY_BINDINGS
                .iter()
                .any(|(name, resource)| {
                    *resource == "configuration" && (*name == "AgentContext" || *name == "Tools")
                }) {
            let runtime_identity = runtime
                .identity
                .as_ref()
                .context("self-configuration requires the runtime identity")?;
            Some(
                crate::builtin::self_config::runtime_node_binding(
                    &runtime.node,
                    &runtime.node_did,
                    runtime_identity.as_ref(),
                )
                .await?,
            )
        } else {
            None
        };
        let tenant_catalog_acp = if self.self_config.enabled {
            crate::builtin::self_config::observe_tenant_catalog_acp(
                &runtime.node,
                &runtime.node_did,
                runtime
                    .agent_identity
                    .as_deref()
                    .map(gents_store::identity::NodeIdentity::did),
                &self.self_config.categories,
                self.self_config.tenant_bounded,
            )
            .await?
        } else {
            false
        };
        tools.extend(
            crate::builtin::self_config::build_self_config_tools_with_runtime(
                crate::builtin::self_config::SelfConfigRuntime {
                    usage_cache: runtime.usage_cache.clone(),
                    node: runtime.node.clone(),
                    node_did: runtime.node_did.clone(),
                    identity: runtime.agent_identity.clone(),
                    runtime_identity: runtime.identity.clone(),
                    plugins: runtime.plugins.clone(),
                    tasks: runtime.tasks.clone(),
                    skill_pointers,
                },
                &SelfConfigToolConfig {
                    selected_plugins: self.plugin_tools.clone(),
                    registry_url: runtime.registry_url.clone(),
                    plugin_builder: runtime.native_executables.host.clone(),
                    ux_preview_assets: runtime.native_executables.ux_preview_assets.clone(),
                    tenant_catalog_acp,
                    ..self.self_config.clone()
                },
                node_binding,
            ),
        );
        let mut registered_names: RapidHashSet<String> =
            tools.iter().map(|tool| tool.name()).collect();
        for decl in &self.write_tools {
            if !decl.is_well_formed() || !decl.output_obligation_is_well_formed() {
                anyhow::bail!(
                    "write tool `{}` reached registration with an invalid declaration",
                    decl.tool_name
                );
            }
            if !registered_names.insert(decl.tool_name.clone()) {
                anyhow::bail!(
                    "write tool `{}` reached registration with a duplicate tool name",
                    decl.tool_name
                );
            }
            let tool = BoundedWriteTool::new(
                gents_store::config_client::ConfigAccess::local_managed_agent(
                    runtime.node.clone(),
                    datastore_actor.clone().expect("write actor was validated"),
                    runtime
                        .agent_identity
                        .as_ref()
                        .context("write tool Agent identity missing")?
                        .as_ref(),
                )?,
                decl.clone(),
            )
            .declared_by(Some(
                self.surface_of_tool
                    .get(&decl.tool_name)
                    .context("datastore write source missing")?
                    .clone(),
            ))
            .with_surface_owner(runtime.node_did.clone());
            tool.ensure_well_formed().map_err(|error| {
                anyhow::anyhow!(
                    "write tool `{}` on collection `{}`: {error:#}. Declared by datastore surface `{}`; inspect with config datastore get, then use datastore update to correct its fields or schema collection update to correct the existing collection",
                    decl.tool_name, decl.collection, self.surface_of_tool.get(&decl.tool_name).map(String::as_str).unwrap_or("unresolved")
                )
            })?;
            tools.push(Box::new(tool) as Box<dyn ToolDyn>);
        }
        for decl in &self.update_tools {
            if !decl.is_well_formed() || !decl.output_obligation_is_well_formed() {
                anyhow::bail!(
                    "update tool `{}` reached registration with an invalid declaration",
                    decl.tool_name
                );
            }
            if !registered_names.insert(decl.tool_name.clone()) {
                anyhow::bail!(
                    "update tool `{}` reached registration with a duplicate tool name",
                    decl.tool_name
                );
            }
            let tool = BoundedUpdateTool::new(
                gents_store::config_client::ConfigAccess::local_managed_agent(
                    runtime.node.clone(),
                    datastore_actor.clone().expect("update actor was validated"),
                    runtime
                        .agent_identity
                        .as_ref()
                        .context("update tool Agent identity missing")?
                        .as_ref(),
                )?,
                decl.clone(),
            )
            .declared_by(Some(
                self.surface_of_tool
                    .get(&decl.tool_name)
                    .context("datastore update source missing")?
                    .clone(),
            ))
            .with_surface_owner(runtime.node_did.clone());
            tool.ensure_well_formed().map_err(|error| {
                anyhow::anyhow!(
                    "update tool `{}` on collection `{}`: {error:#}. Declared by datastore surface `{}`; inspect with config datastore get, then use datastore update to correct its fields or schema collection update to correct the existing collection",
                    decl.tool_name,
                    decl.collection,
                    self.surface_of_tool
                        .get(&decl.tool_name)
                        .map(String::as_str)
                        .unwrap_or("unresolved")
                )
            })?;
            tools.push(Box::new(tool) as Box<dyn ToolDyn>);
        }
        for decl in &self.delete_tools {
            if !decl.is_well_formed() {
                anyhow::bail!(
                    "delete tool `{}` reached registration with an invalid declaration",
                    decl.tool_name
                );
            }
            if !registered_names.insert(decl.tool_name.clone()) {
                anyhow::bail!(
                    "delete tool `{}` reached registration with a duplicate tool name",
                    decl.tool_name
                );
            }
            let tool = BoundedDeleteTool::new(
                gents_store::config_client::ConfigAccess::local_managed_agent(
                    runtime.node.clone(),
                    datastore_actor.clone().expect("delete actor was validated"),
                    runtime
                        .agent_identity
                        .as_ref()
                        .context("delete tool Agent identity missing")?
                        .as_ref(),
                )?,
                decl.clone(),
            )
            .declared_by(Some(
                self.surface_of_tool
                    .get(&decl.tool_name)
                    .context("datastore delete source missing")?
                    .clone(),
            ))
            .with_surface_owner(runtime.node_did.clone());
            tool.ensure_well_formed().map_err(|error| {
                anyhow::anyhow!(
                    "delete tool `{}` on collection `{}`: {error:#}. Declared by datastore surface `{}`; inspect with config datastore get, then use datastore update to correct its fields or schema collection update to correct the existing collection",
                    decl.tool_name,
                    decl.collection,
                    self.surface_of_tool
                        .get(&decl.tool_name)
                        .map(String::as_str)
                        .unwrap_or("unresolved")
                )
            })?;
            tools.push(Box::new(tool) as Box<dyn ToolDyn>);
        }
        for decl in &self.query_tools {
            let tool = BoundedQueryTool::new(
                gents_store::config_client::ConfigAccess::local_as(
                    runtime.node.clone(),
                    datastore_actor.clone().expect("query actor was validated"),
                ),
                decl.clone(),
            )
            .with_actor(datastore_actor.clone().expect("query actor was validated"))
            .declared_by(Some(
                self.surface_of_tool
                    .get(&decl.tool_name)
                    .context("datastore query source missing")?
                    .clone(),
            ))
            .with_surface_owner(runtime.node_did.clone());
            if !tool.is_well_formed() {
                anyhow::bail!(
                    "query tool `{}` reached registration with an invalid declaration",
                    decl.tool_name
                );
            }
            if !registered_names.insert(tool.name()) {
                anyhow::bail!(
                    "query tool `{}` reached registration with a duplicate tool name",
                    decl.tool_name
                );
            }
            tools.push(Box::new(tool) as Box<dyn ToolDyn>);
        }
        for plugin in &self.plugin_tools {
            let tool = publication::wait(publication_deadline, || {
                runtime.plugins.clone().plugin_tool(
                    plugin,
                    self.host_tools
                        .read_root()
                        .map(std::path::Path::to_path_buf),
                    self.host_tools
                        .write_root()
                        .map(std::path::Path::to_path_buf),
                    runtime.node.clone(),
                    &runtime.node_did,
                    runtime
                        .agent_identity
                        .as_ref()
                        .map(|identity| identity.did()),
                )
            })
            .await?;
            if !registered_names.insert(tool.name()) {
                anyhow::bail!(
                    "plugin tool `{}` has the same name as another tool; rename one of them",
                    tool.name()
                );
            }
            tools.push(tool);
        }
        Ok(gents_loop::tool_policy::presentation::present_tools(
            tools,
            &self.hidden_tool_names,
        ))
    }
}

impl std::fmt::Debug for ToolSurface {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolSurface")
            .field("host_tools", &self.host_tools)
            .field("hidden_tool_names", &self.hidden_tool_names)
            .field("include_meta_tools", &self.include_meta_tools)
            .field("include_goal_tools", &self.include_goal_tools)
            .field("include_goal_creation", &self.include_goal_creation)
            .field("allowed_mcp_service_ids", &self.allowed_mcp_service_ids)
            .field("remote_tools", &self.remote_tools)
            .field("agent_tools", &self.agent_tools)
            .field("background_tools", &self.background_tools)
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
            .field("enable_p2p_tool", &self.enable_p2p_tool)
            .field("enable_p2p_mutations", &self.enable_p2p_mutations)
            .field(
                "enable_session_history_tool",
                &self.enable_session_history_tool,
            )
            .field("enable_memory_tool", &self.enable_memory_tool)
            .field(
                "enable_external_import_tool",
                &self.enable_external_import_tool,
            )
            .field("enable_defra_query", &self.enable_defra_query)
            .field("defra_query_scope", &self.defra_query_scope)
            .field("write_tools", &self.write_tools)
            .field("update_tools", &self.update_tools)
            .field("delete_tools", &self.delete_tools)
            .field("query_tools", &self.query_tools)
            .field("plugin_tools", &self.plugin_tools)
            .field("plugin_resolutions", &self.plugin_resolutions)
            .field("enable_skills", &self.enable_skills)
            .field("self_config", &self.self_config)
            .field(
                "lsp_digest",
                &self.lsp.as_ref().map(|config| config.digest.as_str()),
            )
            .field(
                "lsp_options",
                &self.lsp.as_ref().map(|config| {
                    (
                        config.format_on_write,
                        config.diagnostics_on_write,
                        config.diagnostics_on_edit,
                        config.diagnostics_deduplicate,
                        config.idle_timeout,
                    )
                }),
            )
            .finish()
    }
}

pub fn resolve_agent_target_descriptions(tool_surface: &ToolSurface) -> Vec<(String, String)> {
    tool_surface
        .agent_targets()
        .iter()
        .map(|target| {
            (
                target.name.clone(),
                target
                    .description
                    .as_deref()
                    .unwrap_or_default()
                    .to_string(),
            )
        })
        .collect()
}

pub fn cli_tool(
    name: impl Into<String>,
    binary_path: impl Into<PathBuf>,
    description: impl Into<String>,
) -> CliToolConfig {
    CliToolConfig {
        name: name.into(),
        binary_path: binary_path.into(),
        description: description.into(),
        allowed_argv_prefixes: Vec::new(),
        env_vars: RapidHashMap::new(),
        working_dir: None,
        timeout_secs: DEFAULT_CLI_TIMEOUT_SECS,
        max_output_chars: crate::native::DEFAULT_MAX_COMMAND_CHARS,
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod document_explanation_tests;

#[cfg(test)]
mod tool_operation_tests;
