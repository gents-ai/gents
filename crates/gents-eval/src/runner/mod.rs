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

pub use cluster::{
    prepare_home_for_server, read_stage_bindings, trial_ceiling_for_nodes, ChildBashMode,
    ChildProcessConfig, ChildProcessNodeControl, ClusterError, EvalCluster, InProcessNodeControl,
    InProcessNodeSpec, NodeControl, NodeHandle, NodeTarget, NodeTopology, Placement, Scope,
    StageBindingEntry, StageBindingRecord, StageBindingStore, TenantHandle, STAGE_BINDINGS_FILE,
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
use crate::runner::freeze::thaw;
use crate::runner::liveness::{cancel_requested, clear_cancel, marker_poll, refuse_if_held};
use crate::runner::outage::{breaker_count, ProviderGate};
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunOptions {
    pub trial_budget: Option<TrialBudget>,
    pub poll_backoff_base: Duration,
    pub poll_backoff_cap: Duration,
    /// How long a run starts no trial while the provider does not answer
    /// before it stops.
    pub provider_wait_limit: Duration,
    pub provider_probe_gap: Duration,
}

impl Default for RunOptions {
    fn default() -> Self {
        Self {
            trial_budget: None,
            poll_backoff_base: Duration::from_secs(5),
            poll_backoff_cap: Duration::from_secs(60),
            provider_wait_limit: Duration::from_secs(15 * 60),
            provider_probe_gap: Duration::from_secs(10),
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
    let frozen = prepare_run(access, request, executor.isolation()).await?;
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
    let frozen = thaw(
        access,
        location.owner,
        location.run_id,
        location.runs_dir,
        executor.isolation(),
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

        let stop = AtomicBool::new(false);
        let admission_stopped = CancellationToken::new();
        let mut retried: Vec<u32> = Vec::new();
        let mut tripped: Option<u32> = None;
        let mut unanswered = false;
        let mut failed: Option<anyhow::Error> = None;
        {
            let trial_context = TrialContext {
                frozen,
                recorder,
                executor,
                registry,
                cancel: &cancel,
                trial_budget: options.trial_budget.as_ref(),
                provider: &provider,
                progress: &progress,
                views: &views,
            };
            let mut running = futures::stream::iter(
                planned
                    .iter()
                    .map(|slot| execute_trial(&trial_context, slot, &stop, &admission_stopped)),
            )
            .buffer_unordered(concurrency);

            let mut observed_cancel = false;
            let mut watch = nuclei::time::interval(marker_poll(options));
            watch.set_missed_tick_behavior(nuclei::time::MissedTickBehavior::Delay);
            loop {
                let next = if observed_cancel {
                    nuclei::select! {
                        _ = watch.tick() => {
                            progress.heartbeat(heartbeat_gap);
                            continue;
                        }
                        next = running.next() => next,
                    }
                } else {
                    nuclei::select! {
                        biased;
                        _ = cancel.cancelled() => {
                            observed_cancel = true;
                            stop.store(true, Ordering::Relaxed);
                            admission_stopped.cancel();
                            continue;
                        }
                        _ = watch.tick() => {
                            progress.heartbeat(heartbeat_gap);
                            cancel_requested(&frozen.run_dir, &cancel);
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
                        failed.get_or_insert(error);
                        stop.store(true, Ordering::Relaxed);
                        admission_stopped.cancel();
                        cancel.cancel();
                        continue;
                    }
                };
                match slot {
                    Slot::Skipped => {}
                    Slot::Abandoned => outcome.abandoned += 1,
                    Slot::ProviderDown => {
                        unanswered = true;
                        stop.store(true, Ordering::Relaxed);
                        admission_stopped.cancel();
                    }
                    Slot::Completed {
                        attempt,
                        retryable,
                        provider_answers,
                    } => {
                        outcome.completed += 1;
                        consecutive = breaker_count(consecutive, retryable, provider_answers);
                        if !retryable {
                            continue;
                        }
                        retried.push(attempt);
                        if provider_answers && consecutive >= frozen.breaker_threshold {
                            outcome.breaker_tripped = true;
                            tripped.get_or_insert(consecutive);
                            stop.store(true, Ordering::Relaxed);
                            admission_stopped.cancel();
                        }
                    }
                }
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
