use super::*;
use crate::test_support::doubles::{MockUpdateSubscriptionSource, SubscriptionObserver};
use events::{EventName, Message, Subscription};
use gents_store::test_support::{
    fixture_agent, fixture_agent_access, fixture_agent_did, FIXTURE_AGENT_NONCE,
};

fn resolved_event_trigger(
    trigger_id: &str,
    source_collection: &str,
    task: ResolvedTask,
) -> ResolvedEventTrigger {
    ResolvedEventTrigger {
        event_source_id: trigger_id.to_owned(),
        event_source_doc_id: "source-doc".into(),
        task_doc_id: "task-doc".into(),
        session_id_template: None,
        create_session: false,
        max_fires_per_hour: gents_documents::DEFAULT_MAX_FIRES_PER_HOUR,
        trigger_doc_id: format!("{trigger_id}-doc"),
        trigger_id: trigger_id.to_string(),
        task,
        source_collection: source_collection.to_string(),
        event_kind: "created".to_string(),
        filter: None,
        concurrency: ConcurrencyMode::Serial,
        fire_mode: gents_documents::automation::EventTriggerFireMode::PerDocument,
        correlation_field: None,
        expected_count: None,
        expected_count_field: None,
        group_timeout_secs: None,
        group_min_count: 1,
        workspace_authority: None,
    }
}

fn resolved_event_trigger_with_filter(
    trigger_id: &str,
    source_collection: &str,
    task: ResolvedTask,
    filter: &str,
) -> ResolvedEventTrigger {
    ResolvedEventTrigger {
        filter: Some(filter.to_string()),
        ..resolved_event_trigger(trigger_id, source_collection, task)
    }
}

async fn hydrate_event_config_ids(
    node: &Arc<defra_node::Node>,
    trigger: &mut ResolvedEventTrigger,
) {
    let response = fixture_agent_access(node, FIXTURE_AGENT_NONCE).execute(&format!(
        "{{Trigger(filter:{{trigger_id:{{_eq:\"{}\"}}}}){{_docID}} EventSource(filter:{{event_source_id:{{_eq:\"{}\"}}}}){{_docID}} Task(filter:{{task_id:{{_eq:\"{}\"}}}}){{_docID}}}}",
        escape_graphql_string(&trigger.trigger_id),
        escape_graphql_string(&trigger.event_source_id),
        escape_graphql_string(&trigger.task.task_id)
    )).await.unwrap();
    trigger.trigger_doc_id = response["data"]["Trigger"][0]["_docID"]
        .as_str()
        .unwrap()
        .into();
    trigger.event_source_doc_id = response["data"]["EventSource"][0]["_docID"]
        .as_str()
        .unwrap()
        .into();
    trigger.task_doc_id = response["data"]["Task"][0]["_docID"]
        .as_str()
        .unwrap()
        .into();
}

fn event_test_behavior() -> Arc<ResolvedAgent> {
    static BEHAVIOR: std::sync::OnceLock<Arc<ResolvedAgent>> = std::sync::OnceLock::new();
    BEHAVIOR
        .get_or_init(|| integration_test_agent("general"))
        .clone()
}

fn resolved_task(prompt_template: &str) -> ResolvedTask {
    ResolvedTask {
        agent_did: event_test_behavior().agent_did.clone(),
        ..super::resolved_task(prompt_template)
    }
}

fn snapshot_with_event_triggers(
    generation: u64,
    triggers: RapidHashMap<String, ResolvedEventTrigger>,
) -> Arc<ActiveRuntimeSnapshot> {
    let resolved = ResolvedRuntimeSnapshot::from_parts_with_admission_configs(
        event_test_behavior().agent_did.clone(),
        vec![with_default_tools(event_test_behavior())],
        RapidHashMap::new(),
        RapidHashMap::new(),
        RapidHashMap::new(),
    )
    .with_automation(gents_documents::automation::ResolvedAutomation {
        event_triggers: triggers,
        ..Default::default()
    })
    .with_node(stub_principal());
    Arc::new(resolved.activate(generation, RapidHashMap::new()))
}

fn configured_event_agent(node_did: &str) -> Arc<ResolvedAgent> {
    let mut agent = event_test_behavior().as_ref().clone();
    agent.agent_identity = fixture_agent(FIXTURE_AGENT_NONCE);
    agent.agent_did = agent.agent_identity.did().to_owned();
    agent.node = Arc::new(RuntimeNode {
        node_did: node_did.to_owned(),
        identity: Arc::new(gents_store::test_support::held_runtime_identity(node_did)),
        default_agent_did: agent.agent_did.clone(),
        display_name: None,
        enabled: true,
    });
    Arc::new(agent)
}

async fn configured_event_node() -> gents_store::test_support::TestStore {
    let db = crate::triggers::callback::test_node_builder("event-source").await;
    crate::triggers::callback::seed_test_agent(&db.node, db.node_identity.did()).await;
    db
}

async fn configured_event_snapshot(
    node: &Arc<defra_node::Node>,
    generation: u64,
    triggers: RapidHashMap<String, ResolvedEventTrigger>,
) -> Arc<ActiveRuntimeSnapshot> {
    let node_did = node
        .node_identity_did()
        .expect("test node runtime identity")
        .to_owned();
    let agent = configured_event_agent(&node_did);
    let mut configured = RapidHashMap::with_capacity(triggers.len());
    for (id, mut trigger) in triggers {
        trigger.task.agent_did = agent.agent_did.clone();
        let group = (trigger.fire_mode
            == gents_documents::automation::EventTriggerFireMode::PerGroup)
            .then(|| {
                let mut group = serde_json::json!({});
                if let Some(count) = trigger.expected_count {
                    group["expected_count"] = count.into();
                }
                if let Some(field) = &trigger.expected_count_field {
                    group["expected_count"] = serde_json::json!({"source_field": field});
                }
                if let Some(timeout) = trigger.group_timeout_secs {
                    group["timeout_secs"] = timeout.into();
                }
                if trigger.group_min_count != 1 {
                    group["min_count"] = trigger.group_min_count.into();
                }
                group
            });
        crate::triggers::callback::seed_test_configuration(
            node,
            &node_did,
            vec![
                (
                    gents_store::collection::Collection::Task,
                    serde_json::json!({"task_id": trigger.task.task_id,
                        "agent_did": trigger.task.agent_did,
                        "prompt_template": trigger.task.prompt_template,
                        "emit_outcome": trigger.task.emit_outcome}),
                ),
                (
                    gents_store::collection::Collection::EventSource,
                    serde_json::json!({"event_source_id": trigger.event_source_id,
                        "source_collection": trigger.source_collection,
                        "event_kind": trigger.event_kind,
                        "filter": trigger.filter,
                        "correlation_field": trigger.correlation_field,
                        "group": group}),
                ),
                (
                    gents_store::collection::Collection::Trigger,
                    serde_json::json!({"trigger_id": trigger.trigger_id,
                        "task_id": trigger.task.task_id,
                        "enabled": true,
                        "concurrency": trigger.concurrency,
                        "max_fires_per_hour": trigger.max_fires_per_hour,
                        "source": {"kind": "event", "event_source_id": trigger.event_source_id}}),
                ),
            ],
        )
        .await;
        hydrate_event_config_ids(node, &mut trigger).await;
        configured.insert(id, trigger);
    }
    let resolved = ResolvedRuntimeSnapshot::from_parts_with_admission_configs(
        agent.agent_did.clone(),
        vec![with_default_tools(agent.clone())],
        RapidHashMap::new(),
        RapidHashMap::new(),
        RapidHashMap::new(),
    )
    .with_node(agent.node.clone())
    .with_local_did(node_did)
    .with_automation(gents_documents::automation::ResolvedAutomation {
        event_triggers: configured,
        ..Default::default()
    });
    Arc::new(resolved.activate(generation, RapidHashMap::new()))
}

fn build_fire(
    intent: &FireIntent,
    owner_did: &str,
) -> gents_protocol::trigger_delivery::TriggerFire {
    let identity = gents_protocol::trigger_delivery::FireIdentity {
        owner_did: owner_did.to_owned(),
        trigger_id: intent.trigger_id.clone().unwrap(),
        source_collection: intent.event_vars["source_collection"]
            .as_str()
            .unwrap()
            .into(),
        source_doc_id: intent.event_vars["source_doc_id"].as_str().unwrap().into(),
    };
    gents_protocol::trigger_delivery::TriggerFire {
        fire_key: identity.fire_key(),
        request_id: identity.request_id(),
        session_id: identity.session_id(),
        identity,
        task_id: intent.task.task_id.clone(),
        goal_id: None,
        goal_objective: None,
        goal_token_budget: None,
        goal_max_infrastructure_retries: None,
        goal_assignment_applied: false,
        emit_outcome: intent.task.emit_outcome,
        queued_serial: intent.concurrency == ConcurrencyMode::QueuedSerial,
        source_handoff_id: intent
            .doc_vars
            .as_ref()
            .and_then(|doc| doc["handoff_id"].as_str())
            .map(str::to_owned),
        reply_session_id: None,
        shard_id: None,
        attempt: None,
        created_at: "2030-01-01T00:00:00Z".into(),
    }
}

async fn admit_observed_event(node: &Arc<defra_node::Node>, intent: &FireIntent) -> FireResult {
    let fire = build_fire(intent, event_test_behavior().node_did());
    let mutation = format!(
        "mutation {{create_AgentRequest(input: {{request_id: \"{}\", node_did: \"{}\", session_id: \"{}\", agent_did: \"{}\", content: \"fixture delivery\", purpose: \"normal\", lifecycle_state: \"pending\", created_at: \"2030-01-01T00:00:00Z\"}}) {{_docID}}}}",
        escape_graphql_string(&fire.request_id),
        escape_graphql_string(&fire.identity.owner_did),
        escape_graphql_string(&fire.session_id),
        escape_graphql_string(&intent.task.agent_did)
    );
    gents_store::config_client::ConfigAccess::local(node.clone())
        .transact_write("test.event_admission", |txn| {
            let fire = &fire;
            let mutation = &mutation;
            Box::pin(async move {
                gents_observe::triggers::engine::durable::stage_fire_request(txn, fire, mutation)
                    .await
                    .map(|_| ())
            })
        })
        .await
        .unwrap();
    FireResult::Fired {
        request_id: fire.request_id,
    }
}

async fn admit_selected_event(
    node: &Arc<defra_node::Node>,
    intent: &FireIntent,
    owner: &str,
) -> FireResult {
    let agent = fixture_agent(FIXTURE_AGENT_NONCE);
    let access = fixture_agent_access(node, FIXTURE_AGENT_NONCE);
    let fire = build_fire(intent, owner);
    let response = access
        .execute(&format!(
            "{{Trigger(filter:{{trigger_id:{{_eq:\"{}\"}}}}){{_docID}}}}",
            escape_graphql_string(intent.trigger_id.as_deref().unwrap())
        ))
        .await
        .unwrap();
    let trigger_doc = response["data"]["Trigger"][0]["_docID"].as_str().unwrap();
    let spec = gents_session::request::lifecycle::materialize::pending_agent_request_spec(
        gents_session::request::lifecycle::materialize::PendingAgentRequest {
            node_did: owner,
            agent_did: agent.did(),
            content: &intent.task.prompt_template,
            execution_origin: gents_session::request::lifecycle::ExecutionOrigin::Scheduled,
            trigger_lineage: gents_session::request::lifecycle::TriggerLineage {
                trigger_id: intent.trigger_id.clone(),
                trigger_kind: Some("event".into()),
                source_doc_id: Some(fire.identity.source_doc_id.clone()),
                correlation: intent.correlation.clone(),
                trigger_context: None,
            },
            conversation_title: None,
            workspace_lineage: None,
            requester_did: None,
            trigger_doc_id: Some(trigger_doc),
        },
        &fire.request_id,
        &fire.session_id,
        Some(&fire.fire_key),
    )
    .unwrap();
    let create = gents_session::request::lifecycle::build_signed_request(
        spec,
        gents_session::request::lifecycle::RequestSigner::Identity(agent.as_ref()),
    )
    .await
    .unwrap();
    let prepared = gents_observe::triggers::engine::durable::PreparedFire {
        receipt: fire,
        target_existing: false,
        create_session: false,
        max_fires_per_hour: gents_documents::DEFAULT_MAX_FIRES_PER_HOUR,
        replace_prior: false,
        event_source_generation: intent.event_source_generation.clone(),
    };
    let result = gents_observe::triggers::engine::durable::write_trigger_delivery_with_identity(
        node,
        identity::Did::new(agent.did()).unwrap(),
        &prepared,
        &create,
        Some(agent.as_ref()),
    )
    .await
    .unwrap();
    FireResult::Fired {
        request_id: result.request.request_id,
    }
}

fn event_source_with_listen_signal(
    rx: watch::Receiver<Arc<ActiveRuntimeSnapshot>>,
    node: Arc<defra_node::Node>,
    cancel: CancellationToken,
) -> (EventSource, watch::Receiver<usize>) {
    let (tx, listen_rx) = watch::channel(0usize);
    let source = EventSource::new(rx, node, cancel).with_idle_listen_signal(tx);
    (source, listen_rx)
}

async fn observed_trigger(node: &defra_node::Node, owner_did: &str, id: &str) -> serde_json::Value {
    let query = format!(
        "{{Trigger(filter:{{node_did:{{_eq:\"{}\"}},trigger_id:{{_eq:\"{}\"}}}},limit:2){{task_id source enabled concurrency last_status last_error last_attempt_at last_fired_source_doc_id fire_count}}}}",
        escape_graphql_string(owner_did),
        escape_graphql_string(id)
    );
    let response = node.execute(&query).await;
    let rows = gents_store::graphql::rows::<serde_json::Value>(&response, "Trigger").unwrap();
    assert_eq!(rows.len(), 1, "scoped trigger disappeared or is ambiguous");
    rows[0].clone()
}

async fn wait_for_trigger_status(
    node: &defra_node::Node,
    owner_did: &str,
    id: &str,
    status: &str,
) -> serde_json::Value {
    let what = format!("Trigger.last_status for {id} became {status}");
    gents_store::test_support::read_when_changed(node, "Trigger", &what, async || {
        let trigger = observed_trigger(node, owner_did, id).await;
        if trigger["last_status"].as_str() == Some(status) {
            Ok(trigger)
        } else {
            Err(trigger)
        }
    })
    .await
}

async fn add_webhook_collection(node: &Arc<defra_node::Node>, name: &str, sdl_body: &str) {
    let sdl = format!("type {name} {{ {sdl_body} }}");
    node.add_collection(&gents_protocol::schemas::HomePolicyIds::node_store().render(&sdl))
        .await
        .unwrap_or_else(|e| panic!("add_collection {name}: {e}"));
}

async fn scenario_selection_seeding_and_branchable(node: &Arc<defra_node::Node>) {
    // event_source_reads_seed_and_group_as_selected_agent
    node.add_collection("type SelectionProbe { kind: String @index message: String }")
        .await
        .unwrap();
    let response = gents_store::config_client::ConfigAccess::local(node.clone())
        .write("test.event_selection_probe", r#"mutation { create_SelectionProbe(input: {kind: "ready", message: "hello"}) { _docID } }"#)
        .await;
    let id = gents_store::graphql::created_doc_id(&response.unwrap(), "SelectionProbe").unwrap();
    let agent_did = &fixture_agent_did(FIXTURE_AGENT_NONCE);
    let task = ResolvedTask {
        agent_did: agent_did.to_owned(),
        ..resolved_task("handle")
    };
    let mut trigger = resolved_event_trigger_with_filter(
        "selection-probe",
        "SelectionProbe",
        task,
        r#"{kind: {_eq: "ready"}}"#,
    );
    let (_tx, rx) = watch::channel(snapshot_with_event_triggers(1, RapidHashMap::default()));
    let source = EventSource::new(rx, node.clone(), CancellationToken::new());
    let agent_access = gents_store::config_client::ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(agent_did).unwrap(),
    );
    assert_eq!(
        event_delivery::probe_document(
            &agent_access,
            &trigger.source_collection,
            &id,
            trigger.filter.as_deref(),
        )
        .await
        .unwrap()
        .outcome(),
        gents_documents::event_source_cursor::SourceProbeOutcome::Matched
    );
    assert_eq!(
        source
            .read_source_doc(&agent_access, "SelectionProbe", &id)
            .await
            .unwrap()
            .unwrap()["message"],
        "hello"
    );
    trigger.fire_mode = gents_documents::automation::EventTriggerFireMode::PerGroup;
    trigger.correlation_field = Some("kind".to_owned());
    trigger.expected_count = Some(1);
    let delivery = event_delivery::Delivery::Trigger {
        node_did: agent_did,
        trigger: &trigger,
    };
    assert!(matches!(
        event_delivery::evaluate_group(
            node,
            &Default::default(),
            &gents_store::config_client::ConfigAccess::local_as(
                node.clone(),
                identity::Did::new(agent_did).unwrap()
            ),
            delivery,
            "missing",
        )
        .await
        .unwrap(),
        event_delivery::GroupOutcome::Empty
    ));

    // startup_seeding_covers_every_document_beyond_the_former_cap
    let ids =
        crate::triggers::engine::event_delivery::source_scan::tests::create_source_documents(node)
            .await;
    let mut trigger =
        resolved_event_trigger("complete-seed", "RescanSource", resolved_task("observe"));
    trigger.correlation_field = Some("correlation".to_owned());
    trigger.filter = Some("{correlation: {_like: \"group-%\"}}".to_owned());
    let snapshot = configured_event_snapshot(
        node,
        1,
        RapidHashMap::from_iter([("complete-seed".to_owned(), trigger)]),
    )
    .await;
    let (_tx, rx) = watch::channel(snapshot.clone());
    let mut source = EventSource::new(rx, node.clone(), CancellationToken::new());
    source.reconcile_subscriptions(&snapshot).await;
    let seen = ids
        .iter()
        .filter(|id| source.has_seen("RescanSource", id))
        .count();
    assert_eq!(
        seen,
        ids.len(),
        "startup seeding must cover the full source collection"
    );

    // a_collection_level_update_with_an_empty_doc_id_fires_nothing_but_a_real_one_does
    node.add_collection("type BranchableProbe { value: String }")
        .await
        .unwrap();
    let task = ResolvedTask {
        emit_outcome: false,
        task_id: "task-branchable".to_string(),
        ..resolved_task("go")
    };
    let trigger = resolved_event_trigger("trigger-branchable", "BranchableProbe", task);
    let snapshot = configured_event_snapshot(
        node,
        1,
        RapidHashMap::from_iter([("trigger-branchable".to_string(), trigger)]),
    )
    .await;
    let (_tx, rx) = watch::channel(snapshot.clone());
    let subs = Arc::new(MockUpdateSubscriptionSource::new());
    let mut source = EventSource::with_subscription_source(
        subs.clone(),
        rx,
        node.clone(),
        CancellationToken::new(),
    );
    source.reconcile_subscriptions(snapshot.as_ref()).await;
    let collection_id = node
        .get_collection("BranchableProbe")
        .unwrap()
        .expect("schema registered")
        .collection_id;
    subs.publish_update(collection_id.clone(), "");
    let skipped = nuclei::time::timeout(Duration::from_millis(500), source.next_fire()).await;
    assert!(
        skipped.is_err(),
        "a collection-level update with an empty doc id must not fire: {:?}",
        skipped.ok().flatten().map(|intent| intent.event_vars)
    );
    assert!(!source.has_seen("BranchableProbe", ""));
    let response = node
        .execute(r#"mutation { add_BranchableProbe(input: {value: "x"}) { _docID } }"#)
        .await;
    assert!(!response.has_errors(), "{:?}", response.errors);
    let doc_id = response.data.unwrap()["add_BranchableProbe"][0]["_docID"]
        .as_str()
        .unwrap()
        .to_owned();
    subs.publish_update(collection_id, doc_id);
    let intent = nuclei::time::timeout(STALL_CEILING, source.next_fire())
        .await
        .expect("next_fire timed out waiting for the real document update")
        .expect("next_fire returned None for a real document update");
    assert_eq!(intent.trigger_id.as_deref(), Some("trigger-branchable"));

    // an_event_source_on_a_branchable_runtime_collection_delivers_the_document
    let trigger = resolved_event_trigger(
        "receipt-trigger",
        "WorkspaceReceipt",
        resolved_task("{{ event.source_doc_id }}"),
    );
    let snapshot = configured_event_snapshot(
        node,
        1,
        RapidHashMap::from_iter([("receipt-trigger".to_string(), trigger)]),
    )
    .await;
    let (_tx, rx) = watch::channel(snapshot.clone());
    let mut source = EventSource::new(rx, node.clone(), CancellationToken::new());
    source.reconcile_subscriptions(snapshot.as_ref()).await;
    let response = fixture_agent_access(node, FIXTURE_AGENT_NONCE)
        .write(
            "test.workspace_receipt",
            r#"mutation { add_WorkspaceReceipt(input: {
                receipt_id: "receipt-1", workspace_id: "ws-1", kind: "writer"
            }) { _docID } }"#,
        )
        .await
        .unwrap();
    let doc_id = response["data"]["add_WorkspaceReceipt"][0]["_docID"]
        .as_str()
        .unwrap()
        .to_owned();
    let intent = nuclei::time::timeout(STALL_CEILING, source.next_fire())
        .await
        .expect("a WorkspaceReceipt write must reach the event source")
        .expect("the receipt must deliver");
    assert_eq!(intent.trigger_id.as_deref(), Some("receipt-trigger"));
    assert_eq!(intent.event_vars["source_doc_id"], doc_id);
    assert!(!source.has_seen("WorkspaceReceipt", ""));
}

async fn scenario_readiness_reconcile_and_sanitization(node: &Arc<defra_node::Node>) {
    // event_source_acknowledges_exact_configuration_after_subscription_setup
    node.add_collection("type ReadyInput { value: String }")
        .await
        .unwrap();
    assert!(!node
        .execute(r#"mutation { create_ReadyInput(input: {value: "before"}) {_docID} }"#)
        .await
        .has_errors());
    let snapshot = configured_event_snapshot(
        node,
        1,
        RapidHashMap::from_iter([(
            "ready-trigger".into(),
            resolved_event_trigger("ready-trigger", "ReadyInput", resolved_task("observe")),
        )]),
    )
    .await;
    let (_tx, rx) = watch::channel(snapshot.clone());
    let observer = Arc::new(SubscriptionObserver::default());
    let mut source = EventSource::new(rx, node.clone(), CancellationToken::new())
        .with_runtime_observer(Some(observer.clone()));
    assert!(observer.0.lock().unwrap().is_empty());
    source.reconcile_subscriptions(&snapshot).await;
    assert_eq!(
        *observer.0.lock().unwrap(),
        vec![(1, snapshot.configuration_fingerprint(), Ok(()))]
    );
    assert!(!node
        .execute(r#"mutation { create_ReadyInput(input: {value: "after"}) {_docID} }"#)
        .await
        .has_errors());
    let intent = nuclei::time::timeout(STALL_CEILING, source.next_fire())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        intent.doc_vars.as_ref().unwrap()["value"],
        "after",
        "pre-ack documents must have been seeded before readiness"
    );

    // event_source_retries_schema_visibility_before_subscription_readiness
    let snapshot = configured_event_snapshot(
        node,
        1,
        RapidHashMap::from_iter([(
            "delayed-schema".into(),
            resolved_event_trigger(
                "delayed-schema",
                "DelayedSchemaInput",
                resolved_task("observe"),
            ),
        )]),
    )
    .await;
    let (_tx, rx) = watch::channel(snapshot.clone());
    let observer = Arc::new(SubscriptionObserver::default());
    let (seed_failed_tx, mut seed_failed_rx) = watch::channel(0usize);
    let mut source = EventSource::new(rx, node.clone(), CancellationToken::new())
        .with_runtime_observer(Some(observer.clone()))
        .with_seed_failure_signal(seed_failed_tx);
    let schema_node = node.clone();
    let install = nuclei::spawn(async move {
        seed_failed_rx
            .wait_for(|&failures| failures >= 1)
            .await
            .unwrap();
        schema_node
            .add_collection("type DelayedSchemaInput { value: String }")
            .await
            .unwrap();
    });
    source.reconcile_subscriptions(&snapshot).await;
    install.await;
    assert_eq!(
        *observer.0.lock().unwrap(),
        vec![(1, snapshot.configuration_fingerprint(), Ok(()))]
    );

    // event_source_does_not_acknowledge_failed_seeding_on_later_generations
    let triggers = RapidHashMap::from_iter([(
        "missing".into(),
        resolved_event_trigger("missing", "AbsentInput", resolved_task("observe")),
    )]);
    let first = snapshot_with_event_triggers(1, triggers.clone());
    let (_tx, rx) = watch::channel(first.clone());
    let observer = Arc::new(SubscriptionObserver::default());
    let mut source = EventSource::new(rx, node.clone(), CancellationToken::new())
        .with_runtime_observer(Some(observer.clone()));
    source.reconcile_subscriptions(&first).await;
    source
        .reconcile_subscriptions(&snapshot_with_event_triggers(2, triggers))
        .await;
    let failures = observer.0.lock().unwrap().clone();
    assert_eq!(failures.len(), 2);
    assert!(failures
        .iter()
        .all(|(_, _, result)| result.as_ref().unwrap_err().contains("AbsentInput")));
    let removed = snapshot_with_event_triggers(3, RapidHashMap::new());
    source.reconcile_subscriptions(&removed).await;
    assert_eq!(
        observer.0.lock().unwrap().last(),
        Some(&(3, removed.configuration_fingerprint(), Ok(())))
    );

    // event_source_repairs_failed_seed_on_later_reconcile_before_readiness
    let triggers = RapidHashMap::from_iter([(
        "eventual".into(),
        resolved_event_trigger("eventual", "EventualInput", resolved_task("observe")),
    )]);
    let first = configured_event_snapshot(node, 1, triggers.clone()).await;
    let (_tx, rx) = watch::channel(first.clone());
    let observer = Arc::new(SubscriptionObserver::default());
    let mut source = EventSource::new(rx, node.clone(), CancellationToken::new())
        .with_runtime_observer(Some(observer.clone()));
    source.reconcile_subscriptions(&first).await;
    node.add_collection("type EventualInput { value: String }")
        .await
        .unwrap();
    let second = configured_event_snapshot(node, 2, triggers).await;
    source.reconcile_subscriptions(&second).await;
    {
        let observations = observer.0.lock().unwrap();
        assert_eq!(observations.len(), 2);
        assert!(observations[0].2.is_err());
        assert_eq!(
            observations[1],
            (2, second.configuration_fingerprint(), Ok(()))
        );
    }

    // event_source_reconciles_subscriptions_on_generation_bump
    let task = resolved_task("ignored");
    let snap1 = snapshot_with_event_triggers(
        1,
        RapidHashMap::from_iter([(
            "trigger-a".to_string(),
            resolved_event_trigger("trigger-a", "CollectionA", task.clone()),
        )]),
    );
    let (snapshot_tx, snapshot_rx) = watch::channel(snap1.clone());
    let mut source = EventSource::new(snapshot_rx, node.clone(), CancellationToken::new());
    source.reconcile_subscriptions(snap1.as_ref()).await;
    assert_eq!(
        source.subscribed_collections(),
        vec!["CollectionA".to_string()]
    );
    let snap2 = snapshot_with_event_triggers(
        2,
        RapidHashMap::from_iter([(
            "trigger-b".to_string(),
            resolved_event_trigger("trigger-b", "CollectionB", task.clone()),
        )]),
    );
    snapshot_tx.send(snap2.clone()).expect("snapshot_rx alive");
    source.reconcile_subscriptions(snap2.as_ref()).await;
    assert_eq!(
        source.subscribed_collections(),
        vec!["CollectionB".to_string()]
    );

    // event_source_reconcile_excludes_invalid_source_collection_identifiers
    let snapshot = snapshot_with_event_triggers(
        1,
        RapidHashMap::from_iter([
            (
                "trigger-injection".to_string(),
                resolved_event_trigger(
                    "trigger-injection",
                    "Msg(limit: 1) { _docID } Foo",
                    task.clone(),
                ),
            ),
            (
                "trigger-introspection".to_string(),
                resolved_event_trigger("trigger-introspection", "__Type", task.clone()),
            ),
            (
                "trigger-clean".to_string(),
                resolved_event_trigger("trigger-clean", "CollectionClean", task),
            ),
        ]),
    );
    let (_tx, rx) = watch::channel(snapshot.clone());
    let mut source = EventSource::new(rx, node.clone(), CancellationToken::new());
    source.reconcile_subscriptions(snapshot.as_ref()).await;
    assert_eq!(
        source.subscribed_collections(),
        vec!["CollectionClean".to_string()]
    );
}

#[nuclei::test]
async fn event_source_subscription_seeding_and_readiness_scenarios() {
    let node_db = configured_event_node().await;
    let node = node_db.node.clone();
    scenario_selection_seeding_and_branchable(&node).await;
    scenario_readiness_reconcile_and_sanitization(&node).await;
    node.shutdown().await.unwrap();
}

async fn scenario_webhook_delivery_filter_and_hydration(node: &Arc<defra_node::Node>, owner: &str) {
    // event_source_next_fire_emits_intent_on_matching_real_event
    add_webhook_collection(node, "WebhookEmit", "external_id: String payload: String").await;
    let task = ResolvedTask {
        emit_outcome: false,
        task_id: "task-webhook-emit".to_string(),
        ..resolved_task("handle webhook")
    };
    let trigger = resolved_event_trigger("trigger-webhook", "WebhookEmit", task);
    let snapshot = configured_event_snapshot(
        node,
        1,
        RapidHashMap::from_iter([("trigger-webhook".to_string(), trigger)]),
    )
    .await;
    let (_tx, rx) = watch::channel(snapshot.clone());
    let (mut source, mut listen_rx) =
        event_source_with_listen_signal(rx, node.clone(), CancellationToken::new());
    source.reconcile_subscriptions(snapshot.as_ref()).await;
    assert_eq!(
        source.subscribed_collections(),
        vec!["WebhookEmit".to_string()]
    );
    let n = node.clone();
    nuclei::spawn(async move {
        listen_rx.wait_for(|&c| c >= 1).await.unwrap();
        let resp = n
            .execute(r#"mutation { create_WebhookEmit(input: { external_id: "wh-1", payload: "{}" }) { _docID } }"#)
            .await;
        assert!(!resp.has_errors(), "{:?}", resp.errors);
    })
    .detach();
    let intent = nuclei::time::timeout(STALL_CEILING, source.next_fire())
        .await
        .expect("next_fire timed out waiting for WebhookEmit")
        .expect("next_fire returned None");
    assert_eq!(intent.trigger_id.as_deref(), Some("trigger-webhook"));
    assert_eq!(intent.trigger_kind, TriggerKind::Event);
    assert_eq!(intent.concurrency, ConcurrencyMode::Serial);
    assert_eq!(intent.task.task_id, "task-webhook-emit");
    assert_eq!(intent.task.prompt_template, "handle webhook");
    assert_eq!(
        intent.doc_vars.as_ref().unwrap()["external_id"].as_str(),
        Some("wh-1")
    );
    assert!(intent.args_vars.is_none());
    let ev = &intent.event_vars;
    assert_eq!(ev["trigger_id"].as_str(), Some("trigger-webhook"));
    assert_eq!(ev["trigger_kind"].as_str(), Some("event"));
    assert_eq!(ev["source_collection"].as_str(), Some("WebhookEmit"));
    assert!(ev["source_doc_id"].as_str().is_some_and(|s| !s.is_empty()));
    assert!(ev["fired_at"].is_string());
    assert_eq!(
        intent.durable_fire_key,
        gents_protocol::trigger_delivery::durable_fire_key(
            "event-document",
            &["trigger-webhook", ev["source_doc_id"].as_str().unwrap()]
        )
    );

    // a_callback_result_fires_its_bindings_event_source_once
    let task = ResolvedTask {
        emit_outcome: false,
        task_id: "task-after-callback".to_string(),
        agent_did: fixture_agent_did(FIXTURE_AGENT_NONCE),
        ..resolved_task("continue after the callback")
    };
    let trigger = resolved_event_trigger_with_filter(
        "trigger-after-callback",
        "CallbackResult",
        task,
        r#"{ binding_id: { _eq: "maintenance-execute-workspace" } }"#,
    );
    let snapshot = configured_event_snapshot(
        node,
        1,
        RapidHashMap::from_iter([("trigger-after-callback".to_string(), trigger)]),
    )
    .await;
    let (_tx, rx) = watch::channel(snapshot.clone());
    let (mut source, mut listen_rx) =
        event_source_with_listen_signal(rx, node.clone(), CancellationToken::new());
    source.reconcile_subscriptions(snapshot.as_ref()).await;
    let n = node.clone();
    let own = owner.to_owned();
    nuclei::spawn(async move {
        listen_rx.wait_for(|&c| c >= 1).await.unwrap();
        for (invocation_id, binding_id) in [
            ("inv-other", "another-binding"),
            ("inv-wanted", "maintenance-execute-workspace"),
        ] {
            crate::triggers::callback::create_callback_result(
                &n,
                &fixture_agent_access(&n, FIXTURE_AGENT_NONCE),
                &crate::triggers::callback::CallbackResultDoc {
                    result_id: format!("res-{invocation_id}"),
                    invocation_id: invocation_id.to_string(),
                    binding_id: Some(binding_id.to_string()),
                    agent_did: fixture_agent_did(FIXTURE_AGENT_NONCE),
                    owner_node_did: own.clone(),
                    workspace_id: None,
                    work_unit_id: None,
                    caused_by_correlation: None,
                    created_at: None,
                    route: Default::default(),
                },
            )
            .await
            .expect("CallbackResult written");
        }
    })
    .detach();
    let intent = nuclei::time::timeout(STALL_CEILING, source.next_fire())
        .await
        .expect("next_fire timed out waiting for CallbackResult")
        .expect("next_fire returned None");
    assert_eq!(intent.trigger_id.as_deref(), Some("trigger-after-callback"));
    assert_eq!(
        intent.doc_vars.as_ref().unwrap()["invocation_id"].as_str(),
        Some("inv-wanted")
    );
    let result = admit_selected_event(node, &intent, owner).await;
    (intent.on_result)(result);
    let extra = nuclei::time::timeout(Duration::from_millis(500), source.next_fire()).await;
    assert!(
        extra.is_err(),
        "fired more than once: {:?}",
        extra.ok().flatten().map(|intent| intent.event_vars)
    );

    // event_source_filter_probe_gates_fire_on_operator_filter
    add_webhook_collection(
        node,
        "WebhookFilter",
        "external_id: String payload: String kind: String @index email: String",
    )
    .await;
    let task = ResolvedTask {
        emit_outcome: false,
        task_id: "task-webhook-filter".to_string(),
        ..resolved_task("handle webhook")
    };
    let trigger = resolved_event_trigger_with_filter(
        "trigger-filtered",
        "WebhookFilter",
        task,
        r#"{ kind: { _eq: "signup" } }"#,
    );
    let snapshot = configured_event_snapshot(
        node,
        1,
        RapidHashMap::from_iter([("trigger-filtered".to_string(), trigger)]),
    )
    .await;
    let (_tx, rx) = watch::channel(snapshot.clone());
    let cancel = CancellationToken::new();
    let (mut source, mut listen_rx) =
        event_source_with_listen_signal(rx, node.clone(), cancel.clone());
    source.reconcile_subscriptions(snapshot.as_ref()).await;
    let n = node.clone();
    nuclei::spawn(async move {
        listen_rx.wait_for(|&c| c >= 1).await.unwrap();
        assert!(!n.execute(r#"mutation { create_WebhookFilter(input: { external_id: "wh-other", payload: "{}", kind: "other", email: "other@example.com" }) { _docID } }"#).await.has_errors());
        listen_rx.wait_for(|&c| c >= 2).await.unwrap();
        assert!(!n.execute(r#"mutation { create_WebhookFilter(input: { external_id: "wh-signup", payload: "{}", kind: "signup", email: "alice@example.com" }) { _docID } }"#).await.has_errors());
    })
    .detach();
    let intent = nuclei::time::timeout(STALL_CEILING, source.next_fire())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(intent.trigger_id.as_deref(), Some("trigger-filtered"));
    assert_eq!(
        intent.event_vars["source_collection"].as_str(),
        Some("WebhookFilter")
    );
    let doc_vars = intent.doc_vars.as_ref().unwrap();
    assert_eq!(doc_vars["kind"].as_str(), Some("signup"));
    assert_eq!(doc_vars["external_id"].as_str(), Some("wh-signup"));
    cancel.cancel();

    // event_source_hydrates_doc_vars_from_source_doc_fields
    add_webhook_collection(
        node,
        "WebhookHydrate",
        "external_id: String payload: String kind: String @index email: String",
    )
    .await;
    let task = ResolvedTask {
        emit_outcome: false,
        task_id: "task-webhook-hydrate".to_string(),
        ..resolved_task("handle webhook")
    };
    let trigger = resolved_event_trigger("trigger-hydrate", "WebhookHydrate", task);
    let snapshot = configured_event_snapshot(
        node,
        1,
        RapidHashMap::from_iter([("trigger-hydrate".to_string(), trigger)]),
    )
    .await;
    let (_tx, rx) = watch::channel(snapshot.clone());
    let cancel = CancellationToken::new();
    let (mut source, mut listen_rx) =
        event_source_with_listen_signal(rx, node.clone(), cancel.clone());
    source.reconcile_subscriptions(snapshot.as_ref()).await;
    let n = node.clone();
    nuclei::spawn(async move {
        listen_rx.wait_for(|&c| c >= 1).await.unwrap();
        assert!(!n.execute(r#"mutation { create_WebhookHydrate(input: { external_id: "wh-hydrate", payload: "{\"foo\":1}", kind: "signup", email: "bob@example.com" }) { _docID } }"#).await.has_errors());
    })
    .detach();
    let intent = nuclei::time::timeout(STALL_CEILING, source.next_fire())
        .await
        .unwrap()
        .unwrap();
    let doc_vars = intent.doc_vars.as_ref().unwrap();
    assert_eq!(doc_vars["external_id"].as_str(), Some("wh-hydrate"));
    assert_eq!(doc_vars["kind"].as_str(), Some("signup"));
    assert_eq!(doc_vars["email"].as_str(), Some("bob@example.com"));
    assert_eq!(doc_vars["payload"].as_str(), Some(r#"{"foo":1}"#));
    assert!(doc_vars["_docID"].as_str().is_some_and(|s| !s.is_empty()));
    cancel.cancel();
}

async fn scenario_runtime_fields_and_fanout(node: &Arc<defra_node::Node>, owner: &str) {
    // concurrent_trigger_fire_count_updates_are_not_lost
    let trigger_id = "trigger-concurrent-fire-count";
    let input = serde_json::json!({"node_did":event_test_behavior().node_did(),"trigger_id":trigger_id,"task_id":"task-webhook","source":{"kind":"event","event_source_id":"WebhookEvent"},"enabled":true,"concurrency":"serial","fire_count":0});
    gents_store::config_client::ConfigAccess::transact_local_write(
        node,
        None,
        "test.trigger_fixture",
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
    let node_did = event_test_behavior().node_did().to_owned();
    let updates = (0..12)
        .map(|index| {
            let node = node.clone();
            let node_did = node_did.clone();
            nuclei::spawn(async move {
                gents_documents::update_trigger_runtime_fields(
                    &node,
                    &node_did,
                    trigger_id,
                    gents_documents::TriggerRuntimeUpdate {
                        last_attempt_at: Some(format!("2026-01-01T00:00:{index:02}Z")),
                        last_status: Some("fired".to_owned()),
                        fire_count_delta: Some(1),
                        ..Default::default()
                    },
                )
                .await
            })
        })
        .collect::<Vec<_>>();
    for update in updates {
        update
            .await
            .expect("serialized trigger runtime update commits");
    }
    let trigger = observed_trigger(node.as_ref(), &node_did, trigger_id).await;
    assert_eq!(trigger["fire_count"].as_i64(), Some(12));

    // event_source_on_result_writes_runtime_fields_on_fired
    add_webhook_collection(node, "WebhookFired", "external_id: String payload: String").await;
    let task = ResolvedTask {
        emit_outcome: false,
        task_id: "task-webhook-fired".to_string(),
        ..resolved_task("handle webhook")
    };
    let mut trigger = resolved_event_trigger("trigger-fired", "WebhookFired", task);
    trigger.event_source_id = "WebhookFired".into();
    let snapshot = configured_event_snapshot(
        node,
        1,
        RapidHashMap::from_iter([("trigger-fired".to_string(), trigger)]),
    )
    .await;
    let (_tx, rx) = watch::channel(snapshot.clone());
    let cancel = CancellationToken::new();
    let (mut source, mut listen_rx) =
        event_source_with_listen_signal(rx, node.clone(), cancel.clone());
    source.reconcile_subscriptions(snapshot.as_ref()).await;
    let n = node.clone();
    nuclei::spawn(async move {
        listen_rx.wait_for(|&c| c >= 1).await.unwrap();
        assert!(!n.execute(r#"mutation { create_WebhookFired(input: { external_id: "wh-fire", payload: "{}" }) { _docID } }"#).await.has_errors());
    })
    .detach();
    let intent = nuclei::time::timeout(STALL_CEILING, source.next_fire())
        .await
        .unwrap()
        .unwrap();
    let fired_doc = intent.event_vars["source_doc_id"]
        .as_str()
        .unwrap()
        .to_owned();
    (intent.on_result)(FireResult::Fired {
        request_id: "req-0".to_string(),
    });
    let fired = wait_for_trigger_status(node.as_ref(), owner, "trigger-fired", "fired").await;
    assert_eq!(fired["fire_count"].as_i64(), Some(1));
    assert_eq!(
        fired["last_fired_source_doc_id"].as_str(),
        Some(fired_doc.as_str())
    );
    assert!(fired["last_attempt_at"].as_str().is_some());
    assert_eq!(fired["last_error"], serde_json::Value::Null);
    assert_eq!(fired["task_id"].as_str(), Some("task-webhook-fired"));
    assert_eq!(
        fired["source"]["event_source_id"].as_str(),
        Some("WebhookFired")
    );
    assert_eq!(fired["source"]["kind"].as_str(), Some("event"));
    assert_eq!(fired["enabled"].as_bool(), Some(true));
    assert_eq!(fired["concurrency"].as_str(), Some("serial"));
    cancel.cancel();

    // event_source_on_result_writes_runtime_fields_on_skipped_or_errored
    add_webhook_collection(
        node,
        "WebhookSkipErr",
        "external_id: String payload: String",
    )
    .await;
    let task = ResolvedTask {
        emit_outcome: false,
        task_id: "task-webhook-skip".to_string(),
        ..resolved_task("handle webhook")
    };
    let mut trigger = resolved_event_trigger("trigger-skip-err", "WebhookSkipErr", task);
    trigger.event_source_id = "WebhookSkipErr".into();
    let snapshot = configured_event_snapshot(
        node,
        1,
        RapidHashMap::from_iter([("trigger-skip-err".to_string(), trigger)]),
    )
    .await;
    gents_documents::update_trigger_runtime_fields(
        node,
        owner,
        "trigger-skip-err",
        gents_documents::TriggerRuntimeUpdate {
            fire_count_delta: Some(0),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let (_tx, rx) = watch::channel(snapshot.clone());
    let cancel = CancellationToken::new();
    let (mut source, mut listen_rx) =
        event_source_with_listen_signal(rx, node.clone(), cancel.clone());
    source.reconcile_subscriptions(snapshot.as_ref()).await;
    let n = node.clone();
    nuclei::spawn(async move {
        listen_rx.wait_for(|&c| c >= 1).await.unwrap();
        assert!(!n.execute(r#"mutation { create_WebhookSkipErr(input: { external_id: "wh-skip", payload: "{}" }) { _docID } }"#).await.has_errors());
    })
    .detach();
    let intent = nuclei::time::timeout(STALL_CEILING, source.next_fire())
        .await
        .unwrap()
        .unwrap();
    let source_doc_id = intent.event_vars["source_doc_id"]
        .as_str()
        .unwrap()
        .to_owned();
    (intent.on_result)(FireResult::Skipped {
        reason: "serial: prior fire still in-flight".to_string(),
    });
    let skipped =
        wait_for_trigger_status(node.as_ref(), owner, "trigger-skip-err", "skipped").await;
    assert_eq!(skipped["fire_count"].as_i64(), Some(0));
    assert_eq!(
        skipped["last_error"].as_str(),
        Some("serial: prior fire still in-flight")
    );
    assert_eq!(
        skipped["last_fired_source_doc_id"].as_str(),
        Some(source_doc_id.as_str())
    );
    EventSource::spawn_runtime_field_write(
        node.clone(),
        owner.to_owned(),
        "trigger-skip-err".to_string(),
        source_doc_id,
        FireResult::Errored {
            error: "materializer failed: backend timeout".to_string(),
        },
    );
    let errored = wait_for_trigger_status(node.as_ref(), owner, "trigger-skip-err", "error").await;
    assert_eq!(errored["fire_count"].as_i64(), Some(0));
    assert_eq!(
        errored["last_error"].as_str(),
        Some("materializer failed: backend timeout")
    );
    cancel.cancel();

    // event_source_fans_out_one_event_across_multiple_matching_triggers
    add_webhook_collection(node, "WebhookFanout", "external_id: String payload: String").await;
    let task = resolved_task("ignored");
    let snapshot = configured_event_snapshot(
        node,
        1,
        RapidHashMap::from_iter([
            (
                "trigger-alpha".to_string(),
                resolved_event_trigger("trigger-alpha", "WebhookFanout", task.clone()),
            ),
            (
                "trigger-beta".to_string(),
                resolved_event_trigger("trigger-beta", "WebhookFanout", task.clone()),
            ),
        ]),
    )
    .await;
    let (_tx, rx) = watch::channel(snapshot.clone());
    let cancel = CancellationToken::new();
    let mut source = EventSource::new(rx, node.clone(), cancel.clone());
    source.reconcile_subscriptions(snapshot.as_ref()).await;
    assert!(!node.execute(r#"mutation { create_WebhookFanout(input: { external_id: "wh-fanout", payload: "{}" }) { _docID } }"#).await.has_errors());
    let first = nuclei::time::timeout(STALL_CEILING, source.next_fire())
        .await
        .unwrap()
        .unwrap();
    let result = admit_observed_event(node, &first).await;
    (first.on_result)(result);
    let second = nuclei::time::timeout(STALL_CEILING, source.next_fire())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.trigger_id.as_deref(), Some("trigger-alpha"));
    assert_eq!(second.trigger_id.as_deref(), Some("trigger-beta"));
    assert_eq!(
        first.event_vars["source_doc_id"],
        second.event_vars["source_doc_id"]
    );
    cancel.cancel();

    // event_source_tries_all_triggers_when_first_filter_misses
    add_webhook_collection(
        node,
        "WebhookMissFirst",
        "external_id: String payload: String kind: String @index",
    )
    .await;
    let snapshot = configured_event_snapshot(
        node,
        1,
        RapidHashMap::from_iter([
            (
                "trigger-a-lex-first".to_string(),
                resolved_event_trigger_with_filter(
                    "trigger-a-lex-first",
                    "WebhookMissFirst",
                    task.clone(),
                    r#"{ kind: { _eq: "signup" } }"#,
                ),
            ),
            (
                "trigger-b-matches".to_string(),
                resolved_event_trigger_with_filter(
                    "trigger-b-matches",
                    "WebhookMissFirst",
                    task,
                    r#"{ kind: { _eq: "other" } }"#,
                ),
            ),
        ]),
    )
    .await;
    let (_tx, rx) = watch::channel(snapshot.clone());
    let cancel = CancellationToken::new();
    let (mut source, mut listen_rx) =
        event_source_with_listen_signal(rx, node.clone(), cancel.clone());
    source.reconcile_subscriptions(snapshot.as_ref()).await;
    let n = node.clone();
    nuclei::spawn(async move {
        listen_rx.wait_for(|&c| c >= 1).await.unwrap();
        assert!(!n.execute(r#"mutation { create_WebhookMissFirst(input: { external_id: "wh-missfirst", payload: "{}", kind: "other" }) { _docID } }"#).await.has_errors());
    })
    .detach();
    let intent = nuclei::time::timeout(STALL_CEILING, source.next_fire())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(intent.trigger_id.as_deref(), Some("trigger-b-matches"));
    assert!(
        nuclei::time::timeout(Duration::from_millis(300), source.next_fire())
            .await
            .is_err()
    );
    cancel.cancel();
}

#[nuclei::test]
async fn event_source_webhook_delivery_filter_fanout_and_runtime_fields_scenarios() {
    let node_db = configured_event_node().await;
    let node = node_db.node.clone();
    let owner = node_db.node_identity.did().to_owned();
    scenario_webhook_delivery_filter_and_hydration(&node, &owner).await;
    scenario_runtime_fields_and_fanout(&node, &owner).await;
    node.shutdown().await.unwrap();
}

async fn scenario_per_group_recovery_and_timeout(node: &Arc<defra_node::Node>, owner: &str) {
    // per_group_startup_recovery_uses_filtered_membership_and_deterministic_scope
    node.add_collection(
        "type GroupMember { run_id: String expected_total: Int kind: String value: String }",
    )
    .await
    .unwrap();
    for (run_id, expected, kind, value) in [
        ("run-a", 2, "include", "second"),
        ("run-a", 2, "exclude", "must-not-count"),
        ("run-b", 2, "include", "partial"),
        ("run-a", 2, "include", "first"),
    ] {
        assert!(!node
            .execute(&format!(
                r#"mutation {{ create_GroupMember(input: {{ run_id: "{run_id}", expected_total: {expected}, kind: "{kind}", value: "{value}" }}) {{ _docID }} }}"#
            ))
            .await
            .has_errors());
    }
    let task = ResolvedTask {
        emit_outcome: false,
        task_id: "group-task".to_string(),
        ..resolved_task("{{ group.correlation_value }} {{ group.count }}")
    };
    let trigger = ResolvedEventTrigger {
        event_source_id: "source".into(),
        fire_mode: gents_documents::automation::EventTriggerFireMode::PerGroup,
        correlation_field: Some("run_id".into()),
        expected_count_field: Some("expected_total".into()),
        filter: Some(r#"{ kind: { _eq: "include" } }"#.into()),
        ..resolved_event_trigger("group-trigger", "GroupMember", task)
    };
    let snapshot = configured_event_snapshot(
        node,
        1,
        RapidHashMap::from_iter([("group-trigger".to_string(), trigger)]),
    )
    .await;
    let (_tx, rx) = watch::channel(snapshot.clone());
    let mut source = EventSource::new(rx, node.clone(), CancellationToken::new());
    source.reconcile_subscriptions(snapshot.as_ref()).await;
    let intent = nuclei::time::timeout(STALL_CEILING, source.next_fire())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(intent.correlation.as_deref(), Some("run-a"));
    assert_eq!(intent.event_vars["correlation"], "run-a");
    let group = intent.group_vars.expect("group scope");
    assert_eq!(group["count"], 2);
    assert_eq!(group["complete"], true);
    let docs = group["docs"].as_array().unwrap();
    assert_eq!(docs.len(), 2);
    assert!(docs.iter().all(|doc| doc["kind"] == "include"));
    let doc_ids = docs
        .iter()
        .map(|doc| doc["_docID"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert!(doc_ids.windows(2).all(|pair| pair[0] < pair[1]));

    // per_group_timeout_uses_durable_first_seen_clock
    node.add_collection("type DurableGroupMember { run_id: String value: String }")
        .await
        .unwrap();
    assert!(!node
        .execute(r#"mutation { create_DurableGroupMember(input: { run_id: "run-old", value: "partial" }) { _docID } }"#)
        .await
        .has_errors());
    let trigger = ResolvedEventTrigger {
        fire_mode: gents_documents::automation::EventTriggerFireMode::PerGroup,
        correlation_field: Some("run_id".into()),
        expected_count: Some(2),
        group_timeout_secs: Some(60),
        group_min_count: 1,
        ..resolved_event_trigger(
            "durable-group-trigger",
            "DurableGroupMember",
            resolved_task("{{ group.correlation_value }} {{ group.complete }}"),
        )
    };
    let snapshot = configured_event_snapshot(
        node,
        1,
        RapidHashMap::from_iter([("durable-group-trigger".to_string(), trigger)]),
    )
    .await;
    let trigger = snapshot.active_event_triggers()["durable-group-trigger"].clone();
    let (group_key, consumer_config_key) =
        EventSource::group_state_keys(owner, &trigger, "run-old");
    let state = gents_protocol::event_delivery::EventGroupState {
        group_key,
        node_did: owner.to_owned(),
        consumer: gents_protocol::event_delivery::EventConsumer::Trigger {
            trigger_id: trigger.trigger_id.clone(),
        },
        correlation: "run-old".into(),
        consumer_config_key,
        first_seen_at: (Utc::now() - ChronoDuration::seconds(120))
            .to_rfc3339_opts(SecondsFormat::Millis, true),
        quiesced_at: None,
        quiesced_reason: None,
    };
    let agent_did = configured_event_agent(owner).agent_did.clone();
    fixture_agent_access(node, FIXTURE_AGENT_NONCE)
        .transact_write("test.durable_group_clock", |txn| {
            let (state, agent_did) = (&state, &agent_did);
            Box::pin(async move {
                let (parent, _) = gents_documents::read_desired_state_record_in_txn(
                    txn,
                    gents_store::collection::Collection::Agent,
                    owner,
                    agent_did,
                )
                .await?
                .ok_or_else(|| anyhow::anyhow!("fixture Agent is unavailable"))?;
                let created = txn
                    .execute_with_variables(
                        "mutation($input:EventGroupStateMutationInputArg!){create_EventGroupState(input:$input){_docID}}",
                        &serde_json::json!({"input": state}),
                    )
                    .await?;
                let doc = gents_store::graphql::created_doc_id(&created, "EventGroupState")?;
                txn.add_resource_relationship("EventGroupState", &doc, "parent", "agents", &parent)
                    .await?;
                Ok::<_, anyhow::Error>(())
            })
        })
        .await
        .unwrap();
    let (_tx, rx) = watch::channel(snapshot.clone());
    let mut source = EventSource::new(rx, node.clone(), CancellationToken::new());
    source.reconcile_subscriptions(snapshot.as_ref()).await;
    let intent = nuclei::time::timeout(STALL_CEILING, source.next_fire())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(intent.correlation.as_deref(), Some("run-old"));
    assert_eq!(intent.group_vars.as_ref().unwrap()["complete"], false);
}

async fn scenario_deferred_correlation_and_fingerprint(node: &Arc<defra_node::Node>) {
    // correlation_populated_after_create_remains_eligible_for_delivery
    node.add_collection("type DeferredCorrelationMember { run_id: String @index value: String }")
        .await
        .unwrap();
    assert!(!node
        .execute(r#"mutation { create_DeferredCorrelationMember(input: { value: "created-first" }) { _docID } }"#)
        .await
        .has_errors());
    let lookup = node
        .execute(r#"query { DeferredCorrelationMember { _docID } }"#)
        .await;
    let doc_id = lookup.data.as_ref().unwrap()["DeferredCorrelationMember"][0]["_docID"]
        .as_str()
        .unwrap()
        .to_string();
    let trigger = ResolvedEventTrigger {
        correlation_field: Some("run_id".into()),
        ..resolved_event_trigger(
            "deferred-correlation-trigger",
            "DeferredCorrelationMember",
            resolved_task("{{ event.correlation }}"),
        )
    };
    let snapshot = configured_event_snapshot(
        node,
        1,
        RapidHashMap::from_iter([("deferred-correlation-trigger".to_string(), trigger)]),
    )
    .await;
    let (_tx, rx) = watch::channel(snapshot.clone());
    let mut source = EventSource::new(rx, node.clone(), CancellationToken::new());
    source.deferrals =
        crate::triggers::engine::deferred_delivery::DeferralWatch::new(Duration::ZERO);
    source.reconcile_subscriptions(snapshot.as_ref()).await;
    assert!(source.conformance_rescan().await.is_none());
    assert_eq!(source.deferrals.stuck(), 1);
    assert!(!node
        .execute(&format!(
            r#"mutation {{ update_DeferredCorrelationMember(docID: "{}", input: {{ run_id: "run-late" }}) {{ _docID }} }}"#,
            escape_graphql_string(&doc_id),
        ))
        .await
        .has_errors());
    let intent = nuclei::time::timeout(STALL_CEILING, source.next_fire())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(intent.correlation.as_deref(), Some("run-late"));
    assert_eq!(intent.event_vars["source_doc_id"], doc_id);
    assert_eq!(source.deferrals.pending(), 0);

    // startup_seed_defers_only_the_incomplete_trigger_on_a_shared_document
    node.add_collection(
        "type SeededMixedCorrelationMember { run_id: String @index value: String }",
    )
    .await
    .unwrap();
    assert!(!node
        .execute(r#"mutation { create_SeededMixedCorrelationMember(input: { value: "pre-existing" }) { _docID } }"#)
        .await
        .has_errors());
    let lookup = node
        .execute(r#"query { SeededMixedCorrelationMember { _docID } }"#)
        .await;
    let doc_id = lookup.data.as_ref().unwrap()["SeededMixedCorrelationMember"][0]["_docID"]
        .as_str()
        .unwrap()
        .to_string();
    let ready = resolved_event_trigger(
        "trigger-a-ready",
        "SeededMixedCorrelationMember",
        resolved_task("ready"),
    );
    let pending = ResolvedEventTrigger {
        correlation_field: Some("run_id".into()),
        ..resolved_event_trigger(
            "trigger-z-pending",
            "SeededMixedCorrelationMember",
            resolved_task("{{ event.correlation }}"),
        )
    };
    let snapshot = configured_event_snapshot(
        node,
        1,
        RapidHashMap::from_iter([
            (ready.trigger_id.clone(), ready),
            (pending.trigger_id.clone(), pending),
        ]),
    )
    .await;
    let (_tx, rx) = watch::channel(snapshot.clone());
    let mut source = EventSource::new(rx, node.clone(), CancellationToken::new());
    source.reconcile_subscriptions(snapshot.as_ref()).await;
    assert!(!node
        .execute(&format!(
            r#"mutation {{ update_SeededMixedCorrelationMember(docID: "{}", input: {{ run_id: "run-seeded-late" }}) {{ _docID }} }}"#,
            escape_graphql_string(&doc_id),
        ))
        .await
        .has_errors());
    let intent = nuclei::time::timeout(STALL_CEILING, source.next_fire())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(intent.trigger_id.as_deref(), Some("trigger-z-pending"));
    assert_eq!(intent.correlation.as_deref(), Some("run-seeded-late"));

    // generation_bump_recovers_only_when_group_membership_definition_changes
    node.add_collection("type RecoveryFingerprintMember { run_id: String kind: String }")
        .await
        .unwrap();
    let trigger = ResolvedEventTrigger {
        fire_mode: gents_documents::automation::EventTriggerFireMode::PerGroup,
        correlation_field: Some("run_id".into()),
        expected_count: Some(2),
        ..resolved_event_trigger(
            "fingerprint-trigger",
            "RecoveryFingerprintMember",
            resolved_task("first prompt"),
        )
    };
    let second_trigger = ResolvedEventTrigger {
        trigger_id: "fingerprint-trigger-2".into(),
        ..trigger.clone()
    };
    let snap1 = snapshot_with_event_triggers(
        1,
        RapidHashMap::from_iter([
            ("fingerprint-trigger".to_string(), trigger.clone()),
            ("fingerprint-trigger-2".to_string(), second_trigger.clone()),
        ]),
    );
    let (_tx, rx) = watch::channel(snap1.clone());
    let mut source = EventSource::new(rx, node.clone(), CancellationToken::new());
    source.reconcile_subscriptions(snap1.as_ref()).await;
    assert_eq!(source.group_recovery_page_query_count(), 1);
    let mut task_only = trigger.clone();
    task_only.task.prompt_template = "second prompt".into();
    let snap2 = snapshot_with_event_triggers(
        2,
        RapidHashMap::from_iter([
            ("fingerprint-trigger".to_string(), task_only),
            ("fingerprint-trigger-2".to_string(), second_trigger.clone()),
        ]),
    );
    source.reconcile_subscriptions(snap2.as_ref()).await;
    assert_eq!(source.group_recovery_page_query_count(), 1);
    let mut membership = trigger;
    membership.filter = Some(r#"{ kind: { _eq: "include" } }"#.into());
    let snap3 = snapshot_with_event_triggers(
        3,
        RapidHashMap::from_iter([
            ("fingerprint-trigger".to_string(), membership),
            ("fingerprint-trigger-2".to_string(), second_trigger),
        ]),
    );
    source.reconcile_subscriptions(snap3.as_ref()).await;
    assert_eq!(source.group_recovery_page_query_count(), 2);
}

#[nuclei::test]
async fn event_source_group_recovery_and_deferred_correlation_scenarios() {
    let node_db = configured_event_node().await;
    let node = node_db.node.clone();
    let owner = node_db.node_identity.did().to_owned();
    scenario_per_group_recovery_and_timeout(&node, &owner).await;
    scenario_deferred_correlation_and_fingerprint(&node).await;
    node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn generated_sibling_delivery_case_preserves_pending_correlation() {
    use gents_lean_vocab::families::event_delivery_event_source_siblings as family;
    let node_db = configured_event_node().await;
    let node = node_db.node.clone();
    for (index, case) in family::cases::<String>().into_iter().enumerate() {
        let input = &case.input;
        let ready_key = &input.document;
        let pending_key = input
            .pre
            .subscription_queue
            .iter()
            .find(|key| &key.raw != ready_key)
            .expect("pending sibling input");
        let (ready_id, logical_doc) = ready_key.split_once(':').expect("ready delivery identity");
        let (pending_id, pending_doc) = pending_key
            .raw
            .split_once(':')
            .expect("pending delivery identity");
        assert_eq!(
            logical_doc, pending_doc,
            "siblings must share one physical source row"
        );
        let collection = format!("MixedCorrelationMember{index}");
        node.add_collection(&format!(
            "type {collection} {{ run_id: String @index value: String }}"
        ))
        .await
        .expect("mixed correlation source schema");
        let ready_tid = format!("{ready_id}-{index}");
        let pending_tid = format!("{pending_id}-{index}");
        let ready = resolved_event_trigger(&ready_tid, &collection, resolved_task("ready"));
        let pending = ResolvedEventTrigger {
            correlation_field: Some("run_id".into()),
            ..resolved_event_trigger(
                &pending_tid,
                &collection,
                resolved_task("{{ event.correlation }}"),
            )
        };
        let snapshot = configured_event_snapshot(
            &node,
            1,
            RapidHashMap::from_iter([
                (ready.trigger_id.clone(), ready),
                (pending.trigger_id.clone(), pending),
            ]),
        )
        .await;
        let (_tx, rx) = watch::channel(snapshot.clone());
        let mut source = EventSource::new(rx, node.clone(), CancellationToken::new());
        source.reconcile_subscriptions(snapshot.as_ref()).await;
        let response = node
            .execute(&format!(
                r#"mutation {{ create_{collection}(input: {{ value: "created-first" }}) {{ _docID }} }}"#
            ))
            .await;
        assert!(!response.has_errors(), "{:#?}", response.errors);
        let lookup = node
            .execute(&format!(r#"query {{ {collection} {{ _docID }} }}"#))
            .await;
        let doc_id = lookup.data.as_ref().unwrap()[&collection][0]["_docID"]
            .as_str()
            .expect("created document id")
            .to_string();
        let first = nuclei::time::timeout(STALL_CEILING, source.next_fire())
            .await
            .expect("ready sibling delivery timed out")
            .expect("ready sibling must not be blocked by missing correlation");
        assert_eq!(first.event_vars["source_doc_id"], doc_id);
        let first_tid = first.trigger_id.as_deref().expect("ready trigger");
        let logical_first = first_tid
            .strip_suffix(&format!("-{index}"))
            .unwrap_or(first_tid);
        let observed_ready = format!("{logical_first}:{logical_doc}");
        let result = admit_observed_event(&node, &first).await;
        (first.on_result)(result);
        let response = node
            .execute(&format!(
                r#"mutation {{ update_{collection}(docID: "{}", input: {{ run_id: "run-late" }}) {{ _docID }} }}"#,
                escape_graphql_string(&doc_id),
            ))
            .await;
        assert!(!response.has_errors(), "{:#?}", response.errors);
        let second = nuclei::time::timeout(STALL_CEILING, source.next_fire())
            .await
            .expect("deferred sibling delivery timed out")
            .expect("deferred sibling must become eligible when correlation arrives");
        assert_eq!(second.event_vars["source_doc_id"], doc_id);
        let second_tid = second.trigger_id.as_deref().expect("pending trigger");
        let logical_second = second_tid
            .strip_suffix(&format!("-{index}"))
            .unwrap_or(second_tid);
        let observed_pending = format!("{logical_second}:{logical_doc}");
        case.check(family::SiblingObservation {
            handled: vec![observed_ready],
            pending: vec![observed_pending],
        });
        assert_eq!(second.correlation.as_deref(), Some("run-late"));
    }
}

#[nuclei::test]
async fn group_evaluation_matches_the_lean_group_model() {
    let node_db = configured_event_node().await;
    let node = node_db.node.clone();
    for (index, case) in gents_lean_vocab::families::event_delivery_group_evaluation::cases()
        .into_iter()
        .enumerate()
    {
        let collection = format!("QuiescedGroupMember{index}");
        let trigger_id = format!("quiesced-group-trigger-{index}");
        let run_id = format!("run-group-{index}");
        node.add_collection(&format!(
            "type {collection} {{ run_id: String @index value: String }}"
        ))
        .await
        .expect("quiesced group source schema");
        for value in 0..case.input.members {
            let response = node
                .execute(&format!(
                    r#"mutation {{ create_{collection}(input: {{ run_id: "{run_id}", value: "{value}" }}) {{ _docID }} }}"#,
                ))
                .await;
            assert!(!response.has_errors(), "{:#?}", response.errors);
        }
        let trigger = ResolvedEventTrigger {
            fire_mode: gents_documents::automation::EventTriggerFireMode::PerGroup,
            correlation_field: Some("run_id".into()),
            expected_count: Some(case.input.expected as usize),
            ..resolved_event_trigger(&trigger_id, &collection, resolved_task("{{ group.count }}"))
        };
        let snapshot = configured_event_snapshot(
            &node,
            1,
            RapidHashMap::from_iter([(trigger_id.clone(), trigger)]),
        )
        .await;
        let (_tx, rx) = watch::channel(snapshot.clone());
        let mut first_source = EventSource::new(rx, node.clone(), CancellationToken::new());
        first_source
            .reconcile_subscriptions(snapshot.as_ref())
            .await;
        let reads_on_start = first_source.group_membership_query_count() as u64;
        drop(first_source);
        let response = node
            .execute(&format!(
                r#"query {{ EventGroupState(filter: {{ correlation: {{ _eq: "{run_id}" }} }}, limit: 2) {{ quiesced_at quiesced_reason }} }}"#
            ))
            .await;
        assert!(!response.has_errors(), "{:#?}", response.errors);
        let rows = response.data.as_ref().unwrap()["EventGroupState"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert!(rows.len() <= 1, "{rows:?}");
        let row = rows.first();
        let quiesced = row.is_some_and(|row| !row["quiesced_at"].is_null());
        let reason = row
            .and_then(|row| row["quiesced_reason"].as_str())
            .map(|reason| {
                if reason.contains("exceeds expected count") {
                    "exceeds_expected_count".to_string()
                } else {
                    reason.to_string()
                }
            });
        let (_tx, rx) = watch::channel(snapshot.clone());
        let mut restarted_source = EventSource::new(rx, node.clone(), CancellationToken::new());
        restarted_source
            .reconcile_subscriptions(snapshot.as_ref())
            .await;
        case.check(
            gents_lean_vocab::families::event_delivery_group_evaluation::GroupEvaluationOutput {
                quiesced,
                reason,
                reads_on_start,
                reads_after_restart: restarted_source.group_membership_query_count() as u64,
            },
        );
    }
}

#[test]
fn group_state_identity_changes_only_with_membership_definition() {
    let task = resolved_task("first prompt");
    let mut trigger = ResolvedEventTrigger {
        fire_mode: gents_documents::automation::EventTriggerFireMode::PerGroup,
        correlation_field: Some("run_id".into()),
        expected_count: Some(2),
        ..resolved_event_trigger("group-trigger", "GroupMember", task)
    };
    let initial =
        EventSource::group_state_keys(gents_store::test_support::PIN_FIXED_DID, &trigger, "run-a");
    trigger.task.prompt_template = "changed prompt".into();
    trigger.expected_count = Some(3);
    assert_eq!(
        EventSource::group_state_keys(gents_store::test_support::PIN_FIXED_DID, &trigger, "run-a"),
        initial,
        "task and policy changes must not restart a group's first-seen clock",
    );
    trigger.filter = Some(r#"{ kind: { _eq: "include" } }"#.into());
    assert_ne!(
        EventSource::group_state_keys(gents_store::test_support::PIN_FIXED_DID, &trigger, "run-a"),
        initial,
        "membership filter changes must use fresh recovery state",
    );
}

#[test]
fn source_fields_query_refuses_a_hostile_collection_name() {
    for hostile in [
        r#"Job") { fields { name } } __schema { types { name } } x: __type(name: "Job"#,
        "Job\" } } # ",
        "__Type",
        "Job Other",
    ] {
        crate::triggers::engine::event_source::source_fields_query(hostile)
            .expect_err(&format!("{hostile:?} must be refused"));
    }
    let query =
        crate::triggers::engine::event_source::source_fields_query("Job").expect("a plain name");
    assert!(query.contains(r#"__type(name: "Job")"#), "{query}");
}

#[nuclei::test]
async fn event_source_scopes_subscription_and_keeps_durable_ready_false_on_filtered_updates() {
    let db = configured_event_node().await;
    let node = &db.node;
    node.add_collection("type WatchedEvent { value: String }")
        .await
        .unwrap();
    node.add_collection("type UnrelatedEvent { value: String }")
        .await
        .unwrap();
    let watched_id = node
        .get_collection("WatchedEvent")
        .unwrap()
        .expect("WatchedEvent schema")
        .collection_id;
    let unrelated_id = node
        .get_collection("UnrelatedEvent")
        .unwrap()
        .expect("UnrelatedEvent schema")
        .collection_id;

    let trigger = resolved_event_trigger(
        "trigger-watched",
        "WatchedEvent",
        ResolvedTask {
            emit_outcome: false,
            ..resolved_task("go")
        },
    );
    let snapshot = configured_event_snapshot(
        node,
        1,
        RapidHashMap::from_iter([("trigger-watched".to_string(), trigger)]),
    )
    .await;
    let (_tx, rx) = watch::channel(snapshot.clone());
    let subs = Arc::new(MockUpdateSubscriptionSource::new());
    let mut source = EventSource::with_subscription_source(
        subs.clone(),
        rx,
        node.clone(),
        CancellationToken::new(),
    );
    source.reconcile_subscriptions(snapshot.as_ref()).await;

    // Initial reconcile marks ready collections dirty; draining next_durable_fire clears both.
    assert_eq!(source.dirty_collection_names(), vec!["WatchedEvent"]);
    assert!(source.conformance_rescan().await.is_none());
    assert!(!source.is_durable_ready());
    assert!(source.dirty_collection_names().is_empty());

    // An unrelated collection update is filtered by ChangeSubscription and never wakes durable_ready.
    subs.publish_update(unrelated_id.clone(), "doc-unrelated");
    // An empty doc_id on a watched collection is delivered by ChangeSubscription, but ignored.
    subs.publish_update(watched_id.clone(), "");
    assert!(nuclei::time::timeout(
        Duration::from_millis(200),
        source.conformance_notification()
    )
    .await
    .expect("empty doc_id update reaches ChangeSubscription")
    .is_none());
    assert!(!source.is_durable_ready());
    assert!(source.dirty_collection_names().is_empty());

    // A real document write on the watched collection marks only WatchedEvent dirty and wakes.
    let resp = node
        .execute(r#"mutation { add_WatchedEvent(input: { value: "hi" }) { _docID } }"#)
        .await;
    assert!(!resp.has_errors(), "{:?}", resp.errors);
    let doc_id = resp.data.unwrap()["add_WatchedEvent"][0]["_docID"]
        .as_str()
        .unwrap()
        .to_owned();
    subs.publish_update(watched_id, doc_id);
    let intent = nuclei::time::timeout(STALL_CEILING, source.conformance_notification())
        .await
        .expect("watched update must deliver")
        .expect("watched intent");
    assert_eq!(intent.trigger_id.as_deref(), Some("trigger-watched"));
    assert_eq!(source.dirty_collection_names(), vec!["WatchedEvent"]);
    let result = admit_observed_event(node, &intent).await;
    (intent.on_result)(result);
}

#[path = "event_source/resumed_goal.rs"]
mod resumed_goal;

#[path = "event_source/unacknowledged.rs"]
mod unacknowledged;

struct HeldNotifications {
    transport: MockUpdateSubscriptionSource,
    node_updates: Subscription,
    held: RapidHashMap<String, Message>,
}

impl HeldNotifications {
    fn new(node: &defra_node::Node) -> Self {
        Self {
            transport: MockUpdateSubscriptionSource::new(),
            node_updates: node.subscribe(&[EventName::Update]),
            held: RapidHashMap::default(),
        }
    }

    async fn hold(&mut self, doc_id: &str, document: &str) {
        let notification = nuclei::time::timeout(STALL_CEILING, async {
            loop {
                let message = self
                    .node_updates
                    .recv()
                    .await
                    .expect("the node's update stream stays open");
                if message
                    .as_update()
                    .is_some_and(|update| update.doc_id == doc_id)
                {
                    return message;
                }
            }
        })
        .await
        .expect("the database publishes a notification for the committed document");
        self.held.insert(document.to_owned(), notification);
    }

    fn deliver(&self, document: &str) {
        self.transport.publish_message(self.held[document].clone());
    }

    fn lose(&mut self, document: &str) {
        self.held
            .remove(document)
            .expect("only a held notification can be lost");
    }
}

#[nuclei::test]
async fn generated_event_source_convergence_reaches_fixed_point() {
    let db = configured_event_node().await;
    let node = db.node.clone();
    for (index, case) in
        gents_lean_vocab::families::event_delivery_event_source_convergence::cases::<String>()
            .into_iter()
            .enumerate()
    {
        let raw = |docs: &[gents_lean_vocab::families::event_delivery_event_source_convergence::DocId]| {
            docs.iter().map(|doc| doc.raw.clone()).collect::<Vec<_>>()
        };
        assert_eq!(
            raw(&case.input.initial_world.processed_set),
            raw(&case.input.initial_world.persistent_set)
        );
        assert!(case.input.initial_world.subscription_queue.is_empty());
        assert!(case.input.initial_world.handled.is_empty());
        let collection = format!("ConvergenceDocument{index}");
        let trigger_id = format!("convergence-trigger-{index}");
        node.add_collection(&format!(
            "type {collection} {{ external_id: String payload: String }}"
        ))
        .await
        .unwrap();
        let mut physical = RapidHashMap::default();
        for seeded in &case.input.initial_world.persistent_set {
            let name = escape_graphql_string(&seeded.raw);
            let created = node
                .execute(&format!(
                    "mutation {{ create_{collection}(input: {{ external_id: \"{name}\" }}) {{ _docID }} }}"
                ))
                .await;
            assert!(!created.has_errors(), "{:?}", created.errors);
            let found = node
                .execute(&format!(
                    "query {{ {collection}(filter: {{ external_id: {{ _eq: \"{name}\" }} }}) {{ _docID }} }}"
                ))
                .await;
            let id = found.data.as_ref().unwrap()[&collection][0]["_docID"]
                .as_str()
                .unwrap()
                .to_string();
            physical.insert(id, seeded.raw.clone());
        }
        let trigger = resolved_event_trigger(&trigger_id, &collection, resolved_task("handle"));
        let snapshot =
            configured_event_snapshot(&node, 1, RapidHashMap::from_iter([(trigger_id, trigger)]))
                .await;
        let mut notifications = HeldNotifications::new(&node);
        let transport = Arc::new(notifications.transport.clone());
        let (_tx, rx) = watch::channel(snapshot.clone());
        let mut source = EventSource::with_subscription_source(
            transport.clone(),
            rx,
            node.clone(),
            CancellationToken::new(),
        );
        source.reconcile_subscriptions(snapshot.as_ref()).await;
        let mut offered = Vec::new();
        let mut attempts = Vec::new();
        let mut handled = Vec::new();
        for action in &case.input.actions {
            match action.kind.as_str() {
                "persist" => {
                    let result = fixture_agent_access(&node, FIXTURE_AGENT_NONCE)
                        .write(
                            "test.convergence.persist",
                            &format!(
                                "mutation {{ create_{collection}(input: {{ external_id: \"{}\" }}) {{ _docID }} }}",
                                escape_graphql_string(&action.document)
                            ),
                        )
                        .await
                        .unwrap();
                    let id = gents_store::graphql::created_doc_id(&result, &collection).unwrap();
                    notifications.hold(&id, &action.document).await;
                    physical.insert(id, action.document.clone());
                }
                "notify" => {
                    notifications.deliver(&action.document);
                    if let Some(intent) = source.conformance_notification().await {
                        attempts.push(
                            physical
                                .get(intent.event_vars["source_doc_id"].as_str().unwrap())
                                .unwrap()
                                .clone(),
                        );
                        offered.push(intent);
                    }
                }
                "drop" => notifications.lose(&action.document),
                "rescan" => {
                    if let Some(intent) = source.conformance_rescan().await {
                        attempts.push(
                            physical
                                .get(intent.event_vars["source_doc_id"].as_str().unwrap())
                                .unwrap()
                                .clone(),
                        );
                        offered.push(intent);
                    }
                }
                "deliver" => {
                    let intent = offered.remove(0);
                    assert_eq!(
                        physical
                            .get(intent.event_vars["source_doc_id"].as_str().unwrap())
                            .unwrap(),
                        &action.document
                    );
                    drop(intent);
                    drop(source);
                    let (_replacement_tx, replacement_rx) = watch::channel(snapshot.clone());
                    source = EventSource::with_subscription_source(
                        transport.clone(),
                        replacement_rx,
                        node.clone(),
                        CancellationToken::new(),
                    );
                    source.reconcile_subscriptions(snapshot.as_ref()).await;
                }
                "handle" => {
                    let intent = offered.remove(0);
                    let id = intent.event_vars["source_doc_id"].as_str().unwrap();
                    let observed = physical.get(id).unwrap().clone();
                    assert_eq!(observed, action.document);
                    handled.insert(0, observed);
                    let result = admit_observed_event(&node, &intent).await;
                    (intent.on_result)(result);
                }
                "update" => {
                    let id = physical
                        .iter()
                        .find(|(_, name)| *name == &action.document)
                        .map(|(id, _)| id.clone())
                        .unwrap();
                    fixture_agent_access(&node, FIXTURE_AGENT_NONCE)
                        .write(
                            "test.convergence.update",
                            &format!(
                                "mutation {{ update_{collection}(docID: \"{}\", input: {{ payload: \"updated\" }}) {{ _docID }} }}",
                                escape_graphql_string(&id)
                            ),
                        )
                        .await
                        .unwrap();
                }
                other => panic!("unsupported trace action {other}"),
            }
        }
        let repeated = source.conformance_rescan().await;
        let fixed = repeated.is_none();
        if let Some(intent) = repeated {
            offered.push(intent);
        }
        let offered_after = offered
            .iter()
            .map(|intent| {
                physical
                    .get(intent.event_vars["source_doc_id"].as_str().unwrap())
                    .unwrap()
                    .clone()
            })
            .collect();
        case.check(Some(
            gents_lean_vocab::families::event_delivery_event_source_convergence::ConvergenceObservation {
                offered: attempts,
                handled,
                offered_after,
                status: if fixed { "fixed_point" } else { "pending" }.into(),
            },
        ));
    }
}

#[nuclei::test]
async fn event_source_captures_float_and_scalar_fields_into_trigger_context() {
    let db = configured_event_node().await;
    let node = &db.node;
    add_webhook_collection(
        node,
        "DetectorPacket",
        "packet_id: String ambient: Float delta: Float zero: Float count: Int calibrated: Boolean note: String",
    )
    .await;

    let task = ResolvedTask {
        emit_outcome: false,
        task_id: "task-score-new-packets".to_string(),
        ..resolved_task("score packet {{ doc.packet_id }}")
    };
    let trigger = resolved_event_trigger("score-new-packets", "DetectorPacket", task);
    let base_snapshot = configured_event_snapshot(
        node,
        1,
        RapidHashMap::from_iter([("score-new-packets".to_string(), trigger)]),
    )
    .await;

    let agent_did = base_snapshot.default_agent_did.clone();
    let surface_config = AgentToolSurfaceConfig::from_selection(
        "detector",
        gents_session::surface_root::ResolvedToolSelection {
            plugin_tools: vec![gents_documents::PluginToolRef {
                tool_calls: false,
                plugin: "rail/axle_scorer".into(),
                digest: None,
                input_fields: [
                    "packet_id",
                    "ambient",
                    "delta",
                    "zero",
                    "count",
                    "calibrated",
                    "note",
                ]
                .into_iter()
                .map(|field| gents_documents::WriteToolField {
                    name: field.into(),
                    required: false,
                    fill: Some(gents_documents::WriteToolFieldFill::SourceField(
                        field.into(),
                    )),
                })
                .collect(),
                job: None,
            }],
            ..Default::default()
        },
        &gents_tools::surface::ToolCeiling::meta_only(),
        Vec::new(),
    )
    .unwrap();
    let tool_surface = Arc::new(
        surface_config.resolve_with_agent_tools_for_runtime_availability(
            gents_tools::surface::RuntimeToolAvailability::for_mcp_presence(false),
            gents_documents::AgentToolConfig::default(),
        ),
    );
    let mut snapshot = (*base_snapshot).clone();
    snapshot.tool_surfaces.insert(agent_did, tool_surface);
    let snapshot = Arc::new(snapshot);

    let (_tx, rx) = watch::channel(snapshot.clone());
    let cancel = CancellationToken::new();
    let (mut source, mut listen_rx) =
        event_source_with_listen_signal(rx, node.clone(), cancel.clone());
    source.reconcile_subscriptions(snapshot.as_ref()).await;

    let writer_node = node.clone();
    let writer = nuclei::spawn(async move {
        listen_rx.wait_for(|&c| c >= 1).await.unwrap();
        gents_store::config_client::ConfigAccess::write_local(
            &writer_node,
            "test.detector_packet.create",
            r#"mutation {
                create_DetectorPacket(input: {
                    packet_id: "pkt-1",
                    ambient: 12.5,
                    delta: -4.25,
                    zero: 0.0,
                    count: 42,
                    calibrated: true
                }) { _docID }
            }"#,
        )
        .await
    });

    let intent = nuclei::time::timeout(STALL_CEILING, source.next_fire())
        .await
        .unwrap()
        .unwrap();
    writer.await.unwrap();
    assert_eq!(intent.trigger_id.as_deref(), Some("score-new-packets"));
    let context = gents_session::request::lifecycle::TriggerExecutionContext::parse(
        intent.trigger_context.as_deref(),
    )
    .unwrap();
    assert_eq!(
        context.source_fields.get("packet_id").map(String::as_str),
        Some("pkt-1")
    );
    assert_eq!(
        context.source_fields.get("ambient").map(String::as_str),
        Some("12.5")
    );
    assert_eq!(
        context.source_fields.get("delta").map(String::as_str),
        Some("-4.25")
    );
    assert_eq!(
        context.source_fields.get("zero").map(String::as_str),
        Some("0")
    );
    assert_eq!(
        context.source_fields.get("count").map(String::as_str),
        Some("42")
    );
    assert_eq!(
        context.source_fields.get("calibrated").map(String::as_str),
        Some("true")
    );
    assert!(
        !context.source_fields.contains_key("note"),
        "null optional field must stay unset: {:?}",
        context.source_fields
    );
    cancel.cancel();
}

async fn wait_for_trigger_state<F>(
    node: &defra_node::Node,
    owner_did: &str,
    id: &str,
    what: &str,
    predicate: F,
) -> serde_json::Value
where
    F: Fn(&serde_json::Value) -> bool,
{
    gents_store::test_support::read_when_changed(node, "Trigger", what, async || {
        let trigger = observed_trigger(node, owner_did, id).await;
        if predicate(&trigger) {
            Ok(trigger)
        } else {
            Err(trigger)
        }
    })
    .await
}

struct EventBurstHarness {
    _db: gents_store::test_support::TestStore,
    node: Arc<defra_node::Node>,
    owner: String,
    snapshot_tx: watch::Sender<Arc<ActiveRuntimeSnapshot>>,
    source: EventSource,
    engine: TriggerEngine,
    listen_rx: watch::Receiver<usize>,
    cancel: CancellationToken,
}

async fn start_event_burst_harness(
    collection: &str,
    trigger_id: &str,
    task_id: &str,
    max_fires_per_hour: u32,
) -> EventBurstHarness {
    let db = configured_event_node().await;
    let node = db.node.clone();
    let owner = db.node_identity.did().to_owned();
    add_webhook_collection(&node, collection, "seq: Int payload: String").await;
    let task = ResolvedTask {
        emit_outcome: false,
        task_id: task_id.to_owned(),
        ..resolved_task("process item {{ doc.seq }}")
    };
    let mut trigger = resolved_event_trigger(trigger_id, collection, task);
    trigger.concurrency = ConcurrencyMode::Parallel;
    trigger.max_fires_per_hour = max_fires_per_hour;
    let snapshot = configured_event_snapshot(
        &node,
        1,
        RapidHashMap::from_iter([(trigger_id.to_owned(), trigger)]),
    )
    .await;
    let (snapshot_tx, rx) = watch::channel(snapshot.clone());
    let cancel = CancellationToken::new();
    let (mut source, listen_rx) =
        event_source_with_listen_signal(rx.clone(), node.clone(), cancel.clone());
    source.reconcile_subscriptions(snapshot.as_ref()).await;
    let materializer = Arc::new(ProductionMaterializer::new(node.clone(), rx.clone()));
    let engine = TriggerEngine::new(rx, materializer);
    EventBurstHarness {
        _db: db,
        node,
        owner,
        snapshot_tx,
        source,
        engine,
        listen_rx,
        cancel,
    }
}

fn spawn_concurrent_burst_inserts(
    node: Arc<defra_node::Node>,
    mut listen_rx: watch::Receiver<usize>,
    collection: &'static str,
    count: usize,
) -> nuclei::Task<()> {
    nuclei::spawn(async move {
        listen_rx
            .wait_for(|&c| c >= 1)
            .await
            .expect("event source subscribed");
        let results = futures::future::join_all((0..count).map(|seq| {
            let n = node.clone();
            async move {
                gents_store::config_client::ConfigAccess::write_local(
                    &n,
                    "test.burst_item.create",
                    &format!(
                        r#"mutation {{ create_{collection}(input: {{ seq: {seq}, payload: "p-{seq}" }}) {{ _docID }} }}"#
                    ),
                )
                .await
            }
        }))
        .await;
        for result in results {
            result.expect("insert burst source document");
        }
    })
}

#[nuclei::test]
async fn event_source_burst_materializes_all_documents_without_conflicts() {
    use gents_protocol::document_query::{
        fields::agent_request as req_fields, fields::trigger_fire as fire_fields, Filter, Query,
        Selection,
    };

    let mut harness = start_event_burst_harness(
        "BurstItem",
        "trigger-burst-item",
        "task-burst-item",
        gents_documents::DEFAULT_MAX_FIRES_PER_HOUR,
    )
    .await;
    let writer =
        spawn_concurrent_burst_inserts(harness.node.clone(), harness.listen_rx, "BurstItem", 10);

    for idx in 0..10 {
        let intent = nuclei::time::timeout(STALL_CEILING, harness.source.next_fire())
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for burst fire {idx}"))
            .unwrap_or_else(|| panic!("event source ended before burst fire {idx}"));
        let result = harness.engine.dispatch(intent).await;
        assert!(
            matches!(result, FireResult::Fired { .. }),
            "burst fire {idx} must materialize without conflict, got: {result:?}"
        );
    }
    writer.await;

    let agent_access = fixture_agent_access(&harness.node, FIXTURE_AGENT_NONCE);
    let fires_query = Query::select(Selection::new().field(fire_fields::FIRE_KEY))
        .filter(Filter::eq(fire_fields::TRIGGER_ID, "trigger-burst-item"))
        .render();
    let fires = agent_access
        .read(&fires_query)
        .await
        .expect("query TriggerFire");
    assert_eq!(
        fires["data"]["TriggerFire"]
            .as_array()
            .expect("TriggerFire rows")
            .len(),
        10
    );
    let requests_query = Query::select(Selection::new().field(req_fields::REQUEST_ID))
        .filter(Filter::eq(
            req_fields::CAUSED_BY_TRIGGER_ID,
            "trigger-burst-item",
        ))
        .render();
    let requests = agent_access
        .read(&requests_query)
        .await
        .expect("query AgentRequest");
    assert_eq!(
        requests["data"]["AgentRequest"]
            .as_array()
            .expect("AgentRequest rows")
            .len(),
        10
    );

    let trigger_row = wait_for_trigger_state(
        harness.node.as_ref(),
        &harness.owner,
        "trigger-burst-item",
        "Trigger.fire_count reached 10",
        |row| row["fire_count"].as_i64() == Some(10),
    )
    .await;
    assert_eq!(trigger_row["last_status"].as_str(), Some("fired"));
    assert_eq!(trigger_row["last_error"], serde_json::Value::Null);
    harness.cancel.cancel();
}

#[nuclei::test]
async fn event_source_burst_preserves_budget_stop_status() {
    let mut harness = start_event_burst_harness(
        "BurstBudgetItem",
        "trigger-burst-budget",
        "task-burst-budget",
        3,
    )
    .await;
    let writer = spawn_concurrent_burst_inserts(
        harness.node.clone(),
        harness.listen_rx,
        "BurstBudgetItem",
        5,
    );

    for idx in 0..3 {
        let intent = nuclei::time::timeout(STALL_CEILING, harness.source.next_fire())
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for budget fire {idx}"))
            .unwrap_or_else(|| panic!("event source ended before budget fire {idx}"));
        let result = harness.engine.dispatch(intent).await;
        assert!(
            matches!(result, FireResult::Fired { .. }),
            "budget fire {idx} within limit must succeed, got: {result:?}"
        );
    }
    let fourth = nuclei::time::timeout(STALL_CEILING, harness.source.next_fire())
        .await
        .expect("timed out waiting for fourth budget fire")
        .expect("event source ended before fourth budget fire");
    let fourth_result = harness.engine.dispatch(fourth).await;
    assert!(
        matches!(fourth_result, FireResult::BudgetExhausted { .. }),
        "fourth fire must trip budget stop, got: {fourth_result:?}"
    );
    writer.await;

    let stopped_row = wait_for_trigger_state(
        harness.node.as_ref(),
        &harness.owner,
        "trigger-burst-budget",
        "Trigger stopped with fire_count == 3 and budget_exhausted",
        |row| {
            row["enabled"].as_bool() == Some(false)
                && row["fire_count"].as_i64() == Some(3)
                && row["last_status"].as_str() == Some(gents_documents::BUDGET_EXHAUSTED_STATUS)
        },
    )
    .await;
    assert!(
        stopped_row["last_error"]
            .as_str()
            .is_some_and(|error| !error.is_empty()),
        "budget stop must retain its reason: {stopped_row}"
    );
    harness.cancel.cancel();
}

#[nuclei::test]
async fn event_source_post_stop_skipped_and_lagging_fired_preserve_budget_stop_status() {
    let mut harness = start_event_burst_harness(
        "BurstPostStopItem",
        "trigger-post-stop",
        "task-post-stop",
        1,
    )
    .await;
    let writer = spawn_concurrent_burst_inserts(
        harness.node.clone(),
        harness.listen_rx,
        "BurstPostStopItem",
        1,
    );

    let queued_intent = nuclei::time::timeout(STALL_CEILING, harness.source.next_fire())
        .await
        .expect("timed out waiting for queued post-stop intent")
        .expect("event source ended before queued intent");
    writer.await;

    let stop_reason = "Trigger exceeded max_fires_per_hour (1)";
    gents_documents::stop_trigger_for_budget(
        &harness.node,
        &harness.owner,
        "trigger-post-stop",
        stop_reason,
    )
    .await
    .expect("stop_trigger_for_budget succeeds");

    // Advance the runtime snapshot to reflect the disabled Trigger before
    // dispatching the already-queued intent so TriggerEngine returns Skipped.
    let disabled_snapshot = configured_event_snapshot(&harness.node, 2, RapidHashMap::new()).await;
    harness
        .snapshot_tx
        .send(disabled_snapshot)
        .expect("publish disabled snapshot");
    let skipped = harness.engine.dispatch(queued_intent).await;
    assert!(
        matches!(skipped, FireResult::Skipped { .. }),
        "queued intent after budget stop must be skipped, got: {skipped:?}"
    );

    // Explicitly await both a post-stop Skipped write and a lagging Fired write
    // with fire_count_delta to prove status/error stay budget_exhausted while
    // fire_count still increments.
    gents_documents::update_trigger_runtime_fields(
        &harness.node,
        &harness.owner,
        "trigger-post-stop",
        gents_documents::TriggerRuntimeUpdate {
            last_attempt_at: Some("2030-06-01T00:00:01Z".to_owned()),
            last_status: Some("skipped".to_owned()),
            last_error: Some("trigger disabled".to_owned()),
            ..Default::default()
        },
    )
    .await
    .expect("post-stop skipped runtime write succeeds");
    gents_documents::update_trigger_runtime_fields(
        &harness.node,
        &harness.owner,
        "trigger-post-stop",
        gents_documents::TriggerRuntimeUpdate {
            last_attempt_at: Some("2030-06-01T00:00:02Z".to_owned()),
            last_status: Some("fired".to_owned()),
            fire_count_delta: Some(1),
            ..Default::default()
        },
    )
    .await
    .expect("lagging fired runtime write succeeds");

    let row = wait_for_trigger_state(
        harness.node.as_ref(),
        &harness.owner,
        "trigger-post-stop",
        "Trigger retained budget_exhausted with fire_count == 1",
        |row| row["fire_count"].as_i64() == Some(1),
    )
    .await;
    assert_eq!(row["enabled"].as_bool(), Some(false));
    assert_eq!(
        row["last_status"].as_str(),
        Some(gents_documents::BUDGET_EXHAUSTED_STATUS)
    );
    assert_eq!(row["last_error"].as_str(), Some(stop_reason));
    harness.cancel.cancel();
}
