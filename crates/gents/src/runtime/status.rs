use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use chrono::Utc;
use nuclei::sync::{watch, Mutex};
use nuclei::time::MissedTickBehavior;

#[cfg(test)]
use crate::runtime::agent::ProcessLifecycleState;
use crate::runtime::node_readiness_publisher::{
    NodeReadinessPublisherHandle, NodeReadinessPublisherOwner,
};
use crate::runtime::storage_fault::StorageFaultObservation;
use gents_automation::triggers::runtime_snapshot::ActiveRuntimeSnapshot;
use gents_observe::goal::GoalReconcileSettled;
use gents_protocol::node_readiness::{ReconcilePhase, ReconcileResult};
use gents_store::graphql::escape_graphql_string;

/// Reconcile-phase transitions are only observable through this event stream:
/// `NodeRuntime.reconcile_phase` holds only the phase the runtime is in now.
pub(crate) const RECONCILE_PHASE_EVENT_TARGET: &str = "gents.runtime.reconcile_phase";

#[derive(Debug, Clone, PartialEq, Eq)]
struct RuntimeStatusRow {
    node_did: String,
    reconcile_phase: String,
    agent_executor_capacity: i64,
    agent_executor_queue_depth: i64,
    agent_executor_status_json: String,
    last_reconcile_result: String,
    last_reconcile_error: String,
    last_reconcile_completed_at: String,
    updated_at: String,
}

impl RuntimeStatusRow {
    fn new(node_did: String) -> Self {
        let now = Utc::now().to_rfc3339();
        Self {
            node_did,
            reconcile_phase: ReconcilePhase::Idle.as_str().to_string(),
            agent_executor_capacity: 0,
            agent_executor_queue_depth: 0,
            agent_executor_status_json: "{}".to_string(),
            last_reconcile_result: String::new(),
            last_reconcile_error: String::new(),
            last_reconcile_completed_at: String::new(),
            updated_at: now,
        }
    }
}

pub(crate) struct RuntimeStatusOwner {
    readiness: NodeReadinessPublisherOwner,
}

impl RuntimeStatusOwner {
    pub(crate) async fn close(self) -> anyhow::Result<()> {
        self.readiness.close().await
    }
}

#[derive(Clone)]
pub(crate) struct RuntimeStatusHandle {
    node: Arc<defra_node::Node>,
    state: Arc<Mutex<RuntimeStatusRow>>,
    readiness: NodeReadinessPublisherHandle,
    storage_fault: StorageFaultObservation,
    publication_recovery: Arc<watch::Sender<u64>>,
    /// Latched once the router has terminally failed. Only a process restart
    /// clears it: later reconciles keep the failure visible.
    router_failure: Arc<std::sync::Mutex<Option<String>>>,
    #[cfg(test)]
    _readiness_owner: Option<Arc<NodeReadinessPublisherOwner>>,
}

#[async_trait::async_trait]
impl GoalReconcileSettled for RuntimeStatusHandle {
    async fn goal_reconcile_settled(&self) -> bool {
        let row = self.state.lock().await;
        !row.last_reconcile_result.is_empty()
            && gents_observe::goal::goal_reconcile_settled(
                Some(&row.reconcile_phase),
                Some(&row.last_reconcile_result),
            )
    }
}

impl RuntimeStatusHandle {
    pub(crate) fn start(
        node: Arc<defra_node::Node>,
        node_did: impl Into<String>,
        storage_fault: StorageFaultObservation,
    ) -> (RuntimeStatusOwner, Self) {
        let node_did = node_did.into();
        let (readiness_owner, readiness) =
            NodeReadinessPublisherHandle::start(node.clone(), node_did.clone());
        (
            RuntimeStatusOwner {
                readiness: readiness_owner,
            },
            Self {
                node,
                state: Arc::new(Mutex::new(RuntimeStatusRow::new(node_did))),
                readiness,
                storage_fault,
                publication_recovery: Arc::new(watch::channel(0).0),
                router_failure: Arc::default(),
                #[cfg(test)]
                _readiness_owner: None,
            },
        )
    }

    #[cfg(test)]
    pub(crate) fn start_with_readiness_writer(
        node: Arc<defra_node::Node>,
        node_did: impl Into<String>,
        writer: Arc<dyn crate::runtime::node_readiness_publisher::NodeReadinessWriter>,
        retry_delay: Duration,
        storage_fault: StorageFaultObservation,
    ) -> (RuntimeStatusOwner, Self) {
        let node_did = node_did.into();
        let (readiness_owner, readiness) =
            NodeReadinessPublisherHandle::start_with_writer(writer, node_did.clone(), retry_delay);
        (
            RuntimeStatusOwner {
                readiness: readiness_owner,
            },
            Self {
                node,
                state: Arc::new(Mutex::new(RuntimeStatusRow::new(node_did))),
                readiness,
                storage_fault,
                publication_recovery: Arc::new(watch::channel(0).0),
                router_failure: Arc::default(),
                _readiness_owner: None,
            },
        )
    }

    #[cfg(test)]
    pub(crate) fn new(node: Arc<defra_node::Node>, node_did: impl Into<String>) -> Self {
        let node_did = node_did.into();
        let (owner, readiness) = NodeReadinessPublisherHandle::start_with_unbounded_test_clock(
            node.clone(),
            node_did.clone(),
        );
        Self {
            node,
            state: Arc::new(Mutex::new(RuntimeStatusRow::new(node_did))),
            readiness,
            storage_fault: StorageFaultObservation::new(),
            publication_recovery: Arc::new(watch::channel(0).0),
            router_failure: Arc::default(),
            _readiness_owner: Some(Arc::new(owner)),
        }
    }

    #[cfg(test)]
    pub(crate) fn start_with_unbounded_test_clock(
        node: Arc<defra_node::Node>,
        node_did: impl Into<String>,
    ) -> (RuntimeStatusOwner, Self) {
        let node_did = node_did.into();
        let (readiness_owner, readiness) =
            NodeReadinessPublisherHandle::start_with_unbounded_test_clock(
                node.clone(),
                node_did.clone(),
            );
        (
            RuntimeStatusOwner {
                readiness: readiness_owner,
            },
            Self {
                node,
                state: Arc::new(Mutex::new(RuntimeStatusRow::new(node_did))),
                readiness,
                storage_fault: StorageFaultObservation::new(),
                publication_recovery: Arc::new(watch::channel(0).0),
                router_failure: Arc::default(),
                _readiness_owner: None,
            },
        )
    }

    /// Asks the control watcher to reconcile once the plugin store is
    /// released, for agents a held store left unavailable or parked. The
    /// request is sticky: a watcher subscribed later still sees it.
    pub(crate) fn request_publication_recovery(&self) {
        self.publication_recovery
            .send_modify(|requests| *requests = requests.wrapping_add(1));
    }

    pub(crate) fn publication_recovery(&self) -> watch::Receiver<u64> {
        self.publication_recovery.subscribe()
    }

    pub(crate) fn readiness(&self) -> &NodeReadinessPublisherHandle {
        &self.readiness
    }

    #[cfg(test)]
    pub(crate) fn with_owned_readiness(mut self, owner: RuntimeStatusOwner) -> Self {
        self._readiness_owner = Some(Arc::new(owner.readiness));
        self
    }

    #[cfg(test)]
    pub(crate) fn storage_fault(&self) -> &StorageFaultObservation {
        &self.storage_fault
    }

    fn record_readiness_write<T>(&self, result: anyhow::Result<T>) -> anyhow::Result<T> {
        if let Err(error) = &result {
            if gents_store::graphql::is_storage_full(error.as_ref()) {
                self.storage_fault.record_unavailable(format!("{error:#}"));
            }
        }
        result
    }

    pub(crate) async fn initialize_startup(&self, default_agent_did: &str) -> anyhow::Result<()> {
        self.record_readiness_write(self.readiness.initialize(default_agent_did).await)?;
        Ok(())
    }

    /// Durably applies `action` through Lean `ProcessState.next`, returning
    /// the state written or the refusal that left it unchanged.
    pub(crate) async fn apply_process_action(
        &self,
        action: gents_protocol::node_readiness::ProcessAction,
        stuck_requests: bool,
        active_is_zero: bool,
    ) -> anyhow::Result<
        Result<
            gents_protocol::node_readiness::NodeReadinessProcessState,
            gents_protocol::node_readiness::ProcessTransitionRefused,
        >,
    > {
        self.record_readiness_write(
            self.readiness
                .apply_process_action(action, stuck_requests, active_is_zero)
                .await,
        )
    }

    #[cfg(test)]
    pub(crate) async fn set_process_state_durable(
        &self,
        state: ProcessLifecycleState,
    ) -> anyhow::Result<()> {
        self.record_readiness_write(self.readiness.set_process_state(state).await)
    }

    pub(crate) async fn set_reconcile_phase(&self, phase: ReconcilePhase) {
        let reconcile_phase = phase.as_str().to_string();
        self.update(|row| {
            if row.reconcile_phase == reconcile_phase {
                return false;
            }
            row.reconcile_phase = reconcile_phase;
            true
        })
        .await;
    }

    pub(crate) async fn publish_startup_snapshot(
        &self,
        snapshot: &ActiveRuntimeSnapshot,
    ) -> anyhow::Result<()> {
        self.publish_snapshot(snapshot, ReconcileResult::Startup)
            .await
    }

    pub(crate) async fn publish_noop(&self, snapshot: &ActiveRuntimeSnapshot) {
        if let Err(error) = self.publish_snapshot(snapshot, ReconcileResult::Noop).await {
            tracing::error!(error = %error, "failed to publish runtime agent readiness source");
        }
    }

    pub(crate) async fn publish_applied(&self, snapshot: &ActiveRuntimeSnapshot) {
        if let Err(error) = self
            .publish_snapshot(snapshot, ReconcileResult::Applied)
            .await
        {
            tracing::error!(error = %error, "failed to publish runtime agent readiness source");
        }
    }

    /// Latches the terminal router failure until the process restarts, so no
    /// later reconcile erases it, and marks the node not ready in the
    /// published readiness row (format 4 `router_failed`).
    pub(crate) async fn publish_router_failed(&self, summary: &str) {
        *self
            .router_failure
            .lock()
            .expect("router failure latch lock") = Some(summary.to_string());
        if let Err(error) = self.record_readiness_write(self.readiness.mark_router_failed().await) {
            tracing::error!(
                error = %error,
                "failed to publish router failure to agent readiness"
            );
        }
        self.publish_error(summary).await;
    }

    pub(crate) async fn publish_error(&self, error: &str) {
        let error = error.to_string();
        self.update(|row| {
            let effective_error = self
                .router_failure
                .lock()
                .expect("router failure latch lock")
                .clone()
                .unwrap_or(error);
            let mut changed = false;
            if row.reconcile_phase != ReconcilePhase::Idle.as_str() {
                row.reconcile_phase = ReconcilePhase::Idle.as_str().to_string();
                changed = true;
            }
            if row.last_reconcile_result != ReconcileResult::Error.as_str() {
                row.last_reconcile_result = ReconcileResult::Error.as_str().to_string();
                changed = true;
            }
            if row.last_reconcile_error != effective_error {
                row.last_reconcile_error = effective_error;
                changed = true;
            }
            let now = Utc::now().to_rfc3339();
            if row.last_reconcile_completed_at != now {
                row.last_reconcile_completed_at = now;
                changed = true;
            }
            changed
        })
        .await;
    }

    pub(crate) async fn publish_router_generation(&self, generation: u64) -> anyhow::Result<()> {
        self.record_readiness_write(self.readiness.set_router_generation(generation).await)
            .with_context(|| format!("publish agent readiness router generation {generation}"))
    }

    pub(crate) async fn publish_executor_snapshot(&self, snapshot: &ActiveRuntimeSnapshot) {
        let executor_status = executor_status_fields(snapshot);
        self.update(|row| apply_executor_status(row, &executor_status))
            .await;
    }

    async fn publish_snapshot(
        &self,
        snapshot: &ActiveRuntimeSnapshot,
        result: ReconcileResult,
    ) -> anyhow::Result<()> {
        self.record_readiness_write(self.readiness.publish_snapshot(snapshot).await)?;
        let executor_status = executor_status_fields(snapshot);
        self.update(|row| {
            let latched_failure = self
                .router_failure
                .lock()
                .expect("router failure latch lock")
                .clone();
            let result = if latched_failure.is_some() {
                ReconcileResult::Error
            } else {
                result
            };
            let mut changed = false;
            if row.reconcile_phase != ReconcilePhase::Idle.as_str() {
                row.reconcile_phase = ReconcilePhase::Idle.as_str().to_string();
                changed = true;
            }
            if apply_executor_status(row, &executor_status) {
                changed = true;
            }
            if row.last_reconcile_result != result.as_str() {
                row.last_reconcile_result = result.as_str().to_string();
                changed = true;
            }
            match &latched_failure {
                Some(failure) => {
                    if row.last_reconcile_error != *failure {
                        row.last_reconcile_error = failure.clone();
                        changed = true;
                    }
                }
                None if !row.last_reconcile_error.is_empty() => {
                    row.last_reconcile_error.clear();
                    changed = true;
                }
                None => {}
            }
            let now = Utc::now().to_rfc3339();
            if row.last_reconcile_completed_at != now {
                row.last_reconcile_completed_at = now;
                changed = true;
            }
            changed
        })
        .await;
        Ok(())
    }

    async fn update<F>(&self, mutate: F)
    where
        F: FnOnce(&mut RuntimeStatusRow) -> bool,
    {
        let mut guard = self.state.lock().await;
        let mut next = guard.clone();
        if !mutate(&mut next) {
            return;
        }
        next.updated_at = Utc::now().to_rfc3339();
        if next.reconcile_phase != guard.reconcile_phase {
            tracing::info!(
                target: RECONCILE_PHASE_EVENT_TARGET,
                node_did = %next.node_did,
                previous_phase = guard.reconcile_phase.as_str(),
                reconcile_phase = next.reconcile_phase.as_str(),
                "runtime reconcile phase changed"
            );
        }
        *guard = next.clone();
        if let Err(error) = upsert_runtime_status(&self.node, &next).await {
            tracing::warn!(
                node_did = %next.node_did,
                error = %error,
                "failed to persist NodeRuntime status"
            );
        }
    }
}

fn runtime_status_fields(row: &RuntimeStatusRow) -> [(&'static str, String); 8] {
    let string = |value: &str| format!("\"{}\"", escape_graphql_string(value));
    [
        ("reconcile_phase", string(&row.reconcile_phase)),
        (
            "agent_executor_capacity",
            row.agent_executor_capacity.to_string(),
        ),
        (
            "agent_executor_queue_depth",
            row.agent_executor_queue_depth.to_string(),
        ),
        (
            "agent_executor_status_json",
            string(&row.agent_executor_status_json),
        ),
        ("last_reconcile_result", string(&row.last_reconcile_result)),
        ("last_reconcile_error", string(&row.last_reconcile_error)),
        (
            "last_reconcile_completed_at",
            string(&row.last_reconcile_completed_at),
        ),
        ("updated_at", string(&row.updated_at)),
    ]
}

async fn upsert_runtime_status(
    node: &std::sync::Arc<defra_node::Node>,
    row: &RuntimeStatusRow,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        node.node_identity_did() == Some(row.node_did.as_str()),
        "NodeRuntime publisher must use the configured runtime identity"
    );
    let actor = identity::Did::new(row.node_did.as_str())?;
    let fields = runtime_status_fields(row)
        .iter()
        .map(|(name, value)| format!("{name}: {value}"))
        .collect::<Vec<_>>()
        .join(", ");
    let node_did = escape_graphql_string(&row.node_did);
    let mutation = format!(
        r#"mutation {{
            upsert_NodeRuntime(
                filter: {{ node_did: {{ _eq: "{node_did}" }} }},
                add: {{ node_did: "{node_did}", {fields} }},
                update: {{ {fields} }}
            ) {{ _docID }}
        }}"#,
    );
    let runtime_did = row.node_did.as_str();
    let access = gents_store::config_client::ConfigAccess::local_as(node.clone(), actor.clone());
    access
        .transact_write("upsert_runtime_status", |txn| {
            let mutation = &mutation;
            let actor = &actor;
            Box::pin(async move {
                let rendered = {
                    use gents_protocol::document_query::{
                        fields::node_runtime as fields, Filter, Query, Selection,
                    };
                    Query::select(Selection::doc_id())
                        .filter(Filter::eq(fields::NODE_DID, runtime_did))
                        .limit(2)
                        .render()
                };
                let response = txn.run(&rendered).await?;
                let rows =
                    gents_protocol::graphql::graphql_rows_from_response(&response, "NodeRuntime");
                anyhow::ensure!(rows.len() <= 1, "NodeRuntime is ambiguous");
                if let Some(row) = rows.first() {
                    let doc = row["_docID"]
                        .as_str()
                        .context("NodeRuntime has no document ID")?
                        .to_owned();
                    let owners = txn.document_owners("NodeRuntime", &[doc]).await?;
                    anyhow::ensure!(
                        owners.len() == 1
                            && owners[0].visible
                            && owners[0].owner.as_ref() == Some(actor),
                        "NodeRuntime has no matching native runtime owner"
                    );
                }
                let response = txn.execute(mutation).await?;
                let doc =
                    gents_protocol::graphql::extract_mutation_doc_id(&response, "NodeRuntime")?;
                if rows.is_empty() {
                    gents_documents::publish_node_child_in_txn(
                        txn,
                        "NodeRuntime",
                        &doc,
                        actor.as_str(),
                    )
                    .await?;
                }
                Ok::<_, anyhow::Error>(())
            })
        })
        .await
}

struct ExecutorStatusFields {
    capacity: i64,
    queue_depth: i64,
    status_json: String,
}

fn executor_status_fields(snapshot: &ActiveRuntimeSnapshot) -> ExecutorStatusFields {
    let statuses = snapshot.agent_executor_statuses();
    let capacity = statuses
        .values()
        .map(|status| status.worker_capacity)
        .sum::<usize>();
    let queue_depth = statuses
        .values()
        .map(|status| status.queue_depth)
        .sum::<usize>();
    let status_json = serde_json::to_string(&statuses).unwrap_or_else(|_| "{}".to_string());

    ExecutorStatusFields {
        capacity: i64::try_from(capacity).unwrap_or(i64::MAX),
        queue_depth: i64::try_from(queue_depth).unwrap_or(i64::MAX),
        status_json,
    }
}

fn apply_executor_status(row: &mut RuntimeStatusRow, status: &ExecutorStatusFields) -> bool {
    let mut changed = false;
    if row.agent_executor_capacity != status.capacity {
        row.agent_executor_capacity = status.capacity;
        changed = true;
    }
    if row.agent_executor_queue_depth != status.queue_depth {
        row.agent_executor_queue_depth = status.queue_depth;
        changed = true;
    }
    if row.agent_executor_status_json != status.status_json {
        row.agent_executor_status_json = status.status_json.clone();
        changed = true;
    }
    changed
}

pub(crate) async fn run_executor_status_observer(
    mut active_snapshot_rx: watch::Receiver<Arc<ActiveRuntimeSnapshot>>,
    runtime_status: RuntimeStatusHandle,
    mut shutdown: watch::Receiver<bool>,
) -> anyhow::Result<()> {
    let mut interval = nuclei::time::interval(Duration::from_secs(1));
    interval.set_missed_tick_behavior(MissedTickBehavior::Skip);

    loop {
        if *shutdown.borrow() {
            return Ok(());
        }

        let snapshot = active_snapshot_rx.borrow().clone();
        runtime_status
            .publish_executor_snapshot(snapshot.as_ref())
            .await;

        nuclei::select! {
            _ = shutdown.changed() => return Ok(()),
            changed = active_snapshot_rx.changed() => {
                if changed.is_err() {
                    return Ok(());
                }
            }
            _ = interval.tick() => {}
        }
    }
}

#[cfg(test)]
mod tests;
