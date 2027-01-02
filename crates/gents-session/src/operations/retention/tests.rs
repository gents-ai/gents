use std::collections::BTreeMap;

use gents_documents::test_support::AdmitAllProfiles;
use gents_protocol::background_completion::CompletionDelivery;
use gents_protocol::goal_status::GoalStatus;
use gents_protocol::operations::session::{
    ClosedSession, KeepReason, RetentionPlanInput, RetentionPlanRow, SessionOperationError,
};
use gents_protocol::session::{SessionFork, SessionProvenance};
use gents_protocol::tool_call::ToolCallState;
use gents_protocol::tool_names::ASK_TOOL_NAME;
use gents_store::collection::Collection;
use gents_store::config_client::ConfigAccess;
use gents_store::identity::{KeyIdentity, NodeIdentity};
use gents_store::test_support::grant_operator_user;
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
    create_session_started_by(home, session_id, Some(last_activity_at), None, None).await
}

async fn create_session_started_by(
    home: &AgentHome,
    session_id: &str,
    last_activity_at: Option<&str>,
    started_by: Option<&str>,
    provenance: Option<&SessionProvenance>,
) -> String {
    let node_did = home.node_did().to_owned();
    let agent_did = home.agent_did().to_owned();
    let requester = home.user.did().to_owned();
    let provenance = provenance.map(|value| serde_json::to_value(value).expect("provenance"));
    home.agent_access
        .transact_write("test.retention.create_session", |txn| {
            let node_did = node_did.clone();
            let agent_did = agent_did.clone();
            let requester = requester.clone();
            let last_activity_at = last_activity_at.map(str::to_owned);
            let started_by = started_by.map(str::to_owned);
            let provenance = provenance.clone();
            Box::pin(async move {
                let (agent_doc, _) = gents_documents::read_desired_state_record_in_txn(
                    txn,
                    Collection::Agent,
                    &node_did,
                    &agent_did,
                )
                .await?
                .ok_or_else(|| anyhow::anyhow!("fixture Agent unavailable"))?;
                let observation = match &last_activity_at {
                    Some(last_activity_at) => json!({ "last_activity_at": last_activity_at }),
                    None => json!({}),
                };
                let mut fields = json!({
                    "_agentID": agent_doc,
                    "session_id": session_id,
                    "node_did": node_did,
                    "requester_did": requester,
                    "agent_did": agent_did,
                    "created_at": "2026-01-01T00:00:00Z",
                    "closed_at": "2026-01-02T00:00:00Z",
                    "relationships_pending": true,
                    "observation": observation,
                });
                if let Some(started_by) = &started_by {
                    fields["started_by_node_did"] = json!(node_did);
                    fields["started_by_session_id"] = json!(started_by);
                }
                if let Some(provenance) = &provenance {
                    fields["provenance"] = provenance.clone();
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

async fn session_doc_id(home: &AgentHome, session_id: &str) -> String {
    let response = home
        .user_access
        .execute(&format!(
            r#"{{ AgentSession(filter: {{ session_id: {{ _eq: "{}" }} }}) {{ _docID }} }}"#,
            gents_store::graphql::escape_graphql_string(session_id)
        ))
        .await
        .unwrap();
    response["data"]["AgentSession"][0]["_docID"]
        .as_str()
        .expect("session document")
        .to_owned()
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
    let with_goal_doc = session_doc_id(&home, &with_goal).await;
    file(
        &home,
        &with_goal,
        ("Goal", gents_protocol::schemas::GOAL),
        json!({
            "goal_id": "active-goal",
            "session_doc_id": with_goal_doc,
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
    let child_activity = old();
    let child = create_session_started_by(
        &home,
        "child-session",
        Some(&child_activity),
        Some(&parent),
        None,
    )
    .await;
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

#[nuclei::test]
async fn retention_plan_keeps_every_kind_of_unfinished_work() {
    let home = AgentHome::start("retention-plan-unfinished").await;
    let mut expected: Vec<(String, bool, Option<KeepReason>)> = Vec::new();

    let goals = [
        (GoalStatus::Active, false, Some(KeepReason::ActiveGoal)),
        (GoalStatus::Paused, false, Some(KeepReason::ActiveGoal)),
        (GoalStatus::Blocked, false, Some(KeepReason::ActiveGoal)),
        (
            GoalStatus::UsageLimited,
            false,
            Some(KeepReason::ActiveGoal),
        ),
        (
            GoalStatus::BudgetLimited,
            false,
            Some(KeepReason::ActiveGoal),
        ),
        (GoalStatus::Complete, true, None),
        (GoalStatus::Stopped, true, None),
    ];
    for (status, delete, reason) in goals {
        let session_id = format!("goal-{}", status.as_str());
        let session = create_session(&home, &session_id, &old()).await;
        let doc = session_doc_id(&home, &session).await;
        file(
            &home,
            &session,
            ("Goal", gents_protocol::schemas::GOAL),
            json!({
                "goal_id": session_id,
                "session_doc_id": doc,
                "requester_did": home.user.did(),
                "creator_did": home.user.did(),
                "creation_key": format!("goal-key-{}", status.as_str()),
                "objective": "keep going",
                "status": status.as_str(),
            }),
        )
        .await;
        expected.push((session_id, delete, reason));
    }

    for (session_id, state, delete, reason) in [
        (
            "control-pending",
            "pending",
            false,
            Some(KeepReason::OpenWork),
        ),
        ("control-done", "done", true, None),
    ] {
        let session = create_session(&home, session_id, &old()).await;
        let doc = session_doc_id(&home, &session).await;
        file(
            &home,
            &session,
            (
                "AgentToolControl",
                gents_protocol::schemas::AGENT_TOOL_CONTROL,
            ),
            json!({
                "client_did": home.user.did(),
                "intent_id": format!("{session_id}-intent"),
                "intent_json": "{}",
                "agent_did": home.agent_did(),
                "session_id": session,
                "session_doc_id": doc,
                "requester_did": home.user.did(),
                "request_doc_id": format!("{session_id}-request"),
                "tool_call_id": format!("{session_id}-call"),
                "tool_call_doc_id": format!("{session_id}-call-doc"),
                "action": "run",
                "state": state,
                "outcome_json": "{}",
            }),
        )
        .await;
        expected.push((session_id.to_owned(), delete, reason));
    }

    let owed = create_session(&home, "call-owed", &old()).await;
    file(
        &home,
        &owed,
        ("AgentToolCall", gents_protocol::schemas::AGENT_TOOL_CALL),
        json!({
            "tool_call_id": "call-owed",
            "request_id": "owed-request",
            "message_sequence": 1,
            "tool_name": "agent",
            "lifecycle_state": ToolCallState::Completed.as_str(),
            "status": CompletionDelivery::Pending { reason: None }.render(),
        }),
    )
    .await;
    expected.push(("call-owed".to_owned(), false, Some(KeepReason::OpenWork)));

    let settled = create_session(&home, "call-settled", &old()).await;
    file(
        &home,
        &settled,
        ("AgentToolCall", gents_protocol::schemas::AGENT_TOOL_CALL),
        json!({
            "tool_call_id": "call-settled",
            "request_id": "settled-request",
            "message_sequence": 1,
            "tool_name": "agent",
            "lifecycle_state": ToolCallState::Completed.as_str(),
        }),
    )
    .await;
    expected.push(("call-settled".to_owned(), true, None));

    let missing_activity =
        create_session_started_by(&home, "missing-activity", None, None, None).await;
    expected.push((missing_activity, false, Some(KeepReason::Unknown)));
    let bad_activity = create_session(&home, "bad-activity", "not a time").await;
    expected.push((bad_activity, false, Some(KeepReason::Unknown)));

    for (session_id, delete, reason) in expected {
        assert_eq!(
            decision(&home, &session_id).await,
            (delete, reason),
            "session {session_id}"
        );
    }
}

#[nuclei::test]
async fn retention_plan_keeps_the_source_of_a_kept_fork() {
    let home = AgentHome::start("retention-plan-fork-source").await;
    let source = create_session(&home, "source", &old()).await;
    create_session_started_by(
        &home,
        "fork",
        Some(&at(-3600)),
        None,
        Some(&fork_provenance(&source)),
    )
    .await;
    let old_source = create_session(&home, "old-source", &old()).await;
    let old_fork = create_session_started_by(
        &home,
        "old-fork",
        Some(&old()),
        None,
        Some(&fork_provenance(&old_source)),
    )
    .await;

    assert_eq!(
        decision(&home, &source).await,
        (false, Some(KeepReason::KeptParent))
    );
    assert_eq!(decision(&home, &old_source).await, (true, None));
    assert_eq!(decision(&home, &old_fork).await, (true, None));
}

fn fork_provenance(source_session_id: &str) -> SessionProvenance {
    SessionProvenance {
        fork: Some(SessionFork {
            source_session_id: source_session_id.to_owned(),
            at_user_turn: 1,
            before_message_key: None,
            edit_client_did: None,
        }),
        ..SessionProvenance::default()
    }
}

#[nuclei::test]
async fn retention_plan_refuses_a_caller_who_is_not_the_node_administrator() {
    let home = AgentHome::start("retention-plan-admin").await;
    create_session(&home, "administrator-session", &old()).await;

    let list = super::plan(&home.user_access, &input(&home)).await.unwrap();
    assert_eq!(list.sessions.len(), 1);

    let directory = tempfile::tempdir().unwrap();
    let second_user =
        KeyIdentity::load_or_create(directory.path().join("second-user.key"), None).unwrap();
    grant_operator_user(
        &home.store.node,
        home.store.node_identity.as_ref(),
        &second_user,
    )
    .await;
    let second_access = home.store.client_access(&second_user);
    let error = super::plan(&second_access, &input(&home))
        .await
        .unwrap_err();
    assert!(
        matches!(
            &error,
            SessionOperationError::NodeAdministratorRequired { node_did } if node_did == home.node_did()
        ),
        "unexpected error: {error}"
    );

    let missing = RetentionPlanInput {
        node_did: String::new(),
        ..input(&home)
    };
    let error = super::plan(&home.user_access, &missing).await.unwrap_err();
    assert!(
        matches!(error, SessionOperationError::FieldRequired("node_did")),
        "unexpected error: {error}"
    );
}

#[nuclei::test]
async fn retention_plan_counts_and_orders_the_sessions() {
    let home = AgentHome::start("retention-plan-order").await;
    create_session(&home, "older-time", "2026-12-01T01:00:00+05:00").await;
    create_session(&home, "same-b", "2026-11-30T21:00:00Z").await;
    create_session(&home, "same-a", "2026-11-30T21:00:00Z").await;
    create_session(&home, "unreadable-time", "not a time").await;

    let full = super::plan(&home.user_access, &input(&home)).await.unwrap();
    let order: Vec<&str> = full
        .sessions
        .iter()
        .map(|row| row.session_id.as_str())
        .collect();
    assert_eq!(
        order,
        vec!["older-time", "same-a", "same-b", "unreadable-time"]
    );
    assert_eq!(full.would_delete, 3);
    assert_eq!(full.kept, BTreeMap::from([(KeepReason::Unknown, 1)]));

    let deletable_input = RetentionPlanInput {
        include_kept: false,
        ..input(&home)
    };
    let deletable = super::plan(&home.user_access, &deletable_input)
        .await
        .unwrap();
    let order: Vec<&str> = deletable
        .sessions
        .iter()
        .map(|row| row.session_id.as_str())
        .collect();
    assert_eq!(order, vec!["older-time", "same-a", "same-b"]);
    assert!(deletable.sessions.iter().all(|row| row.delete));
    assert_eq!(deletable.would_delete, 3);
    assert_eq!(deletable.kept, BTreeMap::from([(KeepReason::Unknown, 1)]));
}

#[nuclei::test]
async fn retention_plan_keeps_sessions_with_an_unanswered_question() {
    let home = AgentHome::start("retention-plan-question").await;
    let question = || gents_protocol::question::Question {
        prompt: "Go on?".into(),
        options: vec![],
        multi_select: false,
        allow_free_text: true,
        optional: false,
        recommended_order: None,
    };

    let open = create_session(&home, "question-open", &old()).await;
    crate::session::question::file(
        &home.agent_access,
        crate::session::question::FileQuestion {
            node_did: home.node_did(),
            addressee_did: home.user.did(),
            session_id: &open,
            request_id: "open-question-request",
            request_doc_id: "open-question-request-doc",
            title: "Plan",
            question: &question(),
            occasion: None,
        },
    )
    .await
    .expect("file open question");

    let other = create_session(&home, "question-other", &old()).await;
    let directory = tempfile::tempdir().unwrap();
    let other_user =
        KeyIdentity::load_or_create(directory.path().join("question-user.key"), None).unwrap();
    crate::session::question::file(
        &home.agent_access,
        crate::session::question::FileQuestion {
            node_did: home.node_did(),
            addressee_did: other_user.did(),
            session_id: &other,
            request_id: "other-question-request",
            request_doc_id: "other-question-request-doc",
            title: "Plan",
            question: &question(),
            occasion: None,
        },
    )
    .await
    .expect("file other question");
    let request = client_request(&home, &other, other_user.did()).await;
    call(
        &home,
        &other,
        Some(&request),
        ASK_TOOL_NAME,
        None,
        ToolCallState::Completed,
    )
    .await;

    let withdrawn = create_session(&home, "question-withdrawn", &old()).await;
    let (_, row) = crate::session::question::file(
        &home.agent_access,
        crate::session::question::FileQuestion {
            node_did: home.node_did(),
            addressee_did: home.user.did(),
            session_id: &withdrawn,
            request_id: "withdrawn-question-request",
            request_doc_id: "withdrawn-question-request-doc",
            title: "Plan",
            question: &question(),
            occasion: None,
        },
    )
    .await
    .expect("file withdrawn question");
    crate::session::question::withdraw(&home.agent_access, &row.doc_id)
        .await
        .expect("withdraw question");
    let request = client_request(&home, &withdrawn, home.user.did()).await;
    call(
        &home,
        &withdrawn,
        Some(&request),
        ASK_TOOL_NAME,
        None,
        ToolCallState::Completed,
    )
    .await;

    assert_eq!(
        decision(&home, &open).await,
        (false, Some(KeepReason::OpenWork))
    );
    assert_eq!(
        decision(&home, &other).await,
        (false, Some(KeepReason::Unknown))
    );
    assert_eq!(decision(&home, &withdrawn).await, (true, None));
}

async fn request(home: &AgentHome, session_id: &str, admission: Value) -> String {
    let mut row = json!({
        "request_id": format!("{session_id}-{}", admission["admission_kind"].as_str().unwrap()),
        "purpose": "normal",
        "requester_did": home.user.did(),
        "content": "done",
        "lifecycle_state": "completed",
        "created_at": "2026-01-01T00:00:00Z",
    });
    for (field, value) in admission.as_object().unwrap() {
        row[field] = value.clone();
    }
    file(
        home,
        session_id,
        ("AgentRequest", gents_protocol::schemas::AGENT_REQUEST),
        row,
    )
    .await
}

async fn client_request(home: &AgentHome, session_id: &str, signer: &str) -> String {
    request(
        home,
        session_id,
        json!({ "admission_kind": "client", "admission_signer_did": signer }),
    )
    .await
}

async fn call(
    home: &AgentHome,
    session_id: &str,
    request_doc: Option<&str>,
    tool: &str,
    service: Option<&str>,
    state: ToolCallState,
) {
    file(
        home,
        session_id,
        ("AgentToolCall", gents_protocol::schemas::AGENT_TOOL_CALL),
        json!({
            "tool_call_id": format!("{session_id}-call"),
            "request_id": format!("{session_id}-client"),
            "request_doc_id": request_doc,
            "message_sequence": 1,
            "tool_name": tool,
            "selected_service_id": service,
            "lifecycle_state": state.as_str(),
        }),
    )
    .await;
}

#[nuclei::test]
async fn retention_plan_keeps_sessions_whose_calls_may_have_asked_someone_else() {
    let home = AgentHome::start("retention-plan-asked").await;
    let directory = tempfile::tempdir().unwrap();
    let other = KeyIdentity::load_or_create(directory.path().join("other.key"), None).unwrap();
    let (me, someone) = (home.user.did(), other.did());
    let service = Some("service");
    let unknown = (false, Some(KeepReason::Unknown));
    let delete = (true, None);

    for (session, signer, tool, service, state, expected) in [
        (
            "ask-done",
            someone,
            ASK_TOOL_NAME,
            None,
            ToolCallState::Completed,
            unknown,
        ),
        (
            "ask-failed",
            someone,
            ASK_TOOL_NAME,
            None,
            ToolCallState::Failed,
            unknown,
        ),
        (
            "ask-cancelled",
            someone,
            ASK_TOOL_NAME,
            None,
            ToolCallState::Cancelled,
            unknown,
        ),
        (
            "mcp-done",
            someone,
            "search",
            service,
            ToolCallState::Completed,
            unknown,
        ),
        (
            "mcp-failed",
            someone,
            "search",
            service,
            ToolCallState::Failed,
            unknown,
        ),
        (
            "other-tool",
            someone,
            "bash",
            None,
            ToolCallState::Completed,
            delete,
        ),
        (
            "my-ask",
            me,
            ASK_TOOL_NAME,
            None,
            ToolCallState::Failed,
            delete,
        ),
        (
            "my-mcp",
            me,
            "search",
            service,
            ToolCallState::Completed,
            delete,
        ),
    ] {
        let session = create_session(&home, session, &old()).await;
        let request = client_request(&home, &session, signer).await;
        call(&home, &session, Some(&request), tool, service, state).await;
        assert_eq!(decision(&home, &session).await, expected, "{session}");
    }

    let unnamed = create_session(&home, "ask-without-request", &old()).await;
    call(
        &home,
        &unnamed,
        None,
        ASK_TOOL_NAME,
        None,
        ToolCallState::Completed,
    )
    .await;
    assert_eq!(decision(&home, &unnamed).await, unknown);

    for (session, signer, expected) in [("my-wake", me, delete), ("other-wake", someone, unknown)] {
        let session = create_session(&home, session, &old()).await;
        let parent = client_request(&home, &session, signer).await;
        let wake = request(
            &home,
            &session,
            json!({
                "admission_kind": "runtime-internal",
                "admission_signer_did": home.agent_did(),
                "runtime_source_kind": "local-control",
                "runtime_source_request_id": format!("{session}-client"),
                "caused_by_parent_request_doc_id": parent,
            }),
        )
        .await;
        call(
            &home,
            &session,
            Some(&wake),
            "search",
            service,
            ToolCallState::Completed,
        )
        .await;
        assert_eq!(decision(&home, &session).await, expected, "{session}");
    }
}

#[nuclei::test]
async fn retention_plan_keeps_sessions_named_by_a_pending_delivery() {
    use gents_protocol::owed_delivery::{OwedSettlement, OwedSubject};

    async fn owe(home: &AgentHome, row: gents_protocol::owed_delivery::OwedDeliveryRow) {
        home.node_access()
            .transact_write("test.retention.owe", |txn| {
                let row = row.clone();
                Box::pin(async move {
                    txn.owe_delivery(row);
                    Ok::<_, anyhow::Error>(())
                })
            })
            .await
            .expect("owe delivery");
    }

    let home = AgentHome::start("retention-plan-delivery").await;
    let subject_session = create_session(&home, "delivery-subject-session", &old()).await;
    let subject_request_session = create_session(&home, "delivery-subject-request", &old()).await;
    let delivered_session = create_session(&home, "delivery-delivered-session", &old()).await;

    let request_doc = file(
        &home,
        &subject_request_session,
        ("AgentRequest", gents_protocol::schemas::AGENT_REQUEST),
        json!({
            "request_id": "delivery-request",
            "purpose": "normal",
            "node_did": home.node_did(),
            "requester_did": home.user.did(),
            "session_id": subject_request_session,
            "agent_did": home.agent_did(),
            "content": "completed",
            "lifecycle_state": "completed",
            "created_at": "2026-01-01T00:00:00Z",
        }),
    )
    .await;
    let delivery =
        |delivery_key: &str,
         subject_kind: OwedSubject,
         subject_id: &str,
         subject_doc_id: &str,
         settlement: OwedSettlement| gents_protocol::owed_delivery::OwedDeliveryRow {
            doc_id: None,
            delivery_key: delivery_key.to_owned(),
            node_did: home.node_did().to_owned(),
            point: "request_terminal".into(),
            plugin: "test-plugin".into(),
            subject_kind,
            subject_id: subject_id.to_owned(),
            subject_doc_id: subject_doc_id.to_owned(),
            subject_node_did: home.node_did().to_owned(),
            actor_did: None,
            runner_did: home.agent_did().to_owned(),
            terminal_state: None,
            reason: None,
            occurred_at: old(),
            halt_latch: None,
            attempts: 0,
            last_error: None,
            settlement,
            created_at: old(),
            updated_at: old(),
        };
    let subject_session_doc = session_doc_id(&home, &subject_session).await;
    let delivered_session_doc = session_doc_id(&home, &delivered_session).await;
    owe(
        &home,
        delivery(
            "delivery-session",
            OwedSubject::Session,
            &subject_session,
            &subject_session_doc,
            OwedSettlement::Pending,
        ),
    )
    .await;
    owe(
        &home,
        delivery(
            "delivery-request",
            OwedSubject::Request,
            "delivery-request",
            &request_doc,
            OwedSettlement::Pending,
        ),
    )
    .await;
    owe(
        &home,
        delivery(
            "delivery-delivered",
            OwedSubject::Session,
            &delivered_session,
            &delivered_session_doc,
            OwedSettlement::Delivered,
        ),
    )
    .await;

    assert_eq!(
        decision(&home, &subject_session).await,
        (false, Some(KeepReason::NamedBy))
    );
    assert_eq!(
        decision(&home, &subject_request_session).await,
        (false, Some(KeepReason::NamedBy))
    );
    assert_eq!(decision(&home, &delivered_session).await, (true, None));

    owe(
        &home,
        delivery(
            "delivery-missing",
            OwedSubject::Request,
            &delivered_session,
            "missing-request-doc",
            OwedSettlement::Pending,
        ),
    )
    .await;

    assert_eq!(
        decision(&home, &delivered_session).await,
        (false, Some(KeepReason::Unknown))
    );
}

#[nuclei::test(threads = 2)]
async fn a_removal_takes_only_closed_sessions_and_everything_filed_under_them() {
    let home = AgentHome::start("retention-removal").await;
    let node = ConfigAccess::local_as(
        home.store.node.clone(),
        home.node_did().parse().expect("node DID"),
    );
    let input = input(&home);
    let node_did = home.node_did();
    for session in ["gone", "open", "unnamed", "busy"] {
        create_session(&home, session, &old()).await;
        let doc = session_doc_id(&home, session).await;
        let doc = doc.as_str();
        home.agent_access
            .transact_write("test.retention.marker", |txn| {
                Box::pin(async move {
                    crate::session::interrupt_marker::create_in_txn(txn, doc, node_did, session)
                        .await
                })
            })
            .await
            .expect("create interrupt marker");
        for request in 0..3 {
            file(
                &home,
                session,
                ("AgentRequest", gents_protocol::schemas::AGENT_REQUEST),
                json!({
                    "request_id": format!("{session}-{request}"),
                    "purpose": "normal",
                    "requester_did": home.user.did(),
                    "content": "done",
                    "lifecycle_state": "completed",
                    "created_at": "2026-01-01T00:00:00Z",
                }),
            )
            .await;
        }
    }
    let closed = super::close_finished(&home.user_access, &input, &["gone".into(), "busy".into()])
        .await
        .unwrap();
    assert_eq!(closed.len(), 2, "{closed:?}");
    let mut named = closed;
    named.push(ClosedSession {
        session_id: "open".to_owned(),
        session_doc_id: session_doc_id(&home, "open").await,
        closing: None,
    });
    file(
        &home,
        "busy",
        ("AgentRequest", gents_protocol::schemas::AGENT_REQUEST),
        json!({
            "request_id": "busy-late",
            "purpose": "normal",
            "requester_did": home.user.did(),
            "content": "late",
            "lifecycle_state": "pending",
            "created_at": "2026-01-01T00:00:00Z",
        }),
    )
    .await;

    let mut removal =
        crate::operations::removal::remove_closed(&home.user_access, &node, &input, &named)
            .await
            .unwrap();
    removal.kept.sort();
    assert_eq!(removal.removed, ["gone"]);
    assert_eq!(removal.kept, ["busy", "open"]);
    assert_eq!(count(&home, "AgentSession").await, 3);
    assert_eq!(count(&home, "AgentRequest").await, 10);
    assert_eq!(count(&home, "AgentSessionInterrupt").await, 3);

    super::reopen(&home.user_access, &named).await.unwrap();
    let markers = home
        .user_access
        .execute("{ AgentSessionInterrupt { generation } }")
        .await
        .unwrap();
    assert!(
        markers["data"]["AgentSessionInterrupt"]
            .as_array()
            .unwrap()
            .iter()
            .all(|marker| marker["generation"].as_i64().unwrap() >= 0),
        "kept sessions are open again: {markers}"
    );
    let again = crate::operations::removal::remove_closed(&home.user_access, &node, &input, &named)
        .await
        .unwrap();
    assert!(again.removed.is_empty(), "{again:?}");
}

#[nuclei::test(threads = 2)]
async fn an_interrupted_removal_is_finished_by_the_next_run() {
    let home = AgentHome::start("retention-removal-interrupted").await;
    let node = ConfigAccess::local_as(
        home.store.node.clone(),
        home.node_did().parse().expect("node DID"),
    );
    let input = input(&home);
    let node_did = home.node_did();
    create_session(&home, "half", &old()).await;
    let doc = session_doc_id(&home, "half").await;
    let doc = doc.as_str();
    home.agent_access
        .transact_write("test.retention.marker", |txn| {
            Box::pin(async move {
                crate::session::interrupt_marker::create_in_txn(txn, doc, node_did, "half").await
            })
        })
        .await
        .expect("create interrupt marker");
    let mut requests = Vec::new();
    for request in 0..2 {
        requests.push(
            file(
                &home,
                "half",
                ("AgentRequest", gents_protocol::schemas::AGENT_REQUEST),
                json!({
                    "request_id": format!("half-{request}"),
                    "purpose": "normal",
                    "requester_did": home.user.did(),
                    "content": "done",
                    "lifecycle_state": "completed",
                    "created_at": "2026-01-01T00:00:00Z",
                }),
            )
            .await,
        );
    }
    let named = ["half".to_owned()];
    super::close_finished(&home.user_access, &input, &named)
        .await
        .unwrap();
    // What a stopped run leaves behind: closed, its guard and one request gone.
    node.purge_documents("AgentRequest", &requests[..1])
        .await
        .unwrap();
    let guards = home
        .user_access
        .execute("{ AgentSessionInterrupt { _docID generation } }")
        .await
        .unwrap();
    assert!(
        guards["data"]["AgentSessionInterrupt"][0]["generation"]
            .as_i64()
            .unwrap()
            < 0,
        "the stopped run left the session closed: {guards}"
    );
    let guard = guards["data"]["AgentSessionInterrupt"][0]["_docID"]
        .as_str()
        .unwrap()
        .to_owned();
    node.purge_documents("AgentSessionInterrupt", &[guard])
        .await
        .unwrap();

    let listed = planned(&home).await;
    assert!(listed
        .iter()
        .any(|row| row.session_id == "half" && row.delete));
    let closed = super::close_finished(&home.user_access, &input, &named)
        .await
        .unwrap();
    let closed_ids: Vec<&str> = closed
        .iter()
        .map(|session| session.session_id.as_str())
        .collect();
    assert_eq!(closed_ids, ["half"]);
    let removal =
        crate::operations::removal::remove_closed(&home.user_access, &node, &input, &closed)
            .await
            .unwrap();
    assert_eq!(removal.removed, ["half"]);
    for collection in ["AgentSession", "AgentRequest", "AgentSessionInterrupt"] {
        assert_eq!(count(&home, collection).await, 0, "{collection}");
    }
}

#[nuclei::test(threads = 2)]
async fn only_the_closing_that_stands_removes_or_reopens() {
    let home = AgentHome::start("retention-removal-closing").await;
    let node = ConfigAccess::local_as(
        home.store.node.clone(),
        home.node_did().parse().expect("node DID"),
    );
    let input = input(&home);
    let node_did = home.node_did();
    create_session(&home, "twice", &old()).await;
    let doc = session_doc_id(&home, "twice").await;
    let doc = doc.as_str();
    home.agent_access
        .transact_write("test.retention.marker", |txn| {
            Box::pin(async move {
                crate::session::interrupt_marker::create_in_txn(txn, doc, node_did, "twice").await
            })
        })
        .await
        .expect("create interrupt marker");
    file(
        &home,
        "twice",
        ("AgentRequest", gents_protocol::schemas::AGENT_REQUEST),
        json!({
            "request_id": "twice-0",
            "purpose": "normal",
            "requester_did": home.user.did(),
            "content": "done",
            "lifecycle_state": "completed",
            "created_at": "2026-01-01T00:00:00Z",
        }),
    )
    .await;
    let named = ["twice".to_owned()];
    let first = super::close_finished(&home.user_access, &input, &named)
        .await
        .unwrap();
    let second = super::close_finished(&home.user_access, &input, &named)
        .await
        .unwrap();
    let removal =
        crate::operations::removal::remove_closed(&home.user_access, &node, &input, &first)
            .await
            .unwrap();
    assert!(removal.removed.is_empty(), "{removal:?}");
    assert_eq!(removal.kept, ["twice"]);
    let markers = || {
        home.user_access
            .execute("{ AgentSessionInterrupt { generation } }")
    };
    super::reopen(&home.user_access, &first).await.unwrap();
    let closed = markers().await.unwrap();
    assert!(
        closed["data"]["AgentSessionInterrupt"][0]["generation"]
            .as_i64()
            .unwrap()
            < 0,
        "the earlier closing does not open: {closed}"
    );
    super::reopen(&home.user_access, &second).await.unwrap();
    let opened = markers().await.unwrap();
    assert!(
        opened["data"]["AgentSessionInterrupt"][0]["generation"]
            .as_i64()
            .unwrap()
            >= 0,
        "the standing closing opens: {opened}"
    );
    let removal =
        crate::operations::removal::remove_closed(&home.user_access, &node, &input, &second)
            .await
            .unwrap();
    assert!(removal.removed.is_empty(), "{removal:?}");
    assert_eq!(removal.kept, ["twice"]);
}
