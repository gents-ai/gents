use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use gents_protocol::request_lifecycle::RequestLifecycleState;
use nuclei::sync::watch;
use nuclei::sync::CancellationToken;
use serde_json::Value;

use super::capture::runs::prior_runs;
use super::capture::{capture_documents_with_access, run_captures_with_access, CaptureBindings};
use super::evidence::usage_of;
use super::outcome::{
    failed_fires, is_untouched_harness_inference, stage_failure_kind, stage_outcome,
    stated_provider_reason_of_calls, FireFailure, StageInferenceSnapshot,
};
use super::scope::TrialScopeHandle;
use super::settle::{extend_with_later_requests, remaining_of, settle_trial};
use super::submit::{
    await_session_goal_observation_ready, seed_and_await_fire, submit_stage, Seeded,
    StageSubmission,
};
use super::{Reconciled, POLL};
use crate::runner::embedded::home::{EmbeddedHome, RunningRuntime};
use crate::runner::embedded::observe::{
    await_submitted_terminal_with_access, await_terminal_with_access,
    collect_request_evidence_with_access, poll_request_with_access, NoHook, RequestEvidence,
    TerminalObservation,
};
use crate::runner::executor::{Capture, StageEvidence, StageSpec, TrialLocator, TrialSpec};
use crate::runner::harness::{server::FixtureServer, StageAction};
use crate::OutcomeKind;
use gents::defra_node::Node as EmbeddedNode;

const GRACE: Duration = Duration::from_secs(30);

pub(super) async fn run_stages(spec: &TrialSpec, env: &StageEnv<'_>) -> Vec<StageEvidence> {
    let mut stages = Vec::new();
    let mut root_grants = std::collections::BTreeSet::new();
    let mut seen_prompt_stage = false;
    for authored in &spec.stages {
        match env.home.client_access(&spec.evaluator_did) {
            Ok(access) => {
                if let Err(error) = super::root_grants::grant_pending_root_readers(
                    &access,
                    env.scope,
                    env.workspace,
                    &mut root_grants,
                )
                .await
                {
                    tracing::warn!(error = %gents_protocol::error_chain::ErrorChain(error.as_ref()), "the trial User could not grant pending root readers");
                }
            }
            Err(error) => {
                tracing::warn!(error = %gents_protocol::error_chain::ErrorChain(error.as_ref()), "the trial User identity was unavailable for root grants");
            }
        }
        let mut reviewed = authored.clone();
        if authored.review_previous {
            let feedback = stages
                .last()
                .ok_or_else(|| anyhow::anyhow!("no previous stage"))
                .and_then(|previous| spec.review.feedback(previous));
            match feedback {
                Ok(feedback) => reviewed.prompt.push_str(&format!("\n\n{feedback}")),
                Err(error) => {
                    tracing::warn!(%error, "eval review could not be prepared");
                    stages.push(StageEvidence {
                        subject_agent: None,
                        stage_id: authored.stage_id.clone(),
                        request_id: None,
                        terminal_state: None,
                        failure_kind: Some(OutcomeKind::Grader),
                        failure_detail: None,
                        seed_drifted: false,
                        provider_reason: None,
                        messages: Vec::new(),
                        tool_calls: Vec::new(),
                        inference_calls: Vec::new(),
                        captures: Default::default(),
                        prods: 0,
                    });
                    break;
                }
            }
        }
        let stage = &reviewed;
        let stage_seen_prompt = seen_prompt_stage;
        seen_prompt_stage |= stage.seed.is_none();
        if let Some(fixture) = env.fixture {
            fixture.enter_stage(&stage.stage_id);
        }
        spec.progress.stage_started(&stage.stage_id);
        let mut evidence = run_stage(spec, env, stage).await;
        if let Some((kind, detail)) = spec.review.seed_drift(
            stage_seen_prompt,
            stage.seed.as_ref().map(|seed| seed.collection.as_str()),
            &evidence,
        ) {
            tracing::warn!(
                trial_id = %spec.trial_id,
                stage_id = %stage.stage_id,
                %detail,
                "pre-prompt seed stage drifted; voiding trial as infrastructure"
            );
            evidence.failure_kind = Some(kind);
            evidence.failure_detail = Some(detail);
            evidence.seed_drifted = true;
            evidence.provider_reason = None;
        }
        let mut summary = spec.review.summarize(&evidence);
        summary["usage"] =
            serde_json::to_value(usage_of(&evidence.inference_calls)).unwrap_or(Value::Null);
        spec.progress.stage_result(&stage.stage_id, summary);
        spec.progress.stage_ended(&stage.stage_id);
        let failed = evidence.failure_kind.is_some();
        stages.push(evidence);
        if failed {
            break;
        }
    }
    stages
}

#[derive(Clone, Copy)]
pub(super) struct StageEnv<'a> {
    pub(super) agent_did: &'a str,
    pub(super) cancel: &'a CancellationToken,
    pub(super) home: &'a EmbeddedHome,
    pub(super) runtime: &'a RunningRuntime,
    pub(super) locator: &'a TrialLocator,
    pub(super) scope: &'a TrialScopeHandle,
    pub(super) workspace: &'a Path,
    pub(super) ready: &'a watch::Receiver<Reconciled>,
    pub(super) fixture: Option<&'a FixtureServer>,
}

pub(super) async fn run_stage(
    spec: &TrialSpec,
    env: &StageEnv<'_>,
    stage: &StageSpec,
) -> StageEvidence {
    let StageEnv {
        home,
        locator,
        workspace,
        ..
    } = *env;
    let observed = submit_and_observe(spec, env, stage).await;
    let stated = stated_provider_reason_of_calls(&observed.stage_inference.inference_calls);
    let ended_by_backend =
        observed.parked_for_backend || stated.is_some_and(|stated| stated.ended_by_backend);
    let harness_verification = if matches!(
        observed.failure_kind,
        Some(OutcomeKind::Provider | OutcomeKind::Unknown)
    ) || ended_by_backend
    {
        match home.client_access(&spec.evaluator_did) {
            Ok(access) => {
                is_untouched_harness_inference(
                    &access,
                    &locator.trial_node_did,
                    &spec.inference,
                    &observed.stage_inference,
                )
                .await
            }
            Err(error) => Err(error),
        }
    } else {
        Ok(true)
    };
    let (outcome, failure_detail) = match harness_verification {
        Ok(harness_backend) => {
            let outcome = stage_outcome(
                harness_backend,
                ended_by_backend,
                observed.failure_kind,
                stated.map(|stated| stated.reason),
                observed.failed_fires.as_deref(),
            );
            let detail = if !harness_backend
                && outcome == Some((OutcomeKind::Runtime, None))
                && observed.failure_detail.is_none()
            {
                Some(
                    "inference failed on a subject-created or subject-modified inference configuration; graded as subject failure"
                        .to_owned(),
                )
            } else {
                observed.failure_detail
            };
            (outcome, detail)
        }
        Err(error) => {
            tracing::warn!(
                error = %format!("{error:#}"),
                trial_id = %spec.trial_id,
                stage_id = %stage.stage_id,
                "eval trial harness inference chain could not be verified"
            );
            (
                Some((OutcomeKind::Infrastructure, None)),
                Some(format!(
                    "the trial's harness inference configuration could not be verified: {error:#}"
                )),
            )
        }
    };
    StageEvidence {
        subject_agent: Some(super::super::super::subject_binding::SubjectAgent {
            slot: spec.agent_slot.clone(),
            agent_did: env.agent_did.to_owned(),
        }),
        stage_id: stage.stage_id.clone(),
        request_id: observed.request_id.clone(),
        terminal_state: observed.terminal_state,
        provider_reason: outcome.and_then(|(_, reason)| reason),
        failure_kind: outcome.map(|(kind, _)| kind),
        failure_detail,
        seed_drifted: false,
        messages: observed.evidence.messages,
        tool_calls: observed.evidence.tool_calls,
        inference_calls: observed.evidence.inference_calls,
        captures: match home.client_access(&spec.evaluator_did) {
            Ok(access) => {
                run_captures_with_access(
                    &access,
                    &locator.trial_node_did,
                    &locator.session_id,
                    workspace,
                    &stage.captures,
                    CaptureBindings {
                        subject: Some(&super::super::super::subject_binding::SubjectAgent {
                            slot: spec.agent_slot.clone(),
                            agent_did: env.agent_did.to_owned(),
                        }),
                        evaluator_did: Some(&spec.evaluator_did),
                        request_id: observed.request_id.as_deref(),
                        seed_doc_id: observed.seed_doc_id.as_deref(),
                        prior_runs: observed.prior_runs.as_ref(),
                        fixture: env.fixture,
                    },
                )
                .await
            }
            Err(error) => {
                tracing::warn!(%error, "eval captures have an invalid evaluator identity");
                Default::default()
            }
        },
        prods: observed.prods,
    }
}

struct ObservedStage {
    request_id: Option<String>,
    seed_doc_id: Option<String>,
    prior_runs: Option<std::collections::BTreeSet<String>>,
    prods: u32,
    terminal_state: Option<RequestLifecycleState>,
    failure_kind: Option<OutcomeKind>,
    failure_detail: Option<String>,
    parked_for_backend: bool,
    /// The fires recorded as failed since the stage began; `None` when the
    /// trigger record could not be read.
    failed_fires: Option<Vec<FireFailure>>,
    /// The stage's own request inference calls and identifiers, snapshotted
    /// before `extend_with_later_requests` appends follow-up session requests.
    stage_inference: StageInferenceSnapshot,
    evidence: RequestEvidence,
}

impl ObservedStage {
    fn unsubmitted() -> Self {
        Self {
            request_id: None,
            seed_doc_id: None,
            prior_runs: None,
            prods: 0,
            terminal_state: None,
            failure_kind: Some(OutcomeKind::Infrastructure),
            failure_detail: None,
            parked_for_backend: false,
            failed_fires: Some(Vec::new()),
            stage_inference: StageInferenceSnapshot::default(),
            evidence: RequestEvidence::default(),
        }
    }

    fn cancelled() -> Self {
        Self {
            failure_kind: Some(OutcomeKind::Runtime),
            ..Self::unsubmitted()
        }
    }
}

async fn observe_stage_terminal(
    node: &std::sync::Arc<EmbeddedNode>,
    access: &gents_store::config_client::ConfigAccess,
    cancel: &CancellationToken,
    runtime: &RunningRuntime,
    request_id: &str,
    remaining: Option<Duration>,
) -> (Result<TerminalObservation>, bool) {
    let watch_started = std::time::Instant::now();
    let stopped;
    let observed = nuclei::select! {
        observed = await_submitted_terminal_with_access(node, access, request_id, remaining, GRACE, &NoHook) => {
            stopped = false;
            observed
        }
        () = cancel.cancelled() => {
            stopped = true;
            interrupt_and_settle(node, access, request_id).await
        }
        // Nothing is left to settle the request; the request may have settled
        // within the same poll, so one last unbounded read first.
        () = runtime_exited(runtime) => {
            let row = poll_request_with_access(access, request_id).await.ok().flatten();
            let settled = row.and_then(|row| {
                let terminal_state = RequestLifecycleState::parse(row.lifecycle_state.as_deref()?)
                    .ok()
                    .filter(|state| state.is_terminal())?;
                Some(TerminalObservation {
                    terminal_state: Some(terminal_state),
                    session_id: row.session_id,
                    interrupted_on_deadline: false,
                    parked_for_backend: false,
                    elapsed: watch_started.elapsed(),
                })
            });
            stopped = settled.is_none();
            settled.ok_or_else(|| anyhow!("the trial runtime exited before the request settled"))
        }
    };
    (observed, stopped)
}

async fn submit_and_observe(
    spec: &TrialSpec,
    env: &StageEnv<'_>,
    stage: &StageSpec,
) -> ObservedStage {
    let StageEnv {
        cancel,
        home,
        runtime,
        locator,
        ..
    } = *env;
    let access = match home.client_access(&spec.evaluator_did) {
        Ok(access) => access,
        Err(error) => {
            tracing::warn!(%error, "eval stage has an invalid evaluator identity");
            return ObservedStage::unsubmitted();
        }
    };
    let stage_started = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Nanos, true);
    let deadline = stage.deadline_secs.map(Duration::from_secs);
    let started = Instant::now();
    let prior_runs = if stage
        .captures
        .iter()
        .any(|capture| matches!(capture, Capture::Runs { .. }))
    {
        match prior_runs(&access).await {
            Ok(prior) => Some(prior),
            Err(error) => {
                tracing::warn!(
                    error = %format!("{error:#}"),
                    trial_id = %spec.trial_id,
                    stage_id = %stage.stage_id,
                    "eval stage could not read the runs fired before it"
                );
                return ObservedStage::unsubmitted();
            }
        }
    } else {
        None
    };
    let submit = submit(spec, env, stage, deadline, started);
    // A cancel that lands between the request write and its return ends here
    // without interrupt_and_settle; the trial home is torn down with it.
    let submitted = nuclei::select! {
        biased;
        () = cancel.cancelled() => return ObservedStage::cancelled(),
        submitted = submit => submitted,
    };
    let (seed_doc_id, request_id, remaining) = match submitted {
        Ok((
            seed_doc_id,
            StageSubmission::Submitted {
                request_id,
                remaining,
            },
        )) => (seed_doc_id, request_id, remaining),
        Ok((seed_doc_id, StageSubmission::Skipped { already_quiet })) => {
            if let Some(doc_id) = seed_doc_id.as_deref() {
                env.scope.record_seed_doc(doc_id);
            }
            if stage.settle && !already_quiet && !runtime.handle.is_finished() {
                let budget = remaining_of(deadline, started);
                nuclei::select! {
                    biased;
                    () = cancel.cancelled() => {}
                    quiet = settle_trial(&access, env.scope, budget) => match quiet {
                        Ok(true) => {}
                        Ok(false) => tracing::warn!(
                            trial_id = %spec.trial_id,
                            stage_id = %stage.stage_id,
                            "eval stage deadline ended before the trial was quiet; capturing it with requests still running"
                        ),
                        Err(error) => tracing::warn!(
                            error = %format!("{error:#}"),
                            trial_id = %spec.trial_id,
                            stage_id = %stage.stage_id,
                            "eval stage could not observe the trial settling"
                        ),
                    },
                }
            }
            let (failed_fires, failure_detail) =
                fires_since(spec, &access, env.scope, stage, &stage_started, None).await;
            return ObservedStage {
                seed_doc_id,
                prior_runs,
                failure_kind: None,
                failure_detail,
                failed_fires,
                ..ObservedStage::unsubmitted()
            };
        }
        Ok((seed_doc_id, StageSubmission::Failed { kind, detail })) => {
            tracing::warn!(
                trial_id = %spec.trial_id,
                stage_id = %stage.stage_id,
                outcome = kind.as_str(),
                detail = detail.as_deref().unwrap_or_default(),
                "eval seed stage failed"
            );
            return ObservedStage {
                seed_doc_id,
                prior_runs,
                failure_kind: Some(kind),
                failure_detail: detail,
                ..ObservedStage::unsubmitted()
            };
        }
        Err(error) => {
            tracing::warn!(
                error = %format!("{error:#}"),
                trial_id = %spec.trial_id,
                stage_id = %stage.stage_id,
                "eval stage could not be submitted"
            );
            return ObservedStage {
                failure_detail: Some(format!("the stage could not be submitted: {error:#}")),
                ..ObservedStage::unsubmitted()
            };
        }
    };

    env.scope.record_stage_request(&request_id);
    if let Some(doc_id) = seed_doc_id.as_deref() {
        env.scope.record_seed_doc(doc_id);
    }

    let (observed, stopped) =
        observe_stage_terminal(&home.node, &access, cancel, runtime, &request_id, remaining).await;
    let observed = match observed {
        Ok(observed) => Some(observed),
        Err(error) => {
            tracing::warn!(
                error = %format!("{error:#}"),
                trial_id = %spec.trial_id,
                stage_id = %stage.stage_id,
                "eval stage could not be observed to a terminal state"
            );
            None
        }
    };

    let settling = stage.settle && !stopped && !runtime.handle.is_finished() && observed.is_some();
    if settling {
        let budget = remaining_of(deadline, started);
        nuclei::select! {
            biased;
            () = cancel.cancelled() => {}
            quiet = settle_trial(&access, env.scope, budget) => match quiet {
                Ok(true) => {}
                Ok(false) => tracing::warn!(
                    trial_id = %spec.trial_id,
                    stage_id = %stage.stage_id,
                    "eval stage deadline ended before the trial was quiet; capturing it with requests still running"
                ),
                Err(error) => tracing::warn!(
                    error = %format!("{error:#}"),
                    trial_id = %spec.trial_id,
                    stage_id = %stage.stage_id,
                    "eval stage could not observe the trial settling"
                ),
            },
        }
    }

    let (prods, prod_failed) = if settling {
        continue_until_done(spec, env, stage, deadline, started).await
    } else {
        (0, false)
    };

    let mut collected = true;
    let mut evidence = collect_request_evidence_with_access(&access, &request_id)
        .await
        .unwrap_or_else(|error| {
            tracing::warn!(
                error = %format!("{error:#}"),
                trial_id = %spec.trial_id,
                stage_id = %stage.stage_id,
                "eval stage evidence could not be collected"
            );
            collected = false;
            RequestEvidence::default()
        });
    // The stage's own request decides how the stage ended; later requests in
    // the session are what the subject did next, not a second verdict on it.
    let stage_inference = StageInferenceSnapshot::from_evidence(&evidence);
    let failure_kind = if prod_failed {
        Some(OutcomeKind::Infrastructure)
    } else {
        stage_failure_kind(observed.as_ref(), collected, stopped, &evidence)
    };
    if settling && collected {
        if let Err(error) = extend_with_later_requests(
            &access,
            &locator.trial_node_did,
            &locator.session_id,
            &request_id,
            &mut evidence,
        )
        .await
        {
            tracing::warn!(
                error = %format!("{error:#}"),
                trial_id = %spec.trial_id,
                stage_id = %stage.stage_id,
                "eval stage evidence of later session requests could not be collected"
            );
            return ObservedStage {
                request_id: Some(request_id),
                seed_doc_id,
                prior_runs,
                prods,
                terminal_state: observed
                    .as_ref()
                    .and_then(|observed| observed.terminal_state),
                failure_kind: Some(OutcomeKind::Infrastructure),
                failure_detail: None,
                parked_for_backend: false,
                failed_fires: Some(Vec::new()),
                stage_inference,
                evidence,
            };
        }
    }

    let (failed_fires, failure_detail) = fires_since(
        spec,
        &access,
        env.scope,
        stage,
        &stage_started,
        failure_kind,
    )
    .await;
    ObservedStage {
        request_id: Some(request_id),
        seed_doc_id,
        prior_runs,
        prods,
        terminal_state: observed
            .as_ref()
            .and_then(|observed| observed.terminal_state),
        failure_kind,
        failure_detail,
        parked_for_backend: observed
            .as_ref()
            .is_some_and(|observed| observed.parked_for_backend),
        failed_fires,
        stage_inference,
        evidence,
    }
}

/// Submits the stage's prompt, writes its seed document, or runs the harness
/// action its seed names.
async fn submit(
    spec: &TrialSpec,
    env: &StageEnv<'_>,
    stage: &StageSpec,
    deadline: Option<Duration>,
    started: Instant,
) -> Result<(Option<String>, StageSubmission)> {
    let Some(seed) = &stage.seed else {
        let request_id = uuid::Uuid::new_v4().to_string();
        await_session_goal_observation_ready(
            env.home,
            &spec.evaluator_did,
            env.locator,
            env.runtime,
            deadline,
        )
        .await?;
        env.scope.record_stage_request(&request_id);
        submit_stage(
            env.home,
            &spec.evaluator_did,
            env.locator,
            env.agent_did,
            stage,
            &request_id,
        )
        .await?;
        return Ok((
            None,
            StageSubmission::Submitted {
                request_id,
                remaining: remaining_of(deadline, started),
            },
        ));
    };
    if let Some(action) = StageAction::of_seed(&seed.collection, &seed.document)? {
        return super::action::run(spec, env, stage, &action).await;
    }
    let schema =
        super::install::resolve_seed_signing_schema(spec, env.home, &seed.collection).await?;
    let Seeded { doc_id, submission } = seed_and_await_fire(
        env.home,
        &spec.evaluator_did,
        env.scope,
        env.ready,
        env.runtime,
        stage,
        Some(&schema),
    )
    .await?;
    Ok((Some(doc_id), submission))
}

/// The trigger fires that failed since the stage began, with each Trigger's
/// recorded error, read only when the stage's own request did not fail; `None`
/// when the trigger record could not be read.
async fn fires_since(
    spec: &TrialSpec,
    access: &gents_store::config_client::ConfigAccess,
    scope: &TrialScopeHandle,
    stage: &StageSpec,
    stage_started: &str,
    request: Option<OutcomeKind>,
) -> (Option<Vec<FireFailure>>, Option<String>) {
    if request.is_some() {
        return (Some(Vec::new()), None);
    }
    let current = scope.snapshot();
    match failed_fires(access, &current, stage_started, None).await {
        Ok(fires) => {
            if let Some(detail) = &fires.detail {
                tracing::warn!(
                    trial_id = %spec.trial_id,
                    stage_id = %stage.stage_id,
                    detail = %detail,
                    "an eval trial trigger recorded a failed fire"
                );
            }
            (Some(fires.failures), fires.detail)
        }
        Err(error) => {
            tracing::warn!(
                error = %format!("{error:#}"),
                trial_id = %spec.trial_id,
                stage_id = %stage.stage_id,
                "eval trial trigger status could not be read"
            );
            (
                None,
                Some(format!("the trigger status could not be read: {error:#}")),
            )
        }
    }
}

async fn continue_until_done(
    spec: &TrialSpec,
    env: &StageEnv<'_>,
    stage: &StageSpec,
    deadline: Option<Duration>,
    started: Instant,
) -> (u32, bool) {
    let StageEnv {
        agent_did,
        cancel,
        home,
        runtime,
        locator,
        ..
    } = *env;
    let access = match home.client_access(&spec.evaluator_did) {
        Ok(access) => access,
        Err(error) => {
            tracing::warn!(%error, "eval continuation has an invalid evaluator identity");
            return (0, true);
        }
    };
    let Some(continuation) = &stage.continuation else {
        return (0, false);
    };
    let until = stage.captures.iter().find_map(|capture| match capture {
        Capture::Documents {
            name,
            collection,
            filter,
            fields,
            ..
        } if name == &continuation.until => Some((collection, filter, fields)),
        _ => None,
    });
    let Some((collection, filter, fields)) = until else {
        return (0, false);
    };
    let prod = StageSpec {
        prompt: continuation.prompt.clone(),
        ..stage.clone()
    };
    let mut prods = 0;
    while prods < continuation.max && !cancel.is_cancelled() {
        match capture_documents_with_access(
            &access,
            collection,
            filter,
            fields,
            &locator.trial_node_did,
        )
        .await
        {
            Ok(rows) if !rows.is_empty() => break,
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(
                    error = %format!("{error:#}"),
                    trial_id = %spec.trial_id,
                    "eval continuation could not read its until capture"
                );
                return (prods, true);
            }
        }
        let remaining = remaining_of(deadline, started);
        if remaining.is_some_and(|remaining| remaining.is_zero()) {
            break;
        }
        let request_id = uuid::Uuid::new_v4().to_string();
        let observed = nuclei::select! {
            biased;
            () = cancel.cancelled() => break,
            observed = await_session_goal_observation_ready(
                home,
                &spec.evaluator_did,
                locator,
                runtime,
                remaining,
            ) => observed,
        };
        if let Err(error) = observed {
            tracing::warn!(
                error = %format!("{error:#}"),
                trial_id = %spec.trial_id,
                "eval continuation could not observe session goal state"
            );
            return (prods, true);
        }
        let remaining = remaining_of(deadline, started);
        if remaining.is_some_and(|remaining| remaining.is_zero()) {
            break;
        }
        env.scope.record_stage_request(&request_id);
        if let Err(error) = submit_stage(
            home,
            &spec.evaluator_did,
            locator,
            agent_did,
            &prod,
            &request_id,
        )
        .await
        {
            tracing::warn!(
                error = %format!("{error:#}"),
                trial_id = %spec.trial_id,
                "eval continuation prod could not be submitted"
            );
            return (prods, true);
        }
        prods += 1;
        tracing::info!(target: "gents::eval", trial_id = %spec.trial_id, prods, "continuation prod sent");
        nuclei::select! {
            biased;
            () = cancel.cancelled() => break,
            _ = await_submitted_terminal_with_access(&home.node, &access, &request_id, remaining, GRACE, &NoHook) => {}
        }
        let remaining = remaining_of(deadline, started);
        nuclei::select! {
            biased;
            () = cancel.cancelled() => break,
            _ = settle_trial(&access, env.scope, remaining) => {}
        }
    }
    (prods, false)
}

pub(super) async fn runtime_exited(runtime: &RunningRuntime) {
    while !runtime.handle.is_finished() {
        nuclei::time::sleep(POLL).await;
    }
}

async fn interrupt_and_settle(
    node: &std::sync::Arc<EmbeddedNode>,
    access: &gents_store::config_client::ConfigAccess,
    request_id: &str,
) -> Result<TerminalObservation> {
    let row = poll_request_with_access(access, request_id)
        .await?
        .context("cancelled stage request is unavailable")?;
    gents_session::request::interrupt::interrupt_request_by_doc_id_with_access(
        access,
        row.doc_id
            .as_deref()
            .context("request has no physical identity")?,
        row.node_did
            .as_deref()
            .context("request has no node identity")?,
        row.requester_did.as_deref(),
    )
    .await
    .context("interrupting a cancelled stage")?;
    await_terminal_with_access(
        node,
        access,
        request_id,
        Some(Duration::ZERO),
        GRACE,
        &NoHook,
    )
    .await
}

#[cfg(test)]
mod tests;
