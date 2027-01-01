use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use nuclei::sync::CancellationToken;
use serde::{Deserialize, Serialize};

use crate::checks::CheckRegistry;
use crate::runner::liveness::cancel_requested;
use crate::runner::outage::{Admission, ProviderGate};
use crate::runner::progress::ProgressWriter;
use crate::runner::projection::{completion, verdict_draft};
use crate::runner::spec::trial_spec;
use crate::runner::{
    attempt_retryable, case_goal, grade, run_view, view, BudgetPriority, EvidenceRecord, FrozenRun,
    InFlight, PlannedTrial, Recorder, StageEvidence, StageProgress, TrialBudget, TrialEvidence,
    TrialExecutor, TrialLocator, TrialPermit, TrialSpec,
};
use crate::{Anchor, OutcomeKind, TrialIdentity, TrialUsage};

/// Grace period given to `TrialExecutor::execute` to interrupt in-flight work
/// and tear down its child server cleanly after `--trial-timeout` cancels the
/// trial's child token, before dropping the future to force immediate cleanup.
const TRIAL_TIMEOUT_TEARDOWN_GRACE: Duration = Duration::from_secs(60);

/// Lean `Eval.TrialTerminationAction`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TrialTerminationAction {
    AbandonForResume,
    RecordTimeoutNotEvidence,
    GradeEvidence,
}

/// Lean `Eval.trialTerminationAction`.
pub(crate) fn trial_termination_action(
    run_cancelled: bool,
    trial_timed_out: bool,
    has_decided_subject_failure: bool,
) -> TrialTerminationAction {
    if run_cancelled {
        TrialTerminationAction::AbandonForResume
    } else if trial_timed_out && !has_decided_subject_failure {
        TrialTerminationAction::RecordTimeoutNotEvidence
    } else {
        TrialTerminationAction::GradeEvidence
    }
}

fn strip_cancelled_stages(evidence: &TrialEvidence) -> TrialEvidence {
    let stages: Vec<StageEvidence> = evidence
        .stages
        .iter()
        .filter(|stage| !stage.cancelled)
        .cloned()
        .collect();
    let mut cleaned = TrialEvidence::new(
        evidence.locator.clone(),
        stages,
        evidence.usage.clone(),
        evidence.anchor.clone(),
    );
    cleaned.subject_usage = evidence.subject_usage.clone();
    cleaned.trial_scope = evidence.trial_scope.clone();
    cleaned.pooled = evidence.pooled.clone();
    cleaned
}

fn has_decided_subject_failure(
    case: &gents_documents::EvalCase,
    evidence: &TrialEvidence,
    registry: &CheckRegistry,
) -> bool {
    let stage_failure = evidence.stages.iter().any(|stage| {
        !stage.cancelled
            && stage.failure_kind.is_some_and(|kind| {
                crate::classify(kind, stage.provider_reason) == crate::EvidenceClass::Fail
            })
    });
    if stage_failure {
        return true;
    }
    let completed = strip_cancelled_stages(evidence);
    if completed.stages.is_empty() {
        return false;
    }
    let rows = grade(case, &completed, registry);
    let completed_has_acceptance_fail = rows.iter().any(|row| {
        row.tier == gents_documents::EvalTier::Acceptance
            && row.weight > 0
            && completed
                .stages
                .iter()
                .any(|stage| stage.stage_id == row.stage_id)
            && crate::classify(row.kind, row.provider_reason) == crate::EvidenceClass::Fail
    });
    if !completed_has_acceptance_fail {
        return false;
    }
    let all_acceptance_stages_completed = case.stages.iter().all(|stage| {
        let has_acceptance = stage
            .checks
            .iter()
            .any(|check| check.tier == gents_documents::EvalTier::Acceptance && check.weight > 0);
        !has_acceptance
            || completed
                .stages
                .iter()
                .any(|observed| observed.stage_id == stage.stage_id)
    });
    let reducer_decides =
        all_acceptance_stages_completed || case.reducer == gents_documents::EvalReducer::All;
    reducer_decides
        && matches!(
            crate::runner::grade::trial_score(case, &rows),
            crate::CaseTrialScore::Scored(_)
        )
        && !attempt_retryable(&completion(case, &completed))
}

pub(super) struct DecidedOutcome {
    pub(super) retryable: bool,
    pub(super) provider_answers: bool,
    pub(super) timed_out: bool,
}

pub(super) enum Slot {
    Skipped,
    Abandoned,
    ProviderDown,
    Completed { attempt: u32, retryable: bool },
}

#[derive(Clone, Copy)]
pub(super) struct TrialContext<'a> {
    pub(super) frozen: &'a FrozenRun,
    pub(super) recorder: &'a dyn Recorder,
    pub(super) executor: &'a dyn TrialExecutor,
    pub(super) registry: &'a CheckRegistry,
    pub(super) cancel: &'a CancellationToken,
    pub(super) trial_budget: Option<&'a TrialBudget>,
    pub(super) budget_priority: BudgetPriority,
    pub(super) trial_timeout: Option<Duration>,
    pub(super) provider: &'a ProviderGate,
    pub(super) progress: &'a Arc<ProgressWriter>,
    pub(super) views: &'a ViewWriter,
}

pub(super) async fn record_bootstrap_timeout(
    context: &TrialContext<'_>,
    planned: &PlannedTrial,
    timeout: Duration,
) -> Result<Slot> {
    let TrialContext {
        frozen,
        recorder,
        executor,
        ..
    } = *context;
    let owner = frozen.record.owner.as_str();
    let run_id = frozen.record.run_id.as_str();
    let case = frozen
        .definition
        .cases
        .iter()
        .find(|case| case.case_id == planned.case_id)
        .with_context(|| format!("run {run_id} froze no case {:?}", planned.case_id))?;
    let cell = frozen
        .cells
        .iter()
        .find(|cell| cell.spec.cell_id == planned.cell_id)
        .with_context(|| format!("run {run_id} froze no cell {:?}", planned.cell_id))?;
    let spec = trial_spec(frozen, planned, case, cell, executor.wants_script_key())?;
    let goal = case_goal(case, &frozen.captures);
    let locator = TrialLocator {
        trial_node_did: String::new(),
        peer_node_dids: Vec::new(),
        session_id: String::new(),
        home_hint: None,
    };
    let identity = TrialIdentity {
        trial_id: planned.trial_id.clone(),
        run_id: run_id.to_owned(),
        cell_id: planned.cell_id.clone(),
        case_id: planned.case_id.clone(),
        trial_index: planned.trial_index,
        attempt: planned.attempt,
        trial_node_did: String::new(),
        session_id: String::new(),
        seed: planned.seed,
        home_hint: None,
    };
    recorder.create_trial(owner, &identity).await?;
    let evidence = host_timeout_evidence(case, locator, None, timeout);
    finish_trial_evidence(
        context,
        planned,
        case,
        &spec,
        goal,
        evidence,
        true,
        None,
        None,
        |_| {},
    )
    .await
}

pub(super) async fn execute_trial(
    context: &TrialContext<'_>,
    planned: &PlannedTrial,
    stop: &AtomicBool,
    admission_stopped: &CancellationToken,
    run_permit: Option<TrialPermit>,
    on_decided: impl FnOnce(DecidedOutcome),
) -> Result<Slot> {
    let TrialContext {
        frozen,
        recorder,
        executor,
        registry,
        cancel,
        trial_budget,
        budget_priority,
        trial_timeout,
        provider,
        progress,
        views: _,
    } = *context;
    if stop.load(Ordering::Relaxed) || cancel_requested(&frozen.run_dir, cancel) {
        return Ok(Slot::Skipped);
    }
    let owner = frozen.record.owner.as_str();
    let run_id = frozen.record.run_id.as_str();
    let case = frozen
        .definition
        .cases
        .iter()
        .find(|case| case.case_id == planned.case_id)
        .with_context(|| format!("run {run_id} froze no case {:?}", planned.case_id))?;
    let cell = frozen
        .cells
        .iter()
        .find(|cell| cell.spec.cell_id == planned.cell_id)
        .with_context(|| format!("run {run_id} froze no cell {:?}", planned.cell_id))?;
    let mut spec = trial_spec(frozen, planned, case, cell, executor.wants_script_key())?;
    let permit = loop {
        match provider
            .admit(run_id, executor, &spec, admission_stopped)
            .await
        {
            Admission::Admitted => {}
            Admission::Stopped => return Ok(Slot::Skipped),
            Admission::ProviderDown => return Ok(Slot::ProviderDown),
        }
        let permit = if let Some(budget) = trial_budget {
            let permits_needed = executor.nodes_per_trial().max(spec.node_count);
            let permit = nuclei::select! {
                biased;
                _ = cancel.cancelled() => return Ok(Slot::Skipped),
                _ = admission_stopped.cancelled() => return Ok(Slot::Skipped),
                permit = budget.acquire_with_priority(permits_needed, budget_priority) => permit?,
            };
            Some(permit)
        } else {
            None
        };
        if !provider.is_suspected() {
            break permit;
        }
        drop(permit);
    };
    if stop.load(Ordering::Relaxed) || cancel_requested(&frozen.run_dir, cancel) {
        return Ok(Slot::Skipped);
    }
    let goal = case_goal(case, &frozen.captures);
    let trial_deadline = trial_timeout.map(|limit| std::time::Instant::now() + limit);

    let locator = match provision_with_timeout(executor, &spec, cancel, trial_deadline).await {
        ProvisionOutcome::Provisioned(locator) => locator,
        ProvisionOutcome::Cancelled => {
            executor.discard(&spec.trial_id).await;
            return Ok(Slot::Skipped);
        }
        ProvisionOutcome::TimedOut => {
            executor.discard(&spec.trial_id).await;
            if cancel_requested(&frozen.run_dir, cancel) {
                return Ok(Slot::Skipped);
            }
            let timeout = trial_timeout.unwrap_or_default();
            tracing::warn!(
                trial_id = %spec.trial_id,
                timeout_secs = timeout.as_secs(),
                "eval trial exceeded wall-clock timeout during provisioning"
            );
            let locator = TrialLocator {
                trial_node_did: String::new(),
                peer_node_dids: Vec::new(),
                session_id: String::new(),
                home_hint: None,
            };
            let identity = TrialIdentity {
                trial_id: planned.trial_id.clone(),
                run_id: run_id.to_owned(),
                cell_id: planned.cell_id.clone(),
                case_id: planned.case_id.clone(),
                trial_index: planned.trial_index,
                attempt: planned.attempt,
                trial_node_did: String::new(),
                session_id: String::new(),
                seed: planned.seed,
                home_hint: None,
            };
            recorder.create_trial(owner, &identity).await?;
            let evidence = host_timeout_evidence(case, locator, None, timeout);
            return finish_trial_evidence(
                context, planned, case, &spec, goal, evidence, true, permit, run_permit, on_decided,
            )
            .await;
        }
    };
    tracing::info!(
        target: "gents::eval",
        run_id,
        cell = %planned.cell_id,
        case = %planned.case_id,
        trial_index = planned.trial_index,
        attempt = planned.attempt,
        node_did = %locator.trial_node_did,
        session_id = %locator.session_id,
        "trial started"
    );
    let identity = TrialIdentity {
        trial_id: planned.trial_id.clone(),
        run_id: run_id.to_owned(),
        cell_id: planned.cell_id.clone(),
        case_id: planned.case_id.clone(),
        trial_index: planned.trial_index,
        attempt: planned.attempt,
        trial_node_did: locator.trial_node_did.clone(),
        session_id: locator.session_id.clone(),
        seed: planned.seed,
        home_hint: locator.home_hint.clone(),
    };
    if let Err(error) = recorder.create_trial(owner, &identity).await {
        executor.discard(&spec.trial_id).await;
        return Err(error);
    }
    progress.slot_started(
        &planned.trial_id,
        InFlight {
            cell_id: planned.cell_id.clone(),
            case_id: planned.case_id.clone(),
            trial_index: planned.trial_index,
            attempt: planned.attempt,
            stage_id: None,
            started_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            pid: 0,
            written_at: String::new(),
            live: None,
            goal: goal.clone(),
        },
    );
    let _in_flight = InFlightGuard {
        progress,
        trial_id: &planned.trial_id,
    };
    spec.progress = StageProgress::for_trial(progress, &planned.trial_id);

    let remaining_timeout = trial_deadline
        .map(|deadline| deadline.saturating_duration_since(std::time::Instant::now()));
    let executed = execute_with_timeout(
        executor,
        &spec,
        cancel,
        remaining_timeout,
        TRIAL_TIMEOUT_TEARDOWN_GRACE,
    )
    .await;
    let run_cancelled =
        cancel.is_cancelled() || (executed.timed_out && cancel_requested(&frozen.run_dir, cancel));
    let decided_subject_failure = executed
        .evidence
        .as_ref()
        .is_some_and(|evidence| has_decided_subject_failure(case, evidence, registry));
    let action =
        trial_termination_action(run_cancelled, executed.timed_out, decided_subject_failure);
    let (evidence, timed_out) = match action {
        TrialTerminationAction::AbandonForResume => {
            tracing::info!(
                trial_id = %planned.trial_id,
                "eval trial abandoned on cancellation; its row stays open for a resume"
            );
            return Ok(Slot::Abandoned);
        }
        TrialTerminationAction::RecordTimeoutNotEvidence => {
            let timeout = trial_timeout.unwrap_or_default();
            let rewritten = host_timeout_evidence(case, locator, executed.evidence, timeout);
            if rewritten.pooled.is_some() && !spec.trial_dir.as_os_str().is_empty() {
                let path = spec
                    .trial_dir
                    .join(crate::runner::embedded::POOLED_EVIDENCE_FILE);
                let clone = rewritten.clone();
                nuclei::task::spawn_blocking(move || {
                    if let Err(error) = crate::runner::files::write_json_atomically(&path, &clone) {
                        tracing::warn!(
                            path = %path.display(),
                            error = %format!("{error:#}"),
                            "failed to update pooled trial evidence sidecar after timeout"
                        );
                    }
                })
                .await;
            }
            (rewritten, true)
        }
        TrialTerminationAction::GradeEvidence => {
            let evidence = executed
                .evidence
                .unwrap_or_else(|| TrialEvidence::infrastructure(locator));
            let evidence = if executed.timed_out && evidence.stages.iter().any(|s| s.cancelled) {
                strip_cancelled_stages(&evidence)
            } else {
                evidence
            };
            (evidence, false)
        }
    };

    finish_trial_evidence(
        context, planned, case, &spec, goal, evidence, timed_out, permit, run_permit, on_decided,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn finish_trial_evidence(
    context: &TrialContext<'_>,
    planned: &PlannedTrial,
    case: &gents_documents::EvalCase,
    spec: &TrialSpec,
    goal: Vec<crate::runner::goal::GoalEntry>,
    evidence: TrialEvidence,
    timed_out: bool,
    permit: Option<TrialPermit>,
    run_permit: Option<TrialPermit>,
    on_decided: impl FnOnce(DecidedOutcome),
) -> Result<Slot> {
    let TrialContext {
        frozen,
        recorder,
        executor,
        registry,
        provider,
        progress,
        views,
        ..
    } = *context;
    let owner = frozen.record.owner.as_str();
    let run_id = frozen.record.run_id.as_str();
    let split = frozen.record.origin.split;
    let rows = grade(case, &evidence, registry);
    let completion = completion(case, &evidence);
    let retryable = attempt_retryable(&completion);
    let provider_answers = !retryable || timed_out || executor.provider_answers(spec).await;
    if retryable {
        tracing::warn!(
            trial_id = %planned.trial_id,
            attempt = planned.attempt,
            provider_answers,
            timed_out,
            "eval trial learned nothing about its subject; the slot owes another attempt"
        );
    }
    if !provider_answers {
        provider.suspect();
    }
    on_decided(DecidedOutcome {
        retryable,
        provider_answers,
        timed_out,
    });
    drop(permit);
    drop(run_permit);

    for (index, row) in rows.iter().enumerate() {
        recorder
            .append_verdict(
                owner,
                split,
                &verdict_draft(run_id, &planned.trial_id, index, row, split),
            )
            .await?;
    }
    recorder
        .complete_trial(owner, &planned.trial_id, &completion)
        .await?;
    write_evidence_sidecar(
        &spec.trial_dir,
        EvidenceRecord {
            evidence_digest: evidence.evidence_digest.clone(),
            subject_agent: evidence
                .stages
                .iter()
                .find_map(|stage| stage.subject_agent.clone()),
            evaluator_did: Some(spec.evaluator_did.clone()),
            harness_backend_id: spec
                .inference
                .backend
                .get("backend_id")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned),
            harness_profile_id: spec
                .inference
                .profile
                .get("profile_id")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned),
            anchor: evidence.anchor.clone(),
            ended_at: Some(completion.ended_at.clone()),
            live: progress.live_of(&planned.trial_id),
            goal,
            trial_scope: evidence.trial_scope.clone(),
            pooled: evidence.pooled.clone(),
        },
    );
    views.refresh(frozen, recorder).await;
    Ok(Slot::Completed {
        attempt: planned.attempt,
        retryable,
    })
}

struct InFlightGuard<'a> {
    progress: &'a ProgressWriter,
    trial_id: &'a str,
}

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        self.progress.slot_ended(self.trial_id);
    }
}

fn write_evidence_sidecar(trial_dir: &Path, record: EvidenceRecord) {
    if trial_dir.as_os_str().is_empty() {
        return;
    }
    if let Err(error) = view::write_evidence_record(trial_dir, &record) {
        tracing::warn!(
            error = %format!("{error:#}"),
            "eval trial evidence digest was not recorded beside its home"
        );
    }
}

#[derive(Default)]
pub(super) struct ViewWriter(nuclei::sync::Mutex<()>);

impl ViewWriter {
    pub(super) async fn refresh(&self, frozen: &FrozenRun, recorder: &dyn Recorder) {
        let _one = self.0.lock().await;
        let run_id = frozen.record.run_id.as_str();
        let runs_dir = frozen.run_dir.parent().unwrap_or(&frozen.run_dir);
        let report = match recorder
            .report(&frozen.record.owner, runs_dir, run_id)
            .await
        {
            Ok(Some(report)) => report,
            Ok(None) => return,
            Err(error) => {
                tracing::debug!(
                    run_id,
                    error = %format!("{error:#}"),
                    "eval run report was not derived for watchers"
                );
                return;
            }
        };
        if let Err(error) =
            view::write_run_view(&frozen.run_dir, &run_view(report, &frozen.run_dir))
        {
            tracing::warn!(
                run_id,
                error = %format!("{error:#}"),
                "eval run report was not written for watchers"
            );
        }
    }
}

enum ProvisionOutcome {
    Provisioned(TrialLocator),
    Cancelled,
    TimedOut,
}

async fn provision_with_timeout(
    executor: &dyn TrialExecutor,
    spec: &TrialSpec,
    cancel: &CancellationToken,
    trial_deadline: Option<std::time::Instant>,
) -> ProvisionOutcome {
    let mut provisioning = std::pin::pin!(executor.provision(spec));
    match trial_deadline {
        Some(deadline) => {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            let mut timer = std::pin::pin!(nuclei::time::sleep(remaining));
            nuclei::select! {
                biased;
                locator = &mut provisioning => ProvisionOutcome::Provisioned(locator),
                () = cancel.cancelled() => ProvisionOutcome::Cancelled,
                () = &mut timer => ProvisionOutcome::TimedOut,
            }
        }
        None => {
            nuclei::select! {
                biased;
                locator = &mut provisioning => ProvisionOutcome::Provisioned(locator),
                () = cancel.cancelled() => ProvisionOutcome::Cancelled,
            }
        }
    }
}

struct ExecutedTrial {
    evidence: Option<TrialEvidence>,
    timed_out: bool,
}

async fn execute_with_timeout(
    executor: &dyn TrialExecutor,
    spec: &TrialSpec,
    cancel: &CancellationToken,
    trial_timeout: Option<Duration>,
    teardown_grace: Duration,
) -> ExecutedTrial {
    let trial_cancel = cancel.child_token();
    let mut running = std::pin::pin!(executor.execute(spec, trial_cancel.clone()));
    let timed_out = match trial_timeout {
        Some(limit) => {
            let mut timer = std::pin::pin!(nuclei::time::sleep(limit));
            nuclei::select! {
                biased;
                evidence = &mut running => {
                    return ExecutedTrial {
                        evidence: Some(evidence),
                        timed_out: false,
                    };
                }
                () = cancel.cancelled() => false,
                () = &mut timer => true,
            }
        }
        None => {
            nuclei::select! {
                biased;
                evidence = &mut running => {
                    return ExecutedTrial {
                        evidence: Some(evidence),
                        timed_out: false,
                    };
                }
                () = cancel.cancelled() => false,
            }
        }
    };
    if timed_out {
        tracing::warn!(
            trial_id = %spec.trial_id,
            timeout_secs = trial_timeout.unwrap_or_default().as_secs(),
            "eval trial exceeded wall-clock timeout; cancelling trial and tearing down its runtime"
        );
        trial_cancel.cancel();
    }
    let evidence = match nuclei::time::timeout(teardown_grace, running).await {
        Ok(evidence) => Some(evidence),
        Err(_) => {
            tracing::warn!(
                trial_id = %spec.trial_id,
                teardown_grace_secs = teardown_grace.as_secs(),
                timed_out,
                "eval trial did not finish teardown within grace; dropping executor future to force cleanup"
            );
            spec.partial_evidence.take()
        }
    };
    ExecutedTrial {
        evidence,
        timed_out,
    }
}

/// Builds a host-written `OutcomeKind::Infrastructure` (`EvidenceClass::NotEvidence`)
/// evidence record when a trial exceeds `--trial-timeout`, preserving any partial
/// forensic messages, tool calls, inference calls, usage, and scope captured during
/// teardown.
fn host_timeout_evidence(
    case: &gents_documents::EvalCase,
    locator: TrialLocator,
    partial: Option<TrialEvidence>,
    timeout: Duration,
) -> TrialEvidence {
    let detail = format!(
        "trial exceeded wall-clock timeout of {}s",
        timeout.as_secs()
    );
    let (locator, partial_stages, usage, anchor, subject_usage, trial_scope, pooled) = match partial
    {
        Some(evidence) => (
            evidence.locator,
            evidence.stages,
            evidence.usage,
            evidence.anchor,
            evidence.subject_usage,
            evidence.trial_scope,
            evidence.pooled,
        ),
        None => (
            locator,
            Vec::new(),
            TrialUsage::default(),
            Anchor {
                terminal_states: Vec::new(),
                requests: 0,
                inference_calls: 0,
            },
            None,
            None,
            None,
        ),
    };
    let mut partial_by_stage: BTreeMap<String, StageEvidence> = partial_stages
        .into_iter()
        .map(|stage| (stage.stage_id.clone(), stage))
        .collect();
    let stages = case
        .stages
        .iter()
        .map(|case_stage| {
            let mut stage = partial_by_stage
                .remove(&case_stage.stage_id)
                .unwrap_or_else(|| StageEvidence {
                    subject_agent: None,
                    stage_id: case_stage.stage_id.clone(),
                    request_id: None,
                    terminal_state: None,
                    failure_kind: None,
                    failure_detail: None,
                    seed_drifted: false,
                    cancelled: false,
                    provider_reason: None,
                    messages: Vec::new(),
                    tool_calls: Vec::new(),
                    inference_calls: Vec::new(),
                    captures: Default::default(),
                    prods: 0,
                });
            stage.failure_kind = Some(OutcomeKind::Infrastructure);
            stage.provider_reason = None;
            stage.failure_detail = Some(detail.clone());
            stage
        })
        .collect();
    let mut evidence = TrialEvidence::new(locator, stages, usage, anchor);
    evidence.subject_usage = subject_usage;
    evidence.trial_scope = trial_scope;
    evidence.pooled = pooled;
    evidence
}

#[cfg(test)]
mod tests {
    use super::{
        execute_with_timeout, has_decided_subject_failure, strip_cancelled_stages,
        trial_termination_action, TrialTerminationAction,
    };
    use crate::checks::CheckRegistry;
    use crate::runner::executor::TrialSpec;
    use crate::runner::grade::{grade, trial_score};
    use crate::runner::projection::completion;
    use crate::runner::scripted::ScriptedExecutor;
    use crate::runner::{attempt_retryable, PooledProvenance, PooledWorkload, StageEvidence};
    use crate::test_support::doubles::{PendingAfterStoringPartial, PendingUntilDropped};
    use crate::{CaseTrialScore, OutcomeKind};
    use gents_documents::{EvalCase, EvalCheckRef, EvalReducer, EvalSplit, EvalStage, EvalTier};
    use nuclei::sync::CancellationToken;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    #[test]
    fn trial_termination_action_matches_lean() {
        gents_lean_vocab::families::eval_trial_termination_action::replay::<TrialTerminationAction>(
            |input| {
                trial_termination_action(
                    input.run_cancelled,
                    input.trial_timed_out,
                    input.has_decided_subject_failure,
                )
            },
        );
    }

    #[nuclei::test]
    async fn execute_with_timeout_forces_drop_cleanup_when_teardown_grace_expires() {
        let dropped = Arc::new(AtomicBool::new(false));
        let cancelled = Arc::new(AtomicBool::new(false));
        let executor = PendingUntilDropped {
            cancelled: cancelled.clone(),
            dropped: dropped.clone(),
        };
        let spec = TrialSpec::empty_for_tests("stuck-trial");
        let run_cancel = CancellationToken::new();
        let executed = execute_with_timeout(
            &executor,
            &spec,
            &run_cancel,
            Some(Duration::ZERO),
            Duration::ZERO,
        )
        .await;
        assert!(executed.timed_out);
        assert!(executed.evidence.is_none());
        assert!(cancelled.load(Ordering::SeqCst));
        assert!(
            dropped.load(Ordering::SeqCst),
            "executor future must be dropped so Drop guards reap child servers"
        );
        assert!(
            !run_cancel.is_cancelled(),
            "per-trial timeout must never cancel the enclosing run"
        );
    }

    #[nuclei::test]
    async fn execute_with_timeout_preserves_partial_evidence_on_forced_drop() {
        let mut stored = ScriptedExecutor::failed_evidence(
            "did:key:trial",
            "check",
            OutcomeKind::ModelAcceptance,
            None,
        );
        stored.pooled = Some(PooledProvenance {
            server_id: "srv-1".into(),
            wave_id: "wave-1".into(),
            co_tenants: vec!["stuck-partial".into()],
            pooled_workload: PooledWorkload::StrictAcp,
        });
        let dropped = Arc::new(AtomicBool::new(false));
        let executor = PendingAfterStoringPartial {
            evidence: stored.clone(),
            dropped: dropped.clone(),
        };
        let spec = TrialSpec::empty_for_tests("stuck-partial");
        let run_cancel = CancellationToken::new();
        let executed = execute_with_timeout(
            &executor,
            &spec,
            &run_cancel,
            Some(Duration::ZERO),
            Duration::ZERO,
        )
        .await;
        assert!(executed.timed_out);
        assert!(dropped.load(Ordering::SeqCst));
        let recovered = executed
            .evidence
            .expect("forced drop must recover snapshotted partial evidence");
        assert_eq!(
            recovered.stages[0].failure_kind,
            Some(OutcomeKind::ModelAcceptance)
        );
        assert_eq!(recovered.pooled, stored.pooled);
    }

    #[nuclei::test]
    async fn execute_with_timeout_enters_teardown_grace_immediately_on_run_cancel() {
        for trial_timeout in [None, Some(Duration::from_secs(3600))] {
            let dropped = Arc::new(AtomicBool::new(false));
            let cancelled = Arc::new(AtomicBool::new(false));
            let executor = PendingUntilDropped {
                cancelled: cancelled.clone(),
                dropped: dropped.clone(),
            };
            let spec = TrialSpec::empty_for_tests("run-cancel-stuck");
            let run_cancel = CancellationToken::new();
            run_cancel.cancel();
            let executed =
                execute_with_timeout(&executor, &spec, &run_cancel, trial_timeout, Duration::ZERO)
                    .await;
            assert!(!executed.timed_out);
            assert!(
                dropped.load(Ordering::SeqCst),
                "run cancellation must enter teardown grace immediately without waiting for trial_timeout={trial_timeout:?}"
            );
        }
    }

    #[test]
    fn two_stage_completed_acceptance_failure_followed_by_cancel_respects_reducer() {
        let make_case = |reducer: EvalReducer| EvalCase {
            case_id: "two-stage".into(),
            split: EvalSplit::Validation,
            goal: Default::default(),
            fixtures: Default::default(),
            nodes: None,
            stages: ["s1", "s2"]
                .into_iter()
                .map(|stage_id| EvalStage {
                    stage_id: stage_id.into(),
                    prompt: "go".into(),
                    seed: None,
                    expect_fire: true,
                    deadline_secs: None,
                    settle: false,
                    node: None,
                    continuation: None,
                    review_previous: false,
                    capture: Vec::new(),
                    checks: vec![EvalCheckRef {
                        check: "captured_rows_count".into(),
                        tier: EvalTier::Acceptance,
                        weight: 100,
                        params: serde_json::json!({ "name": "findings", "min": 1 }),
                    }],
                })
                .collect(),
            reducer,
        };
        let mut evidence =
            ScriptedExecutor::passed_evidence("did:key:trial", "s1", "findings", Vec::new());
        evidence.stages.push(StageEvidence {
            subject_agent: None,
            stage_id: "s2".into(),
            request_id: None,
            terminal_state: None,
            failure_kind: Some(OutcomeKind::Runtime),
            failure_detail: None,
            seed_drifted: false,
            cancelled: true,
            provider_reason: None,
            messages: Vec::new(),
            tool_calls: Vec::new(),
            inference_calls: Vec::new(),
            captures: Default::default(),
            prods: 0,
        });
        let registry = CheckRegistry::builtin();

        let all_case = make_case(EvalReducer::All);
        assert!(
            has_decided_subject_failure(&all_case, &evidence, &registry),
            "under All reducer, s1 acceptance failure already decides score 0 even if s2 timed out"
        );
        let stripped = strip_cancelled_stages(&evidence);
        let rows = grade(&all_case, &stripped, &registry);
        assert_eq!(trial_score(&all_case, &rows), CaseTrialScore::Scored(0));
        assert!(!attempt_retryable(&completion(&all_case, &stripped)));

        assert!(
            !has_decided_subject_failure(
                &make_case(EvalReducer::WeightedMean),
                &evidence,
                &registry
            ),
            "under WeightedMean, uncompleted weighted stage s2 leaves score undecided"
        );
        assert!(
            !has_decided_subject_failure(&make_case(EvalReducer::LastStage), &evidence, &registry),
            "under LastStage, cancelled last stage s2 leaves score undecided"
        );
    }
}
