use super::*;

const RESCAN: Duration = Duration::from_millis(50);

struct Delivery {
    db: gents_store::test_support::TestStore,
    node: Arc<defra_node::Node>,
    snapshot_tx: watch::Sender<Arc<ActiveRuntimeSnapshot>>,
    source: EventSource,
    engine: TriggerEngine,
    doc_id: String,
}

fn ping_trigger(emit_outcome: bool) -> ResolvedEventTrigger {
    let task = ResolvedTask {
        emit_outcome,
        task_id: "ping-task".to_string(),
        agent_did: fixture_agent_did(FIXTURE_AGENT_NONCE),
        ..resolved_task("Handle the ping: {{ doc.message }}")
    };
    ResolvedEventTrigger {
        concurrency: ConcurrencyMode::Parallel,
        ..resolved_event_trigger("ping-trigger", "OutcomePing", task)
    }
}

async fn ping_snapshot(
    node: &Arc<defra_node::Node>,
    generation: u64,
    emit_outcome: bool,
) -> Arc<ActiveRuntimeSnapshot> {
    let node_did = node
        .node_identity_did()
        .expect("test node runtime identity")
        .to_owned();
    let mut agent = event_test_behavior().as_ref().clone();
    agent.agent_identity = fixture_agent(FIXTURE_AGENT_NONCE);
    agent.agent_did = agent.agent_identity.did().to_owned();
    let runtime_node = Arc::new(gents_store::identity::RuntimeNode {
        node_did: node_did.clone(),
        identity: Arc::new(gents_store::test_support::held_runtime_identity(&node_did)),
        default_agent_did: agent.agent_did.clone(),
        display_name: None,
        enabled: true,
    });
    agent.node = runtime_node.clone();
    let mut trigger = ping_trigger(emit_outcome);
    hydrate_event_config_ids(node, &mut trigger).await;
    let resolved = ResolvedRuntimeSnapshot::from_parts_with_admission_configs(
        agent.agent_did.clone(),
        vec![with_default_tools(Arc::new(agent))],
        RapidHashMap::new(),
        RapidHashMap::new(),
        RapidHashMap::new(),
    )
    .with_node(runtime_node)
    .with_local_did(node_did)
    .with_automation(gents_documents::automation::ResolvedAutomation {
        event_triggers: RapidHashMap::from_iter([("ping-trigger".to_string(), trigger)]),
        ..Default::default()
    });
    Arc::new(resolved.activate(generation, RapidHashMap::new()))
}

async fn ping_node(schema: &str, emit_outcome: bool) -> gents_store::test_support::TestStore {
    let db = crate::triggers::callback::test_node_builder("ping-node").await;
    let node = db.node.clone();
    let owner = db.node_identity.did();
    crate::triggers::callback::seed_test_agent(&node, owner).await;
    node.add_collection(&gents_protocol::schemas::HomePolicyIds::node_store().render(schema))
        .await
        .unwrap();
    crate::triggers::callback::seed_test_configuration(
        &node,
        owner,
        vec![
            (
                gents_store::collection::Collection::Task,
                serde_json::json!({"task_id":"ping-task",
            "agent_did":fixture_agent_did(FIXTURE_AGENT_NONCE),
            "prompt_template":"Handle the ping: {{ doc.message }}", "emit_outcome":emit_outcome}),
            ),
            (
                gents_store::collection::Collection::EventSource,
                serde_json::json!({"event_source_id":"ping-trigger",
            "source_collection":"OutcomePing", "event_kind":"created"}),
            ),
            (
                gents_store::collection::Collection::Trigger,
                serde_json::json!({"trigger_id":"ping-trigger", "task_id":"ping-task",
            "concurrency":"parallel", "source":{"kind":"event","event_source_id":"ping-trigger"}}),
            ),
        ],
    )
    .await;
    db
}

#[nuclei::test]
async fn seeded_arrival_delivery_does_not_wait_for_the_mutation_gate() {
    let db = ping_node(
        "type OutcomePing { message: String handoff_id: String }",
        false,
    )
    .await;
    let node = db.node.clone();
    let snapshot = ping_snapshot(&node, 1, false).await;
    let (_tx, rx) = watch::channel(snapshot.clone());
    let mut source = EventSource::new(rx, node.clone(), CancellationToken::new());
    source.reconcile_subscriptions(&snapshot).await;
    let response = gents_store::config_client::ConfigAccess::local(node.clone())
        .write(
            "test.cursor_gate_source",
            r#"mutation { create_OutcomePing(input: {message: "ready"}) {_docID} }"#,
        )
        .await
        .unwrap();
    let doc_id = gents_store::graphql::created_doc_id(&response, "OutcomePing").unwrap();
    let held = gents_store::config_client::ConfigApplyTxn::begin_local(&node, None)
        .await
        .unwrap();
    let intent = nuclei::time::timeout(STALL_CEILING, source.next_fire())
        .await
        .expect("seeded arrival reads must not wait for the mutation gate")
        .expect("source remains open");
    held.discard().await.unwrap();
    assert_eq!(
        intent.event_vars["source_doc_id"].as_str(),
        Some(doc_id.as_str())
    );
    assert_eq!(intent.trigger_id.as_deref(), Some("ping-trigger"));
}

async fn first_delivery(emit_outcome: bool) -> (Delivery, FireIntent) {
    first_delivery_on(
        "type OutcomePing { message: String handoff_id: String }",
        emit_outcome,
    )
    .await
}

async fn first_delivery_on(schema: &str, emit_outcome: bool) -> (Delivery, FireIntent) {
    let db = ping_node(schema, emit_outcome).await;
    let node = db.node.clone();
    let snapshot = ping_snapshot(&node, 1, emit_outcome).await;
    let (snapshot_tx, rx) = watch::channel(snapshot.clone());
    let (mut source, mut listen_rx) =
        super::event_source_with_listen_signal(rx.clone(), node.clone(), CancellationToken::new());
    source = source.with_rescan_interval(RESCAN);
    source.reconcile_subscriptions(snapshot.as_ref()).await;
    let writer = node.clone();
    let created = nuclei::spawn(async move {
        listen_rx.wait_for(|&n| n >= 1).await.unwrap();
        let response = gents_store::config_client::ConfigAccess::local(writer)
            .write(
                "test.outcome_ping",
                r#"mutation { create_OutcomePing(input: {message: "train-echo-11"}) { _docID } }"#,
            )
            .await
            .unwrap();
        gents_store::graphql::created_doc_id(&response, "OutcomePing").unwrap()
    });
    let intent = nuclei::time::timeout(STALL_CEILING, source.next_fire())
        .await
        .expect("the seeded document was never delivered")
        .expect("source closed");
    let doc_id = created.await;
    assert_eq!(
        intent.event_vars["source_doc_id"].as_str(),
        Some(doc_id.as_str())
    );
    let engine = TriggerEngine::new(rx, SpyMaterializer::new());
    (
        Delivery {
            db,
            node,
            snapshot_tx,
            source,
            engine,
            doc_id,
        },
        intent,
    )
}

impl Delivery {
    async fn cursor(&self) -> String {
        let owner = self.db.node_identity.did().to_owned();
        fixture_agent_access(&self.node, FIXTURE_AGENT_NONCE)
            .transact_write("test.unacknowledged_cursor", |txn| {
                let owner = &owner;
                Box::pin(async move {
                    Ok::<_, anyhow::Error>(
                        gents_documents::event_consumer::load_or_seed_for_source(
                            txn,
                            owner,
                            &gents_protocol::event_delivery::EventConsumer::Trigger {
                                trigger_id: "ping-trigger".into(),
                            },
                            "OutcomePing",
                        )
                        .await?
                        .cursor
                        .after,
                    )
                })
            })
            .await
            .unwrap()
    }

    async fn pending_documents(&self) -> Vec<String> {
        let after = self.cursor().await;
        let page = self
            .node
            .execute(&format!(
                "{{ _documentArrivals(collection: \"OutcomePing\", after: \"{}\", limit: 128) {{ entries {{ docID }} }} }}",
                escape_graphql_string(&after),
            ))
            .await;
        page.data.unwrap()["_documentArrivals"]["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["docID"].as_str().unwrap().to_owned())
            .collect()
    }

    async fn drain(
        &mut self,
        window: Duration,
        answer: impl Fn(&FireIntent) -> Option<FireResult>,
    ) -> usize {
        let deadline = nuclei::time::Instant::now() + window;
        let mut emitted = 0;
        while let Ok(Some(intent)) =
            nuclei::time::timeout_at(deadline, self.source.next_fire()).await
        {
            emitted += 1;
            match answer(&intent) {
                Some(result) => (intent.on_result)(result),
                None => {
                    self.engine.dispatch(intent).await;
                }
            }
        }
        emitted
    }

    async fn trigger_status(&self, status: &str) -> serde_json::Value {
        super::wait_for_trigger_status(
            self.node.as_ref(),
            self.db.node_identity.did(),
            "ping-trigger",
            status,
        )
        .await
    }

    async fn trigger_error(&self) -> serde_json::Value {
        self.trigger_status("error").await
    }
}

#[nuclei::test]
async fn refused_fire_fails_once_visibly_and_is_delivered_once_after_reconfiguration() {
    let (mut delivery, intent) = first_delivery(true).await;
    let before = delivery.cursor().await;
    match delivery.engine.dispatch(intent).await {
        FireResult::Rejected { error } => assert!(
            error.contains("emit_outcome requires a source handoff_id"),
            "{error}"
        ),
        other => panic!("expected the fire to be refused, got {other:?}"),
    }
    let repeats = delivery.drain(Duration::from_secs(2), |_| None).await;
    assert_eq!(
        repeats, 0,
        "the refused arrival was re-driven {repeats} times"
    );

    let trigger = delivery.trigger_error().await;
    assert!(
        trigger["last_error"]
            .as_str()
            .is_some_and(|error| error.contains("handoff_id")),
        "{trigger}"
    );
    assert_eq!(trigger["fire_count"].as_i64().unwrap_or(0), 0);
    assert_eq!(delivery.cursor().await, before);
    assert_eq!(
        delivery.pending_documents().await,
        vec![delivery.doc_id.clone()]
    );

    // The repair is a committed Task change; admission revalidates against it.
    crate::triggers::callback::seed_test_configuration(
        &delivery.node,
        delivery.db.node_identity.did(),
        vec![(
            gents_store::collection::Collection::Task,
            serde_json::json!({"task_id":"ping-task",
                "agent_did":fixture_agent_did(FIXTURE_AGENT_NONCE),
                "prompt_template":"Handle the ping: {{ doc.message }}", "emit_outcome":false}),
        )],
    )
    .await;
    delivery
        .snapshot_tx
        .send(ping_snapshot(&delivery.node, 2, false).await)
        .unwrap();
    let node = delivery.node.clone();
    let intent = nuclei::time::timeout(STALL_CEILING, delivery.source.next_fire())
        .await
        .expect("the pending arrival was not retried after the configuration changed")
        .expect("source closed");
    assert_eq!(
        intent.event_vars["source_doc_id"].as_str(),
        Some(delivery.doc_id.as_str())
    );
    let result = admit_selected_event(&node, &intent, delivery.db.node_identity.did()).await;
    (intent.on_result)(result);
    let repeats = delivery.drain(Duration::from_secs(1), |_| None).await;
    assert_eq!(repeats, 0, "an admitted arrival fired again");
    assert_ne!(delivery.cursor().await, before);
    assert!(delivery.pending_documents().await.is_empty());
    let receipts = node
        .execute("{ TriggerFire { fire_key } }")
        .await
        .data
        .unwrap();
    assert_eq!(receipts["TriggerFire"].as_array().unwrap().len(), 1);
}

#[nuclei::test]
async fn transient_fire_failure_retries_on_a_bounded_backoff() {
    let (mut delivery, intent) = first_delivery(false).await;
    let before = delivery.cursor().await;
    let transient = || FireResult::Errored {
        error: "injected transient admission failure".into(),
    };
    (intent.on_result)(transient());
    let retries = delivery
        .drain(Duration::from_secs(2), |_| Some(transient()))
        .await;
    assert!((2..=6).contains(&retries), "retried {retries} times");
    delivery.trigger_error().await;
    assert_eq!(delivery.cursor().await, before);
    assert_eq!(
        delivery.pending_documents().await,
        vec![delivery.doc_id.clone()]
    );
}

#[nuclei::test]
async fn an_unacknowledged_fire_records_its_reason_on_the_trigger() {
    let (mut delivery, intent) = first_delivery(false).await;
    let before = delivery.cursor().await;
    drop(intent);
    let trigger = delivery
        .trigger_status(crate::triggers::engine::UNACKNOWLEDGED_STATUS)
        .await;
    assert!(
        trigger["last_error"]
            .as_str()
            .is_some_and(|error| error.contains("acknowledgment channel closed")),
        "{trigger}"
    );
    assert_eq!(trigger["fire_count"].as_i64().unwrap_or(0), 0);
    assert_eq!(
        trigger["last_fired_source_doc_id"].as_str(),
        Some(delivery.doc_id.as_str()),
        "{trigger}"
    );
    let deadline = nuclei::time::Instant::now() + Duration::from_secs(2);
    let mut redrives = 0;
    while let Ok(Some(retried)) =
        nuclei::time::timeout_at(deadline, delivery.source.next_fire()).await
    {
        redrives += 1;
        drop(retried);
    }
    assert!(
        (1..=8).contains(&redrives),
        "the unacknowledged arrival was re-driven {redrives} times"
    );
    assert_eq!(delivery.cursor().await, before);
    assert_eq!(
        delivery.pending_documents().await,
        vec![delivery.doc_id.clone()]
    );
}

#[nuclei::test]
async fn a_driver_that_dies_mid_dispatch_records_the_fire_as_unacknowledged() {
    let (delivery, intent) = first_delivery(false).await;
    let engine = TriggerEngine::new(
        delivery.snapshot_tx.subscribe(),
        SpyMaterializer::panicking(),
    );
    let previous_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let driver = nuclei::spawn(async move {
        engine.dispatch(intent).await;
    });
    let joined = driver.join().await;
    std::panic::set_hook(previous_hook);
    joined.expect_err("the materializer must have killed the driver");
    let trigger = delivery
        .trigger_status(crate::triggers::engine::UNACKNOWLEDGED_STATUS)
        .await;
    assert_eq!(
        trigger["last_fired_source_doc_id"].as_str(),
        Some(delivery.doc_id.as_str()),
        "{trigger}"
    );
}

#[nuclei::test]
async fn an_acknowledged_fire_records_no_unacknowledged_status() {
    let (delivery, intent) = first_delivery(false).await;
    (intent.on_result)(FireResult::Errored {
        error: "acknowledged transient failure".into(),
    });
    let trigger = delivery.trigger_status("error").await;
    delivery.source.unacknowledged_cleanup().idle().await;
    let settled = observed_trigger(
        delivery.node.as_ref(),
        delivery.db.node_identity.did(),
        "ping-trigger",
    )
    .await;
    assert_ne!(
        settled["last_status"].as_str(),
        Some(crate::triggers::engine::UNACKNOWLEDGED_STATUS),
        "{settled}"
    );
    assert!(
        trigger["last_error"]
            .as_str()
            .is_some_and(|error| error.contains("acknowledged transient failure")),
        "{trigger}"
    );
}

#[nuclei::test]
async fn refused_fire_is_retried_once_when_its_source_document_is_repaired() {
    repaired_document_is_delivered_once(false).await;
}

#[nuclei::test]
async fn refused_fire_repair_is_found_without_its_notification() {
    repaired_document_is_delivered_once(true).await;
}

async fn repaired_document_is_delivered_once(drop_notification: bool) {
    let (mut delivery, intent) = first_delivery_on(
        "type OutcomePing { message: String handoff_id: String }",
        true,
    )
    .await;
    assert!(matches!(
        delivery.engine.dispatch(intent).await,
        FireResult::Rejected { .. }
    ));
    assert_eq!(delivery.drain(Duration::from_secs(1), |_| None).await, 0);
    delivery.trigger_error().await;

    gents_store::config_client::ConfigAccess::local(delivery.node.clone())
        .write(
            "test.repair_outcome_ping",
            &format!(
                r#"mutation {{ update_OutcomePing(docID: "{}", input: {{handoff_id: "handoff-1"}}) {{ _docID }} }}"#,
                escape_graphql_string(&delivery.doc_id)
            ),
        )
        .await
        .unwrap();
    if drop_notification {
        delivery.source.drop_subscription();
    }
    let node = delivery.node.clone();
    let intent = nuclei::time::timeout(STALL_CEILING, delivery.source.next_fire())
        .await
        .expect("the repaired document was not retried")
        .expect("source closed");
    assert_eq!(intent.doc_vars.as_ref().unwrap()["handoff_id"], "handoff-1");
    let result = admit_selected_event(&node, &intent, delivery.db.node_identity.did()).await;
    (intent.on_result)(result);
    assert_eq!(delivery.drain(Duration::from_secs(1), |_| None).await, 0);
    assert!(delivery.pending_documents().await.is_empty());
}

#[nuclei::test]
async fn deleted_refused_document_releases_its_trigger() {
    let (mut delivery, intent) = first_delivery(true).await;
    assert!(matches!(
        delivery.engine.dispatch(intent).await,
        FireResult::Rejected { .. }
    ));
    assert_eq!(delivery.drain(Duration::from_secs(1), |_| None).await, 0);
    gents_store::config_client::ConfigAccess::local(delivery.node.clone())
        .write(
            "test.delete_outcome_ping",
            &format!(
                r#"mutation {{ delete_OutcomePing(docID: "{}") {{ _docID }} }}"#,
                escape_graphql_string(&delivery.doc_id)
            ),
        )
        .await
        .unwrap();
    delivery.source.drop_subscription();
    assert_eq!(delivery.drain(Duration::from_secs(2), |_| None).await, 0);
    assert!(delivery.pending_documents().await.is_empty());
}

#[nuclei::test]
async fn reconcile_subscriptions_reads_existing_acp_cursor_without_actor_error() {
    let db = ping_node(
        "type OutcomePing { message: String handoff_id: String }",
        false,
    )
    .await;
    let node = db.node.clone();
    let owner = db.node_identity.did();
    let snapshot = ping_snapshot(&node, 1, false).await;
    let agent_access = fixture_agent_access(&node, FIXTURE_AGENT_NONCE);

    let before = crate::triggers::engine::event_source::ensure_trigger_arrival_cursor(
        &agent_access,
        owner,
        "ping-trigger",
        "OutcomePing",
    )
    .await
    .expect("pre-seeded ACP cursor must be readable by authenticated agent");

    let (_tx, rx) = watch::channel(snapshot.clone());
    let mut source = EventSource::new(rx, node.clone(), CancellationToken::new());
    source.reconcile_subscriptions(&snapshot).await;

    let after = crate::triggers::engine::event_source::ensure_trigger_arrival_cursor(
        &agent_access,
        owner,
        "ping-trigger",
        "OutcomePing",
    )
    .await
    .expect("reconcile_subscriptions must keep existing ACP cursor readable");
    assert_eq!(after.cursor.after, before.cursor.after);
    assert_eq!(after.cursor.source_collection, "OutcomePing");

    let response = gents_store::config_client::ConfigAccess::local(node.clone())
        .write(
            "test.acp_cursor_reconcile",
            r#"mutation { create_OutcomePing(input: {message: "acp-ready"}) {_docID} }"#,
        )
        .await
        .unwrap();
    let doc_id = gents_store::graphql::created_doc_id(&response, "OutcomePing").unwrap();
    let intent = nuclei::time::timeout(STALL_CEILING, source.next_fire())
        .await
        .expect("next_fire timed out waiting for OutcomePing")
        .expect("next_fire returned None");
    assert_eq!(intent.trigger_id.as_deref(), Some("ping-trigger"));
    assert_eq!(
        intent.event_vars["source_doc_id"].as_str(),
        Some(doc_id.as_str())
    );

    node.shutdown().await.unwrap();
}
