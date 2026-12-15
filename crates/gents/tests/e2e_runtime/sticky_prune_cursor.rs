//! End-to-end acceptance test for cache-TTL-aware sticky pruning:
//! 1. Request 1 calls `read` on a >5 KiB file and completes; no `PruneEntry` exists.
//! 2. Request 2 arrives while the prompt cache is warm: its dispatched `messages`
//!    extend Request 1's last dispatched `messages` as an exact byte-for-byte
//!    prefix (prior `<context>` and >5 KiB `read` output stay verbatim in place),
//!    and still zero `PruneEntry` rows exist.
//! 3. After the session's `InferenceCall.started_at` ages past `prune_cache_ttl_seconds`,
//!    Request 3 commits a durable `PruneEntry` BEFORE dispatch, stubs the covered
//!    >5 KiB `read` result, and drops the covered Request-1 `<context>` row.
//! 4. Request 4 arrives warm after Request 3: no second `PruneEntry` is committed,
//!    Request 4 extends Request 3's pruned prefix verbatim, and calling
//!    `sessions output` with the stub's `call_id` recovers the original >5 KiB bytes.

use gents::runtime::agent::DocumentRuntimeOptions;
use gents::test_support::running_runtime::{AgentRuntimeHome, BootedRuntime};
use gents_documents::{DesiredStateApplyDocument, DesiredStateApplyPlan};
use gents_inference::backends::registry::HEALTHY_PROBE_STATUS;
use gents_inference::test_support::scripted_backend::{
    ScriptedBackend, StreamChunk, StreamPlan, StreamResponse,
};
use gents_store::collection::Collection;
use gents_store::graphql::escape_graphql_string;
use gents_tools::surface::ToolCeiling;
use serde_json::{json, Value};

use crate::support::live_inference::{request_terminal_rows, terminal_assistant_answer};

const SESSION: &str = "sticky-prune-session";
const BIG_FILE_NAME: &str = "big-payload.txt";
const CALL_READ: &str = "call-read-big";
const CALL_RECOVER: &str = "call-recover-big";

#[nuclei::test(threads = 2)]
async fn warm_follow_up_preserves_exact_prefix_and_cold_idle_commits_sticky_prune_cursor() {
    let dir = tempfile::tempdir().expect("temp workspace");
    let root = dir.path().canonicalize().expect("canonical temp dir");
    let big_content = format!(
        "BIG_PAYLOAD_SENTINEL\n{}",
        "line-of-data-0123456789\n".repeat(260)
    );
    assert!(big_content.len() > 5_500);
    let file_path = root.join(BIG_FILE_NAME);
    std::fs::write(&file_path, &big_content).expect("write big file");

    let m1 = "STICKY_REQ_ONE";
    let m2 = "STICKY_REQ_TWO";
    let m3 = "STICKY_REQ_THREE";
    let m4 = "STICKY_REQ_FOUR";

    let read_args = json!({ "path": BIG_FILE_NAME }).to_string();
    let recover_args = json!({
        "argv": ["output"],
        "options": { "call_id": CALL_READ }
    })
    .to_string();

    let backend = ScriptedBackend::start_with_plans(
        "default",
        vec![
            StreamPlan::current_authored_user(
                m1,
                vec![
                    StreamResponse::streams(
                        m1,
                        vec![StreamChunk::tool_call(CALL_READ, "read", read_args)],
                    ),
                    StreamResponse::completes(m1, ["Read complete."]),
                ],
            ),
            StreamPlan::current_authored_user(
                m2,
                vec![StreamResponse::completes(m2, ["Warm follow-up complete."])],
            ),
            StreamPlan::current_authored_user(
                m3,
                vec![StreamResponse::completes(m3, ["Cold pruned complete."])],
            ),
            StreamPlan::current_authored_user(
                m4,
                vec![
                    StreamResponse::streams(
                        m4,
                        vec![StreamChunk::tool_call(
                            CALL_RECOVER,
                            gents_protocol::tool_names::SESSION_HISTORY_TOOL_NAME,
                            recover_args,
                        )],
                    ),
                    StreamResponse::completes(m4, ["Recovery complete."]),
                ],
            ),
        ],
    )
    .expect("start scripted backend");

    let home = AgentRuntimeHome::start(
        "sticky-prune-e2e",
        Some("sticky-prune-backend"),
        backend.endpoint(),
        1,
        HEALTHY_PROBE_STATUS,
    )
    .await;

    configure_pruning_agent(&home, root.to_str().expect("utf8 root")).await;

    let runtime = BootedRuntime::boot(
        &home,
        DocumentRuntimeOptions {
            tool_ceiling: ToolCeiling::readonly_at(root.clone()),
            ..Default::default()
        },
    )
    .await;
    let access = home.agent_access();

    // 1. Request 1: reads the >5 KiB file.
    home.submit_request(&home.binding.agent_did, "req-1", SESSION, m1)
        .await;
    let rows1 = request_terminal_rows(&access, "req-1").await;
    assert_eq!(
        rows1["AgentRequest"][0]["lifecycle_state"], "completed",
        "{rows1:#}"
    );
    assert_eq!(
        terminal_assistant_answer(&access, "req-1").await,
        "Read complete."
    );
    assert_eq!(prune_entries(&access, SESSION).await.len(), 0);

    // 2. Request 2 (warm cache): must extend Request 1's last dispatched messages
    //    as an exact byte-for-byte prefix and commit zero PruneEntry rows.
    home.submit_request(&home.binding.agent_did, "req-2", SESSION, m2)
        .await;
    let rows2 = request_terminal_rows(&access, "req-2").await;
    assert_eq!(
        rows2["AgentRequest"][0]["lifecycle_state"], "completed",
        "{rows2:#}"
    );
    assert_eq!(
        terminal_assistant_answer(&access, "req-2").await,
        "Warm follow-up complete."
    );
    assert_eq!(
        prune_entries(&access, SESSION).await.len(),
        0,
        "warm follow-up must not advance the sticky prune cursor"
    );

    let bodies_after_warm = backend.observed_turn_completion_bodies();
    assert_eq!(
        bodies_after_warm.len(),
        3,
        "expected 2 turns for req-1 + 1 turn for req-2"
    );
    let req1_last_msgs = bodies_after_warm[1]["messages"].as_array().unwrap();
    let req2_msgs = bodies_after_warm[2]["messages"].as_array().unwrap();
    assert!(
        req2_msgs.len() > req1_last_msgs.len(),
        "req-2 must extend req-1"
    );
    assert_eq!(
        &req2_msgs[..req1_last_msgs.len()],
        req1_last_msgs.as_slice(),
        "warm follow-up must preserve Request 1's dispatched messages as an exact prefix"
    );
    let req2_read_block =
        tool_block(&bodies_after_warm[2], CALL_READ).expect("read block in req-2");
    assert!(
        req2_read_block.contains("BIG_PAYLOAD_SENTINEL"),
        "warm follow-up must keep the >5 KiB read output verbatim"
    );

    // 3. Age all InferenceCall.started_at rows past prune_cache_ttl_seconds (60s)
    //    deterministically without sleeping.
    age_session_inference_calls(&access, SESSION, "2020-01-01T00:00:00Z").await;

    // 4. Request 3 (cold cache): must commit a durable PruneEntry BEFORE dispatch,
    //    stub the covered >5 KiB read output, and drop covered Request-1 <context>.
    home.submit_request(&home.binding.agent_did, "req-3", SESSION, m3)
        .await;
    let rows3 = request_terminal_rows(&access, "req-3").await;
    assert_eq!(
        rows3["AgentRequest"][0]["lifecycle_state"], "completed",
        "{rows3:#}"
    );
    assert_eq!(
        terminal_assistant_answer(&access, "req-3").await,
        "Cold pruned complete."
    );
    let entries_after_cold = prune_entries(&access, SESSION).await;
    assert_eq!(
        entries_after_cold.len(),
        1,
        "cold follow-up must commit exactly one durable PruneEntry: {entries_after_cold:#?}"
    );
    assert_eq!(entries_after_cold[0]["sequence"], 1);
    assert!(
        entries_after_cold[0]["bytes_reclaimed"]
            .as_u64()
            .unwrap_or(0)
            >= gents_loop::compaction::prune_cursor::COLD_MIN_RECLAIM_BYTES as u64,
        "committed PruneEntry must meet the cold reclaim floor: {:?}",
        entries_after_cold[0]
    );
    assert!(
        entries_after_cold[0]["source_message_versions"]
            .as_array()
            .is_some_and(|v| !v.is_empty()),
        "committed PruneEntry must pin source_message_versions"
    );

    let bodies_after_cold = backend.observed_turn_completion_bodies();
    assert_eq!(bodies_after_cold.len(), 4);
    let req3_body = &bodies_after_cold[3];
    let req3_read_block = tool_block(req3_body, CALL_READ).expect("stubbed read block in req-3");
    assert!(
        req3_read_block.starts_with("[tool: read("),
        "covered >5 KiB read output must be stubbed on cold cache: {req3_read_block}"
    );
    assert!(
        req3_read_block.contains(&format!("call_id: {CALL_READ}")),
        "stub must preserve call_id for recovery: {req3_read_block}"
    );
    assert!(
        !req3_read_block.contains("BIG_PAYLOAD_SENTINEL"),
        "stub must no longer inline the >5 KiB payload"
    );

    // 5. Request 4 (warm after cold prune): must NOT commit a second PruneEntry,
    //    must extend Request 3's pruned prefix verbatim, and `sessions output`
    //    must recover the original >5 KiB payload.
    home.submit_request(&home.binding.agent_did, "req-4", SESSION, m4)
        .await;
    let rows4 = request_terminal_rows(&access, "req-4").await;
    assert_eq!(
        rows4["AgentRequest"][0]["lifecycle_state"], "completed",
        "{rows4:#}"
    );
    assert_eq!(
        terminal_assistant_answer(&access, "req-4").await,
        "Recovery complete."
    );
    assert_eq!(
        prune_entries(&access, SESSION).await.len(),
        1,
        "warm request after cold prune must keep sticky cursor fixed"
    );

    let bodies_final = backend.observed_turn_completion_bodies();
    assert_eq!(bodies_final.len(), 6, "expected 2 turns for req-4");
    let req3_msgs = bodies_final[3]["messages"].as_array().unwrap();
    let req4_first_msgs = bodies_final[4]["messages"].as_array().unwrap();
    assert_eq!(
        &req4_first_msgs[..req3_msgs.len()],
        req3_msgs.as_slice(),
        "warm follow-up after cold prune must extend the pruned prefix verbatim"
    );
    let recovered = tool_block(&bodies_final[5], CALL_RECOVER).expect("sessions output result");
    assert!(
        recovered.contains("BIG_PAYLOAD_SENTINEL"),
        "sessions output must recover the full original bytes of the stubbed tool call: {recovered}"
    );

    runtime.shutdown().await.expect("runtime shutdown");
}

async fn configure_pruning_agent(home: &AgentRuntimeHome, read_root: &str) {
    use gents_documents::{BuiltInTools, FileToolMode, FileTools, HostTools, Tools};

    let node_did = home.home.node_did();
    let agent_did = &home.binding.agent_did;
    let context_id = format!("{agent_did}:context");
    let tools_id = format!("{agent_did}:tools");
    let compaction_id = format!("{agent_did}:compaction");

    crate::support::fixtures::configure_agent_tools_as(
        &home.home.user_access,
        node_did,
        agent_did,
        None,
        Tools {
            tools_id: tools_id.clone(),
            node_did: node_did.to_owned(),
            host: Some(HostTools {
                root: Some(read_root.to_owned()),
                files: Some(FileTools {
                    mode: FileToolMode::ReadOnly,
                    ..Default::default()
                }),
                ..Default::default()
            }),
            built_ins: Some(BuiltInTools {
                enable_session_history_tool: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        },
        Vec::new(),
    )
    .await;

    let documents = [
        (
            Collection::Compaction,
            json!({
                "node_did": node_did,
                "compaction_id": compaction_id,
                "strategy": "StripThenSummarize",
                "keep_recent_tokens": 1,
                "prune_mode": "cache_ttl",
                "prune_cache_ttl_seconds": 60,
            }),
        ),
        (
            Collection::AgentContext,
            json!({
                "node_did": node_did,
                "context_id": context_id,
                "tools_id": tools_id,
                "compaction_id": compaction_id,
            }),
        ),
    ];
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
    .expect("valid desired-state plan");
    home.home
        .user_access
        .transact_write("test.sticky_prune.config", |txn| {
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
        .expect("apply sticky prune config");
}

async fn prune_entries(
    access: &gents_store::config_client::ConfigAccess,
    session_id: &str,
) -> Vec<Value> {
    let query = format!(
        r#"{{ PruneEntry(filter: {{ session_id: {{ _eq: "{}" }} }}, order: {{ sequence: ASC }}) {{ prune_key sequence pruned_through_sequence bytes_reclaimed source_message_versions }} }}"#,
        escape_graphql_string(session_id)
    );
    let resp = access.execute(&query).await.expect("query PruneEntry");
    resp["data"]["PruneEntry"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

async fn age_session_inference_calls(
    access: &gents_store::config_client::ConfigAccess,
    session_id: &str,
    started_at: &str,
) {
    let query = format!(
        r#"{{ InferenceCall(filter: {{ session_id: {{ _eq: "{}" }} }}) {{ _docID }} }}"#,
        escape_graphql_string(session_id)
    );
    let resp = access.execute(&query).await.expect("query InferenceCall");
    let doc_ids: Vec<String> = resp["data"]["InferenceCall"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|row| row["_docID"].as_str().map(str::to_owned))
        .collect();
    assert!(
        !doc_ids.is_empty(),
        "expected InferenceCall rows to age for session {session_id}"
    );
    access
        .transact_write("test.sticky_prune.age_calls", |txn| {
            let doc_ids = &doc_ids;
            Box::pin(async move {
                for doc_id in doc_ids {
                    let mutation = format!(
                        r#"mutation {{ update_InferenceCall(docID: "{}", input: {{ started_at: "{}" }}) {{ _docID }} }}"#,
                        escape_graphql_string(doc_id),
                        escape_graphql_string(started_at),
                    );
                    txn.execute(&mutation).await?;
                }
                Ok::<_, anyhow::Error>(())
            })
        })
        .await
        .expect("age InferenceCall.started_at");
}

fn content_text(message: &Value) -> String {
    match &message["content"] {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|block| block["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn tool_block(body: &Value, call_id: &str) -> Option<String> {
    let text = body["messages"]
        .as_array()?
        .iter()
        .find(|message| message["role"] == "tool" && message["tool_call_id"] == call_id)
        .map(content_text)?;
    Some(
        serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|wrapped| wrapped["text"].as_str().map(str::to_owned))
            .filter(|inner| inner.starts_with("[tool: "))
            .unwrap_or(text),
    )
}
