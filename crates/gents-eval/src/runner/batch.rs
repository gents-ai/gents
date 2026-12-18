use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use futures::StreamExt;
use nuclei::sync::{CancellationToken, Semaphore};

use crate::checks::CheckRegistry;
use crate::runner::cluster::{
    allocate_waves_with_budget, canonical_backend_compatibility_key, classify_case,
    estimate_case_agent_weight, resolve_scope, tenant_provision_failure, trial_ceiling_for_nodes,
    ClusterError, EligibilityContext, PooledWaveSpec, PooledWorkload, ResolvedScope,
    ScopeSelection, WaveAttempt, WaveDensityBudget,
};
use crate::runner::freeze::{check_batch_node_oauth_isolation, freeze_with_archives, FreezeEnv};
use crate::runner::liveness::{
    cancel_requested, clear_cancel, marker_poll, refuse_if_held, run_dir, slots_owed,
};
use crate::runner::outage::{breaker_step, ProviderGate};
use crate::runner::progress::{HolderGuard, ProgressWriter};
use crate::runner::trial::{
    execute_trial, record_bootstrap_timeout, Slot, TrialContext, ViewWriter,
};
use crate::runner::{
    backoff_for, plan, pooled_wave_density_budget, settled,
    warn_if_wave_exceeds_pairwise_write_probes, ActiveWaveGuard, DocumentRecorder, FrozenRun,
    Isolation, PlannedTrial, ProviderDown, ProviderDownCause, Recorder, RunOptions, RunOutcome,
    RunRequest, TrialBudget, TrialExecutor, TrialSpec, WaveSlotBudget, EMBEDDED_TRIAL_CEILING,
};
use gents_store::config_client::ConfigAccess;

/// Execution result of one run inside a cross-suite batch.
pub struct BatchRunResult {
    pub run_id: String,
    pub outcome: Result<RunOutcome>,
}

/// Freezes all `requests` up front and executes them together with cross-suite
/// pooled wave packing while preserving full per-run isolation (reports,
/// progress, retries, provider gates, cancellation, and errors).
pub async fn run_batch(
    access: &ConfigAccess,
    requests: &[RunRequest],
    executor: &dyn TrialExecutor,
    registry: &CheckRegistry,
    cancel: CancellationToken,
    concurrency: usize,
    options: &RunOptions,
) -> Result<Vec<BatchRunResult>> {
    if requests.is_empty() {
        return Ok(Vec::new());
    }
    let mut seen_ids = BTreeSet::new();
    for request in requests {
        anyhow::ensure!(
            seen_ids.insert(request.run_id.as_str()),
            "duplicate batch run ID {:?}",
            request.run_id
        );
    }

    let containerized = executor.uses_containerized_children();
    let env = FreezeEnv {
        isolation: executor.isolation(),
        archives: executor.core_pack_archives(),
        allow_node_oauth: options.allow_node_oauth,
        containerized,
    };
    let mut frozen_runs = Vec::with_capacity(requests.len());
    for request in requests {
        refuse_if_held(&run_dir(&request.runs_dir, &request.run_id)?)?;
        let frozen = freeze_with_archives(access, request, env).await?;
        frozen_runs.push(frozen);
    }
    check_batch_node_oauth_isolation(&frozen_runs, options.allow_node_oauth, containerized)?;
    let mut allowances_by_owner: BTreeMap<
        String,
        Vec<gents_inference::auth::credential::BrokerAllowance>,
    > = BTreeMap::new();
    for frozen in &frozen_runs {
        if frozen.uses_node_oauth() {
            let entry = allowances_by_owner
                .entry(frozen.record.owner.clone())
                .or_default();
            for allowance in frozen.broker_allowances() {
                if !entry.contains(&allowance) {
                    entry.push(allowance);
                }
            }
        }
    }
    let mut brokers = Vec::new();
    let mut broker_paths: BTreeMap<String, std::path::PathBuf> = BTreeMap::new();
    for (owner, allowances) in allowances_by_owner {
        let broker = crate::runner::oauth_broker::OAuthBrokerServer::start(
            access.clone(),
            owner.clone(),
            allowances,
        )
        .await?;
        broker_paths.insert(owner, broker.config_path().to_path_buf());
        brokers.push(broker);
    }
    for frozen in &mut frozen_runs {
        if frozen.uses_node_oauth() {
            frozen.oauth_broker_file = broker_paths.get(&frozen.record.owner).cloned();
        }
    }
    let _brokers = brokers;
    for frozen in &frozen_runs {
        clear_cancel(&frozen.run_dir)?;
    }
    let recorder = DocumentRecorder::new(access);
    execute_frozen_batch(
        &frozen_runs,
        &recorder,
        executor,
        registry,
        cancel,
        concurrency,
        options,
    )
    .await
}

struct RunRoundState {
    outcome: RunOutcome,
    consecutive: u32,
    retried: Vec<u32>,
    tripped: Option<u32>,
    unanswered: bool,
    failed: Option<anyhow::Error>,
}

struct BatchRunState<'a> {
    frozen: &'a FrozenRun,
    cancel: CancellationToken,
    run_budget: Arc<Semaphore>,
    provider: ProviderGate,
    progress: Arc<ProgressWriter>,
    held: Option<HolderGuard>,
    views: ViewWriter,
    cell_contexts: BTreeMap<String, EligibilityContext>,
    round: Mutex<RunRoundState>,
    stop: AtomicBool,
    admission_stopped: Mutex<CancellationToken>,
    terminal: Option<Result<RunOutcome>>,
}

impl<'a> BatchRunState<'a> {
    async fn new(
        frozen: &'a FrozenRun,
        batch_cancel: &CancellationToken,
        effective_concurrency: usize,
        executor: &dyn TrialExecutor,
        recorder: &dyn Recorder,
        options: &RunOptions,
    ) -> Self {
        let run_id = frozen.record.run_id.clone();
        let requested_run = frozen.record.origin.concurrency.max(1) as usize;
        let run_concurrency = trial_ceiling_for_nodes(
            requested_run,
            executor.isolation(),
            executor.nodes_per_trial(),
        )
        .min(effective_concurrency)
        .max(1);
        let progress = ProgressWriter::new(&frozen.run_dir);
        let held = Some(progress.hold());
        let views = ViewWriter::default();
        views.refresh(frozen, recorder).await;
        let mut cell_contexts = BTreeMap::new();
        for cell in &frozen.cells {
            cell_contexts.insert(
                cell.spec.cell_id.clone(),
                EligibilityContext::from_pack_dir(&cell.pack_dir, cell.tools_unrestricted_bash),
            );
        }
        Self {
            frozen,
            cancel: batch_cancel.child_token(),
            run_budget: Arc::new(Semaphore::new(run_concurrency)),
            provider: ProviderGate::new(options),
            progress,
            held,
            views,
            cell_contexts,
            round: Mutex::new(RunRoundState {
                outcome: RunOutcome {
                    run_id,
                    ..RunOutcome::default()
                },
                consecutive: 0,
                retried: Vec::new(),
                tripped: None,
                unanswered: false,
                failed: None,
            }),
            stop: AtomicBool::new(false),
            admission_stopped: Mutex::new(CancellationToken::new()),
            terminal: None,
        }
    }

    fn is_active(&self) -> bool {
        self.terminal.is_none()
    }

    fn round_guard(&self) -> std::sync::MutexGuard<'_, RunRoundState> {
        self.round
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn admission_token(&self) -> CancellationToken {
        self.admission_stopped
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn reset_round(&self) {
        self.stop.store(false, Ordering::Relaxed);
        *self
            .admission_stopped
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = CancellationToken::new();
        self.round_guard().retried.clear();
    }

    fn halt_admission(&self) {
        self.stop.store(true, Ordering::Relaxed);
        self.admission_token().cancel();
    }

    fn is_halted(&self) -> bool {
        let guard = self.round_guard();
        guard.failed.is_some()
            || guard.tripped.is_some()
            || guard.unanswered
            || cancel_requested(&self.frozen.run_dir, &self.cancel)
    }

    fn record_error(&self, error: anyhow::Error) {
        self.round_guard().failed.get_or_insert(error);
        self.halt_admission();
        self.cancel.cancel();
    }

    async fn finalize(&mut self, recorder: &dyn Recorder, result: Result<RunOutcome>) {
        self.views.refresh(self.frozen, recorder).await;
        self.held.take();
        if let Ok(outcome) = &result {
            tracing::info!(
                run_id = %self.frozen.record.run_id,
                completed = outcome.completed,
                abandoned = outcome.abandoned,
                not_evidence = outcome.not_evidence,
                cancelled = outcome.cancelled,
                "eval run pass finished"
            );
        }
        self.terminal = Some(result);
    }

    async fn finalize_cancelled(&mut self, recorder: &dyn Recorder) {
        let owner = self.frozen.record.owner.as_str();
        let run_id = self.frozen.record.run_id.as_str();
        let existing = match recorder.load_trials(owner, run_id).await {
            Ok(existing) => existing,
            Err(error) => {
                self.finalize(recorder, Err(error)).await;
                return;
            }
        };
        let outcome = {
            let mut guard = self.round_guard();
            if slots_owed(&self.frozen.record, &existing) == 0 {
                guard.outcome.not_evidence = settled(run_id, &existing);
            } else {
                guard.outcome.cancelled = true;
            }
            guard.outcome.clone()
        };
        self.finalize(recorder, Ok(outcome)).await;
    }
}

struct BatchWave {
    spec: PooledWaveSpec,
    slots: Vec<(usize, PlannedTrial)>,
    participating_runs: BTreeSet<usize>,
}

impl BatchWave {
    fn prune_runs(&mut self, should_drop: impl Fn(usize) -> bool) {
        self.slots.retain(|(run_idx, _)| !should_drop(*run_idx));
        let keep_ids: BTreeSet<&str> = self
            .slots
            .iter()
            .map(|(_, slot)| slot.trial_id.as_str())
            .collect();
        self.spec
            .co_tenants
            .retain(|id| keep_ids.contains(id.as_str()));
        self.spec
            .workloads
            .retain(|id, _| keep_ids.contains(id.as_str()));
        self.spec
            .trials
            .retain(|trial| keep_ids.contains(trial.trial_id.as_str()));
        self.participating_runs = self.slots.iter().map(|(run_idx, _)| *run_idx).collect();
    }
}

struct PooledSlotEntry {
    run_idx: usize,
    slot: PlannedTrial,
    spec: TrialSpec,
    workload: PooledWorkload,
}

struct RoundContext<'a> {
    runs: &'a [BatchRunState<'a>],
    recorder: &'a dyn Recorder,
    executor: &'a dyn TrialExecutor,
    registry: &'a CheckRegistry,
    batch_cancel: &'a CancellationToken,
    trial_budget: &'a TrialBudget,
    wave_slot_budget: &'a WaveSlotBudget,
    wave_budget: Option<&'a TrialBudget>,
    trial_timeout: Option<Duration>,
}

/// Executes a pre-frozen batch of runs together, packing pool-eligible trials
/// from all runs into shared conflict-free waves while isolating per-run
/// reports, progress, retries, provider gates, cancellation, and failures.
pub async fn execute_frozen_batch(
    runs: &[FrozenRun],
    recorder: &dyn Recorder,
    executor: &dyn TrialExecutor,
    registry: &CheckRegistry,
    cancel: CancellationToken,
    concurrency: usize,
    options: &RunOptions,
) -> Result<Vec<BatchRunResult>> {
    if runs.is_empty() {
        return Ok(Vec::new());
    }
    let mut seen_ids = BTreeSet::new();
    for frozen in runs {
        anyhow::ensure!(
            seen_ids.insert(frozen.record.run_id.as_str()),
            "duplicate batch run ID {:?}",
            frozen.record.run_id
        );
    }

    let batch_cancel = cancel.child_token();
    let requested = concurrency.max(1);
    let effective_concurrency =
        trial_ceiling_for_nodes(requested, executor.isolation(), executor.nodes_per_trial());
    if effective_concurrency < requested {
        tracing::warn!(
            requested,
            running = effective_concurrency,
            "eval batch holds embedded trials to the per-process ceiling"
        );
    }
    let trial_budget = match &options.trial_budget {
        Some(budget) => budget.clone(),
        None => TrialBudget::new(effective_concurrency)?,
    };
    let poll_gap = marker_poll(options);
    let heartbeat_gap = poll_gap.max(Duration::from_millis(250));
    let batch_id = uuid::Uuid::new_v4().simple().to_string()[..8].to_owned();
    warn_if_wave_exceeds_pairwise_write_probes(options.max_wave_size);
    let wave_density = pooled_wave_density_budget(options.max_wave_size);

    let mut states = Vec::with_capacity(runs.len());
    for frozen in runs {
        states.push(
            BatchRunState::new(
                frozen,
                &batch_cancel,
                effective_concurrency,
                executor,
                recorder,
                options,
            )
            .await,
        );
    }

    let mut round_index = 0u32;
    loop {
        let mut all_pooled_attempts: Vec<WaveAttempt> = Vec::new();
        let mut pooled_by_id: BTreeMap<String, PooledSlotEntry> = BTreeMap::new();
        let mut dedicated_slots: Vec<(usize, PlannedTrial)> = Vec::new();

        for (run_idx, state) in states.iter_mut().enumerate() {
            if !state.is_active() {
                continue;
            }
            state.progress.heartbeat(heartbeat_gap);
            if cancel_requested(&state.frozen.run_dir, &state.cancel) {
                state.finalize_cancelled(recorder).await;
                continue;
            }
            let owner = state.frozen.record.owner.as_str();
            let run_id = state.frozen.record.run_id.as_str();
            let existing = match recorder.load_trials(owner, run_id).await {
                Ok(existing) => existing,
                Err(error) => {
                    state.finalize(recorder, Err(error)).await;
                    continue;
                }
            };
            let origin = &state.frozen.record.origin;
            let planned = plan(origin, run_id, &existing, origin.max_infra_retries);
            if planned.is_empty() {
                let outcome = {
                    let mut guard = state.round_guard();
                    guard.outcome.not_evidence = settled(run_id, &existing);
                    guard.outcome.clone()
                };
                state.finalize(recorder, Ok(outcome)).await;
                continue;
            }
            state.reset_round();
            if let Err(error) = classify_run_slots(
                run_idx,
                state,
                &planned,
                options.scope,
                executor.supports_pooled(),
                executor.wants_script_key(),
                &mut all_pooled_attempts,
                &mut pooled_by_id,
                &mut dedicated_slots,
            ) {
                state.finalize(recorder, Err(error)).await;
            }
        }

        if all_pooled_attempts.is_empty() && dedicated_slots.is_empty() {
            break;
        }

        let pooled_waves = build_batch_waves(
            &batch_id,
            round_index,
            &all_pooled_attempts,
            &mut pooled_by_id,
            wave_density,
            effective_concurrency,
        );
        let wave_sizes: Vec<usize> = pooled_waves
            .iter()
            .map(|wave| wave.spec.co_tenants.len())
            .collect();
        let round_wave_limit =
            concurrent_wave_limit(&wave_sizes, effective_concurrency, executor.isolation());
        let wave_slot_budget = WaveSlotBudget::new(effective_concurrency);

        let round_done = CancellationToken::new();
        let dedicated_slots = interleave_slots_by_run(dedicated_slots);
        let dedicated_window = dedicated_slots
            .len()
            .clamp(1, 256)
            .max(effective_concurrency);
        let overlap_pooled_and_dedicated = executor.isolation() == Isolation::Process;
        {
            let round_ctx = RoundContext {
                runs: &states,
                recorder,
                executor,
                registry,
                batch_cancel: &batch_cancel,
                trial_budget: &trial_budget,
                wave_slot_budget: &wave_slot_budget,
                wave_budget: options.wave_budget.as_ref(),
                trial_timeout: options.trial_timeout_secs.map(Duration::from_secs),
            };
            let work = async {
                let waves_fut = futures::stream::iter(pooled_waves)
                    .map(|wave| run_batch_wave(&round_ctx, wave))
                    .buffer_unordered(round_wave_limit)
                    .collect::<Vec<()>>();
                let dedicated_fut = futures::stream::iter(dedicated_slots)
                    .map(|(run_idx, slot)| run_batch_slot(&round_ctx, run_idx, slot, None))
                    .buffer_unordered(dedicated_window)
                    .collect::<Vec<()>>();
                if overlap_pooled_and_dedicated {
                    nuclei::join!(waves_fut, dedicated_fut);
                } else {
                    waves_fut.await;
                    dedicated_fut.await;
                }
                round_done.cancel();
            };
            let heartbeats = watch_round_heartbeats(&states, &round_done, heartbeat_gap, poll_gap);
            nuclei::join!(work, heartbeats);
        }

        let mut max_backoff: Option<Duration> = None;
        for state in &mut states {
            if !state.is_active() {
                continue;
            }
            let (failed, tripped, unanswered, retried, outcome) = {
                let mut guard = state.round_guard();
                (
                    guard.failed.take(),
                    guard.tripped.take(),
                    std::mem::take(&mut guard.unanswered),
                    std::mem::take(&mut guard.retried),
                    guard.outcome.clone(),
                )
            };
            if let Some(error) = failed {
                state.finalize(recorder, Err(error)).await;
                continue;
            }
            if let Some(consecutive_not_evidence) = tripped {
                tracing::error!(
                    run_id = %state.frozen.record.run_id,
                    consecutive_not_evidence,
                    "eval run stopped: trials produce no evidence while the provider answers"
                );
                state
                    .finalize(
                        recorder,
                        Err(anyhow::Error::from(ProviderDown {
                            outcome,
                            cause: ProviderDownCause::NoEvidence {
                                consecutive: consecutive_not_evidence,
                            },
                        })),
                    )
                    .await;
                continue;
            }
            if unanswered {
                let waited = options.provider_wait_limit;
                tracing::error!(
                    run_id = %state.frozen.record.run_id,
                    waited_secs = waited.as_secs(),
                    "eval run stopped: the provider did not answer"
                );
                state
                    .finalize(
                        recorder,
                        Err(anyhow::Error::from(ProviderDown {
                            outcome,
                            cause: ProviderDownCause::Unanswered { waited },
                        })),
                    )
                    .await;
                continue;
            }
            if cancel_requested(&state.frozen.run_dir, &state.cancel) {
                state.finalize_cancelled(recorder).await;
                continue;
            }
            if let Some(backoff) = retried
                .iter()
                .map(|attempt| backoff_for(options, *attempt))
                .max()
            {
                max_backoff = Some(max_backoff.map_or(backoff, |prev| prev.max(backoff)));
            } else {
                // Eagerly release finished runs so their progress holds drop before
                // any sibling run enters a retry backoff wait.
                let owner = state.frozen.record.owner.as_str();
                let run_id = state.frozen.record.run_id.as_str();
                match recorder.load_trials(owner, run_id).await {
                    Ok(existing)
                        if plan(
                            &state.frozen.record.origin,
                            run_id,
                            &existing,
                            state.frozen.record.origin.max_infra_retries,
                        )
                        .is_empty() =>
                    {
                        let outcome = {
                            let mut guard = state.round_guard();
                            guard.outcome.not_evidence = settled(run_id, &existing);
                            guard.outcome.clone()
                        };
                        state.finalize(recorder, Ok(outcome)).await;
                    }
                    Ok(_) => {}
                    Err(error) => {
                        state.finalize(recorder, Err(error)).await;
                    }
                }
            }
        }

        if let Some(backoff) = max_backoff {
            if states.iter().any(BatchRunState::is_active) {
                wait_batch_backoff(&states, &batch_cancel, backoff, heartbeat_gap, poll_gap).await;
            }
        }

        round_index = round_index.saturating_add(1);
    }

    let mut results = Vec::with_capacity(states.len());
    for mut state in states {
        if state.is_active() {
            state.finalize_cancelled(recorder).await;
        }
        let run_id = state.frozen.record.run_id.clone();
        let outcome = state
            .terminal
            .take()
            .unwrap_or_else(|| Ok(state.round_guard().outcome.clone()));
        results.push(BatchRunResult { run_id, outcome });
    }
    Ok(results)
}

#[allow(clippy::too_many_arguments)]
fn classify_run_slots(
    run_idx: usize,
    state: &BatchRunState<'_>,
    planned: &[PlannedTrial],
    scope: ScopeSelection,
    supports_pooled: bool,
    wants_script_key: bool,
    all_pooled_attempts: &mut Vec<WaveAttempt>,
    pooled_by_id: &mut BTreeMap<String, PooledSlotEntry>,
    dedicated_slots: &mut Vec<(usize, PlannedTrial)>,
) -> Result<()> {
    if scope == ScopeSelection::Pooled && !supports_pooled {
        return Err(ClusterError::PooledProvisionerUnavailable.into());
    }
    if scope == ScopeSelection::Dedicated || !supports_pooled {
        for slot in planned {
            dedicated_slots.push((run_idx, slot.clone()));
        }
        return Ok(());
    }

    let frozen = state.frozen;
    let mut run_pooled_attempts = Vec::new();
    let mut run_pooled_entries = Vec::new();
    let mut run_dedicated = Vec::new();
    let mut run_seen_ids = BTreeSet::new();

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
        let ctx = state
            .cell_contexts
            .get(slot.cell_id.as_str())
            .cloned()
            .unwrap_or_default();
        let decision = classify_case(&frozen.definition, case, &ctx);
        match resolve_scope(scope, &case.case_id, &decision)? {
            ResolvedScope::Pooled {
                workload,
                conflicts,
            } => {
                anyhow::ensure!(
                    !pooled_by_id.contains_key(&slot.trial_id)
                        && run_seen_ids.insert(slot.trial_id.as_str()),
                    "duplicate pooled trial_id {:?} in batch",
                    slot.trial_id
                );
                let spec =
                    crate::runner::spec::trial_spec(frozen, slot, case, cell, wants_script_key)?;
                run_pooled_attempts.push(WaveAttempt {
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
                run_pooled_entries.push((
                    slot.trial_id.clone(),
                    PooledSlotEntry {
                        run_idx,
                        slot: slot.clone(),
                        spec,
                        workload,
                    },
                ));
            }
            ResolvedScope::Dedicated { reasons } => {
                tracing::debug!(
                    run_id = %frozen.record.run_id,
                    case_id = %slot.case_id,
                    trial_id = %slot.trial_id,
                    reasons = ?reasons,
                    "eval trial routed to dedicated placement"
                );
                run_dedicated.push((run_idx, slot.clone()));
            }
        }
    }

    // Commit only after every slot in this run resolved and materialized
    // cleanly, so an error in one run never leaks partial slots or aborts
    // sibling runs in the batch.
    all_pooled_attempts.extend(run_pooled_attempts);
    for (trial_id, entry) in run_pooled_entries {
        pooled_by_id.insert(trial_id, entry);
    }
    dedicated_slots.extend(run_dedicated);
    Ok(())
}

fn build_batch_waves(
    batch_id: &str,
    round_index: u32,
    all_pooled_attempts: &[WaveAttempt],
    pooled_by_id: &mut BTreeMap<String, PooledSlotEntry>,
    wave_density: WaveDensityBudget,
    effective_concurrency: usize,
) -> Vec<BatchWave> {
    if all_pooled_attempts.is_empty() {
        return Vec::new();
    }
    let wave_plan = allocate_waves_with_budget(all_pooled_attempts, wave_density);
    let mut batch_waves = Vec::with_capacity(wave_plan.waves.len());

    for wave in wave_plan.waves {
        let mut wave_slots = Vec::with_capacity(wave.attempt_ids.len());
        let mut workloads = BTreeMap::new();
        let mut trials = Vec::with_capacity(wave.attempt_ids.len());
        let mut participating_runs = BTreeSet::new();

        for attempt_id in &wave.attempt_ids {
            if let Some(entry) = pooled_by_id.remove(attempt_id) {
                trials.push(entry.spec);
                workloads.insert(attempt_id.clone(), entry.workload);
                participating_runs.insert(entry.run_idx);
                wave_slots.push((entry.run_idx, entry.slot));
            }
        }
        batch_waves.push(BatchWave {
            spec: PooledWaveSpec {
                wave_id: format!("batch-{batch_id}-r{round_index:02}-{}", wave.wave_id),
                co_tenants: wave.attempt_ids,
                workloads,
                trials,
                core_packs: wave.core_packs,
                enabled_core_packs: wave.enabled_core_packs,
                trial_concurrency: effective_concurrency,
            },
            slots: wave_slots,
            participating_runs,
        });
    }

    batch_waves
}

pub(crate) fn concurrent_wave_limit(
    wave_sizes: &[usize],
    effective_concurrency: usize,
    isolation: Isolation,
) -> usize {
    if wave_sizes.is_empty() {
        return 1;
    }
    let target = effective_concurrency.max(1);
    let mut sorted: Vec<usize> = wave_sizes.iter().map(|&size| size.max(1)).collect();
    sorted.sort_unstable();
    let mut covered = 0usize;
    let mut needed = 0usize;
    for size in sorted {
        covered = covered.saturating_add(size);
        needed += 1;
        if covered >= target {
            break;
        }
    }
    let mut limit = needed.clamp(1, target);
    if isolation != Isolation::Process {
        limit = limit.min(EMBEDDED_TRIAL_CEILING);
    }
    limit
}

async fn run_batch_wave(ctx: &RoundContext<'_>, mut wave: BatchWave) {
    wave.prune_runs(|idx| ctx.runs[idx].is_halted());
    if wave.slots.is_empty() {
        return;
    }
    let _wave_slot_permit = {
        let all_cancelled = futures::future::join_all(
            wave.participating_runs
                .iter()
                .map(|&idx| ctx.runs[idx].cancel.cancelled()),
        );
        nuclei::select! {
            biased;
            () = ctx.batch_cancel.cancelled() => return,
            _ = all_cancelled => return,
            permit = ctx.wave_slot_budget.acquire(wave.slots.len()) => match permit {
                Ok(permit) => permit,
                Err(error) => {
                    fail_participating_runs(ctx.runs, &wave.participating_runs, error);
                    return;
                }
            },
        }
    };
    let _wave_permit = match ctx.wave_budget {
        Some(budget) => {
            let all_cancelled = futures::future::join_all(
                wave.participating_runs
                    .iter()
                    .map(|&idx| ctx.runs[idx].cancel.cancelled()),
            );
            let permit = nuclei::select! {
                biased;
                () = ctx.batch_cancel.cancelled() => return,
                _ = all_cancelled => return,
                permit = budget.0.acquire() => match permit {
                    Ok(permit) => permit,
                    Err(_) => {
                        fail_participating_runs(
                            ctx.runs,
                            &wave.participating_runs,
                            anyhow::anyhow!("pooled wave budget semaphore closed"),
                        );
                        return;
                    }
                },
            };
            Some(permit)
        }
        None => None,
    };

    let (server_id, mut wave_guard) = loop {
        wave.prune_runs(|idx| ctx.runs[idx].is_halted());
        if wave.slots.is_empty() {
            return;
        }
        let guard = ActiveWaveGuard::new(ctx.executor, wave.spec.wave_id.clone());
        let begin_fut = ctx.executor.begin_pooled_wave(&wave.spec);
        let begin_result = match ctx.trial_timeout {
            Some(timeout) => match nuclei::time::timeout(timeout, begin_fut).await {
                Ok(result) => result,
                Err(_) => {
                    tracing::warn!(
                        wave_id = %wave.spec.wave_id,
                        timeout_secs = timeout.as_secs(),
                        "pooled wave exceeded bootstrap timeout; recording wave slots as timeout not_evidence and continuing"
                    );
                    drop(guard);
                    for (run_idx, planned_slot) in &wave.slots {
                        let state = &ctx.runs[*run_idx];
                        let trial_context = TrialContext {
                            frozen: state.frozen,
                            recorder: ctx.recorder,
                            executor: ctx.executor,
                            registry: ctx.registry,
                            cancel: &state.cancel,
                            trial_budget: Some(ctx.trial_budget),
                            trial_timeout: ctx.trial_timeout,
                            provider: &state.provider,
                            progress: &state.progress,
                            views: &state.views,
                        };
                        match record_bootstrap_timeout(&trial_context, planned_slot, timeout).await
                        {
                            Ok(Slot::Completed {
                                attempt, retryable, ..
                            }) => {
                                let mut g = state.round_guard();
                                g.outcome.completed += 1;
                                if retryable {
                                    g.outcome.not_evidence += 1;
                                    g.retried.push(attempt);
                                }
                            }
                            Ok(_) => {}
                            Err(error) => {
                                state.record_error(error);
                            }
                        }
                    }
                    return;
                }
            },
            None => begin_fut.await,
        };
        match begin_result {
            Ok(server_id) => break (server_id, guard),
            Err(error) => {
                drop(guard);
                let offending_run = tenant_provision_failure(&error).and_then(|trial_id| {
                    wave.slots
                        .iter()
                        .find(|(_, slot)| slot.trial_id == trial_id)
                        .map(|(run_idx, _)| *run_idx)
                });
                if let Some(run_idx) = offending_run {
                    ctx.runs[run_idx].record_error(error);
                    wave.prune_runs(|idx| idx == run_idx || ctx.runs[idx].is_halted());
                    if wave.slots.is_empty() {
                        return;
                    }
                    continue;
                }
                fail_participating_runs(ctx.runs, &wave.participating_runs, error);
                return;
            }
        }
    };
    tracing::info!(
        wave_id = %wave.spec.wave_id,
        server_id = %server_id,
        co_tenants = wave.spec.co_tenants.len(),
        runs = wave.participating_runs.len(),
        "eval cross-suite pooled wave started on shared server generation"
    );

    let evidence_in_wave = AtomicBool::new(false);
    let wave_window = wave.slots.len().max(1);
    futures::stream::iter(wave.slots)
        .map(|(run_idx, slot)| run_batch_slot(ctx, run_idx, slot, Some(&evidence_in_wave)))
        .buffer_unordered(wave_window)
        .collect::<Vec<()>>()
        .await;

    let run_oracle = evidence_in_wave.load(Ordering::Acquire)
        || (!ctx.batch_cancel.is_cancelled()
            && wave
                .participating_runs
                .iter()
                .any(|&idx| !ctx.runs[idx].is_halted()));
    let finish_result = match nuclei::time::timeout(
        Duration::from_secs(120),
        ctx.executor
            .finish_pooled_wave(&wave.spec.wave_id, run_oracle),
    )
    .await
    {
        Ok(result) => {
            wave_guard.disarm();
            result.and_then(|report| {
                if !report.passed() {
                    return Err(ClusterError::CrossTenantLeak {
                        server_id: report.server_id,
                        wave_id: report.wave_id,
                        co_tenants: wave.spec.co_tenants.clone(),
                        leak_count: report.leaks.len(),
                        detail: report
                            .leaks
                            .iter()
                            .map(|leak| {
                                format!(
                                    "{} -> {} on {} ({})",
                                    leak.probing_tenant_id,
                                    leak.target_tenant_id,
                                    leak.leaking_resource,
                                    leak.detail
                                )
                            })
                            .collect::<Vec<_>>()
                            .join("; "),
                    }
                    .into());
                }
                Ok(report)
            })
        }
        Err(_) => {
            drop(wave_guard);
            Err(anyhow::anyhow!(
                "pooled wave {} exceeded finalization timeout of 120s",
                wave.spec.wave_id
            ))
        }
    };

    match finish_result {
        Ok(report) => {
            tracing::info!(
                wave_id = %wave.spec.wave_id,
                server_id = %server_id,
                probes_run = report.probes_run,
                runs = wave.participating_runs.len(),
                "eval cross-suite pooled wave finished cleanly"
            );
        }
        Err(error) => {
            // Halt and cancel all participating runs immediately so no sibling
            // slots can be admitted while durable invalidation runs.
            for &run_idx in &wave.participating_runs {
                ctx.runs[run_idx].halt_admission();
                ctx.runs[run_idx].cancel.cancel();
            }
            let invalidation_reason = format!(
                "pooled wave {} failed finalization/isolation: {error:#}",
                wave.spec.wave_id
            );
            let mut inv_errors: BTreeMap<usize, anyhow::Error> = BTreeMap::new();
            for &run_idx in &wave.participating_runs {
                let state = &ctx.runs[run_idx];
                let owner = state.frozen.record.owner.as_str();
                let run_id = state.frozen.record.run_id.as_str();
                if let Err(inv_err) = ctx
                    .recorder
                    .invalidate_run(
                        owner,
                        run_id,
                        &state.frozen.record.evaluator_did,
                        &invalidation_reason,
                    )
                    .await
                {
                    tracing::error!(
                        run_id,
                        wave_id = %wave.spec.wave_id,
                        error = %format!("{inv_err:#}"),
                        "failed to invalidate run after pooled wave finalization failure"
                    );
                    inv_errors.insert(run_idx, inv_err);
                } else {
                    state.views.refresh(state.frozen, ctx.recorder).await;
                }
            }
            let formatted = format!("{error:#}");
            let mut original = Some(error);
            for &run_idx in &wave.participating_runs {
                let err = if let Some(inv_err) = inv_errors.remove(&run_idx) {
                    anyhow::anyhow!(
                        "{formatted}; additionally failed to durably invalidate run: {inv_err:#}"
                    )
                } else {
                    original
                        .take()
                        .unwrap_or_else(|| anyhow::anyhow!("{formatted}"))
                };
                ctx.runs[run_idx].record_error(err);
            }
        }
    }
}

fn interleave_slots_by_run(slots: Vec<(usize, PlannedTrial)>) -> Vec<(usize, PlannedTrial)> {
    let mut queues: BTreeMap<usize, std::collections::VecDeque<PlannedTrial>> = BTreeMap::new();
    for (run_idx, slot) in slots {
        queues.entry(run_idx).or_default().push_back(slot);
    }
    let mut out = Vec::new();
    while !queues.is_empty() {
        let keys: Vec<usize> = queues.keys().copied().collect();
        for run_idx in keys {
            if let Some(queue) = queues.get_mut(&run_idx) {
                if let Some(slot) = queue.pop_front() {
                    out.push((run_idx, slot));
                }
                if queue.is_empty() {
                    queues.remove(&run_idx);
                }
            }
        }
    }
    out
}

fn fail_participating_runs(
    runs: &[BatchRunState<'_>],
    participating_runs: &BTreeSet<usize>,
    error: anyhow::Error,
) {
    let formatted = format!("{error:#}");
    let mut original = Some(error);
    for &run_idx in participating_runs {
        let err = original
            .take()
            .unwrap_or_else(|| anyhow::anyhow!("{formatted}"));
        runs[run_idx].record_error(err);
    }
}

async fn run_batch_slot(
    ctx: &RoundContext<'_>,
    run_idx: usize,
    slot: PlannedTrial,
    evidence_in_wave: Option<&AtomicBool>,
) {
    let state = &ctx.runs[run_idx];
    let admission_stopped = state.admission_token();
    if state.stop.load(Ordering::Relaxed)
        || cancel_requested(&state.frozen.run_dir, &state.cancel)
        || admission_stopped.is_cancelled()
    {
        return;
    }

    // Acquire per-run cap before entering `execute_trial` (which acquires the
    // global `trial_budget`), keeping semaphore ordering acyclic:
    // pooled wave boot (`wave_budget -> install_gate`), pooled trials
    // (`run_budget -> trial_budget`), dedicated trials
    // (`run_budget -> trial_budget -> install_gate`).
    let _run_permit = nuclei::select! {
        biased;
        () = state.cancel.cancelled() => return,
        () = admission_stopped.cancelled() => return,
        permit = state.run_budget.acquire() => match permit.context("per-run concurrency budget closed") {
            Ok(permit) => permit,
            Err(error) => {
                state.record_error(error);
                return;
            }
        },
    };
    if state.stop.load(Ordering::Relaxed)
        || cancel_requested(&state.frozen.run_dir, &state.cancel)
        || admission_stopped.is_cancelled()
    {
        return;
    }

    let trial_context = TrialContext {
        frozen: state.frozen,
        recorder: ctx.recorder,
        executor: ctx.executor,
        registry: ctx.registry,
        cancel: &state.cancel,
        trial_budget: Some(ctx.trial_budget),
        trial_timeout: ctx.trial_timeout,
        provider: &state.provider,
        progress: &state.progress,
        views: &state.views,
    };

    match execute_trial(&trial_context, &slot, &state.stop, &admission_stopped).await {
        Ok(Slot::Skipped) => {}
        Ok(Slot::Abandoned) => {
            state.round_guard().outcome.abandoned += 1;
        }
        Ok(Slot::ProviderDown) => {
            state.round_guard().unanswered = true;
            state.halt_admission();
        }
        Ok(Slot::Completed {
            attempt,
            retryable,
            provider_answers,
            timed_out,
        }) => {
            if !retryable {
                if let Some(flag) = evidence_in_wave {
                    flag.store(true, Ordering::Release);
                }
            }
            let mut guard = state.round_guard();
            guard.outcome.completed += 1;
            guard.consecutive =
                breaker_step(guard.consecutive, retryable, provider_answers, timed_out);
            if retryable {
                guard.retried.push(attempt);
                if !timed_out
                    && provider_answers
                    && guard.consecutive >= state.frozen.breaker_threshold
                {
                    guard.outcome.breaker_tripped = true;
                    let tripped = guard.consecutive;
                    guard.tripped.get_or_insert(tripped);
                    drop(guard);
                    state.halt_admission();
                }
            }
        }
        Err(error) => {
            tracing::error!(
                run_id = %state.frozen.record.run_id,
                error = %format!("{error:#}"),
                "eval trial failed; draining in-flight trials for this run"
            );
            state.record_error(error);
        }
    }
}

async fn watch_round_heartbeats(
    runs: &[BatchRunState<'_>],
    round_done: &CancellationToken,
    heartbeat_gap: Duration,
    poll_gap: Duration,
) {
    let mut ticker = nuclei::time::interval(poll_gap);
    ticker.set_missed_tick_behavior(nuclei::time::MissedTickBehavior::Delay);
    loop {
        nuclei::select! {
            biased;
            () = round_done.cancelled() => break,
            _ = ticker.tick() => {
                for state in runs {
                    if state.is_active() {
                        state.progress.heartbeat(heartbeat_gap);
                        if cancel_requested(&state.frozen.run_dir, &state.cancel) {
                            state.halt_admission();
                        }
                    }
                }
            }
        }
    }
}

async fn wait_batch_backoff(
    runs: &[BatchRunState<'_>],
    batch_cancel: &CancellationToken,
    backoff: Duration,
    heartbeat_gap: Duration,
    poll_gap: Duration,
) {
    tracing::info!(
        backoff = ?backoff,
        "eval batch waits before planning the slots that produced no evidence again"
    );
    let wait = nuclei::time::sleep(backoff);
    let mut wait = std::pin::pin!(wait);
    let mut watch = nuclei::time::interval(poll_gap);
    watch.set_missed_tick_behavior(nuclei::time::MissedTickBehavior::Delay);
    loop {
        nuclei::select! {
            () = batch_cancel.cancelled() => break,
            _ = watch.tick() => {
                let mut any_uncancelled = false;
                for state in runs {
                    if state.is_active() {
                        state.progress.heartbeat(heartbeat_gap);
                        if !cancel_requested(&state.frozen.run_dir, &state.cancel) {
                            any_uncancelled = true;
                        }
                    }
                }
                if !any_uncancelled {
                    break;
                }
            }
            () = &mut wait => break,
        }
    }
}
