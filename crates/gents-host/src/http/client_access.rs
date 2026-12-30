use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use gents_protocol::client_access::{ClientAccessRequest, DecideClientAccess};
use gents_protocol::runtime_invite::CreateRuntimeInvite;
use gents_store::{
    config_client::{client_authentication::ClientAuthorization, TransactionFailure},
    identity::client_access::{ClientAccessError, ClientAccessOwner},
};

use super::router::RuntimeHttpState;

pub(super) fn owner(state: &RuntimeHttpState) -> Option<ClientAccessOwner> {
    let runtime = state.activation_runtime.get()?;
    Some(ClientAccessOwner::new(
        runtime.observation_node().clone(),
        runtime.runtime_node().identity.clone(),
    ))
}

fn respond(
    result: Result<gents_protocol::client_access::ClientAccessReceipt, ClientAccessError>,
) -> Response {
    match result {
        Ok(receipt) => Json(receipt).into_response(),
        Err(ClientAccessError::Refused) => StatusCode::FORBIDDEN.into_response(),
        Err(ClientAccessError::ExpiredUnretained | ClientAccessError::Expired) => {
            StatusCode::GONE.into_response()
        }
        Err(error)
            if error
                .config_client_error()
                .is_some_and(|error| error.is_permission_denied()) =>
        {
            StatusCode::FORBIDDEN.into_response()
        }
        Err(error)
            if matches!(
                error.config_client_error(),
                Some(gents_store::config_client::ConfigClientError::DecisionReadFailed)
            ) =>
        {
            tracing::warn!(error = %gents_protocol::error_chain::ErrorChain(&error), "client access decision read failed");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
        Err(error) => {
            tracing::warn!(error = %gents_protocol::error_chain::ErrorChain(&error), "client access operation failed");
            StatusCode::SERVICE_UNAVAILABLE.into_response()
        }
    }
}

pub async fn request(
    State(state): State<RuntimeHttpState>,
    actor: defra_http::ExtractIdentity,
    headers: HeaderMap,
    Json(request): Json<ClientAccessRequest>,
) -> Response {
    let Some(owner) = owner(&state) else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let Ok(caller) = ClientAuthorization::from_http(&actor, &headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    respond(owner.request(caller, request).await)
}

pub async fn decide(
    State(state): State<RuntimeHttpState>,
    actor: defra_http::ExtractIdentity,
    headers: HeaderMap,
    Json(decision): Json<DecideClientAccess>,
) -> Response {
    let Some(owner) = owner(&state) else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let Ok(caller) = ClientAuthorization::from_http(&actor, &headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    respond(
        owner
            .decide(
                caller,
                decision,
                gents_protocol::operations::p2p::EnrollmentLevel::Operator,
            )
            .await,
    )
}

pub async fn invite(
    State(state): State<RuntimeHttpState>,
    actor: defra_http::ExtractIdentity,
    headers: HeaderMap,
    Json(request): Json<CreateRuntimeInvite>,
) -> Response {
    let Some(owner) = owner(&state) else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let Ok(caller) = ClientAuthorization::from_http(&actor, &headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let graphql = invite_graphql(state.advertised_graphql.as_deref(), state.graphql.url());
    match owner.create_invite(caller, request, graphql).await {
        Ok(view) => Json(view).into_response(),
        Err(ClientAccessError::Refused) => StatusCode::FORBIDDEN.into_response(),
        Err(error)
            if error
                .config_client_error()
                .is_some_and(|error| error.is_permission_denied()) =>
        {
            StatusCode::FORBIDDEN.into_response()
        }
        Err(error) => {
            tracing::warn!(error = %gents_protocol::error_chain::ErrorChain(&error), "runtime invite creation failed");
            StatusCode::SERVICE_UNAVAILABLE.into_response()
        }
    }
}

fn invite_graphql<'a>(advertised: Option<&'a str>, listener: &'a str) -> &'a str {
    advertised
        .filter(|url| !url.trim().is_empty())
        .unwrap_or(listener)
}

#[cfg(test)]
mod tests {
    use super::invite_graphql;

    #[test]
    fn invitations_prefer_the_advertised_endpoint() {
        assert_eq!(
            invite_graphql(
                Some("https://node.example/api/v0/graphql"),
                "http://127.0.0.1:9191/api/v0/graphql",
            ),
            "https://node.example/api/v0/graphql"
        );
        assert_eq!(
            invite_graphql(None, "http://192.168.99.26:9191/api/v0/graphql"),
            "http://192.168.99.26:9191/api/v0/graphql"
        );
        assert_eq!(
            invite_graphql(Some("  "), "http://192.168.99.26:9191/api/v0/graphql"),
            "http://192.168.99.26:9191/api/v0/graphql"
        );
    }
}
