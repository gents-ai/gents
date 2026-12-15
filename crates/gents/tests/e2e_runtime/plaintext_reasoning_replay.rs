use gents::test_support::running_runtime::{AgentRuntimeHome, BootedRuntime};
use gents_inference::backends::registry::HEALTHY_PROBE_STATUS;
use gents_inference::test_support::scripted_backend::{
    ScriptedBackend, StreamChunk, StreamPlan, StreamResponse,
};
use gents_protocol::operations::inference::{DocumentWrite, InferenceDocument, WriteMode};
use serde_json::{json, Value};

use crate::support::live_inference::{request_terminal_rows, terminal_assistant_answer};

const BACKEND: &str = "vllm-plaintext-replay";
const FIRST: &str = "first reasoning fragment";
const SECOND: &str = "second reasoning fragment";

#[nuclei::test(threads = 2)]
async fn opted_in_vllm_replays_plaintext_for_tool_continuations_in_one_request() {
    let marker = "scripted tool continuations";
    let next_marker = "next authored request";
    let backend = ScriptedBackend::start_with_plans(
        "default",
        vec![
            StreamPlan::current_authored_user(
                marker,
                vec![
                    StreamResponse::streams(
                        marker,
                        vec![
                            StreamChunk::vllm_reasoning("first reasoning "),
                            StreamChunk::vllm_reasoning("fragment"),
                            StreamChunk::tool_call(
                                "call-first",
                                "sessions",
                                r#"{"argv":["help","list"]}"#,
                            ),
                        ],
                    ),
                    StreamResponse::streams(
                        marker,
                        vec![
                            StreamChunk::reasoning(SECOND),
                            StreamChunk::tool_call(
                                "call-second",
                                "sessions",
                                r#"{"argv":["help","count"]}"#,
                            ),
                        ],
                    ),
                    StreamResponse::streams(
                        marker,
                        vec![
                            StreamChunk::reasoning("final private reasoning"),
                            StreamChunk::text("Done."),
                        ],
                    ),
                ],
            ),
            StreamPlan::current_authored_user(
                next_marker,
                vec![StreamResponse::completes(next_marker, ["Next."])],
            ),
        ],
    )
    .unwrap();
    let home = AgentRuntimeHome::start(
        BACKEND,
        Some(BACKEND),
        backend.endpoint(),
        1,
        HEALTHY_PROBE_STATUS,
    )
    .await;
    configure_replay(&home, backend.endpoint()).await;
    let runtime = BootedRuntime::boot(&home, Default::default()).await;
    let access = home.agent_access();
    for (request, input, answer) in [
        ("tool-continuation", marker, "Done."),
        ("next-request", next_marker, "Next."),
    ] {
        home.submit_request(&home.binding.agent_did, request, "replay-session", input)
            .await;
        let rows = request_terminal_rows(&access, request).await;
        assert_eq!(
            rows["AgentRequest"][0]["lifecycle_state"], "completed",
            "{rows:#}"
        );
        assert_eq!(terminal_assistant_answer(&access, request).await, answer);
    }

    let bodies = backend.observed_turn_completion_bodies();
    let [initial, first, second, later] = bodies.as_slice() else {
        panic!("expected four Chat Completions requests: {bodies:#?}");
    };
    assert_eq!(assistant_reasoning(initial), vec![]);
    assert_eq!(assistant_reasoning(first), vec![("call-first", FIRST)]);
    assert_eq!(
        assistant_reasoning(second),
        vec![("call-first", FIRST), ("call-second", SECOND)]
    );
    assert_eq!(
        assistant_reasoning(later),
        vec![
            ("call-first", FIRST),
            ("call-second", SECOND),
            ("Done.", "final private reasoning"),
        ]
    );
    assert!(later["messages"].as_array().unwrap().iter().any(|message| {
        message["role"] == "assistant" && message["tool_calls"][0]["id"] == "call-first"
    }));
    runtime.shutdown().await.unwrap();
}

fn assistant_reasoning(body: &Value) -> Vec<(&str, &str)> {
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|message| {
            let reasoning = message["reasoning"].as_str()?;
            assert_eq!(message["role"], "assistant");
            let label = message["tool_calls"][0]["id"]
                .as_str()
                .or_else(|| message["content"][0]["text"].as_str())
                .unwrap_or_else(|| {
                    panic!("expected tool call or text alongside reasoning: {message}")
                });
            Some((label, reasoning))
        })
        .collect()
}

async fn configure_replay(home: &AgentRuntimeHome, endpoint: &str) {
    let node = home.home.node_did();
    let documents = [
        (
            InferenceDocument::Backend,
            json!({
                "node_did": node, "backend_id": BACKEND, "name": BACKEND, "provider_kind": "Vllm",
                "endpoint": endpoint, "max_concurrent": 1, "auth": {"kind": "unauthenticated"},
            }),
        ),
        (
            InferenceDocument::Profile,
            json!({
                "node_did": node, "profile_id": format!("{}:inference", home.binding.agent_did),
                "backend_id": BACKEND, "model_name": "default", "replay_plaintext_reasoning": true,
            }),
        ),
    ];
    for (document, patch) in documents {
        let (node, write) =
            DocumentWrite::from_document(document, &patch, WriteMode::Update).unwrap();
        let receipt = gents_inference::operations::write(&home.home.user_access, &node, &write)
            .await
            .unwrap();
        assert!(receipt.committed);
    }
}
