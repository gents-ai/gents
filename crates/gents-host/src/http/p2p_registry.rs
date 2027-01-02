use std::sync::Arc;

use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse as _, Response},
    Json,
};
use chrono::Utc;
use defra_http::ExtractIdentity;
use gents_protocol::operations::p2p::{
    RegistryDeregistration, RegistryError, RegistryRegistration,
};
use gents_store::config_client::ConfigAccess;

use super::{
    access::failure,
    private_reader::{authorize_private_reader, private},
    router::RuntimeHttpState,
};

/// Operator-authorized P2P registry self-registration.
///
/// Admits the served node or a native NAC administrator (matching
/// `/packs/release` and `RecyclePackServices`), verifies that the embedded
/// node's identity matches `state.node_did`, and commits the served node's
/// own `@branchable` `PeerRegistry` row locally.
pub(super) async fn register(
    State(state): State<RuntimeHttpState>,
    identity: ExtractIdentity,
    headers: HeaderMap,
    Json(registration): Json<RegistryRegistration>,
) -> Response {
    if let Err(response) = authorize_private_reader(&state, &identity, &headers).await {
        return *response;
    }
    if registration.node_did != state.node_did {
        return failure(
            StatusCode::BAD_REQUEST,
            "The requested node does not serve this endpoint.",
        );
    }
    let (node, access) = match runtime_node_access(&state) {
        Ok(pair) => pair,
        Err(response) => return *response,
    };
    if let Err(error) = gents_store::local::document_acp::ensure_node_publication(&node).await {
        tracing::warn!(%error, "p2p registry publication gate refused register");
        return failure(StatusCode::SERVICE_UNAVAILABLE, &error.to_string());
    }
    match gents_p2p::operations::registry::register_self(&access, &registration, Utc::now()).await {
        Ok(registered) => private(Json(registered).into_response()),
        Err(error) => registry_error_response(error),
    }
}

/// Operator-authorized P2P registry self-deregistration, strictly scoped to
/// the served node's own `node_did`.
pub(super) async fn deregister(
    State(state): State<RuntimeHttpState>,
    identity: ExtractIdentity,
    headers: HeaderMap,
    Json(request): Json<RegistryDeregistration>,
) -> Response {
    if let Err(response) = authorize_private_reader(&state, &identity, &headers).await {
        return *response;
    }
    if request
        .node_did
        .as_deref()
        .is_some_and(|did| did != state.node_did)
    {
        return failure(
            StatusCode::BAD_REQUEST,
            "The requested node does not serve this endpoint.",
        );
    }
    let (_node, access) = match runtime_node_access(&state) {
        Ok(pair) => pair,
        Err(response) => return *response,
    };
    match gents_p2p::operations::registry::deregister_self_for_node(
        &access,
        Some(request.peer_id.as_str()),
        &state.node_did,
    )
    .await
    {
        Ok(removed) => private(Json(removed).into_response()),
        Err(error) => registry_error_response(error),
    }
}

pub(super) fn runtime_node_access(
    state: &RuntimeHttpState,
) -> Result<(Arc<gents::defra_node::Node>, ConfigAccess), Box<Response>> {
    let Some(node) = state.observation_node() else {
        return Err(Box::new(failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "The runtime is still starting.",
        )));
    };
    let Ok(runtime_did) = identity::Did::new(&state.node_did) else {
        return Err(Box::new(failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "The runtime identity is unavailable.",
        )));
    };
    if node.node_identity_did() != Some(runtime_did.as_str()) {
        return Err(Box::new(failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "The runtime identity is unavailable.",
        )));
    }
    let node = Arc::clone(node);
    let access = ConfigAccess::local_as(Arc::clone(&node), runtime_did);
    Ok((node, access))
}

fn registry_error_response(error: RegistryError) -> Response {
    match error {
        RegistryError::PeerIdUnknown | RegistryError::UnknownTemplate(_) => {
            failure(StatusCode::BAD_REQUEST, &error.to_string())
        }
        RegistryError::Passthrough(error) => {
            tracing::warn!(%error, "p2p registry runtime operation failed");
            let status = if gents_store::config_client::is_transient_store_failure_in(&error) {
                StatusCode::SERVICE_UNAVAILABLE
            } else {
                StatusCode::INTERNAL_SERVER_ERROR
            };
            failure(status, "The P2P registry could not be updated right now.")
        }
    }
}
