use gents_protocol::job::{
    JobBudget, JobChildRow, JobChildState, JobControlKind, JobFailure, JobOutcome, JobPin,
    JobPinSummary, JobPolicy, JobProgress, JobReadError, JobScope, JobState, JobSuspend,
    JobSuspendKind, JobUsage, JobView,
};
use serde_json::{json, Value};

use crate::background::job::admit::Refusal;
use crate::background::job::driver::tests::{pinned_job_row, settle_row, start_running};
use crate::background::job::driver::{load_lifecycle, settle_plugin_job, Settlement};
use crate::background::job::input::tests::{
    agent_did, live_settings, new_job, node_did, request_as, ChildRequest, Job,
};
use crate::background::job::records::{read_pin, read_progress, write_pin_in_txn};
use crate::call::lifecycle::admission_fixture::{
    fixture_job_pin, published_admission, PublishedAdmissionOptions,
};
use gents_observe::job_view::{list_jobs, load_job_view, JobFilter, JobKey, StateFilter};
use gents_protocol::job::keys::{job_session_id, job_spawn_key};
use gents_protocol::tool_call::AwaitMode;
use gents_session::tool_control::background_status::ProcessControlScope;
use gents_store::config_client::ConfigAccess;
use gents_store::graphql::escape_graphql_string;

pub async fn new() -> Job {
    new_job(Some(&live_settings(JobPolicy::default())), None).await
}

async fn view(job: &Job, row: &str) -> Result<JobView, JobReadError> {
    load_job_view(&job.access, None, JobKey::RowDocId(row.to_owned())).await
}

fn scope(session_id: &str, requester_did: Option<&str>) -> ProcessControlScope {
    ProcessControlScope {
        request_id: String::new(),
        session_id: session_id.to_owned(),
        node_did: node_did().to_owned(),
        requester_did: requester_did.map(str::to_owned),
    }
}

fn fail(code: &str) -> Settlement {
    Settlement::Fail(JobFailure {
        code: code.to_owned(),
        message: "boom".to_owned(),
    })
}

fn await_user() -> Settlement {
    Settlement::Suspend(JobSuspend {
        kind: JobSuspendKind::AwaitUser,
        reason: None,
        message: "needs a decision".into(),
        question: Some("ship it?".into()),
    })
}

/// A child of `row`, created by the job's Agent as a spawn is.
async fn child(job: &Job, row: &str, request_id: &str, slot: &str, attempt: u32, title: &str) {
    request_as(
        &job.access,
        &ChildRequest {
            chain: row,
            request_id,
            session_id: &job_session_id(row, slot, attempt),
            retry_key: &job_spawn_key(row, slot, attempt),
            agent_did: "agent-a",
            state: "processing",
            title: Some(title),
            created_at: "2026-01-01T00:00:00Z",
            terminalized_at: None,
        },
    )
    .await;
}

async fn write_job_pin_json(job: &Job, row: &str, value: Value) {
    let mutation = format!(
        r#"mutation($job_pin: JSON) {{ update_AgentToolCall(filter: {{ _docID: {{ _eq: "{}" }} }}, input: {{ job_pin: $job_pin, has_job_pin: true }}) {{ _docID }} }}"#,
        gents_store::graphql::escape_graphql_string(row),
    );
    let variables = json!({ "job_pin": value });
    job.access
        .transact_write("test.view.job_pin", |txn| {
            let (mutation, variables) = (&mutation, &variables);
            Box::pin(async move { txn.execute_with_variables(mutation, variables).await })
        })
        .await
        .unwrap();
}

async fn started_at_ms(job: &Job, row: &str) -> u64 {
    let response = job
        .access
        .execute(&format!(
            r#"{{ AgentToolCall(filter: {{ _docID: {{ _eq: "{}" }} }}) {{ started_at }} }}"#,
            escape_graphql_string(row)
        ))
        .await
        .unwrap();
    let stamp = response["data"]["AgentToolCall"][0]["started_at"]
        .as_str()
        .unwrap();
    u64::try_from(
        chrono::DateTime::parse_from_rfc3339(stamp)
            .unwrap()
            .timestamp_millis(),
    )
    .unwrap()
}

#[nuclei::test]
async fn running_job_view_has_address_state_pin_summary_progress_and_children() {
    let mut job = new().await;
    let row = pinned_job_row(&mut job, "call-1").await;
    child(&job, &row, "child-a0", "slot-a", 0, "Alpha").await;
    child(&job, &row, "child-a1", "slot-a", 1, "Alpha again").await;
    child(&job, &row, "child-b0", "slot-b", 0, "Beta").await;
    let pin = job.pin(&row, None);
    let stored = read_progress(&job.access, &row).await.unwrap();
    let live = |slot: &str, attempt, request_id: &str, title: &str| JobChildRow {
        slot: slot.to_owned(),
        attempt,
        session_id: job_session_id(&row, slot, attempt),
        request_id: request_id.to_owned(),
        state: JobChildState::Live,
        title: title.to_owned(),
        usage: JobUsage {
            input: 0,
            output: 0,
            total: 0,
        },
        duration_ms: 0,
        target: "agent-a".to_owned(),
    };

    let loaded = view(&job, &row).await.unwrap();

    assert_eq!(loaded.address, "session-1:call-1");
    assert_eq!(loaded.row_doc_id, row);
    assert_eq!(loaded.session_id, "session-1");
    assert_eq!(loaded.tool_call_id, "call-1");
    assert_eq!(
        loaded.scope,
        JobScope {
            session_id: "session-1".into(),
            request_id: "request-1".into(),
            node_did: node_did().into(),
            requester_did: Some(agent_did().into()),
        }
    );
    assert_eq!(loaded.handle, pin.handle);
    assert_eq!(loaded.state, JobState::Running);
    assert_eq!(loaded.outcome, None);
    assert_eq!(
        loaded.pin,
        JobPinSummary {
            script_id: pin.script_id.clone(),
            origin: pin.origin,
            engine_digest: pin.engine_digest.clone(),
            plugin_ref: pin.plugin_ref.clone(),
            agent_budget: pin.agent_budget,
            cwd: pin.cwd.clone(),
            chain_root_doc_id: row.clone(),
            resume_of: None,
        }
    );
    assert!(stored.is_some());
    assert_eq!(loaded.progress, stored);
    assert_eq!(
        loaded.children,
        vec![
            live("slot-a", 1, "child-a1", "Alpha again"),
            live("slot-b", 0, "child-b0", "Beta"),
        ]
    );
    job.node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn settled_job_view_carries_outcome_for_a_host_code() {
    let mut job = new().await;
    let row = pinned_job_row(&mut job, "call-1").await;
    settle_row(&job, &row, Settlement::Refused(Refusal::TimedOut)).await;

    let loaded = view(&job, &row).await.unwrap();

    assert_eq!(loaded.state, JobState::TimedOut);
    let outcome = loaded.outcome.unwrap();
    assert_eq!(outcome.code, "plugin_job_timed_out");
    assert!(!outcome.message.is_empty());
    job.node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn settled_job_view_carries_outcome_for_a_guest_fail_code() {
    let mut job = new().await;
    let row = pinned_job_row(&mut job, "call-1").await;
    settle_row(&job, &row, fail("engine_boom")).await;

    let loaded = view(&job, &row).await.unwrap();

    assert_eq!(loaded.state, JobState::Failed);
    assert_eq!(
        loaded.outcome,
        Some(JobOutcome {
            code: "engine_boom".into(),
            message: "boom".into(),
        })
    );
    job.node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn job_view_outcome_is_none_without_a_code() {
    let mut job = new().await;
    let settlements = [
        Settlement::Result(json!({"code": "looks_like_one", "message": "a result"})),
        Settlement::Control(JobControlKind::Stop),
        Settlement::Control(JobControlKind::Pause),
        await_user(),
    ];
    for (index, settlement) in settlements.into_iter().enumerate() {
        let row = pinned_job_row(&mut job, &format!("call-{}", index + 1)).await;
        settle_row(&job, &row, settlement).await;
        let loaded = view(&job, &row).await.unwrap();
        assert_eq!(loaded.outcome, None, "case {}", index + 1);
    }
    job.node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn job_view_state_follows_the_row_lifecycle_first() {
    let mut job = new().await;
    let cases = [
        (Some(fail("engine_boom")), JobState::Failed),
        (
            Some(Settlement::Control(JobControlKind::Stop)),
            JobState::Cancelled,
        ),
        (
            Some(Settlement::Refused(Refusal::TimedOut)),
            JobState::TimedOut,
        ),
        (Some(Settlement::Result(json!("done"))), JobState::Completed),
        (
            Some(Settlement::Control(JobControlKind::Pause)),
            JobState::Paused,
        ),
        (Some(await_user()), JobState::AwaitingUser),
        (None, JobState::Running),
    ];
    for (index, (settlement, expected)) in cases.into_iter().enumerate() {
        let row = pinned_job_row(&mut job, &format!("call-{}", index + 1)).await;
        if let Some(settlement) = settlement {
            settle_row(&job, &row, settlement).await;
        }
        let loaded = view(&job, &row).await.unwrap();
        assert_eq!(loaded.state, expected, "case {}", index + 1);
    }
    job.node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn job_view_times_are_epoch_ms_from_the_row_and_pin() {
    let mut job = new().await;
    let row = pinned_job_row(&mut job, "call-1").await;
    let started = started_at_ms(&job, &row).await;

    let running = view(&job, &row).await.unwrap();
    assert_eq!(running.created_at, started);
    assert_eq!(running.adopted_at, job.pin(&row, None).adopted_at);
    assert_eq!(running.completed_at, None);

    settle_row(&job, &row, Settlement::Result(json!("done"))).await;
    let settled = view(&job, &row).await.unwrap();
    assert_eq!(settled.created_at, started);
    assert!(settled.completed_at.unwrap() >= started);

    let unstarted = job
        .row("workflow", "call-2", json!({"argv": ["run"]}))
        .await;
    job.write_pin(&unstarted, &job.pin(&unstarted, None)).await;
    assert!(matches!(
        view(&job, &unstarted).await,
        Err(JobReadError::Malformed { .. })
    ));
    job.node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn job_read_errors_are_returned_per_class_and_classified_by_is_transient() {
    let mut job = new().await;
    let missing = "bae-00000000-0000-0000-0000-000000000000".to_owned();
    let unpinned = job
        .row("workflow", "call-1", json!({"argv": ["run"]}))
        .await;
    let pinned = pinned_job_row(&mut job, "call-2").await;
    let bogus = job
        .row("workflow", "call-3", json!({"argv": ["run"]}))
        .await;
    write_job_pin_json(&job, &bogus, json!({"bogus": 1})).await;
    let read = |scope: Option<ProcessControlScope>, key: JobKey| {
        let access = job.access.clone();
        async move { load_job_view(&access, scope.as_ref(), key).await }
    };

    assert_eq!(
        read(None, JobKey::RowDocId(missing)).await,
        Err(JobReadError::NotYetObservable)
    );
    assert_eq!(
        read(
            None,
            JobKey::Address {
                session_id: "session-1".into(),
                tool_call_id: "no-such-call".into(),
            }
        )
        .await,
        Err(JobReadError::NotYetObservable)
    );
    assert_eq!(
        read(None, JobKey::RowDocId(unpinned.clone())).await,
        Err(JobReadError::NotAJob)
    );
    for outsider in [
        scope("other-session", None),
        scope("session-1", Some("did:key:other")),
    ] {
        assert_eq!(
            read(Some(outsider.clone()), JobKey::RowDocId(pinned.clone())).await,
            Err(JobReadError::NotAuthorized)
        );
        assert_eq!(
            read(Some(outsider), JobKey::RowDocId(unpinned.clone())).await,
            Err(JobReadError::NotAuthorized),
            "the scope check runs before the pin check"
        );
    }
    let by_address = JobKey::Address {
        session_id: "session-1".into(),
        tool_call_id: "call-2".into(),
    };
    for reader in [None, Some(scope("session-1", Some(agent_did())))] {
        let loaded = read(reader.clone(), JobKey::RowDocId(pinned.clone()))
            .await
            .unwrap();
        assert_eq!(loaded.row_doc_id, pinned);
        assert_eq!(
            read(reader, by_address.clone()).await.unwrap().row_doc_id,
            pinned
        );
    }
    assert!(matches!(
        read(None, JobKey::RowDocId(bogus)).await,
        Err(JobReadError::Malformed { .. })
    ));
    let unreachable = load_job_view(
        &ConfigAccess::graphql("http://127.0.0.1:1"),
        None,
        JobKey::RowDocId(pinned),
    )
    .await;
    assert!(matches!(unreachable, Err(JobReadError::Unavailable { .. })));

    let classes = [
        (JobReadError::NotAJob, false),
        (JobReadError::NotAuthorized, false),
        (JobReadError::PermissionDenied, false),
        (JobReadError::NotYetObservable, true),
        (
            JobReadError::Unavailable {
                message: "m".into(),
            },
            true,
        ),
        (
            JobReadError::Malformed {
                message: "m".into(),
            },
            false,
        ),
    ];
    for (error, transient) in classes {
        assert_eq!(error.is_transient(), transient, "{error}");
    }
    job.node.shutdown().await.expect("shut down test node");
}

#[test]
fn explicit_database_denial_is_not_an_unavailable_or_missing_job() {
    let error = gents_store::config_client::ConfigClientError::Database(
        gents_protocol::database_error::GraphqlFailure::new(
            "job read",
            json!([{"message":"opaque", "extensions":{"code":"PERMISSION_DENIED"}}]),
        ),
    );
    assert_eq!(
        gents_observe::job_view::unavailable_view(gents_store::views::ViewError::Execute(error)),
        JobReadError::PermissionDenied
    );
}

const EVERY_STATE: [JobState; 7] = [
    JobState::Running,
    JobState::Paused,
    JobState::AwaitingUser,
    JobState::Completed,
    JobState::Failed,
    JobState::Cancelled,
    JobState::TimedOut,
];

fn every_job() -> JobFilter {
    JobFilter {
        session_id: None,
        state: StateFilter::States(EVERY_STATE.to_vec()),
        plugin: None,
    }
}

async fn listed(job: &Job, filter: &JobFilter) -> Vec<String> {
    list_jobs(&job.access, filter)
        .await
        .unwrap()
        .into_iter()
        .map(|view| view.row_doc_id)
        .collect()
}

fn sorted(mut rows: Vec<String>) -> Vec<String> {
    rows.sort();
    rows
}

#[nuclei::test]
async fn list_jobs_returns_two_session_jobs_newest_first() {
    let mut job = new().await;
    let older = job
        .row("workflow", "call-1", json!({"argv": ["run"]}))
        .await;
    let newer = job
        .row("workflow", "call-2", json!({"argv": ["run"]}))
        .await;
    for (row, adopted_at) in [(&older, 1_700_000_000_000), (&newer, 1_700_000_000_001)] {
        job.write_pin(
            row,
            &JobPin {
                adopted_at,
                ..job.pin(row, None)
            },
        )
        .await;
        start_running(&job, row).await;
    }
    let filter = JobFilter {
        session_id: Some("session-1".into()),
        ..every_job()
    };

    assert_eq!(listed(&job, &filter).await, vec![newer, older]);
    job.node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn repeated_script_runs_keep_their_children_and_controls_separate() {
    let mut job = new().await;
    let first = pinned_job_row(&mut job, "call-1").await;
    let second = pinned_job_row(&mut job, "call-2").await;
    child(&job, &first, "first-child", "review", 0, "First review").await;
    child(&job, &second, "second-child", "review", 0, "Second review").await;

    let views = list_jobs(&job.access, &every_job()).await.unwrap();
    assert_eq!(views.len(), 2);
    assert_eq!(views[0].pin.script_id, views[1].pin.script_id);
    for (row, request_id, title) in [
        (&first, "first-child", "First review"),
        (&second, "second-child", "Second review"),
    ] {
        let listed = views.iter().find(|view| &view.row_doc_id == row).unwrap();
        let shown = view(&job, row).await.unwrap();
        assert_eq!(listed.children, shown.children);
        assert_eq!(listed.children.len(), 1);
        assert_eq!(listed.children[0].request_id, request_id);
        assert_eq!(listed.children[0].title, title);
        assert_eq!(listed.children[0].slot, "review");
        assert_eq!(listed.children[0].attempt, 0);
    }

    for (row, other) in [(&first, &second), (&second, &first)] {
        let before = view(&job, other).await.unwrap();
        settle_row(&job, row, Settlement::Control(JobControlKind::Stop)).await;
        assert_eq!(view(&job, row).await.unwrap().state, JobState::Cancelled);
        assert_eq!(view(&job, other).await.unwrap(), before);
        assert_eq!(list_jobs(&job.access, &every_job()).await.unwrap().len(), 2);
    }
    job.node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn list_jobs_excludes_non_job_rows() {
    let mut job = new().await;
    job.row("workflow", "call-1", json!({"argv": ["run"]}))
        .await;
    let pinned = pinned_job_row(&mut job, "call-2").await;

    assert_eq!(listed(&job, &every_job()).await, vec![pinned]);
    job.node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn list_jobs_skips_an_undecodable_row_with_a_warning() {
    let mut job = new().await;
    let bogus = job
        .row("workflow", "call-1", json!({"argv": ["run"]}))
        .await;
    write_job_pin_json(&job, &bogus, json!({"bogus": 1})).await;
    let good = pinned_job_row(&mut job, "call-2").await;

    assert_eq!(listed(&job, &every_job()).await, vec![good]);
    job.node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn list_jobs_without_a_session_lists_job_rows_of_every_session() {
    let mut job = new().await;
    let s1 = pinned_job_row(&mut job, "call-1").await;
    let seed = |call_id: &str| BulkSeedRow {
        call_id: call_id.to_owned(),
        lifecycle_state: "running",
        started_at: "2026-10-01T00:00:00Z".to_owned(),
        adopted_at: 1_700_000_000_000,
        plugin_ref: "acme/engine",
        progress_state: None,
    };
    let own = BulkSession {
        named: "s2",
        filed: "s2",
    };
    let s2 = seed_bulk_pinned_jobs(&job, own, vec![seed("call-2")])
        .await
        .remove(0);
    let misfiled = BulkSession {
        named: "session-1",
        filed: "s2",
    };
    seed_bulk_pinned_jobs(&job, misfiled, vec![seed("call-3")]).await;
    let only = |session_id| JobFilter {
        session_id,
        ..every_job()
    };

    assert_eq!(
        listed(&job, &only(Some("session-1".into()))).await,
        vec![s1.clone()]
    );
    assert_eq!(
        listed(&job, &only(Some("s2".into()))).await,
        vec![s2.clone()]
    );
    assert_eq!(
        sorted(listed(&job, &only(None)).await),
        sorted(vec![s1, s2])
    );
    job.node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn list_jobs_states_keeps_only_the_listed_states() {
    let mut job = new().await;
    let running = pinned_job_row(&mut job, "call-1").await;
    let paused = pinned_job_row(&mut job, "call-2").await;
    settle_row(&job, &paused, Settlement::Control(JobControlKind::Pause)).await;
    let awaiting = pinned_job_row(&mut job, "call-3").await;
    settle_row(&job, &awaiting, await_user()).await;
    let completed = pinned_job_row(&mut job, "call-4").await;
    settle_row(&job, &completed, Settlement::Result(json!("done"))).await;
    let only = |states: Vec<JobState>| JobFilter {
        state: StateFilter::States(states),
        ..every_job()
    };

    assert_eq!(
        sorted(
            listed(
                &job,
                &only(vec![
                    JobState::Running,
                    JobState::Paused,
                    JobState::AwaitingUser
                ])
            )
            .await
        ),
        sorted(vec![running.clone(), paused.clone(), awaiting.clone()])
    );
    assert_eq!(
        listed(&job, &only(vec![JobState::Completed])).await,
        vec![completed.clone()]
    );
    assert_eq!(
        sorted(listed(&job, &only(EVERY_STATE.to_vec())).await),
        sorted(vec![running, paused, awaiting, completed])
    );
    job.node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn list_jobs_keeps_only_the_named_plugins_rows() {
    let mut job = new().await;
    let engine = pinned_job_row(&mut job, "call-1").await;
    let other = job
        .row("workflow", "call-2", json!({"argv": ["run"]}))
        .await;
    job.write_pin(
        &other,
        &JobPin {
            plugin_ref: "acme/other".into(),
            ..job.pin(&other, None)
        },
    )
    .await;
    start_running(&job, &other).await;
    let only = |plugin: &str| JobFilter {
        plugin: Some(plugin.into()),
        ..every_job()
    };

    assert_eq!(
        listed(&job, &only("acme/engine")).await,
        vec![engine.clone()]
    );
    assert_eq!(listed(&job, &only("acme/other")).await, vec![other.clone()]);
    assert_eq!(
        sorted(listed(&job, &every_job()).await),
        sorted(vec![engine, other])
    );
    job.node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn job_view_reads_over_a_served_graphql_endpoint() {
    let fixture = published_admission(PublishedAdmissionOptions {
        name: "job-view-http".into(),
        tool_name: Some("workflow".into()),
        await_mode: AwaitMode::Foreground,
        ..Default::default()
    })
    .await
    .unwrap();
    let node = fixture.node;
    let call = fixture.tool;
    let served = fixture.client;
    let local = call.access().unwrap();
    let row = call.doc_id().unwrap().to_owned();
    let pin = JobPin {
        chain_root_doc_id: row.clone(),
        ..fixture_job_pin()
    };
    local
        .transact_write("test.view.served_pin", |txn| {
            let (row, pin) = (&row, &pin);
            Box::pin(async move { write_pin_in_txn(txn, row, pin).await })
        })
        .await
        .unwrap();
    assert!(read_pin(&local, &row).await.unwrap().is_some());
    let mut lifecycle = load_lifecycle(&local, &row).await.unwrap();
    settle_plugin_job(&mut lifecycle, fail("engine_boom"))
        .await
        .unwrap();

    let over_local = load_job_view(&local, None, JobKey::RowDocId(row.clone()))
        .await
        .unwrap();
    let over_http = load_job_view(&served, None, JobKey::RowDocId(row.clone()))
        .await
        .unwrap();

    assert_eq!(over_local.state, JobState::Failed);
    assert_eq!(
        over_local
            .outcome
            .as_ref()
            .map(|outcome| outcome.code.as_str()),
        Some("engine_boom")
    );
    assert_eq!(over_http, over_local);
    node.shutdown().await.expect("shut down test node");
    nuclei::fs::remove_dir_all(fixture.path).await.unwrap();
}

/// The session a bulk row names and the one it is filed under.
struct BulkSession {
    named: &'static str,
    filed: &'static str,
}

struct BulkSeedRow {
    call_id: String,
    lifecycle_state: &'static str,
    started_at: String,
    adopted_at: u64,
    plugin_ref: &'static str,
    progress_state: Option<JobState>,
}

async fn seed_bulk_pinned_jobs(
    job: &Job,
    session: BulkSession,
    rows: Vec<BulkSeedRow>,
) -> Vec<String> {
    let filed = gents_store::test_support::filed_input_as(
        &job.access,
        "AgentRequest",
        json!({"node_did": node_did(), "session_id": session.filed}),
    )
    .await["_filed_underID"]
        .clone();
    let mut created_doc_ids = Vec::with_capacity(rows.len());
    for chunk in rows.chunks(64) {
        let input_rows = chunk
            .iter()
            .map(|row| {
                let pin = JobPin {
                    plugin_ref: row.plugin_ref.to_owned(),
                    adopted_at: row.adopted_at,
                    handle: format!("handle-{}", row.call_id),
                    ..job.pin(&format!("chain-{}", row.call_id), None)
                };
                let mut value = json!({
                    "_filed_underID": filed,
                    "tool_call_key": format!("{}:{}", session.named, row.call_id),
                    "request_id": "request-1",
                    "request_doc_id": "request-doc-1",
                    "session_id": session.named,
                    "session_doc_id": filed,
                    "agent_did": agent_did(),
                    "creator_did": agent_did(),
                    "node_did": node_did(),
                    "requester_did": agent_did(),
                    "tool_name": "workflow",
                    "tool_call_id": row.call_id,
                    "lifecycle_state": row.lifecycle_state,
                    "started_at": row.started_at,
                    "has_job_pin": true,
                    "job_pin": pin,
                });
                if row.lifecycle_state == "completed" {
                    value["completed_at"] = json!("2026-10-01T00:10:00Z");
                }
                value
            })
            .collect::<Vec<_>>();
        let input =
            gents_protocol::graphql::graphql_input_literal(&Value::Array(input_rows)).unwrap();
        let mutation = format!("mutation {{ create_AgentToolCall(input: {input}) {{ _docID }} }}");
        let response = job
            .access
            .transact_write("test.view.seed_bulk_pinned_jobs", |txn| {
                let mutation = &mutation;
                Box::pin(async move { txn.execute(mutation).await })
            })
            .await
            .unwrap();
        let inserted = response["data"]["add_AgentToolCall"]
            .as_array()
            .or_else(|| response["data"]["create_AgentToolCall"].as_array())
            .unwrap_or_else(|| panic!("create_AgentToolCall failed: {response}"));
        for (item, row) in inserted.iter().zip(chunk.iter()) {
            let doc_id = item["_docID"].as_str().unwrap().to_owned();
            if let Some(state) = row.progress_state {
                let progress = JobProgress {
                    title: "bulk".into(),
                    state,
                    pause_reason: None,
                    phases: Vec::new(),
                    active: Vec::new(),
                    spawned: 0,
                    budget: JobBudget {
                        total: 0,
                        spent: 0,
                        remaining: 0,
                    },
                    last_event: String::new(),
                    last_event_at: None,
                    question: None,
                    observed_terminal_children: 0,
                    revision: 0,
                };
                let mutation = format!(
                    r#"mutation($job_progress: JSON) {{ update_AgentToolCall(filter: {{ _docID: {{ _eq: "{}" }} }}, input: {{ job_progress: $job_progress }}) {{ _docID }} }}"#,
                    escape_graphql_string(&doc_id),
                );
                let variables = json!({ "job_progress": progress });
                job.access
                    .transact_write("test.view.seed_bulk_progress", |txn| {
                        let (mutation, variables) = (&mutation, &variables);
                        Box::pin(
                            async move { txn.execute_with_variables(mutation, variables).await },
                        )
                    })
                    .await
                    .unwrap();
            }
            created_doc_ids.push(doc_id);
        }
    }
    created_doc_ids
}

fn bulk_205_plus_active_rows(tied_started_at: bool) -> Vec<BulkSeedRow> {
    let stamp = |offset_secs: usize| {
        if tied_started_at {
            "2026-10-01T00:00:00Z".to_owned()
        } else {
            format!(
                "2026-10-01T{:02}:{:02}:{:02}Z",
                offset_secs / 3600,
                (offset_secs / 60) % 60,
                offset_secs % 60
            )
        }
    };
    let mut rows = Vec::new();
    // 200 older Completed jobs: first one uses acme/other so plugin filtering
    // must look past 199+ non-matching completed rows.
    for i in 0..200 {
        rows.push(BulkSeedRow {
            call_id: format!("completed-{i:03}"),
            lifecycle_state: "completed",
            started_at: stamp(i + 1),
            adopted_at: 1_700_000_000_000 + i as u64,
            plugin_ref: if i == 0 { "acme/other" } else { "acme/engine" },
            progress_state: None,
        });
    }
    // Older Paused and AwaitingUser rows (stored under lifecycle_state "completed")
    // behind the 200 Completed rows.
    rows.push(BulkSeedRow {
        call_id: "paused-old".to_owned(),
        lifecycle_state: "completed",
        started_at: stamp(0),
        adopted_at: 1_699_999_999_998,
        plugin_ref: "acme/engine",
        progress_state: Some(JobState::Paused),
    });
    rows.push(BulkSeedRow {
        call_id: "awaiting-old".to_owned(),
        lifecycle_state: "completed",
        started_at: stamp(0),
        adopted_at: 1_699_999_999_999,
        plugin_ref: "acme/engine",
        progress_state: Some(JobState::AwaitingUser),
    });
    // 5 newer Running jobs.
    for i in 0..5 {
        rows.push(BulkSeedRow {
            call_id: format!("running-{i:03}"),
            lifecycle_state: "running",
            started_at: stamp(201 + i),
            adopted_at: 1_700_000_000_200 + i as u64,
            plugin_ref: "acme/engine",
            progress_state: None,
        });
    }
    rows
}

async fn assert_list_jobs_past_200_completed(tied_started_at: bool) {
    let job = new().await;
    let session = BulkSession {
        named: "session-1",
        filed: "session-1",
    };
    let doc_ids =
        seed_bulk_pinned_jobs(&job, session, bulk_205_plus_active_rows(tied_started_at)).await;
    let paused_view = load_job_view(&job.access, None, JobKey::RowDocId(doc_ids[200].clone()))
        .await
        .expect("paused-old should decode cleanly");
    assert_eq!(paused_view.state, JobState::Paused);

    for session_id in [Some("session-1".to_owned()), None] {
        let all = list_jobs(
            &job.access,
            &JobFilter {
                session_id: session_id.clone(),
                state: StateFilter::States(EVERY_STATE.to_vec()),
                plugin: None,
            },
        )
        .await
        .unwrap();
        let all_ids: Vec<_> = all.iter().map(|v| v.tool_call_id.as_str()).collect();
        assert_eq!(
            all.len(),
            207,
            "expected all 207 rows (session_id={session_id:?}, tied={tied_started_at}), got {}: tail={:?}",
            all.len(),
            &all_ids[all_ids.len().saturating_sub(10)..]
        );
        assert_eq!(
            all.iter()
                .filter(|view| view.adopted_at >= 1_700_000_000_200)
                .count(),
            5,
            "newest 5 jobs must not be dropped behind 200 completed rows: session_id={session_id:?}"
        );
        let top_five: Vec<_> = all
            .iter()
            .take(5)
            .map(|view| view.tool_call_id.as_str())
            .collect();
        assert_eq!(
            top_five,
            vec![
                "running-004",
                "running-003",
                "running-002",
                "running-001",
                "running-000",
            ]
        );

        let running = list_jobs(
            &job.access,
            &JobFilter {
                session_id: session_id.clone(),
                state: StateFilter::States(vec![JobState::Running]),
                plugin: None,
            },
        )
        .await
        .unwrap();
        let running_ids: Vec<_> = running
            .iter()
            .map(|view| view.tool_call_id.as_str())
            .collect();
        assert_eq!(
            running_ids,
            vec![
                "running-004",
                "running-003",
                "running-002",
                "running-001",
                "running-000",
            ],
            "session_id={session_id:?}, tied_started_at={tied_started_at}"
        );

        let active = list_jobs(
            &job.access,
            &JobFilter {
                session_id: session_id.clone(),
                state: StateFilter::States(vec![
                    JobState::Running,
                    JobState::Paused,
                    JobState::AwaitingUser,
                ]),
                plugin: None,
            },
        )
        .await
        .unwrap();
        let active_ids: Vec<_> = active
            .iter()
            .map(|view| view.tool_call_id.as_str())
            .collect();
        assert_eq!(
            active_ids,
            vec![
                "running-004",
                "running-003",
                "running-002",
                "running-001",
                "running-000",
                "awaiting-old",
                "paused-old",
            ],
            "session_id={session_id:?}, tied_started_at={tied_started_at}"
        );

        let other_plugin = list_jobs(
            &job.access,
            &JobFilter {
                session_id,
                state: StateFilter::States(EVERY_STATE.to_vec()),
                plugin: Some("acme/other".to_owned()),
            },
        )
        .await
        .unwrap();
        let other_ids: Vec<_> = other_plugin
            .iter()
            .map(|view| view.tool_call_id.as_str())
            .collect();
        assert_eq!(other_ids, vec!["completed-000"]);
    }

    job.node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn list_jobs_paginates_newest_first_past_200_completed_rows_with_distinct_started_at() {
    assert_list_jobs_past_200_completed(false).await;
}

#[nuclei::test]
async fn list_jobs_handles_tied_started_at_past_200_completed_rows() {
    assert_list_jobs_past_200_completed(true).await;
}
