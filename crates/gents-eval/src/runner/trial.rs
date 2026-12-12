use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use anyhow::{Context, Result};
use nuclei::sync::CancellationToken;

use crate::checks::CheckRegistry;
use crate::runner::liveness::cancel_requested;
use crate::runner::outage::{Admission, ProviderGate};
use crate::runner::progress::ProgressWriter;
use crate::runner::projection::{completion, verdict_draft};
use crate::runner::spec::trial_spec;
use crate::runner::{
    attempt_retryable, case_goal, grade, run_view, view, EvidenceRecord, FrozenRun, InFlight,
    PlannedTrial, Recorder, StageProgress, TrialBudget, TrialExecutor,
};
use crate::TrialIdentity;

pub(super) enum Slot {
    Skipped,
    Abandoned,
    ProviderDown,
    Completed {
        attempt: u32,
        retryable: bool,
        provider_answers: bool,
    },
}

pub(super) struct TrialContext<'a> {
    pub(super) frozen: &'a FrozenRun,
    pub(super) recorder: &'a dyn Recorder,
    pub(super) executor: &'a dyn TrialExecutor,
    pub(super) registry: &'a CheckRegistry,
    pub(super) cancel: &'a CancellationToken,
    pub(super) trial_budget: Option<&'a TrialBudget>,
    pub(super) provider: &'a ProviderGate,
    pub(super) progress: &'a Arc<ProgressWriter>,
    pub(super) views: &'a ViewWriter,
}

pub(super) async fn execute_trial(
    context: &TrialContext<'_>,
    planned: &PlannedTrial,
    stop: &AtomicBool,
    admission_stopped: &CancellationToken,
) -> Result<Slot> {
    let TrialContext {
        frozen,
        recorder,
        executor,
        registry,
        cancel,
        trial_budget,
        provider,
        progress,
        views,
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
    match provider
        .admit(run_id, executor, &spec, admission_stopped)
        .await
    {
        Admission::Admitted => {}
        Admission::Stopped => return Ok(Slot::Skipped),
        Admission::ProviderDown => return Ok(Slot::ProviderDown),
    }
    let _permit = if let Some(budget) = trial_budget {
        let permit = nuclei::select! {
            biased;
            _ = cancel.cancelled() => return Ok(Slot::Skipped),
            _ = admission_stopped.cancelled() => return Ok(Slot::Skipped),
            permit = budget.0.acquire() => permit.context("trial budget closed")?,
        };
        Some(permit)
    } else {
        None
    };
    if stop.load(Ordering::Relaxed) || cancel_requested(&frozen.run_dir, cancel) {
        return Ok(Slot::Skipped);
    }
    let goal = case_goal(case, &frozen.captures);

    let locator = executor.provision(&spec).await;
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

    let evidence = executor.execute(&spec, cancel.child_token()).await;
    if cancel.is_cancelled() {
        tracing::info!(
            trial_id = %planned.trial_id,
            "eval trial abandoned on cancellation; its row stays open for a resume"
        );
        return Ok(Slot::Abandoned);
    }

    let split = frozen.record.origin.split;
    let rows = grade(case, &evidence, registry);
    for (index, row) in rows.iter().enumerate() {
        recorder
            .append_verdict(
                owner,
                split,
                &verdict_draft(run_id, &planned.trial_id, index, row, split),
            )
            .await?;
    }

    let completion = completion(case, &evidence);
    let retryable = attempt_retryable(&completion);
    let provider_answers = !retryable || executor.provider_answers(&spec).await;
    if retryable {
        tracing::warn!(
            trial_id = %planned.trial_id,
            attempt = planned.attempt,
            provider_answers,
            "eval trial learned nothing about its subject; the slot owes another attempt"
        );
    }
    if !provider_answers {
        provider.suspect();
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
        provider_answers,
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
