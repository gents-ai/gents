use std::collections::BTreeSet;

use gents::runtime::agent::DocumentRuntimeOptions;
use gents::test_support::running_runtime::{AgentRuntimeHome, BootedRuntime};
use gents_documents::{
    AgentTargetDocument, AgentTools, BashMode, BashTools, DesiredStateApplyDocument,
    DesiredStateApplyPlan, HostTools, Tools,
};
use gents_inference::test_support::scripted_backend::{
    ScriptedBackend, StreamChunk, StreamPlan, StreamResponse,
};
use gents_protocol::background_completion::background_completion_notification_message_key;
use gents_protocol::operations::session::SessionRef;
use gents_store::collection::Collection;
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

pub(super) fn spawn_bash_chunk(call_id: &str, input: &HeldProcess) -> StreamChunk {
    StreamChunk::tool_call(
        call_id,
        "process",
        json!({"argv": ["spawn", "bash"], "options": {"arguments": read_line_args(input)}})
            .to_string(),
    )
}

fn list_processes_chunk(call_id: &str) -> StreamChunk {
    StreamChunk::tool_call(call_id, "process", json!({"argv": ["list"]}).to_string())
}

async fn configure_bg_bash(
    home: &AgentRuntimeHome,
    root: &std::path::Path,
    targets: Vec<AgentTargetDocument>,
) {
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
            agents: (!targets.is_empty()).then(|| AgentTools {
                target_ids: targets
                    .iter()
                    .map(|target| target.target_id.clone())
                    .collect(),
                enabled: Some(true),
            }),
            ..Default::default()
        },
        targets
            .into_iter()
            .map(|target| {
                (
                    Collection::AgentTarget,
                    serde_json::to_value(target).unwrap(),
                )
            })
            .collect(),
    )
    .await;
}

async fn configure_execution_limits(
    home: &AgentRuntimeHome,
    max_turns: Option<i64>,
    max_request_retries: Option<i64>,
) {
    let node_did = home.home.node_did();
    let agent_did = home.binding.agent_did.as_str();
    let execution_id = format!("{agent_did}:execution");
    let profile_id = format!("{agent_did}:inference");
    let mut execution = json!({
        "node_did": node_did,
        "execution_id": execution_id,
    });
    if let Some(max_turns) = max_turns {
        execution["max_turns"] = json!(max_turns);
    }
    if let Some(max_request_retries) = max_request_retries {
        execution["max_request_retries"] = json!(max_request_retries);
    }
    let backend_id = format!("{agent_did}:backend");
    let profile = json!({
        "node_did": node_did,
        "profile_id": profile_id,
        "backend_id": backend_id,
        "model_name": "default",
        "execution_id": execution_id,
    });
    let plan = DesiredStateApplyPlan::new(vec![
        DesiredStateApplyDocument {
            collection: Collection::InferenceExecution,
            add: execution.clone(),
            update: execution,
        },
        DesiredStateApplyDocument {
            collection: Collection::InferenceProfile,
            add: profile.clone(),
            update: profile,
        },
    ])
    .unwrap();
    home.home
        .user_access
        .transact_signed_conflict_rebuild("test.bg_wake.execution_limits", |txn| {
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

pub(super) async fn boot_bg_runtime(
    home: &AgentRuntimeHome,
    root: &std::path::Path,
) -> BootedRuntime {
    boot_bg_runtime_with_targets(home, root, Vec::new()).await
}

pub(super) async fn boot_bg_runtime_with_targets(
    home: &AgentRuntimeHome,
    root: &std::path::Path,
    targets: Vec<AgentTargetDocument>,
) -> BootedRuntime {
    configure_bg_bash(home, root, targets).await;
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

/// When a parent request starts a background tool and then fails on a turn
/// limit (`MaxTurnError`), the background tool completion publishes its
/// durable notification without a wake, is surfaced by `sessions show`
/// (`outstanding_background_work`), is actually visible to the model when
/// explicit `--continue` resumes, disappears from `outstanding_background_work`
/// after `--continue`, and subsequent background children wake cleanly.
#[nuclei::test(threads = 2)]
async fn failed_parent_settles_background_completion_without_wake_and_sessions_show_lists_it() {
    let root = tempfile::tempdir().unwrap();
    let first_dir = root.path().join("child-after-fail");
    let resume_dir = root.path().join("child-after-resume");
    nuclei::fs::create_dir(&first_dir).await.unwrap();
    nuclei::fs::create_dir(&resume_dir).await.unwrap();
    let mut child_after_fail = HeldProcess::new(&first_dir).await;
    let mut child_after_resume = HeldProcess::new(&resume_dir).await;

    let fail_marker = "spawn-then-max-turn-parent";
    let resume_marker = "explicit-continue-resume";
    let backend = ScriptedBackend::start_with_plans(
        "default",
        vec![
            StreamPlan::new(
                gents_protocol::background_completion::BACKGROUND_COMPLETION_WAKE_PROMPT,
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
                    // Second tool-calling turn exhausts `max_turns = 2` -> `MaxTurnError`.
                    StreamResponse::streams(fail_marker, vec![list_processes_chunk("list-bg-1")]),
                    StreamResponse::completes(fail_marker, ["unreachable past max turns"]),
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
    configure_execution_limits(&home, Some(2), None).await;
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
        r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{}" }} }}) {{ _docID lifecycle_state failure_reason }} }}"#,
        escape_graphql_string(&parent_doc)
    );
    let parent_row = rows_when(&home.home.user_access, "AgentRequest", &req_query, |data| {
        data["AgentRequest"][0]["lifecycle_state"].as_str() == Some("failed")
    })
    .await;
    let failure_reason = parent_row["AgentRequest"][0]["failure_reason"]
        .as_str()
        .unwrap_or_default();
    assert!(
        failure_reason.contains("MaxTurnError"),
        "parent must fail on turn limit (`MaxTurnError`), got: {failure_reason}"
    );

    // Release the background child AFTER the parent has failed on MaxTurnError.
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
    let child1_rows = settled["AgentToolCall"].as_array().unwrap();
    assert_eq!(child1_rows.len(), 1);
    let child1_doc_id = child1_rows[0]["_docID"].as_str().unwrap().to_owned();

    // Zero scheduled wake requests exist for this failed session.
    let wakes_query = format!(
        r#"{{ AgentRequest(filter: {{ session_id: {{ _eq: "{}" }}, execution_origin: {{ _eq: "scheduled" }} }}) {{ _docID request_id lifecycle_state failure_reason background_completion_notification_keys_json }} }}"#,
        escape_graphql_string(session_id)
    );
    let wakes = home.home.user_access.read_data(&wakes_query).await;
    assert!(
        wakes["AgentRequest"].as_array().unwrap().is_empty(),
        "failed parent must not enqueue a background wake: {wakes}"
    );

    // `sessions show` surfaces the settled background completion.
    let session_ref = SessionRef {
        node_did: runtime.node_did().to_owned(),
        session_id: session_id.to_owned(),
        requester_did: Some(home.home.user.did().to_owned()),
    };
    let entry = gents_session::operations::session::get(&home.home.user_access, &session_ref)
        .await
        .expect("sessions show entry");
    assert_eq!(
        entry.outstanding_background_work.len(),
        1,
        "{:?}",
        entry.outstanding_background_work
    );
    assert_eq!(
        entry.outstanding_background_work[0].tool_call_doc_id,
        child1_doc_id
    );
    assert_eq!(
        entry.outstanding_background_work[0]
            .settlement_reason
            .as_deref(),
        Some("not resumed: the parent request failed")
    );

    // Explicit interactive `--continue` resumes cleanly, sees child 1's durable
    // notification in its provider input, and its new background child wakes.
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

    let resume_bodies: Vec<String> = backend
        .observed_completion_bodies()
        .into_iter()
        .map(|body| body.to_string())
        .filter(|body| body.contains(resume_marker))
        .collect();
    assert!(
        resume_bodies
            .iter()
            .any(|body| body.contains("spawn-bg-1") && body.contains(&child1_doc_id)),
        "resumed turn must receive the exact tool reference: {resume_bodies:?}"
    );
    assert!(resume_bodies.iter().all(|body| !body.contains("settled")));
    let stored = home
        .home
        .user_access
        .transact_readonly("test.background_output", |txn| {
            Box::pin(
                gents_session::tool_call::query::result::load_tool_call_read_in_txn(
                    txn,
                    &child1_doc_id,
                    home.home.node_did(),
                    session_id,
                    Some(home.home.user.did()),
                ),
            )
        })
        .await
        .unwrap();
    assert!(stored.raw_result.unwrap().contains("settled"));

    // Once `--continue` has resumed the session, child 1's settled row is no
    // longer reported as outstanding (only the still-running child 2 is).
    let post_resume_entry =
        gents_session::operations::session::get(&home.home.user_access, &session_ref)
            .await
            .expect("sessions show after resume");
    assert!(
        post_resume_entry
            .outstanding_background_work
            .iter()
            .all(|item| item.tool_call_doc_id != child1_doc_id),
        "settled child 1 must be excluded after --continue resumes: {:?}",
        post_resume_entry.outstanding_background_work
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

    // Confirm no duplicate wake is created for child 1 (already consumed by `--continue`).
    let final_entry = gents_session::operations::session::get(&home.home.user_access, &session_ref)
        .await
        .expect("sessions show after wake");
    assert!(
        final_entry.outstanding_background_work.is_empty(),
        "no outstanding background work should remain: {:?}",
        final_entry.outstanding_background_work
    );

    let _ = runtime.shutdown().await;
    backend.shutdown().await;
}

/// When a background wake W1 spawns a background tool C2 and then W1 fails
/// while retry budget remains (`parentRedrivable = true`), C2's completion is
/// NOT dropped as `parentFailed`; a wake still runs and delivers both C1 and C2.
#[nuclei::test(threads = 2)]
async fn redrivable_failed_wake_parent_does_not_drop_child_completions() {
    let root = tempfile::tempdir().unwrap();
    let c1_dir = root.path().join("redrivable-c1");
    let c2_dir = root.path().join("redrivable-c2");
    nuclei::fs::create_dir(&c1_dir).await.unwrap();
    nuclei::fs::create_dir(&c2_dir).await.unwrap();
    let mut child_1 = HeldProcess::new(&c1_dir).await;
    let mut child_2 = HeldProcess::new(&c2_dir).await;

    let parent_marker = "redrivable-wake-parent";
    let backend = ScriptedBackend::start_with_plans(
        "default",
        vec![
            // W1 spawns child 2 then fails (holding retry budget); W2 completes
            // and delivers both C1 and C2.
            StreamPlan::new(
                gents_protocol::background_completion::BACKGROUND_COMPLETION_WAKE_PROMPT,
                vec![
                    StreamResponse::streams("w1", vec![spawn_bash_chunk("spawn-c2", &child_2)]),
                    StreamResponse::bad_request("provider error on wake 1"),
                    StreamResponse::completes("wake-2-delivered", ["delivered c1 and c2"]),
                ],
            ),
            // Interactive parent launches child 1 and completes.
            StreamPlan::new(
                parent_marker,
                vec![
                    StreamResponse::streams(
                        parent_marker,
                        vec![spawn_bash_chunk("spawn-c1", &child_1)],
                    ),
                    StreamResponse::completes(parent_marker, ["launched c1"]),
                ],
            ),
        ],
    )
    .unwrap();

    let home = AgentRuntimeHome::start_with_wire_api(
        "bg-wake-redrivable-parent",
        None,
        backend.endpoint(),
        1,
        gents_inference::backends::registry::HEALTHY_PROBE_STATUS,
        Some(gents_loop::openai_wire::OpenAiWireApi::Responses),
    )
    .await;
    configure_execution_limits(&home, None, Some(2)).await;
    let runtime = boot_bg_runtime(&home, root.path()).await;

    let session_id = "redrivable-wake-session";
    let parent_doc = home
        .submit_request(
            &home.binding.agent_did,
            "parent-redrive-req",
            session_id,
            parent_marker,
        )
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

    // Release child 1 -> wake W1 runs, spawns child 2, and fails with retry budget left.
    child_1.release_line().await;

    let wakes_query = format!(
        r#"{{ AgentRequest(filter: {{ session_id: {{ _eq: "{}" }}, execution_origin: {{ _eq: "scheduled" }} }}, order: [{{ created_at: ASC }}, {{ request_id: ASC }}]) {{ _docID request_id lifecycle_state failure_reason background_completion_notification_keys_json }} }}"#,
        escape_graphql_string(session_id)
    );
    rows_when(
        &home.home.user_access,
        "AgentRequest",
        &wakes_query,
        |data| {
            data["AgentRequest"].as_array().is_some_and(|rows| {
                rows.iter()
                    .any(|row| row["lifecycle_state"].as_str() == Some("failed"))
            })
        },
    )
    .await;

    // Release child 2 AFTER W1 has failed (W1 still holds retry budget = 2).
    child_2.release_line().await;

    let tools_query = format!(
        r#"{{ AgentToolCall(filter: {{ session_id: {{ _eq: "{}" }}, await_mode: {{ _eq: "background" }} }}) {{ _docID tool_call_id status completion_notification_delivered_at }} }}"#,
        escape_graphql_string(session_id)
    );
    let tools = rows_when(
        &home.home.user_access,
        "AgentToolCall",
        &tools_query,
        |data| {
            data["AgentToolCall"].as_array().is_some_and(|rows| {
                rows.len() == 2
                    && rows.iter().all(|row| {
                        row["status"].as_str() == Some("completed")
                            && row["completion_notification_delivered_at"].is_string()
                    })
            })
        },
    )
    .await;
    let expected_keys: BTreeSet<String> = tools["AgentToolCall"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            background_completion_notification_message_key(row["_docID"].as_str().unwrap(), "tool")
        })
        .collect();
    assert_eq!(expected_keys.len(), 2);

    // A successor wake must complete and acknowledge BOTH child 1 and child 2.
    let wakes = rows_when(
        &home.home.user_access,
        "AgentRequest",
        &wakes_query,
        |data| {
            data["AgentRequest"].as_array().is_some_and(|rows| {
                rows.iter()
                    .any(|row| row["lifecycle_state"].as_str() == Some("completed"))
            })
        },
    )
    .await;
    let completed_wake = wakes["AgentRequest"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["lifecycle_state"].as_str() == Some("completed"))
        .expect("completed wake");
    let receipt_keys: BTreeSet<String> =
        gents_session::request::lifecycle::notification_receipt_keys(
            completed_wake["background_completion_notification_keys_json"]
                .as_str()
                .expect("completed wake receipt"),
        )
        .unwrap()
        .into_iter()
        .collect();
    assert_eq!(
        receipt_keys, expected_keys,
        "redrivable failed wake parent must not drop either C1 or C2"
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

/// A completed request that ends with its answer does not wake when its
/// background tool completes afterwards; the next turn still reads the result.
#[nuclei::test(threads = 2)]
async fn request_ending_with_its_answer_leaves_background_completion_to_the_next_turn() {
    let root = tempfile::tempdir().unwrap();
    let child_dir = root.path().join("child-after-answer");
    nuclei::fs::create_dir(&child_dir).await.unwrap();
    let mut child = HeldProcess::new(&child_dir).await;

    let marker = "spawn-then-answer";
    let next_marker = "next-turn-after-answer";
    let backend = ScriptedBackend::start_with_plans(
        "default",
        vec![
            StreamPlan::new(
                next_marker,
                vec![StreamResponse::completes(next_marker, ["read the result"])],
            ),
            StreamPlan::new(
                marker,
                vec![
                    StreamResponse::streams(marker, vec![spawn_bash_chunk("spawn-bg-ans", &child)]),
                    StreamResponse::completes(marker, ["the answer"]),
                ],
            ),
        ],
    )
    .unwrap();

    let home = AgentRuntimeHome::start_with_wire_api(
        "bg-wake-ends-with-answer",
        None,
        backend.endpoint(),
        1,
        gents_inference::backends::registry::HEALTHY_PROBE_STATUS,
        Some(gents_loop::openai_wire::OpenAiWireApi::Responses),
    )
    .await;
    let runtime = boot_bg_runtime(&home, root.path()).await;

    let session_id = "ends-with-answer-session";
    let parent_doc = home
        .submit_request_with_input(
            &home.binding.agent_did,
            "parent-answer-req",
            session_id,
            marker,
            gents_protocol::request_input::RequestInput {
                ends_with_answer: true,
                ..Default::default()
            },
        )
        .await;
    let completed = |doc_id: &str| {
        format!(
            r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{}" }} }}) {{ _docID lifecycle_state }} }}"#,
            escape_graphql_string(doc_id)
        )
    };
    rows_when(
        &home.home.user_access,
        "AgentRequest",
        &completed(&parent_doc),
        |data| data["AgentRequest"][0]["lifecycle_state"].as_str() == Some("completed"),
    )
    .await;

    child.release_line().await;

    let tool_query = format!(
        r#"{{ AgentToolCall(filter: {{ session_id: {{ _eq: "{}" }}, await_mode: {{ _eq: "background" }} }}) {{ _docID status completion_notification_delivered_at }} }}"#,
        escape_graphql_string(session_id)
    );
    let settled = rows_when(
        &home.home.user_access,
        "AgentToolCall",
        &tool_query,
        |data| {
            data["AgentToolCall"][0]["status"]
                .as_str()
                .is_some_and(|status| {
                    status == "completed" || status.starts_with("settledWithoutWake:")
                })
        },
    )
    .await;
    assert_eq!(
        settled["AgentToolCall"][0]["status"].as_str(),
        Some("settledWithoutWake:not resumed: the request ended with its answer"),
        "{settled}"
    );
    let child_doc_id = settled["AgentToolCall"][0]["_docID"].as_str().unwrap();

    let wakes_query = format!(
        r#"{{ AgentRequest(filter: {{ session_id: {{ _eq: "{}" }}, execution_origin: {{ _eq: "scheduled" }} }}) {{ _docID }} }}"#,
        escape_graphql_string(session_id)
    );
    let wakes = home.home.user_access.read_data(&wakes_query).await;
    assert!(
        wakes["AgentRequest"].as_array().unwrap().is_empty(),
        "a request that ended with its answer must not enqueue a wake: {wakes}"
    );

    let next_doc = home
        .submit_request(
            &home.binding.agent_did,
            "next-turn-req",
            session_id,
            next_marker,
        )
        .await;
    rows_when(
        &home.home.user_access,
        "AgentRequest",
        &completed(&next_doc),
        |data| data["AgentRequest"][0]["lifecycle_state"].as_str() == Some("completed"),
    )
    .await;
    assert!(
        backend
            .observed_completion_bodies()
            .into_iter()
            .any(|body| {
                let body = body.to_string();
                body.contains(next_marker) && body.contains(child_doc_id)
            }),
        "the next turn must receive the background result"
    );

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

/// A healthy parent spawns 3 background children; their completion wakes the
/// session promptly and delegates a verifier background child; every one of
/// the 4 notification keys is newly delivered by exactly one completed wake,
/// and a subsequent interactive follow-up produces zero duplicate wakes for the
/// already-consumed results.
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
    let verifier_dir = root.path().join("child-verifier");
    nuclei::fs::create_dir(&verifier_dir).await.unwrap();
    let mut verifier = HeldProcess::new(&verifier_dir).await;

    let marker = "spawn-three-background-children";
    let followup_marker = "interactive-after-consumed-results";
    let backend = ScriptedBackend::start_with_plans(
        "default",
        vec![
            StreamPlan::new(
                followup_marker,
                vec![StreamResponse::completes(
                    followup_marker,
                    ["confirmed all already consumed"],
                )],
            ),
            // First wake delegates the verifier child; subsequent wakes (for
            // remaining children and the verifier) complete cleanly.
            StreamPlan::new(
                gents_protocol::background_completion::BACKGROUND_COMPLETION_WAKE_PROMPT,
                vec![
                    StreamResponse::streams(
                        "delegate-verifier",
                        vec![spawn_bash_chunk("spawn-verifier", &verifier)],
                    ),
                    StreamResponse::completes("delegate-verifier-done", ["verifier delegated"]),
                    StreamResponse::completes("wake-2", ["verifier or child batch done"]),
                    StreamResponse::completes("wake-3", ["remaining batch done"]),
                    StreamResponse::completes("wake-4", ["all done"]),
                ],
            ),
            StreamPlan::new(
                marker,
                vec![
                    StreamResponse::streams(marker, chunks),
                    StreamResponse::completes(marker, ["all 3 children launched"]),
                ],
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

    // Wait until the wake has delegated the verifier background child (4th background tool call).
    let verifier_spawn_query = format!(
        r#"{{ AgentToolCall(filter: {{ session_id: {{ _eq: "{}" }}, await_mode: {{ _eq: "background" }} }}) {{ _docID lifecycle_state }} }}"#,
        escape_graphql_string(session_id)
    );
    rows_when(
        &home.home.user_access,
        "AgentToolCall",
        &verifier_spawn_query,
        |data| {
            data["AgentToolCall"]
                .as_array()
                .is_some_and(|rows| rows.len() == 4)
        },
    )
    .await;

    // Release the verifier child and wait for all 4 background tool calls to complete.
    verifier.release_line().await;

    let tool_query = format!(
        r#"{{ AgentToolCall(filter: {{ session_id: {{ _eq: "{}" }}, await_mode: {{ _eq: "background" }} }}) {{ _docID tool_call_id status completion_notification_delivered_at }} }}"#,
        escape_graphql_string(session_id)
    );
    let all_tools = rows_when(
        &home.home.user_access,
        "AgentToolCall",
        &tool_query,
        |data| {
            data["AgentToolCall"].as_array().is_some_and(|rows| {
                rows.len() == 4
                    && rows.iter().all(|row| {
                        row["status"].as_str() == Some("completed")
                            && row["completion_notification_delivered_at"].is_string()
                    })
            })
        },
    )
    .await;
    let expected_keys: BTreeSet<String> = all_tools["AgentToolCall"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            background_completion_notification_message_key(row["_docID"].as_str().unwrap(), "tool")
        })
        .collect();
    assert_eq!(expected_keys.len(), 4);

    let wakes_query = format!(
        r#"{{ AgentRequest(filter: {{ session_id: {{ _eq: "{}" }}, execution_origin: {{ _eq: "scheduled" }} }}, order: [{{ created_at: ASC }}, {{ request_id: ASC }}]) {{ _docID request_id lifecycle_state failure_reason background_completion_notification_keys_json }} }}"#,
        escape_graphql_string(session_id)
    );
    let wakes = rows_when(
        &home.home.user_access,
        "AgentRequest",
        &wakes_query,
        |data| {
            let Some(rows) = data["AgentRequest"].as_array() else {
                return false;
            };
            if rows.is_empty()
                || !rows.iter().all(|row| {
                    matches!(
                        row["lifecycle_state"].as_str(),
                        Some("completed" | "superseded" | "failed" | "interrupted" | "dead")
                    )
                })
            {
                return false;
            }
            let covered: BTreeSet<String> = rows
                .iter()
                .filter(|row| row["lifecycle_state"].as_str() == Some("completed"))
                .filter_map(|row| row["background_completion_notification_keys_json"].as_str())
                .flat_map(|json| {
                    gents_session::request::lifecycle::notification_receipt_keys(json)
                        .unwrap_or_default()
                })
                .collect();
            expected_keys.is_subset(&covered)
        },
    )
    .await;

    // Verify every wake settled cleanly (completed or superseded by coalescing),
    // every completed wake delivered a strictly non-empty set of newly
    // acknowledged notification keys (zero duplicate wakes for already-consumed
    // completions), and every expected notification key was newly acknowledged
    // by exactly one completed wake.
    let wake_rows = wakes["AgentRequest"].as_array().unwrap();
    for wake in wake_rows {
        let state = wake["lifecycle_state"].as_str().unwrap_or_default();
        assert!(
            matches!(state, "completed" | "superseded"),
            "unexpected wake terminal state: {wake_rows:?}"
        );
    }
    let completed_wakes: Vec<&Value> = wake_rows
        .iter()
        .filter(|row| row["lifecycle_state"].as_str() == Some("completed"))
        .collect();
    let mut newly_delivered_count = rapidhash::RapidHashMap::<String, usize>::default();
    let mut seen_so_far = BTreeSet::<String>::new();
    for wake in &completed_wakes {
        let receipt_keys = gents_session::request::lifecycle::notification_receipt_keys(
            wake["background_completion_notification_keys_json"]
                .as_str()
                .expect("completed wake receipt"),
        )
        .unwrap();
        let newly_delivered: Vec<String> = receipt_keys
            .into_iter()
            .filter(|key| seen_so_far.insert(key.clone()))
            .collect();
        assert!(
            !newly_delivered.is_empty(),
            "completed wake {} delivered zero newly-unacknowledged notifications (duplicate wake): {wake_rows:?}",
            wake["request_id"]
        );
        for key in newly_delivered {
            *newly_delivered_count.entry(key).or_default() += 1;
        }
    }
    for key in &expected_keys {
        assert_eq!(
            newly_delivered_count.get(key).copied(),
            Some(1),
            "notification {key} must be newly acknowledged by exactly one completed wake: {newly_delivered_count:?}"
        );
    }

    // Already-consumed results: an interactive follow-up completes cleanly and
    // triggers zero additional scheduled wakes.
    let wake_count_before = wake_rows.len();
    let followup_doc = home
        .submit_request(
            &home.binding.agent_did,
            "followup-after-consumed",
            session_id,
            followup_marker,
        )
        .await;
    let followup_query = format!(
        r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{}" }} }}) {{ _docID lifecycle_state }} }}"#,
        escape_graphql_string(&followup_doc)
    );
    rows_when(
        &home.home.user_access,
        "AgentRequest",
        &followup_query,
        |data| data["AgentRequest"][0]["lifecycle_state"].as_str() == Some("completed"),
    )
    .await;
    let wakes_after = home.home.user_access.read_data(&wakes_query).await;
    assert_eq!(
        wakes_after["AgentRequest"].as_array().unwrap().len(),
        wake_count_before,
        "already-consumed completions must not trigger any additional wake: {wakes_after}"
    );

    let _ = runtime.shutdown().await;
    backend.shutdown().await;
}
