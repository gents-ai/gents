use axum::{
    extract::State,
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use defra_http::ExtractIdentity;
use gents_protocol::owner_staged::{
    OwnerStagedCommand, OwnerStagedRefusal, SeedEventCursorCommand,
};

use super::OwnerStagedRoute;
use crate::config_client::{ConfigAccess, ConfigClientError};

/// Lean `Identity.OwnerStaged.overHttp`: the command is admitted only for the
/// authenticated signer at the endpoint it addressed
/// (`HttpAccess.decideCommand`), then decided by the same owner-staged owner
/// as that signer's embedded request.
pub(super) async fn owner_staged_handler(
    State(route): State<OwnerStagedRoute>,
    headers: HeaderMap,
    actor: ExtractIdentity,
    Json(command): Json<OwnerStagedCommand>,
) -> Response {
    let timer = crate::acp_telemetry::AcpOpTimer::start(if command.grant {
        "owner_staged_grant"
    } else {
        "owner_staged_revoke"
    });
    let telemetry = if timer.is_active() {
        let (collection, relation) = crate::config_client::txn::StagedRelation::of(&command.change)
            .map_or(("", ""), |staged| (staged.collection, staged.relation));
        route.node().map(|(node, _)| (node, collection, relation))
    } else {
        None
    };
    let mut response = decide(route, &headers, actor, command).await;
    if let Some((node, collection, relation)) = telemetry {
        timer.finish_for_node(&node, collection, relation, response.status().is_success());
    }
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    response
}

pub(super) async fn seed_event_cursor_handler(
    State(route): State<OwnerStagedRoute>,
    headers: HeaderMap,
    actor: ExtractIdentity,
    Json(command): Json<SeedEventCursorCommand>,
) -> Response {
    let mut response = decide_seed_event_cursor(route, &headers, actor, command).await;
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    response
}

struct AdmittedCommand {
    node: std::sync::Arc<defra_node::Node>,
    requester: identity::Did,
    access: ConfigAccess,
    now: chrono::DateTime<chrono::Utc>,
}

struct SignedCommandEnvelope<'a> {
    audience: &'a str,
    signer_did: &'a str,
    sig: &'a [u8],
    payload: Vec<u8>,
    validation: std::result::Result<(), gents_protocol::owner_staged::OwnerStagedCommandError>,
}

fn admit_signed_command(
    route: &OwnerStagedRoute,
    headers: &HeaderMap,
    actor: &ExtractIdentity,
    now: chrono::DateTime<chrono::Utc>,
    envelope: SignedCommandEnvelope<'_>,
) -> std::result::Result<AdmittedCommand, Box<Response>> {
    let Some((node, proof)) = route.node() else {
        return Err(Box::new(failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "starting",
            "The runtime is still starting.",
        )));
    };
    if headers
        .get(header::HOST)
        .and_then(|host| host.to_str().ok())
        != Some(envelope.audience)
    {
        return Err(Box::new(failure(
            StatusCode::MISDIRECTED_REQUEST,
            "misdirected",
            "This command addresses a different endpoint.",
        )));
    }
    if actor.did().map(identity::Did::as_str) != Some(envelope.signer_did) {
        return Err(Box::new(failure(
            StatusCode::FORBIDDEN,
            "signerMismatch",
            "The authenticated client did not sign this command.",
        )));
    }
    if let Err(invalid) = envelope.validation {
        return Err(Box::new(failure(
            StatusCode::FORBIDDEN,
            "invalidCommand",
            &invalid.to_string(),
        )));
    }
    let Ok(requester) = identity::Did::new(envelope.signer_did) else {
        return Err(Box::new(failure(
            StatusCode::FORBIDDEN,
            "invalidCommand",
            "The command names an invalid signer.",
        )));
    };
    let verified =
        crate::identity::verify_did_signature(requester.as_str(), &envelope.payload, envelope.sig);
    if !matches!(verified, Ok(true)) {
        return Err(Box::new(failure(
            StatusCode::FORBIDDEN,
            "invalidSignature",
            "The command signature is invalid or was already used.",
        )));
    }
    let presented = crate::config_client::user_write::PresentedDelegation::of_request(
        &node,
        &actor.context(),
        requester.as_str(),
    );
    let authorization =
        match crate::config_client::client_authentication::ClientAuthorization::from_http(
            actor, headers,
        ) {
            Ok(authorization) => authorization,
            Err(_) => return Err(Box::new(denied())),
        };
    let access = match ConfigAccess::local_as(node.clone(), requester.clone())
        .with_runtime_agent_proof(proof)
        .with_presented_delegation(presented)
        .with_client_authorization(authorization)
    {
        Ok(access) => access,
        Err(_) => return Err(Box::new(denied())),
    };
    Ok(AdmittedCommand {
        node,
        requester,
        access,
        now,
    })
}

fn map_owner_staged_error(
    error: ConfigClientError,
    allow_unmanaged: bool,
    log_label: &'static str,
    unavailable_message: &'static str,
) -> Response {
    match error {
        // The refusal text is fixed so the response reveals neither whether
        // the document exists nor who owns it.
        ConfigClientError::OwnerStagedRelationshipDenied { .. } => denied(),
        ConfigClientError::OwnerStagedTargetRefused { .. } => failure(
            StatusCode::FORBIDDEN,
            OwnerStagedRefusal::OutOfKind,
            "This operation may not grant that target.",
        ),
        ConfigClientError::UserWrite(refusal) => {
            tracing::info!(%refusal, "{log_label} refused for its User");
            failure(
                StatusCode::FORBIDDEN,
                "updateRequired",
                gents_protocol::failure_text::REFUSED_FOR_A_PERSON,
            )
        }
        ConfigClientError::OwnerStagedRelationshipUnmanaged { .. } if allow_unmanaged => failure(
            StatusCode::CONFLICT,
            OwnerStagedRefusal::Unmanaged,
            "This document is not owned by this runtime or one of its Agents.",
        ),
        error => {
            tracing::warn!(error = %gents_protocol::error_chain::ErrorChain(&error), "{log_label} failed");
            failure(
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                unavailable_message,
            )
        }
    }
}

async fn decide_seed_event_cursor(
    route: OwnerStagedRoute,
    headers: &HeaderMap,
    actor: ExtractIdentity,
    command: SeedEventCursorCommand,
) -> Response {
    let now = chrono::Utc::now();
    let envelope = SignedCommandEnvelope {
        audience: &command.audience,
        signer_did: &command.signer_did,
        sig: &command.sig,
        payload: command.signing_payload(),
        validation: command.validate_at(now),
    };
    let admitted = match admit_signed_command(&route, headers, &actor, now, envelope) {
        Ok(admitted) => admitted,
        Err(response) => return *response,
    };
    match admitted
        .access
        .verified_client_may_seed_event_cursor()
        .await
    {
        Ok(true) => {}
        Ok(false) => return denied(),
        Err(error) => {
            tracing::warn!(error = %gents_protocol::error_chain::ErrorChain(&error), "event cursor seed authority check failed");
            return failure(
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                "The event cursor could not be seeded.",
            );
        }
    }
    if let Err(refused) = super::consume_signed_command_nonce(
        &admitted.node,
        admitted.requester.as_str(),
        &command.nonce,
        admitted.now,
    )
    .await
    {
        tracing::debug!(error = %refused, "event cursor seed command nonce refused");
        return failure(
            StatusCode::FORBIDDEN,
            "invalidSignature",
            "The command signature is invalid or was already used.",
        );
    }
    let _detached_gate =
        if crate::config_client::relationship_fence::parse_detached_epoch(headers).is_some() {
            Some(
                crate::config_client::relationship_fence::RelationshipRevocationFence::for_node(
                    &admitted.node,
                )
                .lock_gate()
                .await,
            )
        } else {
            None
        };
    match admitted
        .access
        .request_verified_client_seed_event_cursor(&command.seed)
        .await
    {
        Ok(()) => {
            Json(serde_json::json!({ "cursor_key": command.seed.cursor_key() })).into_response()
        }
        Err(error) => map_owner_staged_error(
            error,
            false,
            "event cursor seed",
            "The event cursor could not be seeded.",
        ),
    }
}

async fn decide(
    route: OwnerStagedRoute,
    headers: &HeaderMap,
    actor: ExtractIdentity,
    command: OwnerStagedCommand,
) -> Response {
    let now = chrono::Utc::now();
    let envelope = SignedCommandEnvelope {
        audience: &command.audience,
        signer_did: &command.signer_did,
        sig: &command.sig,
        payload: command.signing_payload(),
        validation: command.validate_at(now),
    };
    let admitted = match admit_signed_command(&route, headers, &actor, now, envelope) {
        Ok(admitted) => admitted,
        Err(response) => return *response,
    };
    // Authority before the nonce: an unauthorized signer is refused with the
    // decision's own fixed denial and makes the runtime write nothing.
    match admitted
        .access
        .verified_client_may_request_owner_staged(&command.change)
        .await
    {
        Ok(true) => {}
        Ok(false) => return denied(),
        Err(error) => {
            tracing::warn!(error = %gents_protocol::error_chain::ErrorChain(&error), "owner-staged authority check failed");
            return failure(
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                "The relationship change could not be applied.",
            );
        }
    }
    if let Err(refused) = super::consume_signed_command_nonce(
        &admitted.node,
        admitted.requester.as_str(),
        &command.nonce,
        admitted.now,
    )
    .await
    {
        tracing::debug!(error = %refused, "owner-staged command nonce refused");
        return failure(
            StatusCode::FORBIDDEN,
            "invalidSignature",
            "The command signature is invalid or was already used.",
        );
    }
    let _detached_gate = if command.grant {
        if let Some(baseline_epoch) =
            crate::config_client::relationship_fence::parse_detached_epoch(headers)
        {
            if let Ok(staged) = crate::config_client::txn::StagedRelation::of(&command.change) {
                let fence =
                    crate::config_client::relationship_fence::RelationshipRevocationFence::for_node(
                        &admitted.node,
                    );
                let gate = fence.lock_gate().await;
                let revoked = fence.is_revoked_since(&staged.tuple(), baseline_epoch);
                if matches!(
                    crate::config_client::relationship_fence::decide_grant(
                        crate::config_client::relationship_fence::GrantOrigin::Detached,
                        true,
                        revoked,
                    ),
                    crate::config_client::relationship_fence::CompletionDecision::SkipRevoked
                ) {
                    return Json(serde_json::json!({
                        "change": command.change,
                        "grant": command.grant,
                        "fenced_revoked": true,
                    }))
                    .into_response();
                }
                Some(gate)
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };
    match admitted
        .access
        .request_verified_client_owner_staged(&command.change, command.grant)
        .await
    {
        Ok(()) => Json(serde_json::json!({ "change": command.change, "grant": command.grant }))
            .into_response(),
        Err(error) => map_owner_staged_error(
            error,
            true,
            "owner-staged change",
            "The relationship change could not be applied.",
        ),
    }
}

/// The fixed denial, whichever check refused, so a response reveals neither
/// whether the document exists nor who owns it.
fn denied() -> Response {
    failure(
        StatusCode::FORBIDDEN,
        OwnerStagedRefusal::Denied,
        "The requesting client may not change this document's relationships.",
    )
}

fn failure(status: StatusCode, code: impl serde::Serialize, message: &str) -> Response {
    (
        status,
        Json(serde_json::json!({ "code": code, "error": message })),
    )
        .into_response()
}
