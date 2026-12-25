use gents::test_support::running_runtime::{AgentRuntimeHome, BootedRuntime};
use gents::DocumentRuntimeOptions;
use gents_inference::test_support::scripted_backend::{ScriptedBackend, StreamScript};
use gents_loop::tool::ToolCallEnvelope;
use gents_protocol::node_readiness::{AgentReadinessState, NodeReadinessProcessState};
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_store::identity::NodeIdentity as _;
use gents_store::test_support::rows_when;
use gents_tools::native::build_session_history_tool;
use serde_json::{json, Value};

use crate::support::interrupt::wait_for_request_terminal_state;

const MODEL: &str = "default";
const SESSION_ID: &str = "e2e-live-session-search-index";

#[nuclei::test]
async fn background_indexer_indexes_live_native_turns_contiguously() {
    let backend = ScriptedBackend::start(
        MODEL,
        vec![
            StreamScript::completes(
                "raft election panic",
                ["The Raft election watchdog fired before snapshot replay completed."],
            ),
            StreamScript::completes(
                "watchdog fix",
                ["We gated the election watchdog timer on snapshotApplied."],
            ),
        ],
    )
    .expect("mock backend");

    let home = AgentRuntimeHome::start(
        "live-session-search-index",
        None,
        backend.endpoint(),
        2,
        gents_inference::backends::registry::HEALTHY_PROBE_STATUS,
    )
    .await;
    let agent_did = home.agent.did().to_owned();
    let node_did = home.home.node_did().to_owned();

    let runtime = BootedRuntime::boot(&home, DocumentRuntimeOptions::default()).await;
    runtime
        .readiness_when("fixture agent is ready", |snapshot| {
            snapshot.process_state == NodeReadinessProcessState::Ready
                && snapshot.agents.iter().any(|entry| {
                    entry.agent_did == agent_did && entry.state == AgentReadinessState::Ready
                })
        })
        .await;

    // Turn 1: submit and await Completed; background SessionSearchIndexer wakes automatically.
    let first = home
        .submit_request(
            &agent_did,
            "req-live-idx-1",
            SESSION_ID,
            "Explain why the raft election panic happened on cold restart",
        )
        .await;
    assert_eq!(
        wait_for_request_terminal_state(&home.home.user_access, &first).await,
        RequestLifecycleState::Completed
    );

    let chunk_query = format!(
        r#"{{ SessionSearchChunk(filter: {{ session_id: {{ _eq: "{SESSION_ID}" }} }}, order: [{{ chunk_index: ASC }}]) {{ _docID chunk_index turn_start turn_end text parent_linked }} }}"#
    );
    let data_after_turn_1 = rows_when(
        &home.home.user_access,
        "SessionSearchChunk",
        &chunk_query,
        |data| {
            data.get("SessionSearchChunk")
                .and_then(Value::as_array)
                .is_some_and(|rows| !rows.is_empty())
        },
    )
    .await;
    let after_turn_1 = data_after_turn_1["SessionSearchChunk"]
        .as_array()
        .expect("SessionSearchChunk array");
    assert_eq!(after_turn_1.len(), 1);
    assert_eq!(after_turn_1[0]["chunk_index"], 1);
    assert_eq!(after_turn_1[0]["parent_linked"], true);
    let first_turn_end = after_turn_1[0]["turn_end"].as_i64().expect("turn_end");
    assert!(
        first_turn_end >= 2,
        "expected user + assistant turns covered, got turn_end={first_turn_end}"
    );

    // Turn 2 on the same ongoing session: background indexer appends chunk 2 contiguously.
    let second = home
        .submit_request(
            &agent_did,
            "req-live-idx-2",
            SESSION_ID,
            "How did we land the watchdog fix?",
        )
        .await;
    assert_eq!(
        wait_for_request_terminal_state(&home.home.user_access, &second).await,
        RequestLifecycleState::Completed
    );

    let data_after_turn_2 = rows_when(
        &home.home.user_access,
        "SessionSearchChunk",
        &chunk_query,
        |data| {
            data.get("SessionSearchChunk")
                .and_then(Value::as_array)
                .is_some_and(|rows| rows.len() >= 2)
        },
    )
    .await;
    let after_turn_2 = data_after_turn_2["SessionSearchChunk"]
        .as_array()
        .expect("SessionSearchChunk array");
    assert_eq!(after_turn_2.len(), 2);
    assert_eq!(after_turn_2[0]["chunk_index"], 1);
    assert_eq!(after_turn_2[1]["chunk_index"], 2);
    assert_eq!(
        after_turn_2[1]["turn_start"].as_i64(),
        Some(first_turn_end + 1),
        "live appended chunks must be contiguous with zero overlap"
    );

    // Hybrid `sessions search` discovers the live native session immediately.
    let history_tool = build_session_history_tool(
        home.home.node.clone(),
        node_did,
        identity::Did::new(home.home.user.did()).expect("user did"),
    );
    let search_raw = history_tool
        .call(
            json!({
                "argv": ["search", "snapshotApplied election watchdog"],
                "options": { "limit": 5 }
            })
            .to_string(),
            &ToolCallEnvelope::new(None),
        )
        .await
        .expect("sessions search succeeds");
    let search_json: Value = serde_json::from_str(&search_raw).expect("valid search json");
    let hits = search_json["hits"].as_array().expect("hits array");
    assert!(
        hits.iter()
            .any(|row| row["session_id"].as_str() == Some(SESSION_ID)),
        "expected live native session in hybrid search results: {search_json}"
    );

    // The operator changes the chunk size: the settled session is cut again.
    gents_documents::test_support::set_test_node_field_as(
        &home.home.user_access,
        home.home.node_did(),
        "memory_chunking",
        json!({ "session_chars": 200, "session_overlap_chars": 20 }),
    )
    .await;
    let active_query = format!(
        r#"{{ SessionSearchChunk(filter: {{ session_id: {{ _eq: "{SESSION_ID}" }}, superseded_at: {{ _eq: null }} }}, order: [{{ chunk_index: ASC }}]) {{ chunk_index turn_start turn_end text chunk_cut }} }}"#
    );
    let recut = rows_when(
        &home.home.user_access,
        "SessionSearchChunk",
        &active_query,
        |data| {
            data["SessionSearchChunk"].as_array().is_some_and(|rows| {
                !rows.is_empty() && rows.iter().all(|row| row["chunk_cut"] == "200/20")
            })
        },
    )
    .await;
    let recut = recut["SessionSearchChunk"].as_array().unwrap();
    assert_eq!(recut[0]["turn_start"], 1, "{recut:?}");
    assert_eq!(
        recut.last().unwrap()["turn_end"],
        after_turn_2[1]["turn_end"],
        "{recut:?}"
    );
    assert!(recut
        .iter()
        .all(|row| row["text"].as_str().unwrap().chars().count() <= 200));

    runtime.shutdown().await.expect("the runtime shuts down");
}
