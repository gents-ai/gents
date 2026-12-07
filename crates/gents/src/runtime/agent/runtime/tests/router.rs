use super::support::*;
use super::*;
use crate::runtime::agent::runtime::router::session_selection::UNRESOLVED_SESSION_ATTEMPT_BOUND;
use crate::runtime::agent::runtime::router::{RouterInputs, RuntimeAdmissionGate};
use crate::test_support::readiness::{
    GatedRouterGenerationDefraWriter, RejectRouterGenerationWriter,
};
use crate::test_support::running_runtime::{AgentRuntimeHome, BootedRuntime};
use crate::test_support::runtime::ScriptedWatcher;
use gents_inference::test_support::scripted_backend::{ScriptedBackend, Unscripted};
use gents_store::test_support::snapshot_reader::SnapshotReader as _;
use gents_store::test_support::{read_when_changed, STALL_CEILING};
use rapidhash::{HashMapExt, RapidHashMap};

fn routed_snapshot(
    generation: u64,
    agent_did: &str,
    dispatcher: mpsc::Sender<AgentRequest>,
) -> Arc<gents_automation::triggers::runtime_snapshot::ActiveRuntimeSnapshot> {
    Arc::new(
        gents_automation::triggers::runtime_snapshot::ActiveRuntimeSnapshot {
            placement_basis: Default::default(),
            placement_bodies: Default::default(),
            generation,
            node: None,
            local_did: String::new(),
            default_agent_did: agent_did.to_owned(),
            tool_configs: Default::default(),
            agents: RapidHashMap::new(),
            tool_surfaces: RapidHashMap::new(),
            backend_admission_configs: RapidHashMap::new(),
            unavailable_agents: RapidHashMap::new(),
            active_schedules: RapidHashMap::new(),
            unavailable_schedules: rapidhash::RapidHashSet::default(),
            active_event_triggers: RapidHashMap::new(),
            unavailable_event_triggers: rapidhash::RapidHashSet::default(),
            active_tasks: RapidHashMap::new(),
            dispatchers: RapidHashMap::from_iter([(
                agent_did.to_owned(),
                gents_automation::triggers::runtime_snapshot::AgentDispatcher::single(dispatcher),
            )]),
            agent_executor_capacities: RapidHashMap::new(),
            agent_executor_queue_capacities: RapidHashMap::new(),
        },
    )
}

#[tokio::test]
async fn invalid_execution_origin_route_rejection_terminalizes_without_stopping_router() {
    let db = gents_documents::test_support::SignedHome::enroll(
        crate::support::trial_store("invalid-origin-route").await,
        "invalid-origin-route",
    )
    .await;
    let binding = gents_inference::test_support::default_agent(&db).await;
    let node = db.node.clone();
    let root = db.node_identity.clone();
    let agent = gents_store::identity::resolve_agent_identity(root.as_ref(), &binding).unwrap();
    grant_held_agent_operations(&node, root.as_ref(), agent.as_ref()).await;
    let node_did = root.did();
    let agent_did = agent.did();
    let doc_id = create_held_agent_request(
        &node,
        node_did,
        agent.as_ref(),
        "invalid-origin-route-request",
        "invalid-origin-route-session",
        "hostile",
    )
    .await;
    let mut malformed = request(Some(agent_did), "invalid-origin-route-session");
    malformed.doc_id = doc_id;
    malformed.request_id = "invalid-origin-route-request".to_string();
    malformed.node_did = node_did.to_string();

    super::super::router::fail_routed_request(
        node.clone(),
        node_did,
        malformed,
        agent_did,
        agent.as_ref(),
        "agent unavailable",
        false,
    )
    .await
    .expect("invalid origin must be terminalized, not escape the router");

    // The Agent-owned request row is read through the owning Agent's managed access.
    let access = gents_store::config_client::ConfigAccess::local_managed_agent(
        node.clone(),
        agent_did.parse().unwrap(),
        agent.as_ref(),
    )
    .unwrap();
    let response = access
        .execute(
            r#"{
                AgentRequest(
                    filter: { request_id: { _eq: "invalid-origin-route-request" } }
                    limit: 1
                ) { lifecycle_state failure_reason }
            }"#,
        )
        .await
        .expect("reload terminal row");
    let row = response["data"]["AgentRequest"]
        .as_array()
        .and_then(|rows| rows.first())
        .expect("terminal request row");
    assert_eq!(
        row.get("lifecycle_state").and_then(Value::as_str),
        Some("failed")
    );
    assert!(row
        .get("failure_reason")
        .and_then(Value::as_str)
        .is_some_and(|reason| reason.contains("execution_origin")));
    node.shutdown().await.expect("node shutdown");
}

pub(super) fn routed_snapshot_with_agent(
    generation: u64,
    agent: Arc<gents_inference::resolved::ResolvedAgent>,
    dispatcher: mpsc::Sender<AgentRequest>,
) -> Arc<gents_automation::triggers::runtime_snapshot::ActiveRuntimeSnapshot> {
    let agent_did = agent.agent_did.clone();
    let Ok(mut snapshot) = Arc::try_unwrap(routed_snapshot(generation, &agent_did, dispatcher))
    else {
        panic!("the snapshot has a sole reference");
    };
    snapshot.agents = RapidHashMap::from_iter([(agent_did, agent)]);
    Arc::new(snapshot)
}

#[tokio::test]
async fn unresolvable_session_terminalizes_the_request_at_the_attempt_bound() {
    let signed_home = gents_documents::test_support::SignedHome::enroll(
        crate::support::trial_store("unresolved-session").await,
        "unresolved-session",
    )
    .await;
    let binding = gents_inference::test_support::default_agent(&signed_home).await;
    let (db, _user, _access) = signed_home.into_parts();
    let node = db.node.clone();
    let root = db.node_identity.clone();
    let agent = gents_store::identity::resolve_agent_identity(root.as_ref(), &binding).unwrap();
    grant_held_agent_operations(&node, root.as_ref(), agent.as_ref()).await;
    let node_did = root.did().to_owned();
    let agent_did = agent.did().to_owned();
    let doc_id = create_held_agent_request(
        &node,
        &node_did,
        agent.as_ref(),
        "unresolved-session-request",
        "unresolved-session",
        "hello",
    )
    .await;
    let resolved = Arc::new(
        crate::runtime::agent::PendingAgent::new("unresolved-session")
            .with_identity_binding_for_test(binding)
            .build_with_identity_arc_for_test(root.clone()),
    );

    let (dispatcher, mut executor_rx) = mpsc::channel(1);
    let snapshot = routed_snapshot_with_agent(1, resolved.agent.clone(), dispatcher);
    let (_active_tx, active_rx) = watch::channel(snapshot.clone());
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let (request_tx, request_rx) = mpsc::channel(1);
    let (status_owner, status) =
        RuntimeStatusHandle::start_with_unbounded_test_clock(node.clone(), node_did.clone());
    status.initialize_startup(&agent_did).await.unwrap();
    status
        .readiness()
        .register_slot(&agent_did, 1)
        .await
        .unwrap();
    status
        .readiness()
        .publish_snapshot(snapshot.as_ref())
        .await
        .unwrap();
    status
        .set_process_state_durable(crate::runtime::agent::ProcessLifecycleState::Ready)
        .await
        .unwrap();
    let gate = RuntimeAdmissionGate::closed();
    gate.open().await;

    let mut routed = request(Some(&agent_did), "unresolved-session");
    routed.node_did = node_did.clone();
    routed.doc_id = doc_id;
    routed.request_id = "unresolved-session-request".to_owned();
    routed.requester_did = Some(agent_did.clone());
    routed.execution_origin = Some("interactive".to_owned());
    let mut updates = node.subscribe(&[defra_node::EventName::Update]);
    request_tx.send(Ok(routed)).await.unwrap();

    let router_node = node.clone();
    let router_node_did = node_did.clone();
    let router = tokio::spawn(async move {
        super::super::router::run_router_with_watcher(RouterInputs {
            node: router_node,
            node_did: router_node_did,
            watcher: ScriptedWatcher::new(request_rx),
            active_snapshot_rx: active_rx,
            shutdown: shutdown_rx,
            admission_gate: gate,
            runtime_status: status,
            runtime_snapshot_observer: None,
            unresolved_session_bound: 1,
        })
        .await
    });

    let access = gents_store::config_client::ConfigAccess::local_managed_agent(
        node.clone(),
        agent_did.parse().unwrap(),
        agent.as_ref(),
    )
    .unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let reason = loop {
        let response = access
            .execute(
                r#"{
                    AgentRequest(
                        filter: { request_id: { _eq: "unresolved-session-request" } }
                        limit: 1
                    ) { lifecycle_state failure_reason }
                }"#,
            )
            .await
            .expect("reload routed row");
        let row = response["data"]["AgentRequest"]
            .as_array()
            .and_then(|rows| rows.first())
            .cloned()
            .expect("routed request row");
        if row.get("lifecycle_state").and_then(Value::as_str) == Some("failed") {
            break row
                .get("failure_reason")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
        }
        tokio::time::timeout_at(deadline, updates.recv())
            .await
            .expect("router left an unresolvable request pending")
            .expect("request update subscription closed");
    };
    assert!(
        reason.contains("unresolved-session") && reason.contains("routing attempts"),
        "failure reason must name the session: {reason}"
    );
    assert!(
        executor_rx.try_recv().is_err(),
        "an unresolvable request must not dispatch"
    );

    shutdown_tx.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(5), router)
        .await
        .expect("router must stop")
        .unwrap()
        .unwrap();
    status_owner.close().await.unwrap();
    node.shutdown().await.expect("node shutdown");
}

#[tokio::test]
async fn closing_admission_cancels_a_send_to_a_full_executor_queue() {
    let signed_home = gents_documents::test_support::SignedHome::enroll(
        crate::support::trial_store("runtime-router").await,
        "runtime-router",
    )
    .await;
    let binding = gents_inference::test_support::default_agent(&signed_home).await;
    let (db, _user, _user_access) = signed_home.into_parts();
    let node = db.node.clone();
    let node_did = db.node_identity.did().to_owned();
    let agent_did = binding.agent_did;
    let (dispatcher, mut executor_rx) = mpsc::channel(1);
    dispatcher
        .send(request(Some(&agent_did), "already-queued"))
        .await
        .unwrap();
    let snapshot = routed_snapshot(1, &agent_did, dispatcher);
    let (_active_tx, active_rx) = watch::channel(snapshot.clone());
    let (_shutdown_tx, shutdown_rx) = watch::channel(false);
    let (request_tx, request_rx) = mpsc::channel(1);
    let (status_owner, status) =
        RuntimeStatusHandle::start_with_unbounded_test_clock(node.clone(), node_did.clone());
    status.initialize_startup(&agent_did).await.unwrap();
    status
        .readiness()
        .register_slot(&agent_did, 1)
        .await
        .unwrap();
    status
        .readiness()
        .publish_snapshot(snapshot.as_ref())
        .await
        .unwrap();
    status
        .set_process_state_durable(crate::runtime::agent::ProcessLifecycleState::Ready)
        .await
        .unwrap();
    let gate = RuntimeAdmissionGate::closed();
    gate.open().await;

    let mut routed = request(Some(&agent_did), "blocked-dispatch");
    routed.node_did = node_did.to_string();
    request_tx.send(Ok(routed)).await.unwrap();
    let gate_for_router = gate.clone();
    let router_node = node.clone();
    let router_node_did = node_did.clone();
    let router = tokio::spawn(async move {
        super::super::router::run_router_with_watcher(RouterInputs {
            node: router_node,
            node_did: router_node_did,
            watcher: ScriptedWatcher::new(request_rx),
            active_snapshot_rx: active_rx,
            shutdown: shutdown_rx,
            admission_gate: gate_for_router,
            runtime_status: status,
            runtime_snapshot_observer: None,
            unresolved_session_bound: UNRESOLVED_SESSION_ATTEMPT_BOUND,
        })
        .await
    });

    tokio::time::timeout(Duration::from_secs(1), gate.wait_for_entry_for_test())
        .await
        .expect("router must hold an admission lease before the close race");
    tokio::time::timeout(Duration::from_secs(1), gate.close())
        .await
        .expect("gate close must cancel the blocked executor send");
    tokio::time::timeout(Duration::from_secs(1), router)
        .await
        .expect("router must leave the blocked send after admission closes")
        .unwrap()
        .unwrap();
    assert_eq!(
        executor_rx.recv().await.unwrap().session_id,
        "already-queued"
    );
    assert!(
        executor_rx.try_recv().is_err(),
        "closed admission leaked work"
    );
    status_owner.close().await.unwrap();
    node.shutdown().await.expect("node shutdown");
}

const BLOCKED_LEVEL_WORKERS: usize = 8;
const BLOCKED_QUEUE_CAPACITY: usize = 32;

async fn read_request_state_and_generation(
    access: &gents_store::config_client::ConfigAccess,
    request_id: &str,
) -> (Option<String>, Option<i64>) {
    let escaped = escape_graphql_string(request_id);
    let data = access
        .read_data(&format!(
            r#"{{ AgentRequest(filter: {{ request_id: {{ _eq: "{escaped}" }} }}, limit: 1) {{ lifecycle_state executed_runtime_generation }} }}"#
        ))
        .await;
    let row = &data["AgentRequest"][0];
    (
        row["lifecycle_state"].as_str().map(str::to_owned),
        row["executed_runtime_generation"].as_i64(),
    )
}

async fn recv_next_dispatch(
    dispatch_rx: &mut mpsc::UnboundedReceiver<String>,
    what: &str,
) -> String {
    tokio::time::timeout(STALL_CEILING, dispatch_rx.recv())
        .await
        .unwrap_or_else(|_| panic!("{what}: timed out waiting for router dispatch"))
        .unwrap_or_else(|| panic!("{what}: router dispatch probe closed"))
}

async fn fill_generation_one_queue_and_block_target(
    home: &AgentRuntimeHome,
    held: &gents_inference::test_support::scripted_backend::HeldCall<'_>,
    dispatch_rx: &mut mpsc::UnboundedReceiver<String>,
    target_request_id: &str,
) {
    let agent_did = home.agent.did().to_owned();
    let hold_request_id = "blocked-a-00".to_owned();
    home.submit_request(
        &agent_did,
        &hold_request_id,
        "blocked-session-a-00",
        "blocked-hold-0",
    )
    .await;
    // Hold the backend's single max_concurrent=1 permit before submitting the
    // remaining worker requests so none of them can race ahead and complete.
    held.entered().await;

    let mut worker_ids = Vec::with_capacity(BLOCKED_LEVEL_WORKERS);
    worker_ids.push(hold_request_id);
    let rest_worker_specs: Vec<(String, String)> = (1..BLOCKED_LEVEL_WORKERS)
        .map(|index| {
            (
                format!("blocked-a-{index:02}"),
                format!("blocked-session-a-{index:02}"),
            )
        })
        .collect();
    futures::future::join_all(rest_worker_specs.iter().map(|(req_id, session_id)| {
        home.submit_request(&agent_did, req_id, session_id, "blocked-worker")
    }))
    .await;
    worker_ids.extend(rest_worker_specs.into_iter().map(|(req_id, _)| req_id));

    let user_access = home.home.user_access.clone();
    read_when_changed(
        &user_access,
        "AgentRequest",
        "all level-0 workers occupy their requests",
        async || {
            let data = user_access
                .read_data(r#"{ AgentRequest { request_id lifecycle_state } }"#)
                .await;
            let processing = data["AgentRequest"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|row| {
                    row["request_id"]
                        .as_str()
                        .is_some_and(|id| worker_ids.iter().any(|wanted| wanted == id))
                        && row["lifecycle_state"].as_str() == Some("processing")
                })
                .count();
            if processing == BLOCKED_LEVEL_WORKERS {
                Ok(())
            } else {
                Err(format!("processing {processing}/{BLOCKED_LEVEL_WORKERS}"))
            }
        },
    )
    .await;

    let mut seen_workers = rapidhash::RapidHashSet::default();
    let mut channel_entries = 0usize;
    while seen_workers.len() < BLOCKED_LEVEL_WORKERS {
        let dispatched = recv_next_dispatch(dispatch_rx, "worker requests").await;
        if worker_ids.iter().any(|wanted| wanted == &dispatched) && seen_workers.insert(dispatched)
        {
            continue;
        }
        channel_entries += 1;
    }

    let queue_needed = BLOCKED_QUEUE_CAPACITY.saturating_sub(channel_entries);
    let queue_specs: Vec<(String, String)> = (0..queue_needed)
        .map(|index| {
            (
                format!("blocked-b-{index:02}"),
                format!("blocked-session-b-{index:02}"),
            )
        })
        .collect();
    for chunk in queue_specs.chunks(BLOCKED_LEVEL_WORKERS) {
        futures::future::join_all(chunk.iter().map(|(req_id, session_id)| {
            home.submit_request(&agent_did, req_id, session_id, "blocked-queue")
        }))
        .await;
    }
    while channel_entries < BLOCKED_QUEUE_CAPACITY {
        let _dispatched = recv_next_dispatch(dispatch_rx, "queue fill requests").await;
        channel_entries += 1;
    }

    home.submit_request(
        &agent_did,
        target_request_id,
        "blocked-session-z-target",
        "blocked-target",
    )
    .await;
    let blocked = recv_next_dispatch(dispatch_rx, "blocked target request").await;
    assert_eq!(
        blocked, target_request_id,
        "router blocked on {blocked} instead of target {target_request_id}"
    );
}

/// Fills generation 1's real level-0 workers and bounded queue on a booted
/// runtime so the target request blocks on `dispatcher.reserve()`. Replays
/// each modeled wait event (`nothing`, `snapshot_changed`, `admission_closed`)
/// and observes which real executor generation claims the target request and
/// whether the router stops.
#[tokio::test]
async fn blocked_dispatch_follows_the_lean_model() {
    for case in
        gents_lean_vocab::families::router_dispatch_blocked_dispatch::cases::<String, String>()
    {
        let backend = ScriptedBackend::builder("default")
            .unscripted(Unscripted::Reply)
            .start()
            .unwrap();
        let held = backend.hold("blocked-hold-0");
        let home = AgentRuntimeHome::start(
            &format!("blocked-dispatch-{}", case.input.event),
            None,
            backend.endpoint(),
            1,
            gents_inference::backends::registry::HEALTHY_PROBE_STATUS,
        )
        .await;
        let (dispatch_tx, mut dispatch_rx) = mpsc::unbounded_channel();
        let (router_stopped_tx, router_stopped_rx) = watch::channel(false);
        let runtime = BootedRuntime::boot(
            &home,
            crate::runtime::agent::DocumentRuntimeOptions {
                tool_ceiling: ToolCeiling::meta_only(),
                router_dispatch_probe: Some(dispatch_tx),
                router_stopped_probe: Some(router_stopped_tx),
                ..Default::default()
            },
        )
        .await;
        let initial_generation = runtime
            .readiness()
            .await
            .expect("booted runtime readiness")
            .active_generation;
        assert_eq!(initial_generation, 1);

        let target_id = "blocked-z-target";
        fill_generation_one_queue_and_block_target(&home, &held, &mut dispatch_rx, target_id).await;

        let user_access = home.home.user_access.clone();
        let (destination, router_stopped) = match case.input.event.as_str() {
            "snapshot_changed" => {
                home.bind_backend(backend.endpoint(), 2).await;
                let executed_generation = read_when_changed(
                    &user_access,
                    "AgentRequest",
                    "rerouted target request completes on generation 2",
                    async || {
                        let (state, generation) =
                            read_request_state_and_generation(&user_access, target_id).await;
                        if state.as_deref() == Some("completed") {
                            Ok(generation)
                        } else {
                            Err(format!("state={state:?} generation={generation:?}"))
                        }
                    },
                )
                .await;
                let router_stopped = *router_stopped_rx.borrow();
                held.release();
                runtime.shutdown().await.expect("the runtime stops cleanly");
                let destination = match executed_generation {
                    Some(1) => "routed_executor",
                    Some(generation) if generation > 1 => "newest_executor",
                    _ => "undispatched",
                };
                (destination, router_stopped)
            }
            "admission_closed" => {
                runtime
                    .shutdown()
                    .await
                    .expect("shutdown closes admission and stops the blocked router");
                let router_stopped = *router_stopped_rx.borrow();
                let (state, generation) =
                    read_request_state_and_generation(&user_access, target_id).await;
                let destination = match (state.as_deref(), generation) {
                    (Some("pending"), None) => "undispatched",
                    (_, Some(1)) => "routed_executor",
                    (_, Some(gen)) if gen > 1 => "newest_executor",
                    other => panic!("unexpected target state after shutdown: {other:?}"),
                };
                (destination, router_stopped)
            }
            "nothing" => {
                let (state, generation) =
                    read_request_state_and_generation(&user_access, target_id).await;
                let router_stopped = *router_stopped_rx.borrow();
                held.release();
                runtime.shutdown().await.expect("the runtime stops cleanly");
                let destination = match (state.as_deref(), generation) {
                    (Some("pending"), None) => "undispatched",
                    (_, Some(1)) => "routed_executor",
                    (_, Some(gen)) if gen > 1 => "newest_executor",
                    other => panic!("unexpected target state while blocked: {other:?}"),
                };
                (destination, router_stopped)
            }
            other => panic!("unmodeled blocked dispatch event {other}"),
        };
        case.check(
            gents_lean_vocab::families::router_dispatch_blocked_dispatch::BlockedDispatch {
                destination: destination.to_owned(),
                router_stopped,
            },
        );
    }
}

#[tokio::test]
async fn router_generation_write_failure_closes_admission_before_dequeue_or_dispatch() {
    let db = gents_documents::test_support::SignedHome::enroll(
        crate::support::trial_store("runtime-router").await,
        "runtime-router",
    )
    .await;
    let binding = gents_inference::test_support::default_agent(&db).await;
    let node = db.node.clone();
    let node_did = db.node_identity.did().to_owned();
    let agent_did = binding.agent_did;
    let (dispatcher, mut executor_rx) = mpsc::channel(1);
    let snapshot = routed_snapshot(1, &agent_did, dispatcher);
    let (_active_tx, active_rx) = watch::channel(snapshot.clone());
    let (_shutdown_tx, shutdown_rx) = watch::channel(false);
    let (request_tx, request_rx) = mpsc::channel(1);
    let (status_owner, status) = RuntimeStatusHandle::start_with_readiness_writer(
        node.clone(),
        node_did.clone(),
        Arc::new(RejectRouterGenerationWriter),
        Duration::from_millis(1),
        crate::runtime::storage_fault::StorageFaultObservation::new(),
    );
    status.initialize_startup(&agent_did).await.unwrap();
    status
        .readiness()
        .register_slot(&agent_did, 1)
        .await
        .unwrap();
    status
        .readiness()
        .publish_snapshot(snapshot.as_ref())
        .await
        .unwrap();
    status
        .set_process_state_durable(crate::runtime::agent::ProcessLifecycleState::Ready)
        .await
        .unwrap();
    let gate = RuntimeAdmissionGate::closed();
    gate.open().await;
    let mut routed = request(Some(&agent_did), "must-remain-pending");
    routed.node_did = node_did.to_string();
    request_tx.send(Ok(routed)).await.unwrap();
    let watcher_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));

    let error = super::super::router::run_router_with_watcher(RouterInputs {
        node: node.clone(),
        node_did: node_did.to_string(),
        watcher: ScriptedWatcher::new(request_rx).with_calls(watcher_calls.clone()),
        active_snapshot_rx: active_rx,
        shutdown: shutdown_rx,
        admission_gate: gate.clone(),
        runtime_status: status,
        runtime_snapshot_observer: None,
        unresolved_session_bound: UNRESOLVED_SESSION_ATTEMPT_BOUND,
    })
    .await
    .expect_err("router generation persistence failure must stop the router");
    assert!(
        format!("{error:#}").contains("injected fatal agent readiness write"),
        "unexpected router error: {error:#}"
    );
    assert!(!gate.is_open().await);
    assert_eq!(
        watcher_calls.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "router dequeued a request before its generation was durably acknowledged"
    );
    assert!(executor_rx.try_recv().is_err(), "request reached executor");
    status_owner.close().await.unwrap();
    node.shutdown().await.expect("node shutdown");
}

/// Drives `contracts_runtime_reconcile_router` through the real runtime:
/// generation 1 boots Ready, a real backend update publishes generation 2 while
/// `GatedRouterGenerationDefraWriter` holds the router's acknowledgement of
/// generation 2, exposing the window where `active_generation == 2` and
/// `router_generation == 1`. Releasing the gate lets the router persist
/// generation 2 and complete requests on generation 2.
async fn replay_router_reconcile_case(
    action: &str,
    pre_active_generation: u64,
    pre_router_generation: u64,
    name: &str,
) -> (bool, u64) {
    let backend = ScriptedBackend::builder("default")
        .unscripted(Unscripted::Reply)
        .start()
        .unwrap();
    let home = AgentRuntimeHome::start(
        &format!("router-reconcile-{name}"),
        None,
        backend.endpoint(),
        1,
        gents_inference::backends::registry::HEALTHY_PROBE_STATUS,
    )
    .await;
    let node = home.home.store.node.clone();
    let identity = home.home.store.node_identity.clone();
    let node_did = identity.did().to_owned();
    let agent_did = home.agent.did().to_owned();
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Semaphore::new(0));
    let writer = Arc::new(GatedRouterGenerationDefraWriter {
        node: node.clone(),
        router_generation: pre_active_generation,
        gated: std::sync::atomic::AtomicBool::new(true),
        entered: entered.clone(),
        release: release.clone(),
    });
    let agent = crate::Gents::from_default_agent_documents(
        node.clone(),
        identity,
        crate::runtime::agent::DocumentRuntimeOptions {
            backend_admission: Some(home.home.backend_admission()),
            tool_ceiling: ToolCeiling::meta_only(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let run = tokio::spawn(super::startup::run_agent_with_readiness_writer(
        agent,
        shutdown_rx,
        writer,
        Duration::from_secs(20),
    ));

    wait_for_runtime_process_state(node.as_ref(), &node_did, "ready").await;
    read_when_changed(
        node.as_ref(),
        "NodeReadiness",
        "generation 1 is ready and routed",
        async || {
            let readiness = fetch_node_readiness(node.as_ref(), &node_did).await;
            if readiness.process_state == NodeReadinessProcessState::Ready
                && readiness.active_generation == 1
                && readiness.router_generation == 1
            {
                Ok(())
            } else {
                Err(format!("{readiness:?}"))
            }
        },
    )
    .await;

    home.bind_backend(backend.endpoint(), 2).await;
    tokio::time::timeout(STALL_CEILING, entered.notified())
        .await
        .expect("router must attempt to acknowledge generation 2");

    let while_unobserved = fetch_node_readiness(node.as_ref(), &node_did).await;
    assert_eq!(while_unobserved.active_generation, pre_active_generation);
    assert_eq!(while_unobserved.router_generation, 1);

    let user_access = home.home.user_access.clone();
    let (legal, post_router_generation) = match (action, pre_router_generation) {
        ("routerObserve", _) => {
            release.add_permits(1);
            let observed = read_when_changed(
                node.as_ref(),
                "NodeReadiness",
                "router acknowledges generation 2",
                async || {
                    let readiness = fetch_node_readiness(node.as_ref(), &node_did).await;
                    if readiness.router_generation == pre_active_generation {
                        Ok(readiness.router_generation)
                    } else {
                        Err(format!("{readiness:?}"))
                    }
                },
            )
            .await;
            (observed != pre_router_generation, observed)
        }
        ("acceptRequest", router_gen) if router_gen < pre_active_generation => {
            let req_id = format!("router-unobserved-{name}");
            home.submit_request(&agent_did, &req_id, "router-unobserved-session", "held")
                .await;
            let (state, executed_gen) =
                read_request_state_and_generation(&user_access, &req_id).await;
            let readiness = fetch_node_readiness(node.as_ref(), &node_did).await;
            assert_eq!(state.as_deref(), Some("pending"));
            assert_eq!(executed_gen, None);
            let result = (
                state.as_deref() == Some("completed"),
                readiness.router_generation,
            );
            release.add_permits(1);
            read_when_changed(
                &user_access,
                "AgentRequest",
                "held request finishes after router observes generation 2",
                async || {
                    let (state, generation) =
                        read_request_state_and_generation(&user_access, &req_id).await;
                    if state.as_deref() == Some("completed")
                        && generation == Some(pre_active_generation as i64)
                    {
                        Ok(())
                    } else {
                        Err(format!("state={state:?} generation={generation:?}"))
                    }
                },
            )
            .await;
            result
        }
        ("acceptRequest", _) => {
            release.add_permits(1);
            read_when_changed(
                node.as_ref(),
                "NodeReadiness",
                "router acknowledges generation 2 before request submission",
                async || {
                    let readiness = fetch_node_readiness(node.as_ref(), &node_did).await;
                    if readiness.router_generation == pre_active_generation {
                        Ok(())
                    } else {
                        Err(format!("{readiness:?}"))
                    }
                },
            )
            .await;
            let req_id = format!("router-observed-{name}");
            home.submit_request(&agent_did, &req_id, "router-observed-session", "routed")
                .await;
            let executed_gen = read_when_changed(
                &user_access,
                "AgentRequest",
                "request completes on generation 2",
                async || {
                    let (state, generation) =
                        read_request_state_and_generation(&user_access, &req_id).await;
                    if state.as_deref() == Some("completed") {
                        Ok(generation)
                    } else {
                        Err(format!("state={state:?} generation={generation:?}"))
                    }
                },
            )
            .await;
            let readiness = fetch_node_readiness(node.as_ref(), &node_did).await;
            assert_eq!(executed_gen, Some(pre_active_generation as i64));
            (true, readiness.router_generation)
        }
        (other, _) => panic!("the router fixture cannot drive {other}"),
    };

    let _ = shutdown_tx.send(true);
    tokio::time::timeout(STALL_CEILING, run)
        .await
        .expect("runtime stops within ceiling")
        .expect("runtime task joins")
        .expect("runtime stops cleanly");
    (legal, post_router_generation)
}

#[tokio::test]
async fn router_generation_steps_match_lean_runtime_reconcile_cases() {
    for case in gents_lean_vocab::families::contracts_runtime_reconcile_router::cases() {
        let (legal, post_router_generation) = replay_router_reconcile_case(
            case.input.action.as_str(),
            case.input.pre_active_generation,
            case.input.pre_router_generation,
            case.input.name.as_str(),
        )
        .await;
        case.check(
            gents_lean_vocab::families::contracts_runtime_reconcile_router::ReconcileRouterOutput {
                legal,
                post_router_generation,
            },
        );
    }
}

/// One Agent whose backend is measured unhealthy, a real session that resolves
/// to it, and the router running over a scripted watcher.
struct UnhealthyRouting {
    node: Arc<defra_node::Node>,
    node_did: String,
    agent_did: String,
    agent: Arc<dyn gents_store::identity::NodeIdentity>,
    user_did: String,
    session: String,
    request_tx: mpsc::Sender<anyhow::Result<AgentRequest>>,
    shutdown_tx: watch::Sender<bool>,
    router: tokio::task::JoinHandle<anyhow::Result<()>>,
    status_owner: crate::runtime::status::RuntimeStatusOwner,
    _active_tx:
        watch::Sender<Arc<gents_automation::triggers::runtime_snapshot::ActiveRuntimeSnapshot>>,
    executor_rx: mpsc::Receiver<AgentRequest>,
}

async fn start_unhealthy_routing(tag: &str) -> UnhealthyRouting {
    start_routing(tag, false).await
}

/// `unassigned` leaves the Agent out of the snapshot entirely (no dispatcher, no
/// unavailable entry), so routing takes the Unassigned path.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RoutingMode {
    /// The Agent is listed as unavailable (backend down).
    Unavailable,
    /// The Agent is absent from the snapshot entirely.
    Unassigned,
    /// The Agent is available and dispatchable.
    Healthy,
}

async fn start_routing(tag: &str, unassigned: bool) -> UnhealthyRouting {
    let mode = if unassigned {
        RoutingMode::Unassigned
    } else {
        RoutingMode::Unavailable
    };
    start_routing_mode(tag, mode, false).await
}

/// `supervised` runs the router under the real supervisor, with its first run
/// failing so the supervisor restarts it.
async fn start_routing_mode(tag: &str, mode: RoutingMode, supervised: bool) -> UnhealthyRouting {
    let unassigned = mode == RoutingMode::Unassigned;
    use gents_automation::triggers::runtime_snapshot::UnavailableAgent;
    use gents_protocol::node_readiness::AgentReadinessUnavailableReason;
    use gents_store::identity::NodeIdentity as _;
    let signed_home = gents_documents::test_support::SignedHome::enroll(
        crate::support::trial_store(tag).await,
        tag,
    )
    .await;
    let binding = gents_inference::test_support::default_agent(&signed_home).await;
    let (db, user, user_access) = signed_home.into_parts();
    let node = db.node.clone();
    let root = db.node_identity.clone();
    let agent = gents_store::identity::resolve_agent_identity(root.as_ref(), &binding).unwrap();
    grant_held_agent_operations(&node, root.as_ref(), agent.as_ref()).await;
    let node_did = root.did().to_owned();
    let agent_did = agent.did().to_owned();
    let user_did = user.did().to_owned();
    let session = format!("{tag}-session");
    create_user_agent_session(
        &user_access,
        &node_did,
        Some(&user_did),
        &session,
        &agent_did,
        Some(&agent_did),
    )
    .await;
    let resolved = Arc::new(
        crate::runtime::agent::PendingAgent::new(tag)
            .with_identity_binding_for_test(binding)
            .build_with_identity_arc_for_test(root.clone()),
    );
    let (dispatcher, executor_rx) = mpsc::channel(1);
    let mut snapshot = Arc::try_unwrap(routed_snapshot_with_agent(
        1,
        resolved.agent.clone(),
        dispatcher.clone(),
    ))
    .unwrap_or_else(|_| panic!("the snapshot has a sole reference"));
    if mode != RoutingMode::Healthy {
        snapshot.unavailable_agents = RapidHashMap::from_iter([(
            agent_did.clone(),
            UnavailableAgent {
                public_reason: AgentReadinessUnavailableReason::BackendTemporarilyUnavailable,
                diagnostic: format!("backend {node_did}:backend is unavailable: MeasuredUnhealthy"),
                public_text: None,
                awaiting_first_probe: false,
                watcher_identity: None,
                publication_busy: false,
            },
        )]);
    }
    let snapshot = Arc::new(snapshot);
    let (active_tx, active_rx) = watch::channel(snapshot.clone());
    if unassigned {
        // Readiness above describes the Agent as unavailable; routing sees the
        // Agent out of the snapshot entirely: no dispatcher, no unavailable entry.
        // Same generation as the published readiness, or the router defers it.
        let mut routed = Arc::try_unwrap(routed_snapshot_with_agent(
            1,
            resolved.agent.clone(),
            dispatcher,
        ))
        .unwrap_or_else(|_| panic!("the snapshot has a sole reference"));
        routed.dispatchers.clear();
        active_tx.send_replace(Arc::new(routed));
    }
    let (status_owner, status) =
        RuntimeStatusHandle::start_with_unbounded_test_clock(node.clone(), node_did.clone());
    status.initialize_startup(&agent_did).await.unwrap();
    status
        .readiness()
        .register_slot(&agent_did, 1)
        .await
        .unwrap();
    status
        .readiness()
        .publish_snapshot(snapshot.as_ref())
        .await
        .unwrap();
    status
        .set_process_state_durable(crate::runtime::agent::ProcessLifecycleState::Ready)
        .await
        .unwrap();
    let gate = RuntimeAdmissionGate::closed();
    gate.open().await;
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let (request_tx, request_rx) = mpsc::channel(8);
    let router = if supervised {
        let supervisor_shutdown = shutdown_rx.clone();
        let router_node = node.clone();
        let router_node_did = node_did.clone();
        let reopen_gate = gate.clone();
        let report_status = status.clone();
        let pending_requests = Arc::new(std::sync::Mutex::new(Some(request_rx)));
        let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        tokio::spawn(super::super::router::supervision::supervise_router(
            move |_serving| {
                let run = runs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let node = router_node.clone();
                let node_did = router_node_did.clone();
                let active_rx = active_rx.clone();
                let shutdown = shutdown_rx.clone();
                let gate = gate.clone();
                let status = status.clone();
                let pending = pending_requests.clone();
                async move {
                    if run == 0 {
                        return Err(anyhow::anyhow!("injected router infrastructure failure"));
                    }
                    let request_rx = pending
                        .lock()
                        .unwrap()
                        .take()
                        .expect("one run takes the request channel");
                    super::super::router::run_router_with_watcher(RouterInputs {
                        node,
                        node_did,
                        watcher: ScriptedWatcher::new(request_rx),
                        active_snapshot_rx: active_rx,
                        shutdown,
                        admission_gate: gate,
                        runtime_status: status,
                        runtime_snapshot_observer: None,
                        unresolved_session_bound: 1,
                    })
                    .await
                }
            },
            supervisor_shutdown,
            move || {
                let gate = reopen_gate.clone();
                async move { gate.open().await }
            },
            move |summary: String| {
                let status = report_status.clone();
                async move { status.publish_router_failed(&summary).await }
            },
            super::super::router::supervision::RestartPolicy {
                base: Duration::from_millis(1),
                cap: Duration::from_millis(2),
                stable_run: Duration::from_secs(300),
                max_failed_restarts: 5,
            },
        ))
    } else {
        tokio::spawn(super::super::router::run_router_with_watcher(
            RouterInputs {
                node: node.clone(),
                node_did: node_did.clone(),
                watcher: ScriptedWatcher::new(request_rx),
                active_snapshot_rx: active_rx,
                shutdown: shutdown_rx,
                admission_gate: gate,
                runtime_status: status,
                runtime_snapshot_observer: None,
                unresolved_session_bound: 1,
            },
        ))
    };
    UnhealthyRouting {
        node,
        node_did,
        agent_did,
        agent,
        user_did,
        session,
        request_tx,
        shutdown_tx,
        router,
        status_owner,
        _active_tx: active_tx,
        executor_rx,
    }
}

impl UnhealthyRouting {
    fn routed(&self, doc_id: &str, request_id: &str, generation: Option<&str>) -> AgentRequest {
        let mut routed = request(Some(&self.agent_did), &self.session);
        routed.doc_id = doc_id.to_owned();
        routed.request_id = request_id.to_owned();
        routed.node_did = self.node_did.clone();
        routed.requester_did = Some(self.user_did.clone());
        routed.execution_origin = Some("interactive".to_owned());
        routed.execution_generation = generation.map(str::to_owned);
        routed
    }

    fn agent_access(&self) -> gents_store::config_client::ConfigAccess {
        gents_store::config_client::ConfigAccess::local_managed_agent(
            self.node.clone(),
            self.agent_did.parse().unwrap(),
            self.agent.as_ref(),
        )
        .unwrap()
    }

    async fn create_request(&self, request_id: &str) -> AgentRequest {
        let doc_id = create_held_agent_request(
            &self.node,
            &self.node_did,
            self.agent.as_ref(),
            request_id,
            &self.session,
            "hello",
        )
        .await;
        self.routed(&doc_id, request_id, None)
    }

    /// Parks the request as the Agent's backend wait does: `waitingForBackend`,
    /// the generation it parked under, and a wait whose retry is already due.
    /// Returns the request as the watcher delivers a parked row: carrying that
    /// generation.
    async fn park(&self, request: &AgentRequest) -> AgentRequest {
        let doc = gents_store::graphql::escape_graphql_string(&request.doc_id);
        let node = gents_store::graphql::escape_graphql_string(&self.node_did);
        let now = chrono::Utc::now();
        let deadline = (now + chrono::Duration::hours(1)).to_rfc3339();
        let past = (now - chrono::Duration::seconds(1)).to_rfc3339();
        self.agent_access()
            .write(
                "test.runtime.park_request",
                &format!(
                    r#"mutation {{ update_AgentRequest(docID: "{doc}", input: {{ lifecycle_state: "waitingForBackend", execution_generation: "gen-parked", deadline: "{deadline}" }}) {{ _docID }} }}"#
                ),
            )
            .await
            .unwrap();
        self.agent_access()
            .write(
                "test.runtime.park_request_wait",
                &format!(
                    r#"mutation {{ create_AgentRequestBackendWait(input: {{ request_doc_id: "{doc}", node_did: "{node}", claim_cid: "claim-parked", attempts: 1, retry_at: "{past}", wait_started_at: "{past}" }}) {{ _docID }} }}"#
                ),
            )
            .await
            .unwrap();
        AgentRequest {
            execution_generation: Some("gen-parked".to_owned()),
            ..request.clone()
        }
    }

    async fn set_lifecycle_state(&self, request: &AgentRequest, state: &str) {
        let doc = gents_store::graphql::escape_graphql_string(&request.doc_id);
        self.agent_access()
            .write(
                "test.runtime.set_request_state",
                &format!(
                    r#"mutation {{ update_AgentRequest(docID: "{doc}", input: {{ lifecycle_state: "{state}" }}) {{ _docID }} }}"#
                ),
            )
            .await
            .unwrap();
    }

    async fn lifecycle_state(&self, request_id: &str) -> String {
        let response = self
            .agent_access()
            .execute(&format!(
                r#"{{ AgentRequest(filter: {{ request_id: {{ _eq: "{request_id}" }} }}, limit: 1) {{ lifecycle_state }} }}"#
            ))
            .await
            .expect("reload request row");
        response["data"]["AgentRequest"][0]["lifecycle_state"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    }

    /// Waits on the node's update events until `request_id` reaches `state`.
    /// Subscribing before the first read means no update can be missed.
    async fn wait_for_state(&self, request_id: &str, state: &str) {
        let mut updates = self.node.subscribe(&[defra_node::EventName::Update]);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while self.lifecycle_state(request_id).await != state {
            tokio::time::timeout_at(deadline, updates.recv())
                .await
                .unwrap_or_else(|_| {
                    panic!("router left {request_id} short of {state} (router stopped or stalled)")
                })
                .expect("request update subscription closed");
        }
    }

    async fn stop(self) {
        self.shutdown_tx.send(true).unwrap();
        tokio::time::timeout(Duration::from_secs(5), self.router)
            .await
            .expect("router must stop")
            .unwrap()
            .unwrap();
        self.status_owner.close().await.unwrap();
        self.node.shutdown().await.expect("node shutdown");
    }
}

/// Routing refuses only pending requests. A request parked in
/// `waitingForBackend` whose retry comes due while its backend is still
/// unhealthy is re-offered to the router; the router must leave it parked (its
/// backend wait and deadline own it) and keep routing the requests behind it.
#[tokio::test]
async fn parked_request_refused_while_backend_unhealthy_stays_parked_and_router_keeps_running() {
    let events = RouterEvents::default();
    let _subscriber =
        tracing::subscriber::set_default(tracing_subscriber::layer::SubscriberExt::with(
            tracing_subscriber::Registry::default(),
            RouterEventLayer(events.clone()),
        ));
    let routing = start_unhealthy_routing("parked-refusal").await;
    let parked = routing.create_request("parked-refusal-parked").await;
    let parked = routing.park(&parked).await;
    let next = routing.create_request("parked-refusal-next").await;
    routing.request_tx.send(Ok(parked.clone())).await.unwrap();
    routing.request_tx.send(Ok(next)).await.unwrap();

    routing
        .wait_for_state("parked-refusal-next", "failed")
        .await;
    assert!(
        !routing.router.is_finished(),
        "a refused parked request must not stop the router"
    );
    assert_eq!(
        routing.lifecycle_state("parked-refusal-parked").await,
        "waitingForBackend",
        "a parked request stays parked when its backend is unavailable"
    );
    // The guard, not the reject attempt, decides a parked request: the router logs
    // that it left the request parked and never attempts a refusal for it.
    let parked_lines = events.lines_mentioning("parked-refusal-parked");
    assert!(
        parked_lines.iter().any(|line| line.contains("left parked")),
        "the parked guard decided this request: {parked_lines:?}"
    );
    assert!(
        !parked_lines
            .iter()
            .any(|line| line.contains("changed before its refusal")),
        "no refusal is attempted for a parked request: {parked_lines:?}"
    );
    routing.stop().await;
}

/// Captures the router's tracing events as text, for asserting what it decided.
#[derive(Clone, Default)]
struct RouterEvents(Arc<std::sync::Mutex<Vec<String>>>);

impl RouterEvents {
    fn lines_mentioning(&self, needle: &str) -> Vec<String> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter(|line| line.contains(needle))
            .cloned()
            .collect()
    }
}

struct RouterEventLayer(RouterEvents);

struct EventText(String);

impl tracing::field::Visit for EventText {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        use std::fmt::Write as _;
        let _ = write!(self.0, " {}={:?}", field.name(), value);
    }
}

impl<S> tracing_subscriber::Layer<S> for RouterEventLayer
where
    S: tracing::Subscriber,
{
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _context: tracing_subscriber::layer::Context<'_, S>,
    ) {
        let mut text = EventText(String::new());
        event.record(&mut text);
        self.0 .0.lock().unwrap().push(text.0);
    }
}

/// A refusal that fails for one request is logged and the router moves on:
/// only infrastructure failures end the router task.
#[tokio::test]
async fn refusal_failure_for_one_request_does_not_stop_routing_the_next() {
    let routing = start_unhealthy_routing("refusal-containment").await;
    let failing = routing.create_request("refusal-containment-failing").await;
    routing.set_lifecycle_state(&failing, "processing").await;
    let next = routing.create_request("refusal-containment-next").await;
    routing.request_tx.send(Ok(failing)).await.unwrap();
    routing.request_tx.send(Ok(next)).await.unwrap();

    routing
        .wait_for_state("refusal-containment-next", "failed")
        .await;
    assert!(
        !routing.router.is_finished(),
        "one request's refusal failure must not end the router"
    );
    assert_eq!(
        routing.lifecycle_state("refusal-containment-failing").await,
        "processing",
        "a refusal that cannot apply leaves the request as it was"
    );
    routing.stop().await;
}

/// Refusing a parked request is not an error: the owner leaves it parked, so
/// its backend wait keeps its wake and deadline.
#[tokio::test]
async fn refusing_a_parked_request_leaves_it_parked_without_error() {
    let routing = start_unhealthy_routing("parked-refusal-owner").await;
    let parked = routing.create_request("parked-refusal-owner-parked").await;
    let parked = routing.park(&parked).await;
    super::super::router::fail_routed_request(
        routing.node.clone(),
        &routing.node_did,
        parked,
        &routing.agent_did,
        routing.agent.as_ref(),
        "agent unavailable",
        false,
    )
    .await
    .expect("a parked request is left parked, not refused");
    assert_eq!(
        routing.lifecycle_state("parked-refusal-owner-parked").await,
        "waitingForBackend"
    );
    routing.stop().await;
}

/// A parked request whose Agent is no longer assigned fails at once with a
/// readable reason. It does not wait out its deadline.
#[tokio::test]
async fn parked_request_on_an_unassigned_agent_fails_at_once() {
    let routing = start_routing("parked-unassigned", true).await;
    let parked = routing.create_request("parked-unassigned-parked").await;
    let parked = routing.park(&parked).await;
    routing.request_tx.send(Ok(parked)).await.unwrap();

    routing
        .wait_for_state("parked-unassigned-parked", "failed")
        .await;
    assert!(
        !routing.router.is_finished(),
        "failing a parked request does not stop the router"
    );
    routing.stop().await;
}

/// Containment at the Unassigned refusal site: a refusal whose request moved
/// underneath it is logged and skipped, and the next request still routes.
#[tokio::test]
async fn refusal_on_the_unassigned_path_does_not_stop_routing_the_next() {
    let routing = start_routing("refusal-unassigned", true).await;
    let failing = routing.create_request("refusal-unassigned-failing").await;
    routing.set_lifecycle_state(&failing, "processing").await;
    let next = routing.create_request("refusal-unassigned-next").await;
    routing.request_tx.send(Ok(failing)).await.unwrap();
    routing.request_tx.send(Ok(next)).await.unwrap();

    routing
        .wait_for_state("refusal-unassigned-next", "failed")
        .await;
    assert!(
        !routing.router.is_finished(),
        "a refusal conflict on one request must not stop the router"
    );
    routing.stop().await;
}

/// A store that cannot be read during a refusal is an infrastructure failure:
/// it is returned to the supervisor, not logged and skipped.
#[tokio::test]
async fn a_store_failure_during_refusal_is_an_infrastructure_failure() {
    let routing = start_unhealthy_routing("refusal-store-failure").await;
    let request = routing
        .create_request("refusal-store-failure-request")
        .await;
    routing.node.shutdown().await.expect("node shutdown");

    let refusal = super::super::router::fail_routed_request(
        routing.node.clone(),
        &routing.node_did,
        request,
        &routing.agent_did,
        routing.agent.as_ref(),
        "agent unavailable",
        false,
    )
    .await
    .expect_err("a refusal against an unreadable store must fail");
    assert_eq!(
        refusal.kind,
        super::super::router::RefusalKind::Infrastructure
    );
    routing.router.abort();
}

/// Only infrastructure refusals end the router; conflicts and request failures
/// are logged and routing continues.
#[test]
fn only_infrastructure_refusals_end_the_router() {
    use super::super::router::{contain_refusal, RefusalFailure, RefusalKind};
    let infrastructure = RefusalFailure::new(
        "r",
        RefusalKind::Infrastructure,
        None,
        anyhow::anyhow!("store gone"),
    );
    assert!(contain_refusal(Err(infrastructure)).is_err());
    let conflict = RefusalFailure::new(
        "r",
        RefusalKind::Conflict,
        Some("processing".to_owned()),
        anyhow::anyhow!("moved"),
    );
    assert!(contain_refusal(Err(conflict)).is_ok());
    let request = RefusalFailure::new("r", RefusalKind::Request, None, anyhow::anyhow!("bad"));
    assert!(contain_refusal(Err(request)).is_ok());
    assert!(contain_refusal(Ok(())).is_ok());
}

/// `run_router` marks its run as serving once its gate opens. The supervisor
/// starts the stable-run clock at that mark, so time spent waiting for admission
/// does not count toward a stable run.
#[tokio::test]
async fn run_router_marks_serving_only_once_the_gate_is_open() {
    let db = gents_store::test_support::TestStore::start(
        "router-serving-mark",
        gents_automation::lifecycle_hooks::composition(),
    )
    .await;
    let node_did = db.node_identity.did().to_owned();
    let (status_owner, runtime_status) =
        RuntimeStatusHandle::start_with_unbounded_test_clock(db.node.clone(), node_did.clone());
    let (dispatcher, _executor_rx) = mpsc::channel(1);
    let (_active_tx, active_rx) =
        watch::channel(routed_snapshot(1, "did:key:serving-mark-agent", dispatcher));
    let gate = RuntimeAdmissionGate::closed();
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let serving = super::super::router::supervision::ServingMark::default();
    let router = tokio::spawn(super::super::router::run_router(
        super::super::router::RouterConfig {
            node: db.node.clone(),
            node_did,
            active_snapshot_rx: active_rx,
            shutdown: shutdown_rx,
            admission_gate: gate.clone(),
            runtime_status,
            runtime_snapshot_observer: None,
            backend_health: gents_inference::backends::health::BackendHealthMap::new(),
            serving: serving.clone(),
            router_stopped: None,
        },
    ));

    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    assert!(
        !serving.is_serving(),
        "a run waiting for its gate is not serving"
    );

    gate.open().await;
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !serving.is_serving() {
        assert!(
            std::time::Instant::now() < deadline,
            "the router never marked itself serving once its gate opened"
        );
        tokio::task::yield_now().await;
    }

    shutdown_tx.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(10), router)
        .await
        .expect("the router stops on shutdown")
        .expect("router task joins")
        .expect("a router stopped by shutdown returns Ok");
    status_owner.close().await.unwrap();
    db.node.shutdown().await.unwrap();
}

/// Containment at the session-reject site. A request whose session cannot be
/// resolved is refused at once (attempt bound 1). It has moved to processing, so
/// its refusal conflicts; the router logs that and dispatches the next request.
#[tokio::test]
async fn session_reject_refusal_failure_does_not_stop_routing_the_next() {
    let mut routing =
        start_routing_mode("session-reject-containment", RoutingMode::Healthy, false).await;
    let mut unresolvable = routing.create_request("session-reject-unresolvable").await;
    unresolvable.session_id = "session-reject-missing-session".to_owned();
    routing
        .set_lifecycle_state(&unresolvable, "processing")
        .await;
    let next = routing.create_request("session-reject-next").await;
    routing.request_tx.send(Ok(unresolvable)).await.unwrap();
    routing.request_tx.send(Ok(next)).await.unwrap();

    let dispatched = tokio::time::timeout(Duration::from_secs(10), routing.executor_rx.recv())
        .await
        .expect("the request after a refused one is dispatched, not stranded")
        .expect("the executor channel stays open");
    assert_eq!(dispatched.request_id, "session-reject-next");
    assert!(
        !routing.router.is_finished(),
        "a refusal conflict at the session-reject site must not stop the router"
    );
    assert_eq!(
        routing.lifecycle_state("session-reject-unresolvable").await,
        "processing",
        "the refused request keeps the state it had"
    );
    routing.stop().await;
}

/// The first run of the supervised router fails. The supervisor restarts the real
/// router, and the restarted router claims and dispatches a new Pending request.
#[tokio::test]
async fn a_restarted_router_routes_a_new_request_end_to_end() {
    let mut routing = start_routing_mode("restart-end-to-end", RoutingMode::Healthy, true).await;
    let request = routing.create_request("restart-end-to-end-request").await;
    routing.request_tx.send(Ok(request)).await.unwrap();

    let dispatched = tokio::time::timeout(Duration::from_secs(10), routing.executor_rx.recv())
        .await
        .expect("the restarted router dispatches the new request")
        .expect("the executor channel stays open");
    assert_eq!(dispatched.request_id, "restart-end-to-end-request");
    assert!(
        !routing.router.is_finished(),
        "the restarted router is still running"
    );
    routing.stop().await;
}
