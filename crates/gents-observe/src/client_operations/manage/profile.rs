use anyhow::{Context, Result};
use gents_documents::list_inference_profiles_for_tenant_in_txn;
use gents_documents::InferenceProfile;
use gents_documents::{read_desired_state_record_in_txn, read_desired_state_typed_scoped_in_txn};
use gents_inference::operations;
use gents_protocol::operations::inference::{InferenceDocument, WriteMode};
use gents_store::collection::Collection;
use gents_store::config_client::ConfigAccess;

/// Profiles can be shared by other agents and compaction. Selecting a model
/// replaces only this agent's binding, preserving those consumers. The
/// binding is an Agent edit admitted by the operations layer
/// (`edit_in_txn`) in the same transaction as the profile it may create.
pub async fn select_agent_model_on(
    access: &ConfigAccess,
    node_did: &str,
    agent_did: &str,
    backend_id: &str,
    model_name: &str,
    reasoning_effort: Option<gents_documents::inference_defaults::ReasoningEffort>,
    service_tier: Option<gents_inference::resolved::ServiceTier>,
) -> Result<InferenceProfile> {
    use gents_protocol::operations::agent::AgentEdit;
    use gents_protocol::operations::StringUpdate;
    use gents_session::operations::agent::{edit_in_txn, observe};

    use super::inference::{operation_failure, put_write};
    use super::principal::agent_failure;

    anyhow::ensure!(!model_name.trim().is_empty(), "Choose a model.");
    let admission = observe(access, node_did, &[agent_did.to_owned()], None)
        .await
        .map_err(agent_failure)?;
    access
        .transact_write("desktop.agent.model", |txn| {
            let admission = &admission;
            Box::pin(async move {
                let (_, agent) =
                    read_desired_state_record_in_txn(txn, Collection::Agent, node_did, agent_did)
                        .await?
                        .context("The selected agent no longer exists.")?;
                let agent_tenant = agent
                    .get("tenant_id")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or(gents_store::identity::DEFAULT_TENANT_ID);
                let profile_id = agent["inference_profile_id"]
                    .as_str()
                    .context("The selected agent has no inference profile.")?;
                let current: InferenceProfile = read_desired_state_typed_scoped_in_txn(
                    txn,
                    Collection::InferenceProfile,
                    node_did,
                    agent_tenant,
                    profile_id,
                )
                .await?
                .context("The agent's inference profile is unavailable.")?;
                let mut selected = current.clone();
                if current.backend_id != backend_id || current.model_name != model_name.trim() {
                    selected.replay_plaintext_reasoning = None;
                }
                selected.backend_id = backend_id.to_owned();
                selected.model_name = model_name.trim().to_owned();
                selected.reasoning_effort = reasoning_effort;
                selected.service_tier = service_tier;
                if selected == current {
                    return Ok(current);
                }
                let profiles =
                    list_inference_profiles_for_tenant_in_txn(txn, node_did, agent_tenant).await?;
                let reusable = profiles.into_iter().find(|candidate| {
                    let mut comparable = selected.clone();
                    comparable.profile_id = candidate.profile_id.clone();
                    comparable.display_name = candidate.display_name.clone();
                    comparable.description = candidate.description.clone();
                    comparable == *candidate
                });
                if let Some(existing) = reusable {
                    selected = existing;
                } else {
                    selected.profile_id = format!("model-{}", uuid::Uuid::new_v4());
                    selected.display_name = Some(selected.model_name.clone());
                    selected.description = None;
                    let (profile_node, write) = put_write(
                        InferenceDocument::Profile,
                        &serde_json::to_value(&selected)?,
                        WriteMode::Create,
                    )?;
                    operations::write_in_txn_for_tenant(
                        txn,
                        &profile_node,
                        &write,
                        (!agent_tenant.is_empty()).then_some(agent_tenant),
                    )
                    .await
                    .map_err(|failure| {
                        operation_failure(failure, InferenceDocument::Profile, "create")
                    })?;
                }
                let binding = AgentEdit {
                    inference_profile_id: StringUpdate::Set(selected.profile_id.clone()),
                    ..Default::default()
                };
                edit_in_txn(txn, node_did, admission, agent_did, &binding)
                    .await
                    .map_err(agent_failure)?;
                Ok(selected)
            })
        })
        .await
}

pub async fn upsert_inference_profile_on(
    access: &ConfigAccess,
    document: &InferenceProfile,
) -> Result<Vec<String>> {
    super::inference::put_document(
        access,
        InferenceDocument::Profile,
        &serde_json::to_value(document)?,
    )
    .await
}

pub async fn delete_inference_profile_on(
    access: &ConfigAccess,
    node_did: &str,
    id: &str,
) -> Result<usize> {
    super::inference::remove_document(access, InferenceDocument::Profile, node_did, id).await
}
