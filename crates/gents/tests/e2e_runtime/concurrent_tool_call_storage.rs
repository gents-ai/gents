use gents::runtime::agent::DocumentRuntimeOptions;
use gents::test_support::running_runtime::{AgentRuntimeHome, BootedRuntime};
use gents_documents::{BashMode, BashTools, HostTools, Tools};
use gents_inference::test_support::scripted_backend::{
    ScriptedBackend, StreamChunk, StreamPlan, StreamResponse,
};
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_protocol::tool_call::ToolCallState;
use gents_store::graphql::escape_graphql_string;
use gents_store::test_support::rows_when;
use gents_tools::surface::ToolCeiling;
use serde_json::{json, Value};

const SESSIONS: usize = 8;
const CALLS: usize = 6;

#[nuclei::test(threads = 4)]
async fn sessions_of_one_agent_store_tool_calls_together() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("input.txt");
    std::fs::write(&file, "x".repeat(SESSIONS * CALLS + 1)).unwrap();
    let path = file.display().to_string();
    let plans = (0..SESSIONS)
        .map(|session| {
            let marker = format!("concurrent-storage-[{session}]");
            let mut responses = (0..CALLS)
                .map(|round| {
                    let n = round + session * CALLS + 1;
                    StreamResponse::streams(
                        marker.clone(),
                        vec![StreamChunk::tool_call(
                            format!("call-{session}-{round}"),
                            "process",
                            json!({"argv":["spawn","bash"],"options":{"arguments":{"command":"head","args":["-c",n.to_string(),path]}}})
                                .to_string(),
                        )],
                    )
                })
                .collect::<Vec<_>>();
            responses.push(StreamResponse::completes(marker.clone(), ["done"]));
            StreamPlan::new(marker, responses)
        })
        .collect();
    let backend = ScriptedBackend::start_with_plans("default", plans).unwrap();
    let home = AgentRuntimeHome::start_with_wire_api(
        "concurrent-storage",
        None,
        backend.endpoint(),
        SESSIONS as i64,
        gents_inference::backends::registry::HEALTHY_PROBE_STATUS,
        Some(gents_loop::openai_wire::OpenAiWireApi::Responses),
    )
    .await;
    crate::support::fixtures::configure_agent_tools_as(
        &home.home.user_access,
        home.home.node_did(),
        &home.binding.agent_did,
        None,
        Tools {
            tools_id: "storage-tools".into(),
            node_did: home.home.node_did().into(),
            host: Some(HostTools {
                root: Some(root.path().display().to_string()),
                bash: Some(BashTools {
                    mode: BashMode::ReadOnly,
                    background_enabled: true,
                    read_only_commands: Some(vec!["head".into()]),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        },
        Vec::new(),
    )
    .await;
    let runtime = BootedRuntime::boot(
        &home,
        DocumentRuntimeOptions {
            tool_ceiling: ToolCeiling::readonly_at(root.path()),
            ..Default::default()
        },
    )
    .await;
    let mut docs = Vec::new();
    for session in 0..SESSIONS {
        docs.push(
            home.submit_request(
                &home.binding.agent_did,
                &format!("storage-request-{session}"),
                &format!("storage-session-{session}"),
                &format!("concurrent-storage-[{session}]"),
            )
            .await,
        );
    }
    let access = home.agent_access();
    for doc in &docs {
        let state = crate::support::interrupt::wait_for_request_terminal_state(&access, doc).await;
        let snapshot = crate::support::snapshots::fetch_request_snapshot(&access, doc).await;
        assert_eq!(
            state,
            RequestLifecycleState::Completed,
            "{:?}",
            snapshot.failure_reason
        );
        let escaped = escape_graphql_string(doc);
        let query = format!(
            r#"{{ AgentToolCall(filter: {{request_doc_id: {{_eq: "{escaped}"}}}}) {{ _docID tool_name lifecycle_state tool_failure_class }} }}"#
        );
        let stored = rows_when(&access, "AgentToolCall", &query, |data: &Value| {
            data["AgentToolCall"].as_array().is_some_and(|rows| {
                let any_failed = rows.iter().any(|row| {
                    matches!(
                        ToolCallState::from_persisted(row["lifecycle_state"].as_str().unwrap()),
                        Some(
                            ToolCallState::Failed
                                | ToolCallState::Cancelled
                                | ToolCallState::TimedOut
                        )
                    )
                });
                any_failed
                    || (rows.len() == 2 * CALLS
                        && rows.iter().all(|row| {
                            ToolCallState::from_persisted(row["lifecycle_state"].as_str().unwrap())
                                == Some(ToolCallState::Completed)
                        }))
            })
        })
        .await;
        let rows = stored["AgentToolCall"].as_array().unwrap();
        assert_eq!(
            rows.len(),
            2 * CALLS,
            "expected {} completed tool calls, got {rows:?}",
            2 * CALLS
        );
        assert!(
            rows.iter().all(|row| {
                ToolCallState::from_persisted(row["lifecycle_state"].as_str().unwrap())
                    == Some(ToolCallState::Completed)
            }),
            "every tool call must complete, got {rows:?}"
        );
    }
    runtime.shutdown().await.unwrap();
    backend.shutdown().await;
}
