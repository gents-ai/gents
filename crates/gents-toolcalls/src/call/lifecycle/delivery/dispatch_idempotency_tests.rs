use chrono::{DateTime, Duration, SecondsFormat, Utc};
use gents_protocol::job::BackgroundLimit;
use gents_protocol::tool_call::{AwaitMode, ToolCallState};
use gents_session::test_support::{AgentHome, ClaimedRequest, Stage};
use gents_store::config_client::{ConfigApplyTxn, IdempotentTransactionRetry};
use gents_store::test_support::unreached_deadline_at;

use super::dispatch::{start_running_in_txn, DispatchStart, DispatchStartOutcome};
use super::ToolDispatchRejection;
use crate::call::lifecycle::admission_fixture::{
    publish_accepted_on_claimed_request, AcceptedFixtureCall,
};
use crate::call::lifecycle::{SpawnedBackgroundToolAdmission, ToolCallLifecycle};

async fn load_tool_row(tool: &ToolCallLifecycle) -> serde_json::Value {
    use gents_protocol::document_query::{
        fields::agent_tool_call as fields, Filter, Query, Selection,
    };
    let doc_id = tool.doc_id().expect("tool has physical doc_id");
    let rendered = Query::select(
        Selection::doc_id()
            .field(fields::LIFECYCLE_STATE)
            .field(fields::STARTED_AT)
            .field(fields::AWAIT_MODE)
            .field(fields::TOOL_NAME)
            .field(fields::DEADLINE_AT)
            .field(fields::SELECTED_SERVICE_ID)
            .field(fields::SELECTED_TOOL_NAME),
    )
    .filter(Filter::eq(fields::DOC_ID, doc_id))
    .limit(2)
    .render();
    let response = tool.access().unwrap().read(&rendered).await.unwrap();
    let rows = response["data"]["AgentToolCall"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    rows[0].clone()
}

fn parse_started_at(row: &serde_json::Value) -> Option<DateTime<Utc>> {
    row["started_at"].as_str().map(|raw| {
        DateTime::parse_from_rfc3339(raw)
            .unwrap()
            .with_timezone(&Utc)
    })
}

async fn reload_tool(tool: &ToolCallLifecycle) -> ToolCallLifecycle {
    let mut reloaded = ToolCallLifecycle::load_by_doc_id_as(
        tool.node().clone(),
        tool.actor().clone(),
        tool.doc_id().unwrap(),
        tool.node_did(),
        tool.session_id(),
        tool.requester_did(),
    )
    .await
    .unwrap()
    .expect("tool row exists");
    reloaded.inherit_signer(tool).unwrap();
    reloaded
}

/// Drives real `start_running_in_txn` through a genuine post-commit receipt
/// loss so Attempt 2 enters with `txn.prior_commit_unconfirmed() == true` and
/// `start.prior_start_attempted == true`, optionally applying `stage_on_retry`
/// right before Attempt 2 runs `start_running_in_txn`.
async fn replay_start_after_ambiguous_commit(
    tool: &ToolCallLifecycle,
    start: DispatchStart,
    attempt_time: DateTime<Utc>,
    stage_on_retry: Option<gents_protocol::document_query::Rendered>,
) -> (DispatchStartOutcome, Option<serde_json::Value>) {
    const OP: &str = "test.replay_start_after_ambiguous_commit";
    let doc_id = tool.doc_id().unwrap().to_owned();
    let access = tool.access().unwrap();
    let (result, fired) = ConfigApplyTxn::with_post_commit_receipt_loss_for_operation(
        Some(OP),
        access.transact_idempotent(IdempotentTransactionRetry::Standard, OP, move |txn| {
            let start = start.clone();
            let stage_on_retry = stage_on_retry.clone();
            let doc_id = doc_id.clone();
            Box::pin(async move {
                if !txn.prior_commit_unconfirmed() {
                    let first = start_running_in_txn(txn, &start, Some(attempt_time), None).await?;
                    anyhow::ensure!(first == DispatchStartOutcome::Started(attempt_time));
                    return Ok((first, None));
                }
                if let Some(rendered) = &stage_on_retry {
                    txn.run(rendered).await?;
                }
                let before = {
                    use gents_protocol::document_query::{
                        fields::agent_tool_call as fields, Filter, Query, Selection,
                    };
                    let rendered = Query::select(
                        Selection::doc_id()
                            .field(fields::LIFECYCLE_STATE)
                            .field(fields::STARTED_AT)
                            .field(fields::AWAIT_MODE)
                            .field(fields::TOOL_NAME)
                            .field(fields::DEADLINE_AT)
                            .field(fields::SELECTED_SERVICE_ID)
                            .field(fields::SELECTED_TOOL_NAME),
                    )
                    .filter(Filter::eq(fields::DOC_ID, &doc_id))
                    .limit(2)
                    .render();
                    let response = txn.run(&rendered).await?;
                    response["data"]["AgentToolCall"]
                        .as_array()
                        .and_then(|rows| rows.first())
                        .cloned()
                };
                let outcome = start_running_in_txn(txn, &start, Some(attempt_time), None).await?;
                Ok::<_, anyhow::Error>((outcome, before))
            })
        }),
    )
    .await;
    assert!(fired, "post-commit receipt loss must fire on attempt 1");
    result.unwrap()
}

#[nuclei::test]
async fn dispatch_start_decision_conformance_replays_real_start_running_in_txn() {
    let home = AgentHome::start("dispatch-start-conformance").await;
    let node = home.node.clone();
    let node_did = home.node_did().to_owned();
    let claimed = ClaimedRequest::client_signed(&home, &home.binding)
        .ids(
            &format!("dispatch-conf-{}", uuid::Uuid::new_v4()),
            &format!("session-{}", uuid::Uuid::new_v4()),
        )
        .drive(Stage::Claimed)
        .await;
    let mut request = claimed.lifecycle;
    let cases =
        gents_lean_vocab::families::tool_dispatch_dispatch_start_decision::cases::<String, String>(
        );

    let attempt_time = Utc::now();
    let other_attempt_time = attempt_time - Duration::seconds(1);

    for (turn, case) in cases.iter().enumerate() {
        let call_id = format!("conf-call-{turn}-{}", uuid::Uuid::new_v4());
        let tool = publish_accepted_on_claimed_request(
            node.clone(),
            &mut request,
            &node_did,
            AcceptedFixtureCall {
                turn,
                tool_name: "read",
                tool_call_id: &call_id,
                arguments: serde_json::json!({"path": "a.txt"}),
                await_mode: AwaitMode::Foreground,
                start_running: false,
            },
        )
        .await
        .unwrap();
        let doc_id = tool.doc_id().unwrap().to_owned();
        let start = tool.dispatch_start_at(Some(attempt_time)).unwrap();

        let (outcome, before) = if case.input.started_by_this_attempt {
            let stage_on_retry = if case.input.state == "running" && case.input.binding_matches {
                None
            } else {
                use gents_protocol::document_query::{
                    fields::agent_tool_call as fields, Input, Update,
                };
                let mut input = Input::new()
                    .set(fields::LIFECYCLE_STATE, case.input.state.as_str())
                    .set(fields::AWAIT_MODE, "foreground")
                    .set(
                        fields::STARTED_AT,
                        attempt_time.to_rfc3339_opts(SecondsFormat::Nanos, true),
                    )
                    .set_null(fields::SELECTED_SERVICE_ID)
                    .set_null(fields::SELECTED_TOOL_NAME);
                if !case.input.binding_matches {
                    input = input.set(fields::TOOL_NAME, "altered_tool_name");
                }
                Some(Update::doc(&doc_id, input).render())
            };
            let (outcome, before) =
                replay_start_after_ambiguous_commit(&tool, start, attempt_time, stage_on_retry)
                    .await;
            (outcome, before.expect("retry snapshot"))
        } else {
            use gents_protocol::document_query::{
                fields::agent_tool_call as fields, Input, Update,
            };
            let mut input = Input::new()
                .set(fields::LIFECYCLE_STATE, case.input.state.as_str())
                .set(fields::AWAIT_MODE, "foreground")
                .set(
                    fields::STARTED_AT,
                    other_attempt_time.to_rfc3339_opts(SecondsFormat::Nanos, true),
                )
                .set_null(fields::SELECTED_SERVICE_ID)
                .set_null(fields::SELECTED_TOOL_NAME);
            if !case.input.binding_matches {
                input = input.set(fields::TOOL_NAME, "altered_tool_name");
            }
            let rendered = Update::doc(&doc_id, input).render();
            tool.access()
                .unwrap()
                .write_rendered("test.stage_dispatch_start_case", &rendered)
                .await
                .unwrap();
            let before = load_tool_row(&tool).await;
            let outcome = tool
                .access()
                .unwrap()
                .transact_write("test.replay_start_running_in_txn", move |txn| {
                    let start = start.clone();
                    Box::pin(async move {
                        start_running_in_txn(txn, &start, Some(attempt_time), None).await
                    })
                })
                .await
                .unwrap();
            (outcome, before)
        };

        let durable = load_tool_row(&tool).await;
        let observed = match outcome {
            DispatchStartOutcome::Started(ts) => {
                assert_eq!(ts, attempt_time);
                assert_eq!(durable["lifecycle_state"].as_str(), Some("running"));
                assert_eq!(parse_started_at(&durable), Some(attempt_time));
                "start"
            }
            DispatchStartOutcome::Reused(ts) => {
                assert_eq!(ts, attempt_time);
                assert_eq!(durable, before);
                "reuse"
            }
            DispatchStartOutcome::Rejected => {
                assert_eq!(durable, before);
                "reject"
            }
        };
        case.check(observed.to_owned());
    }
    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn ambiguous_commit_on_canonical_dispatch_succeeds_on_retry_and_competing_dispatch_rejects() {
    let home = AgentHome::start("dispatch-ambiguous-commit").await;
    let node = home.node.clone();
    let node_did = home.node_did().to_owned();
    let claimed = ClaimedRequest::client_signed(&home, &home.binding)
        .ids(
            &format!("ambiguous-{}", uuid::Uuid::new_v4()),
            &format!("session-{}", uuid::Uuid::new_v4()),
        )
        .drive(Stage::Claimed)
        .await;
    let mut request = claimed.lifecycle;
    let selected_args = serde_json::json!({
        "service_id": "svc-dispatch",
        "tool_name": "read_file",
        "arguments": {},
    });
    let selected = gents_tools::mcp::meta::selected_tool_identity(
        "call_tool",
        &serde_json::to_string(&selected_args).unwrap(),
    )
    .expect("valid selected tool identity");
    let mut tool = publish_accepted_on_claimed_request(
        node.clone(),
        &mut request,
        &node_did,
        AcceptedFixtureCall {
            turn: 0,
            tool_name: "call_tool",
            tool_call_id: "call-ambiguous-fg",
            arguments: selected_args,
            await_mode: AwaitMode::Foreground,
            start_running: false,
        },
    )
    .await
    .unwrap()
    .with_selected_tool_identity(Some(selected.clone()));

    let mut competing = reload_tool(&tool)
        .await
        .with_selected_tool_identity(Some(selected.clone()));

    let (result, fired) = ConfigApplyTxn::with_post_commit_receipt_loss_for_operation(
        Some("tool_call.start_running_canonical"),
        tool.start_running(),
    )
    .await;
    assert!(fired, "post-commit receipt loss fault must fire");
    result.expect("retry after ambiguous commit must reuse its own durable running row");

    assert_eq!(tool.state(), ToolCallState::Running);
    let stored_started_at = tool.started_at().expect("started_at populated from store");
    let durable = load_tool_row(&tool).await;
    assert_eq!(durable["lifecycle_state"].as_str(), Some("running"));
    assert_eq!(parse_started_at(&durable), Some(stored_started_at));
    assert_eq!(
        durable["selected_service_id"].as_str(),
        Some(selected.0.as_str())
    );
    assert_eq!(
        durable["selected_tool_name"].as_str(),
        Some(selected.1.as_str())
    );

    let competing_err = competing
        .start_running()
        .await
        .expect_err("a second handle must not reuse another attempt's running row");
    assert!(
        format!("{competing_err:#}").contains("no longer pending"),
        "unexpected error: {competing_err:#}"
    );
    let after_competing = load_tool_row(&tool).await;
    assert_eq!(parse_started_at(&after_competing), Some(stored_started_at));

    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn two_handles_with_identical_fixture_time_cannot_both_start() {
    let home = AgentHome::start("dispatch-same-fixture-time").await;
    let node = home.node.clone();
    let node_did = home.node_did().to_owned();
    let claimed = ClaimedRequest::client_signed(&home, &home.binding)
        .ids(
            &format!("same-time-{}", uuid::Uuid::new_v4()),
            &format!("session-{}", uuid::Uuid::new_v4()),
        )
        .drive(Stage::Claimed)
        .await;
    let mut request = claimed.lifecycle;
    let generation = request.execution_generation().unwrap().to_owned();
    let fixed_now = Utc::now();
    let mut first = publish_accepted_on_claimed_request(
        node.clone(),
        &mut request,
        &node_did,
        AcceptedFixtureCall {
            turn: 0,
            tool_name: "read",
            tool_call_id: "call-same-fixture-time",
            arguments: serde_json::json!({}),
            await_mode: AwaitMode::Foreground,
            start_running: false,
        },
    )
    .await
    .unwrap();
    let mut second = reload_tool(&first).await;

    first
        .start_running_at(fixed_now, &generation)
        .await
        .unwrap();
    let err = second
        .start_running_at(fixed_now, &generation)
        .await
        .expect_err("fresh handle with identical fixture timestamp must not reuse running row");
    assert!(format!("{err:#}").contains("no longer pending"), "{err:#}");

    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn two_handles_with_identical_fixture_time_conflict_abort_does_not_enable_reuse() {
    let home = AgentHome::start("dispatch-same-time-conflict-abort").await;
    let node = home.node.clone();
    let node_did = home.node_did().to_owned();
    let claimed = ClaimedRequest::client_signed(&home, &home.binding)
        .ids(
            &format!("conflict-abort-{}", uuid::Uuid::new_v4()),
            &format!("session-{}", uuid::Uuid::new_v4()),
        )
        .drive(Stage::Claimed)
        .await;
    let mut request = claimed.lifecycle;
    let generation = request.execution_generation().unwrap().to_owned();
    let fixed_now = Utc::now();
    let mut first = publish_accepted_on_claimed_request(
        node.clone(),
        &mut request,
        &node_did,
        AcceptedFixtureCall {
            turn: 0,
            tool_name: "read",
            tool_call_id: "call-conflict-abort-same-time",
            arguments: serde_json::json!({}),
            await_mode: AwaitMode::Foreground,
            start_running: false,
        },
    )
    .await
    .unwrap();
    let mut second = reload_tool(&first).await;
    let second_generation = generation.clone();

    let (first_result, paused) = ConfigApplyTxn::with_concurrent_write_before_commit(
        first.start_running_at(fixed_now, &generation),
        async move {
            second
                .start_running_at(fixed_now, &second_generation)
                .await
                .expect("competing handle commits while first attempt is paused");
        },
    )
    .await;
    assert!(paused, "first attempt must pause after its pending update");
    let err = first_result.expect_err(
        "confirmed MVCC conflict abort must not latch reuse for a colliding fixture timestamp",
    );
    assert!(format!("{err:#}").contains("no longer pending"), "{err:#}");

    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn ambiguous_commit_on_background_dispatch_at_limit_succeeds_without_double_slot_charge() {
    let home = AgentHome::start("dispatch-ambiguous-bg-limit").await;
    let node = home.node.clone();
    let node_did = home.node_did().to_owned();
    let claimed = ClaimedRequest::client_signed(&home, &home.binding)
        .ids(
            &format!("ambiguous-bg-{}", uuid::Uuid::new_v4()),
            &format!("session-{}", uuid::Uuid::new_v4()),
        )
        .drive(Stage::Claimed)
        .await;
    let mut request = claimed.lifecycle;
    let request_doc_id = request.request().doc_id.clone();
    let mut tool = publish_accepted_on_claimed_request(
        node.clone(),
        &mut request,
        &node_did,
        AcceptedFixtureCall {
            turn: 0,
            tool_name: "bash",
            tool_call_id: "call-ambiguous-bg",
            arguments: serde_json::json!({"command": "echo hi"}),
            await_mode: AwaitMode::Background,
            start_running: false,
        },
    )
    .await
    .unwrap()
    .with_background_limit(BackgroundLimit::resolve(Some(1)));

    let (result, fired) = ConfigApplyTxn::with_post_commit_receipt_loss_for_operation(
        Some("tool_call.start_running_canonical"),
        tool.start_running(),
    )
    .await;
    assert!(fired, "post-commit receipt loss fault must fire");
    result
        .expect("background retry at limit=1 must reuse its own slot rather than failing capacity");

    let durable = load_tool_row(&tool).await;
    assert_eq!(durable["lifecycle_state"].as_str(), Some("running"));
    assert_eq!(durable["await_mode"].as_str(), Some("background"));
    assert_eq!(parse_started_at(&durable), tool.started_at());

    let live_count = tool
        .access()
        .unwrap()
        .transact_readonly("test.count_live_background_slots", move |txn| {
            let request_doc_id = request_doc_id.clone();
            Box::pin(async move {
                crate::call::hook::persistence::count_live_backgrounded_rows_in(
                    txn,
                    &request_doc_id,
                )
                .await
            })
        })
        .await
        .unwrap();
    assert_eq!(live_count, 1);

    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn dispatch_rejects_when_moved_by_another_generation_mode_identity_or_state() {
    let home = AgentHome::start("dispatch-reject-altered").await;
    let node = home.node.clone();
    let node_did = home.node_did().to_owned();
    let claimed = ClaimedRequest::client_signed(&home, &home.binding)
        .ids(
            &format!("reject-altered-{}", uuid::Uuid::new_v4()),
            &format!("session-{}", uuid::Uuid::new_v4()),
        )
        .drive(Stage::Claimed)
        .await;
    let mut request = claimed.lifecycle;
    let generation = request.execution_generation().unwrap().to_owned();
    let fixed_now = Utc::now();

    let wrong_mode = publish_accepted_on_claimed_request(
        node.clone(),
        &mut request,
        &node_did,
        AcceptedFixtureCall {
            turn: 0,
            tool_name: "read",
            tool_call_id: "call-wrong-mode",
            arguments: serde_json::json!({}),
            await_mode: AwaitMode::Foreground,
            start_running: false,
        },
    )
    .await
    .unwrap();
    let wrong_mode_start = wrong_mode.dispatch_start_at(Some(fixed_now)).unwrap();
    let wrong_mode_stage = {
        use gents_protocol::document_query::{fields::agent_tool_call as fields, Input, Update};
        Update::doc(
            wrong_mode.doc_id().unwrap(),
            Input::new().set(fields::AWAIT_MODE, "background"),
        )
        .render()
    };
    let (outcome, _) = replay_start_after_ambiguous_commit(
        &wrong_mode,
        wrong_mode_start,
        fixed_now,
        Some(wrong_mode_stage),
    )
    .await;
    assert_eq!(
        outcome,
        DispatchStartOutcome::Rejected,
        "retry with matching attempt marker but altered await_mode must reject"
    );

    let selected_a_args = serde_json::json!({
        "service_id": "svc-a",
        "tool_name": "tool-a",
        "arguments": {},
    });
    let selected_a = gents_tools::mcp::meta::selected_tool_identity(
        "call_tool",
        &serde_json::to_string(&selected_a_args).unwrap(),
    )
    .expect("valid selected tool identity");
    let wrong_selected = publish_accepted_on_claimed_request(
        node.clone(),
        &mut request,
        &node_did,
        AcceptedFixtureCall {
            turn: 1,
            tool_name: "call_tool",
            tool_call_id: "call-wrong-selected",
            arguments: selected_a_args,
            await_mode: AwaitMode::Foreground,
            start_running: false,
        },
    )
    .await
    .unwrap()
    .with_selected_tool_identity(Some(selected_a));
    let wrong_selected_start = wrong_selected.dispatch_start_at(Some(fixed_now)).unwrap();
    let wrong_selected_stage = {
        use gents_protocol::document_query::{fields::agent_tool_call as fields, Input, Update};
        Update::doc(
            wrong_selected.doc_id().unwrap(),
            Input::new()
                .set(fields::SELECTED_SERVICE_ID, "svc-b")
                .set(fields::SELECTED_TOOL_NAME, "tool-b"),
        )
        .render()
    };
    let (outcome, _) = replay_start_after_ambiguous_commit(
        &wrong_selected,
        wrong_selected_start,
        fixed_now,
        Some(wrong_selected_stage),
    )
    .await;
    assert_eq!(
        outcome,
        DispatchStartOutcome::Rejected,
        "retry with matching attempt marker but altered selected tool must reject"
    );

    let mut superseded = publish_accepted_on_claimed_request(
        node.clone(),
        &mut request,
        &node_did,
        AcceptedFixtureCall {
            turn: 2,
            tool_name: "read",
            tool_call_id: "call-superseded-gen",
            arguments: serde_json::json!({}),
            await_mode: AwaitMode::Foreground,
            start_running: false,
        },
    )
    .await
    .unwrap();
    {
        use gents_protocol::document_query::{
            fields::agent_request as req_fields, fields::agent_tool_call as tool_fields, Input,
            Update,
        };
        let tool_update = Update::doc(
            superseded.doc_id().unwrap(),
            Input::new()
                .set(tool_fields::LIFECYCLE_STATE, "running")
                .set(
                    tool_fields::STARTED_AT,
                    fixed_now.to_rfc3339_opts(SecondsFormat::Nanos, true),
                )
                .set(tool_fields::AWAIT_MODE, "foreground"),
        )
        .render();
        superseded
            .access()
            .unwrap()
            .write_rendered("test.stage_running_for_gen_check", &tool_update)
            .await
            .unwrap();
        let req_update = Update::doc(
            &request.request().doc_id,
            Input::new().set(req_fields::EXECUTION_GENERATION, "other-generation"),
        )
        .render();
        superseded
            .access()
            .unwrap()
            .write_rendered("test.bump_request_generation", &req_update)
            .await
            .unwrap();
    }
    let err = superseded
        .start_running_at(fixed_now, &generation)
        .await
        .expect_err("superseded request generation must reject");
    assert!(
        matches!(
            err.downcast_ref::<ToolDispatchRejection>(),
            Some(ToolDispatchRejection::LostRequestOwnership)
        ),
        "expected LostRequestOwnership, got {err:#}"
    );

    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn ambiguous_commit_on_plugin_effect_dispatch_succeeds_on_retry() {
    let home = AgentHome::start("dispatch-ambiguous-plugin-effect").await;
    let node = home.node.clone();
    let node_did = home.node_did().to_owned();
    let claimed = ClaimedRequest::client_signed(&home, &home.binding)
        .ids(
            &format!("ambiguous-effect-{}", uuid::Uuid::new_v4()),
            &format!("session-{}", uuid::Uuid::new_v4()),
        )
        .drive(Stage::Claimed)
        .await;
    let mut request = claimed.lifecycle;
    let parent = publish_accepted_on_claimed_request(
        node.clone(),
        &mut request,
        &node_did,
        AcceptedFixtureCall {
            turn: 0,
            tool_name: "plugin_parent",
            tool_call_id: "effect-parent-ambiguous",
            arguments: serde_json::json!({}),
            await_mode: AwaitMode::Foreground,
            start_running: true,
        },
    )
    .await
    .unwrap();
    let mut child = parent
        .admit_plugin_effect_with_mode(1, "query", "{}", AwaitMode::Foreground, None)
        .await
        .unwrap();
    let mut competing = reload_tool(&child).await;

    let (result, fired) = ConfigApplyTxn::with_post_commit_receipt_loss_for_operation(
        Some("tool_call.start_running_canonical"),
        child.start_running(),
    )
    .await;
    assert!(fired, "plugin effect post-commit receipt loss must fire");
    result.expect("plugin effect dispatch retry must reuse its own durable running row");

    let durable = load_tool_row(&child).await;
    assert_eq!(durable["lifecycle_state"].as_str(), Some("running"));
    assert_eq!(parse_started_at(&durable), child.started_at());

    let err = competing
        .start_running()
        .await
        .expect_err("competing handle on plugin effect child must reject");
    assert!(format!("{err:#}").contains("no longer pending"), "{err:#}");

    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn ambiguous_commit_on_spawned_background_dispatch_succeeds_on_retry_and_rejects_altered_provenance(
) {
    let home = AgentHome::start("dispatch-ambiguous-spawned").await;
    let node = home.node.clone();
    let node_did = home.node_did().to_owned();
    let claimed = ClaimedRequest::client_signed(&home, &home.binding)
        .ids(
            &format!("ambiguous-spawned-{}", uuid::Uuid::new_v4()),
            &format!("session-{}", uuid::Uuid::new_v4()),
        )
        .drive(Stage::Claimed)
        .await;
    let mut request = claimed.lifecycle;
    let mut parent = publish_accepted_on_claimed_request(
        node.clone(),
        &mut request,
        &node_did,
        AcceptedFixtureCall {
            turn: 0,
            tool_name: gents_protocol::tool_names::PROCESS_TOOL_NAME,
            tool_call_id: "spawn-parent-ambiguous",
            arguments: serde_json::json!({"argv": ["spawn", "background_worker"]}),
            await_mode: AwaitMode::Foreground,
            start_running: true,
        },
    )
    .await
    .unwrap();
    let selected = Some(("svc-bg".to_owned(), "worker".to_owned()));
    let mut child = parent
        .admit_spawned_background(
            SpawnedBackgroundToolAdmission {
                tool_name: "background_worker".into(),
                deadline_at: unreached_deadline_at(),
                selected_tool_identity: selected.clone(),
            },
            "{\"ok\":true}",
        )
        .await
        .unwrap();
    let mut competing = reload_tool(&child).await;

    let (result, fired) = ConfigApplyTxn::with_post_commit_receipt_loss_for_operation(
        Some("tool_call.start_running_spawned_background"),
        child.start_running(),
    )
    .await;
    assert!(fired, "spawned post-commit receipt loss fault must fire");
    result.expect("spawned dispatch retry after ambiguous commit must reuse stored started_at");

    let stored_started_at = child.started_at().expect("spawned child started_at");
    let durable = load_tool_row(&child).await;
    assert_eq!(durable["lifecycle_state"].as_str(), Some("running"));
    assert_eq!(parse_started_at(&durable), Some(stored_started_at));
    assert_eq!(durable["selected_service_id"].as_str(), Some("svc-bg"));
    assert_eq!(durable["selected_tool_name"].as_str(), Some("worker"));

    let competing_err = competing
        .start_running()
        .await
        .expect_err("second handle on spawned child must reject");
    assert!(
        format!("{competing_err:#}").contains("no longer pending"),
        "unexpected error: {competing_err:#}"
    );

    let mut parent_altered = publish_accepted_on_claimed_request(
        node.clone(),
        &mut request,
        &node_did,
        AcceptedFixtureCall {
            turn: 1,
            tool_name: gents_protocol::tool_names::PROCESS_TOOL_NAME,
            tool_call_id: "spawn-parent-altered",
            arguments: serde_json::json!({"argv": ["spawn", "background_worker"]}),
            await_mode: AwaitMode::Foreground,
            start_running: true,
        },
    )
    .await
    .unwrap();
    let mut altered_child = parent_altered
        .admit_spawned_background(
            SpawnedBackgroundToolAdmission {
                tool_name: "background_worker".into(),
                deadline_at: unreached_deadline_at(),
                selected_tool_identity: selected,
            },
            "{\"ok\":true}",
        )
        .await
        .unwrap();
    {
        use gents_protocol::document_query::{fields::agent_tool_call as fields, Input, Update};
        let rendered = Update::doc(
            altered_child.doc_id().unwrap(),
            Input::new()
                .set(fields::SELECTED_SERVICE_ID, "svc-altered")
                .set(fields::SELECTED_TOOL_NAME, "other"),
        )
        .render();
        altered_child
            .access()
            .unwrap()
            .write_rendered("test.alter_spawned_selected_identity", &rendered)
            .await
            .unwrap();
    }
    let altered_err = altered_child
        .start_running()
        .await
        .expect_err("altered selected identity on spawned child must reject");
    assert!(
        format!("{altered_err:#}").contains("no longer pending"),
        "{altered_err:#}"
    );

    node.shutdown().await.expect("shut down test node");
}
