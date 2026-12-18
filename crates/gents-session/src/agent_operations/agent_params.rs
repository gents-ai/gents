use anyhow::Result;
use gents_protocol::operations::StringUpdate;

use super::agent;
use super::agent_management::AgentApplyError;
use super::ConfigureAgentParams;
use crate::session::output_render::Ordered;
use agent::admit;
use gents_documents::Agent;
use gents_protocol::operations::agent::{
    AgentCreateInput, AgentCreateOperation, AgentOperationError, AgentOperationKind, AgentReceipt,
};
use gents_protocol::operations::NextCall;

/// The receipt as the model reads it: fields in declaration order, each
/// value compact.
pub fn receipt_text(receipt: &AgentReceipt<Agent>) -> Result<String> {
    Ordered::from_serialize(receipt)?.pretty()
}

/// The operation the parameters request: `operation` on a preview, else the
/// action.
pub fn requested_operation(args: &ConfigureAgentParams) -> &str {
    args.operation.as_deref().unwrap_or(&args.action)
}

/// The call that corrects a failure of the requested operation.
pub fn recovery_for(args: &ConfigureAgentParams, error: &AgentOperationError) -> NextCall {
    match AgentCreateOperation::for_verb(requested_operation(args)) {
        Some(operation) => error.recovery(operation),
        None => error.edit_recovery(),
    }
}

pub fn create_params(input: &AgentCreateInput, preview: bool) -> ConfigureAgentParams {
    let operation = input.operation.kind().as_str();
    ConfigureAgentParams {
        action: if preview { "preview" } else { operation }.to_owned(),
        operation: preview.then(|| operation.to_owned()),
        display_name: StringUpdate::Set(input.display_name.clone()),
        description: input.description.clone(),
        system_prompt: input.system_prompt.clone(),
        clone_from: input.clone_from.clone(),
        context_id: input
            .context_id
            .clone()
            .map(StringUpdate::Set)
            .unwrap_or_default(),
        root: input.root.clone(),
        preset: input
            .preset
            .clone()
            .map(StringUpdate::Set)
            .unwrap_or_default(),
        profile_id: StringUpdate::Set(input.profile_id.clone()),
        make_default: input.make_default,
        ..Default::default()
    }
}

/// `operations::agent::put`: a whole Agent document becomes the edit of its
/// changed writable fields when the Agent exists, else a create that selects
/// the document's Context and profile.
pub(crate) fn put_params(
    args: &ConfigureAgentParams,
    agent: &Agent,
    refs: &gents_documents::ConfigReferences,
) -> Result<ConfigureAgentParams, AgentApplyError> {
    let find = |collection: gents_store::collection::Collection, id: &str| {
        refs.documents()
            .find(|((c, key), _)| *c == collection && key == id)
            .map(|(_, value)| value.clone())
    };
    let update = |before: Option<&str>, after: Option<&str>| match (before, after) {
        (before, after) if before == after => StringUpdate::Omitted,
        (_, Some(after)) => StringUpdate::Set(after.to_owned()),
        (_, None) => StringUpdate::Clear,
    };
    let mut params = ConfigureAgentParams {
        make_default: args.make_default,
        identity_binding: args.identity_binding.clone(),
        ..Default::default()
    };
    match find(gents_store::collection::Collection::Agent, &agent.agent_did) {
        Some(stored) => {
            let stored: Agent =
                serde_json::from_value(gents_documents::strip_tenant_metadata(&stored))?;
            params.action = AgentOperationKind::Edit.as_str().to_owned();
            params.agent_did = Some(agent.agent_did.clone());
            params.display_name = update(
                stored.display_name.as_deref(),
                agent.display_name.as_deref(),
            );
            params.description =
                update(stored.description.as_deref(), agent.description.as_deref());
            params.context_id = update(stored.context_id.as_deref(), agent.context_id.as_deref());
            params.profile_id = update(
                Some(&stored.inference_profile_id),
                Some(&agent.inference_profile_id),
            );
            params.enabled = (stored.enabled != agent.enabled).then_some(agent.enabled);
            params.tags = (stored.tags != agent.tags).then(|| agent.tags.clone());
            params.request_workers =
                (stored.request_workers != agent.request_workers).then_some(agent.request_workers);
            params.wait_cap = (stored.wait_cap != agent.wait_cap).then_some(agent.wait_cap);
        }
        None => {
            let binding = args
                .identity_binding
                .as_ref()
                .ok_or(AgentOperationError::IdentityBindingRequired)?;
            if binding.agent_did != agent.agent_did {
                return Err(AgentOperationError::IdentityBindingMismatch {
                    binding: binding.agent_did.clone(),
                    agent: agent.agent_did.clone(),
                }
                .into());
            }
            admit(agent.enabled, AgentOperationError::NewAgentDisabled)?;
            params.action = AgentOperationKind::Create.as_str().to_owned();
            params.display_name = agent
                .display_name
                .clone()
                .map(StringUpdate::Set)
                .unwrap_or_default();
            params.description = agent
                .description
                .clone()
                .map(StringUpdate::Set)
                .unwrap_or_default();
            params.profile_id = StringUpdate::Set(agent.inference_profile_id.clone());
            params.tags = Some(agent.tags.clone()).filter(|tags| !tags.is_empty());
            params.request_workers = agent.request_workers.map(Some);
            params.wait_cap = agent.wait_cap.map(Some);
            if let Some(context_id) = &agent.context_id {
                params.context_id = StringUpdate::Set(context_id.clone());
            }
        }
    }
    Ok(params)
}
