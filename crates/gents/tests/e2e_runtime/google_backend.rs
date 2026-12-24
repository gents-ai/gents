//! A Google AI Ultra backend through the running runtime, signed in with a
//! stored Google account.

use gents::runtime::agent::DocumentRuntimeOptions;
use gents::test_support::running_runtime::{AgentRuntimeHome, BootedRuntime, ProviderWire};
use gents_inference::test_support::scripted_backend::{
    ScriptedBackend, StreamChunk, StreamPlan, StreamResponse,
};
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_protocol::tool_names::SESSION_HISTORY_TOOL_NAME;
use serde_json::Value;

use crate::support::interrupt::wait_for_request_terminal_state;

fn steps<'a>(body: &'a Value, kind: &str) -> Vec<&'a Value> {
    body["input"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|step| step["type"] == kind)
        .collect()
}

#[nuclei::test(threads = 2)]
async fn a_google_backend_answers_a_turn_with_a_tool_call() {
    let backend = ScriptedBackend::start_with_plans(
        "default",
        vec![StreamPlan::new(
            "",
            vec![
                StreamResponse::streams(
                    "google-tool",
                    vec![
                        StreamChunk::reasoning("checking"),
                        StreamChunk::tool_call(
                            "call-sessions",
                            SESSION_HISTORY_TOOL_NAME,
                            r#"{"argv":["count"]}"#,
                        ),
                    ],
                ),
                StreamResponse::text("done"),
            ],
        )],
    )
    .unwrap();
    let home =
        AgentRuntimeHome::start_on("google-tool-turn", backend.endpoint(), ProviderWire::Google)
            .await;
    let runtime = BootedRuntime::boot(&home, DocumentRuntimeOptions::default()).await;
    let request = home
        .submit_request(
            &home.binding.agent_did,
            "google-turn",
            "google",
            "How many sessions are there?",
        )
        .await;
    assert_eq!(
        wait_for_request_terminal_state(&home.agent_access(), &request).await,
        RequestLifecycleState::Completed
    );

    let bodies = backend.observed_turn_completion_bodies();
    assert_eq!(bodies.len(), 2, "{bodies:#?}");
    assert!(
        bodies[0]["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|tool| tool["name"] == SESSION_HISTORY_TOOL_NAME),
        "the tool is offered: {}",
        bodies[0]["tools"]
    );
    let thoughts = steps(&bodies[1], "thought");
    assert!(
        thoughts
            .iter()
            .any(|thought| thought["signature"] == "scripted"),
        "the signed thought is replayed: {thoughts:?}"
    );
    assert_eq!(steps(&bodies[1], "function_call")[0]["id"], "call-sessions");
    assert_eq!(
        steps(&bodies[1], "function_result")[0]["call_id"],
        "call-sessions"
    );
    for recorded in backend
        .recorded_requests()
        .iter()
        .filter(|recorded| recorded.method == "POST")
    {
        assert_eq!(recorded.path, "/v1/interactions:createPerUserQuota");
        assert_eq!(
            recorded.headers.get("authorization").map(String::as_str),
            Some("Bearer scripted-google-access")
        );
    }
    runtime.shutdown().await.unwrap();
}
