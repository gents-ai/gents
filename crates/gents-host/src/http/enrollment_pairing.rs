use std::path::PathBuf;
use std::time::Duration;

use anyhow::{ensure, Result};
use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse as _, Response},
    routing::{get, post},
    Json, Router,
};
use defra_http::ExtractIdentity;
use gents_p2p::p2p_reconcile::EnrollmentDecisionOutcome;
use gents_protocol::enrollment::EnrollmentRequestRecord;
use gents_store::local::document_acp::{
    recorded_pairing, DocumentAcpError, HomeDesk, PairingChallenge, PairingConsent,
};
use serde::{Deserialize, Serialize};

use super::{
    access::failure, enrollment::EnrollmentDecisionService, private_reader::private,
    router::RuntimeHttpState,
};

pub const REQUEST_PATH: &str = "/enrollment/pairing/request";
pub const PREPARE_PATH: &str = "/enrollment/pairing/prepare";
pub const FINISH_PATH: &str = "/enrollment/pairing/finish";

pub(super) fn routes() -> Router<RuntimeHttpState> {
    Router::new()
        .route(REQUEST_PATH, get(request))
        .route(PREPARE_PATH, post(prepare))
        .route(FINISH_PATH, post(finish))
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PairingRequestQuery {
    pub request_id: String,
}

#[derive(Serialize, Deserialize)]
pub struct PairingRequest {
    pub request: EnrollmentRequestRecord,
    pub can_resume: bool,
    pub group: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreparePairingCall {
    pub request_id: String,
    pub request_digest: String,
    pub registration: serde_json::Value,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FinishPairingCall {
    pub authorization: PairingAuthorization,
    pub lease_seconds: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PairingAuthorization {
    Signed(PairingConsent),
    Recorded {
        request_id: String,
        request_digest: String,
    },
}

#[derive(Serialize, Deserialize)]
pub struct PairingOutcome {
    pub request_id: String,
    pub delivery_pending: bool,
}

async fn request(
    State(state): State<RuntimeHttpState>,
    identity: ExtractIdentity,
    Query(query): Query<PairingRequestQuery>,
) -> Response {
    let (data, service, group) = match pairing_service(&state, identity).await {
        Ok(value) => value,
        Err(response) => return *response,
    };
    match read_request(&service, &data, &query.request_id, group).await {
        Ok(request) => private(Json(request).into_response()),
        Err(error) => failure(StatusCode::CONFLICT, &error.to_string()),
    }
}

async fn read_request(
    service: &EnrollmentDecisionService,
    data: &std::path::Path,
    request_id: &str,
    group: String,
) -> Result<PairingRequest> {
    let store = service.pairing_store();
    let projection = store.load_projection().await?;
    if let Some(active) = projection.active.into_iter().find(|entry| {
        entry.request.request_id == request_id && entry.decision.sealed_answer.is_some()
    }) {
        return Ok(PairingRequest {
            request: active.request,
            can_resume: true,
            group,
        });
    }
    if let Some((request, _)) = recorded_pairing(data, request_id)? {
        return Ok(PairingRequest {
            request,
            can_resume: true,
            group,
        });
    }
    Ok(PairingRequest {
        request: store.verify_pending_pairing_request(request_id).await?,
        can_resume: false,
        group,
    })
}

async fn prepare(
    State(state): State<RuntimeHttpState>,
    identity: ExtractIdentity,
    Json(call): Json<PreparePairingCall>,
) -> Response {
    let (data, service, _) = match pairing_service(&state, identity).await {
        Ok(value) => value,
        Err(response) => return *response,
    };
    match prepare_request(&service, &data, call).await {
        Ok(challenge) => private(Json(challenge).into_response()),
        Err(error) => failure(StatusCode::CONFLICT, &error.to_string()),
    }
}

async fn prepare_request(
    service: &EnrollmentDecisionService,
    data: &std::path::Path,
    call: PreparePairingCall,
) -> Result<PairingChallenge> {
    let store = service.pairing_store();
    let mut slot = service.pending_pairing.lock().await;
    if let Some(prepared) = slot.as_ref() {
        let now = chrono::Utc::now().timestamp().max(0) as u64;
        if prepared.addition().expires_at > now {
            let request = prepared.request();
            ensure!(
                request.request_id == call.request_id
                    && request.request_digest == call.request_digest,
                "another device pairing is awaiting its Account signature"
            );
            return Ok(prepared.challenge());
        }
    }
    let prepared = store
        .prepare_pending_pairing(
            data,
            &call.request_id,
            &call.request_digest,
            call.registration,
        )
        .await?;
    let challenge = prepared.challenge();
    *slot = Some(prepared);
    Ok(challenge)
}

async fn finish(
    State(state): State<RuntimeHttpState>,
    identity: ExtractIdentity,
    Json(call): Json<FinishPairingCall>,
) -> Response {
    let (data, service, _) = match pairing_service(&state, identity).await {
        Ok(value) => value,
        Err(response) => return *response,
    };
    match finish_request(&service, data, call).await {
        Ok(outcome) => private(
            Json(PairingOutcome {
                request_id: outcome.request_id,
                delivery_pending: outcome.delivery_pending,
            })
            .into_response(),
        ),
        Err(error) => failure(StatusCode::CONFLICT, &error.to_string()),
    }
}

async fn finish_request(
    service: &EnrollmentDecisionService,
    data: PathBuf,
    call: FinishPairingCall,
) -> Result<EnrollmentDecisionOutcome> {
    let store = service.pairing_store();
    let lease = Duration::from_secs(call.lease_seconds);
    let (request_id, request_digest) = match call.authorization {
        PairingAuthorization::Signed(consent) => {
            let mut slot = service.pending_pairing.lock().await;
            let already_recorded = recorded_pairing(&data, &consent.request_id)?.is_some();
            if let Some(prepared) = slot.as_ref().filter(|prepared| {
                !already_recorded
                    && prepared.request().request_id == consent.request_id
                    && prepared.request().request_digest == consent.request_digest
            }) {
                let outcome = store
                    .approve_prepared_pairing(prepared.clone(), consent.approval, lease)
                    .await?;
                *slot = None;
                return Ok(outcome);
            }
            (consent.request_id, consent.request_digest)
        }
        PairingAuthorization::Recorded {
            request_id,
            request_digest,
        } => (request_id, request_digest),
    };
    let projection = store.load_projection().await?;
    let request = if let Some((request, _)) = recorded_pairing(&data, &request_id)? {
        request
    } else {
        projection
            .active
            .into_iter()
            .find(|entry| entry.request.request_id == request_id)
            .map(|entry| entry.request)
            .ok_or_else(|| anyhow::anyhow!("there is no recorded pairing approval"))?
    };
    ensure!(
        request.request_digest == request_digest,
        "the enrollment request changed before pairing"
    );
    let outcome = store.resume_pairing_approval(data, request.clone()).await?;
    let mut slot = service.pending_pairing.lock().await;
    if slot
        .as_ref()
        .is_some_and(|prepared| prepared.request() == &request)
    {
        *slot = None;
    }
    Ok(outcome)
}

async fn pairing_service(
    state: &RuntimeHttpState,
    identity: ExtractIdentity,
) -> Result<(PathBuf, EnrollmentDecisionService, String), Box<Response>> {
    let caller = identity.into_did().ok_or_else(|| {
        Box::new(failure(
            StatusCode::UNAUTHORIZED,
            "Connect as the shared home's account.",
        ))
    })?;
    let runtime = state.activation_runtime.get().ok_or_else(|| {
        Box::new(failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "The runtime is still starting.",
        ))
    })?;
    let desk = gents_store::node_extension::attached::<HomeDesk>(runtime.observation_node())
        .ok_or_else(|| {
            Box::new(failure(
                StatusCode::NOT_FOUND,
                "This runtime does not serve a shared Vera device.",
            ))
        })?;
    let (data, group) = desk.pairing_data(&caller).map_err(|error| {
        let status = match error {
            DocumentAcpError::MoveNeedsAccount => StatusCode::FORBIDDEN,
            DocumentAcpError::HomeMoving | DocumentAcpError::NotActive => StatusCode::CONFLICT,
            _ => StatusCode::SERVICE_UNAVAILABLE,
        };
        Box::new(failure(status, &error.to_string()))
    })?;
    let service = state
        .enrollment_decisions
        .read()
        .await
        .clone()
        .ok_or_else(|| {
            Box::new(failure(
                StatusCode::SERVICE_UNAVAILABLE,
                "The enrollment runtime is still starting.",
            ))
        })?;
    Ok((data.to_owned(), service, group))
}
