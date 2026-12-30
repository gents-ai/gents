use gents_protocol::operations::permission::{
    AgentPermission, AgentPermissionError, AgentPermissionInput, AgentPermissionReceipt,
    PermissionChange,
};
use gents_store::config_client::{
    AgentSelfConfigPermission, AgentSelfConfigPermissionError, ConfigAccess,
};

use crate::desired_state::{
    find_node_doc_id, grant_node_administration, revoke_node_administration,
};

fn passthrough(error: impl Into<anyhow::Error>) -> AgentPermissionError {
    AgentPermissionError::Passthrough(gents_protocol::error_chain::PassedThrough::new(
        error.into(),
    ))
}

/// Grants or revokes one named permission of an Agent as the caller. The
/// write is the relation behind the permission; DefraDB authorizes it.
pub async fn change_agent_permission(
    access: &ConfigAccess,
    input: &AgentPermissionInput,
) -> Result<AgentPermissionReceipt, AgentPermissionError> {
    let (node_did, agent_did) = (input.node_did.as_str(), input.agent_did.as_str());
    identity::Did::new(agent_did).map_err(|error| {
        AgentPermissionError::InvalidAgentDid(agent_did.to_owned(), Box::new(error))
    })?;
    match input.permission {
        AgentPermission::SelfConfig => {
            let permission = match input.change {
                PermissionChange::Grant => AgentSelfConfigPermission::Grant,
                PermissionChange::Revoke => AgentSelfConfigPermission::Revoke,
            };
            access
                .set_agent_self_config_permission(node_did, agent_did, permission)
                .await
                .map_err(|error| match error {
                    AgentSelfConfigPermissionError::AgentUnavailable => {
                        AgentPermissionError::AgentUnavailable(agent_did.to_owned())
                    }
                    error => passthrough(error),
                })?;
        }
        AgentPermission::NodeAdministration => {
            let change = input.change;
            let _enrollment_gate = match change {
                PermissionChange::Grant => {
                    gents_store::identity::lock_client_access_gate_for_access(access).await
                }
                PermissionChange::Revoke => None,
            };
            let known: anyhow::Result<bool> = access
                .transact_write("config.agent.node_administration", |txn| {
                    Box::pin(async move {
                        if find_node_doc_id(txn, node_did).await?.is_none() {
                            return Ok(false);
                        }
                        match change {
                            PermissionChange::Grant => {
                                grant_node_administration(txn, node_did, agent_did).await?
                            }
                            PermissionChange::Revoke => {
                                revoke_node_administration(txn, node_did, agent_did).await?
                            }
                        }
                        Ok(true)
                    })
                })
                .await;
            if !known.map_err(passthrough)? {
                return Err(AgentPermissionError::NodeUnavailable(node_did.to_owned()));
            }
        }
    }
    Ok(AgentPermissionReceipt {
        node_did: input.node_did.clone(),
        agent_did: input.agent_did.clone(),
        permission: input.permission,
        granted: input.change == PermissionChange::Grant,
    })
}
