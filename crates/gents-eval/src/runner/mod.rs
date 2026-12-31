mod batch;
pub mod cluster;
pub mod divergence;
pub mod embedded;
pub mod executor;
mod files;
pub mod freeze;
pub mod goal;
pub mod grade;
pub mod harness;
pub(crate) mod liveness;
mod oauth_broker;
mod outage;
pub mod plan;
pub mod progress;
mod projection;
pub mod record;
pub mod review;
pub mod scripted;
pub(crate) mod spec;
pub mod subject_binding;
mod trial;
pub mod view;

pub use batch::{execute_frozen_batch, run_batch, BatchRunResult};
pub use cluster::{
    allocate_waves, allocate_waves_with_budget, allocate_waves_with_cap,
    canonical_backend_compatibility_key, classify_case, estimate_case_agent_weight,
    extract_conflict_surface, extract_conflict_surface_from_spec, prepare_home_for_server,
    read_stage_bindings, resolve_scope, trial_ceiling_for_nodes, AfterWaveIsolationOracle,
    ChildBashMode, ChildProcessConfig, ChildProcessNodeControl, ClusterError, ConflictKey,
    ConflictSurface, CrossTenantLeak, DedicatedReason, EligibilityContext, EligibilityDecision,
    EvalCluster, InProcessNodeControl, InProcessNodeSpec, LeasedTenant, NodeControl, NodeHandle,
    NodeTarget, NodeTopology, Placement, PooledProvenance, PooledServerGeneration,
    PooledTenantProvisioner, PooledWaveSpec, PooledWorkload, ResolvedScope, Scope, ScopeSelection,
    SharedWaveServer, StageBindingEntry, StageBindingRecord, StageBindingStore, TenantHandle, Wave,
    WaveAttempt, WaveBootstrapContext, WaveDensityBudget, WaveIsolationOracle, WaveOracleReport,
    WavePlan, STAGE_BINDINGS_FILE,
};
pub use executor::{
    Capture, CaptureResult, FileRef, FixtureDocument, FixtureFile, InferenceBinding, Isolation,
    StageEvidence, StageSpec, TrialEvidence, TrialExecutor, TrialFixtures, TrialLocator, TrialSpec,
};
pub use freeze::documents::{check_node_oauth_backend, definition_ref, load_definition};
pub use freeze::snapshot::{read_frozen_definition, DEFINITION_FILE};
pub use freeze::validate::directory_name as validate_directory_name;
pub use freeze::{
    check_batch_node_oauth_isolation, freeze, freeze_refused, freeze_with_definition, CellRequest,
    CellSource, FreezeRefused, FrozenCell, FrozenRun, RunRequest,
};
pub use goal::{case_goal, GoalEntry, SCHEMAS_GOAL};
pub use grade::{grade, trial_score, VerdictRow};
pub use liveness::{
    clear_cancel, refuse_if_held, request_cancel, run_dir, run_finished, running_elsewhere,
    slots_owed, CANCEL_MARKER, STALE_WINDOW,
};
pub use oauth_broker::BrokerSession;
pub use plan::{
    abandonment_bounded_slots, attempt_retryable, not_evidence_slots, plan, trial_id_for,
    PlannedTrial, MAX_ABANDONED_ATTEMPTS,
};
pub use progress::{
    host_alive, is_fresh, read_progress, Holder, InFlight, LastToolCall, LiveSnapshot, Progress,
    StageProgress, ToolTally, PROGRESS_FILE,
};
pub use record::{DocumentRecorder, Recorder};
pub use scripted::{ScriptKey, ScriptedExecutor};
pub use view::{
    read_evidence_record, read_run_view, run_view, EvidenceRecord, RunView, EVIDENCE_FILE,
    REPORT_FILE,
};

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use futures::StreamExt;
use nuclei::sync::CancellationToken;

use crate::checks::CheckRegistry;
use crate::runner::freeze::{freeze_with_archives, thaw_with_archives, FreezeEnv};
use crate::runner::liveness::{cancel_requested, marker_poll};
use crate::runner::outage::{breaker_step, ProviderGate};
use crate::runner::progress::ProgressWriter;
use crate::runner::trial::{execute_trial, DecidedOutcome, Slot, TrialContext, ViewWriter};
use crate::TrialRecord;
use gents_store::config_client::ConfigAccess;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunOutcome {
    pub run_id: String,
    pub completed: u32,
    pub abandoned: u32,
    pub not_evidence: u32,
    pub breaker_tripped: bool,
    pub cancelled: bool,
}

#[derive(Debug)]
pub struct ProviderDown {
    pub outcome: RunOutcome,
    pub cause: ProviderDownCause,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderDownCause {
    /// The breaker: attempts in a row that were not evidence although the
    /// provider answered after each.
    NoEvidence { consecutive: u32 },
    /// The provider did not answer for the whole outage wait.
    Unanswered { waited: Duration },
}

impl std::fmt::Display for ProviderDown {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let run_id = &self.outcome.run_id;
        match self.cause {
            ProviderDownCause::NoEvidence { consecutive } => write!(
                f,
                "eval run {run_id} stopped: {consecutive} trials in a row produced no evidence while the provider answered; `gents utils eval resume {run_id}` attempts their slots again"
            ),
            ProviderDownCause::Unanswered { waited } => write!(
                f,
                "eval run {run_id} stopped: the provider did not answer for {}s; `gents utils eval resume {run_id}` continues once it does",
                waited.as_secs()
            ),
        }
    }
}

impl std::error::Error for ProviderDown {}

pub fn provider_down(error: &anyhow::Error) -> Option<&ProviderDown> {
    error.downcast_ref::<ProviderDown>()
}

/// Most trials one process runs at once on in-process (embedded) DefraDB
/// nodes, whatever a run or batch asks for.
///
/// External premise (DefraDB `db::txn::catalog::Catalog` at the pinned
/// revision): each collection a transaction loads clones the transaction's
/// whole collection cache through an RCU swap, and the replaced copies wait
/// for kovan's deferred reclamation, which every embedded node in the process
/// shares. Those copies dominated the live heap, and the footprint grew
/// faster than the node count: on `configurator-l1-inference`, 4 embedded
/// trials peaked at 2.4 GB and 8 at 5.6 GB, while 16 passed 18 GB within
/// 70 seconds and an unbounded batch reached a 132 GB footprint. Raise this
/// only with a re-measured footprint.
pub const EMBEDDED_TRIAL_CEILING: usize = 4;

/// The trials `isolation` may hold at once when `requested` are asked for.
pub fn trial_ceiling(requested: usize, isolation: Isolation) -> usize {
    match isolation {
        Isolation::Embedded | Isolation::Contained => requested.clamp(1, EMBEDDED_TRIAL_CEILING),
        Isolation::Process => requested.max(1),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BudgetPriority {
    Normal,
    Pooled,
}

struct BudgetWaiter {
    needed: usize,
    tx: nuclei::sync::oneshot::Sender<TrialPermit>,
}

struct TrialBudgetState {
    available: usize,
    high_waiters: std::collections::VecDeque<BudgetWaiter>,
    normal_waiters: std::collections::VecDeque<BudgetWaiter>,
}

struct TrialBudgetInner {
    limit: usize,
    state: std::sync::Mutex<TrialBudgetState>,
    waiter_notify: nuclei::sync::Notify,
}

impl TrialBudgetInner {
    fn lock(&self) -> std::sync::MutexGuard<'_, TrialBudgetState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn prune_closed(queue: &mut std::collections::VecDeque<BudgetWaiter>) -> bool {
        let before = queue.len();
        queue.retain(|waiter| !waiter.tx.is_closed());
        queue.len() != before
    }

    fn serve_front(
        self: &Arc<Self>,
        available: &mut usize,
        queue: &mut std::collections::VecDeque<BudgetWaiter>,
    ) -> bool {
        let Some(waiter) = queue.front() else {
            return false;
        };
        if *available < waiter.needed {
            return false;
        }
        let waiter = queue.pop_front().expect("checked non-empty queue");
        let permit = TrialPermit {
            inner: Arc::clone(self),
            permits: waiter.needed,
        };
        match waiter.tx.send(permit) {
            Ok(()) => *available -= waiter.needed,
            Err(permit) => {
                let _ = permit.defuse();
            }
        }
        true
    }

    fn dispatch(self: &Arc<Self>, state: &mut TrialBudgetState) {
        loop {
            Self::prune_closed(&mut state.high_waiters);
            if !state.high_waiters.is_empty() {
                if self.serve_front(&mut state.available, &mut state.high_waiters) {
                    continue;
                }
                return;
            }
            Self::prune_closed(&mut state.normal_waiters);
            if self.serve_front(&mut state.available, &mut state.normal_waiters) {
                continue;
            }
            return;
        }
    }

    fn on_waiter_dropped(self: &Arc<Self>) {
        let mut state = self.lock();
        self.dispatch(&mut state);
    }

    fn release(self: &Arc<Self>, permits: usize) {
        let mut state = self.lock();
        state.available = state.available.saturating_add(permits).min(self.limit);
        self.dispatch(&mut state);
    }
}

struct BudgetAcquireFuture {
    inner: Arc<TrialBudgetInner>,
    rx: Option<nuclei::sync::oneshot::Receiver<TrialPermit>>,
}

impl std::future::Future for BudgetAcquireFuture {
    type Output = Result<TrialPermit>;

    fn poll(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        let rx = self
            .rx
            .as_mut()
            .expect("BudgetAcquireFuture polled after completion");
        match std::pin::Pin::new(rx).poll(cx) {
            std::task::Poll::Ready(result) => {
                self.rx = None;
                std::task::Poll::Ready(result.map_err(|_| anyhow::anyhow!("trial budget closed")))
            }
            std::task::Poll::Pending => std::task::Poll::Pending,
        }
    }
}

impl Drop for BudgetAcquireFuture {
    fn drop(&mut self) {
        if let Some(rx) = self.rx.take() {
            drop(rx);
            self.inner.on_waiter_dropped();
        }
    }
}

pub(crate) struct TrialPermit {
    inner: Arc<TrialBudgetInner>,
    permits: usize,
}

impl TrialPermit {
    fn defuse(mut self) -> usize {
        std::mem::replace(&mut self.permits, 0)
    }
}

impl Drop for TrialPermit {
    fn drop(&mut self) {
        if self.permits > 0 {
            self.inner.release(self.permits);
        }
    }
}

#[derive(Clone)]
pub struct TrialBudget(Arc<TrialBudgetInner>);

impl std::fmt::Debug for TrialBudget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TrialBudget")
            .field("limit", &self.0.limit)
            .field("available", &self.available_permits())
            .finish()
    }
}

impl TrialBudget {
    pub fn new(limit: usize) -> Result<Self> {
        anyhow::ensure!(limit > 0, "trial concurrency must be at least 1");
        Ok(Self(Arc::new(TrialBudgetInner {
            limit,
            state: std::sync::Mutex::new(TrialBudgetState {
                available: limit,
                high_waiters: std::collections::VecDeque::new(),
                normal_waiters: std::collections::VecDeque::new(),
            }),
            waiter_notify: nuclei::sync::Notify::new(),
        })))
    }

    pub(crate) fn available_permits(&self) -> usize {
        self.0.lock().available
    }

    #[cfg(test)]
    pub(crate) async fn wait_until_queued(&self, normal: usize, pooled: usize) {
        loop {
            let notified = self.0.waiter_notify.notified();
            {
                let mut state = self.0.lock();
                TrialBudgetInner::prune_closed(&mut state.high_waiters);
                TrialBudgetInner::prune_closed(&mut state.normal_waiters);
                if state.normal_waiters.len() >= normal && state.high_waiters.len() >= pooled {
                    return;
                }
            }
            notified.await;
        }
    }

    pub(crate) async fn acquire_many(&self, count: usize) -> Result<TrialPermit> {
        self.acquire_with_priority(count, BudgetPriority::Normal)
            .await
    }

    pub(crate) async fn acquire_with_priority(
        &self,
        count: usize,
        priority: BudgetPriority,
    ) -> Result<TrialPermit> {
        let needed = count.clamp(1, self.0.limit);
        let rx = {
            let mut state = self.0.lock();
            if TrialBudgetInner::prune_closed(&mut state.high_waiters)
                | TrialBudgetInner::prune_closed(&mut state.normal_waiters)
            {
                self.0.dispatch(&mut state);
            }
            let can_fast_path = match priority {
                BudgetPriority::Pooled => {
                    state.high_waiters.is_empty() && state.available >= needed
                }
                BudgetPriority::Normal => {
                    state.high_waiters.is_empty()
                        && state.normal_waiters.is_empty()
                        && state.available >= needed
                }
            };
            if can_fast_path {
                state.available -= needed;
                return Ok(TrialPermit {
                    inner: Arc::clone(&self.0),
                    permits: needed,
                });
            }
            let (tx, rx) = nuclei::sync::oneshot::channel();
            let waiter = BudgetWaiter { needed, tx };
            match priority {
                BudgetPriority::Pooled => state.high_waiters.push_back(waiter),
                BudgetPriority::Normal => state.normal_waiters.push_back(waiter),
            }
            self.0.waiter_notify.notify_waiters();
            rx
        };
        BudgetAcquireFuture {
            inner: Arc::clone(&self.0),
            rx: Some(rx),
        }
        .await
    }
}

impl PartialEq for TrialBudget {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for TrialBudget {}

type RunFinishedCallback = dyn Fn(&str, &Result<RunOutcome>) + Send + Sync;

#[derive(Clone)]
pub struct RunFinishedHook(Arc<RunFinishedCallback>);

impl RunFinishedHook {
    pub fn new<F>(callback: F) -> Self
    where
        F: Fn(&str, &Result<RunOutcome>) + Send + Sync + 'static,
    {
        Self(Arc::new(callback))
    }

    pub(crate) fn notify(&self, run_id: &str, result: &Result<RunOutcome>) {
        (self.0)(run_id, result);
    }
}

impl std::fmt::Debug for RunFinishedHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RunFinishedHook(..)")
    }
}

impl PartialEq for RunFinishedHook {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for RunFinishedHook {}

/// Default per-wave co-tenant cap for pooled wave packing (`8` co-tenants per
/// shared server -> ~`16` servers for `C=128`, well within the 16-sibling
/// complete pairwise write-probe coverage of `AfterWaveIsolationOracle`).
pub const DEFAULT_POOLED_WAVE_CAP: usize = 8;

/// Default per-wave summed `agent_weight` cap across co-tenants sharing one
/// pooled server generation so heavy 3–4-agent suites pack 4–5 co-tenants
/// (`<= 16` agents/server) without saturating per-server CPU or DefraDB.
pub const DEFAULT_POOLED_WAVE_MAX_AGENTS: usize = 16;

/// Hard cap on the number of tenants pre-provisioned in a single pooled server
/// generation so large conflict-free runs stay bounded in startup time and RSS.
pub const MAX_POOLED_WAVE_TENANTS: usize = 128;

/// Resolves the per-wave `(max_tenants, max_agents)` budget from an optional
/// explicit `--max-wave-size` override.
///
/// When unset, uses `(DEFAULT_POOLED_WAVE_CAP, DEFAULT_POOLED_WAVE_MAX_AGENTS)`
/// (`8` co-tenants, `16` summed agents). When explicitly set, clamps
/// `max_tenants` to `1..=MAX_POOLED_WAVE_TENANTS` and scales `max_agents`
/// proportionally (`ceil(max_tenants * DEFAULT_POOLED_WAVE_MAX_AGENTS / DEFAULT_POOLED_WAVE_CAP)`).
pub(crate) fn pooled_wave_density_budget(max_wave_size: Option<usize>) -> WaveDensityBudget {
    match max_wave_size {
        Some(requested) => {
            let max_tenants = requested.clamp(1, MAX_POOLED_WAVE_TENANTS);
            let max_agents = max_tenants
                .saturating_mul(DEFAULT_POOLED_WAVE_MAX_AGENTS)
                .div_ceil(DEFAULT_POOLED_WAVE_CAP.max(1))
                .max(1);
            WaveDensityBudget {
                max_tenants: Some(max_tenants),
                max_agents: Some(max_agents),
            }
        }
        None => WaveDensityBudget {
            max_tenants: Some(DEFAULT_POOLED_WAVE_CAP.clamp(1, MAX_POOLED_WAVE_TENANTS)),
            max_agents: Some(DEFAULT_POOLED_WAVE_MAX_AGENTS.max(1)),
        },
    }
}

pub(crate) fn warn_if_wave_exceeds_pairwise_write_probes(max_wave_size: Option<usize>) {
    let full_pairwise_limit = cluster::oracle::MAX_WRITE_PROBE_SIBLINGS + 1;
    if let Some(requested) = max_wave_size.filter(|&size| size > full_pairwise_limit) {
        tracing::warn!(
            requested_max_wave_size = requested,
            full_pairwise_write_probe_limit = full_pairwise_limit,
            "pooled waves larger than {} co-tenants use sampled write probes in AfterWaveIsolationOracle (read probes remain complete)",
            full_pairwise_limit
        );
    }
}

/// Bounds concurrently booted pooled wave servers so total provisioned
/// co-tenants across active waves never exceeds `effective_concurrency` (a
/// single wave larger than `effective_concurrency` acquires all permits and
/// runs alone so no wave can ever deadlock).
pub(crate) struct WaveSlotBudget {
    capacity: usize,
    permits: Arc<nuclei::sync::Semaphore>,
}

impl WaveSlotBudget {
    pub(crate) fn new(effective_concurrency: usize) -> Self {
        let capacity = effective_concurrency.clamp(1, u32::MAX as usize);
        Self {
            capacity,
            permits: Arc::new(nuclei::sync::Semaphore::new(capacity)),
        }
    }

    pub(crate) async fn acquire(
        &self,
        wave_tenants: usize,
    ) -> Result<nuclei::sync::OwnedSemaphorePermit> {
        let needed = wave_tenants.clamp(1, self.capacity) as u32;
        Arc::clone(&self.permits)
            .acquire_many_owned(needed)
            .await
            .map_err(|_| anyhow::anyhow!("pooled wave slot budget semaphore closed"))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunOptions {
    pub trial_budget: Option<TrialBudget>,
    /// Optional shared budget governing concurrently active pooled server
    /// generations across a multi-run batch (kept separate from `trial_budget`
    /// so acquiring a wave permit before trial permits can never deadlock).
    pub wave_budget: Option<TrialBudget>,
    pub scope: ScopeSelection,
    /// Optional explicit per-wave co-tenant cap (`--max-wave-size`), overriding
    /// [`DEFAULT_POOLED_WAVE_CAP`] (clamped to `1..=MAX_POOLED_WAVE_TENANTS`)
    /// and scaling the per-wave agent budget proportionally.
    pub max_wave_size: Option<usize>,
    pub poll_backoff_base: Duration,
    pub poll_backoff_cap: Duration,
    /// How long a run starts no trial while the provider does not answer
    /// before it stops.
    pub provider_wait_limit: Duration,
    pub provider_probe_gap: Duration,
    /// Optional per-trial wall-clock timeout in seconds (`--trial-timeout`).
    /// Absent, a trial runs until its stages finish or the run is cancelled.
    pub trial_timeout_secs: Option<u64>,
    pub allow_node_oauth: bool,
    /// Optional per-run terminal callback invoked immediately when each run in
    /// a batch finalizes, before slower siblings complete.
    pub on_run_finished: Option<RunFinishedHook>,
}

impl Default for RunOptions {
    fn default() -> Self {
        Self {
            trial_budget: None,
            wave_budget: None,
            scope: ScopeSelection::Auto,
            max_wave_size: None,
            poll_backoff_base: Duration::from_secs(5),
            poll_backoff_cap: Duration::from_secs(60),
            provider_wait_limit: Duration::from_secs(15 * 60),
            provider_probe_gap: Duration::from_secs(10),
            trial_timeout_secs: None,
            allow_node_oauth: false,
            on_run_finished: None,
        }
    }
}

pub async fn prepare_run(
    access: &ConfigAccess,
    request: &RunRequest,
    isolation: Isolation,
) -> Result<FrozenRun> {
    refuse_if_held(&run_dir(&request.runs_dir, &request.run_id)?)?;
    freeze(access, request, isolation).await
}

pub async fn run(
    access: &ConfigAccess,
    request: &RunRequest,
    executor: &dyn TrialExecutor,
    registry: &CheckRegistry,
    cancel: CancellationToken,
    options: &RunOptions,
) -> Result<RunOutcome> {
    refuse_if_held(&run_dir(&request.runs_dir, &request.run_id)?)?;
    let mut frozen = freeze_with_archives(
        access,
        request,
        FreezeEnv {
            isolation: executor.isolation(),
            archives: executor.core_pack_archives(),
            allow_node_oauth: options.allow_node_oauth,
            containerized: executor.uses_containerized_children(),
        },
    )
    .await?;
    let broker =
        oauth_broker::BrokerSession::start_for_runs(access, std::slice::from_mut(&mut frozen))
            .await?;
    let outcome = async {
        clear_cancel(&frozen.run_dir)?;
        let recorder = DocumentRecorder::new(access);
        execute_frozen(&frozen, &recorder, executor, registry, cancel, options).await
    }
    .await;
    broker.shutdown().await;
    outcome
}

pub struct RunLocation<'a> {
    pub owner: &'a str,
    pub run_id: &'a str,
    pub runs_dir: &'a Path,
}

pub async fn resume(
    access: &ConfigAccess,
    location: RunLocation<'_>,
    executor: &dyn TrialExecutor,
    registry: &CheckRegistry,
    cancel: CancellationToken,
    options: &RunOptions,
) -> Result<RunOutcome> {
    let mut frozen = thaw_with_archives(
        access,
        location.owner,
        location.run_id,
        location.runs_dir,
        FreezeEnv {
            isolation: executor.isolation(),
            archives: executor.core_pack_archives(),
            allow_node_oauth: options.allow_node_oauth,
            containerized: executor.uses_containerized_children(),
        },
    )
    .await?;
    let broker =
        oauth_broker::BrokerSession::start_for_runs(access, std::slice::from_mut(&mut frozen))
            .await?;
    let outcome = async {
        clear_cancel(&frozen.run_dir)?;
        let recorder = DocumentRecorder::new(access);
        execute_frozen(&frozen, &recorder, executor, registry, cancel, options).await
    }
    .await;
    broker.shutdown().await;
    outcome
}

pub(crate) async fn execute_frozen(
    frozen: &FrozenRun,
    recorder: &dyn Recorder,
    executor: &dyn TrialExecutor,
    registry: &CheckRegistry,
    cancel: CancellationToken,
    options: &RunOptions,
) -> Result<RunOutcome> {
    let cancel = cancel.child_token();
    let owner = frozen.record.owner.as_str();
    let run_id = frozen.record.run_id.as_str();
    let origin = &frozen.record.origin;
    let requested = origin.concurrency.max(1) as usize;
    let concurrency =
        trial_ceiling_for_nodes(requested, executor.isolation(), executor.nodes_per_trial());
    if concurrency < requested {
        tracing::warn!(
            run_id,
            requested,
            running = concurrency,
            "eval run holds embedded trials to the per-process ceiling"
        );
    }

    let mut outcome = RunOutcome {
        run_id: run_id.to_owned(),
        ..RunOutcome::default()
    };
    let mut consecutive = 0u32;
    let progress = ProgressWriter::new(&frozen.run_dir);
    let _held = progress.hold();
    let heartbeat_gap = marker_poll(options).max(Duration::from_millis(250));
    let views = ViewWriter::default();
    views.refresh(frozen, recorder).await;
    let provider = ProviderGate::new(options);
    warn_if_wave_exceeds_pairwise_write_probes(options.max_wave_size);
    let wave_density = pooled_wave_density_budget(options.max_wave_size);
    let run_trial_budget = match &options.trial_budget {
        Some(budget) => budget.clone(),
        None => TrialBudget::new(concurrency)?,
    };

    loop {
        progress.heartbeat(heartbeat_gap);
        if cancel_requested(&frozen.run_dir, &cancel) {
            break;
        }
        let existing = recorder.load_trials(owner, run_id).await?;
        let planned = plan(origin, run_id, &existing, origin.max_infra_retries);
        if planned.is_empty() {
            outcome.not_evidence = settled(run_id, &existing);
            break;
        }

        let partitioned = partition_for_scope(
            frozen,
            &planned,
            options.scope,
            executor.supports_pooled(),
            executor.wants_script_key(),
            wave_density,
            concurrency,
        )?;
        let pass_state = PassState::new(std::mem::take(&mut outcome), consecutive);
        {
            let trial_context = TrialContext {
                frozen,
                recorder,
                executor,
                registry,
                cancel: &cancel,
                trial_budget: Some(&run_trial_budget),
                budget_priority: BudgetPriority::Normal,
                trial_timeout: options.trial_timeout_secs.map(Duration::from_secs),
                provider: &provider,
                progress: &progress,
                views: &views,
            };

            if !partitioned.pooled_waves.is_empty() {
                let wave_sizes: Vec<usize> = partitioned
                    .pooled_waves
                    .iter()
                    .map(|(spec, _)| spec.co_tenants.len())
                    .collect();
                let wave_limit =
                    batch::concurrent_wave_limit(&wave_sizes, concurrency, executor.isolation());
                let wave_slot_budget = WaveSlotBudget::new(concurrency);
                let wave_ctx = SingleWaveContext {
                    trial_context: &trial_context,
                    options,
                    heartbeat_gap,
                    wave_slot_budget: &wave_slot_budget,
                    pass_state: &pass_state,
                };
                futures::stream::iter(&partitioned.pooled_waves)
                    .map(|(wave_spec, wave_slots)| {
                        run_single_pooled_wave(&wave_ctx, wave_spec, wave_slots)
                    })
                    .buffer_unordered(wave_limit)
                    .collect::<Vec<()>>()
                    .await;
            }

            if !partitioned.dedicated_slots.is_empty()
                && !pass_state.halted(&frozen.run_dir, &cancel)
            {
                run_planned_group(
                    &trial_context,
                    &partitioned.dedicated_slots,
                    concurrency,
                    options,
                    heartbeat_gap,
                    &pass_state,
                    None,
                )
                .await;
            }
        }

        let counters = pass_state.into_counters();
        outcome = counters.outcome;
        consecutive = counters.consecutive;
        let retried = counters.retried;
        let tripped = counters.tripped;
        let unanswered = counters.unanswered;
        let failed = counters.failed;

        if let Some(error) = failed {
            return Err(error);
        }
        if let Some(consecutive_not_evidence) = tripped {
            tracing::error!(
                run_id,
                consecutive_not_evidence,
                "eval run stopped: trials produce no evidence while the provider answers"
            );
            return Err(anyhow::Error::from(ProviderDown {
                outcome,
                cause: ProviderDownCause::NoEvidence {
                    consecutive: consecutive_not_evidence,
                },
            }));
        }
        if unanswered {
            let waited = options.provider_wait_limit;
            tracing::error!(
                run_id,
                waited_secs = waited.as_secs(),
                "eval run stopped: the provider did not answer"
            );
            return Err(anyhow::Error::from(ProviderDown {
                outcome,
                cause: ProviderDownCause::Unanswered { waited },
            }));
        }
        if cancel_requested(&frozen.run_dir, &cancel) {
            break;
        }
        if let Some(backoff) = retried
            .iter()
            .map(|attempt| backoff_for(options, *attempt))
            .max()
        {
            tracing::info!(
                run_id,
                backoff = ?backoff,
                "eval run waits before planning the slots that produced no evidence again"
            );
            let wait = nuclei::time::sleep(backoff);
            let mut wait = std::pin::pin!(wait);
            let mut watch = nuclei::time::interval(marker_poll(options));
            loop {
                nuclei::select! {
                    _ = cancel.cancelled() => break,
                    _ = watch.tick() => {
                        progress.heartbeat(heartbeat_gap);
                        if cancel_requested(&frozen.run_dir, &cancel) {
                            break;
                        }
                    }
                    _ = &mut wait => break,
                }
            }
            if cancel.is_cancelled() {
                break;
            }
        }
    }

    if cancel.is_cancelled() {
        let existing = recorder.load_trials(owner, run_id).await?;
        if slots_owed(&frozen.record, &existing) == 0 {
            outcome.not_evidence = settled(run_id, &existing);
        } else {
            outcome.cancelled = true;
        }
    }
    views.refresh(frozen, recorder).await;
    tracing::info!(
        run_id,
        completed = outcome.completed,
        abandoned = outcome.abandoned,
        not_evidence = outcome.not_evidence,
        cancelled = outcome.cancelled,
        "eval run pass finished"
    );
    Ok(outcome)
}

struct PassCounters {
    outcome: RunOutcome,
    consecutive: u32,
    retried: Vec<u32>,
    tripped: Option<u32>,
    unanswered: bool,
    failed: Option<anyhow::Error>,
}

struct PassState {
    counters: std::sync::Mutex<PassCounters>,
    stop: AtomicBool,
    admission_stopped: CancellationToken,
}

impl PassState {
    fn new(outcome: RunOutcome, consecutive: u32) -> Self {
        Self {
            counters: std::sync::Mutex::new(PassCounters {
                outcome,
                consecutive,
                retried: Vec::new(),
                tripped: None,
                unanswered: false,
                failed: None,
            }),
            stop: AtomicBool::new(false),
            admission_stopped: CancellationToken::new(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, PassCounters> {
        self.counters
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn halt(&self) {
        self.stop.store(true, Ordering::Relaxed);
        self.admission_stopped.cancel();
    }

    fn record_error(&self, error: anyhow::Error, cancel: &CancellationToken) {
        self.lock().failed.get_or_insert(error);
        self.halt();
        cancel.cancel();
    }

    fn halted(&self, run_dir: &Path, cancel: &CancellationToken) -> bool {
        if self.stop.load(Ordering::Relaxed)
            || self.admission_stopped.is_cancelled()
            || cancel_requested(run_dir, cancel)
        {
            return true;
        }
        let guard = self.lock();
        guard.failed.is_some() || guard.tripped.is_some() || guard.unanswered
    }

    fn can_run_oracle(&self, cancel: &CancellationToken) -> bool {
        if cancel.is_cancelled() {
            return false;
        }
        let guard = self.lock();
        guard.failed.is_none() && guard.tripped.is_none() && !guard.unanswered
    }

    fn into_counters(self) -> PassCounters {
        self.counters
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

struct SingleWaveContext<'a> {
    trial_context: &'a TrialContext<'a>,
    options: &'a RunOptions,
    heartbeat_gap: Duration,
    wave_slot_budget: &'a WaveSlotBudget,
    pass_state: &'a PassState,
}

async fn run_single_pooled_wave(
    ctx: &SingleWaveContext<'_>,
    wave_spec: &PooledWaveSpec,
    wave_slots: &[PlannedTrial],
) {
    let frozen = ctx.trial_context.frozen;
    let cancel = ctx.trial_context.cancel;
    let owner = frozen.record.owner.as_str();
    let run_id = frozen.record.run_id.as_str();
    let poll_gap = marker_poll(ctx.options);

    if ctx.pass_state.halted(&frozen.run_dir, cancel) {
        return;
    }

    let _wave_slot_permit = {
        let acquired = with_heartbeat_and_cancel(
            ctx.trial_context.progress,
            &frozen.run_dir,
            cancel,
            ctx.heartbeat_gap,
            poll_gap,
            async {
                nuclei::select! {
                    biased;
                    () = ctx.pass_state.admission_stopped.cancelled() => None,
                    permit = ctx.wave_slot_budget.acquire(wave_slots.len()) => Some(permit),
                }
            },
        )
        .await;
        match acquired {
            Some(Some(Ok(permit))) => permit,
            Some(Some(Err(error))) => {
                ctx.pass_state.record_error(error, cancel);
                return;
            }
            Some(None) | None => return,
        }
    };

    let _wave_permit = match &ctx.options.wave_budget {
        Some(budget) => {
            let acquired = with_heartbeat_and_cancel(
                ctx.trial_context.progress,
                &frozen.run_dir,
                cancel,
                ctx.heartbeat_gap,
                poll_gap,
                async {
                    nuclei::select! {
                        biased;
                        () = ctx.pass_state.admission_stopped.cancelled() => None,
                        permit = budget.acquire_many(1) => Some(permit),
                    }
                },
            )
            .await;
            match acquired {
                Some(Some(Ok(permit))) => Some(permit),
                Some(Some(Err(_))) => {
                    ctx.pass_state.record_error(
                        anyhow::anyhow!("pooled wave budget semaphore closed"),
                        cancel,
                    );
                    return;
                }
                Some(None) | None => return,
            }
        }
        None => None,
    };

    if ctx.pass_state.halted(&frozen.run_dir, cancel) {
        return;
    }

    let mut wave_guard =
        ActiveWaveGuard::new(ctx.trial_context.executor, wave_spec.wave_id.clone());
    let begin_future = with_heartbeat_and_cancel(
        ctx.trial_context.progress,
        &frozen.run_dir,
        cancel,
        ctx.heartbeat_gap,
        poll_gap,
        ctx.trial_context.executor.begin_pooled_wave(wave_spec),
    );
    let server_id = match ctx.options.trial_timeout_secs {
        Some(secs) => {
            let timeout = Duration::from_secs(secs);
            match nuclei::time::timeout(timeout, begin_future).await {
                Ok(Some(Ok(server_id))) => server_id,
                Ok(Some(Err(error))) => {
                    ctx.pass_state.record_error(error, cancel);
                    return;
                }
                Ok(None) => return,
                Err(_) => {
                    tracing::warn!(
                        run_id,
                        wave_id = %wave_spec.wave_id,
                        timeout_secs = secs,
                        "pooled wave exceeded bootstrap timeout; recording wave slots as timeout not_evidence and continuing"
                    );
                    drop(wave_guard);
                    for planned_slot in wave_slots {
                        if ctx.pass_state.halted(&frozen.run_dir, cancel) {
                            break;
                        }
                        match crate::runner::trial::record_bootstrap_timeout(
                            ctx.trial_context,
                            planned_slot,
                            timeout,
                        )
                        .await
                        {
                            Ok(Slot::Completed {
                                attempt, retryable, ..
                            }) => {
                                let mut guard = ctx.pass_state.lock();
                                guard.outcome.completed += 1;
                                if retryable {
                                    guard.outcome.not_evidence += 1;
                                    guard.retried.push(attempt);
                                }
                            }
                            Ok(_) => {}
                            Err(error) => {
                                ctx.pass_state.record_error(error, cancel);
                                break;
                            }
                        }
                    }
                    return;
                }
            }
        }
        None => match begin_future.await {
            Some(Ok(server_id)) => server_id,
            Some(Err(error)) => {
                ctx.pass_state.record_error(error, cancel);
                return;
            }
            None => return,
        },
    };

    tracing::info!(
        run_id,
        wave_id = %wave_spec.wave_id,
        server_id = %server_id,
        co_tenants = wave_spec.co_tenants.len(),
        "eval pooled wave started on shared server generation"
    );
    let evidence_in_wave = AtomicBool::new(false);
    let pooled_context = TrialContext {
        budget_priority: BudgetPriority::Pooled,
        ..*ctx.trial_context
    };
    run_planned_group(
        &pooled_context,
        wave_slots,
        wave_spec.effective_concurrency(),
        ctx.options,
        ctx.heartbeat_gap,
        ctx.pass_state,
        Some(&evidence_in_wave),
    )
    .await;

    let run_oracle =
        evidence_in_wave.load(Ordering::Acquire) || ctx.pass_state.can_run_oracle(cancel);
    let finish_result = match nuclei::time::timeout(
        Duration::from_secs(120),
        with_heartbeat(
            ctx.trial_context.progress,
            ctx.heartbeat_gap,
            poll_gap,
            ctx.trial_context
                .executor
                .finish_pooled_wave(&wave_spec.wave_id, run_oracle),
        ),
    )
    .await
    {
        Ok(result) => {
            wave_guard.disarm();
            result
        }
        Err(_) => {
            drop(wave_guard);
            Err(anyhow::anyhow!(
                "pooled wave {} exceeded finalization timeout of 120s",
                wave_spec.wave_id
            ))
        }
    };
    match finish_result {
        Ok(report) => {
            tracing::info!(
                run_id,
                wave_id = %wave_spec.wave_id,
                server_id = %server_id,
                probes_run = report.probes_run,
                "eval pooled wave finished cleanly"
            );
        }
        Err(error) => {
            ctx.pass_state.halt();
            cancel.cancel();
            let invalidation_reason = format!(
                "pooled wave {} failed finalization/isolation: {error:#}",
                wave_spec.wave_id
            );
            if let Err(inv_err) = ctx
                .trial_context
                .recorder
                .invalidate_run(
                    owner,
                    run_id,
                    &frozen.record.evaluator_did,
                    &invalidation_reason,
                )
                .await
            {
                tracing::error!(
                    run_id,
                    wave_id = %wave_spec.wave_id,
                    error = %format!("{inv_err:#}"),
                    "failed to invalidate run after pooled wave finalization failure"
                );
            } else {
                ctx.trial_context
                    .views
                    .refresh(frozen, ctx.trial_context.recorder)
                    .await;
            }
            ctx.pass_state.record_error(error, cancel);
        }
    }
}

struct PartitionedPass {
    pooled_waves: Vec<(PooledWaveSpec, Vec<PlannedTrial>)>,
    dedicated_slots: Vec<PlannedTrial>,
}

struct ActiveWaveGuard<'a> {
    executor: &'a dyn TrialExecutor,
    wave_id: String,
    disarmed: bool,
}

impl<'a> ActiveWaveGuard<'a> {
    fn new(executor: &'a dyn TrialExecutor, wave_id: String) -> Self {
        Self {
            executor,
            wave_id,
            disarmed: false,
        }
    }

    fn disarm(&mut self) {
        self.disarmed = true;
    }
}

impl Drop for ActiveWaveGuard<'_> {
    fn drop(&mut self) {
        if !self.disarmed {
            self.executor.abort_pooled_wave(&self.wave_id);
        }
    }
}

async fn with_heartbeat<F, T>(
    progress: &ProgressWriter,
    heartbeat_gap: Duration,
    poll_gap: Duration,
    future: F,
) -> T
where
    F: std::future::Future<Output = T>,
{
    let mut future = std::pin::pin!(future);
    let mut ticker = nuclei::time::interval(poll_gap);
    ticker.set_missed_tick_behavior(nuclei::time::MissedTickBehavior::Delay);
    loop {
        nuclei::select! {
            biased;
            output = &mut future => return output,
            _ = ticker.tick() => {
                progress.heartbeat(heartbeat_gap);
            }
        }
    }
}

async fn with_heartbeat_and_cancel<F, T>(
    progress: &ProgressWriter,
    run_dir: &Path,
    cancel: &CancellationToken,
    heartbeat_gap: Duration,
    poll_gap: Duration,
    future: F,
) -> Option<T>
where
    F: std::future::Future<Output = T>,
{
    let mut future = std::pin::pin!(future);
    let mut ticker = nuclei::time::interval(poll_gap);
    ticker.set_missed_tick_behavior(nuclei::time::MissedTickBehavior::Delay);
    loop {
        nuclei::select! {
            biased;
            output = &mut future => return Some(output),
            () = cancel.cancelled() => return None,
            _ = ticker.tick() => {
                progress.heartbeat(heartbeat_gap);
                if cancel_requested(run_dir, cancel) {
                    return None;
                }
            }
        }
    }
}

fn partition_for_scope(
    frozen: &FrozenRun,
    planned: &[PlannedTrial],
    scope: ScopeSelection,
    supports_pooled: bool,
    wants_script_key: bool,
    wave_budget: WaveDensityBudget,
    trial_concurrency: usize,
) -> Result<PartitionedPass> {
    if scope == ScopeSelection::Pooled && !supports_pooled {
        return Err(ClusterError::PooledProvisionerUnavailable.into());
    }
    if scope == ScopeSelection::Dedicated || !supports_pooled {
        return Ok(PartitionedPass {
            pooled_waves: Vec::new(),
            dedicated_slots: planned.to_vec(),
        });
    }

    let mut cell_contexts: std::collections::BTreeMap<&str, EligibilityContext> =
        std::collections::BTreeMap::new();
    for cell in &frozen.cells {
        cell_contexts.insert(
            cell.spec.cell_id.as_str(),
            EligibilityContext::from_pack_dir(&cell.pack_dir, cell.tools_unrestricted_bash),
        );
    }

    let mut pooled_attempts = Vec::new();
    let mut pooled_by_id: std::collections::BTreeMap<String, (PlannedTrial, PooledWorkload)> =
        std::collections::BTreeMap::new();
    let mut dedicated_slots = Vec::new();

    for slot in planned {
        let case = frozen
            .definition
            .cases
            .iter()
            .find(|case| case.case_id == slot.case_id)
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "run {} froze no case {:?}",
                    frozen.record.run_id,
                    slot.case_id
                )
            })?;
        let cell = frozen
            .cells
            .iter()
            .find(|cell| cell.spec.cell_id == slot.cell_id)
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "run {} froze no cell {:?}",
                    frozen.record.run_id,
                    slot.cell_id
                )
            })?;
        let ctx = cell_contexts
            .get(slot.cell_id.as_str())
            .cloned()
            .unwrap_or_default();
        let decision = classify_case(&frozen.definition, case, &ctx);
        match resolve_scope(scope, &case.case_id, &decision)? {
            ResolvedScope::Pooled {
                workload,
                conflicts,
            } => {
                pooled_attempts.push(WaveAttempt {
                    attempt_id: slot.trial_id.clone(),
                    case_id: slot.case_id.clone(),
                    conflicts,
                    core_packs: frozen.definition.subject.core_packs.clone(),
                    enabled_core_packs: frozen.definition.subject.enabled_core_packs.clone(),
                    compatibility_key: canonical_backend_compatibility_key(&cell.inference.backend),
                    agent_weight: estimate_case_agent_weight(
                        &frozen.definition,
                        case,
                        ctx.subject_agent_count,
                        &frozen.captures,
                    ),
                });
                pooled_by_id.insert(slot.trial_id.clone(), (slot.clone(), workload));
            }
            ResolvedScope::Dedicated { reasons } => {
                tracing::debug!(
                    run_id = %frozen.record.run_id,
                    case_id = %slot.case_id,
                    trial_id = %slot.trial_id,
                    reasons = ?reasons,
                    "eval trial routed to dedicated placement"
                );
                dedicated_slots.push(slot.clone());
            }
        }
    }

    let wave_plan = allocate_waves_with_budget(&pooled_attempts, wave_budget);
    let mut pooled_waves = Vec::with_capacity(wave_plan.waves.len());
    for wave in wave_plan.waves {
        let mut wave_slots = Vec::with_capacity(wave.attempt_ids.len());
        let mut workloads = std::collections::BTreeMap::new();
        let mut trials = Vec::with_capacity(wave.attempt_ids.len());
        for attempt_id in &wave.attempt_ids {
            if let Some((slot, workload)) = pooled_by_id.remove(attempt_id) {
                let case = frozen
                    .definition
                    .cases
                    .iter()
                    .find(|case| case.case_id == slot.case_id)
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "run {} froze no case {:?}",
                            frozen.record.run_id,
                            slot.case_id
                        )
                    })?;
                let cell = frozen
                    .cells
                    .iter()
                    .find(|cell| cell.spec.cell_id == slot.cell_id)
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "run {} froze no cell {:?}",
                            frozen.record.run_id,
                            slot.cell_id
                        )
                    })?;
                trials.push(crate::runner::spec::trial_spec(
                    frozen,
                    &slot,
                    case,
                    cell,
                    wants_script_key,
                )?);
                workloads.insert(attempt_id.clone(), workload);
                wave_slots.push(slot);
            }
        }
        pooled_waves.push((
            PooledWaveSpec {
                wave_id: format!("{}-{}", frozen.record.run_id, wave.wave_id),
                co_tenants: wave.attempt_ids,
                workloads,
                trials,
                core_packs: wave.core_packs,
                enabled_core_packs: wave.enabled_core_packs,
                trial_concurrency,
            },
            wave_slots,
        ));
    }

    Ok(PartitionedPass {
        pooled_waves,
        dedicated_slots,
    })
}

async fn run_planned_group(
    trial_context: &TrialContext<'_>,
    slots: &[PlannedTrial],
    concurrency: usize,
    options: &RunOptions,
    heartbeat_gap: Duration,
    state: &PassState,
    evidence_in_wave: Option<&AtomicBool>,
) {
    let run_id = trial_context.frozen.record.run_id.as_str();
    let breaker_threshold = trial_context.frozen.breaker_threshold;
    let mut running = futures::stream::iter(slots.iter().map(|slot| {
        execute_trial(
            trial_context,
            slot,
            &state.stop,
            &state.admission_stopped,
            None,
            move |decided: DecidedOutcome| {
                if !decided.retryable {
                    if let Some(flag) = evidence_in_wave {
                        flag.store(true, Ordering::Release);
                    }
                }
                let mut guard = state.lock();
                guard.consecutive = breaker_step(
                    guard.consecutive,
                    decided.retryable,
                    decided.provider_answers,
                    decided.timed_out,
                );
                if decided.retryable
                    && !decided.timed_out
                    && decided.provider_answers
                    && guard.consecutive >= breaker_threshold
                {
                    guard.outcome.breaker_tripped = true;
                    let tripped = guard.consecutive;
                    guard.tripped.get_or_insert(tripped);
                    drop(guard);
                    state.halt();
                }
            },
        )
    }))
    .buffer_unordered(concurrency);

    let mut observed_cancel = false;
    let mut watch = nuclei::time::interval(marker_poll(options));
    watch.set_missed_tick_behavior(nuclei::time::MissedTickBehavior::Delay);
    loop {
        let next = if observed_cancel {
            nuclei::select! {
                _ = watch.tick() => {
                    trial_context.progress.heartbeat(heartbeat_gap);
                    continue;
                }
                next = running.next() => next,
            }
        } else {
            nuclei::select! {
                biased;
                _ = trial_context.cancel.cancelled() => {
                    observed_cancel = true;
                    state.halt();
                    continue;
                }
                _ = watch.tick() => {
                    trial_context.progress.heartbeat(heartbeat_gap);
                    cancel_requested(&trial_context.frozen.run_dir, trial_context.cancel);
                    continue;
                }
                next = running.next() => next,
            }
        };
        let slot = match next {
            None => break,
            Some(Ok(slot)) => slot,
            Some(Err(error)) => {
                tracing::error!(
                    run_id,
                    error = %format!("{error:#}"),
                    "eval trial failed; draining in-flight trials"
                );
                state.record_error(error, trial_context.cancel);
                continue;
            }
        };
        match slot {
            Slot::Skipped => {}
            Slot::Abandoned => {
                state.lock().outcome.abandoned += 1;
            }
            Slot::ProviderDown => {
                state.lock().unanswered = true;
                state.halt();
            }
            Slot::Completed {
                attempt, retryable, ..
            } => {
                let mut guard = state.lock();
                guard.outcome.completed += 1;
                if retryable {
                    guard.retried.push(attempt);
                }
            }
        }
    }
}

fn settled(run_id: &str, existing: &[TrialRecord]) -> u32 {
    let bounded = abandonment_bounded_slots(existing);
    if bounded > 0 {
        tracing::warn!(
            run_id,
            slots = bounded,
            max_abandoned_attempts = MAX_ABANDONED_ATTEMPTS,
            "eval run stopped planning slots whose attempts were abandoned too often; they stay unanswered"
        );
    }
    not_evidence_slots(existing)
}

fn backoff_for(options: &RunOptions, attempt: u32) -> Duration {
    let factor = 1u32
        .checked_shl(attempt.saturating_sub(1))
        .unwrap_or(u32::MAX);
    options
        .poll_backoff_base
        .saturating_mul(factor)
        .min(options.poll_backoff_cap)
}

#[cfg(test)]
mod tests;
