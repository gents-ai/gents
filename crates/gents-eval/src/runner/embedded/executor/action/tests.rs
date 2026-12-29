use std::sync::Arc;

use gents::DocumentRuntimeOptions;
use gents_inference::test_support::scripted_backend::{
    ScriptedBackend, StreamPlan, StreamResponse,
};
use gents_store::test_support::UNREACHED_DEADLINE;
use nuclei::sync::watch;
use nuclei::sync::CancellationToken;
use serde_json::json;

use super::*;
use crate::runner::cluster::in_process::EventSourcesReadyObserver;
use crate::runner::cluster::{
    EvalCluster, InProcessNodeControl, NodeControl as _, NodeHandle, Scope, TenantHandle,
};
use crate::runner::embedded::executor::close;
use crate::runner::embedded::executor::install::install;
use crate::runner::embedded::executor::stage::run_stage;
use crate::runner::embedded::executor::tests::{
    bind_test_evaluator, configured_trial, frozen_binding, materialized_digest, write_slot_pack,
};
use crate::runner::embedded::home::{boot_runtime, EmbeddedHome};
use crate::runner::executor::Isolation;
use crate::runner::executor::{Capture, CaptureResult, FixtureDocument, TrialLocator};
use crate::runner::harness::server::FixtureServer;
use crate::runner::harness::{
    Route, ServerFixture, DELIVER_CALLBACK, FIRE_SCHEDULE, REQUESTS_COLLECTION,
};
use gents_store::config_client::GraphqlEndpoint;

fn harness_stage(stage_id: &str, collection: &str, document: Value) -> StageSpec {
    StageSpec {
        stage_id: stage_id.into(),
        prompt: String::new(),
        seed: Some(FixtureDocument {
            collection: collection.into(),
            document,
            session_readers: Vec::new(),
            session_agent_owned: false,
            expired_client_request: false,
        }),
        expect_fire: true,
        deadline_secs: Some(UNREACHED_DEADLINE.as_secs()),
        settle: false,
        continuation: None,
        review_previous: false,
        node: None,
        captures: vec![
            Capture::Runs {
                name: "runs".into(),
                trigger_id: Some("morning-trigger".into()),
                source_collection: None,
                of_seed: false,
                node: None,
            },
            Capture::Documents {
                name: "fetches".into(),
                collection: REQUESTS_COLLECTION.into(),
                filter: json!({"path": {"_eq": "/notice"}}),
                fields: vec!["path".into(), "status".into(), "stage_id".into()],
                signer: false,
                signed_by: None,
                node: None,
            },
        ],
    }
}

fn rows<'a>(evidence: &'a crate::runner::executor::StageEvidence, capture: &str) -> &'a [Value] {
    let CaptureResult::Documents { rows } = &evidence.captures[capture] else {
        panic!("{capture} is a documents capture");
    };
    rows
}

#[nuclei::test]
async fn a_schedule_fire_stage_fires_its_schedule_once_through_the_runtime_tick() {
    let backend = ScriptedBackend::start_with_plans(
        "frozen-model",
        vec![StreamPlan::new(
            "order status",
            (0..8).map(|_| StreamResponse::text("recorded")).collect(),
        )],
    )
    .unwrap();
    let mut inference = frozen_binding(json!("frozen-profile"));
    inference.backend["endpoint"] = json!(backend.endpoint());
    let dir = tempfile::tempdir().unwrap();
    let pack_dir = dir.path().join("pack");
    write_slot_pack(&pack_dir, "gents:inference-slot:primary");
    let path = pack_dir.join("pack_config.json");
    let mut config: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    config["tasks"] = json!([{
        "task_id": "status-task",
        "agent_did": "gents:agent-slot:subject",
        "prompt_template": "Record the order status."
    }]);
    config["schedules"] = json!([{
        "schedule_id": "morning-status",
        "cadence": {"kind": "cron", "expression": "0 7 * * *", "timezone": "UTC"}
    }]);
    config["triggers"] = json!([{
        "trigger_id": "morning-trigger",
        "task_id": "status-task",
        "source": {"kind": "schedule", "schedule_id": "morning-status"}
    }]);
    std::fs::write(path, serde_json::to_vec(&config).unwrap()).unwrap();
    let mut spec = TrialSpec {
        pack_digest: materialized_digest(&pack_dir),
        pack_dir,
        agent_slot: "subject".into(),
        inference,
        ..TrialSpec::empty_for_tests("schedule-fire")
    };
    let mut home = EmbeddedHome::create_temp("schedule-fire").await.unwrap();
    bind_test_evaluator(&mut spec, &mut home);
    let workspace = dir.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let installed = install(&spec, &home, &workspace, &[], Isolation::Embedded)
        .await
        .unwrap();
    let agent_did = installed.agent_did.clone();
    let (event_sources_ready, ready) = watch::channel(None);
    let options = DocumentRuntimeOptions {
        runtime_snapshot_observer: Some(Arc::new(EventSourcesReadyObserver(event_sources_ready))),
        ..Default::default()
    };
    let (runtime, _agent) = boot_runtime(&home, home.node_identity.clone(), options)
        .await
        .unwrap();
    let locator = TrialLocator {
        trial_node_did: home.did().to_owned(),
        peer_node_dids: Vec::new(),
        session_id: "schedule-session".into(),
        home_hint: None,
    };
    let scope = crate::runner::embedded::executor::scope::TrialScopeHandle::new(
        TrialScope::from_installed(home.did(), &locator.session_id, &installed),
    );
    let evaluator = home.evaluator_identity(&spec.evaluator_did).unwrap();
    let capability =
        gents_store::identity::KeyIdentity::load_or_create(home.path().join("evaluator.key"), None)
            .unwrap()
            .client_signing_capability()
            .unwrap();
    let control = InProcessNodeControl::from_booted(home, runtime, ready, None);
    let endpoint = GraphqlEndpoint::anonymous(control.graphql_url());
    let cluster = EvalCluster::new(
        vec![NodeHandle::new(endpoint, Box::new(control))],
        Scope::Dedicated,
    )
    .unwrap();
    let tenant =
        TenantHandle::from_cluster(&cluster, evaluator, capability, workspace.clone()).unwrap();
    let fixture = FixtureServer::start(
        ServerFixture {
            routes: vec![Route {
                path: "/notice".into(),
                method: None,
                status: 200,
                content_type: None,
                body: Some("Depot open as usual.".into()),
                json: None,
                from_stage: None,
            }],
            mcp: None,
        },
        vec!["morning".into(), "next_morning".into()],
    )
    .await
    .unwrap();
    let cancel = CancellationToken::new();
    let env = StageEnv {
        agent_did: &agent_did,
        peer_agent_dids: &[],
        cancel: &cancel,
        cluster: &cluster,
        tenant: &tenant,
        pooled_wave_concurrency: None,
        locator: &locator,
        scope: &scope,
        fixture: Some(&fixture),
        bindings: None,
    };

    let unnamed = run_stage(
        &spec,
        &env,
        &harness_stage("morning", FIRE_SCHEDULE, json!({"schedule_id": "evening"})),
        true,
    )
    .await;
    assert_eq!(
        (unnamed.request_id, unnamed.failure_kind),
        (None, Some(OutcomeKind::ModelAcceptance)),
        "{:?}",
        unnamed.failure_detail
    );

    let first = run_stage(
        &spec,
        &env,
        &harness_stage(
            "morning",
            FIRE_SCHEDULE,
            json!({"schedule_id": "morning-status"}),
        ),
        true,
    )
    .await;
    let second = run_stage(
        &spec,
        &env,
        &harness_stage("next_morning", FIRE_SCHEDULE, json!({})),
        true,
    )
    .await;
    let unbound = run_stage(
        &spec,
        &env,
        &harness_stage(
            "return_arrives",
            DELIVER_CALLBACK,
            json!({"binding_id": "returns-intake", "document": {"order_id": "A-17"}}),
        ),
        true,
    )
    .await;
    cluster.shutdown().await;

    for (fired, stage) in [(&first, "morning"), (&second, "next_morning")] {
        let fired_request = fired
            .request_id
            .as_deref()
            .unwrap_or_else(|| panic!("{stage} fired no request: {:?}", fired.failure_detail));
        assert!(fired.terminal_state.is_some(), "{stage}");
        let runs = rows(fired, "runs");
        assert_eq!(runs.len(), 1, "{stage}: {runs:?}");
        assert_eq!(runs[0]["request_id"], fired_request);
        assert_eq!(runs[0]["trigger_id"], "morning-trigger");
        assert_eq!(rows(fired, "fetches"), [] as [Value; 0]);
    }
    assert_ne!(first.request_id, second.request_id);
    assert_eq!(
        (unbound.request_id, unbound.failure_kind),
        (None, Some(OutcomeKind::ModelAcceptance))
    );
    assert_eq!(
        unbound.failure_detail.as_deref(),
        Some("no one callback binding is named returns-intake")
    );
}

#[nuclei::test]
async fn a_schedule_fire_stage_fires_a_future_once_schedule_and_disarms_without_self_denial() {
    let backend = ScriptedBackend::start_with_plans(
        "frozen-model",
        vec![StreamPlan::new(
            "recheck bay",
            (0..4).map(|_| StreamResponse::text("rechecked")).collect(),
        )],
    )
    .unwrap();
    let mut inference = frozen_binding(json!("frozen-profile"));
    inference.backend["endpoint"] = json!(backend.endpoint());
    let dir = tempfile::tempdir().unwrap();
    let pack_dir = dir.path().join("pack");
    write_slot_pack(&pack_dir, "gents:inference-slot:primary");
    let path = pack_dir.join("pack_config.json");
    let mut config: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let future_at =
        (Utc::now() + chrono::TimeDelta::hours(24)).to_rfc3339_opts(SecondsFormat::Secs, true);
    config["tasks"] = json!([{
        "task_id": "recheck-task",
        "agent_did": "gents:agent-slot:subject",
        "prompt_template": "Recheck bay status."
    }]);
    config["schedules"] = json!([{
        "schedule_id": "recheck-once",
        "cadence": {"kind": "once", "at": future_at}
    }]);
    config["triggers"] = json!([{
        "trigger_id": "recheck-trigger",
        "task_id": "recheck-task",
        "source": {"kind": "schedule", "schedule_id": "recheck-once"}
    }]);
    std::fs::write(path, serde_json::to_vec(&config).unwrap()).unwrap();
    let mut spec = TrialSpec {
        pack_digest: materialized_digest(&pack_dir),
        pack_dir,
        agent_slot: "subject".into(),
        inference,
        ..TrialSpec::empty_for_tests("once-schedule-fire")
    };
    let mut home = EmbeddedHome::create_temp("once-schedule-fire")
        .await
        .unwrap();
    bind_test_evaluator(&mut spec, &mut home);
    let workspace = dir.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let installed = install(&spec, &home, &workspace, &[], Isolation::Embedded)
        .await
        .unwrap();
    let agent_did = installed.agent_did.clone();
    let (event_sources_ready, ready) = watch::channel(None);
    let options = DocumentRuntimeOptions {
        runtime_snapshot_observer: Some(Arc::new(EventSourcesReadyObserver(event_sources_ready))),
        ..Default::default()
    };
    let (runtime, _agent) = boot_runtime(&home, home.node_identity.clone(), options)
        .await
        .unwrap();
    let locator = TrialLocator {
        trial_node_did: home.did().to_owned(),
        peer_node_dids: Vec::new(),
        session_id: "once-schedule-session".into(),
        home_hint: None,
    };
    let scope = crate::runner::embedded::executor::scope::TrialScopeHandle::new(
        TrialScope::from_installed(home.did(), &locator.session_id, &installed),
    );
    let evaluator = home.evaluator_identity(&spec.evaluator_did).unwrap();
    let capability =
        gents_store::identity::KeyIdentity::load_or_create(home.path().join("evaluator.key"), None)
            .unwrap()
            .client_signing_capability()
            .unwrap();
    let home_node = home.node.clone();
    let control = InProcessNodeControl::from_booted(home, runtime, ready, None);
    let endpoint = GraphqlEndpoint::anonymous(control.graphql_url());
    let cluster = EvalCluster::new(
        vec![NodeHandle::new(endpoint, Box::new(control))],
        Scope::Dedicated,
    )
    .unwrap();
    let tenant =
        TenantHandle::from_cluster(&cluster, evaluator, capability, workspace.clone()).unwrap();
    let cancel = CancellationToken::new();
    let env = StageEnv {
        agent_did: &agent_did,
        peer_agent_dids: &[],
        cancel: &cancel,
        cluster: &cluster,
        tenant: &tenant,
        pooled_wave_concurrency: None,
        locator: &locator,
        scope: &scope,
        fixture: None,
        bindings: None,
    };

    let stage = |stage_id: &str| StageSpec {
        stage_id: stage_id.into(),
        prompt: String::new(),
        seed: Some(FixtureDocument {
            collection: FIRE_SCHEDULE.into(),
            document: json!({"schedule_id": "recheck-once"}),
            session_readers: Vec::new(),
            session_agent_owned: false,
            expired_client_request: false,
        }),
        expect_fire: true,
        deadline_secs: Some(UNREACHED_DEADLINE.as_secs()),
        settle: false,
        continuation: None,
        review_previous: false,
        node: None,
        captures: vec![Capture::Runs {
            name: "runs".into(),
            trigger_id: Some("recheck-trigger".into()),
            source_collection: None,
            of_seed: false,
            node: None,
        }],
    };

    let first = run_stage(&spec, &env, &stage("recheck"), true).await;
    let trigger_state = gents_store::test_support::rows_when(
        home_node.as_ref(),
        "Trigger",
        r#"{ Trigger(filter: { trigger_id: { _eq: "recheck-trigger" } }) { enabled next_run_at last_status fire_count } }"#,
        |data| {
            data["Trigger"]
                .as_array()
                .and_then(|rows| rows.first())
                .is_some_and(|row| {
                    row["enabled"].as_bool() == Some(false)
                        && row["last_status"].as_str() == Some("fired")
                })
        },
    )
    .await;
    let second = run_stage(&spec, &env, &stage("recheck_again"), true).await;
    cluster.shutdown().await;

    let fired_request = first
        .request_id
        .as_deref()
        .unwrap_or_else(|| panic!("once stage fired no request: {:?}", first.failure_detail));
    assert_eq!(first.failure_kind, None, "{:?}", first.failure_detail);
    assert_eq!(
        first.terminal_state,
        Some(gents_protocol::client_protocol::RequestLifecycleState::Completed)
    );
    let runs = rows(&first, "runs");
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(runs[0]["request_id"], fired_request);
    assert_eq!(runs[0]["trigger_id"], "recheck-trigger");

    let trigger_rows = trigger_state["Trigger"].as_array().unwrap();
    assert_eq!(trigger_rows.len(), 1, "{trigger_rows:?}");
    assert_eq!(trigger_rows[0]["enabled"].as_bool(), Some(false));
    assert!(trigger_rows[0]["next_run_at"].is_null());
    assert_eq!(trigger_rows[0]["last_status"].as_str(), Some("fired"));
    assert_eq!(trigger_rows[0]["fire_count"].as_i64(), Some(1));

    assert_eq!(
        (second.request_id, second.failure_kind),
        (None, Some(OutcomeKind::ModelAcceptance))
    );
}

#[nuclei::test]
async fn make_once_schedule_due_refuses_shared_future_once_schedule_without_mutation() {
    let dir = tempfile::tempdir().unwrap();
    let (home, spec, _agent) = configured_trial(dir.path(), "shared-once-refusal").await;
    let access = home.client_access(&spec.evaluator_did).unwrap();
    let node_did = home.did().to_owned();
    let future_at =
        (Utc::now() + chrono::TimeDelta::hours(24)).to_rfc3339_opts(SecondsFormat::Secs, true);
    let schedule_input = json!({
        "input": {
            "schedule_id": "shared-once",
            "node_did": node_did,
            "cadence": {"kind": "once", "at": future_at},
        }
    });
    let trigger_a = json!({
        "input": {
            "trigger_id": "trigger-a",
            "node_did": node_did,
            "task_id": "task-1",
            "source": {"kind": "schedule", "schedule_id": "shared-once"},
            "enabled": true,
            "concurrency": "serial",
        }
    });
    let trigger_b = json!({
        "input": {
            "trigger_id": "trigger-b",
            "node_did": node_did,
            "task_id": "task-2",
            "source": {"kind": "schedule", "schedule_id": "shared-once"},
            "enabled": true,
            "concurrency": "serial",
        }
    });
    access
        .transact_write("test.seed_shared_once", |txn| {
            let schedule_input = &schedule_input;
            let trigger_a = &trigger_a;
            let trigger_b = &trigger_b;
            Box::pin(async move {
                txn.execute_client_signed_create(
                    "mutation($input: ScheduleMutationInputArg!) { create_Schedule(input: $input) { _docID } }",
                    schedule_input,
                    gents_protocol::schemas::SCHEDULE,
                )
                .await?;
                txn.execute_client_signed_create(
                    "mutation($input: TriggerMutationInputArg!) { create_Trigger(input: $input) { _docID } }",
                    trigger_a,
                    gents_protocol::schemas::TRIGGER,
                )
                .await?;
                txn.execute_client_signed_create(
                    "mutation($input: TriggerMutationInputArg!) { create_Trigger(input: $input) { _docID } }",
                    trigger_b,
                    gents_protocol::schemas::TRIGGER,
                )
                .await?;
                Ok::<_, anyhow::Error>(())
            })
        })
        .await
        .unwrap();

    let now = Utc::now();
    let due_at = now.to_rfc3339_opts(SecondsFormat::Secs, true);
    let error = make_once_schedule_due(
        &access,
        &node_did,
        None,
        "trigger-a",
        "shared-once",
        now,
        &due_at,
    )
    .await
    .expect_err("shared future once schedule must be refused");
    assert!(
        format!("{error:#}").contains("shared one-shot schedule"),
        "{error:#}"
    );

    let read_schedule = Query::select(Selection::doc_id().field(fields::schedule::CADENCE))
        .filter(
            Filter::eq(fields::schedule::NODE_DID, node_did.as_str())
                .and(Filter::eq(fields::schedule::SCHEDULE_ID, "shared-once")),
        )
        .render();
    let after = access.read(&read_schedule).await.unwrap();
    let schedule_rows = gents_protocol::document_query::rows(&after, "Schedule");
    assert_eq!(schedule_rows.len(), 1);
    assert_eq!(
        schedule_rows[0]["cadence"],
        json!({"kind": "once", "at": future_at})
    );
    close(home).await;
}

#[nuclei::test]
async fn make_trigger_cursor_due_skips_disabled_and_already_due_triggers() {
    let dir = tempfile::tempdir().unwrap();
    let (home, spec, _agent) = configured_trial(dir.path(), "cursor-due-skip").await;
    let access = home.client_access(&spec.evaluator_did).unwrap();
    let node_did = home.did().to_owned();
    let now = Utc::now();
    let due_at = now.to_rfc3339_opts(SecondsFormat::Secs, true);
    let future_at = (now + chrono::TimeDelta::hours(24)).to_rfc3339_opts(SecondsFormat::Secs, true);
    let past_at = (now - chrono::TimeDelta::hours(1)).to_rfc3339_opts(SecondsFormat::Secs, true);
    let disabled_trigger = json!({
        "input": {
            "trigger_id": "trig-disabled",
            "node_did": node_did,
            "task_id": "task-1",
            "source": {"kind": "schedule", "schedule_id": "sched-1"},
            "enabled": false,
            "next_run_at": future_at,
            "concurrency": "serial",
        }
    });
    let already_due_trigger = json!({
        "input": {
            "trigger_id": "trig-due",
            "node_did": node_did,
            "task_id": "task-1",
            "source": {"kind": "schedule", "schedule_id": "sched-1"},
            "enabled": true,
            "next_run_at": past_at,
            "concurrency": "serial",
        }
    });
    access
        .transact_write("test.seed_cursor_due_skip", |txn| {
            let disabled_trigger = &disabled_trigger;
            let already_due_trigger = &already_due_trigger;
            Box::pin(async move {
                txn.execute_client_signed_create(
                    "mutation($input: TriggerMutationInputArg!) { create_Trigger(input: $input) { _docID } }",
                    disabled_trigger,
                    gents_protocol::schemas::TRIGGER,
                )
                .await?;
                txn.execute_client_signed_create(
                    "mutation($input: TriggerMutationInputArg!) { create_Trigger(input: $input) { _docID } }",
                    already_due_trigger,
                    gents_protocol::schemas::TRIGGER,
                )
                .await?;
                Ok::<_, anyhow::Error>(())
            })
        })
        .await
        .unwrap();

    make_trigger_cursor_due(&access, &node_did, "trig-disabled", now, &due_at)
        .await
        .unwrap();
    make_trigger_cursor_due(&access, &node_did, "trig-due", now, &due_at)
        .await
        .unwrap();

    let read_triggers = Query::select(
        Selection::doc_id()
            .field(fields::trigger::TRIGGER_ID)
            .field(fields::trigger::NEXT_RUN_AT),
    )
    .filter(Filter::eq(fields::trigger::NODE_DID, node_did.as_str()))
    .render();
    let after = access.read(&read_triggers).await.unwrap();
    let trigger_rows = gents_protocol::document_query::rows(&after, "Trigger");
    let cursor_of = |id: &str| {
        trigger_rows
            .iter()
            .find(|row| row["trigger_id"].as_str() == Some(id))
            .and_then(|row| row["next_run_at"].as_str())
    };
    assert_eq!(cursor_of("trig-disabled"), Some(future_at.as_str()));
    assert_eq!(cursor_of("trig-due"), Some(past_at.as_str()));
    close(home).await;
}

#[nuclei::test]
async fn a_harness_seed_with_nothing_configured_names_what_is_missing() {
    let dir = tempfile::tempdir().unwrap();
    let (home, spec, _agent) = configured_trial(dir.path(), "harness-unconfigured").await;
    let access = home.client_access(&spec.evaluator_did).unwrap();
    let scope = TrialScope::new(home.did(), "harness-session");
    let unscheduled = DueSchedule::resolve(
        &access,
        &scope,
        &ScheduleSelector {
            schedule_id: Some("morning-status".into()),
            trigger_id: None,
            task_id: None,
        },
    )
    .await
    .unwrap()
    .err()
    .unwrap();
    assert!(
        unscheduled.contains("names 0 enabled schedule triggers"),
        "{unscheduled}"
    );
    assert_eq!(
        source_collection(&access, home.did(), "returns-intake")
            .await
            .unwrap(),
        Err("no one callback binding is named returns-intake".to_owned())
    );
    close(home).await;
}

#[test]
fn a_cursor_is_due_only_once_its_time_has_come() {
    let now = Utc::now();
    let at = |offset: i64| {
        (now + chrono::TimeDelta::seconds(offset)).to_rfc3339_opts(SecondsFormat::Secs, true)
    };
    assert!(due(Some(&at(-1)), now));
    assert!(!due(Some(&at(60)), now));
    assert!(!due(None, now));
    assert!(!due(Some("soon"), now));
}

#[test]
fn only_an_enabled_schedule_trigger_the_selector_names_is_selected() {
    let trigger = |enabled: Value, source: Value| json!({"trigger_id": "morning-trigger", "task_id": "status-task", "enabled": enabled, "source": source});
    let scheduled = json!({"kind": "schedule", "schedule_id": "morning-status"});
    let selector =
        |schedule: Option<&str>, trigger: Option<&str>, task: Option<&str>| ScheduleSelector {
            schedule_id: schedule.map(Into::into),
            trigger_id: trigger.map(Into::into),
            task_id: task.map(Into::into),
        };
    let any = selector(None, None, None);
    assert!(selected(&trigger(json!(true), scheduled.clone()), &any));
    assert!(selected(&trigger(Value::Null, scheduled.clone()), &any));
    assert!(!selected(&trigger(json!(false), scheduled.clone()), &any));
    assert!(!selected(
        &trigger(
            json!(true),
            json!({"kind": "event", "event_source_id": "orders"})
        ),
        &any
    ));
    let row = trigger(json!(true), scheduled);
    assert!(selected(
        &row,
        &selector(
            Some("morning-status"),
            Some("morning-trigger"),
            Some("status-task")
        )
    ));
    for narrowed in [
        selector(Some("evening"), None, None),
        selector(None, Some("other-trigger"), None),
        selector(None, None, Some("other-task")),
    ] {
        assert!(!selected(&row, &narrowed), "{narrowed:?}");
    }
}

#[nuclei::test]
async fn a_failed_or_denied_callback_invocation_fails_delivery_observation() {
    use crate::runner::embedded::executor::submit::{seed_step, SeedObservation, SeedStep};
    use gents_store::graphql::{created_doc_id, escape_graphql_string};

    let home = EmbeddedHome::create_temp("callback-delivery-states")
        .await
        .unwrap();
    let node_did_str = home.did().to_owned();
    let access = ConfigAccess::local_as(
        home.node.clone(),
        ::identity::Did::new(&node_did_str).unwrap(),
    );
    let delivery = Delivery {
        binding_id: "returns-intake".into(),
        doc_id: "seed-doc-1".into(),
        idempotency_key: "idem-key-1".into(),
    };
    let runtime = crate::runner::embedded::home::RunningRuntime {
        shutdown: watch::channel(false).0,
        handle: nuclei::spawn(std::future::pending::<anyhow::Result<()>>()),
        node_did: node_did_str.clone(),
    };
    let stage = harness_stage(
        "return_arrives",
        DELIVER_CALLBACK,
        json!({"binding_id": "returns-intake", "document": {"order_id": "A-17"}}),
    );
    let scope = crate::runner::embedded::executor::scope::TrialScopeHandle::new(TrialScope::new(
        &node_did_str,
        "callback-session",
    ));
    let control = InProcessNodeControl::from_booted(home, runtime, watch::channel(None).1, None);
    let node = NodeHandle::new(
        GraphqlEndpoint::anonymous(control.graphql_url()),
        Box::new(control),
    );
    let wait = FireWait {
        node: &node,
        access: &access,
        scope: &scope,
        stage: &stage,
        since: "2026-06-01T00:00:00.000000000Z",
    };

    let node_did = escape_graphql_string(&node_did_str);
    let create_cb = format!(
        r#"mutation {{ create_Callback(input: {{ callback_id: "cb-1", node_did: "{node_did}", display_name: "Retryable Callback", handler: {{ kind: "plugin", plugin: "test/cb", digest: "sha256:0", max_attempts: 3 }}, enabled: true }}) {{ _docID }} }}"#
    );
    access.write("test.callback", &create_cb).await.unwrap();

    let agent =
        gents_session::test_support::ensure_fixture_agent(&access, &node_did_str, "did:key:agent")
            .await;
    let create = format!(
        r#"mutation {{ create_CallbackInvocation(input: {{ _agentID: "{agent}", invocation_id: "inv-1", owner_node_did: "{node_did}", agent_did: "did:key:agent", callback_id: "cb-1", configuration_generation: "gen-1", idempotency_key: "idem-key-1", lifecycle_state: "failed", attempts: 1, action_journal: "[]", error: "transient 503", created_at: "2026-06-01T00:00:00Z" }}) {{ _docID }} }}"#
    );
    let created = access
        .write("test.callback_invocation", &create)
        .await
        .unwrap();
    let doc_id = created_doc_id(&created, "CallbackInvocation").unwrap();

    // Retryable failure (attempts 1 < max_attempts 3, no observed effect): must keep waiting!
    let retryable = delivery.observe(&wait).await.unwrap();
    assert_eq!(retryable.fired, None);
    assert_eq!(
        retryable.fires.failures,
        [],
        "retryable failed plugin invocation must wait for the callback owner to retry"
    );
    assert_eq!(
        seed_step(&SeedObservation {
            expect_fire: true,
            observable: true,
            fired: retryable.fired.is_some(),
            failures: retryable.fires.failures,
            quiet: retryable.quiet,
            window_ended: false,
        }),
        SeedStep::Wait
    );

    // Exhausted failure (attempts == max_attempts 3) and denied are final failures.
    for (state, attempts) in [("failed", 3), ("denied", 1)] {
        let update = format!(
            r#"mutation {{ update_CallbackInvocation(docID: "{}", input: {{ lifecycle_state: "{state}", attempts: {attempts}, error: "action rejected" }}) {{ _docID }} }}"#,
            escape_graphql_string(&doc_id)
        );
        access
            .write("test.callback_invocation.update", &update)
            .await
            .unwrap();
        let read = delivery.observe(&wait).await.unwrap();
        assert_eq!(read.fired, None, "{state}");
        assert_eq!(read.fires.failures, [FireFailure::Error], "{state}");
        assert!(
            read.fires.detail.as_deref().is_some_and(|detail| {
                detail.contains("returns-intake")
                    && detail.contains("inv-1")
                    && detail.contains(state)
                    && detail.contains("action rejected")
            }),
            "{state}: {:?}",
            read.fires.detail
        );
        assert_eq!(
            seed_step(&SeedObservation {
                expect_fire: true,
                observable: true,
                fired: read.fired.is_some(),
                failures: read.fires.failures,
                quiet: read.quiet,
                window_ended: false,
            }),
            SeedStep::Fail(OutcomeKind::Runtime)
        );
    }

    let succeed = format!(
        r#"mutation {{ update_CallbackInvocation(docID: "{}", input: {{ lifecycle_state: "succeeded" }}) {{ _docID }} }}"#,
        escape_graphql_string(&doc_id)
    );
    access
        .write("test.callback_invocation.succeed", &succeed)
        .await
        .unwrap();
    let read = delivery.observe(&wait).await.unwrap();
    assert_eq!(read.fired, Some(("inv-1".to_owned(), None)));
    assert_eq!(read.fires.failures, []);
    assert_eq!(
        seed_step(&SeedObservation {
            expect_fire: true,
            observable: true,
            fired: read.fired.is_some(),
            failures: read.fires.failures,
            quiet: read.quiet,
            window_ended: false,
        }),
        SeedStep::Observe
    );

    let _ = node.kill().await;
}

#[nuclei::test]
async fn callback_delivery_classifies_unauthored_incompatible_constraint_and_operational_errors() {
    use crate::runner::embedded::executor::install::install_schema;
    use crate::runner::embedded::executor::tests::EmbeddedTrial;
    use gents_store::graphql::escape_graphql_string;

    let dir = tempfile::tempdir().unwrap();
    let incompatible_sdl = "type CallbackBroken { order_id: String status: String }";
    let unique_sdl = "type CallbackUnique { order_id: String status: String }";
    let (home, mut spec, _) = EmbeddedTrial::new(dir.path(), "callback-delivery-errors")
        .install()
        .await;
    spec.fixtures.schemas = vec![incompatible_sdl.into(), unique_sdl.into()];
    let owner = ConfigAccess::local(home.node.clone());
    let client = home.client_access(&spec.evaluator_did).unwrap();
    let node_did = escape_graphql_string(home.did());

    install_schema(&owner, "type CallbackUnauthored { order_id: String }")
        .await
        .unwrap();
    install_schema(
        &owner,
        "type CallbackBroken { order_id: Int status: String }",
    )
    .await
    .unwrap();
    install_schema(
        &owner,
        "type CallbackUnique { order_id: String @index(unique: true) status: String }",
    )
    .await
    .unwrap();

    for (binding_id, source_id, collection) in [
        ("bind-unauthored", "src-unauthored", "CallbackUnauthored"),
        ("bind-broken", "src-broken", "CallbackBroken"),
        ("bind-unique", "src-unique", "CallbackUnique"),
    ] {
        owner
            .write(
                "test.callback_source",
                &format!(
                    r#"mutation {{ create_EventSource(input: {{ event_source_id: "{source_id}", node_did: "{node_did}", source_collection: "{collection}" }}) {{ _docID }} }}"#
                ),
            )
            .await
            .unwrap();
        owner
            .write(
                "test.callback_binding",
                &format!(
                    r#"mutation {{ create_CallbackBinding(input: {{ binding_id: "{binding_id}", node_did: "{node_did}", callback_id: "cb-1", event_source_id: "{source_id}", enabled: true }}) {{ _docID }} }}"#
                ),
            )
            .await
            .unwrap();
    }

    let node_did_str = home.did().to_owned();
    let runtime = crate::runner::embedded::home::RunningRuntime {
        shutdown: watch::channel(false).0,
        handle: nuclei::spawn(async { Ok(()) }),
        node_did: node_did_str.clone(),
    };
    let (_ready_tx, ready) = watch::channel(Some(Ok(())));
    let locator = TrialLocator {
        trial_node_did: node_did_str.clone(),
        peer_node_dids: Vec::new(),
        session_id: "callback-err-session".into(),
        home_hint: None,
    };
    let scope = crate::runner::embedded::executor::scope::TrialScopeHandle::new(TrialScope::new(
        &node_did_str,
        &locator.session_id,
    ));
    let evaluator = home.evaluator_identity(&spec.evaluator_did).unwrap();
    let capability =
        gents_store::identity::KeyIdentity::load_or_create(home.path().join("evaluator.key"), None)
            .unwrap()
            .client_signing_capability()
            .unwrap();
    let control = InProcessNodeControl::from_booted(home, runtime, ready, None);
    let endpoint = GraphqlEndpoint::anonymous(control.graphql_url());
    let cluster = EvalCluster::new(
        vec![NodeHandle::new(endpoint, Box::new(control))],
        Scope::Dedicated,
    )
    .unwrap();
    let tenant =
        TenantHandle::from_cluster(&cluster, evaluator, capability, dir.path().to_path_buf())
            .unwrap();
    let cancel = CancellationToken::new();
    let env = StageEnv {
        agent_did: "did:test:unselected",
        peer_agent_dids: &[],
        cancel: &cancel,
        cluster: &cluster,
        tenant: &tenant,
        pooled_wave_concurrency: None,
        locator: &locator,
        scope: &scope,
        fixture: None,
        bindings: None,
    };
    let node = cluster.primary();

    // 1. Existing binding targeting an unauthored collection -> Unconfigured (ModelAcceptance).
    let unauthored = Delivery::send(
        &spec,
        node,
        &client,
        &CallbackDelivery {
            binding_id: "bind-unauthored".into(),
            document: json!({"order_id": "u-1"}),
        },
        true,
    )
    .await
    .unwrap();
    assert!(matches!(unauthored, DeliveryOutcome::Unconfigured(_)));
    let stage_unauthored = super::run(
        &spec,
        &env,
        node,
        &client,
        &harness_stage("cb_unauthored", DELIVER_CALLBACK, json!({})),
        &StageAction::DeliverCallback(CallbackDelivery {
            binding_id: "bind-unauthored".into(),
            document: json!({"order_id": "u-1"}),
        }),
        true,
    )
    .await
    .unwrap();
    assert!(matches!(
        stage_unauthored,
        (
            None,
            StageSubmission::Failed {
                kind: OutcomeKind::ModelAcceptance,
                ..
            }
        )
    ));

    // 2. Existing binding targeting an incompatible collection -> ModelAcceptance post-prompt,
    //    Infrastructure pre-prompt.
    for (seen_prompt, expected_kind) in [
        (true, OutcomeKind::ModelAcceptance),
        (false, OutcomeKind::Infrastructure),
    ] {
        let stage_broken = super::run(
            &spec,
            &env,
            node,
            &client,
            &harness_stage("cb_broken", DELIVER_CALLBACK, json!({})),
            &StageAction::DeliverCallback(CallbackDelivery {
                binding_id: "bind-broken".into(),
                document: json!({"order_id": "b-1", "status": "open"}),
            }),
            seen_prompt,
        )
        .await
        .unwrap();
        assert!(
            matches!(
                stage_broken,
                (None, StageSubmission::Failed { kind, .. }) if kind == expected_kind
            ),
            "seen_prompt={seen_prompt} expected {expected_kind:?}, got {stage_broken:?}"
        );
    }

    // 3. Unique-index violation on delivery -> IncompatibleSchema (not Infrastructure).
    let first = Delivery::send(
        &spec,
        node,
        &client,
        &CallbackDelivery {
            binding_id: "bind-unique".into(),
            document: json!({"order_id": "dup-1", "status": "open"}),
        },
        true,
    )
    .await
    .unwrap();
    assert!(matches!(first, DeliveryOutcome::Sent(_)));
    let duplicate = Delivery::send(
        &spec,
        node,
        &client,
        &CallbackDelivery {
            binding_id: "bind-unique".into(),
            document: json!({"order_id": "dup-1", "status": "open"}),
        },
        true,
    )
    .await
    .unwrap();
    assert!(matches!(duplicate, DeliveryOutcome::IncompatibleSchema(_)));

    // 4. Transport/operational failure -> Err (Infrastructure).
    let broken_access = ConfigAccess::Graphql(GraphqlEndpoint::anonymous(
        "http://127.0.0.1:1/api/v0/graphql",
    ));
    let operational = Delivery::send(
        &spec,
        node,
        &broken_access,
        &CallbackDelivery {
            binding_id: "bind-unique".into(),
            document: json!({"order_id": "op-1", "status": "open"}),
        },
        true,
    )
    .await;
    assert!(operational.is_err());

    cluster.shutdown().await;
}
