//! Raw API keys cannot be changed or returned.

pub use gents_session::agent_operations::agent;
mod agent_entry;
pub mod agent_management {
    pub(crate) use super::agent_entry::{
        model_agent_apply, model_agent_create, model_agent_create_preview, model_agent_outcome,
    };
    #[cfg(any(test, feature = "test-fixtures"))]
    pub use super::agent_entry::{model_agent_mutate, model_agent_preview};
    pub use gents_session::agent_operations::agent_management::*;
    pub use gents_session::agent_operations::{recovery_for, requested_operation};
}
mod agent_queries;
pub use agent_entry::{apply_agent_in_txn, observe_admission, ObservedAdmission};
pub use agent_management::{apply_agent, configure_agent, create_agent, preview_agent};
use agent_queries::{agent_inspect, agent_list};
use gents_protocol::tool_names::CONFIG_TOOL_NAME;
pub use gents_session::agent_operations::holds_agent_catalog;
pub mod command;
pub use command::{is_help_call, ConfigCommandParams};
pub mod configuration_discovery;
mod execution;
pub use execution::ConfigExecutionReceipt;
pub mod ops;
mod pack_catalog;
mod pack_documents;
pub mod pack_installer;
use gents_pack::pack::node_packs::{
    self, Distribution, HomePackRemovalError, LocalPackError, NodePacks, PluginPinConflict,
};
use gents_protocol::operations::pack::{
    EditedDocuments, PackActor, PackChangeInput, PackOperation, PackOperationError,
};
use pack_installer::PackInstaller;
mod pack_plugins;
mod pack_wiring;
mod read;
mod rebinding;
mod requests;
pub mod source_admission;
pub(crate) mod source_install;
pub use gents_session::agent_operations::tools_operation;
use requests::{
    anchored_request, automation_request, automation_target, backend_request,
    local_backend_create_request, outcome_text, profile_create_request, profile_target_request,
    protect_working_agent, refuse_unadmitted_tools_save, tools_request,
};
#[cfg(test)]
mod tests;

/// Request builders and admission helpers that the root crate's self-config
/// tests drive through the same owners production uses.
#[cfg(any(test, feature = "test-fixtures"))]
pub mod test_support {
    pub use super::agent_management::agent_mutate;
    pub use super::agent_queries::{agent_inspect, node_default_agent};
    pub use super::ops::ApplyRequest;
    pub use super::requests::{
        agent_request, anchored_request, backend_request, profile_create_request, profile_request,
        profile_target_request, protect_working_agent, tools_request,
    };
}

pub(crate) use command::observe_tenant_catalog_acp;
pub use ops::{
    apply_tool_grant_selection, guard_agent_keeps_reach, guard_tools_keep_control,
    guard_tools_keep_grants, reselection_keeps_grants, validate_tool_network_selection,
    OperatorGrants, PatchOutcome, SelfConfigCore, EFFECT_TIMING_NOTE,
};

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};

use crate::surface::presets::builtin_preset_names;
use crate::surface::SelfConfigToolConfig;
use defra_node::Node as EmbeddedNode;
use gents_documents::patch::{SelfConfigPatch, SelfConfigTarget};
use gents_loop::tool::{Tool, ToolDefinition, ToolDyn};
use gents_protocol::operations::StringUpdate;
use gents_store::graphql::escape_graphql_string;
use gents_store::identity::NodeIdentity;
use ops::{decode_merged, validate_merged_selection, ApplyRequest};

pub const ENGINEER_AGENT_TAG: &str = "gents:engineer";

pub fn engineer_self_config() -> gents_documents::SelfConfigTools {
    serde_json::from_str(gents_core_packs::engineer_self_config_json())
        .expect("bundled Engineer grant must match canonical SelfConfigTools")
}

const EFFECTIVE_ORDER: &[&str] = &[
    "execution_settings",
    "agent_did",
    "agent",
    "context",
    "inference_profile",
    "documents",
    "automation",
    "skills",
    "runtime_effective",
    "tool_grants",
    "self_config",
    "effect_timing",
];

#[derive(Debug)]
pub struct SelfConfigError(anyhow::Error);

impl std::fmt::Display for SelfConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:#}", self.0)
    }
}

impl std::error::Error for SelfConfigError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.0.root_cause())
    }
}

impl From<anyhow::Error> for SelfConfigError {
    fn from(error: anyhow::Error) -> Self {
        Self(error)
    }
}

pub use gents_session::agent_operations::ConfigureAgentParams;

pub fn build_self_config_tools(
    usage_cache: Arc<gents_inference::usage_observation::UsageCache>,
    node: Arc<EmbeddedNode>,
    node_did: String,
    identity: Option<Arc<dyn NodeIdentity>>,
    config: &SelfConfigToolConfig,
    plugins: Arc<dyn crate::plugin_host::PluginHost>,
    tasks: Arc<dyn crate::task_run::TaskRunService>,
) -> Vec<Box<dyn ToolDyn>> {
    build_self_config_tools_with_runtime(
        SelfConfigRuntime {
            usage_cache,
            node,
            node_did,
            identity,
            runtime_identity: None,
            plugins,
            tasks,
            skill_pointers: Arc::default(),
        },
        config,
        None,
    )
}

/// The physical Node that self-configuration publishes creates under, as the
/// runtime observes it through its own native read grant. It travels with the
/// Agent's operation and never changes that operation's actor.
pub(crate) async fn runtime_node_binding(
    node: &Arc<EmbeddedNode>,
    node_did: &str,
    runtime_identity: &dyn NodeIdentity,
) -> Result<gents_documents::ConfigurationNodeBinding> {
    anyhow::ensure!(
        runtime_identity.did() == node_did && node.node_identity_did() == Some(node_did),
        "self-configuration runtime identity does not match the Node"
    );
    let actor = identity::Did::new(runtime_identity.did())?;
    let access = gents_store::config_client::ConfigAccess::local_as(node.clone(), actor.clone());
    let (record, default_agent_did) = access
        .transact_readonly("self_config.node_binding", |txn| {
            Box::pin(async move {
                let record = gents_documents::read_desired_state_record_in_txn(
                    txn,
                    gents_store::collection::Collection::Node,
                    node_did,
                    node_did,
                )
                .await?;
                let default_agent_did =
                    gents_documents::load_default_agent_did_in_txn(txn, node_did).await?;
                Ok::<_, anyhow::Error>((record, default_agent_did))
            })
        })
        .await?;
    let (doc_id, node_record) =
        record.context("runtime cannot observe its Node for self-configuration")?;
    Ok(gents_documents::ConfigurationNodeBinding {
        node_did: actor,
        doc_id,
        enabled: node_record
            .get("enabled")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false),
        default_agent_did,
    })
}

/// The config tool as the runtime tool surface registers it: the Agent acts
/// through its managed signer, and creates publish under the Node binding the
/// runtime observes with its own identity.
pub async fn build_runtime_self_config_tools(
    usage_cache: Arc<gents_inference::usage_observation::UsageCache>,
    node: Arc<EmbeddedNode>,
    agent_identity: Arc<dyn NodeIdentity>,
    runtime_identity: Arc<dyn NodeIdentity>,
    config: &SelfConfigToolConfig,
    plugins: Arc<dyn crate::plugin_host::PluginHost>,
    tasks: Arc<dyn crate::task_run::TaskRunService>,
) -> Result<Vec<Box<dyn ToolDyn>>> {
    let node_did = runtime_identity.did().to_owned();
    let binding = runtime_node_binding(&node, &node_did, runtime_identity.as_ref()).await?;
    let tenant_catalog_acp = if config.enabled {
        observe_tenant_catalog_acp(
            &node,
            &node_did,
            Some(agent_identity.did()),
            &config.categories,
            config.tenant_bounded,
        )
        .await
    } else {
        config.tenant_catalog_acp
    };
    let mut config = config.clone();
    config.tenant_catalog_acp = tenant_catalog_acp;
    Ok(build_self_config_tools_with_runtime(
        SelfConfigRuntime {
            usage_cache,
            node,
            node_did,
            identity: Some(agent_identity),
            runtime_identity: Some(runtime_identity),
            plugins,
            tasks,
            skill_pointers: Arc::default(),
        },
        &config,
        Some(binding),
    ))
}

pub struct SelfConfigRuntime {
    pub usage_cache: Arc<gents_inference::usage_observation::UsageCache>,
    pub node: Arc<EmbeddedNode>,
    pub node_did: String,
    pub identity: Option<Arc<dyn NodeIdentity>>,
    pub runtime_identity: Option<Arc<dyn NodeIdentity>>,
    pub plugins: Arc<dyn crate::plugin_host::PluginHost>,
    pub tasks: Arc<dyn crate::task_run::TaskRunService>,
    pub skill_pointers: Arc<crate::skill_pointer::SkillPointers>,
}

pub fn build_self_config_tools_with_runtime(
    runtime: SelfConfigRuntime,
    config: &SelfConfigToolConfig,
    node_binding: Option<gents_documents::ConfigurationNodeBinding>,
) -> Vec<Box<dyn ToolDyn>> {
    let SelfConfigRuntime {
        usage_cache,
        node,
        node_did,
        identity,
        runtime_identity,
        plugins,
        tasks,
        skill_pointers,
    } = runtime;
    if !config.enabled {
        return Vec::new();
    }
    let core = match SelfConfigCore::new(node.clone(), node_did.clone(), config.agent_did.clone()) {
        Ok(core) => core
            .with_agent_signer(
                identity
                    .as_deref()
                    .and_then(|actor| actor.managed_agent_signer()),
            )
            .with_runtime_identity(runtime_identity)
            .with_node_binding(node_binding)
            // The plugin host carries the node home, as `serve` gives it, so a
            // reader-grant step names the `--home` it must run against.
            .with_node_home(plugins.home().map(std::path::Path::to_path_buf))
            .with_registry_url(config.registry_url.as_deref())
            .with_no_lockout(config.no_lockout)
            .with_process_ceiling(config.process_ceiling.clone())
            .with_host_bash_write(config.host_bash_write)
            .with_held_grants(OperatorGrants {
                pack_install: config.enable_pack_install,
                policy: config.categories.contains("policy"),
                pack_authority: config.enable_pack_authority,
            }),
        Err(error) => {
            tracing::warn!(
                agent_did = %config.agent_did,
                %error,
                "self-config tools requested but not registrable; failing closed"
            );
            return Vec::new();
        }
    };

    let mut tools: Vec<Box<dyn ToolDyn>> = Vec::new();
    if !config.enabled {
        return tools;
    }
    tools.push(Box::new(command::ConfigCommandTool {
        usage_cache,
        node,
        node_did,
        identity,
        core,
        categories: config.categories.clone(),
        no_lockout: config.no_lockout,
        preview: config.preview,
        process_ceiling: config.process_ceiling.clone(),
        execution: Arc::new(execution::ExecutionObservation::default()),
        plugins,
        tasks,
        selected_plugins: config.selected_plugins.clone(),
        ceiling_plugins: config.ceiling_plugins.clone(),
        plugin_builder: config.plugin_builder.clone(),
        ux_preview_assets: config.ux_preview_assets.clone(),
        skill_pointers,
        memory_enabled: config.memory_enabled,
        schema_tool: config.enable_schema_tool,
        tenant_bounded: config.tenant_bounded,
        tenant_catalog_acp: config.tenant_catalog_acp,
        experience: None,
        batch_item: None,
        envelope: gents_loop::tool::ToolCallEnvelope::default(),
    }));
    tools
}

pub fn self_config_tool_names(config: &SelfConfigToolConfig) -> Vec<String> {
    let mut names = Vec::new();
    if !config.enabled {
        return names;
    }
    names.push(CONFIG_TOOL_NAME.to_string());
    names
}
