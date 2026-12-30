use anyhow::{Context, Result};
#[cfg(any(test, feature = "test-fixtures"))]
pub mod editor;
#[cfg(not(any(test, feature = "test-fixtures")))]
mod editor;
pub use editor::*;
use gents_documents::apply_desired_state_plan;
use gents_documents::Node;
use gents_documents::{DesiredStateApplyDocument, DesiredStateApplyPlan};
use gents_inference::operations;
use gents_protocol::operations::inference::{DocumentWrite, InferenceDocument, WriteMode};
use gents_store::collection::Collection;
use gents_store::config_client::ConfigAccess;

pub async fn upsert_node_on(access: &ConfigAccess, document: &Node) -> Result<()> {
    let value = serde_json::to_value(document)?;
    let plan = DesiredStateApplyPlan::new(vec![DesiredStateApplyDocument {
        collection: Collection::Node,
        add: value.clone(),
        update: value,
    }])?;
    super::apply_plan(access, "desktop.node.save", plan).await
}

/// Choosing the default enables it in the same operation (Lean
/// `SelfConfig.chooseDefault`), admitted from the acting User's grants.
pub async fn set_default_agent_on(
    access: &ConfigAccess,
    node_did: &str,
    agent_did: &str,
) -> Result<()> {
    gents_session::operations::agent::choose_default(access, node_did, agent_did, true)
        .await
        .map(|_| ())
        .map_err(agent_failure)
}

#[cfg(any(test, feature = "test-fixtures"))]
pub async fn apply_config_components(
    access: &ConfigAccess,
    document: &gents_documents::NodeExportConfig,
) -> Result<()> {
    let (owner, plan) = config_components_plan(document)?;
    let _enrollment_gate = if plan.may_change_agent_reach() {
        Some(gents_store::identity::lock_client_access_gate_for_access(access).await)
    } else {
        None
    };
    access
        .transact_write("desktop.config.components", |txn| {
            let plan = &plan;
            let owner = &owner;
            Box::pin(async move {
                apply_config_components_in_txn(txn, owner, plan)
                    .await
                    .map(|_| ())
            })
        })
        .await
}

/// Applies components that include no Agent: a new Agent's grants need
/// `apply_config_components_with_publication_on` and its observer.
pub async fn apply_config_components_on(
    access: &ConfigAccess,
    document: &gents_documents::NodeExportConfig,
) -> Result<()> {
    let (owner, plan) = config_components_plan(document)?;
    anyhow::ensure!(
        plan.documents()
            .iter()
            .all(|entry| entry.collection != Collection::Agent),
        "an Agent is applied with its publication observer, not as a plain component"
    );
    let _enrollment_gate = if plan.may_change_agent_reach() {
        Some(gents_store::identity::lock_client_access_gate_for_access(access).await)
    } else {
        None
    };
    access
        .transact_write("desktop.config.components", |txn| {
            let plan = &plan;
            let owner = &owner;
            Box::pin(async move {
                apply_config_components_in_txn(txn, owner, plan)
                    .await
                    .map(|_| ())
            })
        })
        .await
}

pub async fn apply_config_components_with_publication_on(
    access: &ConfigAccess,
    document: &gents_documents::NodeExportConfig,
    observer: std::sync::Arc<dyn gents_store::config_client::AgentPublicationObserver>,
) -> Result<Vec<String>> {
    let (owner, plan) = config_components_plan(document)?;
    let _enrollment_gate = if plan.may_change_agent_reach() {
        Some(gents_store::identity::lock_client_access_gate_for_access(access).await)
    } else {
        None
    };
    access
        .transact_write_with_agent_publication("desktop.config.components", observer, |txn| {
            let plan = &plan;
            let owner = &owner;
            Box::pin(async move { apply_config_components_in_txn(txn, owner, plan).await })
        })
        .await
}

async fn apply_config_components_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    owner: &str,
    plan: &DesiredStateApplyPlan,
) -> Result<Vec<String>> {
    gents_documents::read_desired_state_record_in_txn(txn, Collection::Node, owner, owner)
        .await?
        .context("component apply requires an existing node")?;
    let mut plan = plan.clone();
    let warnings = operations::admit_plan_in_txn(txn, &mut plan)
        .await
        .map_err(|failure| {
            let document = failure.document();
            super::inference::operation_failure(failure.into_failure(), document, "update")
        })?;
    apply_desired_state_plan(
        txn,
        &plan,
        &gents_inference::resolved::ProviderProfilePolicy,
    )
    .await?;
    Ok(warnings)
}

fn config_components_plan(
    document: &gents_documents::NodeExportConfig,
) -> Result<(String, DesiredStateApplyPlan)> {
    let owner = document.node.node_did.clone();
    let scope: Node = serde_json::from_value(serde_json::json!({"node_did":owner}))?;
    anyhow::ensure!(
        serde_json::to_value(&document.node)? == serde_json::to_value(&scope)?,
        "component apply requires scope-only node; use node save for node settings"
    );
    let plan = DesiredStateApplyPlan::from_node_export_config(document)?;
    anyhow::ensure!(
        plan.documents().iter().all(|entry| entry
            .add
            .get("node_did")
            .and_then(serde_json::Value::as_str)
            == Some(owner.as_str())),
        "component owner does not match the selected node"
    );
    let plan = DesiredStateApplyPlan::new(
        plan.documents()
            .iter()
            .filter(|entry| entry.collection != Collection::Node)
            .cloned()
            .collect(),
    )?;
    Ok((owner, plan))
}

/// Patch existing scoped components atomically; omitted fields (including
/// hidden credentials) are retained. Never creates or removes documents.
/// Agent targets are edits admitted by the operations layer in the same
/// transaction as the other targets.
pub async fn patch_config_components_on(
    access: &ConfigAccess,
    node_did: &str,
    patches: &[(
        gents_documents::patch::SelfConfigTarget,
        String,
        gents_documents::patch::SelfConfigPatch,
    )],
) -> Result<()> {
    let admission = observe_agent_patches(access, node_did, patches).await?;
    let result = {
        let _enrollment_gate = if patches.iter().any(|(target, _, _)| {
            matches!(
                target,
                gents_documents::patch::SelfConfigTarget::Agent
                    | gents_documents::patch::SelfConfigTarget::AgentContext
                    | gents_documents::patch::SelfConfigTarget::Tools
                    | gents_documents::patch::SelfConfigTarget::AgentTarget
            )
        }) {
            Some(gents_store::identity::lock_client_access_gate_for_access(access).await)
        } else {
            None
        };
        access
            .transact_write("desktop.config.components.patch", |txn| {
                let admission = admission.as_ref();
                Box::pin(async move {
                    patch_config_components_in_txn(txn, node_did, admission, patches).await
                })
            })
            .await
    };
    match result {
        Ok(()) => Ok(()),
        Err(error) => {
            if super::owner_tools::projection_denied(&error) {
                match super::owner_tools::patch_candidates(access, node_did, patches).await {
                    Ok(candidates) => {
                        if let Some(refusal) = super::owner_tools::refusal_for_error(
                            access,
                            node_did,
                            &candidates,
                            &error,
                            None,
                        )
                        .await
                        {
                            return Err(super::owner_tools::failure(refusal, error));
                        }
                    }
                    Err(read_error) => tracing::warn!(
                        node_did,
                        error = %gents_protocol::error_chain::ErrorChain(read_error.as_ref()),
                        "could not resolve affected Agents for a source-projection refusal"
                    ),
                }
            }
            Err(error)
        }
    }
}

/// The operations layer's observation of the actor's grants on every Agent
/// the patches name, taken before the transaction opens; `None` when no Agent
/// is patched.
pub(crate) async fn observe_agent_patches(
    access: &ConfigAccess,
    node_did: &str,
    patches: &[(
        gents_documents::patch::SelfConfigTarget,
        String,
        gents_documents::patch::SelfConfigPatch,
    )],
) -> Result<Option<gents_session::agent_operations::ObservedAdmission>> {
    let agents: Vec<String> = patches
        .iter()
        .filter(|(target, _, _)| *target == gents_documents::patch::SelfConfigTarget::Agent)
        .map(|(_, id, _)| id.clone())
        .collect();
    if agents.is_empty() {
        return Ok(None);
    }
    // The plan's caller runs against its own home, which the reader-grant
    // step names when it reports one.
    gents_session::operations::agent::observe(access, node_did, &agents, None)
        .await
        .map(Some)
        .map_err(agent_failure)
}

pub(crate) fn agent_failure(
    error: gents_protocol::operations::agent::AgentOperationError,
) -> anyhow::Error {
    let next = error.edit_recovery();
    gents_store::client_error::agent_operation_failure(error, next)
}

/// The Agent edit a generic patch of the Agent target stands for. A field the
/// edit does not carry is refused as the operation refuses it.
pub(crate) fn agent_edit_from_patch(
    patch: &gents_documents::patch::SelfConfigPatch,
) -> Result<gents_protocol::operations::agent::AgentEdit> {
    use gents_protocol::operations::agent::AgentOperationError;
    use gents_protocol::operations::StringUpdate;
    let text = |field: &str, value: &Option<serde_json::Value>| -> Result<StringUpdate> {
        match value {
            None | Some(serde_json::Value::Null) => Ok(StringUpdate::Clear),
            Some(serde_json::Value::String(value)) => Ok(StringUpdate::Set(value.clone())),
            Some(_) => anyhow::bail!("{field} must be text"),
        }
    };
    let mut edit = gents_protocol::operations::agent::AgentEdit::default();
    for (field, value) in patch {
        match field.as_str() {
            "display_name" => edit.display_name = text(field, value)?,
            "description" => edit.description = text(field, value)?,
            "system_prompt" => edit.system_prompt = text(field, value)?,
            "inference_profile_id" => edit.inference_profile_id = text(field, value)?,
            "context_id" => edit.context_id = text(field, value)?,
            "enabled" => {
                edit.enabled = Some(
                    value
                        .as_ref()
                        .and_then(serde_json::Value::as_bool)
                        .context("enabled must be true or false")?,
                )
            }
            "tags" => {
                edit.tags = Some(match value {
                    None | Some(serde_json::Value::Null) => Vec::new(),
                    Some(value) => serde_json::from_value(value.clone())
                        .context("tags must be a list of text")?,
                })
            }
            "request_workers" => {
                edit.request_workers = Some(match value {
                    None | Some(serde_json::Value::Null) => None,
                    Some(value) => Some(
                        value
                            .as_i64()
                            .context("request_workers must be a whole number")?,
                    ),
                })
            }
            "wait_cap" => {
                edit.wait_cap = Some(match value {
                    None | Some(serde_json::Value::Null) => None,
                    Some(value) => Some(value.as_i64().context("wait_cap must be a whole number")?),
                })
            }
            other => {
                return Err(agent_failure(AgentOperationError::UnsupportedEditField(
                    other.to_owned(),
                )))
            }
        }
    }
    Ok(edit)
}

pub(crate) async fn patch_config_components_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    node_did: &str,
    admission: Option<&gents_session::agent_operations::ObservedAdmission>,
    patches: &[(
        gents_documents::patch::SelfConfigTarget,
        String,
        gents_documents::patch::SelfConfigPatch,
    )],
) -> Result<()> {
    use gents_documents::patch::SelfConfigTarget;
    use gents_documents::{
        patch::{apply_patch, ensure_admissible},
        read_desired_state_record_in_txn,
    };
    anyhow::ensure!(
        !node_did.trim().is_empty(),
        "component patch requires an owner"
    );
    let mut identities = rapidhash::RapidHashSet::default();
    for (target, id, patch) in patches {
        anyhow::ensure!(
            !id.trim().is_empty(),
            "component patch requires a document ID"
        );
        anyhow::ensure!(
            identities.insert((*target, id)),
            "duplicate component patch identity"
        );
        if *target != SelfConfigTarget::Agent {
            ensure_admissible(*target, patch)?;
        }
    }
    read_desired_state_record_in_txn(txn, Collection::Node, node_did, node_did)
        .await?
        .context("component patch requires an existing node")?;
    let mut documents = Vec::with_capacity(patches.len());
    let mut edits = Vec::new();
    for (target, id, patch) in patches {
        if *target == SelfConfigTarget::Agent {
            edits.push((id, agent_edit_from_patch(patch)?));
            continue;
        }
        let document = match target {
            SelfConfigTarget::InferenceBackend => Some(InferenceDocument::Backend),
            SelfConfigTarget::InferenceProfile => Some(InferenceDocument::Profile),
            _ => None,
        };
        if let Some(document) = document {
            let write = DocumentWrite {
                document,
                id: id.clone(),
                mode: WriteMode::Update,
                patch: patch.clone(),
            };
            operations::write_in_txn(txn, node_did, &write)
                .await
                .map_err(|failure| {
                    super::inference::operation_failure(failure, document, "update")
                })?;
            continue;
        }
        let (_, retained) =
            read_desired_state_record_in_txn(txn, target.collection(), node_did, id)
                .await?
                .with_context(|| {
                    format!(
                        "component patch requires existing {} {}",
                        target.collection_name(),
                        id
                    )
                })?;
        let retained = retained
            .as_object()
            .context("canonical config document must be an object")?;
        let value = serde_json::Value::Object(apply_patch(*target, retained, patch));
        documents.push(DesiredStateApplyDocument {
            collection: target.collection(),
            add: value.clone(),
            update: value,
        });
    }
    let plan = DesiredStateApplyPlan::new(documents)?;
    apply_desired_state_plan(
        txn,
        &plan,
        &gents_inference::resolved::ProviderProfilePolicy,
    )
    .await?;
    for (id, edit) in &edits {
        let admission = admission.context("an Agent patch requires its observed admission")?;
        gents_session::operations::agent::edit_in_txn(txn, node_did, admission, id, edit)
            .await
            .map_err(agent_failure)?;
    }
    Ok(())
}
