use super::support::*;
use crate::test_support::running_runtime::{AgentRuntimeHome, BootedRuntime};
use gents_documents::{DesiredStateApplyDocument, DesiredStateApplyPlan};
use gents_inference::test_support::scripted_backend::{
    ScriptedBackend, StreamPlan, StreamResponse,
};
use gents_store::collection::Collection;
use gents_store::test_support::read_when_changed;
use gents_store::test_support::snapshot_reader::SnapshotReader as _;
use serde_json::json;

async fn apply_plan(home: &AgentRuntimeHome, documents: Vec<(Collection, serde_json::Value)>) {
    let plan = DesiredStateApplyPlan::new(
        documents
            .into_iter()
            .map(|(collection, value)| DesiredStateApplyDocument {
                collection,
                add: value.clone(),
                update: value,
            })
            .collect(),
    )
    .unwrap();
    home.home
        .user_access
        .transact_signed_conflict_rebuild("test.in_flight_profile_switch.apply", |txn| {
            let plan = &plan;
            Box::pin(async move {
                gents_documents::apply_desired_state_plan(
                    txn,
                    plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
            })
        })
        .await
        .unwrap();
}

async fn wait_for_request_state(
    home: &AgentRuntimeHome,
    request_id: &str,
    expected_state: &str,
) -> serde_json::Value {
    let escaped = gents_store::graphql::escape_graphql_string(request_id);
    read_when_changed(
        &home.home.user_access,
        "AgentRequest",
        &format!("request {request_id} reaches {expected_state}"),
        async || {
            let data = home
                .home
                .user_access
                .read_data(&format!(
                    r#"{{ AgentRequest(filter: {{ request_id: {{ _eq: "{escaped}" }} }}, limit: 1) {{ lifecycle_state failure_reason end_reason }} }}"#
                ))
                .await;
            let row = data["AgentRequest"]
                .as_array()
                .and_then(|rows| rows.first())
                .cloned()
                .unwrap_or(serde_json::Value::Null);
            if row["lifecycle_state"].as_str() == Some(expected_state) {
                Ok(row)
            } else {
                Err(row.to_string())
            }
        },
    )
    .await
}

fn assert_no_failure(row: &serde_json::Value, context: &str) {
    assert!(
        row["failure_reason"].as_str().is_none_or(str::is_empty),
        "{context}: {row}"
    );
}

fn agent_document(
    home: &AgentRuntimeHome,
    profile_id: &str,
    enabled: bool,
) -> (Collection, serde_json::Value) {
    let node_did = home.home.node_did();
    let agent_did = home.binding.agent_did.as_str();
    (
        Collection::Agent,
        json!({
            "node_did": node_did,
            "agent_did": agent_did,
            "creation_nonce": home.binding.creation_nonce,
            "context_id": format!("{agent_did}:context"),
            "inference_profile_id": profile_id,
            "enabled": enabled,
        }),
    )
}

/// While a request is held in Turn 0 on `max_turns = 2`, `config apply` creates
/// a new `InferenceProfile` and `InferenceExecution` (`max_turns = 4`, same
/// backend and model) and points the Agent at them, revoking `selected_by` on
/// the old profile. Releasing the held call before waiting for reconcile lets
/// the executor race the control watcher, adopt the new profile's `max_turns`
/// at the Turn 1 boundary, and complete cleanly.
#[nuclei::test]
async fn switching_profile_during_held_call_adopts_new_profile_at_turn_boundary_and_completes() {
    const REQUEST: &str = "profile-switch-adopt-request";
    let backend = ScriptedBackend::start_with_plans(
        "default",
        vec![StreamPlan::new(
            REQUEST,
            vec![
                StreamResponse::tool_call("call-adopt-1", "discover_tools", "{}"),
                StreamResponse::text("completed after profile switch"),
            ],
        )],
    )
    .unwrap();
    let held = backend.hold(REQUEST);
    let home = AgentRuntimeHome::start(
        "profile-switch-adopt",
        None,
        backend.endpoint(),
        2,
        gents_inference::backends::registry::HEALTHY_PROBE_STATUS,
    )
    .await;
    let node_did = home.home.node_did().to_owned();
    let agent_did = home.agent.did().to_owned();
    let backend_id = format!("{agent_did}:backend");

    // Start with an explicit InferenceExecution that limits the agent to 2 turns
    // so Turn 0 is a normal turn and Turn 1 would be the wrap-up turn unless the
    // replacement profile's `max_turns = 4` is adopted at the turn boundary.
    apply_plan(
        &home,
        vec![
            (
                Collection::InferenceExecution,
                json!({
                    "node_did": node_did,
                    "execution_id": "exec-initial",
                    "max_turns": 2,
                }),
            ),
            (
                Collection::InferenceProfile,
                json!({
                    "node_did": node_did,
                    "profile_id": format!("{agent_did}:inference"),
                    "backend_id": backend_id,
                    "model_name": "default",
                    "execution_id": "exec-initial",
                }),
            ),
        ],
    )
    .await;

    let runtime = BootedRuntime::boot(
        &home,
        crate::runtime::agent::DocumentRuntimeOptions {
            tool_ceiling: ToolCeiling::meta_only(),
            ..Default::default()
        },
    )
    .await;
    let initial_generation = runtime
        .readiness()
        .await
        .expect("ready runtime has readiness")
        .active_generation;

    home.submit_request(&agent_did, REQUEST, "profile-switch-adopt-session", REQUEST)
        .await;
    held.entered().await;

    // Apply a brand-new InferenceProfile + InferenceExecution (`max_turns = 4`,
    // same backend & model), revoking `selected_by` on the old profile while
    // Turn 0 is still in flight.
    apply_plan(
        &home,
        vec![
            (
                Collection::InferenceExecution,
                json!({
                    "node_did": node_did,
                    "execution_id": "exec-switched",
                    "max_turns": 4,
                }),
            ),
            (
                Collection::InferenceProfile,
                json!({
                    "node_did": node_did,
                    "profile_id": "profile-switched",
                    "backend_id": backend_id,
                    "model_name": "default",
                    "execution_id": "exec-switched",
                }),
            ),
            agent_document(&home, "profile-switched", true),
        ],
    )
    .await;

    // Release immediately so the executor's Turn 1 boundary races with the
    // control watcher reconciling the new generation.
    held.release();

    let row = wait_for_request_state(&home, REQUEST, "completed").await;
    assert_no_failure(&row, "switched request must complete without error");
    assert_ne!(
        row["end_reason"].as_str(),
        Some("turn_budget"),
        "Turn 1 must run as a normal turn under the adopted max_turns=4, not as the wrap-up of max_turns=2: {row}"
    );
    assert_eq!(
        backend.observed_completion_requests(),
        2,
        "Turn 0 (tool call) and Turn 1 (final text after adopting max_turns=4) must both run"
    );
    let active_generation = runtime
        .readiness_when("switched profile generation is active", |snapshot| {
            snapshot.active_generation > initial_generation
        })
        .await
        .active_generation;
    assert!(active_generation > initial_generation);

    runtime.shutdown().await.unwrap();
    home.home.node.shutdown().await.unwrap();
}

/// Switching the Agent's profile to a different model while a multi-turn
/// request is held in Turn 0 revokes `selected_by` on the old profile. Turn 0
/// finishes without failing; at Turn 1, rather than substituting the new
/// profile's visibility to send fresh input to the revoked model, the request
/// pauses cleanly (`WaitKind::Configuration`) and resumes on the reconciled
/// `"next-model"` generation to completion.
#[nuclei::test]
async fn switching_to_different_model_profile_during_held_call_pauses_and_resumes_on_new_model() {
    const REQUEST: &str = "profile-switch-drain-request";
    const FOLLOWUP: &str = "profile-switch-drain-followup";
    let backend = ScriptedBackend::builder("default")
        .models(&["default", "next-model"])
        .plans(vec![
            StreamPlan::new(
                REQUEST,
                vec![
                    StreamResponse::tool_call("call-drain-1", "discover_tools", "{}"),
                    StreamResponse::text("resumed on next model"),
                ],
            ),
            StreamPlan::new(FOLLOWUP, vec![StreamResponse::text("ran on next model")]),
        ])
        .start()
        .unwrap();
    let held = backend.hold(REQUEST);
    let home = AgentRuntimeHome::start(
        "profile-switch-drain",
        None,
        backend.endpoint(),
        2,
        gents_inference::backends::registry::HEALTHY_PROBE_STATUS,
    )
    .await;
    let node_did = home.home.node_did().to_owned();
    let agent_did = home.agent.did().to_owned();
    let backend_id = format!("{agent_did}:backend");

    let runtime = BootedRuntime::boot(
        &home,
        crate::runtime::agent::DocumentRuntimeOptions {
            tool_ceiling: ToolCeiling::meta_only(),
            ..Default::default()
        },
    )
    .await;
    let initial_generation = runtime
        .readiness()
        .await
        .expect("ready runtime has readiness")
        .active_generation;

    home.submit_request(&agent_did, REQUEST, "profile-switch-drain-session", REQUEST)
        .await;
    held.entered().await;

    apply_plan(
        &home,
        vec![
            (
                Collection::InferenceProfile,
                json!({
                    "node_did": node_did,
                    "profile_id": "profile-next-model",
                    "backend_id": backend_id,
                    "model_name": "next-model",
                }),
            ),
            agent_document(&home, "profile-next-model", true),
        ],
    )
    .await;

    runtime
        .readiness_when("next-model generation is active and routed", |snapshot| {
            snapshot.active_generation > initial_generation
                && snapshot.router_generation == snapshot.active_generation
        })
        .await;

    held.release();
    let completed = wait_for_request_state(&home, REQUEST, "completed").await;
    assert_no_failure(
        &completed,
        "incompatible profile switch must pause and resume without failing",
    );

    home.submit_request(
        &agent_did,
        FOLLOWUP,
        "profile-switch-drain-followup-session",
        FOLLOWUP,
    )
    .await;
    let followup_completed = wait_for_request_state(&home, FOLLOWUP, "completed").await;
    assert_no_failure(&followup_completed, "followup request must complete");

    let models: Vec<String> = backend
        .observed_completion_bodies()
        .into_iter()
        .filter_map(|body| body["model"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(
        models,
        vec![
            "default".to_owned(),
            "next-model".to_owned(),
            "next-model".to_owned()
        ],
        "Turn 0 completes on the admitted model without failing, Turn 1 pauses off the revoked profile and resumes on next-model, and followup uses next-model"
    );

    runtime.shutdown().await.unwrap();
    home.home.node.shutdown().await.unwrap();
}

/// When the selected provider configuration genuinely becomes unavailable
/// while a request is in flight (superseded selection revoked and the Agent
/// cannot run in the active generation), the request pauses in the resumable
/// `waitingForBackend` state rather than failing, and resumes to completion
/// once a valid configuration is restored.
#[nuclei::test]
async fn genuinely_unavailable_profile_pauses_in_flight_request_and_resumes_when_restored() {
    const REQUEST: &str = "profile-unavailable-pause-request";
    let backend = ScriptedBackend::start_with_plans(
        "default",
        vec![StreamPlan::new(
            REQUEST,
            vec![
                StreamResponse::tool_call("call-pause-1", "discover_tools", "{}"),
                StreamResponse::text("resumed after config restored"),
            ],
        )],
    )
    .unwrap();
    let held = backend.hold(REQUEST);
    let home = AgentRuntimeHome::start(
        "profile-unavailable-pause",
        None,
        backend.endpoint(),
        2,
        gents_inference::backends::registry::HEALTHY_PROBE_STATUS,
    )
    .await;
    let node_did = home.home.node_did().to_owned();
    let agent_did = home.agent.did().to_owned();
    let backend_id = format!("{agent_did}:backend");

    let runtime = BootedRuntime::boot(
        &home,
        crate::runtime::agent::DocumentRuntimeOptions {
            tool_ceiling: ToolCeiling::meta_only(),
            ..Default::default()
        },
    )
    .await;
    let initial_generation = runtime
        .readiness()
        .await
        .expect("ready runtime has readiness")
        .active_generation;

    home.submit_request(
        &agent_did,
        REQUEST,
        "profile-unavailable-pause-session",
        REQUEST,
    )
    .await;
    held.entered().await;

    // Revoke the admitted profile's `selected_by` by pointing the Agent at a
    // profile whose backend is disabled so the replacement generation cannot
    // run the Agent (`Publication::Unavailable`) while the Agent keeps its
    // own execution identity.
    apply_plan(
        &home,
        vec![
            (
                Collection::InferenceBackend,
                json!({
                    "node_did": node_did,
                    "backend_id": "backend-disabled",
                    "name": "Disabled backend",
                    "provider_kind": "OpenAiCompatible",
                    "endpoint": backend.endpoint(),
                    "enabled": false,
                    "auth": {"kind": "unauthenticated"},
                }),
            ),
            (
                Collection::InferenceProfile,
                json!({
                    "node_did": node_did,
                    "profile_id": "profile-unavailable",
                    "backend_id": "backend-disabled",
                    "model_name": "default",
                }),
            ),
            agent_document(&home, "profile-unavailable", true),
        ],
    )
    .await;

    let unavailable_generation = runtime
        .readiness_when("unavailable generation is active and routed", |snapshot| {
            snapshot.active_generation > initial_generation
                && snapshot.router_generation == snapshot.active_generation
        })
        .await
        .active_generation;

    held.release();

    let parked = wait_for_request_state(&home, REQUEST, "waitingForBackend").await;
    assert_no_failure(&parked, "paused request must not record a failure");
    assert_eq!(
        backend.observed_completion_requests(),
        1,
        "Turn 1 must not dispatch while configuration is unavailable"
    );

    // Restore the Agent to a valid profile on its backend; the parked request
    // resumes on the new generation and completes.
    apply_plan(
        &home,
        vec![
            (
                Collection::InferenceProfile,
                json!({
                    "node_did": node_did,
                    "profile_id": "profile-restored",
                    "backend_id": backend_id,
                    "model_name": "default",
                }),
            ),
            agent_document(&home, "profile-restored", true),
        ],
    )
    .await;
    runtime
        .readiness_when("restored generation is active and routed", |snapshot| {
            snapshot.active_generation > unavailable_generation
                && snapshot.router_generation == snapshot.active_generation
        })
        .await;

    let completed = wait_for_request_state(&home, REQUEST, "completed").await;
    assert_no_failure(&completed, "resumed request must complete cleanly");
    assert_eq!(
        backend.observed_completion_requests(),
        2,
        "Turn 1 must dispatch once the configuration is restored"
    );

    runtime.shutdown().await.unwrap();
    home.home.node.shutdown().await.unwrap();
}

/// A configuration-paused request can resume on a brand-new healthy backend
/// once the operator points the Agent at a profile on that backend, without
/// being stuck behind ordinary backend-wait same-backend fencing.
#[nuclei::test]
async fn configuration_paused_request_resumes_on_new_healthy_backend() {
    const REQUEST: &str = "profile-pause-new-backend-request";
    let backend_a = ScriptedBackend::start_with_plans(
        "default",
        vec![StreamPlan::new(
            REQUEST,
            vec![StreamResponse::tool_call(
                "call-new-backend-1",
                "discover_tools",
                "{}",
            )],
        )],
    )
    .unwrap();
    let backend_b = ScriptedBackend::start_with_plans(
        "default",
        vec![StreamPlan::new(
            REQUEST,
            vec![StreamResponse::text("resumed on replacement backend B")],
        )],
    )
    .unwrap();
    let held = backend_a.hold(REQUEST);
    let home = AgentRuntimeHome::start(
        "profile-pause-new-backend",
        None,
        backend_a.endpoint(),
        2,
        gents_inference::backends::registry::HEALTHY_PROBE_STATUS,
    )
    .await;
    let node_did = home.home.node_did().to_owned();
    let agent_did = home.agent.did().to_owned();

    let runtime = BootedRuntime::boot(
        &home,
        crate::runtime::agent::DocumentRuntimeOptions {
            tool_ceiling: ToolCeiling::meta_only(),
            ..Default::default()
        },
    )
    .await;
    let initial_generation = runtime
        .readiness()
        .await
        .expect("ready runtime has readiness")
        .active_generation;

    home.submit_request(
        &agent_did,
        REQUEST,
        "profile-pause-new-backend-session",
        REQUEST,
    )
    .await;
    held.entered().await;

    // Point the Agent at a disabled backend so Turn 1 pauses with
    // `WaitKind::Configuration`.
    apply_plan(
        &home,
        vec![
            (
                Collection::InferenceBackend,
                json!({
                    "node_did": node_did,
                    "backend_id": "backend-disabled-a",
                    "name": "Disabled backend A",
                    "provider_kind": "OpenAiCompatible",
                    "endpoint": backend_a.endpoint(),
                    "enabled": false,
                    "auth": {"kind": "unauthenticated"},
                }),
            ),
            (
                Collection::InferenceProfile,
                json!({
                    "node_did": node_did,
                    "profile_id": "profile-disabled-a",
                    "backend_id": "backend-disabled-a",
                    "model_name": "default",
                }),
            ),
            agent_document(&home, "profile-disabled-a", true),
        ],
    )
    .await;
    let unavailable_generation = runtime
        .readiness_when("disabled backend generation is active", |snapshot| {
            snapshot.active_generation > initial_generation
                && snapshot.router_generation == snapshot.active_generation
        })
        .await
        .active_generation;

    held.release();

    let parked = wait_for_request_state(&home, REQUEST, "waitingForBackend").await;
    assert_no_failure(&parked, "paused request must not record a failure");

    // Now switch the Agent to a brand-new healthy backend B.
    apply_plan(
        &home,
        vec![
            (
                Collection::InferenceBackend,
                json!({
                    "node_did": node_did,
                    "backend_id": "backend-b",
                    "name": "Replacement backend B",
                    "provider_kind": "OpenAiCompatible",
                    "endpoint": backend_b.endpoint(),
                    "max_concurrent": 2,
                    "auth": {"kind": "unauthenticated"},
                }),
            ),
            (
                Collection::InferenceProfile,
                json!({
                    "node_did": node_did,
                    "profile_id": "profile-backend-b",
                    "backend_id": "backend-b",
                    "model_name": "default",
                }),
            ),
            agent_document(&home, "profile-backend-b", true),
        ],
    )
    .await;
    gents_inference::backends::registry::set_backend_probe_status_as(
        &home.home.node_access(),
        &node_did,
        "backend-b",
        gents_inference::backends::registry::HEALTHY_PROBE_STATUS,
    )
    .await
    .unwrap();
    runtime
        .readiness_when("backend B generation is active and routed", |snapshot| {
            snapshot.active_generation > unavailable_generation
                && snapshot.router_generation == snapshot.active_generation
                && snapshot.agents.iter().any(|agent| {
                    agent.agent_did == agent_did && agent.state == AgentReadinessState::Ready
                })
        })
        .await;

    let completed = wait_for_request_state(&home, REQUEST, "completed").await;
    assert_no_failure(&completed, "resumed request on backend B must complete");
    assert_eq!(backend_a.observed_completion_requests(), 1);
    assert_eq!(
        backend_b.observed_completion_requests(),
        1,
        "Turn 1 must resume and execute on replacement backend B"
    );

    runtime.shutdown().await.unwrap();
    home.home.node.shutdown().await.unwrap();
}

/// Switching the Agent's `AgentContext` (a retained non-inference document)
/// revokes `selected_by` on the old context while the running loop still holds
/// the old preamble. The in-flight request must NOT treat that as an inference
/// profile switch and dispatch Turn 1 with the revoked context; it pauses and
/// resumes on the reconciled generation with the new context.
#[nuclei::test]
async fn switching_retained_context_pauses_instead_of_dispatching_revoked_preamble() {
    const REQUEST: &str = "retained-context-switch-request";
    let backend = ScriptedBackend::start_with_plans(
        "default",
        vec![StreamPlan::new(
            REQUEST,
            vec![
                StreamResponse::tool_call("call-ctx-1", "discover_tools", "{}"),
                StreamResponse::text("resumed with replacement context"),
            ],
        )],
    )
    .unwrap();
    let held = backend.hold(REQUEST);
    let home = AgentRuntimeHome::start(
        "retained-context-switch",
        None,
        backend.endpoint(),
        2,
        gents_inference::backends::registry::HEALTHY_PROBE_STATUS,
    )
    .await;
    let node_did = home.home.node_did().to_owned();
    let agent_did = home.agent.did().to_owned();
    let profile_id = format!("{agent_did}:inference");

    let runtime = BootedRuntime::boot(
        &home,
        crate::runtime::agent::DocumentRuntimeOptions {
            tool_ceiling: ToolCeiling::meta_only(),
            ..Default::default()
        },
    )
    .await;
    let initial_generation = runtime
        .readiness()
        .await
        .expect("ready runtime has readiness")
        .active_generation;

    home.submit_request(&agent_did, REQUEST, "retained-context-session", REQUEST)
        .await;
    held.entered().await;

    // Point the Agent at a brand-new AgentContext with a distinct system
    // prompt while leaving its InferenceProfile intact, revoking `selected_by`
    // on the retained old AgentContext.
    apply_plan(
        &home,
        vec![
            (
                Collection::AgentContext,
                json!({
                    "node_did": node_did,
                    "context_id": "context-replacement",
                    "system_prompt": "REPLACEMENT_CONTEXT_MARKER",
                    "tools_id": format!("{agent_did}:tools"),
                }),
            ),
            (
                Collection::Agent,
                json!({
                    "node_did": node_did,
                    "agent_did": agent_did,
                    "creation_nonce": home.binding.creation_nonce,
                    "context_id": "context-replacement",
                    "inference_profile_id": profile_id,
                    "enabled": true,
                }),
            ),
        ],
    )
    .await;
    runtime
        .readiness_when("replacement context generation is active", |snapshot| {
            snapshot.active_generation > initial_generation
                && snapshot.router_generation == snapshot.active_generation
        })
        .await;

    held.release();

    let completed = wait_for_request_state(&home, REQUEST, "completed").await;
    assert_no_failure(
        &completed,
        "paused retained-context request must resume on the new generation and complete",
    );
    let bodies = backend.observed_completion_bodies();
    assert_eq!(bodies.len(), 2);
    let turn_1_serialized = bodies[1].to_string();
    assert!(
        turn_1_serialized.contains("REPLACEMENT_CONTEXT_MARKER"),
        "Turn 1 must not dispatch with the revoked old preamble; it must resume on the replacement context: {turn_1_serialized}"
    );

    runtime.shutdown().await.unwrap();
    home.home.node.shutdown().await.unwrap();
}
