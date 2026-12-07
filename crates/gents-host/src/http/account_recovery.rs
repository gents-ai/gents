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

pub const PATH: &str = gents_protocol::operations::p2p::ACCOUNT_RECOVERY_PATH;

pub(super) async fn proposal(
    State(state): State<RuntimeHttpState>,
    identity: ExtractIdentity,
) -> Response {
    let (desk, caller) = match recovery_desk(&state, identity) {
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
    let (desk, caller) = match recovery_desk(&state, identity) {
        Ok(scope) => scope,
        Err(error) => return *error,
    };
    match desk.recover_with_account_approval(&caller, approval).await {
        Ok(receipt) => private(Json(receipt).into_response()),
        Err(error) => refusal(error),
    }
}

fn recovery_desk(
    state: &RuntimeHttpState,
    identity: ExtractIdentity,
) -> Result<(Arc<HomeDesk>, identity::Did), Box<Response>> {
    let caller = identity.into_did().ok_or_else(|| {
        Box::new(failure(
            StatusCode::UNAUTHORIZED,
            "Connect as the account to recover this shared home.",
        ))
    })?;
    let node = state.observation_node().ok_or_else(|| {
        Box::new(failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "The runtime is still starting.",
        ))
    })?;
    let desk = gents_store::node_extension::attached::<HomeDesk>(node).ok_or_else(|| {
        Box::new(failure(
            StatusCode::NOT_FOUND,
            "This runtime does not serve a shared Vera device.",
        ))
    })?;
    Ok((desk, caller))
}

fn refusal(error: DocumentAcpError) -> Response {
    match error {
        DocumentAcpError::MoveNeedsAccount | DocumentAcpError::InvalidRecoveryApproval => {
            failure(StatusCode::FORBIDDEN, &error.to_string())
        }
        DocumentAcpError::NotBackup
        | DocumentAcpError::HomeMoving
        | DocumentAcpError::RecoveryProposalChanged
        | DocumentAcpError::MoveRefused(_) => failure(StatusCode::CONFLICT, &error.to_string()),
        error => {
            tracing::warn!(%error, "shared home account recovery failed");
            failure(
                StatusCode::SERVICE_UNAVAILABLE,
                "Shared home recovery could not be completed right now.",
            )
        }
    }
}
