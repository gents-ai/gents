use gents::runtime::agent::DocumentRuntimeOptions;
use gents::test_support::running_runtime::{AgentRuntimeHome, BootedRuntime};
use gents_documents::{BashMode, BashTools, HostTools, Tools};
use gents_inference::test_support::scripted_backend::{
    ScriptedBackend, StreamChunk, StreamPlan, StreamResponse,
};
use gents_protocol::operations::session::SessionRef;
use gents_store::graphql::escape_graphql_string;
use gents_store::identity::NodeIdentity;
use gents_store::test_support::rows_when;
use gents_store::test_support::snapshot_reader::SnapshotReader;
use gents_toolcalls::test_support::held_process::HeldProcess;
use gents_tools::surface::ToolCeiling;
use serde_json::{json, Value};

fn read_line_args(input: &HeldProcess) -> Value {
    json!({"command": "head", "args": ["-n", "1", input.input()]})
}

fn spawn_bash_chunk(call_id: &str, input: &HeldProcess) -> StreamChunk {
    StreamChunk::tool_call(
        call_id,
        "process",
        json!({"argv": ["spawn", "bash"], "options": {"arguments": read_line_args(input)}})
            .to_string(),
    )
}

async fn configure_bg_bash(home: &AgentRuntimeHome, root: &std::path::Path) {
    crate::support::fixtures::configure_agent_tools_as(
        &home.home.user_access,
        home.home.node_did(),
        &home.binding.agent_did,
        None,
        Tools {
            tools_id: "bg-wake-eligibility-tools".into(),
            node_did: home.home.node_did().into(),
            host: Some(HostTools {
                root: Some(root.display().to_string()),
                max_background_tool_calls: Some(8),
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
}

async fn boot_bg_runtime(home: &AgentRuntimeHome, root: &std::path::Path) -> BootedRuntime {
    configure_bg_bash(home, root).await;
    let runtime = BootedRuntime::boot(
        home,
        DocumentRuntimeOptions {
            tool_ceiling: ToolCeiling::readonly_at(root),
            ..Default::default()
        },
    )
    .await;
    let readiness = runtime.readiness().await.unwrap();
    let entry = readiness
        .agents
        .iter()
        .find(|entry| entry.agent_did == home.binding.agent_did)
        .unwrap();
    assert_eq!(
        entry.state,
        gents_protocol::node_readiness::AgentReadinessState::Ready,
        "{entry:?}"
    );
    runtime
}

/// When a parent request starts a background tool and then fails permanently,
/// the background tool completion settles durably without a wake, is surfaced
/// by `sessions show` (`outstanding_background_work`), and an explicit
/// interactive resume re-enables wakes cleanly.
#[nuclei::test(threads = 2)]
async fn failed_parent_settles_background_completion_without_wake_and_sessions_show_lists_it() {
    let root = tempfile::tempdir().unwrap();
    let first_dir = root.path().join("child-after-fail");
    let resume_dir = root.path().join("child-after-resume");
    nuclei::fs::create_dir(&first_dir).await.unwrap();
    nuclei::fs::create_dir(&resume_dir).await.unwrap();
    let mut child_after_fail = HeldProcess::new(&first_dir).await;
    let mut child_after_resume = HeldProcess::new(&resume_dir).await;

    let fail_marker = "spawn-then-fail-parent";
    let resume_marker = "explicit-continue-resume";
    let backend = ScriptedBackend::start_with_plans(
        "default",
        vec![
            StreamPlan::new(
                "Review the background execution results above",
                vec![StreamResponse::completes(
                    "wake-after-resume",
                    ["processed resumed child"],
                )],
            ),
            StreamPlan::new(
                resume_marker,
                vec![
                    StreamResponse::streams(
                        resume_marker,
                        vec![spawn_bash_chunk("spawn-bg-2", &child_after_resume)],
                    ),
                    StreamResponse::completes(resume_marker, ["resumed and spawned"]),
                ],
            ),
            StreamPlan::new(
                fail_marker,
                vec![
                    StreamResponse::streams(
                        fail_marker,
                        vec![spawn_bash_chunk("spawn-bg-1", &child_after_fail)],
                    ),
                    StreamResponse::bad_request("permanent provider error"),
                ],
            ),
        ],
    )
    .unwrap();

    let home = AgentRuntimeHome::start_with_wire_api(
        "bg-wake-failed-parent",
        None,
        backend.endpoint(),
        1,
        gents_inference::backends::registry::HEALTHY_PROBE_STATUS,
        Some(gents_loop::openai_wire::OpenAiWireApi::Responses),
    )
    .await;
    let runtime = boot_bg_runtime(&home, root.path()).await;

    let session_id = "failed-parent-session";
    let parent_doc = home
        .submit_request(
            &home.binding.agent_did,
            "parent-fails-req",
            session_id,
            fail_marker,
        )
        .await;

    let req_query = format!(
        r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{}" }} }}) {{ _docID lifecycle_state }} }}"#,
        escape_graphql_string(&parent_doc)
    );
    rows_when(&home.home.user_access, "AgentRequest", &req_query, |data| {
        data["AgentRequest"][0]["lifecycle_state"].as_str() == Some("failed")
    })
    .await;

    // Release the background child AFTER the parent has failed.
    child_after_fail.release_line().await;

    let tool_query = format!(
        r#"{{ AgentToolCall(filter: {{ session_id: {{ _eq: "{}" }}, await_mode: {{ _eq: "background" }}, request_id: {{ _eq: "parent-fails-req" }} }}) {{ _docID tool_call_id lifecycle_state status completion_notification_delivered_at }} }}"#,
        escape_graphql_string(session_id)
    );
    let settled = rows_when(
        &home.home.user_access,
        "AgentToolCall",
        &tool_query,
        |data| {
            data["AgentToolCall"]
                .as_array()
                .and_then(|rows| rows.first())
                .is_some_and(|row| {
                    row["status"].as_str()
                        == Some("settledWithoutWake:not resumed: the parent request failed")
                        && row["completion_notification_delivered_at"].is_string()
                })
        },
    )
    .await;
    assert_eq!(settled["AgentToolCall"].as_array().unwrap().len(), 1);

    // Zero scheduled wake requests exist for this failed session.
    let wakes_query = format!(
        r#"{{ AgentRequest(filter: {{ session_id: {{ _eq: "{}" }}, execution_origin: {{ _eq: "scheduled" }} }}) {{ _docID request_id lifecycle_state failure_reason }} }}"#,
        escape_graphql_string(session_id)
    );
    let wakes = home.home.user_access.read_data(&wakes_query).await;
    assert!(
        wakes["AgentRequest"].as_array().unwrap().is_empty(),
        "failed parent must not enqueue a background wake: {wakes}"
    );

    // `sessions show` surfaces the settled background completion.
    let entry = gents_session::operations::session::get(
        &home.home.user_access,
        &SessionRef {
            node_did: runtime.node_did().to_owned(),
            session_id: session_id.to_owned(),
            requester_did: Some(home.home.user.did().to_owned()),
        },
    )
    .await
    .expect("sessions show entry");
    assert_eq!(
        entry.outstanding_background_work.len(),
        1,
        "{:?}",
        entry.outstanding_background_work
    );
    assert_eq!(
        entry.outstanding_background_work[0]
            .settlement_reason
            .as_deref(),
        Some("not resumed: the parent request failed")
    );

    // Explicit interactive `--continue` resumes cleanly and its new background child wakes!
    let resume_doc = home
        .submit_request(
            &home.binding.agent_did,
            "resume-req",
            session_id,
            resume_marker,
        )
        .await;
    let resume_query = format!(
        r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{}" }} }}) {{ _docID lifecycle_state failure_reason }} }}"#,
        escape_graphql_string(&resume_doc)
    );
    let resume_row = rows_when(
        &home.home.user_access,
        "AgentRequest",
        &resume_query,
        |data| {
            matches!(
                data["AgentRequest"][0]["lifecycle_state"].as_str(),
                Some("completed" | "failed" | "interrupted" | "dead" | "superseded")
            )
        },
    )
    .await;
    assert_eq!(
        resume_row["AgentRequest"][0]["lifecycle_state"].as_str(),
        Some("completed"),
        "resume request should complete cleanly: {resume_row}"
    );

    child_after_resume.release_line().await;
    let wake_row = rows_when(
        &home.home.user_access,
        "AgentRequest",
        &wakes_query,
        |data| {
            data["AgentRequest"].as_array().is_some_and(|rows| {
                rows.len() == 1
                    && matches!(
                        rows[0]["lifecycle_state"].as_str(),
                        Some("completed" | "failed" | "interrupted" | "dead" | "superseded")
                    )
            })
        },
    )
    .await;
    assert_eq!(
        wake_row["AgentRequest"][0]["lifecycle_state"].as_str(),
        Some("completed"),
        "wake after explicit resume must complete cleanly: {wake_row}"
    );

    let _ = runtime.shutdown().await;
    backend.shutdown().await;
}

/// When a background child finishes *while* its parent is still processing
/// (enqueuing a pending wake), and then the parent fails, the claim gate
/// settles the pending wake as `superseded` without running an inference turn.
#[nuclei::test(threads = 2)]
async fn pre_failure_queued_wake_settles_without_inference_when_parent_fails() {
    let root = tempfile::tempdir().unwrap();
    let child_dir = root.path().join("child-before-fail");
    nuclei::fs::create_dir(&child_dir).await.unwrap();
    let mut child = HeldProcess::new(&child_dir).await;

    let marker = "spawn-while-processing-then-fail";
    let backend = ScriptedBackend::start_with_plans(
        "default",
        vec![StreamPlan::new(
            marker,
            vec![
                StreamResponse::streams(marker, vec![spawn_bash_chunk("spawn-bg-pre", &child)]),
                StreamResponse::completes(marker, ["should fail via hold"]),
            ],
        )],
    )
    .unwrap();
    let turn2_hold = backend.hold("spawn-bg-pre");

    let home = AgentRuntimeHome::start_with_wire_api(
        "bg-wake-pre-fail",
        None,
        backend.endpoint(),
        1,
        gents_inference::backends::registry::HEALTHY_PROBE_STATUS,
        Some(gents_loop::openai_wire::OpenAiWireApi::Responses),
    )
    .await;
    let runtime = boot_bg_runtime(&home, root.path()).await;

    let session_id = "pre-failure-queued-wake-session";
    let parent_doc = home
        .submit_request(
            &home.binding.agent_did,
            "parent-hold-req",
            session_id,
            marker,
        )
        .await;

    // Wait until parent has spawned the background tool and entered turn 2 (held).
    turn2_hold.entered().await;

    // Complete the background child while parent is still processing -> pending wake enqueued!
    child.release_line().await;

    let wakes_query = format!(
        r#"{{ AgentRequest(filter: {{ session_id: {{ _eq: "{}" }}, execution_origin: {{ _eq: "scheduled" }} }}) {{ _docID request_id lifecycle_state failure_reason }} }}"#,
        escape_graphql_string(session_id)
    );
    rows_when(
        &home.home.user_access,
        "AgentRequest",
        &wakes_query,
        |data| {
            data["AgentRequest"].as_array().is_some_and(|rows| {
                rows.len() == 1 && rows[0]["lifecycle_state"].as_str() == Some("pending")
            })
        },
    )
    .await;

    // Now fail the held parent turn permanently.
    turn2_hold.fail(400, "parent failed on turn 2");

    let parent_query = format!(
        r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{}" }} }}) {{ _docID lifecycle_state }} }}"#,
        escape_graphql_string(&parent_doc)
    );
    rows_when(
        &home.home.user_access,
        "AgentRequest",
        &parent_query,
        |data| data["AgentRequest"][0]["lifecycle_state"].as_str() == Some("failed"),
    )
    .await;

    // The pre-failure pending wake must settle as `superseded` without starting inference.
    let settled = rows_when(
        &home.home.user_access,
        "AgentRequest",
        &wakes_query,
        |data| {
            data["AgentRequest"].as_array().is_some_and(|rows| {
                rows.len() == 1
                    && rows[0]["lifecycle_state"].as_str() == Some("superseded")
                    && rows[0]["failure_reason"].as_str()
                        == Some("not resumed: the parent request failed")
            })
        },
    )
    .await;
    assert_eq!(settled["AgentRequest"].as_array().unwrap().len(), 1);

    let _ = runtime.shutdown().await;
    backend.shutdown().await;
}

/// An interrupted parent does not wake when its background tool completes
/// afterwards.
#[nuclei::test(threads = 2)]
async fn interrupted_parent_settles_background_completion_without_wake() {
    let root = tempfile::tempdir().unwrap();
    let child_dir = root.path().join("child-after-interrupt");
    nuclei::fs::create_dir(&child_dir).await.unwrap();
    let mut child = HeldProcess::new(&child_dir).await;

    let marker = "spawn-then-interrupt";
    let backend = ScriptedBackend::start_with_plans(
        "default",
        vec![StreamPlan::new(
            marker,
            vec![
                StreamResponse::streams(marker, vec![spawn_bash_chunk("spawn-bg-int", &child)]),
                StreamResponse::completes(marker, ["interrupted before reply"]),
            ],
        )],
    )
    .unwrap();
    let turn2_hold = backend.hold("spawn-bg-int");

    let home = AgentRuntimeHome::start_with_wire_api(
        "bg-wake-interrupted-parent",
        None,
        backend.endpoint(),
        1,
        gents_inference::backends::registry::HEALTHY_PROBE_STATUS,
        Some(gents_loop::openai_wire::OpenAiWireApi::Responses),
    )
    .await;
    let runtime = boot_bg_runtime(&home, root.path()).await;

    let session_id = "interrupted-parent-session";
    let parent_doc = home
        .submit_request(
            &home.binding.agent_did,
            "parent-int-req",
            session_id,
            marker,
        )
        .await;

    turn2_hold.entered().await;
    gents_session::request::interrupt::interrupt_request_by_doc_id_with_access(
        &home.home.user_access,
        &parent_doc,
        runtime.node_did(),
        Some(home.home.user.did()),
    )
    .await
    .unwrap();

    let parent_query = format!(
        r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{}" }} }}) {{ _docID lifecycle_state }} }}"#,
        escape_graphql_string(&parent_doc)
    );
    rows_when(
        &home.home.user_access,
        "AgentRequest",
        &parent_query,
        |data| data["AgentRequest"][0]["lifecycle_state"].as_str() == Some("interrupted"),
    )
    .await;

    // Release the background child after the parent was interrupted.
    child.release_line().await;

    let tool_query = format!(
        r#"{{ AgentToolCall(filter: {{ session_id: {{ _eq: "{}" }}, await_mode: {{ _eq: "background" }} }}) {{ _docID status completion_notification_delivered_at }} }}"#,
        escape_graphql_string(session_id)
    );
    rows_when(
        &home.home.user_access,
        "AgentToolCall",
        &tool_query,
        |data| {
            data["AgentToolCall"]
                .as_array()
                .and_then(|rows| rows.first())
                .is_some_and(|row| {
                    row["status"].as_str()
                        == Some(
                            "settledWithoutWake:not resumed: the parent request was interrupted",
                        )
                        && row["completion_notification_delivered_at"].is_string()
                })
        },
    )
    .await;

    let wakes_query = format!(
        r#"{{ AgentRequest(filter: {{ session_id: {{ _eq: "{}" }}, execution_origin: {{ _eq: "scheduled" }} }}) {{ _docID }} }}"#,
        escape_graphql_string(session_id)
    );
    let wakes = home.home.user_access.read_data(&wakes_query).await;
    assert!(
        wakes["AgentRequest"].as_array().unwrap().is_empty(),
        "interrupted parent must not enqueue a wake: {wakes}"
    );

    turn2_hold.release();
    let _ = runtime.shutdown().await;
    backend.shutdown().await;
}

/// A healthy parent with 3 background children wakes promptly once the
/// children finish and never dispatches duplicate wakes.
#[nuclei::test(threads = 2)]
async fn multiple_background_children_coalesce_into_timely_wake_without_duplicates() {
    let root = tempfile::tempdir().unwrap();
    let mut children = Vec::new();
    let mut chunks = Vec::new();
    for idx in 0..3 {
        let dir = root.path().join(format!("child-{idx}"));
        nuclei::fs::create_dir(&dir).await.unwrap();
        let child = HeldProcess::new(&dir).await;
        chunks.push(spawn_bash_chunk(&format!("spawn-multi-{idx}"), &child));
        children.push(child);
    }

    let marker = "spawn-three-background-children";
    let backend = ScriptedBackend::start_with_plans(
        "default",
        vec![
            StreamPlan::new(
                marker,
                vec![
                    StreamResponse::streams(marker, chunks),
                    StreamResponse::completes(marker, ["all 3 children launched"]),
                ],
            ),
            StreamPlan::new(
                "Review the background execution results above",
                vec![StreamResponse::completes(
                    "multi-wake",
                    ["received all background results"],
                )],
            ),
        ],
    )
    .unwrap();

    let home = AgentRuntimeHome::start_with_wire_api(
        "bg-wake-three-children",
        None,
        backend.endpoint(),
        1,
        gents_inference::backends::registry::HEALTHY_PROBE_STATUS,
        Some(gents_loop::openai_wire::OpenAiWireApi::Responses),
    )
    .await;
    let runtime = boot_bg_runtime(&home, root.path()).await;

    let session_id = "three-children-session";
    let parent_doc = home
        .submit_request(&home.binding.agent_did, "parent-3-req", session_id, marker)
        .await;

    let parent_query = format!(
        r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{}" }} }}) {{ _docID lifecycle_state }} }}"#,
        escape_graphql_string(&parent_doc)
    );
    rows_when(
        &home.home.user_access,
        "AgentRequest",
        &parent_query,
        |data| data["AgentRequest"][0]["lifecycle_state"].as_str() == Some("completed"),
    )
    .await;

    for mut child in children {
        child.release_line().await;
    }

    let tool_query = format!(
        r#"{{ AgentToolCall(filter: {{ session_id: {{ _eq: "{}" }}, await_mode: {{ _eq: "background" }} }}) {{ _docID status completion_notification_delivered_at }} }}"#,
        escape_graphql_string(session_id)
    );
    rows_when(
        &home.home.user_access,
        "AgentToolCall",
        &tool_query,
        |data| {
            data["AgentToolCall"].as_array().is_some_and(|rows| {
                rows.len() == 3
                    && rows.iter().all(|row| {
                        row["status"].as_str() == Some("completed")
                            && row["completion_notification_delivered_at"].is_string()
                    })
            })
        },
    )
    .await;

    let wakes_query = format!(
        r#"{{ AgentRequest(filter: {{ session_id: {{ _eq: "{}" }}, execution_origin: {{ _eq: "scheduled" }} }}) {{ _docID request_id lifecycle_state failure_reason }} }}"#,
        escape_graphql_string(session_id)
    );
    rows_when(
        &home.home.user_access,
        "AgentRequest",
        &wakes_query,
        |data| {
            data["AgentRequest"].as_array().is_some_and(|rows| {
                !rows.is_empty()
                    && rows
                        .iter()
                        .all(|row| row["lifecycle_state"].as_str() == Some("completed"))
            })
        },
    )
    .await;

    let _ = runtime.shutdown().await;
    backend.shutdown().await;
}
