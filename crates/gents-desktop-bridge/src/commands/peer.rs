use super::util::require_trimmed;
use crate::client_runtime::ClientRuntime;
use crate::types::ClientAccessRequestView;
use crate::types::RuntimeAccessConnectRequest;
use gents_store::client_error::BridgeError;

pub async fn create_runtime_invite(
    core: &ClientRuntime,
    node_did: String,
) -> Result<String, BridgeError> {
    let node_did = require_trimmed("node_did", node_did)
        .map_err(|error| BridgeError::untyped(error.to_string()))?;
    let endpoint = core
        .operator_graphql(&node_did)
        .ok_or_else(|| BridgeError::untyped("Connect this runtime before creating an invitation."))?;
    let label = core
        .runtime_connections()
        .into_iter()
        .find(|record| record.node_did == node_did)
        .map(|record| record.label)
        .filter(|label| !label.trim().is_empty())
        .unwrap_or_else(|| node_did.clone());
    let view = endpoint
        .create_runtime_invite(&gents_protocol::runtime_invite::CreateRuntimeInvite {
            node_did,
            label,
            valid_for_seconds: None,
        })
        .await
        .map_err(|error| BridgeError::untyped(format!("{error:#}")))?;
    Ok(view.link)
}

pub async fn forget_runtime(core: &ClientRuntime, node_did: String) -> anyhow::Result<bool> {
    core.forget_runtime(require_trimmed("node_did", node_did)?.as_str())
        .await
}

pub async fn rename_runtime(
    core: &ClientRuntime,
    node_did: String,
    label: String,
) -> anyhow::Result<()> {
    core.rename_runtime(
        &require_trimmed("node_did", node_did)?,
        &require_trimmed("label", label)?,
    )
    .await
}

pub async fn request_runtime_access(
    core: &ClientRuntime,
    request: RuntimeAccessConnectRequest,
) -> Result<ClientAccessRequestView, BridgeError> {
    let address = require_trimmed("server_address", request.server_address)
        .map_err(|error| BridgeError::untyped(error.to_string()))?;
    let connection = if gents_protocol::runtime_invite::is_runtime_invite_link(&address) {
        gents_observe::client_runtime::runtime_connection_from_invite(&address).await?
    } else {
        gents_observe::client_runtime::runtime_connection_at(&address).await?
    };
    core.request_runtime_access(connection)
        .await
        .map(Into::into)
        .map_err(|error| BridgeError::untyped(format!("{error:#}")))
}
