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
    allocate_waves, allocate_waves_with_cap, canonical_backend_compatibility_key, classify_case,
    extract_conflict_surface, extract_conflict_surface_from_spec, prepare_home_for_server,
    read_stage_bindings, resolve_scope, trial_ceiling_for_nodes, AfterWaveIsolationOracle,
    ChildBashMode, ChildProcessConfig, ChildProcessNodeControl, ClusterError, ConflictKey,
    ConflictSurface, CrossTenantLeak, DedicatedReason, EligibilityContext, EligibilityDecision,
    EvalCluster, InProcessNodeControl, InProcessNodeSpec, LeasedTenant, NodeControl, NodeHandle,
    NodeTarget, NodeTopology, Placement, PooledProvenance, PooledServerGeneration,
    PooledTenantProvisioner, PooledWaveSpec, PooledWorkload, ResolvedScope, Scope, ScopeSelection,
    SharedWaveServer, StageBindingEntry, StageBindingRecord, StageBindingStore, TenantHandle, Wave,
    WaveAttempt, WaveBootstrapContext, WaveIsolationOracle, WaveOracleReport, WavePlan,
    STAGE_BINDINGS_FILE,
};
pub use executor::{
    Capture, CaptureResult, FileRef, FixtureDocument, FixtureFile, InferenceBinding, Isolation,
    StageEvidence, StageSpec, TrialEvidence, TrialExecutor, TrialFixtures, TrialLocator, TrialSpec,
};
pub use freeze::snapshot::{read_frozen_definition, DEFINITION_FILE};
pub use freeze::{
    freeze, freeze_refused, CellRequest, CellSource, FreezeRefused, FrozenCell, FrozenRun,
    RunRequest,
};
pub use goal::{case_goal, GoalEntry, SCHEMAS_GOAL};
pub use grade::{grade, trial_score, VerdictRow};
pub use liveness::{
    request_cancel, run_dir, run_finished, running_elsewhere, slots_owed, CANCEL_MARKER,
    STALE_WINDOW,
};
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
use crate::runner::freeze::{freeze_with_archives, thaw_with_archives};
use crate::runner::liveness::{cancel_requested, clear_cancel, marker_poll, refuse_if_held};
use crate::runner::outage::{breaker_step, ProviderGate};
use crate::runner::progress::ProgressWriter;
use crate::runner::trial::{execute_trial, Slot, TrialContext, ViewWriter};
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

#[derive(Clone, Debug)]
pub struct TrialBudget(Arc<nuclei::sync::Semaphore>);

impl TrialBudget {
    pub fn new(limit: usize) -> Result<Self> {
        anyhow::ensure!(
            limit > 0 && limit <= nuclei::sync::Semaphore::MAX_PERMITS,
            "trial concurrency must be between 1 and {}",
            nuclei::sync::Semaphore::MAX_PERMITS
        );
        Ok(Self(Arc::new(nuclei::sync::Semaphore::new(limit))))
    }
}

impl PartialEq for TrialBudget {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for TrialBudget {}

/// Default per-wave tenant cap for cross-suite batch packing so waves pack
/// densely (16 co-tenants per shared server -> ~8 servers for C=128) while
/// staying within the 16-sibling complete pairwise write-probe coverage of
/// `AfterWaveIsolationOracle`.
pub const DEFAULT_POOLED_WAVE_CAP: usize = 16;

/// Hard cap on the number of tenants pre-provisioned in a single pooled server
/// generation so large conflict-free runs stay bounded in startup time and RSS.
pub const MAX_POOLED_WAVE_TENANTS: usize = 128;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunOptions {
    pub trial_budget: Option<TrialBudget>,
    /// Optional shared budget governing concurrently active pooled server
    /// generations across a multi-run batch (kept separate from `trial_budget`
    /// so acquiring a wave permit before trial permits can never deadlock).
    pub wave_budget: Option<TrialBudget>,
    pub scope: ScopeSelection,
    pub poll_backoff_base: Duration,
    pub poll_backoff_cap: Duration,
    /// How long a run starts no trial while the provider does not answer
    /// before it stops.
    pub provider_wait_limit: Duration,
    pub provider_probe_gap: Duration,
    /// Optional per-trial wall-clock timeout in seconds (`--trial-timeout`).
    /// Absent, a trial runs until its stages finish or the run is cancelled.
    pub trial_timeout_secs: Option<u64>,
}

impl Default for RunOptions {
    fn default() -> Self {
        Self {
            trial_budget: None,
            wave_budget: None,
            scope: ScopeSelection::Auto,
            poll_backoff_base: Duration::from_secs(5),
            poll_backoff_cap: Duration::from_secs(60),
            provider_wait_limit: Duration::from_secs(15 * 60),
            provider_probe_gap: Duration::from_secs(10),
            trial_timeout_secs: None,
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
    let frozen = freeze_with_archives(
        access,
        request,
        executor.isolation(),
        executor.core_pack_archives(),
    )
    .await?;
    clear_cancel(&frozen.run_dir)?;
    let recorder = DocumentRecorder::new(access);
    execute_frozen(&frozen, &recorder, executor, registry, cancel, options).await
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
    let frozen = thaw_with_archives(
        access,
        location.owner,
        location.run_id,
        location.runs_dir,
        executor.isolation(),
        executor.core_pack_archives(),
    )
    .await?;
    clear_cancel(&frozen.run_dir)?;
    let recorder = DocumentRecorder::new(access);
    execute_frozen(&frozen, &recorder, executor, registry, cancel, options).await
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

        let mut retried: Vec<u32> = Vec::new();
        let mut tripped: Option<u32> = None;
        let mut unanswered = false;
        let mut failed: Option<anyhow::Error> = None;
        let wave_cap = concurrency
            .max(1)
            .saturating_mul(4)
            .clamp(1, MAX_POOLED_WAVE_TENANTS);
        let partitioned = partition_for_scope(
            frozen,
            &planned,
            options.scope,
            executor.supports_pooled(),
            executor.wants_script_key(),
            wave_cap,
            concurrency,
        )?;
        {
            let trial_context = TrialContext {
                frozen,
                recorder,
                executor,
                registry,
                cancel: &cancel,
                trial_budget: options.trial_budget.as_ref(),
                trial_timeout: options.trial_timeout_secs.map(Duration::from_secs),
                provider: &provider,
                progress: &progress,
                views: &views,
            };
            let mut pass_state = PassState {
                outcome: &mut outcome,
                consecutive: &mut consecutive,
                retried: &mut retried,
                tripped: &mut tripped,
                unanswered: &mut unanswered,
                failed: &mut failed,
            };

            for (wave_spec, wave_slots) in &partitioned.pooled_waves {
                if pass_state.halted(&frozen.run_dir, &cancel) {
                    break;
                }
                let _wave_permit =
                    match &options.wave_budget {
                        Some(budget) => match with_heartbeat_and_cancel(
                            &progress,
                            &frozen.run_dir,
                            &cancel,
                            heartbeat_gap,
                            marker_poll(options),
                            budget.0.acquire(),
                        )
                        .await
                        {
                            Some(permit) => Some(permit.map_err(|_| {
                                anyhow::anyhow!("pooled wave budget semaphore closed")
                            })?),
                            None => break,
                        },
                        None => None,
                    };
                let mut wave_guard = ActiveWaveGuard::new(executor, wave_spec.wave_id.clone());
                let begin_future = with_heartbeat_and_cancel(
                    &progress,
                    &frozen.run_dir,
                    &cancel,
                    heartbeat_gap,
                    marker_poll(options),
                    executor.begin_pooled_wave(wave_spec),
                );
                let server_id = match options.trial_timeout_secs {
                    Some(secs) => {
                        let timeout = Duration::from_secs(secs);
                        match nuclei::time::timeout(timeout, begin_future).await {
                            Ok(Some(Ok(server_id))) => server_id,
                            Ok(Some(Err(error))) => return Err(error),
                            Ok(None) => break,
                            Err(_) => {
                                tracing::warn!(
                                    run_id,
                                    wave_id = %wave_spec.wave_id,
                                    timeout_secs = secs,
                                    "pooled wave exceeded bootstrap timeout; recording wave slots as timeout not_evidence and continuing"
                                );
                                drop(wave_guard);
                                for planned_slot in wave_slots {
                                    if pass_state.halted(&frozen.run_dir, &cancel) {
                                        break;
                                    }
                                    match crate::runner::trial::record_bootstrap_timeout(
                                        &trial_context,
                                        planned_slot,
                                        timeout,
                                    )
                                    .await
                                    {
                                        Ok(Slot::Completed {
                                            attempt, retryable, ..
                                        }) => {
                                            pass_state.outcome.completed += 1;
                                            if retryable {
                                                pass_state.outcome.not_evidence += 1;
                                                pass_state.retried.push(attempt);
                                            }
                                        }
                                        Ok(_) => {}
                                        Err(error) => {
                                            *pass_state.failed = Some(error);
                                            break;
                                        }
                                    }
                                }
                                continue;
                            }
                        }
                    }
                    None => match begin_future.await {
                        Some(Ok(server_id)) => server_id,
                        Some(Err(error)) => return Err(error),
                        None => break,
                    },
                };
                tracing::info!(
                    run_id,
                    wave_id = %wave_spec.wave_id,
                    server_id = %server_id,
                    co_tenants = wave_spec.co_tenants.len(),
                    "eval pooled wave started on shared server generation"
                );
                run_planned_group(
                    &trial_context,
                    wave_slots,
                    concurrency,
                    options,
                    heartbeat_gap,
                    &mut pass_state,
                )
                .await;
                let run_oracle = pass_state.failed.is_none()
                    && pass_state.tripped.is_none()
                    && !*pass_state.unanswered
                    && !cancel.is_cancelled();
                let finish_result = match nuclei::time::timeout(
                    Duration::from_secs(120),
                    with_heartbeat(
                        &progress,
                        heartbeat_gap,
                        marker_poll(options),
                        executor.finish_pooled_wave(&wave_spec.wave_id, run_oracle),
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
                        let invalidation_reason = format!(
                            "pooled wave {} failed finalization/isolation: {error:#}",
                            wave_spec.wave_id
                        );
                        if let Err(inv_err) = recorder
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
                            views.refresh(frozen, recorder).await;
                        }
                        pass_state.failed.get_or_insert(error);
                        break;
                    }
                }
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
                    &mut pass_state,
                )
                .await;
            }
        }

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

struct PassState<'a> {
    outcome: &'a mut RunOutcome,
    consecutive: &'a mut u32,
    retried: &'a mut Vec<u32>,
    tripped: &'a mut Option<u32>,
    unanswered: &'a mut bool,
    failed: &'a mut Option<anyhow::Error>,
}

impl PassState<'_> {
    fn halted(&self, run_dir: &Path, cancel: &CancellationToken) -> bool {
        self.failed.is_some()
            || self.tripped.is_some()
            || *self.unanswered
            || cancel_requested(run_dir, cancel)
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
    max_wave_size: usize,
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

    let wave_plan = allocate_waves_with_cap(&pooled_attempts, Some(max_wave_size.max(1)));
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
    state: &mut PassState<'_>,
) {
    let run_id = trial_context.frozen.record.run_id.as_str();
    let stop = AtomicBool::new(false);
    let admission_stopped = CancellationToken::new();
    let mut running = futures::stream::iter(
        slots
            .iter()
            .map(|slot| execute_trial(trial_context, slot, &stop, &admission_stopped)),
    )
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
                    stop.store(true, Ordering::Relaxed);
                    admission_stopped.cancel();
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
                state.failed.get_or_insert(error);
                stop.store(true, Ordering::Relaxed);
                admission_stopped.cancel();
                trial_context.cancel.cancel();
                continue;
            }
        };
        match slot {
            Slot::Skipped => {}
            Slot::Abandoned => state.outcome.abandoned += 1,
            Slot::ProviderDown => {
                *state.unanswered = true;
                stop.store(true, Ordering::Relaxed);
                admission_stopped.cancel();
            }
            Slot::Completed {
                attempt,
                retryable,
                provider_answers,
                timed_out,
            } => {
                state.outcome.completed += 1;
                *state.consecutive =
                    breaker_step(*state.consecutive, retryable, provider_answers, timed_out);
                if !retryable {
                    continue;
                }
                state.retried.push(attempt);
                if !timed_out
                    && provider_answers
                    && *state.consecutive >= trial_context.frozen.breaker_threshold
                {
                    state.outcome.breaker_tripped = true;
                    state.tripped.get_or_insert(*state.consecutive);
                    stop.store(true, Ordering::Relaxed);
                    admission_stopped.cancel();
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
