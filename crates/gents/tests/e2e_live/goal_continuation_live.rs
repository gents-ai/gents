use gents_automation::goal::{load_canonical_goal_in_txn, seed_goal_from_access};
use gents_protocol::goal_status::GoalStatus;
use gents_store::graphql::escape_graphql_string;
use serde::Deserialize;

use crate::support::agent_requests::canonical_now;
use crate::support::builder_runtime::submit_request;
use crate::support::live_inference::{
    bind_target, boot_live_agent, live_target, wait_for_assistant_answer, wait_for_request_terminal,
};
use crate::support::trial_store;
use gents_store::test_support::rows_when;
use gents_store::test_support::snapshot_reader::SnapshotReader;
use gents_store::test_support::STALL_CEILING;

#[derive(Debug, Deserialize)]
struct GoalChildRow {
    request_id: String,
    session_id: String,
}

async fn wait_for_goal_child<R>(reader: &R, goal_id: &str) -> GoalChildRow
where
    R: SnapshotReader,
{
    let goal_id = escape_graphql_string(goal_id);
    let query = format!(
        r#"{{
            AgentRequest(
                filter: {{
                    caused_by_trigger_id: {{ _eq: "{goal_id}" }},
                    caused_by_trigger_kind: {{ _eq: "goal" }}
                }},
                order: [{{ created_at: ASC }}],
                limit: 1
            ) {{ request_id session_id }}
        }}"#
    );
    let data = rows_when(reader, "AgentRequest", &query, |data| {
        data["AgentRequest"]
            .as_array()
            .is_some_and(|rows| !rows.is_empty())
    })
    .await;
    serde_json::from_value(data["AgentRequest"][0].clone()).expect("decode goal child")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn durable_goal_continues_with_real_inference_until_model_completes() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn,gents=info")),
        )
        .with_test_writer()
        .try_init();
    let target = live_target().await;

    let db = trial_store("durable-goal-real-inference").await;
    let actors = bind_target(&db, &target).await;
    let node_did = actors.node_did().to_owned();
    let reader = &actors.fixture.access;
    let agent = boot_live_agent(&db, db.node_identity.clone())
        .await
        .expect("boot real-inference goal agent");
    let session_id = "session-durable-goal-real";
    actors
        .create_session_with(serde_json::json!({
            "node_did": node_did,
            "session_id": session_id,
            "requester_did": actors.agent_did(),
            "agent_did": actors.agent_did(),
            "created_at": canonical_now(),
            "relationships_pending": false,
            "title": gents_protocol::session::SessionTitle {
                text: "generated-title".into(),
                source: gents_protocol::session::SessionTitleSource::Generated,
            },
        }))
        .await;
    let initial_request_id = "request-durable-goal-initial";
    submit_request(
        &actors,
        initial_request_id,
        session_id,
        "interactive",
        "This is the initial human turn, not a durable-controller continuation. Do not call goal on this turn. Reply with exactly INITIAL_GOAL_PROGRESS.",
    )
    .await;
    assert_eq!(
        wait_for_request_terminal(reader, initial_request_id).await,
        "completed"
    );
    assert!(
        !wait_for_assistant_answer(reader, initial_request_id, STALL_CEILING)
            .await
            .trim()
            .is_empty()
    );

    let goal = seed_goal_from_access(
        &actors.agent_access,
        &node_did,
        session_id,
        Some(
            r#"Call goal {"argv":["update"],"options":{"status":"complete","reason":"real inference continuation verified"}}. Then acknowledge completion briefly."#,
        ),
        Some(GoalStatus::Active),
        Some(Some(20_000)),
        None,
    )
    .await
    .expect("create durable goal");

    let child = wait_for_goal_child(reader, &goal.goal_id).await;
    assert_eq!(child.session_id, session_id);
    assert_eq!(
        wait_for_request_terminal(reader, &child.request_id).await,
        "completed"
    );
    let answer = wait_for_assistant_answer(reader, &child.request_id, STALL_CEILING).await;
    assert!(
        !answer.trim().is_empty(),
        "real continuation response omitted completion marker: {answer:?}"
    );

    let persisted = reader
        .transact_readonly("test.live_goal.load", |txn| {
            let node_did = &node_did;
            Box::pin(async move { load_canonical_goal_in_txn(txn, node_did, session_id).await })
        })
        .await
        .expect("load durable goal")
        .expect("durable goal exists");
    assert_eq!(persisted.parsed_status(), Some(GoalStatus::Complete));

    agent.shutdown().await;
}
