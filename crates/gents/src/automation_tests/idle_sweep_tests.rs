use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use anyhow::Result;
use futures::FutureExt;
use gents_observe::goal::operator_resume::support::Fixture;
use gents_store::config_client::count_statements;
use gents_store::identity::NodeIdentity;
use gents_store::test_support::STALL_CEILING;
use gents_tools::session_index::{SWEEP_QUIET_WINDOW, SWEEP_SAFETY_WINDOW};
use nuclei::sync::{CancellationToken, Notify};
use serde_json::json;

use crate::test_support::runtime::ObservedTickChanges;

const OBSERVATION_PLAN: &str = "goal.observation_plan";

async fn fixture() -> Fixture {
    let before = json!({"status":"active","sequence":0,"last_continued_from":null,
        "latest_request":10,"children":[],"wrapup_requested":false,
        "wrapup_completed":false,"tokens_used":37,"token_budget":1000});
    Fixture::new(&before).await
}

struct Reconciler {
    run: Pin<Box<dyn Future<Output = Result<()>>>>,
    ticks: futures::channel::mpsc::UnboundedSender<()>,
    changes: Option<futures::channel::mpsc::UnboundedSender<events::DocumentChangeBatch>>,
    waiting: Arc<Notify>,
    cancel: CancellationToken,
}

impl Reconciler {
    async fn start(f: &Fixture) -> Self {
        let identity: Arc<dyn NodeIdentity> = f.identity.clone();
        let cancel = CancellationToken::new();
        let observed = ObservedTickChanges::new();
        let (changes_tx, changes) = futures::channel::mpsc::unbounded();
        let (ticks_tx, ticks) = futures::channel::mpsc::unbounded();
        let changes = observed.changes(changes);
        let ticks = observed.ticks(ticks);
        let waiting = observed.waiting();
        let unavailable = gents_automation::triggers::runtime_snapshot::UnavailableAgent::new(
            gents_protocol::node_readiness::AgentReadinessUnavailableReason::BackendNotConfigured,
            "fixture",
        )
        .with_watcher_identity(f.agent.clone());
        let snapshot = Arc::new(
            gents_automation::triggers::runtime_snapshot::ActiveRuntimeSnapshot {
                placement_basis: Default::default(),
                placement_bodies: Default::default(),
                generation: 1,
                node: None,
                local_did: f.identity.did().into(),
                workspace_root_revision: None,
                default_agent_did: f.agent.did().into(),
                agents: Default::default(),
                tool_surfaces: Default::default(),
                tool_configs: Default::default(),
                backend_admission_configs: Default::default(),
                unavailable_agents: rapidhash::RapidHashMap::from_iter([(
                    f.agent.did().to_owned(),
                    unavailable,
                )]),
                active_schedules: Default::default(),
                unavailable_schedules: Default::default(),
                active_event_triggers: Default::default(),
                unavailable_event_triggers: Default::default(),
                active_tasks: Default::default(),
                dispatchers: Default::default(),
                agent_executor_capacities: Default::default(),
            },
        );
        let (_snapshot_tx, snapshot_rx) = nuclei::sync::watch::channel(snapshot);
        let run = crate::runtime::agent::session_commands::run_session_command_reconciler_observing(
            f.node.clone(),
            identity,
            cancel.clone(),
            changes,
            ticks,
            Some(snapshot_rx),
        );
        let mut reconciler = Self {
            run: Box::pin(run),
            ticks: ticks_tx,
            changes: Some(changes_tx),
            waiting,
            cancel,
        };
        reconciler.reach_wait().await;
        reconciler
    }

    async fn reach_wait(&mut self) {
        let waiting = self.waiting.clone();
        let run = &mut self.run;
        nuclei::time::timeout(STALL_CEILING, async move {
            nuclei::select! {
                result = run => panic!("reconciler stopped before its wait: {result:?}"),
                () = waiting.notified() => {}
            }
        })
        .await
        .expect("reconciler did not return to its wait");
    }

    async fn tick(&mut self) {
        let _ = self.waiting.notified().now_or_never();
        self.ticks
            .unbounded_send(())
            .expect("tick receiver dropped");
        self.reach_wait().await;
    }

    async fn deliver(&mut self, batch: events::DocumentChangeBatch) {
        let _ = self.waiting.notified().now_or_never();
        self.changes
            .as_ref()
            .expect("change feed already closed")
            .unbounded_send(batch)
            .expect("change receiver dropped");
        self.reach_wait().await;
    }

    async fn close_feed(&mut self) {
        let _ = self.waiting.notified().now_or_never();
        self.changes = None;
        self.reach_wait().await;
    }

    async fn finish(self) {
        self.cancel.cancel();
        self.run.await.expect("reconciler stopped with an error");
    }
}

fn resync(updates: u64) -> events::DocumentChangeBatch {
    events::DocumentChangeBatch {
        changes: Vec::new(),
        resync_required: true,
        updates,
    }
}

#[nuclei::test]
async fn idle_tick_does_not_sweep_goal_observations() {
    let f = fixture().await;
    let mut reconciler = Reconciler::start(&f).await;
    let (_, counts) = count_statements(reconciler.tick()).await;
    assert_eq!(
        counts.transactions(OBSERVATION_PLAN),
        0,
        "an idle tick inside the safety window must not walk every saved session"
    );
    reconciler.finish().await;
    f.node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn access_change_waits_out_the_quiet_window() {
    let f = fixture().await;
    let mut reconciler = Reconciler::start(&f).await;
    let (_, counts) = count_statements(reconciler.deliver(resync(0))).await;
    assert_eq!(
        counts.transactions(OBSERVATION_PLAN),
        0,
        "an access change must only owe a sweep, never run one where it arrives"
    );
    let (_, counts) = count_statements(reconciler.tick()).await;
    assert_eq!(
        counts.transactions(OBSERVATION_PLAN),
        0,
        "an owed access sweep must wait out the quiet window"
    );
    reconciler.finish().await;
    f.node.shutdown().await.expect("node shutdown");
}

#[nuclei::test(builder = "gents_store::test_support::test_runtime_builder")]
async fn owed_access_sweep_runs_after_the_quiet_window() {
    let f = fixture().await;
    let mut reconciler = Reconciler::start(&f).await;
    let (_, counts) = count_statements(reconciler.deliver(resync(0))).await;
    assert_eq!(counts.transactions(OBSERVATION_PLAN), 0);
    let (_, counts) = count_statements(async {
        nuclei::time::pause();
        nuclei::time::advance(SWEEP_QUIET_WINDOW).await;
        nuclei::time::resume();
        reconciler.tick().await;
    })
    .await;
    assert!(
        counts.transactions(OBSERVATION_PLAN) > 0,
        "an owed access sweep must run once the quiet window has passed"
    );
    let (_, counts) = count_statements(reconciler.tick()).await;
    assert_eq!(
        counts.transactions(OBSERVATION_PLAN),
        0,
        "a tick right after a finished full sweep owes nothing"
    );
    reconciler.finish().await;
    f.node.shutdown().await.expect("node shutdown");
}

#[nuclei::test(builder = "gents_store::test_support::test_runtime_builder")]
async fn idle_tick_sweeps_after_the_safety_window() {
    let f = fixture().await;
    let mut reconciler = Reconciler::start(&f).await;
    let (_, counts) = count_statements(async {
        nuclei::time::pause();
        nuclei::time::advance(SWEEP_SAFETY_WINDOW).await;
        nuclei::time::resume();
        reconciler.tick().await;
    })
    .await;
    assert!(
        counts.transactions(OBSERVATION_PLAN) > 0,
        "an idle tick must run the safety sweep once the safety window has passed"
    );
    reconciler.finish().await;
    f.node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn closed_feed_sweeps_goal_observations_now() {
    let f = fixture().await;
    let mut reconciler = Reconciler::start(&f).await;
    let (_, counts) = count_statements(reconciler.close_feed()).await;
    assert!(
        counts.transactions(OBSERVATION_PLAN) > 0,
        "a closed change feed must run the full sweep immediately"
    );
    reconciler.finish().await;
    f.node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn feed_overflow_sweeps_goal_observations_now() {
    let f = fixture().await;
    let mut reconciler = Reconciler::start(&f).await;
    let (_, counts) = count_statements(reconciler.deliver(resync(7))).await;
    assert!(
        counts.transactions(OBSERVATION_PLAN) > 0,
        "a dropped change feed must run the full sweep immediately"
    );
    reconciler.finish().await;
    f.node.shutdown().await.expect("node shutdown");
}
