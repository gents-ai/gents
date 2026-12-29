use chrono::Timelike;
use gents_store::identity::NodeIdentity;

use super::*;

#[nuclei::test]
async fn schedule_source_filters_trigger_batches_and_caches_next_run_at() {
    let (db, _user, _access, behavior) = signed_materializer_agent("sched-batch-filter").await;
    let node = db.node.clone();
    let owner_did = db.node_identity.did().to_owned();
    let future = (Utc::now() + ChronoDuration::hours(1)).to_rfc3339_opts(SecondsFormat::Secs, true);
    let active_trigger_doc_id = create_schedule_with_next_run_at(
        &node,
        &owner_did,
        ScheduleFixture {
            trigger_id: "sched-active",
            schedule_id: "sched-active",
            task_id: "task-active",
            cadence: interval_cadence_json(),
            next_run_at: Some(&future),
            concurrency: "serial",
        },
    )
    .await;
    let unrelated_trigger_doc_id = create_schedule_with_next_run_at(
        &node,
        &owner_did,
        ScheduleFixture {
            trigger_id: "sched-other",
            schedule_id: "sched-other",
            task_id: "task-other",
            cadence: interval_cadence_json(),
            next_run_at: Some(&future),
            concurrency: "serial",
        },
    )
    .await;
    let task = ResolvedTask {
        emit_outcome: false,
        task_id: "task-active".to_owned(),
        name: None,
        agent_did: behavior.agent_did.clone(),
        prompt_template: "work".to_owned(),
        goal_objective_template: None,
        goal_token_budget: None,
        goal_max_infrastructure_retries: None,
        output_schema_ref: None,
        hooks: Vec::new(),
        command: None,
    };
    let schedule = ResolvedSchedule {
        session_id_template: None,
        create_session: false,
        max_fires_per_hour: gents_documents::DEFAULT_MAX_FIRES_PER_HOUR,
        trigger_doc_id: active_trigger_doc_id.clone(),
        schedule_doc_id: schedule_doc_id(&node, &owner_did, "sched-active").await,
        schedule_id: "sched-active".to_owned(),
        task,
        cadence: ScheduleCadence::Interval { interval_secs: 60 },
        concurrency: ConcurrencyMode::Serial,
    };
    let mut schedules = RapidHashMap::new();
    schedules.insert("sched-active".to_owned(), schedule);
    let snapshot = snapshot_with_agent_and_schedules(behavior, schedules);
    let (_tx, rx) = watch::channel(snapshot.clone());
    let cancel = CancellationToken::new();
    let mut source = ScheduleSource::new(rx, node.clone(), cancel);

    // Seed visible_schedules + cached_next_run_at via initial scan.
    source.prime_cache_for_test(&snapshot).await;

    let col_ids =
        gents_store::subscription_source::collection_ids(&node, ["Trigger", "Schedule"]).unwrap();
    let trigger_col_id = col_ids[0].clone();
    let schedule_col_id = col_ids[1].clone();

    let unrelated_batch = events::DocumentChangeBatch {
        resync_required: false,
        updates: 1,
        changes: vec![events::DocumentChange {
            collection_id: trigger_col_id.clone(),
            doc_id: unrelated_trigger_doc_id,
            has_local_write: false,
        }],
    };
    assert!(
        !source
            .should_wake_on_batch(&snapshot, unrelated_batch)
            .await,
        "Trigger change for a non-active schedule must not wake ScheduleSource"
    );

    let unchanged_cursor_batch = events::DocumentChangeBatch {
        resync_required: false,
        updates: 1,
        changes: vec![events::DocumentChange {
            collection_id: trigger_col_id.clone(),
            doc_id: active_trigger_doc_id.clone(),
            has_local_write: false,
        }],
    };
    assert!(
        !source
            .should_wake_on_batch(&snapshot, unchanged_cursor_batch)
            .await,
        "Trigger update with unchanged next_run_at must not wake ScheduleSource"
    );

    let new_next_run =
        (Utc::now() + ChronoDuration::hours(2)).to_rfc3339_opts(SecondsFormat::Secs, true);
    let escaped_doc = escape_graphql_string(&active_trigger_doc_id);
    let escaped_next = escape_graphql_string(&new_next_run);
    gents_store::config_client::ConfigAccess::transact_local_write(
        &node,
        None,
        "test.schedule_external_next_run_edit",
        |txn| {
            let escaped_doc = &escaped_doc;
            let escaped_next = &escaped_next;
            Box::pin(async move {
                txn.execute(&format!(
                    r#"mutation {{ update_Trigger(docID: "{escaped_doc}", input: {{ next_run_at: "{escaped_next}" }}) {{ _docID }} }}"#
                ))
                .await?;
                Ok::<_, anyhow::Error>(())
            })
        },
    )
    .await
    .unwrap();
    let changed_cursor_batch = events::DocumentChangeBatch {
        resync_required: false,
        updates: 1,
        changes: vec![events::DocumentChange {
            collection_id: trigger_col_id,
            doc_id: active_trigger_doc_id,
            has_local_write: false,
        }],
    };
    assert!(
        source
            .should_wake_on_batch(&snapshot, changed_cursor_batch)
            .await,
        "External Trigger next_run_at edit must wake ScheduleSource"
    );

    let schedule_batch = events::DocumentChangeBatch {
        resync_required: false,
        updates: 1,
        changes: vec![events::DocumentChange {
            collection_id: schedule_col_id,
            doc_id: "sched-doc".to_owned(),
            has_local_write: false,
        }],
    };
    assert!(
        source.should_wake_on_batch(&snapshot, schedule_batch).await,
        "Schedule collection change must wake ScheduleSource"
    );

    node.shutdown().await.unwrap();
}

async fn read_trigger_cursor(
    node: &defra_node::Node,
    owner_did: &str,
    trigger_id: &str,
) -> anyhow::Result<Option<String>> {
    let mut results = gents_documents::load_trigger_next_run_at_batch(
        node,
        &[(owner_did.to_owned(), trigger_id.to_owned())],
    )
    .await;
    anyhow::ensure!(results.len() == 1, "singleton cursor result is missing");
    results.remove(0)
}

fn schedule_test_behavior() -> Arc<ResolvedAgent> {
    static BEHAVIOR: std::sync::OnceLock<Arc<ResolvedAgent>> = std::sync::OnceLock::new();
    BEHAVIOR
        .get_or_init(|| integration_test_agent("general"))
        .clone()
}

async fn create_schedule_cadence_doc(
    node: &Arc<defra_node::Node>,
    owner_did: &str,
    schedule_id: &str,
    cadence: serde_json::Value,
) {
    let input = serde_json::json!({
        "node_did": owner_did,
        "schedule_id": schedule_id,
        "cadence": cadence,
    });
    gents_store::config_client::ConfigAccess::transact_local_write(
        node,
        None,
        "test.schedule_cadence_fixture",
        |txn| {
            let input = &input;
            Box::pin(async move {
                txn.execute_with_variables(
                    "mutation($input:ScheduleMutationInputArg!){create_Schedule(input:$input){_docID}}",
                    &serde_json::json!({"input":input}),
                )
                .await?;
                Ok::<_, anyhow::Error>(())
            })
        },
    )
    .await
    .unwrap();
}

struct ScheduleFixture<'a> {
    trigger_id: &'a str,
    schedule_id: &'a str,
    task_id: &'a str,
    cadence: serde_json::Value,
    next_run_at: Option<&'a str>,
    concurrency: &'a str,
}

async fn create_schedule_with_next_run_at(
    node: &Arc<defra_node::Node>,
    owner_did: &str,
    fixture: ScheduleFixture<'_>,
) -> String {
    let ScheduleFixture {
        trigger_id,
        schedule_id,
        task_id,
        cadence,
        next_run_at,
        concurrency,
    } = fixture;
    create_schedule_cadence_doc(node, owner_did, schedule_id, cadence).await;
    let mut input = serde_json::json!({
        "node_did": owner_did,
        "trigger_id": trigger_id,
        "task_id": task_id,
        "source": {"kind": "schedule", "schedule_id": schedule_id},
        "enabled": true,
        "concurrency": concurrency,
        "fire_count": 0,
    });
    if let Some(next_run_at) = next_run_at {
        input["next_run_at"] = serde_json::Value::String(next_run_at.to_owned());
    }
    gents_store::config_client::ConfigAccess::transact_local_write(
        node,
        None,
        "test.schedule_trigger_fixture",
        |txn| {
            let input = &input;
            Box::pin(async move {
                txn.execute_with_variables(
                    "mutation($input:TriggerMutationInputArg!){create_Trigger(input:$input){_docID}}",
                    &serde_json::json!({"input":input}),
                )
                .await?;
                Ok::<_, anyhow::Error>(())
            })
        },
    )
    .await
    .unwrap();

    let query = format!(
        r#"{{ Trigger(filter: {{ node_did: {{ _eq: "{}" }}, trigger_id: {{ _eq: "{}" }} }}, limit: 2) {{ _docID }} }}"#,
        escape_graphql_string(owner_did),
        escape_graphql_string(trigger_id),
    );
    let response = node.execute(&query).await;
    let rows = gents_store::graphql::rows::<serde_json::Value>(&response, "Trigger")
        .expect("query seeded Trigger");
    assert_eq!(
        rows.len(),
        1,
        "seeded trigger {trigger_id} is ambiguous or missing"
    );
    rows[0]["_docID"]
        .as_str()
        .expect("Trigger._docID is a string")
        .to_string()
}

async fn observed_trigger(
    node: &defra_node::Node,
    owner_did: &str,
    trigger_id: &str,
) -> serde_json::Value {
    let query = format!(
        r#"{{ Trigger(filter: {{ node_did: {{ _eq: "{}" }}, trigger_id: {{ _eq: "{}" }} }}, limit: 2) {{ _docID task_id source enabled concurrency next_run_at last_attempt_at last_status last_error fire_count }} }}"#,
        escape_graphql_string(owner_did),
        escape_graphql_string(trigger_id),
    );
    let response = node.execute(&query).await;
    let rows = gents_store::graphql::rows::<serde_json::Value>(&response, "Trigger")
        .expect("query Trigger observations");
    assert_eq!(
        rows.len(),
        1,
        "owner-scoped trigger {trigger_id} disappeared or is ambiguous"
    );
    rows[0].clone()
}

async fn wait_for_trigger_status(
    node: &defra_node::Node,
    owner_did: &str,
    trigger_id: &str,
    status: &str,
) -> serde_json::Value {
    let what = format!("Trigger.last_status for {trigger_id} became {status}");
    gents_store::test_support::read_when_changed(node, "Trigger", &what, async || {
        let trigger = observed_trigger(node, owner_did, trigger_id).await;
        if trigger["last_status"].as_str() == Some(status) {
            Ok(trigger)
        } else {
            Err(trigger)
        }
    })
    .await
}

async fn observed_schedule_cadence(
    node: &defra_node::Node,
    owner_did: &str,
    schedule_id: &str,
) -> ScheduleCadence {
    let query = format!(
        r#"{{ Schedule(filter: {{ node_did: {{ _eq: "{}" }}, schedule_id: {{ _eq: "{}" }} }}, limit: 2) {{ cadence }} }}"#,
        escape_graphql_string(owner_did),
        escape_graphql_string(schedule_id),
    );
    let response = node.execute(&query).await;
    let rows = gents_store::graphql::rows::<serde_json::Value>(&response, "Schedule")
        .expect("query Schedule cadence");
    assert_eq!(
        rows.len(),
        1,
        "owner-scoped schedule {schedule_id} disappeared or is ambiguous"
    );
    serde_json::from_value(rows[0]["cadence"].clone()).expect("decode canonical ScheduleCadence")
}

async fn schedule_doc_id(node: &defra_node::Node, owner: &str, id: &str) -> String {
    let response = node.execute(&format!(
        r#"{{ Schedule(filter: {{ node_did: {{ _eq: "{}" }}, schedule_id: {{ _eq: "{}" }} }}, limit: 2) {{ _docID }} }}"#,
        escape_graphql_string(owner), escape_graphql_string(id),
    )).await;
    let rows = gents_store::graphql::rows::<serde_json::Value>(&response, "Schedule").unwrap();
    assert_eq!(rows.len(), 1);
    rows[0]["_docID"].as_str().unwrap().to_owned()
}

fn interval_cadence_json() -> serde_json::Value {
    serde_json::json!({"kind": "interval", "interval_secs": 60})
}

#[nuclei::test]
async fn schedule_cursor_batch_matches_exact_owner_reads_and_isolates_scope_errors() {
    let node_db = gents_store::test_support::TestStore::start(
        "schedule-cursor-batch-matches-exact-owne",
        gents_observe::lifecycle_hooks::composition(),
    )
    .await;
    let node = node_db.node.clone();
    ensure_runtime_schemas(node.as_ref()).await.unwrap();
    let owner_a = schedule_test_behavior().node_did().to_owned();
    let owner_b = "did:test:schedule-cursor-other-owner";
    let cursor_a = "2026-08-26T00:00:00Z";
    let cursor_b = "2026-08-27T00:00:00Z";
    create_schedule_with_next_run_at(
        &node,
        &owner_a,
        ScheduleFixture {
            trigger_id: "shared-trigger-id",
            schedule_id: "cursor-schedule-a",
            task_id: "task-a",
            cadence: interval_cadence_json(),
            next_run_at: Some(cursor_a),
            concurrency: "serial",
        },
    )
    .await;
    create_schedule_with_next_run_at(
        &node,
        owner_b,
        ScheduleFixture {
            trigger_id: "shared-trigger-id",
            schedule_id: "cursor-schedule-b",
            task_id: "task-b",
            cadence: interval_cadence_json(),
            next_run_at: Some(cursor_b),
            concurrency: "serial",
        },
    )
    .await;

    let scopes = vec![
        (owner_a.clone(), "shared-trigger-id".to_owned()),
        (owner_b.to_owned(), "shared-trigger-id".to_owned()),
        (String::new(), "shared-trigger-id".to_owned()),
    ];
    let batch = gents_documents::load_trigger_next_run_at_batch(node.as_ref(), &scopes).await;
    assert_eq!(batch.len(), 3);
    assert_eq!(batch[0].as_ref().unwrap().as_deref(), Some(cursor_a));
    assert_eq!(batch[1].as_ref().unwrap().as_deref(), Some(cursor_b));
    assert!(
        batch[2].is_err(),
        "invalid owner error must remain per-trigger"
    );
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn schedule_cursor_batches_more_than_one_chunk() {
    let node_db = gents_store::test_support::TestStore::start(
        "schedule-cursor-batches-more-than-one-ch",
        gents_observe::lifecycle_hooks::composition(),
    )
    .await;
    let node = node_db.node.clone();
    ensure_runtime_schemas(node.as_ref()).await.unwrap();
    let owner = schedule_test_behavior().node_did().to_owned();
    let scopes = (0..128)
        .map(|index| (owner.clone(), format!("missing-schedule-trigger-{index}")))
        .collect::<Vec<_>>();
    let (cursors, query_count) =
        gents_documents::event_trigger::count_trigger_cursor_batch_queries(
            gents_documents::load_trigger_next_run_at_batch(node.as_ref(), &scopes),
        )
        .await;

    assert_eq!(cursors.len(), 128);
    assert!(cursors.iter().all(|cursor| matches!(cursor, Ok(None))));
    assert_eq!(query_count, 2, "128 scopes use two 64-alias queries");
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn schedule_source_stops_loading_chunks_after_first_due_trigger() {
    let behavior = schedule_test_behavior();
    let node_db = gents_store::test_support::TestStore::start_as(
        "schedule-source-stops-loading-chunks",
        behavior.node_did(),
        gents_observe::lifecycle_hooks::composition(),
    )
    .await;
    let node = node_db.node.clone();
    let mut task = resolved_task("due schedule");
    task.agent_did = behavior.agent_did.clone();
    let mut schedules = (0..128)
        .map(|index| {
            let trigger_id = format!("lazy-schedule-trigger-{index}");
            (
                trigger_id.clone(),
                resolved_schedule(&trigger_id, task.clone()),
            )
        })
        .collect::<RapidHashMap<_, _>>();
    let first_trigger_id = schedules
        .keys()
        .next()
        .expect("snapshot has active schedules")
        .clone();
    let owner = behavior.node_did().to_owned();
    let past = (Utc::now() - ChronoDuration::seconds(1)).to_rfc3339();
    create_schedule_with_next_run_at(
        &node,
        &owner,
        ScheduleFixture {
            trigger_id: &first_trigger_id,
            schedule_id: &first_trigger_id,
            task_id: &task.task_id,
            cadence: interval_cadence_json(),
            next_run_at: Some(&past),
            concurrency: "serial",
        },
    )
    .await;
    let schedule_doc = schedule_doc_id(&node, &owner, &first_trigger_id).await;
    for schedule in schedules.values_mut() {
        schedule.schedule_doc_id = schedule_doc.clone();
    }
    let snapshot = snapshot_with_agent_and_schedules(behavior, schedules);

    let (_snapshot_tx, snapshot_rx) = watch::channel(snapshot);
    let cancel = CancellationToken::new();
    let mut source = ScheduleSource::new(snapshot_rx, node.clone(), cancel.clone())
        .with_tick_every(Duration::from_millis(1));
    let (intent, query_count) =
        gents_documents::event_trigger::count_trigger_cursor_batch_queries(source.next_fire())
            .await;

    let intent = intent.expect("first active schedule is due");
    assert_eq!(
        intent.trigger_id.as_deref(),
        Some(first_trigger_id.as_str())
    );
    assert_eq!(
        query_count, 1,
        "later cursor chunks are not read after a due trigger"
    );
    drop(intent);
    cancel.cancel();
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn schedule_source_next_fire_emits_intent_when_schedule_is_due() {
    let behavior = schedule_test_behavior();
    let node_db = gents_store::test_support::TestStore::start_as(
        "schedule-source-next-fire-emits-intent",
        behavior.node_did(),
        gents_observe::lifecycle_hooks::composition(),
    )
    .await;
    let node = node_db.node.clone();
    let owner_did = behavior.node_did().to_string();
    let past = (Utc::now() - ChronoDuration::seconds(1)).to_rfc3339();
    let trigger_doc_id = create_schedule_with_next_run_at(
        &node,
        &owner_did,
        ScheduleFixture {
            trigger_id: "sched-1",
            schedule_id: "sched-1",
            task_id: "task-1",
            cadence: interval_cadence_json(),
            next_run_at: Some(&past),
            concurrency: "serial",
        },
    )
    .await;
    let persisted_next_run_at = read_trigger_cursor(node.as_ref(), &owner_did, "sched-1")
        .await
        .unwrap()
        .unwrap();

    let task = ResolvedTask {
        emit_outcome: false,
        task_id: "task-1".to_string(),
        name: None,
        agent_did: behavior.agent_did.clone(),
        prompt_template: "hi".to_string(),
        goal_objective_template: None,
        goal_token_budget: None,
        goal_max_infrastructure_retries: None,
        output_schema_ref: None,
        hooks: Vec::new(),
        command: None,
    };
    let schedule = ResolvedSchedule {
        session_id_template: None,
        create_session: false,
        max_fires_per_hour: gents_documents::DEFAULT_MAX_FIRES_PER_HOUR,
        trigger_doc_id,
        schedule_doc_id: schedule_doc_id(&node, &owner_did, "sched-1").await,
        schedule_id: "sched-1".to_string(),
        task,
        cadence: ScheduleCadence::Interval { interval_secs: 60 },
        concurrency: ConcurrencyMode::Serial,
    };
    let snapshot = snapshot_with_agent_and_schedules(
        behavior,
        RapidHashMap::from_iter([("sched-1".to_string(), schedule)]),
    );
    let (_tx, rx) = watch::channel(snapshot);
    let cancel = CancellationToken::new();
    let mut source = ScheduleSource::new(rx, node.clone(), cancel.clone())
        .with_tick_every(Duration::from_millis(50));

    let intent = nuclei::time::timeout(STALL_CEILING, source.next_fire())
        .await
        .expect("next_fire timed out")
        .expect("next_fire returned None");

    assert_eq!(intent.trigger_id.as_deref(), Some("sched-1"));
    assert_eq!(intent.trigger_kind, TriggerKind::Schedule);
    assert_eq!(intent.concurrency, ConcurrencyMode::Serial);
    assert_eq!(intent.task.task_id, "task-1");
    assert!(intent.doc_vars.is_none());
    assert!(intent.args_vars.is_none());
    assert_eq!(
        intent.durable_fire_key,
        gents_protocol::trigger_delivery::durable_fire_key(
            "schedule",
            &["sched-1", &persisted_next_run_at]
        )
    );

    let ev = &intent.event_vars;
    assert_eq!(ev["trigger_id"].as_str(), Some("sched-1"));
    assert_eq!(ev["trigger_kind"].as_str(), Some("schedule"));
    assert!(
        ev["fired_at"].is_string(),
        "fired_at should be a string, got {:?}",
        ev["fired_at"]
    );
    let retry = nuclei::time::timeout(STALL_CEILING, source.next_fire())
        .await
        .expect("unacknowledged occurrence remains due")
        .expect("schedule source remains active");
    assert_eq!(retry.durable_fire_key, intent.durable_fire_key);
}

#[nuclei::test]
async fn schedule_source_on_result_writes_runtime_fields_on_fired_and_skipped() {
    let behavior = schedule_test_behavior();
    let node_db = gents_store::test_support::TestStore::start_as(
        "schedule-source-on-result-writes-fields",
        behavior.node_did(),
        gents_observe::lifecycle_hooks::composition(),
    )
    .await;
    let node = node_db.node.clone();
    let owner_did = behavior.node_did().to_string();

    let initial_next_run_at = (Utc::now() - ChronoDuration::seconds(1)).to_rfc3339();
    let trigger_doc_id = create_schedule_with_next_run_at(
        &node,
        &owner_did,
        ScheduleFixture {
            trigger_id: "sched-1",
            schedule_id: "sched-1",
            task_id: "task-1",
            cadence: interval_cadence_json(),
            next_run_at: Some(&initial_next_run_at),
            concurrency: "serial",
        },
    )
    .await;

    let task = ResolvedTask {
        emit_outcome: false,
        task_id: "task-1".to_string(),
        name: None,
        agent_did: behavior.agent_did.clone(),
        prompt_template: "hi".to_string(),
        goal_objective_template: None,
        goal_token_budget: None,
        goal_max_infrastructure_retries: None,
        output_schema_ref: None,
        hooks: Vec::new(),
        command: None,
    };
    let schedule = ResolvedSchedule {
        session_id_template: None,
        create_session: false,
        max_fires_per_hour: gents_documents::DEFAULT_MAX_FIRES_PER_HOUR,
        trigger_doc_id,
        schedule_doc_id: schedule_doc_id(&node, &owner_did, "sched-1").await,
        schedule_id: "sched-1".to_string(),
        task,
        cadence: ScheduleCadence::Interval { interval_secs: 60 },
        concurrency: ConcurrencyMode::Serial,
    };
    let interval_secs = match schedule.cadence {
        ScheduleCadence::Interval { interval_secs } => interval_secs,
        ScheduleCadence::Cron { .. } | ScheduleCadence::Once { .. } => {
            panic!("test helper should build an interval schedule")
        }
    };
    let snapshot = snapshot_with_agent_and_schedules(
        behavior,
        RapidHashMap::from_iter([("sched-1".to_string(), schedule)]),
    );
    let (_tx, rx) = watch::channel(snapshot);
    let cancel = CancellationToken::new();
    let mut source = ScheduleSource::new(rx, node.clone(), cancel.clone())
        .with_tick_every(Duration::from_millis(50));

    let intent = nuclei::time::timeout(STALL_CEILING, source.next_fire())
        .await
        .expect("next_fire timed out (fired)")
        .expect("next_fire returned None (fired)");
    (intent.on_result)(FireResult::Fired {
        request_id: "req-0".to_string(),
    });
    let expected_next_run_at_fired = (DateTime::parse_from_rfc3339(&initial_next_run_at)
        .unwrap()
        .with_timezone(&Utc)
        + ChronoDuration::seconds(interval_secs))
    .to_rfc3339();
    let fired = wait_for_trigger_status(node.as_ref(), &owner_did, "sched-1", "fired").await;
    assert_eq!(fired["last_status"].as_str(), Some("fired"));
    assert_eq!(fired["fire_count"].as_i64(), Some(1));
    let fired_next = fired["next_run_at"]
        .as_str()
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.with_timezone(&Utc).timestamp());
    let expected_next_fired = DateTime::parse_from_rfc3339(&expected_next_run_at_fired)
        .unwrap()
        .with_timezone(&Utc)
        .timestamp();
    assert_eq!(fired_next, Some(expected_next_fired));
    assert!(
        fired["last_attempt_at"].is_string(),
        "last_attempt_at should be set after a fire: {}",
        fired
    );
    assert_eq!(fired["task_id"].as_str(), Some("task-1"));
    assert_eq!(fired["enabled"].as_bool(), Some(true));
    assert_eq!(fired["concurrency"].as_str(), Some("serial"));
    assert_eq!(
        fired["source"]["kind"].as_str(),
        Some("schedule"),
        "Trigger.source must keep pointing at the Schedule: {fired}"
    );
    assert_eq!(
        observed_schedule_cadence(node.as_ref(), &owner_did, "sched-1").await,
        ScheduleCadence::Interval { interval_secs: 60 },
    );

    let rewound_next_run_at =
        (Utc::now() - ChronoDuration::seconds(1)).to_rfc3339_opts(SecondsFormat::Secs, true);
    let escaped_owner = escape_graphql_string(&owner_did);
    let escaped_trigger_id = escape_graphql_string("sched-1");
    let escaped_rewound = escape_graphql_string(&rewound_next_run_at);
    let preserved_last_attempt = fired["last_attempt_at"]
        .as_str()
        .expect("last_attempt_at must be set after the fired writeback")
        .to_string();
    let escaped_preserved_last_attempt = escape_graphql_string(&preserved_last_attempt);
    let mutation = format!(
        r#"mutation {{
            update_Trigger(
                filter: {{ node_did: {{ _eq: "{escaped_owner}" }}, trigger_id: {{ _eq: "{escaped_trigger_id}" }} }},
                input: {{
                    next_run_at: "{escaped_rewound}",
                    last_attempt_at: "{escaped_preserved_last_attempt}"
                }}
            ) {{ _docID }}
        }}"#
    );
    let resp = node.execute(&mutation).await;
    assert!(
        !resp.has_errors(),
        "rewind mutation failed: {:?}",
        resp.errors
    );

    let intent2 = nuclei::time::timeout(STALL_CEILING, source.next_fire())
        .await
        .expect("next_fire timed out (skipped)")
        .expect("next_fire returned None (skipped)");
    (intent2.on_result)(FireResult::Skipped {
        reason: "serial: prior fire still in-flight".to_string(),
    });
    let expected_next_run_at_skipped = (DateTime::parse_from_rfc3339(&rewound_next_run_at)
        .unwrap()
        .with_timezone(&Utc)
        + ChronoDuration::seconds(interval_secs))
    .to_rfc3339();
    let skipped = wait_for_trigger_status(node.as_ref(), &owner_did, "sched-1", "skipped").await;
    assert_eq!(skipped["last_status"].as_str(), Some("skipped"));
    assert_eq!(skipped["fire_count"].as_i64(), Some(1));
    let skipped_next = skipped["next_run_at"]
        .as_str()
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.with_timezone(&Utc).timestamp());
    let expected_next_skipped = DateTime::parse_from_rfc3339(&expected_next_run_at_skipped)
        .unwrap()
        .with_timezone(&Utc)
        .timestamp();
    assert_eq!(skipped_next, Some(expected_next_skipped));
    assert_eq!(skipped["task_id"].as_str(), Some("task-1"));
    assert_eq!(skipped["enabled"].as_bool(), Some(true));
    assert_eq!(skipped["concurrency"].as_str(), Some("serial"));
    assert_eq!(
        observed_schedule_cadence(node.as_ref(), &owner_did, "sched-1").await,
        ScheduleCadence::Interval { interval_secs: 60 },
    );
}

#[nuclei::test]
async fn schedule_source_next_fire_honors_cancellation_token() {
    let node_db = gents_store::test_support::TestStore::start(
        "schedule-source-next-fire-honors-cancell",
        gents_observe::lifecycle_hooks::composition(),
    )
    .await;
    let node = node_db.node.clone();
    ensure_runtime_schemas(node.as_ref()).await.unwrap();

    let snapshot = snapshot_with_schedules(RapidHashMap::new());
    let (_tx, rx) = watch::channel(snapshot);
    let cancel = CancellationToken::new();
    let mut source = ScheduleSource::new(rx, node.clone(), cancel.clone())
        .with_tick_every(Duration::from_secs(30));

    cancel.cancel();

    let start = Instant::now();
    let result = nuclei::time::timeout(STALL_CEILING, source.next_fire())
        .await
        .expect("next_fire did not return after cancel");
    let elapsed = start.elapsed();

    assert!(
        result.is_none(),
        "expected None after cancel, got Some(intent) with trigger_id={:?}",
        result.as_ref().and_then(|i| i.trigger_id.as_deref())
    );
    assert!(
        elapsed < Duration::from_secs(1),
        "next_fire should return promptly on cancel, took {elapsed:?}"
    );
}

#[nuclei::test]
async fn trigger_engine_enqueues_agent_request_for_due_schedule_e2e() {
    let template = schedule_test_behavior();
    let runtime = template.node.identity.clone();
    let binding = gents_store::identity::provision_agent_identity(runtime.as_ref()).unwrap();
    let mut resolved = template.as_ref().clone();
    resolved.agent_did = binding.agent_did.clone();
    resolved.agent_identity =
        gents_store::identity::resolve_agent_identity(runtime.as_ref(), &binding).unwrap();
    let behavior = Arc::new(resolved);
    let directory = tempfile::tempdir().unwrap();
    let user =
        gents_store::identity::KeyIdentity::load_or_create(directory.path().join("user.key"), None)
            .unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let node = Arc::new(
        defra_node::Node::builder()
            .with_node_identity_did(behavior.node_did())
            .with_node_acp_owner(behavior.node_did())
            .with_node_acp_enabled()
            .with_http(defra_node::HttpConfig::with_listener(listener).unwrap())
            .build()
            .await
            .unwrap(),
    );
    ensure_runtime_schemas(node.as_ref()).await.unwrap();
    let owner_did = behavior.node_did().to_string();
    gents_store::test_support::grant_operator_user(&node, runtime.as_ref(), &user).await;
    gents_store::identity::GrantSet::AgentBaseline
        .grant(
            &gents_store::config_client::ConfigAccess::local_as(
                node.clone(),
                identity::Did::new(&owner_did).unwrap(),
            ),
            &identity::Did::new(&behavior.agent_did).unwrap(),
        )
        .await
        .unwrap();
    let past = (Utc::now() - ChronoDuration::seconds(1)).to_rfc3339();
    let endpoint = gents_store::config_client::GraphqlEndpoint::as_principal(
        format!("http://{address}/api/v0/graphql"),
        user.did(),
    )
    .with_client_signing_capability(user.client_signing_capability().unwrap())
    .unwrap()
    .with_client_signed_agent_creates();
    let user_access = gents_store::config_client::ConfigAccess::Graphql(endpoint);
    let node_input = serde_json::json!({"node_did":owner_did});
    let created = user_access
        .transact_write("test.schedule.node", |txn| {
            let input = &node_input;
            Box::pin(async move {
                txn.execute_desired_state_mutation(
            "mutation($input: NodeMutationInputArg!) { create_Node(input:$input) { _docID } }",
            &serde_json::json!({"input":input}), gents_store::collection::Collection::Node, true).await
            })
        })
        .await
        .unwrap();
    let node_doc = gents_protocol::graphql::extract_mutation_doc_id(&created, "Node").unwrap();
    user_access
        .add_actor_relationship(
            "Node",
            &node_doc,
            "runtime_reader",
            &identity::Did::new(&owner_did).unwrap(),
        )
        .await
        .unwrap();
    let documents = [
        (gents_store::collection::Collection::Agent, serde_json::json!({"node_did":owner_did, "agent_did":binding.agent_did,
            "creation_nonce":binding.creation_nonce, "inference_profile_id":"profile"})),
        (gents_store::collection::Collection::InferenceProfile, serde_json::json!({"node_did":owner_did, "profile_id":"profile",
            "backend_id":"backend-it", "model_name":"test-model"})),
        (gents_store::collection::Collection::InferenceBackend, serde_json::json!({"node_did":owner_did, "backend_id":"backend-it",
            "name":"test", "provider_kind":"OpenAiCompatible", "endpoint":"http://127.0.0.1:1/v1", "auth":{"kind":"unauthenticated"}})),
        (gents_store::collection::Collection::Task, serde_json::json!({"node_did":owner_did, "task_id":"task-e2e", "agent_did":behavior.agent_did,
            "prompt_template":"integration fire"})),
        (gents_store::collection::Collection::Schedule, serde_json::json!({"node_did":owner_did, "schedule_id":"sched-e2e", "cadence":interval_cadence_json()})),
        (gents_store::collection::Collection::Trigger, serde_json::json!({"node_did":owner_did, "trigger_id":"sched-e2e", "task_id":"task-e2e",
            "source":{"kind":"schedule", "schedule_id":"sched-e2e"}, "enabled":true, "concurrency":"serial"})),
    ].into_iter().map(|(collection, value)| gents_documents::DesiredStateApplyDocument {
        collection, add:value.clone(), update:value,
    }).collect();
    let plan = gents_documents::DesiredStateApplyPlan::new(documents).unwrap();
    user_access
        .transact_write("test.schedule.install", |txn| {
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
    gents_documents::update_trigger_runtime_fields(
        &node,
        &owner_did,
        "sched-e2e",
        gents_documents::TriggerRuntimeUpdate {
            next_run_at: Some(past),
            last_fired_source_doc_id: None,
            last_attempt_at: None,
            last_status: None,
            last_error: None,
            fire_count_delta: None,
        },
    )
    .await
    .unwrap();
    let trigger_doc_id = observed_trigger(&node, &owner_did, "sched-e2e").await["_docID"]
        .as_str()
        .unwrap()
        .to_owned();

    let task = ResolvedTask {
        emit_outcome: false,
        task_id: "task-e2e".to_string(),
        name: Some("Mini Host Health".to_string()),
        agent_did: behavior.agent_did.clone(),
        prompt_template: "integration fire".to_string(),
        goal_objective_template: None,
        goal_token_budget: None,
        goal_max_infrastructure_retries: None,
        output_schema_ref: None,
        hooks: Vec::new(),
        command: None,
    };
    let schedule = ResolvedSchedule {
        session_id_template: None,
        create_session: false,
        max_fires_per_hour: gents_documents::DEFAULT_MAX_FIRES_PER_HOUR,
        trigger_doc_id,
        schedule_doc_id: schedule_doc_id(&node, &owner_did, "sched-e2e").await,
        schedule_id: "sched-e2e".to_string(),
        task,
        cadence: ScheduleCadence::Interval { interval_secs: 60 },
        concurrency: ConcurrencyMode::Serial,
    };
    let agent_access = gents_store::config_client::ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(&behavior.agent_did).unwrap(),
    );
    let snapshot = snapshot_with_agent_and_schedules(
        behavior,
        RapidHashMap::from_iter([("sched-e2e".to_string(), schedule)]),
    );
    let (_tx, rx) = watch::channel(snapshot);

    let cancel = CancellationToken::new();
    let materializer: Arc<dyn MaterializerHandle> =
        Arc::new(ProductionMaterializer::new(node.clone(), rx.clone()));
    let source: Box<dyn TriggerSource> = Box::new(
        ScheduleSource::new(rx.clone(), node.clone(), cancel.clone())
            .with_tick_every(Duration::from_millis(50)),
    );
    let engine = TriggerEngine::new(rx, materializer);
    let engine_cancel = cancel.clone();
    let engine_handle = nuclei::spawn(async move {
        engine.run(vec![source], engine_cancel).await;
    });

    let query = r#"query {
        AgentRequest(filter: {
            caused_by_trigger_id: { _eq: "sched-e2e" },
            caused_by_trigger_kind: { _eq: "schedule" }
        }) {
            _docID
            caused_by_trigger_id
            caused_by_trigger_kind
            lifecycle_state
            execution_origin
            session_id
            requester_did
            content
            input
        }
    }"#;
    let data = gents_store::test_support::rows_when(&agent_access, "AgentRequest", query, |data| {
        data.get("AgentRequest")
            .and_then(|v| v.as_array())
            .is_some_and(|rows| !rows.is_empty())
    })
    .await;
    let observed = data
        .get("AgentRequest")
        .and_then(|v| v.as_array())
        .and_then(|rows| rows.first())
        .cloned();

    cancel.cancel();
    let _ = nuclei::time::timeout(Duration::from_secs(2), engine_handle).await;

    let row = observed.expect(
        "no AgentRequest with caused_by_trigger_id=sched-e2e observed within 4s; \
         expected the TriggerEngine + ScheduleSource pipeline to have materialized one",
    );
    assert_eq!(
        row.get("caused_by_trigger_id").and_then(|v| v.as_str()),
        Some("sched-e2e"),
        "persisted request is missing caused_by_trigger_id lineage: {row}"
    );
    assert_eq!(
        row.get("caused_by_trigger_kind").and_then(|v| v.as_str()),
        Some("schedule"),
        "persisted request is missing caused_by_trigger_kind lineage: {row}"
    );
    assert_eq!(
        row.get("execution_origin").and_then(|v| v.as_str()),
        Some("scheduled"),
        "trigger-driven fire should set execution_origin=scheduled: {row}"
    );
    assert_eq!(
        row.get("lifecycle_state").and_then(|v| v.as_str()),
        Some("pending"),
        "ProductionMaterializer should enqueue pending requests for watcher/router execution: {row}"
    );
    let content = row
        .get("content")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    assert!(
        content.starts_with("[scheduled trigger:sched-e2e · task:task-e2e · at:20")
            && content.ends_with("]\n\nintegration fire"),
        "rendered prompt template should land in AgentRequest.content: {row}"
    );

    let visible = user_access.execute("{ AgentRequest { _docID relationships_pending } AgentSession { _docID relationships_pending } }").await.unwrap();
    let requests = visible["data"]["AgentRequest"].as_array().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["_docID"], row["_docID"]);
    assert_eq!(requests[0]["relationships_pending"], false);
    let sessions = visible["data"]["AgentSession"].as_array().unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0]["relationships_pending"], false);

    let input = row
        .get("input")
        .and_then(|value| value.as_object().cloned())
        .expect("task request should carry typed RequestInput");
    assert_eq!(
        input.get("initial_title"),
        Some(&serde_json::json!({"text": "Mini Host Health", "source": "placeholder"})),
        "a task-fired session starts with its label as a placeholder: {input:?}"
    );
    let session_id = row["session_id"].as_str().expect("request session_id");
    assert_eq!(
        gents_session::session::session_needs_generated_title(
            &agent_access,
            &owner_did,
            row["requester_did"].as_str(),
            session_id
        )
        .await
        .expect("read task session title"),
        gents_session::session::GeneratedTitleNeed::Needed,
        "the titler must rename a task-fired session"
    );
}

#[nuclei::test]
async fn schedule_source_seeds_null_next_run_at_and_fires_on_first_tick() {
    let behavior = schedule_test_behavior();
    let node_db = gents_store::test_support::TestStore::start_as(
        "schedule-source-seeds-null-next-run-at",
        behavior.node_did(),
        gents_observe::lifecycle_hooks::composition(),
    )
    .await;
    let node = node_db.node.clone();
    let owner_did = behavior.node_did().to_string();
    let trigger_doc_id = create_schedule_with_next_run_at(
        &node,
        &owner_did,
        ScheduleFixture {
            trigger_id: "sched-null",
            schedule_id: "sched-null",
            task_id: "task-null",
            cadence: interval_cadence_json(),
            next_run_at: None,
            concurrency: "serial",
        },
    )
    .await;
    let precondition = read_trigger_cursor(node.as_ref(), &owner_did, "sched-null")
        .await
        .unwrap();
    assert!(
        precondition.is_none(),
        "precondition: created Trigger should have null next_run_at, got {precondition:?}"
    );
    let task = ResolvedTask {
        emit_outcome: false,
        task_id: "task-null".to_string(),
        name: None,
        agent_did: behavior.agent_did.clone(),
        prompt_template: "hi".to_string(),
        goal_objective_template: None,
        goal_token_budget: None,
        goal_max_infrastructure_retries: None,
        output_schema_ref: None,
        hooks: Vec::new(),
        command: None,
    };
    let schedule = ResolvedSchedule {
        session_id_template: None,
        create_session: false,
        max_fires_per_hour: gents_documents::DEFAULT_MAX_FIRES_PER_HOUR,
        trigger_doc_id,
        schedule_doc_id: schedule_doc_id(&node, &owner_did, "sched-null").await,
        schedule_id: "sched-null".to_string(),
        task,
        cadence: ScheduleCadence::Interval { interval_secs: 60 },
        concurrency: ConcurrencyMode::Serial,
    };
    let snapshot = snapshot_with_agent_and_schedules(
        behavior,
        RapidHashMap::from_iter([("sched-null".to_string(), schedule)]),
    );
    let (_tx, rx) = watch::channel(snapshot);
    let cancel = CancellationToken::new();
    let mut source = ScheduleSource::new(rx, node.clone(), cancel.clone())
        .with_tick_every(Duration::from_millis(50));
    let started = Instant::now();
    let intent = nuclei::time::timeout(STALL_CEILING, source.next_fire())
        .await
        .expect(
            "next_fire did not yield a FireIntent for a trigger with null \
             next_run_at; the engine must seed the Trigger cursor on first-seen (Finding 2)",
        )
        .expect("next_fire returned None for a trigger with null next_run_at");
    let elapsed = started.elapsed();
    assert_eq!(intent.trigger_id.as_deref(), Some("sched-null"));
    assert_eq!(intent.trigger_kind, TriggerKind::Schedule);
    assert!(
        elapsed < Duration::from_secs(2),
        "first-tick fire should land within a couple of ticks, took {elapsed:?}"
    );
    let after_seed = read_trigger_cursor(node.as_ref(), &owner_did, "sched-null")
        .await
        .unwrap();
    assert!(
        after_seed.is_some(),
        "Trigger.next_run_at should no longer be null after first-seen seeding"
    );
}

#[nuclei::test]
async fn schedule_source_seeds_cron_next_run_at_without_immediate_fire() {
    let behavior = schedule_test_behavior();
    let node_db = gents_store::test_support::TestStore::start_as(
        "schedule-source-seeds-cron-next-run-at",
        behavior.node_did(),
        gents_observe::lifecycle_hooks::composition(),
    )
    .await;
    let node = node_db.node.clone();
    let owner_did = behavior.node_did().to_string();

    let trigger_doc_id = create_schedule_with_next_run_at(
        &node,
        &owner_did,
        ScheduleFixture {
            trigger_id: "sched-cron-null",
            schedule_id: "sched-cron-null",
            task_id: "task-cron",
            cadence: serde_json::json!({
                "kind": "cron",
                "expression": "30 0 * * *",
                "timezone": "America/Los_Angeles",
                "missed_run_policy": "latest_only"
            }),
            next_run_at: None,
            concurrency: "serial",
        },
    )
    .await;

    let task = ResolvedTask {
        emit_outcome: false,
        task_id: "task-cron".to_string(),
        name: None,
        agent_did: behavior.agent_did.clone(),
        prompt_template: "hi".to_string(),
        goal_objective_template: None,
        goal_token_budget: None,
        goal_max_infrastructure_retries: None,
        output_schema_ref: None,
        hooks: Vec::new(),
        command: None,
    };
    let schedule = ResolvedSchedule {
        session_id_template: None,
        create_session: false,
        max_fires_per_hour: gents_documents::DEFAULT_MAX_FIRES_PER_HOUR,
        trigger_doc_id,
        schedule_doc_id: schedule_doc_id(&node, &owner_did, "sched-cron-null").await,
        schedule_id: "sched-cron-null".to_string(),
        task,
        cadence: ScheduleCadence::Cron {
            expression: "30 0 * * *".to_string(),
            timezone: "America/Los_Angeles".to_string(),
            missed_run_policy: Some(
                gents_documents::schedule_cron::CronMissedRunPolicy::LatestOnly,
            ),
        },
        concurrency: ConcurrencyMode::Serial,
    };
    let snapshot = snapshot_with_agent_and_schedules(
        behavior,
        RapidHashMap::from_iter([("sched-cron-null".to_string(), schedule)]),
    );
    let (_tx, rx) = watch::channel(snapshot);
    let cancel = CancellationToken::new();
    let mut source = ScheduleSource::new(rx, node.clone(), cancel.clone())
        .with_tick_every(Duration::from_millis(50));
    let started_at = Utc::now();

    let handle = nuclei::spawn(async move { source.next_fire().await });
    let seeded = gents_store::test_support::read_when_changed(
        node.as_ref(),
        "Trigger",
        "cron schedule should seed the Trigger cursor",
        async || {
            read_trigger_cursor(node.as_ref(), &owner_did, "sched-cron-null")
                .await
                .unwrap()
                .ok_or("Trigger.next_run_at is still null")
        },
    )
    .await;

    cancel.cancel();
    assert!(
        handle.await.is_none(),
        "cron schedule should stay idle after seeding a future cursor"
    );

    let parsed = DateTime::parse_from_rfc3339(&seeded)
        .unwrap()
        .with_timezone(&Utc);
    assert!(
        parsed > started_at,
        "cron first seed should be in the future, got {seeded}"
    );
    let timezone = gents_documents::schedule_cron::parse_timezone("America/Los_Angeles").unwrap();
    let local = timezone.to_local(parsed).unwrap();
    assert_eq!(local.hour(), 0);
    assert_eq!(local.minute(), 30);
    let started_local_date = timezone.to_local(started_at).unwrap().date_naive();
    let next_local_date = started_local_date
        .succ_opt()
        .expect("test date should have a next day");
    assert!(
        local.date_naive() == started_local_date || local.date_naive() == next_local_date,
        "daily cron should seed to today or tomorrow in local time, got {local}"
    );
}

#[nuclei::test]
async fn schedule_source_next_fire_survives_idle_ticks_until_cancelled() {
    let node_db = gents_store::test_support::TestStore::start(
        "schedule-source-next-fire-survives-idle-",
        gents_observe::lifecycle_hooks::composition(),
    )
    .await;
    let node = node_db.node.clone();
    ensure_runtime_schemas(node.as_ref()).await.unwrap();

    let snapshot = snapshot_with_schedules(RapidHashMap::new());
    let (_tx, rx) = watch::channel(snapshot);
    let cancel = CancellationToken::new();
    let (tick_tx, tick_rx) = watch::channel(0usize);
    let mut wait_ticks = tick_rx.clone();
    let mut source = ScheduleSource::new(rx, node.clone(), cancel.clone())
        .with_tick_every(Duration::from_millis(10))
        .with_idle_tick_signal(tick_tx);

    let cancel_clone = cancel.clone();
    let canceller = nuclei::spawn(async move {
        wait_ticks.wait_for(|&ticks| ticks >= 3).await.unwrap();
        cancel_clone.cancel();
    });

    let result = nuclei::time::timeout(STALL_CEILING, source.next_fire())
        .await
        .expect("next_fire did not return after cancel");
    let _ = canceller.await;

    assert!(
        result.is_none(),
        "idle source should only return None after cancel, got Some(intent)",
    );
    assert!(
        *tick_rx.borrow() >= 3,
        "next_fire returned before observing 3 idle ticks (ticks={})",
        *tick_rx.borrow()
    );
}

/// A home whose operator configured one plain interval schedule Trigger per
/// id in `triggers` (no session template, no Goal), with the engine and the
/// production materializer over a snapshot that runs them in parallel.
async fn plain_schedule_home(
    name: &str,
    triggers: &[&str],
) -> (
    gents_store::test_support::TestStore,
    Arc<ResolvedAgent>,
    watch::Receiver<Arc<ActiveRuntimeSnapshot>>,
    TriggerEngine,
) {
    let (db, _user, client, behavior) = signed_materializer_agent(name).await;
    let node = db.node.clone();
    let owner = behavior.node_did().to_owned();
    let agent_did = behavior.agent_did.clone();
    let config: gents_documents::NodeExportConfig = serde_json::from_value(serde_json::json!({
        "node": {"node_did": owner},
        "default_agent_selection": {"node_did": owner, "default_agent_did": agent_did},
        "tasks": [{"node_did": owner, "task_id": "t1", "agent_did": agent_did, "prompt_template": "occurrence"}],
        "schedules": [{"node_did": owner, "schedule_id": "source", "cadence": interval_cadence_json()}],
        "triggers": triggers.iter().map(|trigger| serde_json::json!({
            "node_did": owner, "trigger_id": trigger, "task_id": "t1",
            "source": {"kind": "schedule", "schedule_id": "source"}, "concurrency": "parallel",
        })).collect::<Vec<_>>(),
    }))
    .unwrap();
    apply_user_config(&client, &config, triggers[0]).await;
    let (trigger_docs, schedule_doc) = client
        .transact_readonly("test.schedule_docs", |txn| {
            let owner = &owner;
            Box::pin(async move {
                use gents_documents::read_desired_state_record_in_txn as record;
                use gents_store::collection::Collection;
                let mut trigger_docs = Vec::new();
                for trigger in triggers {
                    let trigger = record(txn, Collection::Trigger, owner, trigger)
                        .await?
                        .expect("configured trigger");
                    trigger_docs.push(trigger.0);
                }
                let schedule = record(txn, Collection::Schedule, owner, "source")
                    .await?
                    .expect("configured schedule");
                Ok::<_, anyhow::Error>((trigger_docs, schedule.0))
            })
        })
        .await
        .unwrap();
    let mut task = resolved_task("occurrence");
    task.agent_did = agent_did;
    let mut schedules = RapidHashMap::default();
    for (trigger, trigger_doc) in triggers.iter().zip(trigger_docs) {
        let mut schedule =
            resolved_schedule_with_concurrency("source", task.clone(), ConcurrencyMode::Parallel);
        schedule.trigger_doc_id = trigger_doc;
        schedule.schedule_doc_id = schedule_doc.clone();
        schedules.insert((*trigger).to_owned(), schedule);
    }
    let (_, rx) = watch::channel(snapshot_with_agent_and_schedules(
        behavior.clone(),
        schedules,
    ));
    let materializer = Arc::new(ProductionMaterializer::new(node, rx.clone()));
    let engine = TriggerEngine::new(rx.clone(), materializer);
    (db, behavior, rx, engine)
}

async fn trigger_request_ids(
    node: &Arc<defra_node::Node>,
    behavior: &ResolvedAgent,
    trigger: &str,
) -> Vec<String> {
    let response = agent_access(node, behavior)
        .execute(&format!(
            r#"{{ AgentRequest(filter: {{ caused_by_trigger_id: {{ _eq: "{}" }} }}) {{ request_id }} }}"#,
            escape_graphql_string(trigger),
        ))
        .await
        .unwrap();
    response["data"]["AgentRequest"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["request_id"].as_str().unwrap().to_owned())
        .collect()
}

/// An occurrence whose dispatch committed its request but whose cursor was not
/// advanced (the commit's receipt is lost, so the fire reports an error and
/// writes no new `next_run_at`, as when the cursor write fails, lags or dies
/// with the process) is offered again by the next tick, and that dispatch
/// answers with the occurrence's one request.
#[nuclei::test]
async fn an_occurrence_offered_again_before_its_cursor_advances_keeps_one_request() {
    let (db, behavior, rx, engine) =
        plain_schedule_home("schedule-occurrence-offered-again", &["every-minute"]).await;
    let node = db.node.clone();
    let cancel = CancellationToken::new();
    let mut source = ScheduleSource::new(rx, node.clone(), cancel.clone())
        .with_tick_every(Duration::from_millis(1));

    let first = source
        .next_fire()
        .await
        .expect("the seeded occurrence is due");
    let occurrence = first.durable_fire_key.clone();
    let (first_result, receipt_lost) =
        gents_store::config_client::ConfigApplyTxn::with_post_commit_receipt_loss_for_operation(
            Some("lifecycle.materialize_pending"),
            engine.dispatch(first),
        )
        .await;
    assert!(
        receipt_lost,
        "the request's commit receipt was lost: {first_result:?}"
    );
    assert!(
        matches!(first_result, FireResult::Errored { .. }),
        "a lost receipt reports the fire as failed, so its cursor stays: {first_result:?}"
    );
    let committed = trigger_request_ids(&node, &behavior, "every-minute").await;
    assert_eq!(
        committed.len(),
        1,
        "the first dispatch committed its request"
    );

    let again = source
        .next_fire()
        .await
        .expect("the unadvanced occurrence is due");
    assert_eq!(
        again.durable_fire_key, occurrence,
        "the next tick offers the same occurrence"
    );
    let second = engine.dispatch(again).await;
    let requests = trigger_request_ids(&node, &behavior, "every-minute").await;
    assert_eq!(
        requests, committed,
        "one occurrence holds one request; the second dispatch answered {second:?}"
    );
    assert!(
        matches!(&second, FireResult::Duplicate { request_id } if *request_id == committed[0]),
        "{second:?}"
    );
    cancel.cancel();
}

#[nuclei::test]
async fn schedule_occurrence_dispatches_follow_the_lean_occurrence_model() {
    use gents_lean_vocab::families::schedule_occurrence_dispatches as family;
    use gents_protocol::trigger_delivery::{schedule_occurrence_key, FireIdentity};
    let cases = family::cases();
    let triggers = (0..cases.len())
        .map(|index| format!("occurrence-case-{index}"))
        .collect::<Vec<_>>();
    let trigger_refs = triggers.iter().map(String::as_str).collect::<Vec<_>>();
    let (db, behavior, _rx, engine) =
        plain_schedule_home("schedule-occurrence-model", &trigger_refs).await;
    let node = db.node.clone();
    let owner = behavior.node_did().to_owned();
    let mut task = resolved_task("occurrence");
    task.agent_did = behavior.agent_did.clone();
    for (case, trigger) in cases.into_iter().zip(&triggers) {
        let mut replayed = Vec::new();
        let mut answers = Vec::new();
        let mut published: Vec<String> = Vec::new();
        for occurrence in &case.input.dispatches {
            let key = schedule_occurrence_key(trigger, occurrence);
            let result = engine
                .dispatch(FireIntent {
                    trigger_id: Some(trigger.clone()),
                    trigger_kind: TriggerKind::Schedule,
                    task: task.clone(),
                    concurrency: ConcurrencyMode::Parallel,
                    event_vars: serde_json::json!({}),
                    doc_vars: None,
                    correlation: None,
                    group_vars: None,
                    trigger_context: None,
                    args_vars: None,
                    durable_fire_key: key.clone(),
                    pre_materialized_request_id: None,
                    event_source_generation: None,
                    manual_command_run: None,
                    on_result: Box::new(|_| {}),
                })
                .await;
            let (request_id, replay) = match result {
                FireResult::Fired { request_id } => (request_id, false),
                FireResult::Duplicate { request_id } => (request_id, true),
                other => panic!("{trigger} dispatch of {occurrence}: {other:?}"),
            };
            assert_eq!(
                request_id,
                FireIdentity::schedule(&owner, trigger, &key).request_id(),
                "the request takes the occurrence's identity"
            );
            if !replay {
                published.push(request_id.clone());
            }
            replayed.push(replay);
            answers.push(
                u64::try_from(published.iter().position(|id| *id == request_id).unwrap()).unwrap(),
            );
        }
        let identities = case
            .input
            .dispatches
            .iter()
            .map(|occurrence| {
                let identity = FireIdentity::schedule(
                    "node",
                    "trigger",
                    &schedule_occurrence_key("trigger", occurrence),
                );
                family::OccurrenceIdentity {
                    request_id: identity.request_id(),
                    session_id: identity.session_id(),
                    retry_key: identity.fire_key(),
                }
            })
            .collect();
        let requests =
            u64::try_from(trigger_request_ids(&node, &behavior, trigger).await.len()).unwrap();
        case.check(family::DispatchOutput {
            requests,
            replayed,
            answers,
            identities,
        });
    }
}

#[test]
fn schedule_failure_backoff_doubles_and_is_capped() {
    use crate::triggers::engine::schedule_source::schedule_failure_backoff;

    let base = Duration::from_secs(2);
    let max = Duration::from_secs(60);
    assert_eq!(
        schedule_failure_backoff(1, base, max),
        Duration::from_secs(2)
    );
    assert_eq!(
        schedule_failure_backoff(2, base, max),
        Duration::from_secs(4)
    );
    assert_eq!(
        schedule_failure_backoff(3, base, max),
        Duration::from_secs(8)
    );
    assert_eq!(
        schedule_failure_backoff(4, base, max),
        Duration::from_secs(16)
    );
    assert_eq!(
        schedule_failure_backoff(5, base, max),
        Duration::from_secs(32)
    );
    assert_eq!(
        schedule_failure_backoff(6, base, max),
        Duration::from_secs(60)
    );
    assert_eq!(
        schedule_failure_backoff(99, base, max),
        Duration::from_secs(60)
    );
}

#[nuclei::test]
async fn schedule_source_backs_off_after_errored_rejected_and_budget_exhausted() {
    let behavior = schedule_test_behavior();
    let node_db = gents_store::test_support::TestStore::start_as(
        "schedule-source-backs-off-on-failure",
        behavior.node_did(),
        gents_observe::lifecycle_hooks::composition(),
    )
    .await;
    let node = node_db.node.clone();
    let owner_did = behavior.node_did().to_string();

    for (index, (trigger_id, result, expected_status)) in [
        (
            "sched-err",
            FireResult::Errored {
                error: "transient failure".into(),
            },
            "error",
        ),
        (
            "sched-rej",
            FireResult::Rejected {
                error: "rejected fire".into(),
            },
            "error",
        ),
        (
            "sched-budget",
            FireResult::BudgetExhausted {
                reason: "hourly budget exhausted".into(),
            },
            gents_documents::BUDGET_EXHAUSTED_STATUS,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let past = (Utc::now() - ChronoDuration::seconds(1)).to_rfc3339();
        let trigger_doc_id = create_schedule_with_next_run_at(
            &node,
            &owner_did,
            ScheduleFixture {
                trigger_id,
                schedule_id: trigger_id,
                task_id: &format!("task-backoff-{index}"),
                cadence: interval_cadence_json(),
                next_run_at: Some(&past),
                concurrency: "serial",
            },
        )
        .await;
        let task = ResolvedTask {
            emit_outcome: false,
            task_id: format!("task-backoff-{index}"),
            name: None,
            agent_did: behavior.agent_did.clone(),
            prompt_template: "backoff".to_string(),
            goal_objective_template: None,
            goal_token_budget: None,
            goal_max_infrastructure_retries: None,
            output_schema_ref: None,
            hooks: Vec::new(),
            command: None,
        };
        let schedule = ResolvedSchedule {
            session_id_template: None,
            create_session: false,
            max_fires_per_hour: gents_documents::DEFAULT_MAX_FIRES_PER_HOUR,
            trigger_doc_id,
            schedule_doc_id: schedule_doc_id(&node, &owner_did, trigger_id).await,
            schedule_id: trigger_id.to_string(),
            task,
            cadence: ScheduleCadence::Interval { interval_secs: 60 },
            concurrency: ConcurrencyMode::Serial,
        };
        let snapshot = snapshot_with_agent_and_schedules(
            behavior.clone(),
            RapidHashMap::from_iter([(trigger_id.to_string(), schedule)]),
        );
        let (_tx, rx) = watch::channel(snapshot);
        let cancel = CancellationToken::new();
        let (tick_tx, tick_rx) = watch::channel(0usize);
        let mut wait_ticks = tick_rx.clone();
        let mut source = ScheduleSource::new(rx, node.clone(), cancel.clone())
            .with_tick_every(Duration::from_millis(15))
            .with_failure_backoff(Duration::from_secs(60), Duration::from_secs(60))
            .with_idle_tick_signal(tick_tx);

        let intent = nuclei::time::timeout(STALL_CEILING, source.next_fire())
            .await
            .expect("due schedule should fire initially")
            .expect("schedule source active");
        (intent.on_result)(result);
        let persisted =
            wait_for_trigger_status(node.as_ref(), &owner_did, trigger_id, expected_status).await;
        assert_eq!(persisted["last_status"].as_str(), Some(expected_status));

        let cancel_clone = cancel.clone();
        let canceller = nuclei::spawn(async move {
            wait_ticks.wait_for(|&ticks| ticks >= 3).await.unwrap();
            cancel_clone.cancel();
        });
        let next = nuclei::time::timeout(STALL_CEILING, source.next_fire())
            .await
            .expect("backed-off schedule should settle on cancel");
        let _ = canceller.await;
        assert!(
            next.is_none(),
            "backed-off trigger {trigger_id} must not spin-fire before its backoff deadline"
        );
        assert!(
            *tick_rx.borrow() >= 3,
            "expected idle ticks during backoff window for {trigger_id}"
        );
    }
    node.shutdown().await.expect("node shutdown");
}

#[test]
fn schedule_cursor_poll_action_matches_lean_model() {
    use crate::triggers::engine::schedule_source::cursor_poll_action;

    gents_lean_vocab::families::triggers_schedule_occurrence_cursor_poll_action::replay(|input| {
        cursor_poll_action(input.has_pending_advance)
    });
}

#[test]
fn schedule_batch_wake_action_matches_lean_model() {
    use crate::triggers::engine::schedule_source::batch_wake_action;

    gents_lean_vocab::families::triggers_schedule_occurrence_batch_wake_action::replay(|input| {
        batch_wake_action(
            input.has_pending_advance,
            input.matches_cached,
            input.matches_pending_occurrence,
        )
    });
}

#[nuclei::test]
async fn once_schedule_fires_once_at_or_after_at_and_never_rearms() {
    let behavior = schedule_test_behavior();
    let node_db = gents_store::test_support::TestStore::start_as(
        "once-schedule-fires-once",
        behavior.node_did(),
        gents_observe::lifecycle_hooks::composition(),
    )
    .await;
    let node = node_db.node.clone();
    let owner_did = behavior.node_did().to_string();

    let due_at = (Utc::now() - ChronoDuration::seconds(5))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let trigger_doc_id = create_schedule_with_next_run_at(
        &node,
        &owner_did,
        ScheduleFixture {
            trigger_id: "once-1",
            schedule_id: "once-1",
            task_id: "once-task",
            cadence: serde_json::json!({ "kind": "once", "at": due_at }),
            next_run_at: None,
            concurrency: "serial",
        },
    )
    .await;
    let task = ResolvedTask {
        emit_outcome: false,
        task_id: "once-task".to_string(),
        name: None,
        agent_did: behavior.agent_did.clone(),
        prompt_template: "run once".to_string(),
        goal_objective_template: None,
        goal_token_budget: None,
        goal_max_infrastructure_retries: None,
        output_schema_ref: None,
        hooks: Vec::new(),
        command: None,
    };
    let schedule = ResolvedSchedule {
        session_id_template: None,
        create_session: false,
        max_fires_per_hour: gents_documents::DEFAULT_MAX_FIRES_PER_HOUR,
        trigger_doc_id,
        schedule_doc_id: schedule_doc_id(&node, &owner_did, "once-1").await,
        schedule_id: "once-1".to_string(),
        task,
        cadence: ScheduleCadence::Once { at: due_at.clone() },
        concurrency: ConcurrencyMode::Serial,
    };
    let snapshot = snapshot_with_agent_and_schedules(
        behavior,
        RapidHashMap::from_iter([("once-1".to_string(), schedule)]),
    );
    let (_tx, rx) = watch::channel(snapshot);
    let cancel = CancellationToken::new();
    let (tick_tx, tick_rx) = watch::channel(0usize);
    let mut wait_ticks = tick_rx.clone();
    let mut source = ScheduleSource::new(rx, node.clone(), cancel.clone())
        .with_tick_every(Duration::from_millis(15))
        .with_failure_backoff(Duration::from_millis(10), Duration::from_millis(20))
        .with_idle_tick_signal(tick_tx);

    let first_intent = nuclei::time::timeout(STALL_CEILING, source.next_fire())
        .await
        .expect("due once schedule should fire")
        .expect("schedule source active");
    assert_eq!(first_intent.trigger_id.as_deref(), Some("once-1"));
    (first_intent.on_result)(FireResult::Skipped {
        reason: "serial overlap".to_string(),
    });
    let skipped = wait_for_trigger_status(node.as_ref(), &owner_did, "once-1", "skipped").await;
    assert_ne!(
        skipped["enabled"].as_bool(),
        Some(false),
        "a skipped once schedule must remain enabled to retry"
    );

    let intent = nuclei::time::timeout(STALL_CEILING, source.next_fire())
        .await
        .expect("skipped once schedule should retry")
        .expect("schedule source active");
    assert_eq!(intent.trigger_id.as_deref(), Some("once-1"));
    (intent.on_result)(FireResult::Fired {
        request_id: "req-once-1".to_string(),
    });

    let persisted = wait_for_trigger_status(node.as_ref(), &owner_did, "once-1", "fired").await;
    assert_eq!(persisted["enabled"].as_bool(), Some(false));
    assert!(
        persisted["next_run_at"].is_null(),
        "completed once trigger must clear next_run_at: {persisted}"
    );
    assert_eq!(persisted["fire_count"].as_i64(), Some(1));

    let cancel_clone = cancel.clone();
    let canceller = nuclei::spawn(async move {
        let _ = wait_ticks.wait_for(|&ticks| ticks >= 3).await;
        cancel_clone.cancel();
    });
    let next = nuclei::time::timeout(STALL_CEILING, source.next_fire())
        .await
        .expect("disarmed once schedule should settle on cancel");
    canceller.abort();
    assert!(
        next.is_none(),
        "once schedule must never fire a second time"
    );
    assert!(*tick_rx.borrow() >= 3);

    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn once_schedule_updates_cursor_when_at_is_edited_before_firing() {
    let behavior = schedule_test_behavior();
    let node_db = gents_store::test_support::TestStore::start_as(
        "once-schedule-edit-at",
        behavior.node_did(),
        gents_observe::lifecycle_hooks::composition(),
    )
    .await;
    let node = node_db.node.clone();
    let owner_did = behavior.node_did().to_string();

    let far_future =
        (Utc::now() + ChronoDuration::hours(24)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let due_now = (Utc::now() - ChronoDuration::seconds(5))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let trigger_doc_id = create_schedule_with_next_run_at(
        &node,
        &owner_did,
        ScheduleFixture {
            trigger_id: "once-edit",
            schedule_id: "once-edit",
            task_id: "once-edit-task",
            cadence: serde_json::json!({ "kind": "once", "at": due_now }),
            next_run_at: Some(&far_future),
            concurrency: "serial",
        },
    )
    .await;
    let task = ResolvedTask {
        emit_outcome: false,
        task_id: "once-edit-task".to_string(),
        name: None,
        agent_did: behavior.agent_did.clone(),
        prompt_template: "edited once".to_string(),
        goal_objective_template: None,
        goal_token_budget: None,
        goal_max_infrastructure_retries: None,
        output_schema_ref: None,
        hooks: Vec::new(),
        command: None,
    };
    let schedule = ResolvedSchedule {
        session_id_template: None,
        create_session: false,
        max_fires_per_hour: gents_documents::DEFAULT_MAX_FIRES_PER_HOUR,
        trigger_doc_id,
        schedule_doc_id: schedule_doc_id(&node, &owner_did, "once-edit").await,
        schedule_id: "once-edit".to_string(),
        task,
        cadence: ScheduleCadence::Once { at: due_now },
        concurrency: ConcurrencyMode::Serial,
    };
    let snapshot = snapshot_with_agent_and_schedules(
        behavior,
        RapidHashMap::from_iter([("once-edit".to_string(), schedule)]),
    );
    let (_tx, rx) = watch::channel(snapshot);
    let cancel = CancellationToken::new();
    let mut source = ScheduleSource::new(rx, node.clone(), cancel.clone())
        .with_tick_every(Duration::from_millis(15));

    let intent = nuclei::time::timeout(STALL_CEILING, source.next_fire())
        .await
        .expect("edited once schedule should update its cursor and fire")
        .expect("schedule source active");
    assert_eq!(intent.trigger_id.as_deref(), Some("once-edit"));
    (intent.on_result)(FireResult::Fired {
        request_id: "req-once-edit".to_string(),
    });
    let persisted = wait_for_trigger_status(node.as_ref(), &owner_did, "once-edit", "fired").await;
    assert_eq!(persisted["enabled"].as_bool(), Some(false));
    assert_eq!(persisted["fire_count"].as_i64(), Some(1));

    node.shutdown().await.expect("node shutdown");
}
