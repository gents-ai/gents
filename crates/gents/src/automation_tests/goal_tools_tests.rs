use std::sync::Arc;

use gents_inference::llm::{HookAction, ToolCallHookAction};
use gents_store::identity::NodeIdentity;
use gents_toolcalls::call::hook::fixtures::*;
use gents_toolcalls::call::hook::{DefraSessionHook, FailurePolicy};
use serde_json::json;

mod goal_context;
mod goal_latency;

#[nuclei::test]
async fn authorized_goal_hook_derives_ownership_and_runs_create_get_update_lifecycle() {
    let db = gents_store::test_support::TestStore::start(
        "goal-hook-create",
        gents_automation::lifecycle_hooks::composition(),
    )
    .await;
    let node = db.node.clone();
    let identity = gents_store::test_support::held_runtime_identity(db.node_identity.did());
    let mut hook =
        DefraSessionHook::with_identity(node.clone(), identity.did(), FailurePolicy::default())
            .with_goal_tool_authority(true, true)
            .with_goal_tools(Arc::new(
                gents_automation::goal::goal_tools::GoalToolAnswers,
            ));
    assert!(matches!(
        hook.on_completion_call(&user_text_message("start"), &[])
            .await,
        HookAction::Continue
    ));
    let session_id = hook.session_id().await.unwrap();
    bind_managed_hook_request(&mut hook, "goal-request", &identity).await;
    let access = hook.actor_access().unwrap();

    accept_hook_tool_call(
        &hook,
        "goal-create-forged",
        gents_protocol::goal_names::GOAL_TOOL_NAME,
        r#"{"argv":["create"],"options":{"objective":"ship","node_did":"did:test:other","session_id":"other"}}"#,
        None,
    )
    .await;
    let forged = hook
        .on_tool_call(
            gents_protocol::goal_names::GOAL_TOOL_NAME,
            None,
            "goal-create-forged",
            r#"{"argv":["create"],"options":{"objective":"ship","node_did":"did:test:other","session_id":"other"}}"#,
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await;
    assert!(
        matches!(forged, ToolCallHookAction::Skip { .. }),
        "unexpected forged create action: {forged:?}"
    );
    assert!(access
        .transact_readonly("test.hook_goal", |txn| {
            Box::pin(gents_automation::goal::load_canonical_goal_in_txn(
                txn,
                identity.did(),
                &session_id,
            ))
        })
        .await
        .unwrap()
        .is_none());

    accept_hook_tool_call(
        &hook,
        "goal-create-valid",
        gents_protocol::goal_names::GOAL_TOOL_NAME,
        r#"{"argv":["create"],"options":{"objective":"ship","token_budget":1000}}"#,
        None,
    )
    .await;
    let created = hook
        .on_tool_call(
            gents_protocol::goal_names::GOAL_TOOL_NAME,
            None,
            "goal-create-valid",
            r#"{"argv":["create"],"options":{"objective":"ship","token_budget":1000}}"#,
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await;
    assert!(matches!(created, ToolCallHookAction::Skip { .. }));
    let goal = access
        .transact_readonly("test.hook_goal", |txn| {
            Box::pin(gents_automation::goal::load_canonical_goal_in_txn(
                txn,
                identity.did(),
                &session_id,
            ))
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(goal.node_did, identity.did());
    assert_eq!(goal.session_id, session_id);
    assert_eq!(goal.objective, "ship");
    assert_eq!(goal.token_budget, Some(1000));

    accept_hook_tool_call(
        &hook,
        "goal-update-forged",
        gents_protocol::goal_names::GOAL_TOOL_NAME,
        r#"{"argv":["update"],"options":{"status":"complete","session_id":"other"}}"#,
        None,
    )
    .await;
    let forged_update = hook
        .on_tool_call(
            gents_protocol::goal_names::GOAL_TOOL_NAME,
            None,
            "goal-update-forged",
            r#"{"argv":["update"],"options":{"status":"complete","session_id":"other"}}"#,
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await;
    assert!(matches!(forged_update, ToolCallHookAction::Skip { .. }));
    assert_eq!(
        access
            .transact_readonly("test.hook_goal", |txn| {
                Box::pin(gents_automation::goal::load_canonical_goal_in_txn(
                    txn,
                    identity.did(),
                    &session_id,
                ))
            })
            .await
            .unwrap()
            .unwrap()
            .parsed_status(),
        Some(gents_protocol::goal_status::GoalStatus::Active)
    );

    for (id, args) in [
        (
            "goal-edit-valid",
            r#"{"argv":["update"],"options":{"objective":"verify","token_budget":200}}"#,
        ),
        (
            "goal-edit-retry",
            r#"{"argv":["update"],"options":{"status":"active","objective":"verify","token_budget":200}}"#,
        ),
        (
            "goal-edit-forged",
            r#"{"argv":["update"],"options":{"objective":"other","session_id":"other"}}"#,
        ),
        (
            "goal-edit-blank",
            r#"{"argv":["update"],"options":{"objective":"  "}}"#,
        ),
        (
            "goal-edit-terminal-mix",
            r#"{"argv":["update"],"options":{"status":"complete","objective":"other"}}"#,
        ),
    ] {
        accept_hook_tool_call(
            &hook,
            id,
            gents_protocol::goal_names::GOAL_TOOL_NAME,
            args,
            None,
        )
        .await;
        assert!(matches!(
            hook.on_tool_call(
                gents_protocol::goal_names::GOAL_TOOL_NAME,
                None,
                id,
                args,
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await,
            ToolCallHookAction::Skip { .. }
        ));
        let updated = access
            .transact_readonly("test.hook_goal", |txn| {
                Box::pin(gents_automation::goal::load_canonical_goal_in_txn(
                    txn,
                    identity.did(),
                    &session_id,
                ))
            })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(updated.objective, "verify", "{id}");
        assert_eq!(updated.token_budget, Some(200), "{id}");
        assert_eq!(
            updated.parsed_status(),
            Some(gents_protocol::goal_status::GoalStatus::Active),
            "{id}"
        );
        assert_eq!(updated.goal_id, goal.goal_id, "{id}");
    }

    accept_hook_tool_call(
        &hook,
        "goal-get-valid",
        gents_protocol::goal_names::GOAL_TOOL_NAME,
        r#"{"argv":["get"]}"#,
        None,
    )
    .await;
    assert!(matches!(
        hook.on_tool_call(
            gents_protocol::goal_names::GOAL_TOOL_NAME,
            None,
            "goal-get-valid",
            r#"{"argv":["get"]}"#,
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await,
        ToolCallHookAction::Skip { .. }
    ));
    accept_hook_tool_call(
        &hook,
        "goal-update-valid",
        gents_protocol::goal_names::GOAL_TOOL_NAME,
        r#"{"argv":["update"],"options":{"status":"complete","reason":"done"}}"#,
        None,
    )
    .await;
    assert!(matches!(
        hook.on_tool_call(
            gents_protocol::goal_names::GOAL_TOOL_NAME,
            None,
            "goal-update-valid",
            r#"{"argv":["update"],"options":{"status":"complete","reason":"done"}}"#,
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await,
        ToolCallHookAction::Skip { .. }
    ));
    assert_eq!(
        access
            .transact_readonly("test.hook_goal", |txn| {
                Box::pin(gents_automation::goal::load_canonical_goal_in_txn(
                    txn,
                    identity.did(),
                    &session_id,
                ))
            })
            .await
            .unwrap()
            .unwrap()
            .parsed_status(),
        Some(gents_protocol::goal_status::GoalStatus::Complete)
    );

    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn control_tool_completion_failure_never_reauthorizes_dispatch() {
    let replays =
        gents_lean_vocab::families::dispatch_observation_contracts_control_replay::cases();
    for replay in &replays {
        assert!(
            replay
                .input
                .inputs
                .iter()
                .all(|step| step.acknowledged && step.policy_allows),
            "{}: the control scenario elects acknowledged, allowed attempts",
            replay.input.name
        );
    }
    for case in gents_lean_vocab::families::contracts_goal_create_committed::cases::<
        gents_automation::goal::GoalCreateDisposition,
    >() {
        let goal_case = &case.input;
        let args =
            json!({"argv": ["create"], "options": {"objective": goal_case.objective}}).to_string();
        for policy in [FailurePolicy::FailOpen, FailurePolicy::FailClosed] {
            let mut completion_mutation = None;
            for inject in [false, true] {
                let db = gents_store::test_support::TestStore::start(
                    "goal-dispatch-replay",
                    gents_automation::lifecycle_hooks::composition(),
                )
                .await;
                let node = db.node.clone();
                let identity =
                    gents_store::test_support::held_runtime_identity(db.node_identity.did());
                let mut hook =
                    DefraSessionHook::with_identity(node.clone(), identity.did(), policy)
                        .with_goal_tool_authority(goal_case.goal_tools, goal_case.goal_create)
                        .with_goal_tools(Arc::new(
                            gents_automation::goal::goal_tools::GoalToolAnswers,
                        ));
                assert!(matches!(
                    hook.on_completion_call(&user_text_message("Create a goal"), &[])
                        .await,
                    HookAction::Continue
                ));
                let session = hook.session_id().await.unwrap();
                bind_managed_hook_request(&mut hook, "control-receipt", &identity).await;
                let access = hook.actor_access().unwrap();
                accept_hook_tool_call(&hook, "control-call", "goal", &args, None).await;
                let (action, trace) =
                    gents_store::config_client::ConfigApplyTxn::with_successful_mutation_failure_and_trace(
                        completion_mutation,
                        hook.on_tool_call("goal", None, "control-call", &args, &gents_loop::tool::ToolCallEnvelope::default()),
                    )
                    .await;
                let mutations = trace.len();
                let goal = access
                    .transact_readonly("test.hook_control_goal", |txn| {
                        Box::pin(gents_automation::goal::load_canonical_goal_in_txn(
                            txn,
                            identity.did(),
                            &session,
                        ))
                    })
                    .await
                    .unwrap();
                case.check(match goal {
                    Some(_) => gents_automation::goal::GoalCreateDisposition::Fresh,
                    None => gents_automation::goal::GoalCreateDisposition::Denied,
                });
                let goal = goal.expect("the control effect committed before completion");
                assert_eq!(goal.objective, goal_case.objective);
                if inject {
                    assert_eq!(Some(mutations), completion_mutation, "fault must fire");
                    assert!(
                        matches!(action, ToolCallHookAction::Terminate { .. }),
                        "{action:?}"
                    );
                    let row = fetch_tool_call_row(&hook, &session, "control-call").await;
                    let again = hook
                        .on_tool_call(
                            "goal",
                            None,
                            "control-call",
                            &args,
                            &gents_loop::tool::ToolCallEnvelope::default(),
                        )
                        .await;
                    for replay in &replays {
                        replay.check(Some(gents_lean_vocab::families::dispatch_observation_contracts_control_replay::ControlReplayOutput {
                            elected_running: row["lifecycle_state"].as_str() == Some("running"),
                            replay_may_invoke: matches!(again, ToolCallHookAction::Continue),
                        }));
                    }
                    let after = access
                        .transact_readonly("test.hook_control_goal", |txn| {
                            Box::pin(gents_automation::goal::load_canonical_goal_in_txn(
                                txn,
                                identity.did(),
                                &session,
                            ))
                        })
                        .await
                        .unwrap()
                        .unwrap();
                    assert_eq!(
                        serde_json::to_value(after).unwrap(),
                        serde_json::to_value(goal).unwrap(),
                        "replay must not alter the committed goal"
                    );
                } else {
                    assert!(
                        matches!(action, ToolCallHookAction::Skip { .. }),
                        "{action:?}"
                    );
                    let completion = trace
                        .iter()
                        .rposition(|operation| {
                            *operation != Some("session.publish_child_relationships")
                        })
                        .expect("the control call commits its completion")
                        + 1;
                    completion_mutation = Some(completion);
                }
                hook_execution_fixtures()
                    .lock()
                    .await
                    .remove(&hook_execution_fixture_key(&hook, "control-receipt"));
                node.shutdown().await.expect("shut down test node");
            }
        }
    }
}
