use crate::config_client::{ConfigClientError, GraphqlEndpoint, RuntimeRouteError};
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
    #[error("runtime rejected the request ({status}): {message}")]
    Rejected {
        status: net::http::StatusCode,
        message: String,
    },
    #[error("runtime response exceeds limit")]
    ResponseTooLarge,
    #[error("invalid runtime response")]
    InvalidResponse(#[source] serde_json::Error),
}

impl From<RuntimeRouteError> for RemoteAgentProvisionError {
    fn from(error: RuntimeRouteError) -> Self {
        match error {
            RuntimeRouteError::InvalidEndpoint(error) => Self::InvalidEndpoint(error),
            RuntimeRouteError::UnsafeEndpoint => Self::UnsafeEndpoint,
            RuntimeRouteError::MissingGraphqlPath => Self::MissingGraphqlPath,
            RuntimeRouteError::Authorization(error) => Self::Authorization(error),
            RuntimeRouteError::Request(error) => Self::Request(error),
            RuntimeRouteError::Rejected { status, message } => Self::Rejected { status, message },
            RuntimeRouteError::ResponseTooLarge => Self::ResponseTooLarge,
            RuntimeRouteError::InvalidResponse(error) => Self::InvalidResponse(error),
        }
    }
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
    post_runtime(
        endpoint,
        PEER_REGISTRY_REGISTER_PATH,
        registration,
        64 * 1024,
    )
    .await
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
    crate::config_client::post_runtime_json(endpoint, route, body, limit)
        .await
        .map_err(Into::into)
}
