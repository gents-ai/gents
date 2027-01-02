use super::super::startup::surface_failure_log::{FailureReport, SurfaceFailureLog};
use super::support::*;
use super::*;
use crate::runtime::status::RECONCILE_PHASE_EVENT_TARGET;
use anyhow::Result;
use gents_automation::triggers::runtime_snapshot::{ResolvedRuntimeSnapshot, UnavailableAgent};
use gents_protocol::node_readiness::ReconcilePhase;
use gents_store::config_client::write_telemetry::WRITE_ATTEMPT_EVENT_TARGET;
use gents_store::identity::NodeIdentity;
use gents_store::test_support::STALL_CEILING;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex as StdMutex;
use tracing::field::{Field, Visit};
use tracing::instrument::WithSubscriber;
use tracing_subscriber::layer::{Context as LayerContext, SubscriberExt};
use tracing_subscriber::{Layer, Registry};

#[derive(Clone)]
struct TransactionCapture {
    operation: &'static str,
    count: Arc<AtomicUsize>,
    notify: Arc<nuclei::sync::Notify>,
}

impl TransactionCapture {
    fn of(operation: &'static str) -> Self {
        Self {
            operation,
            count: Arc::new(AtomicUsize::new(0)),
            notify: Arc::new(nuclei::sync::Notify::new()),
        }
    }

    async fn reached(&self, count: usize) {
        loop {
            let notified = self.notify.notified();
            let mut notified = std::pin::pin!(notified);
            notified.as_mut().enable();
            if self.count.load(Ordering::Relaxed) >= count {
                return;
            }
            nuclei::time::timeout(STALL_CEILING, notified)
                .await
                .expect(self.operation);
        }
    }
}

#[derive(Default)]
struct TransactionOperationField(Option<String>);

impl Visit for TransactionOperationField {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "operation" {
            self.0 = Some(value.to_string());
        }
    }

    fn record_debug(&mut self, _field: &Field, _value: &dyn std::fmt::Debug) {}
}

impl<S> Layer<S> for TransactionCapture
where
    S: tracing::Subscriber,
{
    fn on_event(&self, event: &tracing::Event<'_>, _context: LayerContext<'_, S>) {
        if event.metadata().target() != WRITE_ATTEMPT_EVENT_TARGET {
            return;
        }
        let mut operation = TransactionOperationField::default();
        event.record(&mut operation);
        if operation.0.as_deref() == Some(self.operation) {
            self.count.fetch_add(1, Ordering::Relaxed);
            self.notify.notify_waiters();
        }
    }
}

#[derive(Clone, Default)]
struct ReconcilePhaseCapture {
    phases: Arc<StdMutex<Vec<String>>>,
}

impl ReconcilePhaseCapture {
    fn announced(&self) -> Vec<String> {
        self.phases.lock().expect("phase capture").clone()
    }
}

#[derive(Default)]
struct ReconcilePhaseField(Option<String>);

impl Visit for ReconcilePhaseField {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "reconcile_phase" {
            self.0 = Some(value.to_string());
        }
    }

    fn record_debug(&mut self, _field: &Field, _value: &dyn std::fmt::Debug) {}
}

impl<S> Layer<S> for ReconcilePhaseCapture
where
    S: tracing::Subscriber,
{
    fn on_event(&self, event: &tracing::Event<'_>, _context: LayerContext<'_, S>) {
        if event.metadata().target() != RECONCILE_PHASE_EVENT_TARGET {
            return;
        }
        let mut phase = ReconcilePhaseField::default();
        event.record(&mut phase);
        if let Some(phase) = phase.0 {
            self.phases.lock().expect("phase capture").push(phase);
        }
    }
}

pub(super) const TEST_CONTROL_WATCHER_TIMING: ControlWatcherTiming = ControlWatcherTiming {
    publication_wait: Duration::from_secs(60),
    debounce: Duration::from_millis(20),
    local_debounce: Duration::from_millis(20),
    settle_retry: Duration::from_millis(10),
    settle_window: Duration::from_millis(200),
    idle_sleep: Duration::from_secs(60),
};

pub(super) struct WatchedAgent {
    pub(super) node: Arc<defra_node::Node>,
    pub(super) agent: crate::Gents,
    pub(super) runtime_status: RuntimeStatusHandle,
    pub(super) tool_runtime: gents_tools::surface::ToolRuntimeContext,
}

impl WatchedAgent {
    pub(super) async fn start(
        fixture: &AgentRuntimeHome,
        tool_ceiling: ToolCeiling,
        plugin_home: Option<&std::path::Path>,
    ) -> Self {
        let node = fixture.home.node.clone();
        let agent = crate::Gents::from_default_agent_documents(
            node.clone(),
            fixture.home.node_identity.clone(),
            crate::runtime::agent::DocumentRuntimeOptions {
                backend_admission: Some(fixture.home.backend_admission()),
                tool_ceiling,
                plugin_home: plugin_home.map(std::path::Path::to_path_buf),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let runtime_status = RuntimeStatusHandle::new(node.clone(), agent.node_did().to_string());
        runtime_status
            .initialize_startup(agent.default_agent_did())
            .await
            .unwrap();
        let resolve_context = agent
            .document_runtime_context()
            .expect("document-backed agent");
        let tool_runtime = gents_tools::surface::ToolRuntimeContext::new_with_node_did(
            node.clone(),
            gents_session::mcp::pool::McpPool::default(),
            gents_session::mcp::health::ServiceHealthMap::default(),
            "localhost",
            None,
            agent.node_did(),
            Some(resolve_context.identity.clone()),
        )
        .with_plugins(resolve_context.plugins.clone());
        Self {
            node,
            agent,
            runtime_status,
            tool_runtime,
        }
    }

    pub(super) fn subscribe(&self) -> super::super::control_watcher::ControlSubscription {
        subscribe_control_changes(&self.node).unwrap()
    }

    pub(super) fn spawn(
        &self,
        subscription: super::super::control_watcher::ControlSubscription,
        timing: ControlWatcherTiming,
        dispatch: Option<tracing::Dispatch>,
    ) -> Watcher {
        let (shutdown, shutdown_rx) = watch::channel(false);
        let (proposals_tx, proposals) = mpsc::channel(8);
        let (health, health_events_rx) = nuclei::sync::mpsc::channel::<()>(1);
        let (placement, placement_resolves) = watch::channel(0);
        let run = run_control_watcher_with_timing(
            ControlWatcherInputs {
                node: self.node.clone(),
                backend_admission: self.agent.backend_admission.clone(),
                subscription,
                node_did: self.agent.node_did().to_string(),
                resolve_context: self
                    .agent
                    .document_runtime_context()
                    .cloned()
                    .expect("document-backed agent"),
                tool_runtime: self.tool_runtime.clone(),
                system_log: false,
                proposals_tx,
                runtime_status: self.runtime_status.clone(),
                health_events_rx,
                placement_resolves,
                shutdown: shutdown_rx,
                surface_failures: Default::default(),
            },
            timing,
        );
        let task = match dispatch {
            Some(dispatch) => nuclei::spawn(run.with_subscriber(dispatch)),
            None => nuclei::spawn(run),
        };
        Watcher {
            proposals,
            health,
            placement,
            shutdown,
            task,
        }
    }
}

pub(super) struct Watcher {
    pub(super) proposals: mpsc::Receiver<ResolvedRuntimeSnapshot>,
    pub(super) health: nuclei::sync::mpsc::Sender<()>,
    placement: watch::Sender<u64>,
    shutdown: watch::Sender<bool>,
    pub(super) task: nuclei::task::Task<Result<()>>,
}

impl Watcher {
    pub(super) async fn next_proposal(&mut self, what: &str) -> ResolvedRuntimeSnapshot {
        nuclei::time::timeout(STALL_CEILING, self.proposals.recv())
            .await
            .expect(what)
            .expect("proposal channel")
    }

    pub(super) async fn stop(self) {
        let _ = self.shutdown.send(true);
        nuclei::time::timeout(STALL_CEILING, self.task)
            .await
            .expect("the watcher stops on shutdown")
            .unwrap();
    }
}

async fn update_node_enabled(
    access: &gents_store::config_client::ConfigAccess,
    node_did: &str,
    enabled: bool,
) {
    merge_fixture_document(
        access,
        "test.node.enabled",
        gents_store::collection::Collection::Node,
        node_did,
        node_did,
        serde_json::json!({"enabled": enabled}),
    )
    .await;
}

async fn write_documents(
    access: &gents_store::config_client::ConfigAccess,
    operation: &'static str,
    documents: Vec<(gents_store::collection::Collection, serde_json::Value)>,
) {
    let documents = documents
        .into_iter()
        .map(
            |(collection, value)| gents_documents::DesiredStateApplyDocument {
                collection,
                add: value.clone(),
                update: value,
            },
        )
        .collect();
    let plan = gents_documents::DesiredStateApplyPlan::new(documents).unwrap();
    access
        .transact_write(operation, |txn| {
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
}

#[nuclei::test]
async fn control_watcher_publishes_reconciled_snapshot_after_relevant_update() {
    crate::test_support::root::enable_scoped_event_capture();
    let fixture = held_runtime_fixture(
        "control-watcher",
        "backend-control",
        "http://127.0.0.1:8111/v1",
    )
    .await;
    let user_access = fixture.home.user_access.clone();
    let agent_access = agent_config_access(&fixture).await;
    assert_ne!(fixture.home.user.did(), fixture.home.node_identity.did());
    let watched = WatchedAgent::start(&fixture, ToolCeiling::meta_only(), None).await;
    let (node, agent) = (watched.node.clone(), &watched.agent);
    let reloads = TransactionCapture::of("load_runtime_document_view");
    let reload_count = Arc::clone(&reloads.count);
    let reload_notify = Arc::clone(&reloads.notify);
    let phases = ReconcilePhaseCapture::default();
    let announced_phases = phases.clone();
    let subscriber = Registry::default().with(reloads).with(phases);

    // DefraDB subscriptions are live-only.
    let subscription = watched.subscribe();
    write_documents(
        &user_access,
        "test.context.update",
        vec![(
            gents_store::collection::Collection::AgentContext,
            serde_json::json!({
                "node_did": agent.node_did(),
                "context_id": format!("{}:context", agent.default_agent_did()),
                "tools_id": format!("{}:tools", agent.default_agent_did()),
                "system_prompt": "updated prompt"
            }),
        )],
    )
    .await;

    let mut watcher = watched.spawn(
        subscription,
        TEST_CONTROL_WATCHER_TIMING,
        Some(subscriber.into()),
    );

    let snapshot = watcher
        .next_proposal("an observed control update must reach the reconcile owner")
        .await;
    assert_eq!(
        snapshot
            .agents
            .get(agent.default_agent_did())
            .expect("default agent in snapshot")
            .system_prompt,
        "updated prompt"
    );
    assert_eq!(
        announced_phases.announced(),
        ["debouncing", "resolving"],
        "an observed control update debounces before it resolves"
    );
    let resolving = fetch_runtime_status(node.as_ref(), agent.node_did()).await;
    assert_eq!(resolving.reconcile_phase, "resolving");

    watched
        .runtime_status
        .set_reconcile_phase(ReconcilePhase::Idle)
        .await;
    let settled = fetch_runtime_status(node.as_ref(), agent.node_did()).await;
    let reloaded = reload_notify.notified();
    let mut reloaded = std::pin::pin!(reloaded);
    reloaded.as_mut().enable();
    let loads_after_reconcile = reload_count.load(Ordering::Relaxed);
    assert!(
        loads_after_reconcile > 0,
        "runtime-view telemetry was captured"
    );
    assert!(
        nuclei::time::timeout(TEST_CONTROL_WATCHER_TIMING.settle_retry * 5, reloaded)
            .await
            .is_err(),
        "a visible reconcile must quiesce instead of polling the full runtime view"
    );
    let retried = fetch_runtime_status(node.as_ref(), agent.node_did()).await;
    assert_eq!(retried.reconcile_phase, "idle");
    assert_eq!(retried.updated_at, settled.updated_at);
    assert_eq!(
        reload_count.load(Ordering::Relaxed),
        loads_after_reconcile,
        "a visible reconcile must quiesce instead of polling the full runtime view"
    );

    let context_id = gents_store::graphql::escape_graphql_string(&format!(
        "{}:context",
        agent.default_agent_did()
    ));
    let observed = user_access
        .execute(&format!(
            r#"{{ AgentContext(filter: {{context_id: {{_eq: "{context_id}"}}}}) {{_docID}} }}"#
        ))
        .await
        .unwrap();
    let rows = observed["data"]["AgentContext"].as_array().unwrap();
    let [row] = rows.as_slice() else {
        panic!("fixture context must be unique")
    };
    let doc = escape_graphql_string(row["_docID"].as_str().unwrap());
    let mutation = format!(
        r#"mutation {{ update_AgentContext(docID: "{doc}", input: {{display_name: "Retagged context"}}) {{_docID}} }}"#
    );
    agent_access
        .write("test.context.metadata", &mutation)
        .await
        .unwrap();
    let repeated = watcher
        .next_proposal("metadata write must reach reconcile owner")
        .await;
    // A committed metadata edit is a new selected version, which admission
    // requires to be current (Lean `superseded_configuration_is_not_claimed`).
    assert_ne!(
        repeated.configuration_fingerprint(),
        snapshot.configuration_fingerprint()
    );
    assert_eq!(
        announced_phases.announced(),
        ["debouncing", "resolving", "debouncing", "resolving"],
        "a metadata-only observation debounces before it resolves"
    );

    watcher.stop().await;
}

#[nuclei::test]
async fn control_watcher_reconciles_a_local_write_without_the_replication_debounce() {
    let fixture = held_runtime_fixture(
        "control-watcher-local",
        "backend-control",
        "http://127.0.0.1:8111/v1",
    )
    .await;
    let agent_access = agent_config_access(&fixture).await;
    assert_ne!(fixture.home.user.did(), fixture.home.node_identity.did());
    let watched = WatchedAgent::start(&fixture, ToolCeiling::meta_only(), None).await;
    let agent = &watched.agent;
    let mut watcher = watched.spawn(
        watched.subscribe(),
        ControlWatcherTiming {
            debounce: Duration::from_secs(3600),
            ..TEST_CONTROL_WATCHER_TIMING
        },
        None,
    );

    write_documents(
        &agent_access,
        "test.context.local",
        vec![(
            gents_store::collection::Collection::AgentContext,
            serde_json::json!({
                "node_did": agent.node_did(),
                "context_id": format!("{}:context", agent.default_agent_did()),
                "tools_id": format!("{}:tools", agent.default_agent_did()),
                "system_prompt": "operator prompt"
            }),
        )],
    )
    .await;

    let snapshot = watcher
        .next_proposal("a local write must reconcile after the local debounce")
        .await;
    assert_eq!(
        snapshot
            .agents
            .get(agent.default_agent_did())
            .expect("default agent in snapshot")
            .system_prompt,
        "operator prompt"
    );

    watcher.stop().await;
}

#[test]
fn the_reconcile_deadline_matches_the_lean_model() {
    let base = nuclei::time::Instant::now();
    let at = |millis: u64| base + Duration::from_millis(millis);
    gents_lean_vocab::families::control_debounce_due::replay(|input| {
        let due = super::super::control_watcher::due(
            at(input.first_wake),
            at(input.now),
            Duration::from_millis(input.delay),
            Duration::from_millis(input.ceiling),
        );
        u64::try_from((due - base).as_millis()).unwrap()
    });
}

/// TLA `ControlDebounce` (`MCControlDebounceGreen`; without the ceiling,
/// `MCControlDebounceUncapped`).
#[nuclei::test]
async fn sustained_access_changes_do_not_starve_a_pending_control_change() {
    use events::Bus as _;
    let fixture = held_runtime_fixture(
        "control-watcher-busy",
        "backend-control",
        "http://127.0.0.1:8114/v1",
    )
    .await;
    let agent_access = agent_config_access(&fixture).await;
    let watched = WatchedAgent::start(&fixture, ToolCeiling::meta_only(), None).await;
    let agent = &watched.agent;
    let bus = Arc::new(events::ChannelBus::new());
    let subscription = super::super::control_watcher::subscribe_control_changes_with_access(
        &watched.node,
        bus.subscribe(&[events::EventName::AcpCacheInvalidated]),
    )
    .unwrap();
    let timing = ControlWatcherTiming {
        debounce: Duration::from_millis(200),
        local_debounce: Duration::from_millis(200),
        ..TEST_CONTROL_WATCHER_TIMING
    };
    let mut watcher = watched.spawn(subscription, timing, None);

    write_documents(
        &agent_access,
        "test.context.busy",
        vec![(
            gents_store::collection::Collection::AgentContext,
            serde_json::json!({
                "node_did": agent.node_did(),
                "context_id": format!("{}:context", agent.default_agent_did()),
                "tools_id": format!("{}:tools", agent.default_agent_did()),
                "system_prompt": "busy home prompt"
            }),
        )],
    )
    .await;
    let busy = nuclei::spawn({
        let bus = bus.clone();
        async move {
            let mut interval = nuclei::time::interval(timing.debounce / 4);
            interval.set_missed_tick_behavior(nuclei::time::MissedTickBehavior::Skip);
            loop {
                interval.tick().await;
                bus.publish(events::Message::acp_cache_invalidated(
                    events::AcpCacheInvalidatedData {
                        height: 0,
                        module_state_root: String::new(),
                        previous_root: String::new(),
                        entries_invalidated: 0,
                    },
                ));
            }
        }
    });

    let snapshot = watcher
        .next_proposal("a pending control change is reconciled while access changes keep arriving")
        .await;
    busy.abort();
    assert_eq!(
        snapshot
            .agents
            .get(agent.default_agent_did())
            .expect("default agent in snapshot")
            .system_prompt,
        "busy home prompt"
    );

    watcher.stop().await;
}

#[nuclei::test]
async fn control_watcher_demotes_and_recovers_agent_on_measured_health_flip() {
    crate::test_support::root::enable_scoped_event_capture();
    let fixture = held_runtime_fixture(
        "control-watcher-health",
        "backend-measured",
        "http://127.0.0.1:8113/v1",
    )
    .await;
    assert_ne!(fixture.home.user.did(), fixture.home.node_identity.did());
    let watched = WatchedAgent::start(&fixture, ToolCeiling::meta_only(), None).await;
    let backend_health = watched.agent.backend_health();
    let agent_did = watched.agent.default_agent_did().to_string();
    let phases = ReconcilePhaseCapture::default();
    let announced_phases = phases.clone();
    let subscriber = Registry::default().with(phases);

    let mut watcher = watched.spawn(
        watched.subscribe(),
        TEST_CONTROL_WATCHER_TIMING,
        Some(subscriber.into()),
    );

    nuclei::task::yield_now().await;

    backend_health
        .set_for_test(
            "backend-measured",
            gents_inference::backends::health::BackendHealthState::Unhealthy,
            3,
        )
        .await;
    watcher.health.send(()).await.unwrap();

    let snapshot = watcher
        .next_proposal("a measured-unhealthy transition must reach the reconcile owner")
        .await;
    assert_eq!(
        announced_phases.announced(),
        ["debouncing", "resolving"],
        "a measured-health transition debounces before it resolves"
    );
    assert!(
        !snapshot.agents.contains_key(&agent_did),
        "agent on a measured-unhealthy backend must leave the active set"
    );
    let reason = snapshot
        .unavailable_agents
        .get(&agent_did)
        .expect("unavailable reason for demoted agent");
    assert_eq!(
        reason.public_reason,
        AgentReadinessUnavailableReason::BackendTemporarilyUnavailable
    );
    let config = snapshot
        .backend_admission_configs
        .get("backend-measured")
        .expect("admission config for measured backend");
    assert!(config.measured_unhealthy);

    backend_health
        .set_for_test(
            "backend-measured",
            gents_inference::backends::health::BackendHealthState::Healthy,
            0,
        )
        .await;
    watcher.health.send(()).await.unwrap();

    let snapshot = watcher
        .next_proposal("a measured-healthy transition must reach the reconcile owner")
        .await;
    assert_eq!(
        announced_phases.announced(),
        ["debouncing", "resolving", "debouncing", "resolving"],
        "recovery debounces before it resolves"
    );
    assert!(
        snapshot.agents.contains_key(&agent_did),
        "agent must return to the active set after recovery"
    );
    assert!(
        !snapshot
            .backend_admission_configs
            .get("backend-measured")
            .expect("admission config after recovery")
            .measured_unhealthy
    );

    watcher.stop().await;
}

#[nuclei::test]
async fn control_watcher_recovers_after_resolve_error() {
    crate::test_support::root::enable_scoped_event_capture();
    let fixture = held_runtime_fixture(
        "control-watcher-recover",
        "backend-control-recover",
        "http://127.0.0.1:8112/v1",
    )
    .await;
    let user_access = fixture.home.user_access.clone();
    assert_ne!(fixture.home.user.did(), fixture.home.node_identity.did());
    let watched = WatchedAgent::start(&fixture, ToolCeiling::meta_only(), None).await;
    let (node, agent) = (watched.node.clone(), &watched.agent);
    let reloads = TransactionCapture::of("load_runtime_document_view");
    let reload_count = Arc::clone(&reloads.count);
    let subscriber = Registry::default().with(reloads);

    let mut watcher = watched.spawn(
        watched.subscribe(),
        TEST_CONTROL_WATCHER_TIMING,
        Some(subscriber.into()),
    );

    nuclei::task::yield_now().await;
    update_node_enabled(&user_access, agent.node_did(), false).await;

    let failed_status =
        wait_for_runtime_reconcile_phase(node.as_ref(), agent.node_did(), "idle").await;
    assert_eq!(failed_status.active_generation, 0);
    assert_eq!(failed_status.last_reconcile_result, "error");
    assert!(!failed_status.last_reconcile_error.is_empty());
    assert!(watcher.proposals.try_recv().is_err());
    assert!(
        reload_count.load(Ordering::Relaxed) > 1,
        "a transient resolution failure must retry during the settle window"
    );

    update_node_enabled(&user_access, agent.node_did(), true).await;

    let snapshot = watcher
        .next_proposal("a re-enabled Node must reach the reconcile owner")
        .await;
    assert_eq!(snapshot.default_agent_did, agent.default_agent_did());

    watcher.stop().await;
}

#[nuclei::test]
async fn control_watcher_resolves_context_tools_into_reconciled_tool_surface() {
    let fixture = held_runtime_fixture(
        "control-watcher-tools",
        "backend-control-tools",
        "http://127.0.0.1:8113/v1",
    )
    .await;
    let user_access = fixture.home.user_access.clone();
    assert_ne!(fixture.home.user.did(), fixture.home.node_identity.did());
    let watched = WatchedAgent::start(&fixture, ToolCeiling::readonly(), None).await;
    let agent = &watched.agent;
    let mut watcher = watched.spawn(watched.subscribe(), TEST_CONTROL_WATCHER_TIMING, None);

    nuclei::task::yield_now().await;

    // Under document ACP the WorkspaceRoot policy is always explicit, so host
    // tools need a User-published root the Agent is granted to read.
    let root = tempfile::tempdir().unwrap();
    let root_path = std::fs::canonicalize(root.path()).unwrap();
    let root_text = root_path.to_string_lossy().into_owned();
    gents_session::surface_root::root_publication::set_workspace_root_with_readers(
        &user_access,
        agent.node_did(),
        &root_text,
        None,
        true,
        &[agent.default_agent_did().to_owned()],
    )
    .await
    .unwrap();
    let tools: Tools = serde_json::from_value(serde_json::json!({
        "tools_id": format!("{}:tools", agent.default_agent_did()),
        "node_did": agent.node_did(),
        "display_name": "Read tools",
        "host": {"files": {"mode": "ReadOnly"}, "root": root_text}
    }))
    .unwrap();
    gents_documents::write_tools_document(
        &user_access,
        &tools,
        &gents_inference::resolved::ProviderProfilePolicy,
    )
    .await
    .unwrap();

    // The WorkspaceRoot and Tools writes are separate control changes; under
    // load the debounce can propose the root alone first. Take the first
    // proposal that reflects the published Tools document.
    let tool_names = loop {
        let tool_names = watcher
            .next_proposal("the published Tools document reaches the reconciled tool surface")
            .await
            .tool_surfaces
            .get(agent.default_agent_did())
            .expect("default agent tool surface")
            .tool_names();
        if tool_names.contains(&"read".to_string()) {
            break tool_names;
        }
    };
    assert!(tool_names.contains(&"list_files".to_string()));
    assert!(!tool_names.contains(&"discover_tools".to_string()));

    watcher.stop().await;
}

#[nuclei::test]
async fn control_watcher_settles_when_an_unselected_agent_is_permanently_invalid() {
    let fixture = held_runtime_fixture(
        "control-watcher-settle",
        "backend-settle",
        "http://127.0.0.1:8114/v1",
    )
    .await;
    let user_access = fixture.home.user_access.clone();
    assert_ne!(fixture.home.user.did(), fixture.home.node_identity.did());
    let watched = WatchedAgent::start(&fixture, ToolCeiling::meta_only(), None).await;
    let node = watched.node.clone();
    let node_did = watched.agent.node_did().to_string();
    let selected_agent_did = watched.agent.default_agent_did().to_string();

    let backend = gents_inference::backends::registry::lookup_backend(
        node.as_ref(),
        &node_did,
        "backend-settle",
    )
    .await
    .unwrap()
    .expect("configured backend document");
    let advertised = |model_name: &str| gents_documents::AdvertisedModel {
        model_name: model_name.into(),
        display_name: None,
        context_window: None,
        max_context_window: None,
        max_output_tokens: None,
        reasoning_efforts: None,
    };
    let catalog = |observed_at: &str, models: Vec<gents_documents::AdvertisedModel>| {
        gents_documents::BackendModelCatalog {
            node_did: None,
            observed_at: observed_at.into(),
            models,
        }
    };
    let runtime_access =
        gents_store::config_client::ConfigAccess::local_as(node.clone(), node_did.parse().unwrap());
    let first_catalog = catalog(
        "2026-01-01T00:00:00Z",
        vec![advertised("default"), advertised("retired-model")],
    );
    runtime_access
        .transact_write("test.catalog.initial", |txn| {
            let catalog = first_catalog.clone();
            let backend = &backend;
            Box::pin(async move {
                gents_inference::backends::registry::record_model_catalog_in_txn(
                    txn, backend, catalog,
                )
                .await
            })
        })
        .await
        .unwrap();

    let subscription = watched.subscribe();
    let spare = gents_store::identity::provision_agent_identity_authorized(
        &node,
        fixture.home.store.node_identity.as_ref(),
        &fixture.home.user.did().parse().unwrap(),
    )
    .await
    .unwrap();
    let spare_agent_did = spare.agent_did.clone();
    let spare_profile_id = format!("{spare_agent_did}:inference");
    write_documents(
        &user_access,
        "test.settle.spare",
        vec![
            (
                gents_store::collection::Collection::InferenceProfile,
                serde_json::json!({
                    "node_did": node_did,
                    "profile_id": spare_profile_id,
                    "backend_id": "backend-settle",
                    "model_name": "retired-model"
                }),
            ),
            (
                gents_store::collection::Collection::Agent,
                serde_json::json!({
                    "node_did": node_did,
                    "agent_did": spare_agent_did,
                    "creation_nonce": spare.creation_nonce,
                    "inference_profile_id": spare_profile_id
                }),
            ),
        ],
    )
    .await;
    let final_catalog = catalog("2026-01-02T00:00:00Z", vec![advertised("default")]);
    runtime_access
        .transact_write("test.catalog.final", |txn| {
            let catalog = final_catalog.clone();
            let backend = &backend;
            Box::pin(async move {
                gents_inference::backends::registry::record_model_catalog_in_txn(
                    txn, backend, catalog,
                )
                .await
            })
        })
        .await
        .unwrap();

    let mut watcher = watched.spawn(subscription, TEST_CONTROL_WATCHER_TIMING, None);

    let snapshot = watcher
        .next_proposal("a permanently invalid unselected agent must not hold reconciliation")
        .await;
    assert!(snapshot.agents.contains_key(&selected_agent_did));
    assert!(!snapshot.agents.contains_key(&spare_agent_did));
    assert_eq!(
        snapshot
            .unavailable_agents
            .get(&spare_agent_did)
            .expect("unavailable reason for the invalid agent")
            .public_reason,
        AgentReadinessUnavailableReason::InferenceProfileInvalid
    );

    watcher.stop().await;

    let view = crate::runtime::agent::document_view::load_document_runtime_view(&node, &node_did)
        .await
        .unwrap();
    assert!(
        view.pending_visibility_details(true).is_empty(),
        "permanently invalid inference selection is not a pending document: {:?}",
        view.pending_visibility_details(true)
    );
}

async fn write_tools_naming_plugin(
    access: &gents_store::config_client::ConfigAccess,
    node_did: &str,
    tools_id: &str,
) {
    let tools: Tools = serde_json::from_value(serde_json::json!({
        "tools_id": tools_id,
        "node_did": node_did,
        "integrations": {"plugins": [{"plugin": "fixture/list_files"}]},
    }))
    .unwrap();
    gents_documents::write_tools_document(
        access,
        &tools,
        &gents_inference::resolved::ProviderProfilePolicy,
    )
    .await
    .unwrap();
}

fn installed_record() -> gents_pack::plugin::store::InstalledPlugin {
    serde_json::from_value(serde_json::json!({
        "namespace": "fixture",
        "name": "list_files",
        "version": "0.1.0",
        "digest": format!("sha256:{}", "b".repeat(64)),
        "language": "rust",
        "declaration": {
            "name": "list_files",
            "description": "lists files",
            "artifact": "plugins/list_files.afb",
            "language": "rust",
            "input_schema": {"type": "object"}
        }
    }))
    .unwrap()
}

fn installed_pack() -> gents_pack::pack::PackIdentity {
    gents_pack::pack::PackIdentity {
        installation_doc_id: None,
        agent_bindings: Default::default(),
        coordinate: "fixture/list_files".to_owned(),
        version: "0.1.0".to_owned(),
        digest: "sha256:pack-digest".to_owned(),
        collections: Vec::new(),
        plugins: vec![gents_pack::pack::InstalledPackPlugin {
            name: "list_files".to_owned(),
            digest: installed_record().digest,
        }],
        dependencies: Vec::new(),
        explicit: true,
    }
}

#[nuclei::test]
async fn control_watcher_proposes_a_new_fingerprint_when_the_named_plugin_installs() {
    let fixture = AgentRuntimeHome::start(
        "control-watcher-plugin-install",
        None,
        "http://127.0.0.1:8115/v1",
        1,
        "healthy",
    )
    .await;
    let plugin_home = tempfile::tempdir().unwrap();
    let watched =
        WatchedAgent::start(&fixture, ToolCeiling::meta_only(), Some(plugin_home.path())).await;
    let node_did = watched.agent.node_did().to_string();
    let agent_did = watched.agent.default_agent_did().to_string();
    let mut watcher = watched.spawn(watched.subscribe(), TEST_CONTROL_WATCHER_TIMING, None);
    nuclei::task::yield_now().await;

    write_tools_naming_plugin(
        &fixture.home.user_access,
        &node_did,
        &format!("{agent_did}:tools"),
    )
    .await;
    let absent = watcher
        .next_proposal("the Tools write naming a missing plugin must reach the reconcile owner")
        .await;
    assert_eq!(
        absent.unavailable_agents[&agent_did].public_reason,
        AgentReadinessUnavailableReason::ToolSurfaceUnavailable,
        "while the plugin is missing the agent's tools cannot build"
    );

    gents_pack::plugin::store::write_record(plugin_home.path(), &installed_record()).unwrap();
    let pack = installed_pack();
    record_plugin_change(&fixture, plugin_home.path(), &pack.coordinate, Some(&pack)).await;
    let installed = watcher
        .next_proposal("a pack install must wake the reconcile owner")
        .await;
    assert_ne!(
        installed.configuration_fingerprint(),
        absent.configuration_fingerprint(),
        "the installed plugin identity must change the resolved fingerprint"
    );

    record_plugin_change(&fixture, plugin_home.path(), &pack.coordinate, Some(&pack)).await;
    let reinstalled = watcher
        .next_proposal("the reinstall observation must reach the reconcile owner")
        .await;
    assert_eq!(
        reinstalled.configuration_fingerprint(),
        installed.configuration_fingerprint(),
        "a same-digest reinstall must not produce a new fingerprint"
    );
    assert!(
        nuclei::time::timeout(
            TEST_CONTROL_WATCHER_TIMING.settle_window,
            watcher.proposals.recv()
        )
        .await
        .is_err(),
        "a settled same-fingerprint observation must not keep proposing"
    );

    watcher.stop().await;
}

#[nuclei::test]
async fn control_watcher_wake_follows_the_lean_tool_admission_model() {
    use gents_lean_vocab::families::tool_admission_watcher_wake;
    for case in gents_lean_vocab::families::tool_admission_watcher_wake::cases::<
        String,
        AgentReadinessUnavailableReason,
    >() {
        let fixture = AgentRuntimeHome::start(
            "control-watcher-unbuildable-tools",
            None,
            "http://127.0.0.1:8116/v1",
            1,
            "healthy",
        )
        .await;
        let plugin_home = tempfile::tempdir().unwrap();
        let watched =
            WatchedAgent::start(&fixture, ToolCeiling::meta_only(), Some(plugin_home.path())).await;
        let node_did = watched.agent.node_did().to_string();
        let agent_did = watched.agent.default_agent_did().to_string();
        match case.input.admission.as_str() {
            "fails_to_build" => {
                write_tools_naming_plugin(
                    &fixture.home.user_access,
                    &node_did,
                    &format!("{agent_did}:tools"),
                )
                .await
            }
            "builds" => {
                let tools: Tools = serde_json::from_value(serde_json::json!({
                    "tools_id": format!("{agent_did}:tools"),
                    "node_did": node_did,
                }))
                .unwrap();
                gents_documents::write_tools_document(
                    &fixture.home.user_access,
                    &tools,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
                .unwrap();
            }
            other => panic!("unmodeled tool admission {other}"),
        }
        let mut watcher = watched.spawn(watched.subscribe(), TEST_CONTROL_WATCHER_TIMING, None);

        watcher.health.send(()).await.unwrap();
        let proposal = watcher
            .next_proposal("the health event must reach the reconcile owner")
            .await;
        case.check(tool_admission_watcher_wake::StandingOutput {
            runnable: proposal.agents.contains_key(&agent_did),
            reason: proposal
                .unavailable_agents
                .get(&agent_did)
                .map(|unavailable| unavailable.public_reason),
        });

        watcher.stop().await;
    }
}

#[nuclei::test]
async fn control_watcher_coalesces_multi_document_batch_into_single_reload() {
    crate::test_support::root::enable_scoped_event_capture();
    let fixture = held_runtime_fixture(
        "control-watcher-batch-coalesce",
        "backend-batch-coalesce",
        "http://127.0.0.1:8117/v1",
    )
    .await;
    let user_access = fixture.home.user_access.clone();
    let watched = WatchedAgent::start(&fixture, ToolCeiling::meta_only(), None).await;
    let agent = &watched.agent;
    let reloads = TransactionCapture::of("load_runtime_document_view");
    let reload_count = Arc::clone(&reloads.count);
    let reload_notify = Arc::clone(&reloads.notify);
    let subscriber = Registry::default().with(reloads);

    let mut watcher = watched.spawn(
        watched.subscribe(),
        TEST_CONTROL_WATCHER_TIMING,
        Some(subscriber.into()),
    );

    let loaded = reload_notify.notified();
    let mut loaded = std::pin::pin!(loaded);
    loaded.as_mut().enable();
    if reload_count.load(Ordering::Relaxed) == 0 {
        nuclei::time::timeout(STALL_CEILING, loaded)
            .await
            .expect("initial startup view load");
    }
    assert_eq!(reload_count.load(Ordering::Relaxed), 1);

    write_documents(
        &user_access,
        "test.batch.three_docs",
        vec![
            (
                gents_store::collection::Collection::AgentContext,
                serde_json::json!({
                    "node_did": agent.node_did(),
                    "context_id": format!("{}:context", agent.default_agent_did()),
                    "tools_id": format!("{}:tools", agent.default_agent_did()),
                    "system_prompt": "coalesced prompt"
                }),
            ),
            (
                gents_store::collection::Collection::Task,
                serde_json::json!({
                    "node_did": agent.node_did(),
                    "task_id": "task-coalesced",
                    "agent_did": agent.default_agent_did(),
                    "prompt_template": "hello"
                }),
            ),
            (
                gents_store::collection::Collection::Schedule,
                serde_json::json!({
                    "node_did": agent.node_did(),
                    "schedule_id": "schedule-coalesced",
                    "cadence": {"kind": "interval", "interval_secs": 60}
                }),
            ),
        ],
    )
    .await;

    let snapshot = watcher
        .next_proposal("coalesced batch must propose once")
        .await;
    assert_eq!(
        snapshot
            .agents
            .get(agent.default_agent_did())
            .expect("default agent")
            .system_prompt,
        "coalesced prompt"
    );
    assert_eq!(
        reload_count.load(Ordering::Relaxed),
        2,
        "a multi-document batch must reload document_view only once after settling"
    );

    watcher.stop().await;
}

#[nuclei::test]
async fn control_watcher_reloads_for_a_changed_model_list_but_not_for_a_later_probe() {
    crate::test_support::root::enable_scoped_event_capture();
    let fixture = held_runtime_fixture(
        "control-watcher-observation",
        "backend-observation",
        "http://127.0.0.1:8118/v1",
    )
    .await;
    let watched = WatchedAgent::start(&fixture, ToolCeiling::meta_only(), None).await;
    let node = watched.node.clone();
    let node_did = watched.agent.node_did().to_string();
    let backend = gents_inference::backends::registry::lookup_backend(
        node.as_ref(),
        &node_did,
        "backend-observation",
    )
    .await
    .unwrap()
    .expect("configured backend document");
    let runtime_access =
        gents_store::config_client::ConfigAccess::local_as(node.clone(), node_did.parse().unwrap());
    let record = |observed_at: &'static str, names: &'static [&'static str]| {
        let catalog = gents_documents::BackendModelCatalog {
            node_did: backend.catalog_scope().map(str::to_owned),
            observed_at: observed_at.into(),
            models: names
                .iter()
                .map(|name| gents_documents::AdvertisedModel {
                    model_name: (*name).into(),
                    display_name: None,
                    context_window: None,
                    max_context_window: None,
                    max_output_tokens: None,
                    reasoning_efforts: None,
                })
                .collect(),
        };
        let (access, backend) = (&runtime_access, &backend);
        async move {
            access
                .transact_write("test.catalog", |txn| {
                    let catalog = catalog.clone();
                    Box::pin(async move {
                        gents_inference::backends::registry::record_model_catalog_in_txn(
                            txn, backend, catalog,
                        )
                        .await
                    })
                })
                .await
                .unwrap()
        }
    };

    record("2026-01-01T00:00:00Z", &["default"]).await;

    let loads = TransactionCapture::of("load_runtime_document_view");
    let checks = TransactionCapture::of("check_backend_observation_changes");
    let phases = ReconcilePhaseCapture::default();
    let subscriber = Registry::default()
        .with(loads.clone())
        .with(checks.clone())
        .with(phases.clone());
    let watcher = watched.spawn(
        watched.subscribe(),
        TEST_CONTROL_WATCHER_TIMING,
        Some(subscriber.into()),
    );
    loads.reached(1).await;
    record("2026-01-02T00:00:00Z", &["default"]).await;
    checks.reached(1).await;
    // The watcher announces a reload before it sees the stop.
    watcher.stop().await;
    assert_eq!(
        loads.count.load(Ordering::Relaxed),
        1,
        "a later probe alone must not reload the configuration"
    );
    assert!(
        phases.announced().is_empty(),
        "a later probe alone must not reload the configuration"
    );

    let loads = TransactionCapture::of("load_runtime_document_view");
    let subscriber = Registry::default().with(loads.clone());
    let watcher = watched.spawn(
        watched.subscribe(),
        TEST_CONTROL_WATCHER_TIMING,
        Some(subscriber.into()),
    );
    loads.reached(1).await;
    record("2026-01-03T00:00:00Z", &["default", "added"]).await;
    loads.reached(2).await;
    watcher.stop().await;
}

#[derive(Clone, Default)]
struct SurfaceLogCapture {
    events: Arc<StdMutex<Vec<(tracing::Level, String)>>>,
}

#[derive(Default)]
struct SurfaceLogMessage(String);

impl Visit for SurfaceLogMessage {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.0 = format!("{value:?}");
        }
    }
}

impl<S> Layer<S> for SurfaceLogCapture
where
    S: tracing::Subscriber,
{
    fn on_event(&self, event: &tracing::Event<'_>, _context: LayerContext<'_, S>) {
        let mut message = SurfaceLogMessage::default();
        event.record(&mut message);
        self.events
            .lock()
            .expect("surface log capture")
            .push((*event.metadata().level(), message.0));
    }
}

fn surface_announcements(events: &StdMutex<Vec<(tracing::Level, String)>>) -> usize {
    events
        .lock()
        .expect("surface log capture")
        .iter()
        .filter(|(level, message)| {
            *level == tracing::Level::ERROR
                && message == "agent_config tool surface unavailable; running without it"
        })
        .count()
}

fn surface_recoveries(events: &StdMutex<Vec<(tracing::Level, String)>>) -> usize {
    events
        .lock()
        .expect("surface log capture")
        .iter()
        .filter(|(level, message)| {
            *level == tracing::Level::INFO && message == "tool surface recovered"
        })
        .count()
}

#[nuclei::test]
async fn control_watcher_announces_a_surface_failure_once_and_its_recovery_once() {
    let fixture = AgentRuntimeHome::start(
        "control-watcher-surface-episode",
        None,
        "http://127.0.0.1:8118/v1",
        1,
        "healthy",
    )
    .await;
    let plugin_home = tempfile::tempdir().unwrap();
    let watched =
        WatchedAgent::start(&fixture, ToolCeiling::meta_only(), Some(plugin_home.path())).await;
    let node_did = watched.agent.node_did().to_string();
    let agent_did = watched.agent.default_agent_did().to_string();
    let capture = SurfaceLogCapture::default();
    let events = Arc::clone(&capture.events);
    let subscriber = Registry::default().with(capture);
    let mut watcher = watched.spawn(
        watched.subscribe(),
        TEST_CONTROL_WATCHER_TIMING,
        Some(subscriber.into()),
    );
    nuclei::task::yield_now().await;

    write_tools_naming_plugin(
        &fixture.home.user_access,
        &node_did,
        &format!("{agent_did}:tools"),
    )
    .await;
    let failed = watcher
        .next_proposal("the Tools write naming a missing plugin must reach the reconcile owner")
        .await;
    assert_eq!(
        failed.unavailable_agents[&agent_did].public_reason,
        AgentReadinessUnavailableReason::ToolSurfaceUnavailable,
    );
    assert_eq!(
        surface_announcements(&events),
        1,
        "the first failed build is announced"
    );

    gents_pack::plugin::store::write_record(plugin_home.path(), &installed_record()).unwrap();
    let pack = installed_pack();
    record_plugin_change(&fixture, plugin_home.path(), &pack.coordinate, Some(&pack)).await;
    let installed = watcher
        .next_proposal("a pack install must wake the reconcile owner")
        .await;
    assert!(
        !installed.unavailable_agents.contains_key(&agent_did),
        "an installed plugin makes the agent's tool surface buildable"
    );
    assert_eq!(
        surface_recoveries(&events),
        1,
        "the recovery is announced once"
    );

    record_plugin_change(&fixture, plugin_home.path(), &pack.coordinate, Some(&pack)).await;
    let rebuilt = watcher
        .next_proposal("the reinstall observation must reach the reconcile owner")
        .await;
    assert_eq!(
        rebuilt.configuration_fingerprint(),
        installed.configuration_fingerprint(),
    );
    assert_eq!(
        surface_recoveries(&events),
        1,
        "a clean rebuild after recovery announces nothing"
    );
    assert_eq!(surface_announcements(&events), 1);

    watcher.stop().await;
}

async fn resolve_round(watched: &WatchedAgent) -> ResolvedRuntimeSnapshot {
    super::super::startup::snapshot::resolve_startup_snapshot(&watched.agent)
        .await
        .unwrap()
}

async fn demote_round(
    watched: &WatchedAgent,
    snapshot: &mut ResolvedRuntimeSnapshot,
    failures: &mut SurfaceFailureLog,
) {
    super::super::startup::snapshot::demote_unbuildable_agents(
        false,
        &watched.tool_runtime,
        snapshot,
        nuclei::time::Instant::now() + gents_tools::surface::PUBLICATION_WAIT,
        failures,
    )
    .await
    .unwrap();
}

#[nuclei::test]
async fn demote_unbuildable_agents_clears_removed_agents() {
    let fixture = AgentRuntimeHome::start(
        "control-watcher-direct-clears",
        None,
        "http://127.0.0.1:8119/v1",
        1,
        "healthy",
    )
    .await;
    let plugin_home = tempfile::tempdir().unwrap();
    let watched =
        WatchedAgent::start(&fixture, ToolCeiling::meta_only(), Some(plugin_home.path())).await;
    let agent_did = watched.agent.default_agent_did().to_string();
    let mut failures = SurfaceFailureLog::new();
    let failure = UnavailableAgent::new(
        AgentReadinessUnavailableReason::ToolSurfaceUnavailable,
        "building tool surface: earlier failure".to_string(),
    )
    .with_tool_surface_build_failure(true);
    failures.note_failure(&agent_did, &failure, |_| {});

    let mut snapshot = resolve_round(&watched).await;
    snapshot.agents.remove(&agent_did);
    demote_round(&watched, &mut snapshot, &mut failures).await;

    assert_eq!(
        failures.note_failure(&agent_did, &failure, |_| {}),
        FailureReport::Announce,
        "an agent that left the snapshot starts a new failure episode"
    );
}

#[nuclei::test]
async fn demote_unbuildable_agents_logs_recovery_once() {
    let fixture = AgentRuntimeHome::start(
        "control-watcher-direct-recovery",
        None,
        "http://127.0.0.1:8120/v1",
        1,
        "healthy",
    )
    .await;
    let plugin_home = tempfile::tempdir().unwrap();
    let watched =
        WatchedAgent::start(&fixture, ToolCeiling::meta_only(), Some(plugin_home.path())).await;
    let node_did = watched.agent.node_did().to_string();
    let agent_did = watched.agent.default_agent_did().to_string();
    let capture = SurfaceLogCapture::default();
    let events = Arc::clone(&capture.events);
    let _subscriber = tracing::subscriber::set_default(Registry::default().with(capture));
    let mut failures = SurfaceFailureLog::new();

    write_tools_naming_plugin(
        &fixture.home.user_access,
        &node_did,
        &format!("{agent_did}:tools"),
    )
    .await;
    let mut snapshot = resolve_round(&watched).await;
    demote_round(&watched, &mut snapshot, &mut failures).await;
    assert_eq!(surface_announcements(&events), 1);

    gents_pack::plugin::store::write_record(plugin_home.path(), &installed_record()).unwrap();
    let pack = installed_pack();
    record_plugin_change(&fixture, plugin_home.path(), &pack.coordinate, Some(&pack)).await;
    let mut snapshot = resolve_round(&watched).await;
    demote_round(&watched, &mut snapshot, &mut failures).await;
    assert!(
        snapshot.agents.contains_key(&agent_did),
        "the installed plugin makes the agent's tool surface buildable"
    );
    assert_eq!(
        surface_recoveries(&events),
        1,
        "the recovery is announced once"
    );

    let mut snapshot = resolve_round(&watched).await;
    demote_round(&watched, &mut snapshot, &mut failures).await;
    assert_eq!(
        surface_recoveries(&events),
        1,
        "a clean rebuild after recovery announces nothing"
    );
}

#[nuclei::test]
async fn demote_unbuildable_agents_marks_the_entry_it_demotes() {
    let fixture = AgentRuntimeHome::start(
        "control-watcher-direct-marks",
        None,
        "http://127.0.0.1:8121/v1",
        1,
        "healthy",
    )
    .await;
    let plugin_home = tempfile::tempdir().unwrap();
    let watched =
        WatchedAgent::start(&fixture, ToolCeiling::meta_only(), Some(plugin_home.path())).await;
    let node_did = watched.agent.node_did().to_string();
    let agent_did = watched.agent.default_agent_did().to_string();
    let mut failures = SurfaceFailureLog::new();

    write_tools_naming_plugin(
        &fixture.home.user_access,
        &node_did,
        &format!("{agent_did}:tools"),
    )
    .await;
    let mut snapshot = resolve_round(&watched).await;
    demote_round(&watched, &mut snapshot, &mut failures).await;

    assert!(
        snapshot.unavailable_agents[&agent_did].tool_surface_build_failure,
        "a demoted build failure carries the marker"
    );
    assert!(
        !UnavailableAgent::new(
            AgentReadinessUnavailableReason::ToolSurfaceUnavailable,
            "x".to_string(),
        )
        .tool_surface_build_failure,
        "an entry made elsewhere does not carry the marker"
    );
}

#[nuclei::test]
async fn demote_unbuildable_agents_announces_each_failure_episode_and_its_recovery_once() {
    let fixture = AgentRuntimeHome::start(
        "control-watcher-direct-episodes",
        None,
        "http://127.0.0.1:8122/v1",
        1,
        "healthy",
    )
    .await;
    let plugin_home = tempfile::tempdir().unwrap();
    let watched =
        WatchedAgent::start(&fixture, ToolCeiling::meta_only(), Some(plugin_home.path())).await;
    let node_did = watched.agent.node_did().to_string();
    let agent_did = watched.agent.default_agent_did().to_string();
    let capture = SurfaceLogCapture::default();
    let events = Arc::clone(&capture.events);
    let _subscriber = tracing::subscriber::set_default(Registry::default().with(capture));
    let mut failures = SurfaceFailureLog::new();

    write_tools_naming_plugin(
        &fixture.home.user_access,
        &node_did,
        &format!("{agent_did}:tools"),
    )
    .await;

    let mut snapshot = resolve_round(&watched).await;
    demote_round(&watched, &mut snapshot, &mut failures).await;
    assert!(
        snapshot.unavailable_agents.contains_key(&agent_did),
        "a missing plugin demotes the agent's tool surface"
    );
    assert_eq!(
        surface_announcements(&events),
        1,
        "the first failed build is announced"
    );

    let mut snapshot = resolve_round(&watched).await;
    demote_round(&watched, &mut snapshot, &mut failures).await;
    assert_eq!(
        surface_announcements(&events),
        1,
        "a repeat of the same failure is not announced"
    );

    let mut snapshot = resolve_round(&watched).await;
    snapshot.agents.remove(&agent_did);
    demote_round(&watched, &mut snapshot, &mut failures).await;
    let mut snapshot = resolve_round(&watched).await;
    demote_round(&watched, &mut snapshot, &mut failures).await;
    assert_eq!(
        surface_announcements(&events),
        2,
        "an agent that left the snapshot starts a new failure episode"
    );

    gents_pack::plugin::store::write_record(plugin_home.path(), &installed_record()).unwrap();
    let pack = installed_pack();
    record_plugin_change(&fixture, plugin_home.path(), &pack.coordinate, Some(&pack)).await;
    let mut snapshot = resolve_round(&watched).await;
    demote_round(&watched, &mut snapshot, &mut failures).await;
    assert!(
        snapshot.agents.contains_key(&agent_did),
        "the installed plugin makes the agent's tool surface buildable"
    );
    assert_eq!(
        surface_recoveries(&events),
        1,
        "the recovery is announced once"
    );

    let mut snapshot = resolve_round(&watched).await;
    demote_round(&watched, &mut snapshot, &mut failures).await;
    assert_eq!(
        surface_recoveries(&events),
        1,
        "a clean rebuild after recovery announces nothing"
    );
    assert_eq!(surface_announcements(&events), 2);
}

fn move_to_unavailable(
    snapshot: &mut ResolvedRuntimeSnapshot,
    agent_did: &str,
    reason: AgentReadinessUnavailableReason,
) {
    snapshot.agents.remove(agent_did);
    snapshot.unavailable_agents.insert(
        agent_did.to_string(),
        UnavailableAgent::new(reason, "backend is down".to_string()),
    );
}

#[nuclei::test]
async fn an_unavailable_backend_keeps_its_agents_failure_entry() {
    let fixture = AgentRuntimeHome::start(
        "control-watcher-retain-unavailable",
        None,
        "http://127.0.0.1:8123/v1",
        1,
        "healthy",
    )
    .await;
    let plugin_home = tempfile::tempdir().unwrap();
    let watched =
        WatchedAgent::start(&fixture, ToolCeiling::meta_only(), Some(plugin_home.path())).await;
    let node_did = watched.agent.node_did().to_string();
    let agent_did = watched.agent.default_agent_did().to_string();
    let capture = SurfaceLogCapture::default();
    let events = Arc::clone(&capture.events);
    let _subscriber = tracing::subscriber::set_default(Registry::default().with(capture));
    let mut failures = SurfaceFailureLog::new();

    write_tools_naming_plugin(
        &fixture.home.user_access,
        &node_did,
        &format!("{agent_did}:tools"),
    )
    .await;
    let mut snapshot = resolve_round(&watched).await;
    demote_round(&watched, &mut snapshot, &mut failures).await;
    assert_eq!(surface_announcements(&events), 1);

    let mut snapshot = resolve_round(&watched).await;
    move_to_unavailable(
        &mut snapshot,
        &agent_did,
        AgentReadinessUnavailableReason::BackendTemporarilyUnavailable,
    );
    demote_round(&watched, &mut snapshot, &mut failures).await;

    let mut snapshot = resolve_round(&watched).await;
    demote_round(&watched, &mut snapshot, &mut failures).await;
    assert_eq!(
        surface_announcements(&events),
        1,
        "the same failure after the backend returns is not announced again"
    );
}

#[nuclei::test]
async fn a_clean_build_after_an_unavailable_backend_logs_one_recovery() {
    let fixture = AgentRuntimeHome::start(
        "control-watcher-retain-recovery",
        None,
        "http://127.0.0.1:8124/v1",
        1,
        "healthy",
    )
    .await;
    let plugin_home = tempfile::tempdir().unwrap();
    let watched =
        WatchedAgent::start(&fixture, ToolCeiling::meta_only(), Some(plugin_home.path())).await;
    let node_did = watched.agent.node_did().to_string();
    let agent_did = watched.agent.default_agent_did().to_string();
    let capture = SurfaceLogCapture::default();
    let events = Arc::clone(&capture.events);
    let _subscriber = tracing::subscriber::set_default(Registry::default().with(capture));
    let mut failures = SurfaceFailureLog::new();

    write_tools_naming_plugin(
        &fixture.home.user_access,
        &node_did,
        &format!("{agent_did}:tools"),
    )
    .await;
    let mut snapshot = resolve_round(&watched).await;
    demote_round(&watched, &mut snapshot, &mut failures).await;
    assert_eq!(surface_announcements(&events), 1);

    let mut snapshot = resolve_round(&watched).await;
    move_to_unavailable(
        &mut snapshot,
        &agent_did,
        AgentReadinessUnavailableReason::BackendTemporarilyUnavailable,
    );
    demote_round(&watched, &mut snapshot, &mut failures).await;

    gents_pack::plugin::store::write_record(plugin_home.path(), &installed_record()).unwrap();
    let pack = installed_pack();
    record_plugin_change(&fixture, plugin_home.path(), &pack.coordinate, Some(&pack)).await;
    let mut snapshot = resolve_round(&watched).await;
    demote_round(&watched, &mut snapshot, &mut failures).await;
    assert!(
        snapshot.agents.contains_key(&agent_did),
        "the installed plugin makes the agent's tool surface buildable"
    );
    assert_eq!(
        surface_recoveries(&events),
        1,
        "the recovery is announced once"
    );
}

#[nuclei::test]
async fn a_disabled_agent_starts_a_new_failure_episode_when_it_fails_again() {
    let fixture = AgentRuntimeHome::start(
        "control-watcher-retain-disabled",
        None,
        "http://127.0.0.1:8125/v1",
        1,
        "healthy",
    )
    .await;
    let plugin_home = tempfile::tempdir().unwrap();
    let watched =
        WatchedAgent::start(&fixture, ToolCeiling::meta_only(), Some(plugin_home.path())).await;
    let node_did = watched.agent.node_did().to_string();
    let agent_did = watched.agent.default_agent_did().to_string();
    let capture = SurfaceLogCapture::default();
    let events = Arc::clone(&capture.events);
    let _subscriber = tracing::subscriber::set_default(Registry::default().with(capture));
    let mut failures = SurfaceFailureLog::new();

    write_tools_naming_plugin(
        &fixture.home.user_access,
        &node_did,
        &format!("{agent_did}:tools"),
    )
    .await;
    let mut snapshot = resolve_round(&watched).await;
    demote_round(&watched, &mut snapshot, &mut failures).await;
    assert_eq!(surface_announcements(&events), 1);

    let mut snapshot = resolve_round(&watched).await;
    move_to_unavailable(
        &mut snapshot,
        &agent_did,
        AgentReadinessUnavailableReason::AgentDisabled,
    );
    demote_round(&watched, &mut snapshot, &mut failures).await;

    let mut snapshot = resolve_round(&watched).await;
    demote_round(&watched, &mut snapshot, &mut failures).await;
    assert_eq!(
        surface_announcements(&events),
        2,
        "a disabled agent that fails again starts a new failure episode"
    );
}

#[nuclei::test]
async fn missing_sampling_settles_on_placement_resync_without_a_deadline() {
    let fixture = AgentRuntimeHome::start(
        "sampling-placement",
        None,
        "http://127.0.0.1:8115/v1",
        1,
        "healthy",
    )
    .await;
    let watched = WatchedAgent::start(&fixture, ToolCeiling::meta_only(), None).await;
    let agent_did = watched.agent.default_agent_did().to_string();
    super::startup_recovery::set_sampling(&fixture, Some("missing")).await;
    let mut watcher = watched.spawn(watched.subscribe(), TEST_CONTROL_WATCHER_TIMING, None);
    watcher.placement.send(1).unwrap();
    let snapshot = watcher.next_proposal("placement resync must settle").await;
    assert_eq!(
        snapshot.unavailable_agents[&agent_did].public_reason,
        AgentReadinessUnavailableReason::InferenceProfileInvalid
    );
    watcher.stop().await;
}

#[nuclei::test]
async fn missing_sampling_settles_and_recovers_after_repair() {
    let fixture = AgentRuntimeHome::start(
        "sampling-repair",
        None,
        "http://127.0.0.1:8115/v1",
        1,
        "healthy",
    )
    .await;
    let watched = WatchedAgent::start(&fixture, ToolCeiling::meta_only(), None).await;
    let agent_did = watched.agent.default_agent_did().to_string();
    let mut watcher = watched.spawn(watched.subscribe(), TEST_CONTROL_WATCHER_TIMING, None);
    super::startup_recovery::set_sampling(&fixture, Some("missing")).await;
    let absent = watcher
        .next_proposal("a missing sampling record must settle")
        .await;
    assert_eq!(
        absent.unavailable_agents[&agent_did].public_reason,
        AgentReadinessUnavailableReason::InferenceProfileInvalid
    );
    super::startup_recovery::set_sampling(&fixture, None).await;
    let back = watcher.next_proposal("repair must restore the agent").await;
    assert!(back.agents.contains_key(&agent_did));
    watcher.stop().await;
}
