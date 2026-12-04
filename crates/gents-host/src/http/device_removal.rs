use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse as _, Response},
    Json,
};
use defra_http::ExtractIdentity;
use gents_store::local::document_acp::{
    DeviceRemovalApproval, DeviceRemovalProposal, DocumentAcpError, HomeDesk,
};
use gents_store::schema::catalog::SharedTransportHome;
use serde::{Deserialize, Serialize};

use super::{
    access::failure,
    account_recovery::{shared_home_desk, shared_home_node},
    private_reader::private,
    router::RuntimeHttpState,
};

pub const PATH: &str = "/devices/removal";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemovalTarget {
    pub group: String,
    pub device: identity::Did,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemovalPlan {
    Embedded(Option<DeviceRemovalProposal>),
    External,
}

pub(super) async fn proposal(
    State(state): State<RuntimeHttpState>,
    identity: ExtractIdentity,
    Query(target): Query<RemovalTarget>,
) -> Response {
    let (node, caller) = match shared_home_node(&state, identity) {
        Ok(scope) => scope,
        Err(error) => return *error,
    };
    if node.embedded_vera().is_none() {
        match gents_store::node_extension::attached::<SharedTransportHome>(&node) {
            Some(scope) if scope.account == caller && scope.group == target.group => {
                return private(Json(RemovalPlan::External).into_response())
            }
            _ => return refusal(DocumentAcpError::MoveNeedsAccount),
        }
    }
    let Some(desk) = gents_store::node_extension::attached::<HomeDesk>(&node) else {
        return refusal(DocumentAcpError::Unavailable);
    };
    match desk.pairing_data(&caller) {
        Ok((_, group)) if group == target.group => {}
        Ok(_) => return refusal(DocumentAcpError::DeviceApprovalMismatch),
        Err(error) => return refusal(error),
    }
    match desk.prepare_removal(&caller, &target.device).await {
        Ok(proposal) => private(Json(RemovalPlan::Embedded(proposal)).into_response()),
        Err(error) => refusal(error),
    }
}

pub(super) async fn remove(
    State(state): State<RuntimeHttpState>,
    identity: ExtractIdentity,
    Json(approval): Json<DeviceRemovalApproval>,
) -> Response {
    let (desk, caller) = match shared_home_desk(&state, identity) {
        Ok(scope) => scope,
        Err(error) => return *error,
    };
    let Some(service) = state.enrollment_decisions.read().await.clone() else {
        return refusal(DocumentAcpError::Unavailable);
    };
    match service
        .pairing_store()
        .remove_shared_device(desk, caller, approval)
        .await
    {
        Ok(()) => private(StatusCode::NO_CONTENT.into_response()),
        Err(error) => refusal(error),
    }
}

fn refusal(error: DocumentAcpError) -> Response {
    let status = match error {
        DocumentAcpError::MoveNeedsAccount => StatusCode::FORBIDDEN,
        DocumentAcpError::DeviceApprovalMismatch
        | DocumentAcpError::HomeMoving
        | DocumentAcpError::NotActive
        | DocumentAcpError::RemoveActiveDevice => StatusCode::CONFLICT,
        _ => {
            tracing::warn!(%error, "shared home device removal failed");
            StatusCode::SERVICE_UNAVAILABLE
        }
    };
    failure(status, &error.to_string())
}
