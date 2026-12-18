//! The single entry points every front end calls for agent operations (Lean
//! `SelfConfig.frontEndAdmission`): each goes through the one materializer,
//! which admits through `decide_agent_operation` from the acting actor's ACP
//! grants. No category or held-grant bound is checked here: those bind an
//! Agent caller and stay in the config tool's adapter.

use gents_protocol::agent_identity::AgentIdentityBinding;
use gents_protocol::operations::agent::{AgentCreateInput, AgentEdit, AgentOperationError};

use crate::agent_operations::ConfigureAgentParams;
use crate::surface_root::SelfConfigProcessCeiling;
use gents_documents::Agent;
use gents_store::config_client::ConfigAccess;

pub use crate::agent_operations::agent::{
    decide_agent_operation, materialize_agent, AgentActor, AgentCandidate, AgentCatalogView,
    AgentCreateRequest, AgentOperation, MaterializedAgentSession, AGENT_EDIT_FIELDS,
};
pub use gents_protocol::operations::agent::{AgentOutcome, AgentRefusal};

pub type AgentReceipt = gents_protocol::operations::agent::AgentReceipt<Agent>;

/// Creates or clones an Agent with its Context and Tools in one transaction,
/// written as whoever `access` signs for. `identity_binding` comes from the
/// caller's own provisioning route.
pub async fn create(
    access: &ConfigAccess,
    owner: &str,
    identity_binding: AgentIdentityBinding,
    input: &AgentCreateInput,
    ceiling: &SelfConfigProcessCeiling,
) -> Result<AgentReceipt, AgentOperationError> {
    crate::agent_operations::create_agent(access, owner, identity_binding, input, ceiling).await
}

/// Lean `SelfConfig.AgentOperation.edit`: changes the named fields of an
/// existing Agent. `enabled: Some(false)` is a disable.
pub async fn edit(
    access: &ConfigAccess,
    owner: &str,
    agent_did: &str,
    edit: &AgentEdit,
) -> Result<AgentReceipt, AgentOperationError> {
    commit(access, owner, edit_params("edit", agent_did, edit, false)).await
}

/// Lean `SelfConfig.disableFields`: the edit `enabled := false`.
pub async fn disable(
    access: &ConfigAccess,
    owner: &str,
    agent_did: &str,
) -> Result<AgentReceipt, AgentOperationError> {
    commit(
        access,
        owner,
        edit_params("disable", agent_did, &AgentEdit::default(), false),
    )
    .await
}

/// Lean `SelfConfig.chooseDefault`: makes `agent_did` the Node's default.
/// With `enable` it is the edit `enabled := true` with the default switch, so
/// a disabled Agent can become the default in one call.
pub async fn choose_default(
    access: &ConfigAccess,
    owner: &str,
    agent_did: &str,
    enable: bool,
) -> Result<AgentReceipt, AgentOperationError> {
    commit(access, owner, default_params(agent_did, enable)).await
}

/// Writes a whole Agent document, for front ends that save one: an existing
/// Agent becomes the edit of its changed writable fields; a new one, with
/// `identity_binding` for its DID, becomes a create that selects the
/// document's Context and profile.
pub async fn put(
    access: &ConfigAccess,
    owner: &str,
    agent: &Agent,
    identity_binding: Option<AgentIdentityBinding>,
    make_default: bool,
    ceiling: &SelfConfigProcessCeiling,
) -> Result<AgentReceipt, AgentOperationError> {
    crate::agent_operations::apply_agent(
        access,
        owner,
        &put_params(agent, identity_binding, make_default),
        ceiling,
    )
    .await
}

pub use crate::agent_operations::ObservedAdmission;

/// Observes the grants `access` holds over `agent_dids`, and the Node's
/// default, for a save that writes Agents inside its own transaction
/// (`edit_in_txn`, `put_in_txn`). Observe before opening the transaction.
pub async fn observe(
    access: &ConfigAccess,
    owner: &str,
    agent_dids: &[String],
    home: Option<std::path::PathBuf>,
) -> Result<ObservedAdmission, AgentOperationError> {
    Ok(
        crate::agent_operations::observe_admission(access, owner, agent_dids)
            .await?
            .with_node_home(home),
    )
}

/// `edit` inside the caller's transaction, admitted from `admission`.
pub async fn edit_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    owner: &str,
    admission: &ObservedAdmission,
    agent_did: &str,
    edit: &AgentEdit,
) -> Result<AgentReceipt, AgentOperationError> {
    crate::agent_operations::apply_agent_in_txn(
        txn,
        owner,
        admission,
        &edit_params("edit", agent_did, edit, false),
        &SelfConfigProcessCeiling::default(),
    )
    .await
}

/// `put` inside the caller's transaction, admitted from `admission`.
pub async fn put_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    owner: &str,
    admission: &ObservedAdmission,
    agent: &Agent,
    identity_binding: Option<AgentIdentityBinding>,
    context_patch: Option<&gents_protocol::operations::agent::AgentContextPatch>,
    ceiling: &SelfConfigProcessCeiling,
) -> Result<AgentReceipt, AgentOperationError> {
    if let Some(patch) = context_patch {
        if agent.context_id.as_deref() != Some(patch.context_id.as_str()) {
            return Err(AgentOperationError::ContextPatchMismatch);
        }
        let changes = patch
            .changes
            .iter()
            .map(|(field, value)| (field.clone(), Some(value.clone())))
            .collect();
        gents_documents::operations::write::write_in_txn(
            txn,
            &gents_documents::operations::write::DocumentWrite {
                target: gents_documents::patch::SelfConfigTarget::AgentContext,
                owner,
                id: &patch.context_id,
                mode: gents_protocol::operations::document::WriteMode::Update,
                patch: &changes,
                node_binding: None,
            },
            &|_| Ok(()),
            &gents_inference::resolved::ProviderProfilePolicy,
            true,
        )
        .await
        .map_err(|error| {
            error.finish(gents_protocol::operations::document::DocumentOperationError::Passthrough)
        })
        .map_err(|error| {
            AgentOperationError::Passthrough(gents_protocol::error_chain::PassedThrough::error(
                error,
            ))
        })?;
    }
    crate::agent_operations::apply_agent_in_txn(
        txn,
        owner,
        admission,
        &put_params(agent, identity_binding, false),
        ceiling,
    )
    .await
}

fn edit_params(
    operation: &str,
    agent_did: &str,
    edit: &AgentEdit,
    make_default: bool,
) -> ConfigureAgentParams {
    ConfigureAgentParams {
        action: operation.to_owned(),
        agent_did: Some(agent_did.to_owned()),
        display_name: edit.display_name.clone(),
        description: edit.description.clone(),
        system_prompt: edit.system_prompt.clone(),
        profile_id: edit.inference_profile_id.clone(),
        context_id: edit.context_id.clone(),
        enabled: edit.enabled,
        tags: edit.tags.clone(),
        request_workers: edit.request_workers,
        wait_cap: edit.wait_cap,
        make_default,
        ..Default::default()
    }
}

fn default_params(agent_did: &str, enable: bool) -> ConfigureAgentParams {
    let edit = AgentEdit {
        enabled: enable.then_some(true),
        ..Default::default()
    };
    edit_params("edit", agent_did, &edit, true)
}

fn put_params(
    agent: &Agent,
    identity_binding: Option<AgentIdentityBinding>,
    make_default: bool,
) -> ConfigureAgentParams {
    ConfigureAgentParams {
        action: "put".to_owned(),
        identity_binding,
        make_default,
        put: Some(Box::new(agent.clone())),
        ..Default::default()
    }
}

/// Edits, disables and default choices need no process ceiling: it bounds
/// only the Tools a create writes.
async fn commit(
    access: &ConfigAccess,
    owner: &str,
    params: ConfigureAgentParams,
) -> Result<AgentReceipt, AgentOperationError> {
    crate::agent_operations::apply_agent(
        access,
        owner,
        &params,
        &SelfConfigProcessCeiling::default(),
    )
    .await
}

#[cfg(test)]
mod root_grant_tests {
    use super::*;
    use gents_documents::test_support::SignedHome;
    use gents_protocol::operations::agent::AgentCreateOperation;
    use gents_protocol::operations::StringUpdate;
    use gents_store::node_extension::Extensions;

    #[nuclei::test]
    async fn create_with_published_root_grants_reader_in_same_operation_and_refuses_unpublished() {
        let home = SignedHome::start("agent-create-root-grant", Extensions::none()).await;
        let node_did = home.node_did().to_owned();
        let seed = home
            .create_agent("Seed", &gents_inference::resolved::ProviderProfilePolicy)
            .await;
        let profile_id = format!("{}:inference", seed.agent_did);

        let root_dir = tempfile::tempdir().expect("workspace root dir");
        let root_path =
            crate::workspace::root_resolution::resolve_configured_tool_root(root_dir.path())
                .expect("canonical root")
                .to_string_lossy()
                .into_owned();
        crate::surface_root::root_publication::set_workspace_root(
            &home.user_access,
            &node_did,
            &root_path,
            Some("Test workspace"),
            true,
        )
        .await
        .expect("publish workspace root");

        let binding = home.provision_agent().await;
        let receipt = create(
            &home.user_access,
            &node_did,
            binding.clone(),
            &AgentCreateInput {
                operation: AgentCreateOperation::Create,
                clone_from: None,
                context_id: None,
                display_name: "Writer".to_owned(),
                description: StringUpdate::Omitted,
                system_prompt: StringUpdate::Set("Write files under the workspace.".to_owned()),
                profile_id: profile_id.clone(),
                preset: Some("write".to_owned()),
                root: StringUpdate::Set(root_path.clone()),
                make_default: false,
            },
            &SelfConfigProcessCeiling::default(),
        )
        .await
        .expect("user agent create with published root succeeds");

        assert!(
            receipt.host_root_access.is_none(),
            "user create must not leave agent waiting for a manual grant: {receipt:?}"
        );
        assert_eq!(receipt.granted_workspace_roots, vec![root_path.clone()]);

        // Prove via native ACP that the new agent can read the published root immediately.
        let agent_access = home.agent_access(&binding);
        let visible_roots =
            crate::surface_root::root_publication::list_workspace_roots(&agent_access)
                .await
                .expect("agent lists readable workspace roots");
        assert!(
            visible_roots.iter().any(|root| root.root_path == root_path),
            "created agent must hold ACP reader on {root_path:?}: {visible_roots:?}"
        );

        let outside_dir = tempfile::tempdir().expect("outside dir");
        let outside_path =
            crate::workspace::root_resolution::resolve_configured_tool_root(outside_dir.path())
                .expect("canonical outside root")
                .to_string_lossy()
                .into_owned();
        let refused_binding = home.provision_agent().await;
        let refused_did = refused_binding.agent_did.clone();
        let policy_err = create(
            &home.user_access,
            &node_did,
            refused_binding.clone(),
            &AgentCreateInput {
                operation: AgentCreateOperation::Create,
                clone_from: None,
                context_id: None,
                display_name: "Refused".to_owned(),
                description: StringUpdate::Omitted,
                system_prompt: StringUpdate::Set("Should not be created.".to_owned()),
                profile_id: profile_id.clone(),
                preset: Some("write".to_owned()),
                root: StringUpdate::Set(outside_path.clone()),
                make_default: false,
            },
            &SelfConfigProcessCeiling::default(),
        )
        .await
        .expect_err("outside root must be refused by workspace root policy");
        assert!(
            policy_err
                .to_string()
                .contains("not admitted by published WorkspaceRoot policy"),
            "unexpected outside-root error: {policy_err}"
        );

        let ungranted_tools = serde_json::json!({
            "node_did": node_did,
            "tools_id": "ungranted-context-tools",
            "host": {
                "root": outside_path,
                "files": { "mode": "ReadOnly" }
            }
        });
        let ungranted_context = serde_json::json!({
            "node_did": node_did,
            "context_id": "ungranted-context",
            "system_prompt": "Bound to an unpublished root.",
            "tools_id": "ungranted-context-tools"
        });
        let seed_plan = gents_documents::DesiredStateApplyPlan::new(vec![
            gents_documents::DesiredStateApplyDocument {
                collection: gents_store::collection::Collection::Tools,
                add: ungranted_tools.clone(),
                update: ungranted_tools,
            },
            gents_documents::DesiredStateApplyDocument {
                collection: gents_store::collection::Collection::AgentContext,
                add: ungranted_context.clone(),
                update: ungranted_context,
            },
        ])
        .expect("seed plan");
        home.user_access
            .transact_signed_conflict_rebuild("test.seed_unpublished_context", |txn| {
                let seed_plan = &seed_plan;
                Box::pin(async move {
                    gents_documents::apply_desired_state_plan(
                        txn,
                        seed_plan,
                        &gents_inference::resolved::ProviderProfilePolicy,
                    )
                    .await
                    .map(|_| ())
                })
            })
            .await
            .expect("seed unpublished context");

        let err = create(
            &home.user_access,
            &node_did,
            refused_binding,
            &AgentCreateInput {
                operation: AgentCreateOperation::Create,
                clone_from: None,
                context_id: Some("ungranted-context".to_owned()),
                display_name: "RefusedContext".to_owned(),
                description: StringUpdate::Omitted,
                system_prompt: StringUpdate::Omitted,
                profile_id,
                preset: None,
                root: StringUpdate::Omitted,
                make_default: false,
            },
            &SelfConfigProcessCeiling::default(),
        )
        .await
        .expect_err("unpublished context root must be refused with WorkspaceRootGrantRefused");
        assert!(
            matches!(err, AgentOperationError::WorkspaceRootGrantRefused { .. }),
            "expected WorkspaceRootGrantRefused, got: {err:?}"
        );
        assert!(
            err.to_string().contains("workspace-root set --path"),
            "refusal should name `workspace-root set --path`: {err}"
        );
        let stored_agents = home
            .user_access
            .read_view(&gents_documents::views::agents::AgentList::new(&node_did))
            .await
            .expect("list agents");
        assert!(
            stored_agents
                .iter()
                .all(|row| row.agent.agent_did != refused_did),
            "refused agent create must never leave an Agent behind"
        );
    }
}
