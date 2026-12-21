use axum::{
    extract::State,
    http::{header, HeaderMap, StatusCode},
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
    headers: HeaderMap,
    Json(command): Json<RuntimeControlCommand>,
) -> Response {
    let mut response = control(state, identity, headers, command).await;
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    response
}

async fn control(
    state: RuntimeHttpState,
    identity: ExtractIdentity,
    headers: HeaderMap,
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
    let node_operator = identity
        .did()
        .is_some_and(|actor| actor.as_ref() == state.node_did);
    if matches!(command.operation, RuntimeOperation::Retire { .. }) && !node_operator {
        return failure(
            StatusCode::FORBIDDEN,
            "operatorRequired",
            "Runtime operator authorization is required.",
        );
    }
    let Some(runtime) = state.activation_runtime.get() else {
        return failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "starting",
            "The runtime is still starting.",
        );
    };
    if runtime.node_did() != state.node_did {
        return failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "The runtime identity is unavailable.",
        );
    }
    let signer = runtime.runtime_node().identity.clone();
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
    let mut lifecycle = state.serve_lifecycle.current();
    let admission = runtime.service_admission();
    let mut retiring = match admission.is_retiring() {
        Ok(retiring) => retiring,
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
        RuntimeOperation::RecyclePackServices { plugin } => {
            let recycle_authorized = node_operator
                || crate::http::private_reader::authorize_private_reader(
                    &state, &identity, &headers,
                )
                .await
                .is_ok();
            lifecycle = state.serve_lifecycle.current();
            let work_guard = if recycle_authorized {
                match admission.admit() {
                    Ok(guard) => {
                        retiring = false;
                        Some(guard)
                    }
                    Err(gents_store::service::RetirementError::Stopping) => {
                        retiring = true;
                        None
                    }
                    Err(error) => {
                        tracing::warn!(%error, "runtime admission unavailable during recycle");
                        return failure(
                            StatusCode::SERVICE_UNAVAILABLE,
                            "unavailable",
                            "Runtime control is unavailable.",
                        );
                    }
                }
            } else {
                None
            };
            match control_recycle_decision(
                recycle_authorized,
                lifecycle == ServeLifecycle::Ready,
                retiring,
            ) {
                ControlRecycleAction::RejectUnauthorized => {
                    return failure(
                        StatusCode::FORBIDDEN,
                        "operatorRequired",
                        "Runtime operator authorization is required.",
                    );
                }
                ControlRecycleAction::RejectStopping => Disposition::Stopping,
                ControlRecycleAction::RejectStarting => Disposition::Starting,
                ControlRecycleAction::Recycle => {
                    let recycled = runtime.recycle_pack_services(plugin.as_deref()).await;
                    drop(work_guard);
                    tracing::info!(
                        recycled,
                        plugin = plugin.as_deref().unwrap_or("*"),
                        "recycled pack-owned native services via operator runtime control"
                    );
                    Disposition::Recycled
                }
            }
        }
        RuntimeOperation::Retire { expected_build } if expected_build != &build => {
            Disposition::BuildChanged
        }
        _ if retiring => Disposition::Stopping,
        RuntimeOperation::Observe if lifecycle != ServeLifecycle::Ready => Disposition::Starting,
        RuntimeOperation::Observe => Disposition::Observed,
        RuntimeOperation::Retire { .. } => {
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
        node_did: state.node_did.clone(),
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
    if let Err(error) =
        gents_store::service::sign_control_receipt(signer.as_ref(), &mut receipt).await
    {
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

/// Lean: `ToolPolicy.PluginServiceLifecycle.ControlRecycleAction`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum ControlRecycleAction {
    Recycle,
    RejectUnauthorized,
    RejectStarting,
    RejectStopping,
}

/// Lean: `ToolPolicy.PluginServiceLifecycle.controlRecycleDecision`.
fn control_recycle_decision(
    operator_authorized: bool,
    ready: bool,
    retiring: bool,
) -> ControlRecycleAction {
    if !operator_authorized {
        ControlRecycleAction::RejectUnauthorized
    } else if retiring {
        ControlRecycleAction::RejectStopping
    } else if !ready {
        ControlRecycleAction::RejectStarting
    } else {
        ControlRecycleAction::Recycle
    }
}

#[cfg(test)]
mod conformance {
    use super::{control_recycle_decision, ControlRecycleAction};

    #[test]
    fn control_recycle_decision_conforms_to_lean() {
        gents_lean_vocab::families::tool_policy_plugin_service_lifecycle_control_recycle_decision::replay::<
            ControlRecycleAction,
        >(|i| control_recycle_decision(i.operator_authorized, i.ready, i.retiring));
    }
}
