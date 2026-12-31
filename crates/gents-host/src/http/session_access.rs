use axum::{
    extract::State,
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use defra_http::ExtractIdentity;
use gents_protocol::operations::session::{SessionAccessInput, SessionOperationError};
use gents_store::config_client::{
    client_authentication::ClientAuthorization, user_write::PresentedDelegation, ConfigAccess,
};

use super::{access::failure, router::RuntimeHttpState};

pub async fn grant(
    State(state): State<RuntimeHttpState>,
    identity: ExtractIdentity,
    headers: HeaderMap,
    Json(input): Json<SessionAccessInput>,
) -> Response {
    let access = match operation_access(&state, &identity, &headers, &input.session.node_did) {
        Ok(access) => access,
        Err(response) => return *response,
    };
    match gents_session::operations::session_access::grant_local(&access, &input).await {
        Ok(receipt) => success(receipt),
        Err(error) => refusal(error),
    }
}

pub async fn revoke(
    State(state): State<RuntimeHttpState>,
    identity: ExtractIdentity,
    headers: HeaderMap,
    Json(input): Json<SessionAccessInput>,
) -> Response {
    let access = match operation_access(&state, &identity, &headers, &input.session.node_did) {
        Ok(access) => access,
        Err(response) => return *response,
    };
    match gents_session::operations::session_access::revoke_local(&access, &input).await {
        Ok(receipt) => success(receipt),
        Err(error) => refusal(error),
    }
}

pub(super) fn operation_access(
    state: &RuntimeHttpState,
    identity: &ExtractIdentity,
    headers: &HeaderMap,
    node_did: &str,
) -> Result<ConfigAccess, Box<Response>> {
    let Some(actor) = identity.did().cloned() else {
        return Err(Box::new(failure(
            StatusCode::UNAUTHORIZED,
            "Connect this client before managing session access.",
        )));
    };
    if node_did != state.node_did {
        return Err(Box::new(failure(
            StatusCode::BAD_REQUEST,
            "The requested node does not serve this endpoint.",
        )));
    }
    let Some(node) = state.observation_node().cloned() else {
        return Err(Box::new(failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "The runtime is still starting.",
        )));
    };
    if node.node_identity_did() != Some(state.node_did.as_str()) {
        return Err(Box::new(failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "The runtime identity is unavailable.",
        )));
    }
    let authorization = ClientAuthorization::from_http(identity, headers).map_err(|_| {
        Box::new(failure(
            StatusCode::UNAUTHORIZED,
            "Connect this client before managing session access.",
        ))
    })?;
    let presented = PresentedDelegation::of_request(&node, &identity.context(), actor.as_str());
    ConfigAccess::local_as(node, actor)
        .with_presented_delegation(presented)
        .with_client_authorization(authorization)
        .map_err(|_| {
            Box::new(failure(
                StatusCode::SERVICE_UNAVAILABLE,
                "The runtime cannot accept this client authorization.",
            ))
        })
}

pub(super) fn success<T>(value: T) -> Response
where
    T: serde::Serialize,
{
    let mut response = Json(value).into_response();
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    response
}

pub(super) fn refusal(error: SessionOperationError) -> Response {
    let status = match &error {
        SessionOperationError::IdentityRequired => StatusCode::UNAUTHORIZED,
        SessionOperationError::NotFound { .. } => StatusCode::NOT_FOUND,
        SessionOperationError::Ambiguous { .. } => StatusCode::CONFLICT,
        SessionOperationError::RequesterMismatch { .. }
        | SessionOperationError::RequesterMissing { .. }
        | SessionOperationError::NodeAdministratorRequired { .. } => StatusCode::FORBIDDEN,
        SessionOperationError::Passthrough(_)
            if gents_store::config_client::access_error(&error)
                .is_some_and(|error| error.is_permission_denied() || error.is_create_refused()) =>
        {
            StatusCode::FORBIDDEN
        }
        SessionOperationError::FieldRequired(_)
        | SessionOperationError::InvalidDid { .. }
        | SessionOperationError::InvalidDocument { .. }
        | SessionOperationError::RevisionOutOfRange { .. }
        | SessionOperationError::HistorySelection(_)
        | SessionOperationError::ForkSourceBusy { .. }
        | SessionOperationError::ForkTurnOutOfRange { .. }
        | SessionOperationError::ForkMessageNotEditable { .. }
        | SessionOperationError::ForkClientMismatch { .. }
        | SessionOperationError::ForkChildNotCanonical { .. }
        | SessionOperationError::CrossAgentForkUnavailable
        | SessionOperationError::AgentUnavailable { .. }
        | SessionOperationError::ForkRecoveryIntentRequired { .. }
        | SessionOperationError::RemoteNodeUnsupported { .. }
        | SessionOperationError::ResumeBlocked { .. }
        | SessionOperationError::ProcessOwnershipUnverifiable { .. } => StatusCode::BAD_REQUEST,
        _ => StatusCode::SERVICE_UNAVAILABLE,
    };
    failure(status, &error.to_string())
}

#[cfg(test)]
#[path = "session_access_tests.rs"]
pub(in crate::http) mod tests;
