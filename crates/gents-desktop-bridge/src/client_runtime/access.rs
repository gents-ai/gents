use anyhow::{Context, Result};
use gents_observe::client_projection::observe::RuntimeConnectionStatus;
use gents_protocol::{
    client_access::{
        ClientAccessDecision, ClientAccessReceipt, ClientAccessState, DecideClientAccess,
    },
    runtime_connection::RuntimeConnection,
};
use gents_store::client_journal::runtime_access::{self, AccessStatus};

use super::ClientRuntime;

/// How often a node is asked again about a request whose recheck stays due.
pub(super) const ACCESS_RECHECK: std::time::Duration = std::time::Duration::from_secs(5);

/// `ClientRuntimeAccess.recheckDue`: whether the client asks the node about its
/// retained request again, given its saved answer and the settled connection.
pub(super) fn recheck_due(
    has_request: bool,
    saved: Option<ClientAccessState>,
    status: Option<RuntimeConnectionStatus>,
) -> bool {
    has_request
        && matches!(
            (status, saved),
            (
                Some(RuntimeConnectionStatus::Connected),
                None | Some(ClientAccessState::Pending)
            ) | (
                Some(RuntimeConnectionStatus::Refused),
                None | Some(ClientAccessState::Pending | ClientAccessState::Approved)
            )
        )
}

impl ClientRuntime {
    pub async fn refresh_local_runtime(
        &self,
        home: &std::path::Path,
        label: &str,
    ) -> Result<RuntimeConnection> {
        let discovery = gents::client_runtime::discover_standard_runtime(home).await?;
        let mut connection = RuntimeConnection {
            node_did: discovery.node_did,
            label: label.to_owned(),
            graphql: discovery.graphql,
            local_node_home: Some(home.to_string_lossy().into_owned()),
            access_request: None,
            access_state: None,
        };
        if let Some(retained) = self
            .directory
            .records()
            .into_iter()
            .find(|retained| retained.node_did == connection.node_did)
        {
            connection.access_request = retained.access_request;
            connection.access_state = retained.access_state;
        }
        self.connect_runtime(connection.clone()).await?;
        Ok(connection)
    }

    pub async fn connect_runtime(&self, connection: RuntimeConnection) -> Result<()> {
        anyhow::ensure!(
            connection.validate(),
            "runtime connection has an invalid binding"
        );
        anyhow::ensure!(
            connection
                .access_request
                .as_ref()
                .is_none_or(|request| request.client_did == self.node_identity.did()),
            "runtime access request belongs to another client"
        );
        self.runtime_endpoints
            .endpoint(&connection.node_did, &connection.graphql)?;
        self.directory.upsert(connection).await?;
        Ok(())
    }

    pub async fn request_runtime_access(
        &self,
        connection: RuntimeConnection,
    ) -> Result<ClientAccessReceipt> {
        let _access = self.access_requests.lock().await;
        self.request_runtime_access_locked(connection).await
    }

    async fn request_runtime_access_locked(
        &self,
        connection: RuntimeConnection,
    ) -> Result<ClientAccessReceipt> {
        let endpoint = self
            .runtime_endpoints
            .endpoint(&connection.node_did, &connection.graphql)?;
        let node_did = connection.node_did.clone();
        let receipt =
            runtime_access::request_access(&self.directory, &endpoint, connection).await?;
        self.request_runtime_reconnect(Some(&node_did)).await;
        Ok(receipt)
    }

    pub async fn runtime_access_status(&self, node_did: &str) -> Result<ClientAccessReceipt> {
        let _access = self.access_requests.lock().await;
        let connection = runtime_access::saved(&self.directory, node_did)?;
        let endpoint = self
            .runtime_endpoints
            .endpoint(node_did, &connection.graphql)?;
        match runtime_access::access_status(&self.directory, &endpoint, connection).await? {
            AccessStatus::Answered { receipt, changed } => {
                if changed {
                    self.stores.ensure(node_did).request_resync();
                    // A refused source is not armed, so a resync alone waits for its
                    // reconnect backoff; an approval reconnects it now.
                    if receipt.state == ClientAccessState::Approved
                        && self.stores.runtime_connection(node_did)
                            != Some(RuntimeConnectionStatus::Connected)
                    {
                        self.request_runtime_reconnect(Some(node_did)).await;
                    }
                }
                Ok(receipt)
            }
            AccessStatus::RequestedAgain(receipt) => {
                self.request_runtime_reconnect(Some(node_did)).await;
                Ok(receipt)
            }
        }
    }

    pub async fn list_runtime_access_requests(
        &self,
        node_did: &str,
    ) -> Result<Vec<ClientAccessReceipt>> {
        Ok(gents_store::identity::client_access::list_requests(
            &self.operator_access(node_did)?,
            node_did,
        )
        .await?)
    }

    pub async fn decide_runtime_access(
        &self,
        node_did: &str,
        request_id: &str,
        decision: ClientAccessDecision,
    ) -> Result<ClientAccessReceipt> {
        let endpoint = self
            .operator_graphql(node_did)
            .context("runtime connection is not configured")?;
        let receipt = endpoint
            .decide_runtime_access(&DecideClientAccess {
                node_did: node_did.to_owned(),
                request_id: request_id.to_owned(),
                decision,
            })
            .await?;
        self.stores.ensure(node_did).request_resync();
        self.request_runtime_reconnect(Some(node_did)).await;
        Ok(receipt)
    }

    pub async fn rename_runtime(&self, node_did: &str, label: &str) -> Result<()> {
        let _access = self.access_requests.lock().await;
        runtime_access::rename(&self.directory, node_did, label).await
    }

    pub async fn forget_runtime(&self, node_did: &str) -> Result<bool> {
        let _access = self.access_requests.lock().await;
        Ok(self.directory.remove(node_did).await?)
    }
}

#[cfg(test)]
mod conformance;
#[cfg(test)]
mod native;
