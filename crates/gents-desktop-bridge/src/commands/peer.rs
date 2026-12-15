use super::util::require_trimmed;
use crate::client_runtime::ClientRuntime;
use crate::types::ClientAccessRequestView;
use crate::types::RuntimeAccessConnectRequest;
use gents_store::client_error::BridgeError;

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
    let connection = gents_observe::client_runtime::runtime_connection_at(&address).await?;
    core.request_runtime_access(connection)
        .await
        .map(Into::into)
        .map_err(|error| BridgeError::untyped(format!("{error:#}")))
}
