use std::collections::BTreeMap;
#[cfg(any(test, feature = "test-fixtures"))]
use std::sync::Arc;

use anyhow::Result;
#[cfg(any(test, feature = "test-fixtures"))]
use defra_node::Node as EmbeddedNode;
use serde_json::{json, Value};

use crate::surface_root::presets::preset_fields;
use gents_documents::patch::SelfConfigTarget;
use gents_documents::{validate_desired_state_plan, DefaultAgentSelection, DesiredStateApplyPlan};
use gents_documents::{Agent, AgentContext, BashTools, FileTools, HostTools, Tools};
use gents_protocol::agent_identity::AgentIdentityBinding;
use gents_protocol::operations::agent::{
    AgentCreateInput, AgentMemoryShare, AgentOmittedCapability, AgentOperationError,
    AgentOperationKind, AgentOutcome, AgentReceipt,
};
use gents_store::config_client::{ConfigAccess, ConfigClientError, TransactionFailure};
#[cfg(any(test, feature = "test-fixtures"))]
use gents_store::identity::NodeIdentity;

use super::agent::{self, admit};
use super::agent_admission::{
    admission_actor, admission_facts, admission_targets, catalog_from_documents,
    replacement_scoped, AdmissionFacts, AgentCaller,
};
use super::agent_clone::{
    clone_override_values, clone_report, override_reported, prompt_mentions_config,
    stage_memory_share,
};
pub use super::agent_params::receipt_text;
use super::agent_params::{create_params, put_params, recovery_for, requested_operation};
use super::documents::{
    apply_tool_grant_selection, read_owned_doc, safe_diff, validate_tool_network_selection,
};
use super::grants::{guard_tools_keep_grants, reselection_keeps_grants};
use super::guards::{guard_agent_profile_choice, guard_compaction_choice_in_txn, AgentAnchor};
use super::{AttemptStager, ConfigureAgentParams};

/// A materializer failure: the operation's own refusal, or another owner's
/// failure on its way through. Keeping the two apart lets each front end
/// answer a refusal from its declared recovery and hand any other failure to
/// that owner's classifiers unchanged.
#[derive(Debug)]
pub enum AgentApplyError {
    Operation(AgentOperationError),
    Other(anyhow::Error),
}

impl From<AgentOperationError> for AgentApplyError {
    fn from(error: AgentOperationError) -> Self {
        Self::Operation(error)
    }
}

impl From<anyhow::Error> for AgentApplyError {
    fn from(error: anyhow::Error) -> Self {
        Self::Other(error)
    }
}

impl From<ConfigClientError> for AgentApplyError {
    fn from(error: ConfigClientError) -> Self {
        Self::Other(error.into())
    }
}

impl From<serde_json::Error> for AgentApplyError {
    fn from(error: serde_json::Error) -> Self {
        Self::Other(error.into())
    }
}

impl From<AgentApplyError> for anyhow::Error {
    fn from(error: AgentApplyError) -> Self {
        match error {
            AgentApplyError::Operation(error) => error.into(),
            AgentApplyError::Other(error) => error,
        }
    }
}

impl From<AgentApplyError> for AgentOperationError {
    fn from(error: AgentApplyError) -> Self {
        match error {
            AgentApplyError::Operation(error) => error,
            AgentApplyError::Other(error) => {
                Self::Passthrough(gents_protocol::error_chain::PassedThrough::new(error))
            }
        }
    }
}

impl TransactionFailure for AgentApplyError {
    fn config_client_error(&self) -> Option<&ConfigClientError> {
        match self {
            Self::Operation(_) => None,
            Self::Other(error) => error.config_client_error(),
        }
    }
}

#[cfg(any(test, feature = "test-fixtures"))]
pub async fn agent_mutate(
    node: &Arc<EmbeddedNode>,
    owner: &str,
    identity: &dyn NodeIdentity,
    args: &ConfigureAgentParams,
    ceiling: &crate::surface_root::SelfConfigProcessCeiling,
) -> Result<String> {
    anyhow::ensure!(
        identity.did() == owner,
        "agent writes require the exact local node identity"
    );
    super::agent_apply(node, owner, args, ceiling, false).await
}

pub async fn configure_agent(
    access: &ConfigAccess,
    owner: &str,
    args: &ConfigureAgentParams,
    ceiling: &crate::surface_root::SelfConfigProcessCeiling,
) -> Result<String> {
    let receipt = agent_apply_access(
        access,
        owner,
        args,
        ceiling,
        AgentApplySeams {
            preview: args.action == "preview",
            caller: AgentCaller::default(),
            home: None,
            attempt: None,
        },
    )
    .await?;
    receipt_text(&receipt)
}

/// `operations::agent::create`: the caller's access decides who signs, and
/// no held-grant bound applies because the caller is not an Agent.
pub async fn create_agent(
    access: &ConfigAccess,
    owner: &str,
    identity_binding: AgentIdentityBinding,
    input: &AgentCreateInput,
    ceiling: &crate::surface_root::SelfConfigProcessCeiling,
) -> Result<AgentReceipt<Agent>, AgentOperationError> {
    let mut args = create_params(input, false);
    args.identity_binding = Some(identity_binding);
    apply_agent(access, owner, &args, ceiling).await
}

/// The operations layer's commit of any agent operation: admission refusals
/// and other owners' failures are both errors.
pub async fn apply_agent(
    access: &ConfigAccess,
    owner: &str,
    args: &ConfigureAgentParams,
    ceiling: &crate::surface_root::SelfConfigProcessCeiling,
) -> Result<AgentReceipt<Agent>, AgentOperationError> {
    Ok(agent_apply_access(
        access,
        owner,
        args,
        ceiling,
        AgentApplySeams {
            preview: false,
            caller: AgentCaller::default(),
            home: None,
            attempt: None,
        },
    )
    .await?)
}

/// The operations layer's preview (Lean `agentOutcome .preview`): a refusal is
/// the successful refused answer with the commit's recovery; other failures
/// stay errors.
pub async fn preview_agent(
    access: &ConfigAccess,
    owner: &str,
    args: &ConfigureAgentParams,
    ceiling: &crate::surface_root::SelfConfigProcessCeiling,
) -> Result<AgentOutcome<AgentReceipt<Agent>>, AgentOperationError> {
    match agent_apply_access(
        access,
        owner,
        args,
        ceiling,
        AgentApplySeams {
            preview: true,
            caller: AgentCaller::default(),
            home: None,
            attempt: None,
        },
    )
    .await
    {
        Ok(receipt) => Ok(AgentOutcome::Admitted(receipt)),
        Err(error) => {
            let error = AgentOperationError::from(error);
            let next_call = recovery_for(args, &error);
            error.preview_outcome(next_call)
        }
    }
}

pub struct AgentApplySeams<'a> {
    pub preview: bool,
    pub caller: AgentCaller<'a>,
    pub home: Option<&'a std::path::Path>,
    pub attempt: Option<&'a dyn AttemptStager>,
}

pub async fn agent_apply_access(
    access: &ConfigAccess,
    owner: &str,
    args: &ConfigureAgentParams,
    ceiling: &crate::surface_root::SelfConfigProcessCeiling,
    seams: AgentApplySeams<'_>,
) -> Result<AgentReceipt<Agent>, AgentApplyError> {
    let AgentApplySeams {
        preview,
        caller,
        home,
        attempt,
    } = seams;
    let facts = admission_facts(access, owner, &admission_targets(args)).await?;
    let actor_did = access.actor_did().unwrap_or_default();
    let request = AgentApplyRequest {
        owner,
        args,
        ceiling,
        preview,
        facts: &facts,
        actor_did: &actor_did,
        caller,
        home,
        attempt,
    };
    let request = &request;
    if preview {
        access
            .transact_readonly("self_config.agent", |txn| {
                Box::pin(agent_apply_in_txn(txn, request))
            })
            .await
    } else {
        access
            .transact_signed_conflict_rebuild("self_config.agent", |txn| {
                Box::pin(agent_apply_in_txn(txn, request))
            })
            .await
    }
}

pub struct AgentApplyRequest<'a> {
    pub owner: &'a str,
    pub args: &'a ConfigureAgentParams,
    pub ceiling: &'a crate::surface_root::SelfConfigProcessCeiling,
    pub preview: bool,
    pub facts: &'a AdmissionFacts,
    pub actor_did: &'a str,
    pub caller: AgentCaller<'a>,
    /// The node home the runtime runs under, for a reader-grant step's `--home`.
    pub home: Option<&'a std::path::Path>,
    pub attempt: Option<&'a dyn AttemptStager>,
}

/// Lean `SelfConfig.materializedAgent`: admits the request through
/// `decide_agent_operation` and publishes its documents in this transaction.
pub async fn agent_apply_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    request: &AgentApplyRequest<'_>,
) -> Result<AgentReceipt<Agent>, AgentApplyError> {
    let AgentApplyRequest {
        owner,
        ceiling,
        preview,
        facts,
        actor_did,
        caller,
        home,
        attempt,
        ..
    } = *request;
    let refs = gents_documents::ConfigReferences::load_in_txn(txn, owner).await?;
    let caller_tenant = txn.caller_agent_tenant_id(owner).await?;
    let mut view = catalog_from_documents(&refs)?;
    let actor = admission_actor(txn, owner, facts, actor_did, &mut view).await?;
    let resolved;
    let args = match request.args.put.as_deref() {
        Some(agent) => {
            resolved = put_params(request.args, agent, &refs)?;
            &resolved
        }
        None => request.args,
    };
    admit(
        args.action != "preview" || args.operation.is_some(),
        AgentOperationError::PreviewRequiresOperation,
    )?;
    let operation = requested_operation(args);
    if operation == "edit" {
        admit(
            args.clone_from.is_none(),
            AgentOperationError::EditRejectsCloneFrom,
        )?;
        admit(
            !args.root.is_present()
                && !args.preset.is_present()
                && args.enable_lsp.is_none()
                && args.network_mode.is_none(),
            AgentOperationError::EditRejectsToolsFields,
        )?;
    }
    if operation == "disable" {
        admit(
            !args.display_name.is_present()
                && !args.description.is_present()
                && !args.system_prompt.is_present()
                && !args.profile_id.is_present()
                && !args.context_id.is_present()
                && args.enabled.is_none()
                && args.tags.is_none()
                && !args.root.is_present()
                && !args.preset.is_present()
                && args.clone_from.is_none()
                && args.enable_lsp.is_none()
                && args.network_mode.is_none()
                && args.request_workers.is_none()
                && args.wait_cap.is_none(),
            AgentOperationError::DisableAcceptsOnlyTarget,
        )?;
    }
    let mut patch = Vec::new();
    for (name, update) in [
        ("display_name", &args.display_name),
        ("description", &args.description),
        ("system_prompt", &args.system_prompt),
        ("inference_profile_id", &args.profile_id),
        ("context_id", &args.context_id),
    ] {
        if update.is_present() {
            patch.push((name.to_owned(), update.value().map(|value| json!(value))));
        }
    }
    if let Some(enabled) = args.enabled {
        patch.push(("enabled".to_owned(), Some(json!(enabled))));
    }
    if let Some(tags) = &args.tags {
        patch.push(("tags".to_owned(), (!tags.is_empty()).then(|| json!(tags))));
    }
    let (kind, op) = match operation {
        "create" | "clone" => {
            let kind = if operation == "clone" {
                AgentOperationKind::Clone
            } else {
                AgentOperationKind::Create
            };
            let request = agent::AgentCreateRequest {
                display_name: args.display_name.value().unwrap_or_default().to_owned(),
                system_prompt: args.system_prompt.value().unwrap_or_default().to_owned(),
                inference_profile_id: args.profile_id.value().unwrap_or_default().to_owned(),
                clone_from: if operation == "clone" {
                    Some(
                        args.clone_from
                            .clone()
                            .ok_or(AgentOperationError::CloneRequiresFrom)?,
                    )
                } else {
                    None
                },
                context_id: args
                    .context_id
                    .is_present()
                    .then(|| args.context_id.value().unwrap_or_default().to_owned()),
            };
            (kind, agent::AgentOperation::Create(request))
        }
        "edit" => (AgentOperationKind::Edit, agent::AgentOperation::Edit(patch)),
        "disable" => (AgentOperationKind::Disable, agent::AgentOperation::Disable),
        _ => return Err(AgentOperationError::UnknownOperation(operation.to_owned()).into()),
    };
    let id = match &op {
        agent::AgentOperation::Create(_) => args
            .identity_binding
            .as_ref()
            .ok_or(AgentOperationError::IdentityBindingRequired)?
            .agent_did
            .clone(),
        _ => args
            .agent_did
            .clone()
            .ok_or(AgentOperationError::AgentDidRequired)?,
    };
    agent::decide_agent_operation(&view, &actor, &op, &id, args.make_default)?;
    if matches!(op, agent::AgentOperation::Edit(_))
        && (args.request_workers.is_some() || args.wait_cap.is_some())
    {
        admit(
            actor.configures.contains(&id),
            AgentOperationError::AgentNotHeld(id.clone()),
        )?;
    }
    let load = |collection: gents_store::collection::Collection, id: &str| {
        refs.documents()
            .find(|((c, key), _)| *c == collection && key == id)
            .map(|(_, value)| value.clone())
            .ok_or_else(|| AgentOperationError::MissingDocument {
                collection: collection.graphql_type(),
                id: id.to_owned(),
            })
    };
    let selected_tools = |agent: &serde_json::Map<String, Value>| -> Result<
        Option<serde_json::Map<String, Value>>,
        AgentOperationError,
    > {
        let Some(context_id) = agent.get("context_id").and_then(Value::as_str) else {
            return Ok(None);
        };
        let context = load(
            gents_store::collection::Collection::AgentContext,
            context_id,
        )?;
        let Some(tools_id) = context.get("tools_id").and_then(Value::as_str) else {
            return Ok(None);
        };
        Ok(Some(
            load(gents_store::collection::Collection::Tools, tools_id)?
                .as_object()
                .ok_or(AgentOperationError::ObjectRequired("Tools"))?
                .clone(),
        ))
    };
    let mut documents = Vec::new();
    let mut effective_tenant = caller_tenant.clone();
    let doc: Agent;
    let mut root_access = None;
    let mut pending_root_grant: Option<String> = None;
    let mut granted_workspace_roots = Vec::new();
    let mut not_copied = Vec::new();
    let mut overridden_on_request = Vec::new();
    let mut prompt_warning = None;
    let mut experience_changes = Vec::new();
    let mut memory = None;
    let mut clone_memory_source = None;
    match &op {
        agent::AgentOperation::Create(input) if args.context_id.is_present() => {
            admit(
                !args.preset.is_present()
                    && !args.root.is_present()
                    && args.enable_lsp.is_none()
                    && args.network_mode.is_none(),
                AgentOperationError::CreateContextIdConflicts,
            )?;
            let context_id = args
                .context_id
                .value()
                .ok_or(AgentOperationError::ContextIdBlank)?;
            load(
                gents_store::collection::Collection::AgentContext,
                context_id,
            )?;
            doc = serde_json::from_value(
                json!({"agent_did":id,"creation_nonce":args.identity_binding.as_ref().ok_or(AgentOperationError::IdentityBindingMissing)?.creation_nonce,"node_did":owner,"display_name":input.display_name,"description":args.description.value(),"context_id":context_id,"inference_profile_id":input.inference_profile_id,"tags":args.tags,"request_workers":args.request_workers.flatten(),"wait_cap":args.wait_cap.flatten()}),
            )?;
            let selected =
                serde_json::Map::from_iter([("context_id".to_owned(), json!(context_id))]);
            let tools_doc = selected_tools(&selected)?;
            if let Some(held) = caller.held {
                reselection_keeps_grants(held, None, tools_doc.as_ref())?;
            }
            if let Some(tools_map) = tools_doc {
                let tools: Tools = serde_json::from_value(gents_documents::strip_tenant_metadata(
                    &Value::Object(tools_map),
                ))?;
                if caller_tenant.is_some() {
                    if let Err(violations) =
                        crate::surface_root::validate_tools_against_tenant_ceiling(&tools)
                    {
                        return Err(AgentOperationError::CloneSourceGrantNotHeld {
                            from: context_id.to_owned(),
                            source: anyhow::anyhow!(violations.join("; ")).into(),
                        }
                        .into());
                    }
                }
                let policy = crate::surface_root::load_workspace_root_policy_in_txn(
                    txn,
                    ceiling.root.as_deref(),
                    owner,
                )
                .await?;
                let (step, grant) = plan_create_root_access(
                    txn,
                    owner,
                    &id,
                    &policy,
                    &tools,
                    caller.held.is_some(),
                    home,
                )
                .await?;
                root_access = step;
                pending_root_grant = grant;
            }
            guard_agent_profile_choice(txn, owner, None, None, Some(&input.inference_profile_id))
                .await?;
        }
        agent::AgentOperation::Create(input) => {
            let mut context: AgentContext = match input.clone_from.as_deref() {
                Some(source) => {
                    let source: Agent =
                        serde_json::from_value(gents_documents::strip_tenant_metadata(&load(
                            gents_store::collection::Collection::Agent,
                            source,
                        )?))?;
                    match source.context_id {
                        Some(id) => {
                            serde_json::from_value(gents_documents::strip_tenant_metadata(&load(
                                gents_store::collection::Collection::AgentContext,
                                &id,
                            )?))?
                        }
                        None => serde_json::from_value(json!({"context_id":"", "node_did":owner}))?,
                    }
                }
                None => serde_json::from_value(json!({"context_id":"", "node_did":owner}))?,
            };
            context.context_id = format!("{id}:context");
            admit(
                !refs.documents().any(|((c, key), _)| {
                    *c == gents_store::collection::Collection::AgentContext
                        && key == &context.context_id
                }),
                AgentOperationError::GeneratedContextIdExists,
            )?;
            context.display_name = Some(input.display_name.clone());
            if args.system_prompt.is_present() {
                context.system_prompt = args.system_prompt.owned_value();
            }
            if args.description.is_present() {
                context.description = args.description.owned_value();
            }
            let mut tools: Option<Tools> = match context.tools_id.as_deref() {
                Some(id) => Some(serde_json::from_value(
                    gents_documents::strip_tenant_metadata(&load(
                        gents_store::collection::Collection::Tools,
                        id,
                    )?),
                )?),
                None => None,
            };
            let is_clone = operation == "clone";
            if is_clone
                && tools.as_ref().is_some_and(|tools| {
                    tools
                        .built_ins
                        .as_ref()
                        .and_then(|built_ins| built_ins.enable_memory_tool)
                        .unwrap_or(true)
                })
            {
                clone_memory_source = input.clone_from.clone();
            }
            let source_overrides = tools
                .as_ref()
                .filter(|_| is_clone)
                .map(clone_override_values);
            let dropped_self_config = tools
                .as_mut()
                .filter(|_| is_clone)
                .and_then(|tools| tools.self_config.take());
            let report = clone_report(
                is_clone,
                dropped_self_config.is_some(),
                context
                    .system_prompt
                    .as_deref()
                    .is_some_and(prompt_mentions_config),
            );
            if let Some(preset) = args.preset.value() {
                admit(
                    operation != "clone",
                    AgentOperationError::ClonePresetRefused,
                )?;
                let fields = preset_fields(preset).ok_or(AgentOperationError::UnknownPreset)?;
                let write = preset == crate::surface_root::presets::PRESET_WRITE;
                tools = Some(Tools {
                    host: Some(HostTools {
                        files: Some(FileTools {
                            mode: gents_documents::FileToolMode::parse(&fields.file_tools_mode)?,
                            ..Default::default()
                        }),
                        bash: Some(BashTools {
                            mode: gents_documents::BashMode::parse(&fields.bash_mode)?,
                            execution_mode: write.then_some(
                                gents_loop::tool_policy::CommandExecutionMode::WorkspaceWrite,
                            ),
                            background_enabled: write,
                            ..Default::default()
                        }),
                        ..Default::default()
                    }),
                    ..Default::default()
                });
            }
            if args.root.is_present() {
                tools
                    .get_or_insert_with(Tools::default)
                    .host
                    .get_or_insert_with(HostTools::default)
                    .root = args.root.owned_value();
            }
            if args.enable_lsp.is_some() || args.network_mode.is_some() {
                tools.get_or_insert_with(Tools::default);
            }
            let mut tools = tools.unwrap_or_default();
            tools.tools_id = format!("{id}:tools");
            admit(
                !refs.documents().any(|((c, key), _)| {
                    *c == gents_store::collection::Collection::Tools && key == &tools.tools_id
                }),
                AgentOperationError::GeneratedToolsIdExists,
            )?;
            tools.node_did = owner.to_owned();
            let policy = crate::surface_root::load_workspace_root_policy_in_txn(
                txn,
                ceiling.root.as_deref(),
                owner,
            )
            .await?;
            let stored_root = if args.root.is_present() {
                None
            } else {
                tools.host.as_ref().and_then(|host| host.root.clone())
            };
            crate::surface_root::canonicalize_tools_root(
                &mut tools,
                &policy,
                stored_root.as_deref(),
            )?;
            apply_tool_grant_selection(&mut tools, args.enable_lsp, args.network_mode);
            if let Some(source) = source_overrides {
                let requested = [
                    args.root.is_present(),
                    args.network_mode.is_some(),
                    args.enable_lsp.is_some(),
                ];
                for (((name, before), (_, after)), requested) in source
                    .into_iter()
                    .zip(clone_override_values(&tools))
                    .zip(requested)
                {
                    if override_reported(requested, before != after) {
                        overridden_on_request.push(format!(
                            "{name}: overridden on request (source value: {before})"
                        ));
                    }
                }
            }
            if let (true, Some(dropped)) = (report.self_config_not_copied, dropped_self_config) {
                not_copied.push(AgentOmittedCapability::new(
                    "self_config",
                    &json!({"tools_id": tools.tools_id, "node_did": owner, "self_config": dropped}),
                    home,
                ));
            }
            if report.prompt_warning {
                prompt_warning = Some("The cloned prompt names config, but the clone does not have self_config. To grant it, run not_copied[0].grant_command against the intended node.".to_owned());
            }
            // Lean `WorkspaceRootOperations.createRootAction`: a User caller
            // grants reader on the covering published root in this transaction
            // (or refuses up front); a self-config Agent caller reports
            // `host_root_access` (`waiting_for_user`).
            let (step, grant) = plan_create_root_access(
                txn,
                owner,
                &id,
                &policy,
                &tools,
                caller.held.is_some(),
                home,
            )
            .await?;
            root_access = step;
            pending_root_grant = grant;
            validate_tool_network_selection(args.network_mode)?;
            context.tools_id = Some(tools.tools_id.clone());
            if let Some(held) = caller.held {
                let candidate = serde_json::to_value(&tools)?;
                guard_tools_keep_grants(
                    held,
                    None,
                    candidate
                        .as_object()
                        .ok_or(AgentOperationError::ObjectRequired("Tools"))?,
                )
                .map_err(|source| {
                    AgentOperationError::CloneSourceGrantNotHeld {
                        from: input.clone_from.clone().unwrap_or_default(),
                        source: source.into(),
                    }
                })?;
            }
            if caller_tenant.is_some() {
                if let Err(violations) =
                    crate::surface_root::validate_tools_against_tenant_ceiling(&tools)
                {
                    return Err(AgentOperationError::CloneSourceGrantNotHeld {
                        from: input
                            .clone_from
                            .clone()
                            .unwrap_or_else(|| "tenant_ceiling".to_owned()),
                        source: anyhow::anyhow!(violations.join("; ")).into(),
                    }
                    .into());
                }
            }
            documents.push(replacement_scoped(
                gents_store::collection::Collection::Tools,
                tools,
                caller_tenant.as_deref(),
            )?);
            doc = serde_json::from_value(
                json!({"agent_did":id,"creation_nonce":args.identity_binding.as_ref().ok_or(AgentOperationError::IdentityBindingMissing)?.creation_nonce,"node_did":owner,"display_name":input.display_name,"description":args.description.value(),"context_id":context.context_id,"inference_profile_id":input.inference_profile_id,"tags":args.tags,"request_workers":args.request_workers.flatten(),"wait_cap":args.wait_cap.flatten()}),
            )?;
            guard_agent_profile_choice(
                txn,
                owner,
                None,
                input.clone_from.as_deref(),
                Some(&input.inference_profile_id),
            )
            .await?;
            documents.push(replacement_scoped(
                gents_store::collection::Collection::AgentContext,
                context,
                caller_tenant.as_deref(),
            )?);
        }
        agent::AgentOperation::Edit(_) | agent::AgentOperation::Disable => {
            let edit = op.edit_fields().unwrap_or_default();
            let stored = load(gents_store::collection::Collection::Agent, &id)?;
            let stored = stored
                .as_object()
                .ok_or(AgentOperationError::ObjectRequired("agent"))?
                .clone();
            if effective_tenant.is_none() {
                effective_tenant = refs
                    .tenant_id_for(gents_store::collection::Collection::Agent, &id)
                    .map(str::to_owned);
            }
            let agent_patch = edit
                .iter()
                .filter(|(field, _)| field != "system_prompt")
                .cloned()
                .collect();
            let mut merged =
                gents_documents::patch::apply_patch(SelfConfigTarget::Agent, &stored, &agent_patch);
            for (field, value) in [
                ("request_workers", args.request_workers),
                ("wait_cap", args.wait_cap),
            ] {
                match value {
                    Some(Some(number)) => {
                        merged.insert(field.to_owned(), json!(number));
                    }
                    Some(None) => {
                        merged.remove(field);
                    }
                    None => {}
                }
            }
            let after_tools = selected_tools(&merged)?;
            if let Some(held) = caller.held {
                let before = selected_tools(&stored)?;
                reselection_keeps_grants(held, before.as_ref(), after_tools.as_ref())?;
            }
            if caller_tenant.is_some() {
                if let Some(tools_map) = after_tools {
                    let tools: Tools = serde_json::from_value(
                        gents_documents::strip_tenant_metadata(&Value::Object(tools_map)),
                    )?;
                    if let Err(violations) =
                        crate::surface_root::validate_tools_against_tenant_ceiling(&tools)
                    {
                        return Err(AgentOperationError::CloneSourceGrantNotHeld {
                            from: id.clone(),
                            source: anyhow::anyhow!(violations.join("; ")).into(),
                        }
                        .into());
                    }
                }
            }
            if args.system_prompt.is_present() {
                let context_id = merged
                    .get("context_id")
                    .and_then(Value::as_str)
                    .ok_or(AgentOperationError::AgentHasNoContext)?;
                let sharers = refs
                    .documents()
                    .filter(|((c, _), value)| {
                        *c == gents_store::collection::Collection::Agent
                            && value.get("context_id").and_then(Value::as_str) == Some(context_id)
                    })
                    .count();
                admit(sharers == 1, AgentOperationError::SystemPromptContextShared)?;
                let mut context: AgentContext =
                    serde_json::from_value(gents_documents::strip_tenant_metadata(&load(
                        gents_store::collection::Collection::AgentContext,
                        context_id,
                    )?))?;
                context.system_prompt = args.system_prompt.owned_value();
                documents.push(replacement_scoped(
                    gents_store::collection::Collection::AgentContext,
                    context,
                    effective_tenant.as_deref(),
                )?);
            }
            guard_agent_profile_choice(txn, owner, Some(&id), None, args.profile_id.value())
                .await?;
            let anchor = AgentAnchor {
                doc: stored.clone(),
                context: serde_json::Map::new(),
                profile: serde_json::Map::new(),
                execution: serde_json::Map::new(),
            };
            guard_compaction_choice_in_txn(txn, SelfConfigTarget::Agent, &anchor, &stored, &merged)
                .await?;
            if let Some(core) = caller.lockout {
                core.guard_lockout_chain_in_txn(txn, &merged).await?;
            }
            experience_changes = safe_diff(SelfConfigTarget::Agent, &stored, &merged);
            doc = serde_json::from_value(gents_documents::strip_tenant_metadata(&Value::Object(
                merged,
            )))?;
        }
    }
    if matches!(op, agent::AgentOperation::Create(_)) {
        let created = serde_json::to_value(&doc)?;
        experience_changes = safe_diff(
            SelfConfigTarget::Agent,
            &serde_json::Map::new(),
            created
                .as_object()
                .ok_or(AgentOperationError::ObjectRequired("agent"))?,
        );
    }
    documents.push(replacement_scoped(
        gents_store::collection::Collection::Agent,
        &doc,
        effective_tenant.as_deref(),
    )?);
    if args.make_default {
        documents.push(replacement_scoped(
            gents_store::collection::Collection::DefaultAgentSelection,
            DefaultAgentSelection::new(owner, &id),
            effective_tenant.as_deref(),
        )?);
    }
    let plan = DesiredStateApplyPlan::new(documents)?;
    validate_desired_state_plan(
        txn,
        &plan,
        &gents_inference::resolved::ProviderProfilePolicy,
    )
    .await?;
    if doc.enabled {
        let mut merged: BTreeMap<_, _> = refs
            .documents()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        for replacement in plan.documents() {
            let key = replacement.add[replacement.collection.unique_field()]
                .as_str()
                .ok_or(AgentOperationError::CandidateIdentityMissing)?
                .to_owned();
            merged.insert((replacement.collection, key), replacement.add.clone());
        }
        let mut candidate = agent::AgentCandidate::default();
        for ((collection, _), value) in merged {
            let clean = gents_documents::strip_tenant_metadata(&value);
            match collection {
                gents_store::collection::Collection::Agent => {
                    candidate.agents.push(serde_json::from_value(clean)?)
                }
                gents_store::collection::Collection::AgentContext => {
                    candidate.contexts.push(serde_json::from_value(clean)?)
                }
                gents_store::collection::Collection::InferenceProfile => candidate
                    .inference_profiles
                    .push(serde_json::from_value(clean)?),
                gents_store::collection::Collection::InferenceBackend => candidate
                    .inference_backends
                    .push(serde_json::from_value(clean)?),
                _ => {}
            }
        }
        admit(
            agent::candidate_resolution(&candidate, owner, &id, true).commits(),
            AgentOperationError::CandidateDoesNotResolve,
        )?;
    }
    if !preview {
        gents_documents::apply_desired_state_plan_with_node_binding(
            txn,
            &plan,
            caller.node_binding,
            &gents_inference::resolved::ProviderProfilePolicy,
        )
        .await?;
        if let Some(root_path) = pending_root_grant.as_deref() {
            if let Err(error) =
                crate::surface_root::root_publication::grant_workspace_root_reader_in_txn(
                    txn, owner, root_path, &id,
                )
                .await
            {
                if error
                    .config_client_error()
                    .is_some_and(ConfigClientError::is_transaction_conflict)
                {
                    return Err(error.into());
                }
                return Err(AgentOperationError::WorkspaceRootGrantRefused {
                    agent_did: id.clone(),
                    root: root_path.to_owned(),
                    remedy: root_grant_remedy(&id, root_path, true, home),
                }
                .into());
            }
            granted_workspace_roots.push(root_path.to_owned());
        }
        if let Some(source) = clone_memory_source.as_deref() {
            stage_memory_share(txn, owner, &id, source).await?;
            memory = Some(AgentMemoryShare {
                carry_call: format!("memory carry from_agent={source}"),
            });
        }
    } else if let Some(root_path) = pending_root_grant {
        granted_workspace_roots.push(root_path);
    }
    let mut experience = None;
    if !preview {
        if let Some(attempt) = attempt {
            let doc_id = read_owned_doc(txn, SelfConfigTarget::Agent, owner, &id)
                .await?
                .map(|(doc_id, _)| doc_id);
            let staged = attempt
                .stage_changes_in_txn(
                    txn,
                    owner,
                    SelfConfigTarget::Agent.collection_name(),
                    &id,
                    doc_id,
                    &experience_changes,
                )
                .await
                .map_err(AgentApplyError::from)?;
            experience = Some(serde_json::json!({
                "attempt_key": staged.attempt_key,
                "problem_key": staged.problem_key,
            }));
        }
    }
    Ok(AgentReceipt {
        committed: !preview,
        admitted: true,
        operation: kind,
        agent_did: id,
        host_root_access: root_access,
        granted_workspace_roots,
        not_copied,
        overridden_on_request,
        prompt_warning,
        experience,
        memory,
        agent: doc,
        make_default: args.make_default,
    })
}

async fn plan_create_root_access(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    owner: &str,
    agent_did: &str,
    policy: &crate::surface_root::WorkspaceRootPolicy,
    tools: &Tools,
    agent_caller: bool,
    home: Option<&std::path::Path>,
) -> Result<(Option<Value>, Option<String>), AgentApplyError> {
    use gents_protocol::operations::workspace_root::{
        create_root_action, CreateRootAction, CreateRootCoverage,
    };

    let (coverage, root_path) =
        match crate::surface_root::tools_root_reader_in_txn(txn, owner, policy, tools).await? {
            crate::surface_root::ToolRootReader::NotNeeded => (CreateRootCoverage::NotNeeded, None),
            crate::surface_root::ToolRootReader::Published(root) => {
                (CreateRootCoverage::Published, Some(root))
            }
            crate::surface_root::ToolRootReader::Unpublished(root) => {
                (CreateRootCoverage::Unpublished, Some(root))
            }
        };
    match create_root_action(agent_caller, coverage) {
        CreateRootAction::None => Ok((None, None)),
        CreateRootAction::GrantInTransaction => Ok((None, root_path)),
        CreateRootAction::ReportWaitingForUser => {
            let published = (coverage == CreateRootCoverage::Published)
                .then_some(root_path.as_deref())
                .flatten();
            Ok((
                Some(crate::surface_root::reader_grant_step(
                    agent_did, published, home, true,
                )),
                None,
            ))
        }
        CreateRootAction::Refuse => {
            let root = root_path.unwrap_or_default();
            Err(AgentOperationError::WorkspaceRootGrantRefused {
                agent_did: agent_did.to_owned(),
                root: root.clone(),
                remedy: root_grant_remedy(agent_did, &root, false, home),
            }
            .into())
        }
    }
}

fn root_grant_remedy(
    agent_did: &str,
    root: &str,
    published: bool,
    home: Option<&std::path::Path>,
) -> String {
    let grant = match home {
        Some(home) => gents_protocol::node_readiness::workspace_root_reader_grant(
            root,
            agent_did,
            &home.display().to_string(),
        ),
        None => format!(
            "gents config workspace-root grant-reader --path {root} --agent-did {agent_did}"
        ),
    };
    if published {
        format!("grant it with `{grant}`")
    } else {
        format!(
            "publish the root first (`gents config workspace-root publish --path {root}`) and grant it with `{grant}`"
        )
    }
}
