use crate::call::hook::fixtures::r4c_private_support::{
    accepted_call, assert_accepted_control_rows, setup_private_hook,
};
use crate::call::hook::{BackgroundToolRegistry, DefraSessionHook};
use crate::test_support::doubles::{GatedTool, PendingTool, SilentChanges, StaticTool};
use gents_inference::llm::ToolCallHookAction;
use gents_loop::tool::ToolDyn;
use gents_store::graphql::escape_graphql_string;
use gents_store::test_support::TestStore;
use serde_json::{json, Value};

async fn background_wait_recovers_without_notification(closed: bool) {
    let gate = std::sync::Arc::new(tokio::sync::Semaphore::new(0));
    let (db, hook, session_id, request_id) = setup_hook(
        if closed {
            "wait-closed-feed"
        } else {
            "wait-silent-feed"
        },
        registry(vec![Box::new(GatedTool(gate.clone()))], &["gated_tool"]),
    )
    .await;
    let handle = background_tool(&hook, "gated-background", "gated_tool").await;
    let caller = crate::background::status::ProcessControlScope {
        request_id,
        session_id,
        node_did: db.node_identity.did().to_owned(),
        requester_did: hook.active_requester_did().await,
    };
    let waiting = std::sync::Arc::new(tokio::sync::Notify::new());
    let changes = SilentChanges {
        waiting: waiting.clone(),
        closed,
    };
    let now = chrono::Utc::now();
    let wait = hook.await_background_tool_observing(
        &caller,
        handle["tool_call_id"].as_str().unwrap(),
        now + chrono::Duration::minutes(1),
        now + chrono::Duration::seconds(30),
        changes,
    );
    let complete = async {
        waiting.notified().await;
        gate.add_permits(1);
    };
    let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(15), async {
        tokio::join!(wait, complete)
    })
    .await
    .expect("durable completion must be observed before the caller's wait expires");
    let result: Value = serde_json::from_str(&result.unwrap()).unwrap();
    assert_eq!(result["status"], "completed");
    assert_eq!(result["result"], "wake-completed");
    assert_eq!(result["error"], Value::Null);
}

#[tokio::test]
async fn background_wait_recovers_after_a_lost_notification() {
    background_wait_recovers_without_notification(false).await;
}

#[tokio::test]
async fn background_wait_recovers_after_the_change_feed_closes() {
    background_wait_recovers_without_notification(true).await;
}

async fn setup_hook(
    test_name: &str,
    registry: BackgroundToolRegistry,
) -> (
    gents_store::test_support::TestStore,
    DefraSessionHook,
    String,
    String,
) {
    let db = TestStore::start(
        test_name,
        gents_session::test_support::no_lifecycle_plugins(),
    )
    .await;
    let session_id = format!("{test_name}-session");
    let request_id = format!("{test_name}-request");
    let hook = setup_private_hook(
        &db.node,
        &db.node_identity,
        &request_id,
        &session_id,
        registry,
    )
    .await;
    (db, hook, session_id, request_id)
}

fn registry(tools: Vec<Box<dyn ToolDyn>>, allowlist: &[&str]) -> BackgroundToolRegistry {
    BackgroundToolRegistry::from_tools(
        tools,
        &allowlist
            .iter()
            .map(|name| name.to_string())
            .collect::<Vec<_>>(),
    )
}

async fn background_tool(
    hook: &DefraSessionHook,
    internal_call_id: &str,
    tool_name: &str,
) -> Value {
    background_tool_with_args(hook, internal_call_id, tool_name, json!({})).await
}

async fn background_tool_with_args(
    hook: &DefraSessionHook,
    internal_call_id: &str,
    tool_name: &str,
    args: Value,
) -> Value {
    skip_reason_json(
        accepted_call(
            hook,
            "process",
            Some(format!("model-{internal_call_id}")),
            internal_call_id,
            &json!({"argv": ["spawn", tool_name], "options": {"arguments": args}}).to_string(),
        )
        .await,
    )
}

async fn wait_tool(hook: &DefraSessionHook, internal_call_id: &str, tool_call_id: &str) -> Value {
    skip_reason_json(
        accepted_call(
            hook,
            "process",
            Some(format!("model-{internal_call_id}")),
            internal_call_id,
            &json!({ "argv": ["wait", tool_call_id] }).to_string(),
        )
        .await,
    )
}

async fn read_tool(hook: &DefraSessionHook, internal_call_id: &str, tool_call_id: &str) -> Value {
    skip_reason_json(
        accepted_call(
            hook,
            "process",
            Some(format!("model-{internal_call_id}")),
            internal_call_id,
            &json!({
                "argv": ["read", tool_call_id],
                "options": { "offset": 0, "max_tokens": 64 }
            })
            .to_string(),
        )
        .await,
    )
}

/// Test-only persisted-row snapshot, ACP-scoped to this test's session and
/// sanitized: state tokens, await_mode token, and booleans only (no raw
/// timestamps or payloads). Distinguishes at failure time whether the
/// spawned row (a) was never persisted / has a different identity, (b)
/// exists but is stuck pending, (c) exists and failed, or (d) is running
/// with unexpected bytes.
async fn persisted_row_snapshot(hook: &DefraSessionHook, handle_tool_call_id: &str) -> Value {
    let session_id = hook.session_id().await.expect("session id");
    let session = gents_store::graphql::escape_graphql_string(&session_id);
    let requester = hook.active_requester_did().await.expect("selected agent");
    let access = gents_store::config_client::ConfigAccess::local_as(
        hook.node.clone(),
        identity::Did::new(requester).unwrap(),
    );
    let response = access.execute(&format!(
        r#"{{ AgentToolCall(filter: {{ session_id: {{ _eq: "{session}" }} }}, order: {{ _docID: asc }}) {{ tool_call_id tool_name lifecycle_state await_mode started_at completed_at }} }}"#
    )).await.expect("persisted row snapshot query");
    let rows = response["data"]["AgentToolCall"]
        .as_array()
        .expect("AgentToolCall snapshot is not an array")
        .clone();
    let sanitized: Vec<Value> = rows
        .iter()
        .map(|row| {
            json!({
                "tool_call_id_matches_handle": row["tool_call_id"].as_str() == Some(handle_tool_call_id),
                "tool_name": row["tool_name"].as_str(),
                "lifecycle_state": row["lifecycle_state"].as_str(),
                "await_mode": row["await_mode"].as_str(),
                "has_started_at": row["started_at"].as_str().is_some(),
                "has_completed_at": row["completed_at"].as_str().is_some(),
            })
        })
        .collect();
    json!({ "row_count": rows.len(), "rows": sanitized })
}

async fn list_background_tools(
    hook: &DefraSessionHook,
    internal_call_id: &str,
    options: Value,
) -> Value {
    skip_reason_json(
        accepted_call(
            hook,
            "process",
            Some(format!("model-{internal_call_id}")),
            internal_call_id,
            &json!({ "argv": ["list"], "options": options }).to_string(),
        )
        .await,
    )
}

fn skip_reason_json(action: ToolCallHookAction) -> Value {
    let ToolCallHookAction::Skip { reason } = action else {
        panic!("expected Skip action, got {action:?}");
    };
    serde_json::from_str(&reason).expect("skip reason should be JSON")
}

async fn count_tool_calls_by_name(
    hook: &DefraSessionHook,
    session_id: &str,
    tool_name: &str,
) -> usize {
    let session_id = escape_graphql_string(session_id);
    let tool_name = escape_graphql_string(tool_name);
    let query = format!(
        r#"{{
            AgentToolCall(
                filter: {{
                    session_id: {{ _eq: "{session_id}" }},
                    tool_name: {{ _eq: "{tool_name}" }}
                }}
            ) {{ _docID }}
        }}"#
    );
    let requester = hook.active_requester_did().await.expect("selected agent");
    let access = gents_store::config_client::ConfigAccess::local_as(
        hook.node.clone(),
        identity::Did::new(requester).unwrap(),
    );
    let response = access
        .execute(&query)
        .await
        .expect("count AgentToolCall by name");
    response["data"]["AgentToolCall"]
        .as_array()
        .expect("tool call rows")
        .len()
}

async fn create_foreground_tool_call(hook: &DefraSessionHook) {
    let mut lifecycle = super::accepted_hook_tool_lifecycle(
        hook,
        "foreground-call",
        "foreground_tool",
        "{}",
        chrono::Utc::now() + chrono::Duration::minutes(5),
        gents_protocol::tool_call::AwaitMode::Foreground,
    )
    .await;
    lifecycle.start_running().await.unwrap();
    lifecycle.complete("foreground result").await.unwrap();
}

#[tokio::test]
async fn list_background_tools_returns_running_bg_tools() {
    let (_db, hook, _session_id, _request_id) = setup_hook(
        "r4c-list-bg-running",
        registry(vec![Box::new(PendingTool::slow())], &["slow_tool"]),
    )
    .await;
    let handle_a = background_tool(&hook, "bg-a", "slow_tool").await;
    let handle_b = background_tool(&hook, "bg-b", "slow_tool").await;

    let result = list_background_tools(&hook, "list-running", json!({})).await;
    let entries = result["entries"].as_array().expect("entries");
    assert_eq!(entries.len(), 2);
    let ids = entries
        .iter()
        .map(|entry| entry["tool_call_id"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert!(ids.contains(&handle_a["tool_call_id"].as_str().unwrap()));
    assert!(ids.contains(&handle_b["tool_call_id"].as_str().unwrap()));
    for entry in entries {
        assert_eq!(entry["tool_name"].as_str(), Some("slow_tool"));
        assert_eq!(entry["await_mode"].as_str(), Some("background"));
        assert_eq!(entry["status"].as_str(), Some("running"));
        assert_eq!(entry["stdout_bytes"].as_u64(), Some(0));
        assert_eq!(entry["stderr_bytes"].as_u64(), Some(0));
    }
}

#[tokio::test]
async fn list_background_tools_reports_running_live_output_bytes() {
    let tempdir = tempfile::tempdir().expect("tempdir");
    let tools = gents_tools::native::ToolSet::builder()
        .bash_unrestricted(tempdir.path())
        .build()
        .build_native_tools()
        .expect("native tools should build");
    let (_db, hook, _session_id, _request_id) =
        setup_hook("r4c-list-bg-live-output", registry(tools, &["bash"])).await;
    // Byte semantics under test (explicit contract):
    // - `stdout_bytes` / `stderr_bytes` are the DEPRECATED COMBINED LEGACY
    //   fields: they carry the length of the CANONICAL rendering of all
    //   output observed so far (never per-channel accounting; stderr is
    //   hard-coded 0). At base 02351da4d the list handler counted exactly
    //   the same thing (git show 02351da4d:crates/gents/src/tools/background/status.rs
    //   L171-176: `(output.len() as u64, 0)` over `canonical_tool_output`).
    // - `available_bytes` / `preview` expose the same canonical evidence
    //   and coordinate with read_process, which slices the identical
    //   rendering (agreement asserted below at the mid-run observation).
    // The child prints "live" and then holds its gate until the test removes
    // the hold file, which the tempdir's removal also does if the test fails
    // first. Neither side has a clock: a child-side bounded wait or tool
    // timeout opens the gate whether or not the test released it, and a read
    // after a running/4 listing then correctly reports "livedone"
    // (tla/BackgroundLiveOutputObservation.tla, `Timed`). Without
    // `timeout_secs` the run ends at the background lifetime.
    let hold_path = tempdir.path().join("hold-gate");
    std::fs::write(&hold_path, b"hold").expect("write hold file");
    // POSIX-safe single-quoted path (tempdir paths contain no single
    // quotes; assert to keep that invariant load-bearing).
    assert!(!hold_path.to_string_lossy().contains('\''));
    // Invoked as command=/bin/sh with the script path as its argument: an
    // empty `args` would make the validator treat the command as a shell
    // string.
    let script_path = tempdir.path().join("gate-child.sh");
    std::fs::write(
        &script_path,
        format!(
            "#!/bin/sh\nprintf live\nwhile [ -e '{hold}' ]; do\n  sleep 0.05\ndone\nprintf done\n",
            hold = hold_path.display()
        ),
    )
    .expect("write gate script");
    let handle = background_tool_with_args(
        &hook,
        "bg-live-output",
        "bash",
        json!({
            "command": "/bin/sh",
            "args": [script_path.to_string_lossy().to_string()],
        }),
    )
    .await;
    let tool_call_id = handle["tool_call_id"].as_str().unwrap();

    // The gated child stays running with exactly the 4 bytes of "live" until
    // the release, so the wait ends on that observation; a terminal row
    // before it means the child ended on its own, which fails with the
    // evidence (`NoWindowFailure`).
    let access = hook.actor_access().expect("selected agent");
    let escaped_id = escape_graphql_string(tool_call_id);
    gents_store::test_support::read_when_changed(
        &access,
        "AgentOutputSegment",
        "live output bytes",
        async || {
            let response = access
                .execute(&format!(
                    r#"{{ AgentToolCall(filter: {{ tool_call_id: {{ _eq: "{escaped_id}" }} }}, limit: 1) {{ _docID request_doc_id session_id node_did requester_did lifecycle_state }} }}"#
                ))
                .await
                .expect("read background row");
            let row = &response["data"]["AgentToolCall"][0];
            let status = row["lifecycle_state"].as_str().unwrap_or("<missing>");
            if status != "running" && status != "pending" {
                let read_failure = read_tool(&hook, "read-failure", tool_call_id).await;
                panic!(
                    "the gated child ended before the release; status: {status}; persisted-row snapshot: {}; \
                     bounded read (min 64 tokens): {}",
                    serde_json::to_string(&persisted_row_snapshot(&hook, tool_call_id).await)
                        .unwrap(),
                    read_failure["output"].as_str().unwrap_or("<no output>")
                );
            }
            let output = gents_session::session::tool_output_rows::observe_canonical_tool_output_with_access(
                &access,
                row["_docID"].as_str().unwrap(),
                row["request_doc_id"].as_str().unwrap(),
                row["session_id"].as_str().unwrap(),
                row["node_did"].as_str().unwrap(),
                row["requester_did"].as_str(),
            )
            .await
            .expect("observe canonical output")
            .into_text();
            if status == "running" && output.len() == 4 {
                Ok(())
            } else {
                Err(format!("{status}:{}", output.len()))
            }
        },
    )
    .await;
    let result = list_background_tools(&hook, "list-live-output", json!({})).await;
    let entry = result["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .find(|entry| entry["tool_call_id"].as_str() == Some(tool_call_id))
        .expect("live background entry")
        .clone();
    assert_eq!(entry["tool_name"].as_str(), Some("bash"));
    assert_eq!(entry["status"].as_str(), Some("running"));
    assert_eq!(
        entry["stdout_bytes"].as_u64(),
        Some(4),
        "canonical bytes observed while the child is gate-blocked after printing 'live'"
    );
    assert_eq!(entry["stderr_bytes"].as_u64(), Some(0));
    assert_eq!(
        entry["available_bytes"].as_u64(),
        Some(4),
        "available_bytes agrees with the deprecated legacy count on the same canonical rendering"
    );
    assert_eq!(entry["preview"].as_str(), Some("live"));

    // Coordinate with read_process on the identical canonical evidence.
    let read = read_tool(&hook, "read-live-output", tool_call_id).await;
    assert_eq!(read["total_bytes"].as_u64(), Some(4));
    assert_eq!(read["output"].as_str(), Some("live"));

    // Release the gate: the child observes the file, prints "done", and
    // completes. Its exit status is asserted via wait_process; no byte
    // count is asserted for the terminal state.
    tokio::fs::remove_file(&hold_path)
        .await
        .expect("remove hold file");

    let waited = wait_tool(&hook, "wait-live-output", tool_call_id).await;
    assert_eq!(
        waited["status"].as_str(),
        Some("completed"),
        "child failed at terminal state; canonical terminal envelope: {}",
        serde_json::to_string(&waited).unwrap()
    );
    assert!(
        waited["completed_at"].as_str().is_some(),
        "terminal process wait must report completed_at: {waited}"
    );
    assert!(
        waited["elapsed_seconds"].is_u64(),
        "terminal process wait must report elapsed_seconds: {waited}"
    );
    assert_eq!(
        waited["elapsed_seconds"], waited["terminal_elapsed_seconds"],
        "terminal process wait elapsed_seconds should match terminal_elapsed_seconds: {waited}"
    );
    assert!(
        waited.get("preview").is_none() && waited.get("preview_truncated").is_none(),
        "terminal process wait must not duplicate output in preview: {waited}"
    );
    assert!(
        waited["result"]
            .as_str()
            .is_some_and(|text| text.contains("done")),
        "terminal process wait must retain full result: {waited}"
    );
}

#[tokio::test]
async fn list_background_tools_rejects_sibling_requests() {
    let db = TestStore::start(
        "r4c-list-bg-sibling",
        gents_session::test_support::no_lifecycle_plugins(),
    )
    .await;
    let (hook_1, _session_1, _request_1) = setup_hook_on_db(
        &db,
        "parent-one",
        "session-one",
        registry(vec![Box::new(PendingTool::slow())], &["slow_tool"]),
    )
    .await;
    let (hook_2, _session_2, _request_2) = setup_hook_on_db(
        &db,
        "parent-two",
        "session-two",
        registry(vec![Box::new(PendingTool::slow())], &["slow_tool"]),
    )
    .await;
    background_tool(&hook_2, "sibling-bg", "slow_tool").await;

    let result = list_background_tools(&hook_1, "list-sibling", json!({})).await;
    assert!(result["entries"].as_array().unwrap().is_empty());
}

async fn setup_hook_on_db(
    db: &gents_store::test_support::TestStore,
    request_id: &str,
    session_id: &str,
    registry: BackgroundToolRegistry,
) -> (DefraSessionHook, String, String) {
    let hook = setup_private_hook(
        &db.node,
        &db.node_identity,
        request_id,
        session_id,
        registry,
    )
    .await;
    (hook, session_id.to_string(), request_id.to_string())
}

#[tokio::test]
async fn list_background_tools_excludes_foreground_calls() {
    let (_db, hook, _session_id, _request_id) = setup_hook(
        "r4c-list-bg-foreground",
        registry(vec![Box::new(PendingTool::slow())], &["slow_tool"]),
    )
    .await;
    create_foreground_tool_call(&hook).await;
    background_tool(&hook, "bg-visible", "slow_tool").await;

    let result = list_background_tools(&hook, "list-foreground", json!({})).await;
    let entries = result["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["tool_name"].as_str(), Some("slow_tool"));
}

#[tokio::test]
async fn list_background_tools_status_filter() {
    let (_db, hook, _session_id, _request_id) = setup_hook(
        "r4c-list-bg-status",
        registry(
            vec![Box::new(StaticTool::new(
                "complete_tool",
                "terminal output",
            ))],
            &["complete_tool"],
        ),
    )
    .await;
    let handle = background_tool(&hook, "bg-terminal", "complete_tool").await;
    let tool_call_id = handle["tool_call_id"].as_str().unwrap();
    let waited = wait_tool(&hook, "wait-terminal", tool_call_id).await;
    assert_eq!(waited["status"].as_str(), Some("completed"));

    let running =
        list_background_tools(&hook, "list-status-running", json!({"status": "running"})).await;
    assert_eq!(running["entries"].as_array().unwrap().len(), 0);

    let terminal =
        list_background_tools(&hook, "list-status-terminal", json!({"status": "terminal"})).await;
    assert_eq!(terminal["entries"].as_array().unwrap().len(), 1);
    assert_eq!(terminal["entries"][0]["status"].as_str(), Some("completed"));
    assert_eq!(
        terminal["entries"][0]["stdout_bytes"].as_u64(),
        Some("terminal output".len() as u64)
    );
}

#[tokio::test]
async fn list_background_tools_limit_truncates() {
    let (_db, hook, _session_id, _request_id) = setup_hook(
        "r4c-list-bg-limit",
        registry(vec![Box::new(PendingTool::slow())], &["slow_tool"]),
    )
    .await;
    for index in 0..5 {
        background_tool(&hook, &format!("bg-limit-{index}"), "slow_tool").await;
    }

    let result = list_background_tools(&hook, "list-limit", json!({"limit": 3})).await;
    assert_eq!(result["entries"].as_array().unwrap().len(), 3);
    assert_eq!(result["truncated"].as_bool(), Some(true));
}

#[tokio::test]
async fn list_background_tools_keeps_one_accepted_parent_control_row() {
    let (_db, hook, session_id, _request_id) = setup_hook(
        "r4c-list-bg-no-row",
        registry(vec![Box::new(PendingTool::slow())], &["slow_tool"]),
    )
    .await;
    background_tool(&hook, "bg-no-row", "slow_tool").await;
    let _ = list_background_tools(&hook, "list-no-row", json!({})).await;

    assert_eq!(
        count_tool_calls_by_name(&hook, &session_id, "process").await,
        2
    );
    assert_accepted_control_rows(&hook, "process", 2).await;
}

#[tokio::test]
async fn selected_agent_reads_private_background_call_but_other_agent_cannot() {
    let (db, hook, session_id, _) = setup_hook(
        "r4c-private-agent-control",
        registry(vec![Box::new(PendingTool::slow())], &["slow_tool"]),
    )
    .await;
    let handle = background_tool(&hook, "private-background", "slow_tool").await;
    let call_id = handle["tool_call_id"].as_str().expect("background call ID");
    let selected = hook.actor.clone().expect("selected agent identity");
    let visible = crate::call::lifecycle::ToolCallLifecycle::load_as(
        db.node.clone(),
        selected,
        &session_id,
        call_id,
    )
    .await
    .expect("selected agent read")
    .expect("selected agent can read the call");
    assert_eq!(visible.tool_call_id(), call_id);
    // An installed Agent of the same runtime: it holds baseline read grants,
    // so the read is answered and the private call is simply absent.
    let other_binding = gents_inference::test_support::install_test_agent(
        &db.node,
        db.node_identity.did(),
        "other",
    )
    .await;
    let other = identity::Did::new(&other_binding.agent_did).unwrap();
    assert!(
        crate::call::lifecycle::ToolCallLifecycle::load_as(
            db.node.clone(),
            other,
            &session_id,
            call_id,
        )
        .await
        .expect("other agent read")
        .is_none(),
        "unrelated agent must not see the private call"
    );
}
