use std::sync::Arc;

use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse as _, Response},
    Json,
};
use defra_http::ExtractIdentity;
use gents_store::local::document_acp::{AccountRecoveryApproval, DocumentAcpError, HomeDesk};

use super::{access::failure, private_reader::private, router::RuntimeHttpState};

pub const PATH: &str = "/devices/recovery";

pub(super) async fn proposal(
    State(state): State<RuntimeHttpState>,
    identity: ExtractIdentity,
) -> Response {
    let (desk, caller) = match shared_home_desk(&state, identity) {
        Ok(scope) => scope,
        Err(error) => return *error,
    };
    match desk.account_recovery_proposal(&caller).await {
        Ok(proposal) => private(Json(proposal).into_response()),
        Err(error) => refusal(error),
    }
}

pub(super) async fn recover(
    State(state): State<RuntimeHttpState>,
    identity: ExtractIdentity,
    Json(approval): Json<AccountRecoveryApproval>,
) -> Response {
    let (desk, caller) = match shared_home_desk(&state, identity) {
        Ok(scope) => scope,
        Err(error) => return *error,
    };
    match desk.recover_with_account_approval(&caller, approval).await {
        Ok(()) => private(StatusCode::NO_CONTENT.into_response()),
        Err(error) => refusal(error),
    }
}

pub(super) fn shared_home_desk(
    state: &RuntimeHttpState,
    identity: ExtractIdentity,
) -> Result<(Arc<HomeDesk>, identity::Did), Box<Response>> {
    let (node, caller) = shared_home_node(state, identity)?;
    let desk = gents_store::node_extension::attached::<HomeDesk>(&node).ok_or_else(|| {
        Box::new(failure(
            StatusCode::NOT_FOUND,
            "This runtime does not serve a shared Vera device.",
        ))
    })?;
    Ok((desk, caller))
}

pub(super) fn shared_home_node(
    state: &RuntimeHttpState,
    identity: ExtractIdentity,
) -> Result<(Arc<defra_node::Node>, identity::Did), Box<Response>> {
    let caller = identity.into_did().ok_or_else(|| {
        Box::new(failure(
            StatusCode::UNAUTHORIZED,
            "Connect as the account to manage this shared home.",
        ))
    })?;
    let runtime = state.activation_runtime.get().ok_or_else(|| {
        Box::new(failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "The runtime is still starting.",
        ))
    })?;
    Ok((runtime.observation_node().clone(), caller))
}

fn refusal(error: DocumentAcpError) -> Response {
    let status = match error {
        DocumentAcpError::MoveNeedsAccount | DocumentAcpError::InvalidRecoveryApproval => {
            StatusCode::FORBIDDEN
        }
        DocumentAcpError::NotBackup
        | DocumentAcpError::HomeMoving
        | DocumentAcpError::RecoveryProposalChanged
        | DocumentAcpError::MoveRefused(_) => StatusCode::CONFLICT,
        _ => {
            tracing::warn!(%error, "shared home account recovery failed");
            StatusCode::SERVICE_UNAVAILABLE
        }
    };
    failure(status, &error.to_string())
}
