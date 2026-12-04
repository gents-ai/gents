use anyhow::{Context, Result};
use gents_protocol::client_access::ClientAccessReceipt;
use gents_protocol::runtime_connection::RuntimeConnection;

use crate::client_journal::runtime_directory::RuntimeDirectory;
use crate::config_client::runtime_access::RuntimeAccessError;
use crate::config_client::GraphqlEndpoint;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccessStatus {
    /// The node answered the retained request; `changed` when that differs from the saved
    /// state, which now holds it.
    Answered {
        receipt: ClientAccessReceipt,
        changed: bool,
    },
    /// The retained request expired before the node kept it, so a new one was sent and saved.
    RequestedAgain(ClientAccessReceipt),
}

/// Signs a new request as `endpoint`'s client, saves it with `connection`, sends it, and saves
/// the node's answer.
pub async fn request_access(
    directory: &RuntimeDirectory,
    endpoint: &GraphqlEndpoint,
    mut connection: RuntimeConnection,
) -> Result<ClientAccessReceipt> {
    let request = endpoint
        .prepare_runtime_access_request(
            &connection.node_did,
            uuid::Uuid::new_v4().to_string(),
            connection.label.clone(),
        )
        .await?;
    connection.access_request = Some(request.clone());
    connection.access_state = None;
    directory.upsert(connection.clone()).await?;
    let receipt = endpoint.request_runtime_access(&request).await?;
    connection.access_state = Some(receipt.state);
    directory.upsert(connection).await?;
    Ok(receipt)
}

/// `node_did`'s saved connection; "runtime connection is not configured" when there is none.
pub fn saved(directory: &RuntimeDirectory, node_did: &str) -> Result<RuntimeConnection> {
    directory
        .records()
        .into_iter()
        .find(|connection| connection.node_did == node_did)
        .context("runtime connection is not configured")
}

/// Asks the node about `connection`'s retained request again; "this connection has no
/// retained access request" when it holds none.
pub async fn access_status(
    directory: &RuntimeDirectory,
    endpoint: &GraphqlEndpoint,
    mut connection: RuntimeConnection,
) -> Result<AccessStatus> {
    let request = connection
        .access_request
        .as_ref()
        .context("this connection has no retained access request")?;
    let receipt = match endpoint.request_runtime_access(request).await {
        Ok(receipt) => receipt,
        Err(RuntimeAccessError::ExpiredUnretained) => {
            return Ok(AccessStatus::RequestedAgain(
                request_access(directory, endpoint, connection).await?,
            ));
        }
        Err(error) => return Err(error.into()),
    };
    let changed = connection.access_state != Some(receipt.state);
    if changed {
        connection.access_state = Some(receipt.state);
        directory.upsert(connection).await?;
    }
    Ok(AccessStatus::Answered { receipt, changed })
}

/// Saves `label`, trimmed, as `node_did`'s label; "runtime label is required" when blank.
pub async fn rename(directory: &RuntimeDirectory, node_did: &str, label: &str) -> Result<()> {
    let mut connection = saved(directory, node_did)?;
    anyhow::ensure!(!label.trim().is_empty(), "runtime label is required");
    connection.label = label.trim().to_owned();
    directory.upsert(connection).await?;
    Ok(())
}
