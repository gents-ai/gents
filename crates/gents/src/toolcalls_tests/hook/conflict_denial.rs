use super::*;
use crate::test_support::tools::HeldTool;
use gents_session::request::lifecycle::renew_execution_lease_once_at_with_access;
use gents_store::test_support::paused_transaction::{
    PausedTransaction,
    TransactionCheckpoint::{Begin, Commit},
};
use gents_store::test_support::STALL_CEILING;
use gents_toolcalls::test_support::background_hook::{budget_hook_fixture, tool_row};
use tokio::sync::Notify;

const START: &str = "tool_call.start_running_canonical";
const ADMIT: &str = "tool_call.admit_spawned_background";
const RECEIPT: &str = "tool_call.complete_delivery";
const REFUSAL: &str = "tool_call.fail_raw_with_presentation";

/// A lease renewal committing under every attempt of the admission is a real
/// writer of the request row it fenced on. Once the attempts are spent the call
/// alone is refused and may be called again.
#[tokio::test]
async fn an_admission_that_loses_every_attempt_is_refused_and_the_turn_goes_on() {
    let release = Arc::new(Notify::new());
    let entered = Arc::new(Notify::new());
    let tools: Vec<Box<dyn gents_loop::tool::ToolDyn>> = vec![Box::new(HeldTool::notified(
        "held_1",
        "Work held until the test ends",
        json!({"type":"object","properties":{}}),
        "completed",
        entered.clone(),
        release.clone(),
    ))];
    let registry = BackgroundToolRegistry::from_config(
        tools,
        &gents_tools::surface::BackgroundToolConfig {
            allowlist: vec!["held_1".into()],
            ..Default::default()
        },
    );
    let executions = BackgroundExecutionRegistry::default().with_release_wait(STALL_CEILING);
    let fixture = budget_hook_fixture(
        "conflict-denial",
        registry,
        executions.clone(),
        gents_automation::lifecycle_hooks::composition(),
    )
    .await;
    let hook = &fixture.hook;
    hook.on_completion_call(&user_text_message("admit background work"), &[])
        .await;
    let id = "denied-1";
    let args = json!({"argv": ["spawn", "held_1"], "options": {"arguments": {}}});
    let message = Message::Assistant {
        request_id: None,
        id: Some("denial-turn".into()),
        content: vec![AssistantContent::ToolCall(ToolCall {
            raw_arguments: None,
            id: id.into(),
            call_id: None,
            function: ToolFunction {
                name: "process".into(),
                arguments: args.clone(),
            },
            signature: None,
            additional_params: None,
        })],
    };
    publish_and_adopt_tool_turns(hook, &[(id, None)], message).await;
    let doc = hook.active_request_doc_id().await.unwrap();
    let lease_read = format!(
        r#"{{AgentRequest(filter:{{_docID:{{_eq:"{}"}}}}){{execution_generation execution_lease_expires_at}}}}"#,
        gents_store::graphql::escape_graphql_string(&doc)
    );
    let envelope = gents_loop::tool::ToolCallEnvelope::default();
    let args = args.to_string();
    let mut call = PausedTransaction::named_attempts(
        &[START, ADMIT, RECEIPT, REFUSAL],
        hook.on_tool_call("process", None, id, &args, &envelope),
    );
    assert_eq!(call.next_checkpoint().await, Some(Begin(START)));
    assert_eq!(call.next_checkpoint().await, Some(Commit(START)));
    assert_eq!(call.next_checkpoint().await, Some(Begin(ADMIT)));
    let mut aborts = 0;
    let mut reached = call.next_checkpoint().await;
    while reached == Some(Commit(ADMIT)) {
        let row =
            fixture.access.execute(&lease_read).await.unwrap()["data"]["AgentRequest"][0].clone();
        let deadline: chrono::DateTime<chrono::Utc> = row["execution_lease_expires_at"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        renew_execution_lease_once_at_with_access(
            &fixture.access,
            &doc,
            row["execution_generation"].as_str().unwrap(),
            deadline,
            deadline - chrono::TimeDelta::milliseconds(1),
        )
        .await
        .unwrap();
        reached = call.next_checkpoint().await;
        if reached == Some(Begin(ADMIT)) {
            aborts += 1;
            reached = call.next_checkpoint().await;
        }
    }
    assert!(
        aborts >= gents_store::config_client::TRANSACT_CONFLICT_MAX_RETRIES,
        "the admission gave up after {aborts} aborts"
    );
    let action = call.finish().await;
    let ToolCallHookAction::Skip { reason } = action else {
        panic!("a conflict must refuse the call, not end the turn: {action:?}");
    };
    let payload: serde_json::Value = serde_json::from_str(&reason).unwrap();
    assert_eq!(payload["retryable"], true);
    assert_eq!(payload["failure_class"], "service_unavailable");
    assert_eq!(
        tool_row(&fixture.access, &fixture.session_id, id).await["lifecycle_state"],
        "failed"
    );
    assert_eq!(hook.stats().persistence_failures, 1);
    release.notify_one();
    fixture.db.node.shutdown().await.unwrap();
}
