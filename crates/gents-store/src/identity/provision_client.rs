use crate::config_client::{ConfigClientError, GraphqlEndpoint};
use gents_protocol::agent_identity::{
    AgentAdmissionFacts, AgentAdmissionRequest, AgentIdentityBinding,
    ProvisionAgentIdentityRequest, AGENT_ADMISSION_PATH, AGENT_IDENTITY_PATH,
};
use gents_protocol::operations::p2p::{
    RegistryDeregistered, RegistryDeregistration, RegistryRegistered, RegistryRegistration,
    PEER_REGISTRY_DEREGISTER_PATH, PEER_REGISTRY_REGISTER_PATH,
};

#[derive(Debug, thiserror::Error)]
pub enum RemoteAgentProvisionError {
    #[error("runtime endpoint is invalid")]
    InvalidEndpoint(#[source] <url::Url as std::str::FromStr>::Err),
    #[error("runtime endpoint must be an HTTP URL without credentials")]
    UnsafeEndpoint,
    #[error("runtime endpoint has no GraphQL path")]
    MissingGraphqlPath,
    #[error("{0}")]
    Authorization(#[from] ConfigClientError),
    #[error("runtime request failed")]
    Request(#[from] net::Error),
    #[error("runtime returned HTTP {status}: {message}")]
    Status {
        status: net::http::StatusCode,
        message: String,
    },
    #[error("runtime response exceeds limit")]
    ResponseTooLarge,
    #[error("invalid runtime response")]
    InvalidResponse(#[source] serde_json::Error),
}

pub async fn provision(
    endpoint: &GraphqlEndpoint,
    node_did: &str,
) -> std::result::Result<AgentIdentityBinding, RemoteAgentProvisionError> {
    post_runtime(
        endpoint,
        AGENT_IDENTITY_PATH,
        &ProvisionAgentIdentityRequest {
            node_did: node_did.to_owned(),
        },
        4096,
    )
    .await
}

/// The runtime's observation of the native ACP grants the endpoint's own
/// authenticated principal holds for agent operations, with the Node's
/// current default Agent. The runtime answers only for the caller.
pub async fn observe_admission(
    endpoint: &GraphqlEndpoint,
    node_did: &str,
    agent_dids: &[String],
) -> std::result::Result<AgentAdmissionFacts, RemoteAgentProvisionError> {
    post_runtime(
        endpoint,
        AGENT_ADMISSION_PATH,
        &AgentAdmissionRequest {
            node_did: node_did.to_owned(),
            agent_dids: agent_dids.to_vec(),
        },
        64 * 1024,
    )
    .await
}

/// Register the served node's own `PeerRegistry` row via the runtime's
/// authenticated P2P registry endpoint.
pub async fn register_p2p_peer(
    endpoint: &GraphqlEndpoint,
    registration: &RegistryRegistration,
) -> std::result::Result<RegistryRegistered, RemoteAgentProvisionError> {
    post_runtime(endpoint, PEER_REGISTRY_REGISTER_PATH, registration, 64 * 1024).await
}

/// Deregister the served node's own `PeerRegistry` row via the runtime's
/// authenticated P2P registry endpoint.
pub async fn deregister_p2p_peer(
    endpoint: &GraphqlEndpoint,
    request: &RegistryDeregistration,
) -> std::result::Result<RegistryDeregistered, RemoteAgentProvisionError> {
    post_runtime(endpoint, PEER_REGISTRY_DEREGISTER_PATH, request, 64 * 1024).await
}

/// POST `body` to the runtime route `route` beside `endpoint`'s GraphQL path,
/// authorized as the endpoint authorizes its requests.
///
/// Uses `send_resolving`, which may re-send once if the runtime rejects a
/// stale delegation credential; callers must target idempotent routes.
pub(crate) async fn post_runtime<B, T>(
    endpoint: &GraphqlEndpoint,
    route: &str,
    body: &B,
    limit: usize,
) -> std::result::Result<T, RemoteAgentProvisionError>
where
    B: serde::Serialize,
    T: serde::de::DeserializeOwned,
{
    let mut url =
        url::Url::parse(endpoint.url()).map_err(RemoteAgentProvisionError::InvalidEndpoint)?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(RemoteAgentProvisionError::UnsafeEndpoint);
    }
    let base = url
        .path()
        .strip_suffix("/api/v0/graphql")
        .ok_or(RemoteAgentProvisionError::MissingGraphqlPath)?;
    let path = format!("{base}{route}");
    url.set_path(&path);
    let client = gents_protocol::graphql::store_http_client_builder()?
        .no_redirect()
        .build()?;
    let mut response = endpoint
        .send_resolving(|endpoint| endpoint.authorize(client.post(url.clone()).json(body)))
        .await??;
    let status = response.status();
    if !status.is_success() {
        let error_limit = limit.min(4096);
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            let remaining = error_limit.saturating_sub(bytes.len());
            if remaining == 0 {
                break;
            }
            bytes.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
        }
        let message = serde_json::from_slice::<serde_json::Value>(&bytes)
            .ok()
            .and_then(|value| {
                value
                    .get("error")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            })
            .filter(|text| !text.trim().is_empty())
            .unwrap_or_else(|| {
                let text = String::from_utf8_lossy(&bytes);
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    status.to_string()
                } else {
                    trimmed.to_owned()
                }
            });
        return Err(RemoteAgentProvisionError::Status { status, message });
    }
    if response
        .content_length()
        .is_some_and(|size| size > limit as u64)
    {
        return Err(RemoteAgentProvisionError::ResponseTooLarge);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if chunk.len() > limit - bytes.len() {
            return Err(RemoteAgentProvisionError::ResponseTooLarge);
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(RemoteAgentProvisionError::InvalidResponse)
}
