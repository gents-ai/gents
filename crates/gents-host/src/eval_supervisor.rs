use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use gents::eval::documents::default_breaker_threshold;
use gents::eval::{invalidate_run, load_run, load_trials};
use gents_documents::{BackendAuth, EvalDefinition, EvalSplit, InferenceBackend, InferenceProfile};
use gents_eval::checks::CheckRegistry;
use gents_eval::runner::embedded::executor::HostDrivenExecutor;
use gents_eval::runner::{
    check_batch_node_oauth_isolation, check_node_oauth_backend, clear_cancel, execute_frozen_batch,
    freeze_refused, freeze_with_definition, refuse_if_held, request_cancel, run_dir, run_finished,
    running_elsewhere, trial_ceiling, BrokerSession, CellRequest, CellSource, DocumentRecorder,
    FrozenRun, Isolation, Placement, RunFinishedHook, RunOptions, RunOutcome, RunRequest,
    ScopeSelection, TrialBudget, EMBEDDED_TRIAL_CEILING,
};
use gents_eval::subject::{
    build_subject_for_definition, subject_divergences, write_subject_files, SubjectCommandExecution,
};
use gents_eval::verify_suites::suite_file::ENGINEER_SLOT;
use gents_protocol::operations::eval::{
    EvalBatchLaunchReceipt, EvalBatchLaunchRequest, EvalCancelReceipt, EvalCancelRequest,
    EvalLaunchReceipt, EvalLaunchRequest, EvalLaunchScope, EvalOperationError, EvalRunStatus,
    EvalSplitParam,
};
use gents_store::collection::Collection;
use gents_store::config_client::ConfigAccess;
use gents_store::identity::NodeIdentity;
use nuclei::sync::{watch, CancellationToken, OwnedSemaphorePermit, Semaphore};
use rapidhash::{HashMapExt, RapidHashMap};
use serde::{Deserialize, Serialize};

pub const DEFAULT_MAX_ACTIVE_RUNS: usize = 8;
pub const DEFAULT_MAX_EVAL_STREAMS: usize = 16;
const MAX_TERMINAL_CACHE: usize = 128;
const MAX_PLANNED_SLOTS_PER_RUN: usize = 1024;
const MAX_PLANNED_SLOTS_PER_BATCH: usize = 4096;
const SHUTDOWN_JOIN_BUDGET: Duration = Duration::from_secs(30);

/// Lean `Eval.EvalHostActionDecision`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvalHostActionDecision {
    Allow,
    RefuseUnauthorized,
    RefuseNodeMismatch,
    RefuseRuntimeNotReady,
    RefuseHostBash,
}

/// Lean `Eval.evalHostActionDecision`.
pub fn eval_host_action_decision(
    caller_is_owner_or_admin: bool,
    node_matches: bool,
    runtime_ready: bool,
    allow_host_bash: bool,
) -> EvalHostActionDecision {
    if !caller_is_owner_or_admin {
        EvalHostActionDecision::RefuseUnauthorized
    } else if !node_matches {
        EvalHostActionDecision::RefuseNodeMismatch
    } else if !runtime_ready {
        EvalHostActionDecision::RefuseRuntimeNotReady
    } else if allow_host_bash {
        EvalHostActionDecision::RefuseHostBash
    } else {
        EvalHostActionDecision::Allow
    }
}

/// Lean `Eval.EvalRunLaunchSlotDecision`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvalRunLaunchSlotDecision {
    Admit,
    RefuseDuplicateRunId,
    RefuseAtCapacity,
}

/// Lean `Eval.evalRunLaunchSlotDecision`.
pub fn eval_run_launch_slot_decision(
    active_runs: usize,
    max_active_runs: usize,
    already_held: bool,
) -> EvalRunLaunchSlotDecision {
    if already_held {
        EvalRunLaunchSlotDecision::RefuseDuplicateRunId
    } else if active_runs < max_active_runs {
        EvalRunLaunchSlotDecision::Admit
    } else {
        EvalRunLaunchSlotDecision::RefuseAtCapacity
    }
}

pub fn split_from_param(split: EvalSplitParam) -> EvalSplit {
    match split {
        EvalSplitParam::Train => EvalSplit::Train,
        EvalSplitParam::Validation => EvalSplit::Validation,
        EvalSplitParam::HeldOut => EvalSplit::HeldOut,
    }
}

pub fn scope_from_param(scope: EvalLaunchScope) -> ScopeSelection {
    match scope {
        EvalLaunchScope::Auto => ScopeSelection::Auto,
        EvalLaunchScope::Pooled => ScopeSelection::Pooled,
        EvalLaunchScope::Isolated => ScopeSelection::Dedicated,
    }
}

pub fn definition_cluster_nodes(definition: &EvalDefinition) -> Option<u32> {
    for tag in &definition.tags {
        let trimmed = tag.trim();
        for prefix in ["cluster_nodes:", "multi_node:"] {
            if let Some(rest) = trimmed.strip_prefix(prefix) {
                if let Ok(nodes) = rest.parse::<u32>() {
                    if nodes >= 2 {
                        return Some(nodes);
                    }
                }
            }
        }
    }
    None
}

#[derive(Clone, Debug)]
pub struct RunRuntimeState {
    pub active: bool,
    pub status: Option<EvalRunStatus>,
    pub error: Option<String>,
}

struct ActiveRunEntry {
    batch_token: CancellationToken,
    batch_peers: Vec<String>,
    cancel_requested: bool,
    frozen_ready: bool,
    notifier: watch::Sender<u64>,
}

#[derive(Clone, Debug)]
struct TerminalRunEntry {
    status: EvalRunStatus,
    error: Option<String>,
    notifier: watch::Sender<u64>,
}

struct SupervisorState {
    active: RapidHashMap<String, ActiveRunEntry>,
    terminal: RapidHashMap<String, TerminalRunEntry>,
    terminal_order: Vec<String>,
    tasks: RapidHashMap<u64, edge::Task<()>>,
    next_task_id: u64,
    shutting_down: bool,
    preparing_batches: usize,
    prep_idle: watch::Sender<usize>,
}

impl SupervisorState {
    fn new() -> Self {
        let (prep_idle, _) = watch::channel(0usize);
        Self {
            active: RapidHashMap::new(),
            terminal: RapidHashMap::new(),
            terminal_order: Vec::new(),
            tasks: RapidHashMap::new(),
            next_task_id: 1,
            shutting_down: false,
            preparing_batches: 0,
            prep_idle,
        }
    }

    fn record_terminal(&mut self, run_id: &str, status: EvalRunStatus, error: Option<String>) {
        let notifier = self
            .active
            .remove(run_id)
            .map(|entry| entry.notifier)
            .unwrap_or_else(|| watch::channel(0).0);
        let next_seq = *notifier.borrow() + 1;
        let _ = notifier.send(next_seq);
        self.terminal.insert(
            run_id.to_owned(),
            TerminalRunEntry {
                status,
                error,
                notifier,
            },
        );
        self.terminal_order.retain(|id| id != run_id);
        self.terminal_order.push(run_id.to_owned());
        while self.terminal_order.len() > MAX_TERMINAL_CACHE {
            let evicted = self.terminal_order.remove(0);
            self.terminal.remove(&evicted);
        }
    }

    fn finish_preparation(&mut self) {
        self.preparing_batches = self.preparing_batches.saturating_sub(1);
        let _ = self.prep_idle.send(self.preparing_batches);
    }
}

/// RAII guard for slots reserved during preparation/freeze. Dropping an HTTP
/// launch future before worker registration automatically releases active slots
/// and decrements `preparing_batches` so capacity never leaks and `shutdown()`
/// never stalls.
struct SlotReservationGuard {
    state: Arc<Mutex<SupervisorState>>,
    run_ids: Vec<String>,
    committed: bool,
}

impl SlotReservationGuard {
    fn run_ids(&self) -> &[String] {
        &self.run_ids
    }

    fn commit(mut self, task_id: u64, task: edge::Task<()>) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.run_ids.iter().any(|id| guard.active.contains_key(id)) {
            guard.tasks.insert(task_id, task);
        }
        guard.finish_preparation();
        self.committed = true;
    }
}

impl Drop for SlotReservationGuard {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for run_id in &self.run_ids {
            guard.active.remove(run_id);
        }
        guard.finish_preparation();
    }
}

struct ActiveRunCleanupGuard {
    state: Arc<Mutex<SupervisorState>>,
    run_ids: Vec<String>,
    task_id: u64,
    completed: bool,
}

impl ActiveRunCleanupGuard {
    fn disarm(&mut self) {
        self.completed = true;
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.tasks.remove(&self.task_id);
    }
}

impl Drop for ActiveRunCleanupGuard {
    fn drop(&mut self) {
        if self.completed {
            return;
        }
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.tasks.remove(&self.task_id);
        for run_id in &self.run_ids {
            if guard.active.contains_key(run_id) {
                guard.record_terminal(
                    run_id,
                    EvalRunStatus::Failed,
                    Some("eval run terminated unexpectedly".to_owned()),
                );
            }
        }
    }
}

struct PreparedRunRequest {
    run_request: RunRequest,
    definition: EvalDefinition,
    scope: EvalLaunchScope,
    allow_node_oauth: bool,
    planned_slots: u32,
    subject_dir: tempfile::TempDir,
}

pub struct EvalRunSupervisor {
    runs_dir: Option<PathBuf>,
    edge: OnceLock<edge::Edge>,
    trial_budget: TrialBudget,
    wave_budget: TrialBudget,
    max_active_runs: usize,
    stream_slots: Arc<Semaphore>,
    max_streams: usize,
    state: Arc<Mutex<SupervisorState>>,
    shutdown: CancellationToken,
}

impl EvalRunSupervisor {
    pub fn new(runs_dir: Option<PathBuf>) -> Self {
        Self::with_max_active_runs(runs_dir, DEFAULT_MAX_ACTIVE_RUNS)
    }

    pub fn with_max_active_runs(runs_dir: Option<PathBuf>, max_active_runs: usize) -> Self {
        Self {
            runs_dir,
            edge: OnceLock::new(),
            trial_budget: TrialBudget::new(EMBEDDED_TRIAL_CEILING)
                .expect("EMBEDDED_TRIAL_CEILING is a valid TrialBudget"),
            wave_budget: TrialBudget::new(1).expect("1 is a valid pooled wave budget"),
            max_active_runs,
            stream_slots: Arc::new(Semaphore::new(DEFAULT_MAX_EVAL_STREAMS)),
            max_streams: DEFAULT_MAX_EVAL_STREAMS,
            state: Arc::new(Mutex::new(SupervisorState::new())),
            shutdown: CancellationToken::new(),
        }
    }

    pub fn set_edge(&self, edge: edge::Edge) {
        let _ = self.edge.set(edge);
    }

    pub fn edge(&self) -> Result<edge::Edge, EvalOperationError> {
        self.edge.get().cloned().ok_or_else(|| {
            EvalOperationError::RuntimeNotReady("Eval executor is not ready yet.".to_owned())
        })
    }

    pub fn runs_dir(&self) -> Result<&Path, EvalOperationError> {
        self.runs_dir.as_deref().ok_or_else(|| {
            EvalOperationError::RuntimeNotReady(
                "Eval storage directory is not configured for this runtime.".to_owned(),
            )
        })
    }

    pub fn acquire_stream_permit(&self) -> Result<OwnedSemaphorePermit, EvalOperationError> {
        self.stream_slots.clone().try_acquire_owned().map_err(|_| {
            EvalOperationError::CapacityExceeded {
                active: self.max_streams,
                max: self.max_streams,
            }
        })
    }

    pub fn cancel_all(&self) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.shutting_down = true;
        self.shutdown.cancel();
        for entry in guard.active.values_mut() {
            entry.cancel_requested = true;
            entry.batch_token.cancel();
        }
    }

    /// Closes admission atomically, cancels every active eval run, waits for
    /// in-flight preparations to settle, and awaits all spawned eval tasks
    /// within a shutdown-relative grace period.
    pub async fn shutdown(&self) {
        let deadline = std::time::Instant::now() + SHUTDOWN_JOIN_BUDGET;
        let mut prep_rx = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.shutting_down = true;
            self.shutdown.cancel();
            for entry in guard.active.values_mut() {
                entry.cancel_requested = true;
                entry.batch_token.cancel();
            }
            guard.prep_idle.subscribe()
        };

        let prep_budget = deadline.saturating_duration_since(std::time::Instant::now());
        if nuclei::time::timeout(prep_budget, prep_rx.wait_for(|count| *count == 0))
            .await
            .is_err()
        {
            tracing::warn!(
                "in-flight eval launch preparation did not finish before shutdown budget"
            );
        }

        let tasks: Vec<edge::Task<()>> = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.tasks.drain().map(|(_, task)| task).collect()
        };
        for task in tasks {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                tracing::warn!("eval supervisor shutdown join budget exhausted");
                break;
            }
            match nuclei::time::timeout(remaining, task.within(Duration::MAX)).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    tracing::warn!(%error, "eval supervisor task ended with error during shutdown");
                }
                Err(_) => {
                    tracing::warn!(
                        "eval supervisor task did not finish cleanly before shutdown budget"
                    );
                }
            }
        }
    }

    pub fn run_state(&self, run_id: &str) -> RunRuntimeState {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.active.contains_key(run_id) {
            return RunRuntimeState {
                active: true,
                status: Some(EvalRunStatus::Running),
                error: None,
            };
        }
        if let Some(terminal) = guard.terminal.get(run_id) {
            return RunRuntimeState {
                active: false,
                status: Some(terminal.status),
                error: terminal.error.clone(),
            };
        }
        RunRuntimeState {
            active: false,
            status: None,
            error: None,
        }
    }

    pub fn subscribe(&self, run_id: &str) -> Option<watch::Receiver<u64>> {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .active
            .get(run_id)
            .map(|entry| entry.notifier.subscribe())
            .or_else(|| {
                guard
                    .terminal
                    .get(run_id)
                    .map(|entry| entry.notifier.subscribe())
            })
    }

    pub async fn cancel_run(
        &self,
        access: &ConfigAccess,
        node_did: &str,
        request: &EvalCancelRequest,
    ) -> Result<EvalCancelReceipt, EvalOperationError> {
        if request.node_did != node_did {
            return Err(EvalOperationError::NodeMismatch {
                expected: node_did.to_owned(),
                actual: request.node_did.clone(),
            });
        }
        let runs_dir = self.runs_dir()?.to_path_buf();
        let target_dir = run_dir(&runs_dir, &request.run_id)
            .map_err(|error| EvalOperationError::InvalidRequest(format!("{error:#}")))?;

        let active_cancel = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(entry) = guard.active.get_mut(&request.run_id) {
                entry.cancel_requested = true;
                let frozen_ready = entry.frozen_ready;
                let batch_token = entry.batch_token.clone();
                let peers = entry.batch_peers.clone();
                let all_peers_cancelled = peers.iter().all(|peer_id| {
                    guard
                        .active
                        .get(peer_id)
                        .is_none_or(|peer| peer.cancel_requested)
                });
                Some((frozen_ready, all_peers_cancelled.then_some(batch_token)))
            } else {
                None
            }
        };

        if let Some((frozen_ready, cancel_batch_token)) = active_cancel {
            if frozen_ready {
                let runs_dir_for_marker = runs_dir.clone();
                let run_id_for_marker = request.run_id.clone();
                let dir_for_check = target_dir.clone();
                nuclei::task::spawn_blocking(move || -> anyhow::Result<()> {
                    if dir_for_check.is_dir() {
                        let _ = request_cancel(&runs_dir_for_marker, &run_id_for_marker)?;
                    }
                    Ok(())
                })
                .await
                .map_err(|error| {
                    tracing::warn!(error = %format!("{error:#}"), "writing eval cancel marker failed");
                    EvalOperationError::Internal("failed to record cancel request".to_owned())
                })?;
            }
            if let Some(token) = cancel_batch_token {
                token.cancel();
            }
            return Ok(EvalCancelReceipt {
                run_id: request.run_id.clone(),
                node_did: node_did.to_owned(),
                cancelled: true,
                was_active: true,
            });
        }

        let Some(record) = load_run(access, node_did, &request.run_id)
            .await
            .map_err(|error| {
                tracing::warn!(error = %format!("{error:#}"), "loading eval run for cancel failed");
                EvalOperationError::Internal("failed to inspect eval run state".to_owned())
            })?
        else {
            return Err(EvalOperationError::NotFound(format!(
                "no eval run {:?} on {node_did}",
                request.run_id
            )));
        };
        if record.origin.split == EvalSplit::HeldOut {
            return Err(EvalOperationError::HeldOutRefused {
                definition_id: record.origin.definition.definition_id,
                case_id: "*".to_owned(),
            });
        }
        if record.invalidated.is_some() {
            return Ok(EvalCancelReceipt {
                run_id: request.run_id.clone(),
                node_did: node_did.to_owned(),
                cancelled: false,
                was_active: false,
            });
        }

        let trials = load_trials(access, node_did, &request.run_id)
            .await
            .map_err(|error| {
                tracing::warn!(error = %format!("{error:#}"), "loading eval trials for cancel failed");
                EvalOperationError::Internal("failed to inspect eval run state".to_owned())
            })?;
        let dir_for_liveness = target_dir.clone();
        let (finished, externally_active) = nuclei::task::spawn_blocking(move || {
            let finished = run_finished(&record, &trials, &dir_for_liveness);
            let active = running_elsewhere(&dir_for_liveness);
            (finished, active)
        })
        .await;
        if finished || !externally_active {
            return Ok(EvalCancelReceipt {
                run_id: request.run_id.clone(),
                node_did: node_did.to_owned(),
                cancelled: false,
                was_active: false,
            });
        }

        let runs_dir_for_marker = runs_dir.clone();
        let run_id_for_marker = request.run_id.clone();
        nuclei::task::spawn_blocking(move || {
            request_cancel(&runs_dir_for_marker, &run_id_for_marker)
        })
        .await
        .map_err(|error| {
            if let Some(refused) = freeze_refused(&error) {
                EvalOperationError::InvalidRequest(refused.to_string())
            } else {
                tracing::warn!(error = %format!("{error:#}"), "writing eval cancel marker failed");
                EvalOperationError::Internal("failed to record cancel request".to_owned())
            }
        })?;

        Ok(EvalCancelReceipt {
            run_id: request.run_id.clone(),
            node_did: node_did.to_owned(),
            cancelled: true,
            was_active: true,
        })
    }

    pub async fn launch(
        self: &Arc<Self>,
        access: ConfigAccess,
        node_did: &str,
        evaluator: Arc<dyn NodeIdentity>,
        request: EvalLaunchRequest,
    ) -> Result<EvalLaunchReceipt, EvalOperationError> {
        let batch_receipt = self
            .launch_batch_internal(access, node_did, evaluator, None, vec![request])
            .await?;
        batch_receipt
            .runs
            .into_iter()
            .next()
            .ok_or_else(|| EvalOperationError::Internal("launch returned no receipt".to_owned()))
    }

    pub async fn launch_batch(
        self: &Arc<Self>,
        access: ConfigAccess,
        node_did: &str,
        evaluator: Arc<dyn NodeIdentity>,
        request: EvalBatchLaunchRequest,
    ) -> Result<EvalBatchLaunchReceipt, EvalOperationError> {
        if request.batch_id.trim().is_empty() {
            return Err(EvalOperationError::InvalidRequest(
                "batch_id must be non-empty".to_owned(),
            ));
        }
        if request.runs.is_empty() {
            return Err(EvalOperationError::InvalidRequest(
                "batch launch requires at least one run".to_owned(),
            ));
        }
        self.launch_batch_internal(
            access,
            node_did,
            evaluator,
            Some(request.batch_id),
            request.runs,
        )
        .await
    }

    async fn launch_batch_internal(
        self: &Arc<Self>,
        access: ConfigAccess,
        node_did: &str,
        evaluator: Arc<dyn NodeIdentity>,
        batch_id: Option<String>,
        requests: Vec<EvalLaunchRequest>,
    ) -> Result<EvalBatchLaunchReceipt, EvalOperationError> {
        let runs_dir = self.runs_dir()?.to_path_buf();
        let edge = self.edge()?;
        let client_signing = evaluator.client_signing_capability().map_err(|error| {
            tracing::warn!(%error, "resolving evaluator signing capability failed");
            EvalOperationError::Internal("evaluator signing capability is unavailable".to_owned())
        })?;
        let evaluator_did = evaluator.did().to_owned();

        let mut resolved_requests = Vec::with_capacity(requests.len());
        let mut seen_run_ids = BTreeSet::new();
        for mut req in requests {
            if req.node_did != node_did {
                return Err(EvalOperationError::NodeMismatch {
                    expected: node_did.to_owned(),
                    actual: req.node_did,
                });
            }
            if req.allow_host_bash {
                return Err(EvalOperationError::HostBashRefused);
            }
            if req.split == EvalSplitParam::HeldOut {
                return Err(EvalOperationError::HeldOutRefused {
                    definition_id: req.definition_id.clone(),
                    case_id: "*".to_owned(),
                });
            }
            if req.definition_id.trim().is_empty() {
                return Err(EvalOperationError::InvalidRequest(
                    "definition_id must be non-empty".to_owned(),
                ));
            }
            if req.cells.is_empty() {
                return Err(EvalOperationError::InvalidRequest(
                    "launch requires at least one cell".to_owned(),
                ));
            }
            if req.trials_per_case == 0 {
                return Err(EvalOperationError::InvalidRequest(
                    "trials_per_case must be at least 1".to_owned(),
                ));
            }
            if req.concurrency == 0 {
                return Err(EvalOperationError::InvalidRequest(
                    "concurrency must be at least 1".to_owned(),
                ));
            }
            let run_id = match req.run_id.take() {
                Some(id) if !id.trim().is_empty() => id,
                _ => format!(
                    "eval-{}-{}",
                    chrono::Utc::now().format("%Y%m%d%H%M%S"),
                    &uuid::Uuid::new_v4().simple().to_string()[..8]
                ),
            };
            let _ = run_dir(&runs_dir, &run_id)
                .map_err(|error| EvalOperationError::InvalidRequest(format!("{error:#}")))?;
            if !seen_run_ids.insert(run_id.clone()) {
                return Err(EvalOperationError::DuplicateRunId { run_id });
            }
            req.run_id = Some(run_id);
            resolved_requests.push(req);
        }

        let batch_cancel = self.shutdown.child_token();
        let reservation = self.reserve_slots(&resolved_requests, &batch_cancel)?;
        let reserved_ids = reservation.run_ids().to_vec();

        let (mut frozen_runs, receipts, scope, placement, max_concurrency) = self
            .prepare_and_freeze(
                &access,
                node_did,
                &evaluator_did,
                &runs_dir,
                &resolved_requests,
            )
            .await?;

        let executor = match HostDrivenExecutor::in_process(
            host_embedded_runtime_options(),
            placement,
            runs_dir.clone(),
            edge.clone(),
        ) {
            Ok(executor) => executor.with_evaluator_identity(evaluator, client_signing),
            Err(error) => {
                invalidate_runs_best_effort(
                    &access,
                    node_did,
                    &reserved_ids,
                    &evaluator_did,
                    "aborted eval launch",
                )
                .await;
                tracing::warn!(error = %format!("{error:#}"), "creating in-process eval executor failed");
                return Err(EvalOperationError::Internal(
                    "failed to initialize eval executor".to_owned(),
                ));
            }
        };

        let broker = match BrokerSession::start_for_runs(&access, &mut frozen_runs).await {
            Ok(broker) => broker,
            Err(error) => {
                invalidate_runs_best_effort(
                    &access,
                    node_did,
                    &reserved_ids,
                    &evaluator_did,
                    "aborted eval launch",
                )
                .await;
                tracing::warn!(error = %format!("{error:#}"), "starting eval OAuth broker failed");
                return Err(EvalOperationError::Internal(
                    "failed to start eval OAuth broker".to_owned(),
                ));
            }
        };

        // Freeze and broker startup succeeded: clear any superseded terminal cache entries for these run_ids.
        {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for run_id in &reserved_ids {
                guard.terminal.remove(run_id);
            }
        }

        let effective_concurrency = trial_ceiling(max_concurrency, Isolation::Embedded);
        let state_for_hook = Arc::clone(&self.state);
        let on_run_finished = RunFinishedHook::new(move |run_id, outcome| {
            let mut locked = state_for_hook
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            record_outcome(&mut locked, run_id, outcome);
        });
        let allow_node_oauth = resolved_requests.iter().any(|req| req.allow_node_oauth);
        let options = RunOptions {
            scope,
            trial_budget: Some(self.trial_budget.clone()),
            wave_budget: Some(self.wave_budget.clone()),
            allow_node_oauth,
            on_run_finished: Some(on_run_finished),
            ..RunOptions::default()
        };

        let task_id = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let id = guard.next_task_id;
            guard.next_task_id = guard.next_task_id.wrapping_add(1);
            id
        };

        let state = Arc::clone(&self.state);
        let run_ids_for_task = reserved_ids.clone();
        let batch_cancel_for_task = batch_cancel.clone();
        let task = edge.spawn(async move {
            let mut guard = ActiveRunCleanupGuard {
                state: Arc::clone(&state),
                run_ids: run_ids_for_task.clone(),
                task_id,
                completed: false,
            };
            let registry = CheckRegistry::builtin();
            let recorder = DocumentRecorder::new(&access);
            let result = execute_frozen_batch(
                &frozen_runs,
                &recorder,
                &executor,
                &registry,
                batch_cancel_for_task,
                effective_concurrency,
                &options,
            )
            .await;
            broker.shutdown().await;

            let mut locked = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match result {
                Ok(outcomes) => {
                    for item in outcomes {
                        if locked.active.contains_key(&item.run_id) {
                            record_outcome(&mut locked, &item.run_id, &item.outcome);
                        }
                    }
                    for run_id in &run_ids_for_task {
                        if locked.active.contains_key(run_id) {
                            locked.record_terminal(
                                run_id,
                                EvalRunStatus::Failed,
                                Some("eval batch returned no outcome for run".to_owned()),
                            );
                        }
                    }
                }
                Err(error) => {
                    let message = format!("{error:#}");
                    for run_id in &run_ids_for_task {
                        if locked.active.contains_key(run_id) {
                            locked.record_terminal(
                                run_id,
                                EvalRunStatus::Failed,
                                Some(message.clone()),
                            );
                        }
                    }
                }
            }
            drop(locked);
            guard.disarm();
        });

        reservation.commit(task_id, task);

        Ok(EvalBatchLaunchReceipt {
            batch_id: batch_id.unwrap_or_else(|| {
                receipts
                    .first()
                    .map(|receipt| receipt.run_id.clone())
                    .unwrap_or_default()
            }),
            runs: receipts,
        })
    }

    fn reserve_slots(
        &self,
        requests: &[EvalLaunchRequest],
        batch_token: &CancellationToken,
    ) -> Result<SlotReservationGuard, EvalOperationError> {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.shutting_down || self.shutdown.is_cancelled() {
            return Err(EvalOperationError::RuntimeNotReady(
                "Runtime is shutting down.".to_owned(),
            ));
        }
        let mut reserved = Vec::with_capacity(requests.len());
        let peers: Vec<String> = requests
            .iter()
            .map(|req| {
                req.run_id
                    .as_deref()
                    .expect("resolved run_id before reserving slots")
                    .to_owned()
            })
            .collect();
        for run_id in &peers {
            let active_count = guard.active.len();
            let already_held = guard.active.contains_key(run_id);
            match eval_run_launch_slot_decision(active_count, self.max_active_runs, already_held) {
                EvalRunLaunchSlotDecision::Admit => {}
                EvalRunLaunchSlotDecision::RefuseDuplicateRunId => {
                    for rollback in &reserved {
                        guard.active.remove(rollback);
                    }
                    return Err(EvalOperationError::DuplicateRunId {
                        run_id: run_id.clone(),
                    });
                }
                EvalRunLaunchSlotDecision::RefuseAtCapacity => {
                    for rollback in &reserved {
                        guard.active.remove(rollback);
                    }
                    return Err(EvalOperationError::CapacityExceeded {
                        active: active_count,
                        max: self.max_active_runs,
                    });
                }
            }
            let (notifier, _) = watch::channel(0u64);
            guard.active.insert(
                run_id.clone(),
                ActiveRunEntry {
                    batch_token: batch_token.clone(),
                    batch_peers: peers.clone(),
                    cancel_requested: false,
                    frozen_ready: false,
                    notifier,
                },
            );
            reserved.push(run_id.clone());
        }
        guard.preparing_batches += 1;
        let _ = guard.prep_idle.send(guard.preparing_batches);
        Ok(SlotReservationGuard {
            state: Arc::clone(&self.state),
            run_ids: reserved,
            committed: false,
        })
    }

    async fn prepare_and_freeze(
        &self,
        access: &ConfigAccess,
        node_did: &str,
        evaluator_did: &str,
        runs_dir: &Path,
        requests: &[EvalLaunchRequest],
    ) -> Result<
        (
            Vec<FrozenRun>,
            Vec<EvalLaunchReceipt>,
            ScopeSelection,
            Placement,
            usize,
        ),
        EvalOperationError,
    > {
        let mut prepared = Vec::with_capacity(requests.len());
        let mut max_concurrency = 1usize;
        let mut batch_scope: Option<EvalLaunchScope> = None;
        let mut batch_placement: Option<Placement> = None;
        let mut batch_planned_slots = 0usize;
        let build = crate::http::version::version_response().build;
        let source_commit = build.git_sha.unwrap_or("unknown").to_owned();
        let source_dirty = build.git_dirty.unwrap_or(false);

        // Phase 1: Validate every run in the batch, reject existing run_ids,
        // and materialize staged subjects before creating any EvalRun record.
        for req in requests {
            let run_id = req
                .run_id
                .as_deref()
                .expect("resolved run_id before prepare_and_freeze");
            if load_run(access, node_did, run_id)
                .await
                .map_err(|error| {
                    tracing::warn!(error = %format!("{error:#}"), run_id, "checking existing eval run failed");
                    EvalOperationError::Internal("failed to check existing eval run".to_owned())
                })?
                .is_some()
            {
                return Err(EvalOperationError::DuplicateRunId {
                    run_id: run_id.to_owned(),
                });
            }
            let target_dir = run_dir(runs_dir, run_id)
                .map_err(|error| EvalOperationError::InvalidRequest(format!("{error:#}")))?;
            nuclei::task::spawn_blocking(move || refuse_if_held(&target_dir))
                .await
                .map_err(|error| {
                    if let Some(refused) = freeze_refused(&error) {
                        EvalOperationError::DuplicateRunId {
                            run_id: refused.to_string(),
                        }
                    } else {
                        EvalOperationError::Internal(
                            "failed to verify eval run directory ownership".to_owned(),
                        )
                    }
                })?;

            if let Some(expected_scope) = batch_scope {
                if req.scope != expected_scope {
                    return Err(EvalOperationError::InvalidRequest(format!(
                        "batch launch requires a uniform scope across all runs; got {:?} and {:?}",
                        expected_scope, req.scope
                    )));
                }
            } else {
                batch_scope = Some(req.scope);
            }
            max_concurrency = max_concurrency.max(req.concurrency as usize);

            let definition = load_definition(access, node_did, &req.definition_id).await?;
            if definition.subject.host_bash {
                return Err(EvalOperationError::HostBashRefused);
            }
            let split = split_from_param(req.split);
            let selected_case_count = validate_requested_cases(&definition, split, &req.case_ids)?;

            let cluster_nodes = definition_cluster_nodes(&definition);
            let run_placement = match cluster_nodes {
                Some(nodes) => Placement::dedicated_cluster(nodes as usize),
                None => Placement::dedicated_single(),
            };
            run_placement
                .validate()
                .map_err(|error| EvalOperationError::InvalidRequest(error.to_string()))?;
            if run_placement.node_count() > EMBEDDED_TRIAL_CEILING {
                return Err(EvalOperationError::InvalidRequest(format!(
                    "multi-node cluster of {} nodes exceeds embedded ceiling ({EMBEDDED_TRIAL_CEILING})",
                    run_placement.node_count()
                )));
            }
            if cluster_nodes.is_some() && req.scope == EvalLaunchScope::Pooled {
                return Err(EvalOperationError::InvalidRequest(
                    "pooled scope is not supported for multi-node cluster evaluations".to_owned(),
                ));
            }
            if let Some(expected_placement) = batch_placement {
                if run_placement != expected_placement {
                    return Err(EvalOperationError::InvalidRequest(
                        "batch launch requires a uniform node topology across all runs".to_owned(),
                    ));
                }
            } else {
                batch_placement = Some(run_placement);
            }

            let planned_slots_usize = selected_case_count
                .checked_mul(req.cells.len())
                .and_then(|value| value.checked_mul(req.trials_per_case as usize))
                .ok_or_else(|| {
                    EvalOperationError::InvalidRequest(
                        "planned trial slot count overflows bounds".to_owned(),
                    )
                })?;
            if planned_slots_usize == 0 || planned_slots_usize > MAX_PLANNED_SLOTS_PER_RUN {
                return Err(EvalOperationError::InvalidRequest(format!(
                    "planned trial slots ({planned_slots_usize}) must be between 1 and {MAX_PLANNED_SLOTS_PER_RUN}"
                )));
            }
            batch_planned_slots = batch_planned_slots
                .checked_add(planned_slots_usize)
                .filter(|&total| total <= MAX_PLANNED_SLOTS_PER_BATCH)
                .ok_or_else(|| {
                    EvalOperationError::InvalidRequest(format!(
                        "batch planned trial slots exceed limit ({MAX_PLANNED_SLOTS_PER_BATCH})"
                    ))
                })?;
            let planned_slots = u32::try_from(planned_slots_usize).map_err(|_| {
                EvalOperationError::InvalidRequest("planned trial slots exceed u32".to_owned())
            })?;

            let mut seen_cells = BTreeSet::new();
            for cell in &req.cells {
                if cell.cell_id.trim().is_empty() {
                    return Err(EvalOperationError::InvalidRequest(
                        "cell_id must be non-empty".to_owned(),
                    ));
                }
                if !seen_cells.insert(cell.cell_id.as_str()) {
                    return Err(EvalOperationError::InvalidRequest(format!(
                        "duplicate cell_id {:?}",
                        cell.cell_id
                    )));
                }
                validate_profile_backend_for_eval(
                    access,
                    node_did,
                    &cell.inference_profile_id,
                    req.allow_node_oauth,
                )
                .await?;
            }

            let subject_files =
                build_subject_for_definition(&definition, SubjectCommandExecution::Off).map_err(
                    |error| {
                        EvalOperationError::InvalidRequest(format!(
                            "building Engineer subject for {:?}: {error:#}",
                            definition.definition_id
                        ))
                    },
                )?;
            let base_divergences = subject_divergences(&subject_files);
            let staged_subject =
                nuclei::task::spawn_blocking(move || -> anyhow::Result<tempfile::TempDir> {
                    let dir = tempfile::Builder::new()
                        .prefix("gents-eval-subject-")
                        .tempdir()?;
                    write_subject_files(dir.path(), &subject_files)?;
                    Ok(dir)
                })
                .await
                .map_err(|error| {
                    tracing::warn!(error = %format!("{error:#}"), "materializing staged eval subject failed");
                    EvalOperationError::Internal(
                        "failed to materialize eval subject pack".to_owned(),
                    )
                })?;

            // `freeze::run_divergences` appends `definition_divergences` and
            // `build_divergence`, so pass only per-cell subject divergences.
            let mut divergences = Vec::new();
            let mut cells = Vec::with_capacity(req.cells.len());
            for cell in &req.cells {
                divergences.extend(
                    base_divergences
                        .iter()
                        .cloned()
                        .map(|divergence| divergence.in_cell(&cell.cell_id)),
                );
                cells.push(CellRequest {
                    cell_id: cell.cell_id.clone(),
                    label: cell.label.clone().unwrap_or_else(|| cell.cell_id.clone()),
                    source: CellSource::Directory(staged_subject.path().to_path_buf()),
                    agent_slot: cell
                        .agent_slot
                        .clone()
                        .unwrap_or_else(|| ENGINEER_SLOT.to_owned()),
                    inference_profile_id: cell.inference_profile_id.clone(),
                });
            }

            let run_request = RunRequest {
                run_id: run_id.to_owned(),
                owner: node_did.to_owned(),
                evaluator_did: evaluator_did.to_owned(),
                definition_id: req.definition_id.clone(),
                split,
                case_ids: req.case_ids.clone(),
                cells,
                trials_per_case: req.trials_per_case,
                seed_base: req.seed_base,
                deadline_secs: None,
                concurrency: req.concurrency,
                max_infra_retries: 2,
                breaker_threshold: default_breaker_threshold(),
                purpose: "eval".to_owned(),
                source_commit: source_commit.clone(),
                source_dirty,
                captures: Vec::new(),
                runs_dir: runs_dir.to_path_buf(),
                divergences: Some(divergences),
            };
            prepared.push(PreparedRunRequest {
                run_request,
                definition,
                scope: req.scope,
                allow_node_oauth: req.allow_node_oauth,
                planned_slots,
                subject_dir: staged_subject,
            });
        }

        // Phase 2: Freeze every run from its single validated definition
        // snapshot. If a later freeze fails, invalidate ONLY runs created by
        // this launch and clean up staged temp directories off the async pool.
        let mut frozen_runs: Vec<FrozenRun> = Vec::with_capacity(prepared.len());
        let mut created_run_ids: Vec<String> = Vec::with_capacity(prepared.len());
        let mut receipts = Vec::with_capacity(prepared.len());
        let mut temp_dirs: Vec<tempfile::TempDir> = Vec::with_capacity(prepared.len());
        let mut freeze_error: Option<EvalOperationError> = None;

        for item in prepared {
            let PreparedRunRequest {
                run_request,
                definition,
                scope,
                allow_node_oauth,
                planned_slots,
                subject_dir,
            } = item;
            let frozen_res = freeze_with_definition(
                access,
                &run_request,
                definition,
                Isolation::Embedded,
                allow_node_oauth,
            )
            .await;
            temp_dirs.push(subject_dir);
            match frozen_res {
                Ok(frozen) => {
                    let run_id = frozen.record.run_id.clone();
                    created_run_ids.push(run_id.clone());

                    let cancel_during_prep = {
                        let guard = self
                            .state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        guard
                            .active
                            .get(&run_id)
                            .is_some_and(|entry| entry.cancel_requested)
                    };
                    let dir_for_marker = frozen.run_dir.clone();
                    let runs_dir_for_marker = runs_dir.to_path_buf();
                    let run_id_for_marker = run_id.clone();
                    let _ = nuclei::task::spawn_blocking(move || {
                        if cancel_during_prep {
                            let _ = request_cancel(&runs_dir_for_marker, &run_id_for_marker);
                        } else {
                            let _ = clear_cancel(&dir_for_marker);
                        }
                    })
                    .await;

                    let needs_post_clear_cancel = {
                        let mut guard = self
                            .state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        if let Some(entry) = guard.active.get_mut(&run_id) {
                            entry.frozen_ready = true;
                            !cancel_during_prep && entry.cancel_requested
                        } else {
                            false
                        }
                    };
                    if needs_post_clear_cancel {
                        let runs_dir_for_marker = runs_dir.to_path_buf();
                        let run_id_for_marker = run_id.clone();
                        let _ = nuclei::task::spawn_blocking(move || {
                            request_cancel(&runs_dir_for_marker, &run_id_for_marker)
                        })
                        .await;
                    }

                    receipts.push(EvalLaunchReceipt {
                        run_id,
                        node_did: node_did.to_owned(),
                        definition_id: run_request.definition_id.clone(),
                        status: EvalRunStatus::Running,
                        planned_slots,
                        scope,
                    });
                    frozen_runs.push(frozen);
                }
                Err(error) => {
                    freeze_error = Some(classify_freeze_error(error));
                    break;
                }
            }
        }

        nuclei::task::spawn_blocking(move || drop(temp_dirs)).await;

        if freeze_error.is_none() {
            if let Err(error) = check_batch_node_oauth_isolation(&frozen_runs) {
                freeze_error = Some(EvalOperationError::NodeOAuthRefused(
                    freeze_refused(&error)
                        .map(ToString::to_string)
                        .unwrap_or_else(|| format!("{error:#}")),
                ));
            }
        }

        if let Some(error) = freeze_error {
            invalidate_runs_best_effort(
                access,
                node_did,
                &created_run_ids,
                evaluator_did,
                "aborted batch launch",
            )
            .await;
            return Err(error);
        }

        let requested_scope = scope_from_param(batch_scope.unwrap_or_default());
        let placement = batch_placement.unwrap_or_else(Placement::dedicated_single);
        Ok((
            frozen_runs,
            receipts,
            requested_scope,
            placement,
            max_concurrency,
        ))
    }
}

fn record_outcome(
    locked: &mut SupervisorState,
    run_id: &str,
    outcome: &anyhow::Result<RunOutcome>,
) {
    match outcome {
        Ok(outcome) => {
            let status = if outcome.cancelled {
                EvalRunStatus::Cancelled
            } else {
                EvalRunStatus::Completed
            };
            locked.record_terminal(run_id, status, None);
        }
        Err(error) => {
            locked.record_terminal(run_id, EvalRunStatus::Failed, Some(format!("{error:#}")));
        }
    }
}

fn validate_requested_cases(
    definition: &EvalDefinition,
    split: EvalSplit,
    case_ids: &Option<Vec<String>>,
) -> Result<usize, EvalOperationError> {
    if let Some(requested) = case_ids {
        let mut seen = BTreeSet::new();
        for case_id in requested {
            if let Some(case) = definition.cases.iter().find(|c| &c.case_id == case_id) {
                if case.split == EvalSplit::HeldOut {
                    return Err(EvalOperationError::HeldOutRefused {
                        definition_id: definition.definition_id.clone(),
                        case_id: case_id.clone(),
                    });
                }
                if case.split != split {
                    return Err(EvalOperationError::FreezeRefused(format!(
                        "case {case_id:?} in eval definition {:?} is in split {:?}, not {:?}",
                        definition.definition_id, case.split, split
                    )));
                }
            } else {
                return Err(EvalOperationError::FreezeRefused(format!(
                    "eval definition {:?} has no case {case_id:?}",
                    definition.definition_id
                )));
            }
            if !seen.insert(case_id.as_str()) {
                return Err(EvalOperationError::InvalidRequest(format!(
                    "duplicate case_id {case_id:?}"
                )));
            }
        }
        if seen.is_empty() {
            return Err(EvalOperationError::InvalidRequest(
                "case_ids must be non-empty when specified".to_owned(),
            ));
        }
        Ok(seen.len())
    } else {
        let count = definition
            .cases
            .iter()
            .filter(|case| case.split == split)
            .count();
        if count == 0 {
            return Err(EvalOperationError::FreezeRefused(format!(
                "eval definition {:?} has no cases in split {:?}",
                definition.definition_id, split
            )));
        }
        Ok(count)
    }
}

fn host_embedded_runtime_options() -> gents::DocumentRuntimeOptions {
    gents::DocumentRuntimeOptions {
        native_executables: gents_tools::native::NativeExecutables {
            host: std::env::current_exe().ok(),
            ..Default::default()
        },
        ..Default::default()
    }
}

fn classify_freeze_error(error: anyhow::Error) -> EvalOperationError {
    if let Some(refused) = freeze_refused(&error) {
        return EvalOperationError::FreezeRefused(refused.to_string());
    }
    tracing::warn!(error = %format!("{error:#}"), "eval freeze failed");
    EvalOperationError::Internal("failed to freeze eval run".to_owned())
}

pub(crate) async fn load_definition(
    access: &ConfigAccess,
    owner: &str,
    definition_id: &str,
) -> Result<EvalDefinition, EvalOperationError> {
    let found = access
        .transact_readonly("eval.load_definition", |txn| {
            Box::pin(async move {
                gents_documents::read_desired_state_document_in_txn(
                    txn,
                    Collection::EvalDefinition,
                    owner,
                    definition_id,
                )
                .await
            })
        })
        .await
        .map_err(|error| {
            tracing::warn!(error = %format!("{error:#}"), "loading eval definition failed");
            EvalOperationError::Internal("failed to load eval definition".to_owned())
        })?;
    let Some(value) = found else {
        return Err(EvalOperationError::NotFound(format!(
            "no eval definition {definition_id:?} on {owner}"
        )));
    };
    let definition: EvalDefinition = serde_json::from_value(value).map_err(|error| {
        EvalOperationError::InvalidRequest(format!(
            "decoding eval definition {definition_id:?}: {error}"
        ))
    })?;
    definition
        .validate()
        .map_err(|error| EvalOperationError::InvalidRequest(format!("{error:#}")))?;
    Ok(definition)
}

async fn validate_profile_backend_for_eval(
    access: &ConfigAccess,
    owner: &str,
    profile_id: &str,
    allow_node_oauth: bool,
) -> Result<(), EvalOperationError> {
    let profile_value = access
        .transact_readonly("eval.supervisor.load_profile", |txn| {
            Box::pin(async move {
                gents_documents::read_desired_state_document_in_txn(
                    txn,
                    Collection::InferenceProfile,
                    owner,
                    profile_id,
                )
                .await
            })
        })
        .await
        .map_err(|error| {
            tracing::warn!(error = %format!("{error:#}"), "loading inference profile failed");
            EvalOperationError::Internal("failed to load inference profile".to_owned())
        })?;
    let Some(profile_value) = profile_value else {
        return Err(EvalOperationError::FreezeRefused(format!(
            "inference profile {profile_id:?} does not exist on {owner}"
        )));
    };
    let profile: InferenceProfile = serde_json::from_value(profile_value).map_err(|error| {
        EvalOperationError::InvalidRequest(format!(
            "decoding inference profile {profile_id:?}: {error}"
        ))
    })?;
    let backend_id = profile.backend_id.as_str();
    let backend_value = access
        .transact_readonly("eval.supervisor.load_backend", |txn| {
            Box::pin(async move {
                gents_documents::read_desired_state_document_in_txn(
                    txn,
                    Collection::InferenceBackend,
                    owner,
                    backend_id,
                )
                .await
            })
        })
        .await
        .map_err(|error| {
            tracing::warn!(error = %format!("{error:#}"), "loading inference backend failed");
            EvalOperationError::Internal("failed to load inference backend".to_owned())
        })?;
    let Some(backend_value) = backend_value else {
        return Err(EvalOperationError::FreezeRefused(format!(
            "inference profile {profile_id:?} references missing backend"
        )));
    };
    let backend: InferenceBackend = serde_json::from_value(backend_value).map_err(|error| {
        EvalOperationError::InvalidRequest(format!("decoding inference backend: {error}"))
    })?;
    if backend.auth.uses_node_oauth() {
        match check_node_oauth_backend(access, owner, &backend, allow_node_oauth, false, false)
            .await
        {
            Ok(Ok(())) => {}
            Ok(Err(message)) => return Err(EvalOperationError::NodeOAuthRefused(message)),
            Err(error) => {
                tracing::warn!(
                    error = %format!("{error:#}"),
                    profile_id,
                    "checking node_oauth eligibility for eval failed"
                );
                return Err(EvalOperationError::Internal(
                    "failed to check OAuth credential availability".to_owned(),
                ));
            }
        }
    }
    if matches!(backend.auth, BackendAuth::Credential { .. }) {
        return Err(EvalOperationError::FreezeRefused(format!(
            "inference profile {profile_id:?} references a host BackendCredential secret which isolated eval trials cannot read"
        )));
    }
    Ok(())
}

async fn invalidate_runs_best_effort(
    access: &ConfigAccess,
    node_did: &str,
    run_ids: &[String],
    evaluator_did: &str,
    reason: &str,
) {
    for run_id in run_ids {
        if let Err(inv_err) = invalidate_run(access, node_did, run_id, evaluator_did, reason).await
        {
            tracing::warn!(
                run_id,
                error = %format!("{inv_err:#}"),
                "failed to invalidate aborted eval run"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eval_host_action_decision_matches_lean() {
        gents_lean_vocab::families::eval_eval_host_action_decision::replay::<EvalHostActionDecision>(
            |input| {
                eval_host_action_decision(
                    input.caller_is_owner_or_admin,
                    input.node_matches,
                    input.runtime_ready,
                    input.allow_host_bash,
                )
            },
        );
    }

    #[test]
    fn eval_run_launch_slot_decision_matches_lean() {
        gents_lean_vocab::families::eval_eval_run_launch_slot::replay::<EvalRunLaunchSlotDecision>(
            |input| {
                eval_run_launch_slot_decision(
                    input.active_runs as usize,
                    input.max_active_runs as usize,
                    input.already_held,
                )
            },
        );
    }
}
