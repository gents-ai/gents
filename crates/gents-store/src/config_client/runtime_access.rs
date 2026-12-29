use chrono::Utc;
use gents_protocol::client_access::{
    ClientAccessReceipt, ClientAccessRequest, DecideClientAccess, DECIDE_PATH, REQUEST_PATH,
};
use gents_protocol::runtime_invite::{CreateRuntimeInvite, RuntimeInviteView, RUNTIME_INVITE_PATH};

use super::{ConfigClientError, GraphqlEndpoint};

#[derive(Debug, thiserror::Error)]
pub enum RuntimeAccessError {
    #[error(fmt = gents_protocol::error_chain::held)]
    Configuration(#[from] ConfigClientError),
    #[error("the selected runtime refused this client access operation")]
    Refused,
    #[error(
        "the client access request expired before the runtime retained it; request access again"
    )]
    ExpiredUnretained,
    #[error("the client access request expired before it was approved")]
    Expired,
    #[error("the runtime returned HTTP {0} for the client access operation")]
    Status(net::http::StatusCode),
    #[error("sending the client access operation")]
    Http(#[from] net::Error),
    #[error("encoding the client access operation")]
    Json(#[from] serde_json::Error),
    #[error("the client access receipt does not match the signed request")]
    Binding,
}

impl GraphqlEndpoint {
    /// Backdate the signed five-minute window by DefraDB's clock-skew allowance so a
    /// client ahead of the runtime can request access without relaxing runtime admission.
    pub async fn prepare_runtime_access_request(
        &self,
        node_did: &str,
        request_id: String,
        label: String,
    ) -> Result<ClientAccessRequest, RuntimeAccessError> {
        self.prepare_runtime_access_request_at(node_did, request_id, label, Utc::now())
            .await
    }

    pub(crate) async fn prepare_runtime_access_request_at(
        &self,
        node_did: &str,
        request_id: String,
        label: String,
        client_now: chrono::DateTime<Utc>,
    ) -> Result<ClientAccessRequest, RuntimeAccessError> {
        let capability = self.held_client_signing_capability()?;
        let issued = client_now - acp::CLOCK_SKEW_ALLOWANCE;
        let mut request = ClientAccessRequest {
            request_id,
            node_did: node_did.to_owned(),
            client_did: capability.did().to_owned(),
            label,
            issued_at: issued.to_rfc3339(),
            expires_at: (issued + chrono::Duration::minutes(5)).to_rfc3339(),
            signature: Vec::new(),
        };
        request.signature = capability.sign(request.signing_payload()?).await?;
        Ok(request)
    }

    pub async fn request_runtime_access(
        &self,
        request: &ClientAccessRequest,
    ) -> Result<ClientAccessReceipt, RuntimeAccessError> {
        if self.held_client_signing_capability()?.did() != request.client_did {
            return Err(RuntimeAccessError::Binding);
        }
        let receipt = self.send_runtime_access(REQUEST_PATH, request).await?;
        if receipt.request_id != request.request_id
            || receipt.node_did != request.node_did
            || receipt.client_did != request.client_did
        {
            return Err(RuntimeAccessError::Binding);
        }
        Ok(receipt)
    }

    pub async fn decide_runtime_access(
        &self,
        decision: &DecideClientAccess,
    ) -> Result<ClientAccessReceipt, RuntimeAccessError> {
        let receipt = self.send_runtime_access(DECIDE_PATH, decision).await?;
        if receipt.request_id != decision.request_id || receipt.node_did != decision.node_did {
            return Err(RuntimeAccessError::Binding);
        }
        Ok(receipt)
    }

    pub async fn create_runtime_invite(
        &self,
        request: &CreateRuntimeInvite,
    ) -> Result<RuntimeInviteView, RuntimeAccessError> {
        self.send_runtime_json(RUNTIME_INVITE_PATH, request).await
    }

    async fn send_runtime_access(
        &self,
        path: &str,
        input: &impl serde::Serialize,
    ) -> Result<ClientAccessReceipt, RuntimeAccessError> {
        self.send_runtime_json(path, input).await
    }

    async fn send_runtime_json<B, R>(&self, path: &str, input: &B) -> Result<R, RuntimeAccessError>
    where
        B: serde::Serialize + ?Sized,
        R: serde::de::DeserializeOwned,
    {
        let base = self.url().strip_suffix("/api/v0/graphql").ok_or_else(|| {
            ConfigClientError::GraphqlApiBase {
                graphql: self.to_string(),
            }
        })?;
        let client = super::runtime_endpoints::discovery_client().await?;
        let url = format!("{base}{path}");
        let response = self
            .send_resolving(|endpoint| Ok(endpoint.authorize(client.post(&url))?.json(input)))
            .await??;
        match response.status() {
            net::http::StatusCode::UNAUTHORIZED | net::http::StatusCode::FORBIDDEN => {
                Err(RuntimeAccessError::Refused)
            }
            net::http::StatusCode::GONE if path == REQUEST_PATH => {
                Err(RuntimeAccessError::ExpiredUnretained)
            }
            net::http::StatusCode::GONE if path == DECIDE_PATH => Err(RuntimeAccessError::Expired),
            status if status.is_success() => Ok(response.json().await?),
            status => Err(RuntimeAccessError::Status(status)),
        }
    }
}
