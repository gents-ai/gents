use gents_documents::test_support::AdmitAllProfiles;
use gents_protocol::operations::session::{KeepReason, RetentionPlanInput, RetentionPlanRow};
use gents_store::collection::Collection;
use gents_store::config_client::ConfigAccess;
use gents_store::identity::NodeIdentity;
use serde_json::{json, Value};

use crate::test_support::{file_row, AgentHome};

const NOW: u64 = 1_800_000_000;
const OLDER_THAN: u64 = 7 * 24 * 60 * 60;

fn at(offset_secs: i64) -> String {
    chrono::DateTime::from_timestamp(NOW as i64 + offset_secs, 0)
        .unwrap()
        .to_rfc3339()
}

fn old() -> String {
    at(-8 * 24 * 60 * 60)
}

fn input(home: &AgentHome) -> RetentionPlanInput {
    RetentionPlanInput {
        node_did: home.node_did().to_owned(),
        older_than_secs: OLDER_THAN,
        now: NOW,
        include_kept: true,
    }
}

async fn create_session(home: &AgentHome, session_id: &str, last_activity_at: &str) -> String {
    create_session_started_by(home, session_id, last_activity_at, None).await
}

async fn create_session_started_by(
    home: &AgentHome,
    session_id: &str,
    last_activity_at: &str,
    started_by: Option<&str>,
) -> String {
    let node_did = home.node_did().to_owned();
    let agent_did = home.agent_did().to_owned();
    let requester = home.user.did().to_owned();
    home.agent_access
        .transact_write("test.retention.create_session", |txn| {
            let node_did = node_did.clone();
            let agent_did = agent_did.clone();
            let requester = requester.clone();
            let last_activity_at = last_activity_at.to_owned();
            let started_by = started_by.map(str::to_owned);
            Box::pin(async move {
                let (agent_doc, _) = gents_documents::read_desired_state_record_in_txn(
                    txn,
                    Collection::Agent,
                    &node_did,
                    &agent_did,
                )
                .await?
                .ok_or_else(|| anyhow::anyhow!("fixture Agent unavailable"))?;
                let mut fields = json!({
                    "_agentID": agent_doc,
                    "session_id": session_id,
                    "node_did": node_did,
                    "requester_did": requester,
                    "agent_did": agent_did,
                    "created_at": "2026-01-01T00:00:00Z",
                    "closed_at": "2026-01-02T00:00:00Z",
                    "relationships_pending": true,
                    "observation": { "last_activity_at": last_activity_at },
                });
                if let Some(started_by) = &started_by {
                    fields["started_by_node_did"] = json!(node_did);
                    fields["started_by_session_id"] = json!(started_by);
                }
                let created = txn
                    .execute_client_signed_create(
                        "mutation($input: AgentSessionMutationInputArg!) { create_AgentSession(input: $input) { _docID } }",
                        &json!({ "input": fields }),
                        gents_protocol::schemas::AGENT_SESSION,
                    )
                    .await?;
                let doc = gents_store::graphql::created_doc_id(&created, "AgentSession")?;
                crate::session::stage_created_session_relationships_in_txn(
                    txn,
                    &doc,
                    &agent_doc,
                    &identity::Did::new(&agent_did)?,
                )
                .await?;
                Ok::<_, anyhow::Error>(doc)
            })
        })
        .await
        .expect("create fixture session");

    session_id.to_owned()
}

async fn planned(home: &AgentHome) -> Vec<RetentionPlanRow> {
    super::plan(&home.user_access, &input(home))
        .await
        .unwrap()
        .sessions
}

async fn decision(home: &AgentHome, session_id: &str) -> (bool, Option<KeepReason>) {
    let rows = planned(home).await;
    let row = rows
        .iter()
        .find(|row| row.session_id == session_id)
        .unwrap_or_else(|| panic!("session {session_id} missing from {}", rows.len()));
    (row.delete, row.reason)
}

async fn apply(access: &ConfigAccess, docs: Vec<(Collection, Value)>) {
    let plan = gents_documents::DesiredStateApplyPlan::new(
        docs.into_iter()
            .map(
                |(collection, value)| gents_documents::DesiredStateApplyDocument {
                    collection,
                    add: value.clone(),
                    update: value,
                },
            )
            .collect(),
    )
    .expect("desired state plan");
    access
        .transact_write("test.retention.apply", |txn| {
            let plan = &plan;
            Box::pin(async move {
                gents_documents::apply_desired_state_plan(txn, plan, &AdmitAllProfiles)
                    .await
                    .map(|_| ())
            })
        })
        .await
        .expect("apply configuration");
}

async fn create_trigger_and_task(
    home: &AgentHome,
    task_id: &str,
    trigger_id: &str,
    session_id_template: &str,
    enabled: bool,
) {
    let node_did = home.node_did().to_owned();
    apply(
        &home.user_access,
        vec![
            (
                Collection::EventSource,
                json!({
                    "node_did": node_did,
                    "event_source_id": "events",
                    "source_collection": "AlertItem",
                }),
            ),
            (
                Collection::Task,
                json!({
                    "node_did": node_did,
                    "task_id": task_id,
                    "agent_did": home.agent_did(),
                    "prompt_template": "run",
                }),
            ),
            (
                Collection::Trigger,
                json!({
                    "node_did": node_did,
                    "trigger_id": trigger_id,
                    "task_id": task_id,
                    "source": { "kind": "event", "event_source_id": "events" },
                    "session_id_template": session_id_template,
                    "enabled": enabled,
                }),
            ),
        ],
    )
    .await;
}

async fn file(
    home: &AgentHome,
    session_id: &str,
    collection: (&str, &str),
    mut row: Value,
) -> String {
    row["node_did"] = home.node_did().into();
    row["session_id"] = session_id.into();
    row["agent_did"] = home.agent_did().into();
    file_row(
        &home.agent_access,
        home.node_did(),
        session_id,
        home.agent_did(),
        collection,
        row,
    )
    .await
}

async fn count(home: &AgentHome, collection: &str) -> usize {
    let response = home
        .user_access
        .execute(&format!("{{ {collection} {{ _docID }} }}"))
        .await
        .unwrap();
    response["data"][collection].as_array().unwrap().len()
}

async fn rows(home: &AgentHome) -> [usize; 3] {
    [
        count(home, "AgentSession").await,
        count(home, "AgentRequest").await,
        count(home, "AgentToolCall").await,
    ]
}

#[nuclei::test]
async fn retention_plan_keeps_sessions_with_live_or_recent_work_and_deletes_idle_ones() {
    let home = AgentHome::start("retention-plan-work").await;
    let idle = create_session(&home, "idle", &old()).await;
    let with_request = create_session(&home, "with-request", &old()).await;
    let with_call = create_session(&home, "with-call", &old()).await;
    let with_goal = create_session(&home, "with-goal", &old()).await;
    let recent = create_session(&home, "recent", &at(-3600)).await;
    let null_call = create_session(&home, "null-call", &old()).await;

    file(
        &home,
        &with_request,
        ("AgentRequest", gents_protocol::schemas::AGENT_REQUEST),
        json!({
            "request_id": "pending-request",
            "purpose": "normal",
            "node_did": home.node_did(),
            "requester_did": home.user.did(),
            "session_id": with_request,
            "agent_did": home.agent_did(),
            "content": "pending",
            "lifecycle_state": "pending",
            "created_at": "2026-01-01T00:00:00Z",
        }),
    )
    .await;
    file(
        &home,
        &with_call,
        ("AgentToolCall", gents_protocol::schemas::AGENT_TOOL_CALL),
        json!({
            "tool_call_id": "running-call",
            "request_id": "running-request",
            "message_sequence": 1,
            "tool_name": "agent",
            "lifecycle_state": "running",
        }),
    )
    .await;
    file(
        &home,
        &with_goal,
        ("Goal", gents_protocol::schemas::GOAL),
        json!({
            "goal_id": "active-goal",
            "session_doc_id": with_goal,
            "requester_did": home.user.did(),
            "creator_did": home.user.did(),
            "creation_key": "active-goal-key",
            "objective": "keep going",
            "status": "active",
        }),
    )
    .await;
    file(
        &home,
        &null_call,
        ("AgentToolCall", gents_protocol::schemas::AGENT_TOOL_CALL),
        json!({
            "tool_call_id": "unset-call",
            "request_id": "unset-request",
            "message_sequence": 1,
            "tool_name": "agent",
            "lifecycle_state": null,
        }),
    )
    .await;

    let before = rows(&home).await;
    assert_eq!(decision(&home, &idle).await, (true, None));
    assert_eq!(
        decision(&home, &with_request).await,
        (false, Some(KeepReason::LiveRequest))
    );
    assert_eq!(
        decision(&home, &with_call).await,
        (false, Some(KeepReason::OpenWork))
    );
    assert_eq!(
        decision(&home, &with_goal).await,
        (false, Some(KeepReason::ActiveGoal))
    );
    assert_eq!(
        decision(&home, &recent).await,
        (false, Some(KeepReason::RecentActivity))
    );
    assert_eq!(
        decision(&home, &null_call).await,
        (false, Some(KeepReason::OpenWork))
    );

    assert_eq!(rows(&home).await, before);
}

#[nuclei::test]
async fn retention_plan_keeps_sessions_named_by_disabled_triggers_and_their_parents() {
    let home = AgentHome::start("retention-plan-named").await;
    let named = create_session(&home, "named-session", &old()).await;
    let parent = create_session(&home, "parent-session", &old()).await;
    let child = create_session_started_by(&home, "child-session", &old(), Some(&parent)).await;
    let other = create_session(&home, "other-session", &old()).await;

    create_trigger_and_task(&home, "named-task", "named-trigger", "named-session", false).await;
    file(
        &home,
        &child,
        ("AgentRequest", gents_protocol::schemas::AGENT_REQUEST),
        json!({
            "request_id": "child-request",
            "purpose": "normal",
            "node_did": home.node_did(),
            "requester_did": home.user.did(),
            "session_id": child,
            "agent_did": home.agent_did(),
            "content": "pending",
            "lifecycle_state": "pending",
            "created_at": "2026-01-01T00:00:00Z",
        }),
    )
    .await;

    assert_eq!(
        decision(&home, &named).await,
        (false, Some(KeepReason::NamedBy))
    );
    assert_eq!(
        decision(&home, &child).await,
        (false, Some(KeepReason::LiveRequest))
    );
    assert_eq!(
        decision(&home, &parent).await,
        (false, Some(KeepReason::KeptParent))
    );
    assert_eq!(decision(&home, &other).await, (true, None));
}

#[nuclei::test]
async fn retention_plan_treats_every_session_of_a_templated_task_agent_as_unknown() {
    let home = AgentHome::start("retention-plan-templated").await;
    let plain = create_session(&home, "plain-session", &old()).await;
    create_trigger_and_task(
        &home,
        "templated-task",
        "templated-trigger",
        "{{ doc.lead_session_id }}",
        true,
    )
    .await;

    assert_eq!(
        decision(&home, &plain).await,
        (false, Some(KeepReason::Unknown))
    );
}
