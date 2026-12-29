use crate::support::*;

use anyhow::{Context, Result};
use gents_store::schema::ensure_runtime_schemas;
use serde_json::Value;

#[nuclei::test]
async fn background_list_json_filters_and_lists_backgrounded_tool_calls() -> Result<()> {
    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let node_home = tempdir.path().join("node-home");

    {
        let home = UserSeededHome::open(tempdir.path(), &node_home, "background-test").await?;
        ensure_runtime_schemas(home.node()).await?;
        seed_background_tool_calls(&home).await?;
        home.shutdown().await?;
    }

    let node_home = node_home.to_str().context("node home utf8")?;
    let output = run_cli_json(
        tempdir.path(),
        &[
            "utils",
            "debug",
            "background",
            "list",
            "--home",
            node_home,
            "--request",
            "req-background",
            "--state",
            "running",
            "--age-gt",
            "1d",
            "--output",
            "json",
        ],
    )?;
    assert_eq!(output.get("count").and_then(Value::as_u64), Some(1));
    let items = output
        .get("items")
        .and_then(Value::as_array)
        .context("background list output must include items")?;
    let row = items.first().context("expected one background row")?;
    assert_eq!(
        row.get("tool_call_id").and_then(Value::as_str),
        Some("call-background-running")
    );
    assert_eq!(
        row.get("parent_request_id").and_then(Value::as_str),
        Some("req-background")
    );
    assert_eq!(row.get("state").and_then(Value::as_str), Some("running"));
    assert_eq!(
        row.get("await_mode").and_then(Value::as_str),
        Some("background")
    );
    assert!(
        row.get("age_ms")
            .and_then(Value::as_i64)
            .is_some_and(|age| age > 0),
        "expected positive age_ms in row: {row}"
    );

    let unfiltered_state_output = run_cli_json(
        tempdir.path(),
        &[
            "utils",
            "debug",
            "background",
            "list",
            "--home",
            node_home,
            "--request",
            "req-background",
            "--age-gt",
            "1d",
            "--output",
            "json",
        ],
    )?;
    assert_eq!(
        unfiltered_state_output.get("count").and_then(Value::as_u64),
        Some(3),
        "without --state the fixture should include all three background rows for req-background"
    );

    let status_fallback_output = run_cli_json(
        tempdir.path(),
        &[
            "utils",
            "debug",
            "background",
            "list",
            "--home",
            node_home,
            "--request",
            "req-background",
            "--state",
            "called",
            "--output",
            "json",
        ],
    )?;
    assert_eq!(
        status_fallback_output.get("count").and_then(Value::as_u64),
        Some(1),
        "--state should match the displayed status fallback when lifecycle_state is empty"
    );
    let fallback_items = status_fallback_output
        .get("items")
        .and_then(Value::as_array)
        .context("status fallback output must include items")?;
    assert_eq!(
        fallback_items
            .first()
            .and_then(|row| row.get("tool_call_id"))
            .and_then(Value::as_str),
        Some("call-background-status-only")
    );

    let table = run_cli_text(
        tempdir.path(),
        &[
            "utils",
            "debug",
            "background",
            "list",
            "--home",
            node_home,
            "--request",
            "req-background",
        ],
    )?;
    assert!(
        table.contains("TOOL_CALL_ID") && table.contains("PARENT_REQUEST"),
        "table output should include default columns:\n{table}"
    );
    assert!(
        table.contains("call-background-running")
            && table.contains("call-background-completed")
            && table.contains("call-background-status-only")
            && !table.contains("call-foreground-running"),
        "table output should list only backgrounded calls for req-background:\n{table}"
    );

    Ok(())
}

async fn seed_background_tool_calls(node: &UserSeededHome) -> Result<()> {
    exec(
        node,
        r#"mutation {
            background_request: create_AgentRequest(input: {purpose: "normal",
                request_id: "req-background",
                node_did: "did:test:test",
                agent_did: "default",
                session_id: "session-background",
                content: "background list fixture",
                lifecycle_state: "processing",
                backend_id: "test-backend",
                created_at: "2024-01-01T11:00:00Z",
                claimed_at: "2024-01-01T11:00:01Z",
                deadline: "2024-01-01T11:30:00Z",
                retry_count: 0
            }) { _docID }
            other_request: create_AgentRequest(input: {purpose: "normal",
                request_id: "req-other",
                node_did: "did:test:test",
                agent_did: "default",
                session_id: "session-other",
                content: "background list other fixture",
                lifecycle_state: "processing",
                backend_id: "test-backend",
                created_at: "2024-01-01T12:00:00Z",
                claimed_at: "2024-01-01T12:00:01Z",
                deadline: "2024-01-01T12:30:00Z",
                retry_count: 0
            }) { _docID }
        }"#,
    )
    .await?;

    exec(
        node,
        r#"mutation {
            background_running: create_AgentToolCall(input: {
                tool_call_key: "session-background:call-background-running",
                request_id: "req-background",
                node_did: "did:test:test",
                session_id: "session-background",
                message_sequence: 1,
                tool_name: "bash",
                tool_call_id: "call-background-running",
                status: "called",
                lifecycle_state: "running",
                started_at: "2024-01-01T11:00:05Z",
                await_mode: "background"
            }) { _docID }
            background_completed: create_AgentToolCall(input: {
                tool_call_key: "session-background:call-background-completed",
                request_id: "req-background",
                node_did: "did:test:test",
                session_id: "session-background",
                message_sequence: 2,
                tool_name: "read",
                tool_call_id: "call-background-completed",
                status: "completed",
                lifecycle_state: "completed",
                started_at: "2024-01-01T11:00:10Z",
                completed_at: "2024-01-01T11:00:11Z",
                await_mode: "background"
            }) { _docID }
            foreground_running: create_AgentToolCall(input: {
                tool_call_key: "session-background:call-foreground-running",
                request_id: "req-background",
                node_did: "did:test:test",
                session_id: "session-background",
                message_sequence: 3,
                tool_name: "bash",
                tool_call_id: "call-foreground-running",
                status: "called",
                lifecycle_state: "running",
                started_at: "2024-01-01T11:00:15Z",
                await_mode: "foreground"
            }) { _docID }
            background_status_only: create_AgentToolCall(input: {
                tool_call_key: "session-background:call-background-status-only",
                request_id: "req-background",
                node_did: "did:test:test",
                session_id: "session-background",
                message_sequence: 4,
                tool_name: "bash",
                tool_call_id: "call-background-status-only",
                status: "called",
                started_at: "2024-01-01T11:00:20Z",
                await_mode: "background"
            }) { _docID }
            background_other: create_AgentToolCall(input: {
                tool_call_key: "session-other:call-background-other",
                request_id: "req-other",
                node_did: "did:test:test",
                session_id: "session-other",
                message_sequence: 1,
                tool_name: "bash",
                tool_call_id: "call-background-other",
                status: "called",
                lifecycle_state: "running",
                started_at: "2024-01-01T12:00:05Z",
                await_mode: "background"
            }) { _docID }
        }"#,
    )
    .await?;

    let other = other_session(node, "did:test:test", "default").await?;
    exec(
        node,
        &format!(
            r#"mutation {{
                create_AgentToolCall(input: {{
                    _filed_underID: "{other}",
                    tool_call_key: "other-session:call-background-elsewhere",
                    request_id: "req-background",
                    node_did: "did:test:test",
                    session_id: "session-background",
                    message_sequence: 5,
                    tool_name: "bash",
                    tool_call_id: "call-background-elsewhere",
                    lifecycle_state: "running",
                    started_at: "2024-01-01T11:00:25Z",
                    await_mode: "background"
                }}) {{ _docID }}
            }}"#
        ),
    )
    .await
}

async fn exec(node: &UserSeededHome, query: &str) -> Result<()> {
    user_exec(node, query).await
}
