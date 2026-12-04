use axum::{
    extract::State,
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use defra_http::ExtractIdentity;
use gents_protocol::serve_lifecycle::{
    control::{
        current_capabilities, RuntimeControlCommand, RuntimeControlDisposition,
        RuntimeControlReceipt, RuntimeOperation, RUNTIME_CONTROL_VERSION,
    },
    replacement::RetirementAuthority,
    ServeLifecycle,
};

use super::router::RuntimeHttpState;

pub async fn runtime_control_handler(
    State(state): State<RuntimeHttpState>,
    identity: ExtractIdentity,
    Json(command): Json<RuntimeControlCommand>,
) -> Response {
    let mut response = control(state, identity, command).await;
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    response
}

async fn control(
    state: RuntimeHttpState,
    identity: ExtractIdentity,
    command: RuntimeControlCommand,
) -> Response {
    use RuntimeControlDisposition as Disposition;
    if let Err(error) = command.validate_at(chrono::Utc::now()) {
        return failure(
            StatusCode::BAD_REQUEST,
            "invalidCommand",
            &error.to_string(),
        );
    }
    let command_digest = match command.digest() {
        Ok(digest) => digest,
        Err(error) => {
            return failure(
                StatusCode::BAD_REQUEST,
                "invalidCommand",
                &error.to_string(),
            )
        }
    };
    if command.node_did != state.node_did {
        return failure(
            StatusCode::FORBIDDEN,
            "differentNode",
            "This endpoint serves a different node.",
        );
    }
    if matches!(command.operation, RuntimeOperation::Retire { .. })
        && !identity
            .did()
            .is_some_and(|actor| actor.as_ref() == state.node_did)
    {
        return failure(
            StatusCode::FORBIDDEN,
            "operatorRequired",
            "Runtime operator authorization is required.",
        );
    }
    let lifecycle = state.serve_lifecycle.current();
    let runtime = state.activation_runtime.get();
    let signer = if let Some(runtime) = runtime {
        Some(runtime.runtime_node().identity.as_ref())
    } else if lifecycle == ServeLifecycle::AwaitingAgentConfiguration
        && matches!(command.operation, RuntimeOperation::Observe)
        && state.configuration_node().is_some()
    {
        state.node_identity.as_deref()
    } else {
        return failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "starting",
            "The runtime is still starting.",
        );
    };
    let Some(signer) = signer.filter(|signer| signer.did() == state.node_did) else {
        return failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "The runtime identity is unavailable.",
        );
    };
    let build = match gents_store::service::executable_build_id().await {
        Ok(build) => build,
        Err(error) => {
            tracing::warn!(%error, "runtime build observation unavailable");
            return failure(
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                "The runtime build could not be observed.",
            );
        }
    };
    let admission = runtime.map(gents::Gents::service_admission);
    let mut retiring = match admission
        .as_ref()
        .map(|admission| admission.is_retiring())
        .transpose()
    {
        Ok(retiring) => retiring.unwrap_or(false),
        Err(error) => {
            tracing::warn!(%error, "runtime retirement observation unavailable");
            return failure(
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                "Runtime control is unavailable.",
            );
        }
    };
    let disposition = match &command.operation {
        RuntimeOperation::Retire { expected_build } if expected_build != &build => {
            Disposition::BuildChanged
        }
        _ if retiring => Disposition::Stopping,
        RuntimeOperation::Observe if lifecycle != ServeLifecycle::Ready => Disposition::Starting,
        RuntimeOperation::Observe => Disposition::Observed,
        RuntimeOperation::Retire { .. } => {
            let Some(admission) = admission else {
                return failure(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "starting",
                    "The runtime is still starting.",
                );
            };
            match admission.retire(RetirementAuthority {
                operator_authenticated: true,
                observed_build_matches: true,
            }) {
                Ok(()) => {
                    retiring = true;
                    Disposition::Retiring
                }
                Err(gents_store::service::RetirementError::Busy) => Disposition::Busy,
                Err(gents_store::service::RetirementError::Stopping) => {
                    retiring = true;
                    Disposition::Stopping
                }
                Err(error) => {
                    tracing::warn!(%error, "runtime retirement refused");
                    return failure(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "unavailable",
                        "Runtime control is unavailable.",
                    );
                }
            }
        }
    };
    let mut receipt = RuntimeControlReceipt {
        version: RUNTIME_CONTROL_VERSION,
        node_did: state.node_did,
        command_nonce: command.nonce,
        command_digest,
        build,
        capabilities: current_capabilities(),
        replicated_schema: state.replicated_schema.get().cloned(),
        lifecycle,
        retiring,
        disposition,
        observed_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        signature: Vec::new(),
    };
    if let Err(error) = gents_store::service::sign_control_receipt(signer, &mut receipt).await {
        tracing::warn!(%error, "runtime control receipt unavailable");
        return failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "outcomeUnknown",
            "The runtime control outcome could not be confirmed. Inspect the runtime again.",
        );
    }
    Json(receipt).into_response()
}

fn failure(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(serde_json::json!({ "code": code, "error": message })),
    )
        .into_response()
}
