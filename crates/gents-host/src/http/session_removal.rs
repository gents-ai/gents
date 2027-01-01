use std::time::{SystemTime, UNIX_EPOCH};

use axum::{extract::State, http::HeaderMap, http::StatusCode, response::Response, Json};
use defra_http::ExtractIdentity;
use gents_protocol::operations::session::{RetentionPlanInput, SessionRemovalInput};

use super::{
    access::failure,
    p2p_registry::runtime_node_access,
    router::RuntimeHttpState,
    session_access::{operation_access, refusal, success},
};

pub async fn remove(
    State(state): State<RuntimeHttpState>,
    identity: ExtractIdentity,
    headers: HeaderMap,
    Json(input): Json<SessionRemovalInput>,
) -> Response {
    let caller = match operation_access(&state, &identity, &headers, &input.node_did) {
        Ok(access) => access,
        Err(response) => return *response,
    };
    let node = match runtime_node_access(&state) {
        Ok((_, access)) => access,
        Err(response) => return *response,
    };
    let _one_at_a_time = state.session_removal.lock().await;
    // The age is judged by this clock, so a caller's wrong clock removes nothing.
    let Ok(now) = SystemTime::now().duration_since(UNIX_EPOCH) else {
        return failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "The clock of this machine is wrong.",
        );
    };
    let plan = RetentionPlanInput {
        node_did: input.node_did,
        older_than_secs: input.older_than_secs,
        now: now.as_secs(),
        include_kept: true,
    };
    match gents_session::operations::removal::remove_closed(
        &caller,
        &node,
        &plan,
        &input.session_ids,
    )
    .await
    {
        Ok(removal) => success(removal),
        Err(error) => refusal(error),
    }
}

#[cfg(test)]
#[path = "session_removal_tests.rs"]
mod tests;
