use anyhow::{Context, Result};
use gents_documents::patch::SelfConfigTarget;
use gents_documents::views::agents::AgentList;
use gents_documents::views::config::{AgentContextList, DatastoreToolSurfaceList, ToolsList};
use gents_documents::Agent;
use gents_inference::views::profiles::ProfileList;
use gents_inference::views::settings::ExecutionList;
use gents_protocol::agent_identity::AgentIdentityBinding;
use gents_protocol::document_query::fields;
use gents_protocol::operations::agent::{
    AgentCreateInput, AgentCreateOperation, AgentOperationError, OwnerToolsRefusal,
};
use gents_protocol::operations::permission::{
    AgentPermission, AgentPermissionInput, AgentPermissionReceipt, PermissionChange,
};
use gents_protocol::operations::NextCall;
use gents_protocol::operations::StringUpdate;
use gents_session::surface_root::presets;
use gents_store::collection::Collection;
use serde_json::{json, Value};

use crate::cli::output_format::OutputFormat;
use crate::cli::*;
use crate::config_writes::ConfigAccess;
use crate::request_helpers::resolve_dual_id;
use crate::{print_json, resolve_config_access};
use gents_service::home_state::read_init_config;
use gents_service::home_state::resolve_home_dir;

pub(super) async fn agent_set(args: AgentUpsertArgs) -> Result<()> {
    let endpoint =
        gents_service::home_state::resolve_graphql_endpoint(Some(&args.graphql), None).await?;
    let access = ConfigAccess::Graphql(endpoint.clone());
    let owner = &args.node_did;
    let (agent, binding) = match args.agent_did.as_deref() {
        Some(agent_did) => {
            let row = access
                .transact_readonly("cli.agent.identity", |txn| {
                    Box::pin(async move {
                        scoped_row(
                            txn.read_view(&AgentList::new(owner).agent_did(agent_did))
                                .await?,
                            Collection::Agent,
                            owner,
                            agent_did,
                        )
                    })
                })
                .await?
                .context("Agent DID does not exist; omit --agent-did to provision a new agent")?;
            let mut agent = row.agent;
            if args.display_name.is_some() {
                agent.display_name = args.display_name.clone();
            }
            if args.description.is_some() {
                agent.description = args.description.clone();
            }
            if args.context_id.is_some() {
                agent.context_id = args.context_id.clone();
            }
            agent.inference_profile_id = args.inference_profile_id.clone();
            agent.enabled = args.enabled;
            if !args.tags.is_empty() {
                agent.tags = args.tags.clone();
            }
            if args.request_workers.is_some() {
                agent.request_workers = args.request_workers;
            }
            if args.wait_cap.is_some() {
                agent.wait_cap = args.wait_cap;
            }
            // A cleared cap takes the dynamic default back, which the store
            // spells as no value at all (`apply` drops a `Some(None)`).
            if args.clear_wait_cap {
                agent.wait_cap = None;
            }
            (agent, None)
        }
        None => {
            let binding =
                gents_store::identity::provision_agent_identity_remote(&endpoint, &args.node_did)
                    .await?;
            let agent = Agent {
                agent_did: binding.agent_did.clone(),
                creation_nonce: binding.creation_nonce.clone(),
                node_did: args.node_did.clone(),
                display_name: args.display_name.clone(),
                description: args.description.clone(),
                context_id: args.context_id.clone(),
                inference_profile_id: args.inference_profile_id.clone(),
                enabled: args.enabled,
                tags: args.tags.clone(),
                request_workers: args.request_workers,
                wait_cap: args.wait_cap,
                created_at: Some(chrono::Utc::now().to_rfc3339()),
            };
            (agent, Some(binding))
        }
    };
    let creating = binding.is_some();
    let receipt = gents_session::operations::agent::put(
        &access,
        owner,
        &agent,
        binding,
        false,
        &Default::default(),
    )
    .await
    .map_err(|error| {
        if creating {
            AgentFailure::create(error, AgentCreateOperation::Create)
        } else {
            AgentFailure::edit(error)
        }
    })?;
    print_json(&json!({
        "operation": receipt.operation,
        "agent_did": receipt.agent_did,
        "node_did": args.node_did,
        "context_id": receipt.agent.context_id,
        "inference_profile_id": receipt.agent.inference_profile_id,
        "enabled": receipt.agent.enabled,
    }))
}

fn local_node_did(home: Option<&std::path::Path>) -> Result<String> {
    read_init_config(&resolve_home_dir(home))?
        .map(|config| config.node_did)
        .context("No runtime configured; pass the target runtime home.")
}

/// A refused agent operation, shown with the command that corrects it. Its
/// causes stay those of the refusal.
#[derive(Debug)]
pub(crate) struct AgentFailure {
    error: AgentOperationError,
    next: NextCall,
}

impl AgentFailure {
    /// A failed create or clone.
    pub(crate) fn create(error: AgentOperationError, operation: AgentCreateOperation) -> Self {
        let next = error.recovery(operation);
        Self { error, next }
    }

    /// A failed edit, disable or default choice on an existing Agent.
    pub(crate) fn edit(error: AgentOperationError) -> Self {
        let next = error.edit_recovery();
        Self { error, next }
    }
}

impl std::fmt::Display for AgentFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let next = crate::next_call::command(self.next, None);
        write!(formatter, "{}\nNext: {next}", self.error)?;
        if matches!(self.error, AgentOperationError::CatalogNotHeld) {
            write!(
                formatter,
                "\nA Node owner or administrator makes the agent a Node administrator, the one grant of the catalog: gents config agent grant-node-admin --graphql <GRAPHQL_URL> --node-did <NODE_DID> <AGENT_DID>"
            )?;
        }
        Ok(())
    }
}

impl std::error::Error for AgentFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.error.source()
    }
}

async fn create_agent(
    access: &ConfigAccess,
    owner: &str,
    identity_binding: AgentIdentityBinding,
    input: &AgentCreateInput,
) -> Result<Value> {
    let receipt = gents_session::operations::agent::create(
        access,
        owner,
        identity_binding,
        input,
        &Default::default(),
    )
    .await
    .map_err(|error| AgentFailure::create(error, input.operation))?;
    Ok(serde_json::to_value(receipt)?)
}

async fn submit_create(
    home: Option<&std::path::Path>,
    graphql: Option<&str>,
    owner: &str,
    input: AgentCreateInput,
) -> Result<()> {
    let endpoint = gents_service::home_state::resolve_graphql_endpoint(graphql, home).await?;
    let identity_binding =
        gents_store::identity::provision_agent_identity_remote(&endpoint, owner).await?;
    let access = ConfigAccess::Graphql(endpoint);
    let mut receipt = create_agent(&access, owner, identity_binding, &input).await?;
    target_host_root_receipt(&mut receipt, home, graphql)?;
    print_json(&receipt)
}

/// Address the owner's runnable commands without copying their command format.
fn target_host_root_receipt(
    receipt: &mut Value,
    home: Option<&std::path::Path>,
    graphql: Option<&str>,
) -> Result<()> {
    let graphql = graphql.map(str::trim).filter(|value| !value.is_empty());
    if home.is_none() && graphql.is_none() {
        return Ok(());
    }
    if let Some(Value::String(command)) = receipt.pointer_mut("/host_root_access/user_command") {
        *command = with_target(command, home, graphql);
        receipt["host_root_access"]["target_guidance"] = Value::Null;
        receipt["host_root_access"]["how_to_proceed"] =
            gents_protocol::node_readiness::reader_grant_how_to_proceed(false).into();
    }
    if let Some(Value::Array(omitted)) = receipt.get_mut("not_copied") {
        for entry in omitted {
            if let Some(Value::String(command)) = entry.get_mut("grant_command") {
                *command = with_target(command, home, graphql);
                entry["target_guidance"] = Value::Null;
            }
        }
    }
    Ok(())
}

/// `command` addressed to the runtime this invocation selected.
fn with_target(command: &str, home: Option<&std::path::Path>, graphql: Option<&str>) -> String {
    let mut command = command.to_owned();
    if let Some(home) = home {
        command.push_str(&format!(" --home {}", home.display()));
    }
    if let Some(graphql) = graphql.map(str::trim).filter(|graphql| !graphql.is_empty()) {
        command.push_str(&format!(" --graphql {graphql}"));
    }
    command
}

fn with_node_did(mut command: String, node_did: Option<&str>) -> String {
    if let Some(node_did) = node_did.map(str::trim).filter(|did| !did.is_empty()) {
        command.push_str(&format!(" --node-did {node_did}"));
    }
    command
}

fn optional_update(value: Option<String>) -> StringUpdate {
    value.map(StringUpdate::Set).unwrap_or_default()
}

async fn change_permission(
    graphql: &str,
    node_did: String,
    agent_did: String,
    permission: AgentPermission,
    grant: bool,
) -> Result<AgentPermissionReceipt> {
    let access = ConfigAccess::Graphql(
        gents_service::home_state::resolve_graphql_endpoint(Some(graphql), None).await?,
    );
    let input = AgentPermissionInput {
        node_did,
        agent_did,
        permission,
        change: if grant {
            PermissionChange::Grant
        } else {
            PermissionChange::Revoke
        },
    };
    Ok(
        gents_documents::agent_permission::change_agent_permission(&access, &input)
            .await
            .map_err(|error| {
                let next = error.recovery();
                crate::commands::refusal::Refusal::new(error, next)
            })?,
    )
}

pub(super) async fn agent_self_config_permission(
    args: AgentSelfConfigPermissionArgs,
    grant: bool,
) -> Result<()> {
    let receipt = change_permission(
        &args.graphql,
        args.node_did,
        args.agent_did,
        AgentPermission::SelfConfig,
        grant,
    )
    .await?;
    print_json(&json!({
        "node_did": receipt.node_did,
        "agent_did": receipt.agent_did,
        "self_config_granted": receipt.granted,
        "independent_document_grants_changed": false,
    }))
}

pub(super) async fn agent_node_administration(
    args: AgentNodeAdministrationArgs,
    grant: bool,
) -> Result<()> {
    let receipt = change_permission(
        &args.graphql,
        args.node_did,
        args.agent_did,
        AgentPermission::NodeAdministration,
        grant,
    )
    .await?;
    print_json(&json!({
        "node_did": receipt.node_did,
        "agent_did": receipt.agent_did,
        "node_administration_granted": receipt.granted,
    }))
}

pub(super) async fn agent_create(args: AgentCreateArgs) -> Result<()> {
    let operation = if args.clone_from.is_some() {
        AgentCreateOperation::Clone
    } else {
        AgentCreateOperation::Create
    };
    let owner = gents_service::home_state::resolve_node_did(
        args.home.as_deref(),
        args.node_did.as_deref(),
    )?;
    submit_create(
        args.home.as_deref(),
        args.graphql.as_deref(),
        &owner,
        AgentCreateInput {
            operation,
            clone_from: args.clone_from,
            context_id: args.context_id,
            display_name: args.display_name,
            description: optional_update(args.description),
            system_prompt: optional_update(args.system_prompt),
            profile_id: args.profile_id,
            preset: args.preset,
            root: optional_update(args.root),
            make_default: false,
        },
    )
    .await
}

pub(super) async fn agent_clone(args: AgentCloneArgs) -> Result<()> {
    let owner = local_node_did(args.home.as_deref())?;
    submit_create(
        args.home.as_deref(),
        args.graphql.as_deref(),
        &owner,
        AgentCreateInput {
            operation: AgentCreateOperation::Clone,
            clone_from: Some(args.source_agent_did),
            context_id: None,
            display_name: args.display_name,
            description: optional_update(args.description),
            system_prompt: optional_update(args.system_prompt),
            profile_id: args.profile_id,
            preset: None,
            root: optional_update(args.root),
            make_default: false,
        },
    )
    .await
}

pub(super) async fn agent_disable(args: AgentDisableArgs) -> Result<()> {
    let owner = local_node_did(args.home.as_deref())?;
    let access = ConfigAccess::Graphql(
        gents_service::home_state::resolve_graphql_endpoint(Some(&args.graphql), None).await?,
    );
    let receipt = gents_session::operations::agent::disable(&access, &owner, &args.agent_did)
        .await
        .map_err(AgentFailure::edit)?;
    print_json(&serde_json::to_value(receipt)?)
}

pub(super) async fn agent_default(args: AgentDefaultArgs) -> Result<()> {
    let owner = local_node_did(args.home.as_deref())?;
    let access = ConfigAccess::Graphql(
        gents_service::home_state::resolve_graphql_endpoint(Some(&args.graphql), None).await?,
    );
    let receipt = gents_session::operations::agent::choose_default(
        &access,
        &owner,
        &args.agent_did,
        args.enable,
    )
    .await
    .map_err(AgentFailure::edit)?;
    print_json(&serde_json::to_value(receipt)?)
}

pub(super) async fn agent_tools(args: AgentToolsArgs) -> Result<()> {
    let (access, home_dir) =
        crate::resolve_config_access(args.home.as_deref(), args.graphql.as_deref()).await?;
    let owner = super::binding::resolve_target_node_did(
        args.node_did.as_deref(),
        None,
        Some(&home_dir),
        args.graphql.as_deref(),
        Some(&access),
    )
    .await?;
    let (agent, tools_exist) = access
        .transact_readonly("cli.agent.tools.read", |txn| {
            let owner = &owner;
            let agent_did = &args.agent_did;
            let tools_id = &args.tools_id;
            Box::pin(async move {
                let agent = txn
                    .read_view(&AgentList::new(owner).agent_did(agent_did))
                    .await?
                    .into_iter()
                    .next()
                    .map(|row| row.agent);
                let tools_exist = txn
                    .read_view(&ToolsList::new(owner).id(tools_id))
                    .await?
                    .into_iter()
                    .next()
                    .is_some();
                Ok::<_, anyhow::Error>((agent, tools_exist))
            })
        })
        .await?;
    let agent = agent.with_context(|| format!("Agent {:?} does not exist", args.agent_did))?;
    anyhow::ensure!(
        tools_exist,
        "Tools {:?} does not exist on {owner}",
        args.tools_id
    );
    let context_id = agent
        .context_id
        .filter(|id| !id.trim().is_empty())
        .context("agent has no context; create and select a context first")?;
    let patches = [(
        SelfConfigTarget::AgentContext,
        context_id.clone(),
        vec![(
            "tools_id".to_owned(),
            Some(Value::String(args.tools_id.clone())),
        )],
    )];
    gents_observe::client_operations::patch_config_components_on(&access, &owner, &patches)
        .await
        .map_err(|error| agent_tools_error(error, &args, &home_dir, access.actor_did().as_deref()))?;
    print_json(&json!({
        "node_did": owner,
        "agent_did": args.agent_did,
        "context_id": context_id,
        "tools_id": args.tools_id,
    }))
}

fn agent_tools_error(
    error: anyhow::Error,
    args: &AgentToolsArgs,
    home: &std::path::Path,
    actor: Option<&str>,
) -> anyhow::Error {
    let Some(refusal) = OwnerToolsRefusal::in_chain(error.as_ref()) else {
        return error;
    };
    let holder = cli_owner_tools_holder(home, &refusal.runtime_owner_did, actor);
    let command = with_node_did(
        with_target(
            &refusal.command,
            args.home.as_deref(),
            args.graphql.as_deref(),
        ),
        args.node_did.as_deref(),
    );
    let message = format!("{}\nNext: {command}", refusal.explanation(&holder));
    error.context(message)
}

fn cli_owner_tools_holder(
    home: &std::path::Path,
    owner_did: &str,
    actor_did: Option<&str>,
) -> String {
    if actor_did == Some(owner_did) {
        return "this CLI client".to_owned();
    }
    if let Some(path) = gents_service::home_state::cli_identity_dir_for(home, owner_did) {
        return format!("the CLI identity at {}", path.display());
    }
    "an unidentified holder".to_owned()
}

fn scoped_row<T>(rows: Vec<T>, collection: Collection, owner: &str, id: &str) -> Result<Option<T>> {
    anyhow::ensure!(
        rows.len() <= 1,
        "ambiguous {} {id:?}: {} live rows of {owner} resolve this logical id",
        collection.graphql_type(),
        rows.len()
    );
    Ok(rows.into_iter().next())
}

fn document_value<T>(document: &T, fields: &[&str]) -> Result<Value>
where
    T: serde::Serialize,
{
    let mut value = serde_json::to_value(document)?;
    let object = value
        .as_object_mut()
        .context("configuration document must be an object")?;
    for field in fields {
        object.entry((*field).to_owned()).or_insert(Value::Null);
    }
    Ok(value)
}

async fn classify_preset<R>(
    access: &R,
    tools: &gents_documents::Tools,
) -> Result<Option<&'static str>>
where
    R: gents_store::config_client::ConfigRead + ?Sized,
{
    use gents_documents::merge_datastore_tool_surfaces;
    tools.validate()?;
    let ids = tools
        .datastore
        .as_ref()
        .and_then(|datastore| datastore.datastore_tool_surface_ids.as_deref())
        .unwrap_or_default();
    let views = ids
        .iter()
        .map(|id| DatastoreToolSurfaceList::new(&tools.node_did).id(id))
        .collect::<Vec<_>>();
    let rows = gents_store::views::read_views(access, views.as_slice()).await?;
    let surfaces = rows
        .into_iter()
        .zip(ids)
        .map(|(rows, id)| {
            scoped_row(rows, Collection::DatastoreToolSurface, &tools.node_did, id)?
                .map(|row| row.document)
                .with_context(|| format!("missing selected datastore surface {id:?}"))
        })
        .collect::<Result<Vec<_>>>()?;
    let merged = merge_datastore_tool_surfaces(tools, &surfaces)?;
    presets::classify_tools(tools, &merged)
}

pub(super) async fn agent_show(args: AgentShowArgs) -> Result<()> {
    let AgentShowArgs {
        show: args,
        node_did,
    } = args;
    let id = resolve_dual_id("agent", "--id", args.id.as_deref(), args.id_flag.as_deref())?;
    args.output
        .ensure_supported("config agent show", &[OutputFormat::Json])?;
    let (access, _) = resolve_config_access(args.home.as_deref(), args.graphql.as_deref())
        .await
        .context("resolving access for config agent show")?;
    let owner =
        gents_documents::operations::owner::resolve_agent_owner(&access, node_did.as_deref(), &id)
            .await
            .map_err(|error| {
                let next = format!("gents config agent show {id} --node-did <NODE_DID>");
                let message = format!("{error}\nNext: {next}");
                anyhow::Error::new(error).context(message)
            })?;

    let row = access.transact_readonly("cli.agent.show", |txn| {
        let owner = &owner;
        let id = &id;
        Box::pin(async move {
            let agent = scoped_row(
                txn.read_view(&AgentList::new(owner).agent_did(id)).await?,
                Collection::Agent,
                owner,
                id,
            )?.ok_or_else(|| anyhow::anyhow!("not found: no Agent document with agent_did {id} on {owner}"))?.agent;
            let context = match agent.context_id.as_deref().filter(|id| !id.trim().is_empty()) {
                Some(id) => scoped_row(txn.read_view(&AgentContextList::new(owner).id(id)).await?,
                    Collection::AgentContext, owner, id)?.map(|row| row.document),
                None => None,
            };
            let tools = match context.as_ref().and_then(|context| context.tools_id.as_deref())
                .filter(|id| !id.trim().is_empty()) {
                Some(id) => scoped_row(txn.read_view(&ToolsList::new(owner).id(id)).await?,
                    Collection::Tools, owner, id)?.map(|row| row.document),
                None => None,
            };
            let profile = if agent.inference_profile_id.trim().is_empty() {
                None
            } else {
                scoped_row(txn.read_view(&ProfileList::new(owner).profile_id(&agent.inference_profile_id)).await?,
                    Collection::InferenceProfile, owner, &agent.inference_profile_id)?.map(|row| row.profile)
            };
            let execution = match profile
                .as_ref()
                .and_then(|profile| profile.execution_id.as_deref())
                .filter(|id| !id.trim().is_empty())
            {
                Some(id) => scoped_row(
                    txn.read_view(&ExecutionList::new(owner).id(id)).await?,
                    Collection::InferenceExecution,
                    owner,
                    id,
                )?
                .map(|row| row.settings),
                None => None,
            };
            let preset_name = match tools.as_ref() {
                Some(tools) => Some(classify_preset(txn, tools).await?.unwrap_or("custom")),
                None => None,
            };
            let root = tools.as_ref().and_then(|tools| tools.host.as_ref()?.root.clone());
            let tools = tools.as_ref().map(|tools| {
                let mut value = document_value(tools, fields::tools::FIELD_NAMES)?;
                if let Some(object) = value.as_object_mut() {
                    object.remove(fields::tools::UPDATED_AT.name());
                    if object
                        .get(fields::tools::TENANT_ID.name())
                        .is_none_or(|v| v.is_null() || v.as_str() == Some(""))
                    {
                        object.remove(fields::tools::TENANT_ID.name());
                    }
                }
                Ok::<_, anyhow::Error>(value)
            }).transpose()?;
            let mut row = document_value(&agent, fields::agent::FIELD_NAMES)?;
            let object = row.as_object_mut().context("agent document must be an object")?;
            object.remove(fields::agent::UPDATED_AT.name());
            object.insert(fields::agent::ENABLED.name().to_owned(), json!(agent.enabled));
            object.insert("resolved".to_owned(), json!({
                "root": root,
                "preset_name": preset_name,
                "profile": profile.as_ref().map(|profile| document_value(profile, fields::inference_profile::FIELD_NAMES)).transpose()?,
                "execution": execution.as_ref().map(|execution| document_value(execution, fields::inference_execution::FIELD_NAMES)).transpose()?,
                "context": context.as_ref().map(|context| document_value(context, fields::agent_context::FIELD_NAMES)).transpose()?,
                "tools": tools,
            }));
            Ok::<_, anyhow::Error>(row)
        })
    }).await?;

    print_json(&row)
}

#[cfg(test)]
mod tests {
    #[test]
    fn targeted_root_receipts_drop_target_guidance_and_unknown_targets_keep_it() {
        let original = serde_json::json!({
            "agent_did": "did:key:helper",
            "host_root_access": {
                "published_root": "/workspace",
                "user_command": "gents config workspace-root grant-reader --path /workspace --agent-did did:key:helper",
                "target_guidance": "Select this node with --home."
            }
        });
        for (home, graphql, expected) in [
            (Some(std::path::Path::new("/node/home")), None,
             "gents config workspace-root grant-reader --path /workspace --agent-did did:key:helper --home /node/home"),
            (None, Some("http://node/graphql"),
             "gents config workspace-root grant-reader --path /workspace --agent-did did:key:helper --graphql http://node/graphql"),
        ] {
            let mut receipt = original.clone();
            super::target_host_root_receipt(&mut receipt, home, graphql).unwrap();
            assert_eq!(receipt["host_root_access"]["user_command"], expected);
            assert!(receipt["host_root_access"]["target_guidance"].is_null());
            assert!(!receipt["host_root_access"]["how_to_proceed"]
                .as_str()
                .unwrap()
                .contains("target_guidance"));
        }
        let mut unknown = original.clone();
        super::target_host_root_receipt(&mut unknown, None, None).unwrap();
        assert_eq!(unknown, original, "retain guidance when no target is known");
        let mut unpublished = original;
        unpublished["host_root_access"]["published_root"] = serde_json::Value::Null;
        unpublished["host_root_access"]["user_command"] =
            serde_json::json!("gents config workspace-root list");
        super::target_host_root_receipt(
            &mut unpublished,
            Some(std::path::Path::new("/node/home")),
            None,
        )
        .unwrap();
        assert_eq!(
            unpublished["host_root_access"]["user_command"],
            "gents config workspace-root list --home /node/home"
        );
    }

    #[test]
    fn owner_tools_next_command_carries_the_selected_target() {
        let refusal = gents_protocol::operations::agent::OwnerToolsRefusal::new(
            "did:key:node",
            "did:key:owner",
            "did:key:agent",
            "owner-tools",
            vec!["bash".to_owned()],
        );
        let next = |home: Option<&std::path::Path>, graphql: Option<&str>, node: Option<&str>| {
            let args = AgentToolsArgs {
                home: home.map(ToOwned::to_owned),
                graphql: graphql.map(str::to_owned),
                node_did: node.map(str::to_owned),
                agent_did: refusal.agent_did.clone(),
                tools_id: refusal.tools_id.clone(),
            };
            super::agent_tools_error(
                anyhow::Error::new(refusal.clone()),
                &args,
                std::path::Path::new("/other/home"),
                Some("did:key:owner"),
            )
            .to_string()
            .split_once("\nNext: ")
            .unwrap()
            .1
            .to_owned()
        };
        assert_eq!(
            next(None, None, None),
            "gents config agent tools did:key:agent owner-tools"
        );
        assert_eq!(
            next(Some(std::path::Path::new("/other/home")), None, None),
            "gents config agent tools did:key:agent owner-tools --home /other/home"
        );
        assert_eq!(
            next(None, Some("http://node/graphql"), Some("did:key:node")),
            "gents config agent tools did:key:agent owner-tools --graphql http://node/graphql --node-did did:key:node"
        );
    }

    use gents_store::graphql::escape_graphql_string;
    use gents_store::identity::NodeIdentity as _;

    use defra_node::Node as EmbeddedNode;
    use gents_documents::Tools;
    use serde_json::Value;

    use super::*;

    async fn read_canonical(
        node: &EmbeddedNode,
        collection: &str,
        id_field: &str,
        owner: &str,
        id: &str,
        extra_fields: &str,
    ) -> Result<Option<Value>> {
        let query = format!(
            r#"{{ {collection}(filter: {{ node_did: {{ _eq: "{}" }}, {id_field}: {{ _eq: "{}" }} }}, limit: 2) {{ {id_field} node_did {extra_fields} }} }}"#,
            escape_graphql_string(owner),
            escape_graphql_string(id),
        );
        let response = node.execute(&query).await;
        anyhow::ensure!(!response.has_errors(), "query {collection} failed");
        let rows = response
            .data
            .as_ref()
            .and_then(|data| data.get(collection))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        anyhow::ensure!(
            rows.len() <= 1,
            "ambiguous {collection} {id:?} under {owner:?}"
        );
        Ok(rows.into_iter().next())
    }

    /// Slug resolution with a replicated peer row present.
    /// A bare ID prefers the local node's row; a genuine ambiguity names the
    /// candidate rows instead of counting them.
    #[nuclei::test]
    async fn agent_create_and_clone_materialize_canonical_chain() -> Result<()> {
        let client = gents_host::test_support::ClientHome::new().await;
        let node = client.node().clone();
        let owner = client.node_did();
        use gents_documents::apply_desired_state_plan;
        use gents_documents::{DesiredStateApplyDocument, DesiredStateApplyPlan};
        let documents = [
            (Collection::InferenceBackend,json!({"node_did":owner,"backend_id":"backend","name":"Test","provider_kind":"OpenAiCompatible","endpoint":"http://127.0.0.1:1/v1","auth":{"kind":"unauthenticated"}})),
            (Collection::InferenceProfile,json!({"node_did":owner,"profile_id":"profile-1","backend_id":"backend","model_name":"test"})),
        ].into_iter().map(|(collection,value)| DesiredStateApplyDocument{collection,add:value.clone(),update:value}).collect();
        let plan = DesiredStateApplyPlan::new(documents)?;
        let access = client.access.clone();
        access
            .transact_write("test.agent.profile", |txn| {
                let plan = &plan;
                Box::pin(async move {
                    apply_desired_state_plan(
                        txn,
                        plan,
                        &gents_inference::resolved::ProviderProfilePolicy,
                    )
                    .await
                })
            })
            .await?;
        // Write-preset host tools run only under a User-published root.
        let workspace = tempfile::tempdir()?;
        let root = std::fs::canonicalize(workspace.path())?
            .to_string_lossy()
            .into_owned();
        gents_session::surface_root::root_publication::set_workspace_root_with_readers(
            &access,
            owner,
            &root,
            None,
            true,
            &[],
        )
        .await?;
        let user = identity::Did::new(client.user.did())?;
        let provision = || {
            gents_store::identity::provision_agent_identity_authorized(
                &node,
                client.home.node_identity.as_ref(),
                &user,
            )
        };
        let create = |operation| AgentCreateInput {
            operation,
            clone_from: None,
            context_id: None,
            display_name: "Canonical".into(),
            description: StringUpdate::Omitted,
            system_prompt: StringUpdate::Omitted,
            profile_id: "profile-1".into(),
            preset: None,
            root: StringUpdate::Omitted,
            make_default: false,
        };
        let doc = AgentCreateInput {
            description: StringUpdate::Set("Canonical test agent".into()),
            system_prompt: StringUpdate::Set("Perform the requested work and verify it.".into()),
            preset: Some("write".into()),
            root: StringUpdate::Set(root.clone()),
            ..create(AgentCreateOperation::Create)
        };
        let outcome = create_agent(&access, owner, provision().await?, &doc).await?;
        assert_eq!(outcome["committed"], true);
        let agent_did = outcome["agent_did"].as_str().context("created agent ID")?;

        let agent = gents_documents::load_agent(&node, owner, agent_did)
            .await?
            .expect("created agent exists");
        assert_eq!(agent.inference_profile_id, "profile-1");
        let context_id = agent.context_id.clone().expect("create mints a context");
        let context_row = read_canonical(
            &node,
            "AgentContext",
            "context_id",
            owner,
            &context_id,
            "tools_id",
        )
        .await?
        .expect("created context exists");
        let tools_id = context_row
            .get("tools_id")
            .and_then(Value::as_str)
            .expect("write preset mints tools")
            .to_string();
        let tools_row = read_canonical(&node, "Tools", "tools_id", owner, &tools_id, "host")
            .await?
            .expect("created tools exist");
        let tools: Tools = serde_json::from_value(tools_row.clone())?;
        assert_eq!(
            tools
                .host
                .as_ref()
                .and_then(|host| host.bash.as_ref())
                .map(|bash| bash.mode),
            Some(gents_documents::BashMode::Unrestricted),
        );

        let clone_doc = AgentCreateInput {
            clone_from: Some(agent_did.to_owned()),
            display_name: "Cloned".into(),
            ..create(AgentCreateOperation::Clone)
        };
        let clone_outcome = create_agent(&access, owner, provision().await?, &clone_doc).await?;
        assert_eq!(clone_outcome["committed"], true);
        assert!(clone_outcome.get("not_copied").is_none());
        let cloned_id = clone_outcome["agent_did"]
            .as_str()
            .context("cloned agent ID")?;
        assert_ne!(cloned_id, agent_did);
        let cloned = gents_documents::load_agent(&node, owner, cloned_id)
            .await?
            .expect("cloned agent exists");
        let cloned_context_id = cloned
            .context_id
            .clone()
            .expect("clone mints a private context");
        assert_ne!(cloned_context_id, context_id);
        let cloned_context_row = read_canonical(
            &node,
            "AgentContext",
            "context_id",
            owner,
            &cloned_context_id,
            "tools_id",
        )
        .await?
        .expect("cloned context exists");
        let cloned_tools_id = cloned_context_row
            .get("tools_id")
            .and_then(Value::as_str)
            .expect("cloned tools")
            .to_string();
        assert_ne!(
            cloned_tools_id, tools_id,
            "clone must not mutate the shared source tools"
        );
        assert!(access
            .read_view(&AgentList::new("did:key:foreign").agent_did(agent_did))
            .await?
            .is_empty());
        assert!(!access
            .read_view(&AgentList::new(owner).agent_did(agent_did))
            .await?
            .is_empty());
        let preset = classify_preset(&access, &tools).await?;
        assert_eq!(preset, Some("write"));
        let source_tools = read_canonical(&node, "Tools", "tools_id", owner, &tools_id, "host")
            .await?
            .expect("source tools unchanged");
        assert_eq!(source_tools.get("tools_id"), Some(&json!(tools_id)));

        let mut printed = String::new();
        let named = |text: String| {
            let mut text = text;
            for (value, name) in [
                (outcome["agent"]["creation_nonce"].as_str(), "<NONCE>"),
                (
                    clone_outcome["agent"]["creation_nonce"].as_str(),
                    "<CLONE_NONCE>",
                ),
                (Some(agent_did), "<CREATED>"),
                (Some(cloned_id), "<CLONED>"),
                (Some(root.as_str()), "<ROOT>"),
                (Some(owner), "<NODE>"),
            ] {
                text = text.replace(value.expect("receipt names it"), name);
            }
            text
        };
        for (label, receipt) in [("create", &outcome), ("clone", &clone_outcome)] {
            printed.push_str(&format!(
                "## {label}\n{}\n",
                named(serde_json::to_string_pretty(receipt)?)
            ));
        }
        for (label, input) in [
            (
                "create with an unpublished profile",
                AgentCreateInput {
                    system_prompt: StringUpdate::Set("Work.".into()),
                    profile_id: "absent".into(),
                    ..create(AgentCreateOperation::Create)
                },
            ),
            (
                "create with an unpublished root",
                AgentCreateInput {
                    system_prompt: StringUpdate::Set("Work.".into()),
                    preset: Some("readonly".into()),
                    root: StringUpdate::Set("/pinned/unpublished".into()),
                    ..create(AgentCreateOperation::Create)
                },
            ),
            (
                "clone with a preset",
                AgentCreateInput {
                    clone_from: Some(agent_did.to_owned()),
                    display_name: "Cloned".into(),
                    preset: Some("write".into()),
                    ..create(AgentCreateOperation::Clone)
                },
            ),
        ] {
            let error = create_agent(&access, owner, provision().await?, &input)
                .await
                .expect_err(label);
            let report = format!(
                "Error: {}",
                gents_protocol::error_chain::ErrorReport(error.as_ref())
            );
            printed.push_str(&format!("## {label}\n{}\n", named(report)));
        }
        assert!(
            printed == PINNED_OUTPUT,
            "agent create/clone CLI output changed\n<<<TRANSCRIPT\n{printed}TRANSCRIPT>>>"
        );
        Ok(())
    }

    const PINNED_OUTPUT: &str = r###"## create
{
  "admitted": true,
  "agent": {
    "agent_did": "<CREATED>",
    "context_id": "<CREATED>:context",
    "creation_nonce": "<NONCE>",
    "description": "Canonical test agent",
    "display_name": "Canonical",
    "inference_profile_id": "profile-1",
    "node_did": "<NODE>"
  },
  "agent_did": "<CREATED>",
  "committed": true,
  "granted_workspace_roots": [
    "<ROOT>"
  ],
  "make_default": false,
  "operation": "create"
}
## clone
{
  "admitted": true,
  "agent": {
    "agent_did": "<CLONED>",
    "context_id": "<CLONED>:context",
    "creation_nonce": "<CLONE_NONCE>",
    "display_name": "Cloned",
    "inference_profile_id": "profile-1",
    "node_did": "<NODE>"
  },
  "agent_did": "<CLONED>",
  "committed": true,
  "granted_workspace_roots": [
    "<ROOT>"
  ],
  "make_default": false,
  "memory": {
    "carry_call": "memory carry from_agent=<CREATED>"
  },
  "operation": "clone"
}
## create with an unpublished profile
Error: select a published inference profile
Next: gents config profile list
## create with an unpublished root
Error: Tools.host.root "/pinned/unpublished" is not admitted by published WorkspaceRoot policy: nonexistent path is outside the allowed roots
Next: gents config agent create --help
## clone with a preset
Error: clone inherits its source tools; edit the cloned Tools to change grants
Next: gents config agent --help
"###;

    #[nuclei::test]
    async fn raw_set_rejects_dangling_profile_reference() -> Result<()> {
        use gents_documents::apply_desired_state_plan;
        use gents_documents::{DesiredStateApplyDocument, DesiredStateApplyPlan};
        let client = gents_host::test_support::ClientHome::new().await;
        let binding =
            gents_store::identity::provision_agent_identity(client.home.node_identity.as_ref())?;
        let agent = json!({
            "creation_nonce": binding.creation_nonce,
            "agent_did": binding.agent_did,
            "node_did": client.node_did(),
            "inference_profile_id": "missing-profile",
            "enabled": true,
        });
        let plan = DesiredStateApplyPlan::new(vec![DesiredStateApplyDocument {
            collection: Collection::Agent,
            add: agent.clone(),
            update: agent,
        }])?;
        let error = client
            .access
            .transact_write("test.agent.dangling_profile", |txn| {
                let plan = &plan;
                Box::pin(async move {
                    apply_desired_state_plan(
                        txn,
                        plan,
                        &gents_inference::resolved::ProviderProfilePolicy,
                    )
                    .await
                })
            })
            .await
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("missing-profile"),
            "{error:#}"
        );
        let response = client
            .access
            .execute("{ Agent {agent_did} AgentContext {context_id} Tools {tools_id} }")
            .await?;
        for name in ["Agent", "AgentContext", "Tools"] {
            assert_eq!(
                response["data"][name],
                serde_json::json!([]),
                "{name} must stay empty after a rejected write"
            );
        }
        Ok(())
    }
}
