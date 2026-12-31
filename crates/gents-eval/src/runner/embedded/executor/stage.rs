use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use gents_protocol::request_lifecycle::RequestLifecycleState;
use nuclei::sync::CancellationToken;
use serde_json::Value;

use super::capture::runs::prior_runs;
use super::capture::{
    capture_documents_with_access, capture_nodes, run_captures_on_cluster, CaptureBindings,
    NodeBindings,
};
use super::cluster_tokens::{expand_cluster_tokens, expand_cluster_tokens_in};
use super::evidence::usage_of;
use super::outcome::{
    failed_fires, is_untouched_harness_inference, stage_failure_kind, stage_outcome,
    stated_provider_reason_of_calls, FireFailure, StageInferenceSnapshot,
};
use super::scope::TrialScopeHandle;
use super::settle::{
    extend_with_later_requests, remaining_of, settle_trial, SettlingNode, OBSERVATION_GRACE,
};
use super::submit::{
    await_event_sources, await_session_goal_observation_ready, seed_and_await_fire_ready,
    submit_stage, FireWait, StageSubmission,
};
use crate::runner::cluster::{EvalCluster, NodeHandle, StageBindingStore, TenantHandle};
use crate::runner::embedded::observe::{
    await_submitted_terminal_with_access, await_terminal_with_access,
    collect_request_evidence_with_access, poll_request_with_access, NoHook, RequestEvidence,
    TerminalObservation,
};
use crate::runner::executor::{Capture, StageEvidence, StageSpec, TrialLocator, TrialSpec};
use crate::runner::harness::{server::FixtureServer, StageAction};
use crate::runner::subject_binding::SubjectAgent;
use crate::OutcomeKind;

/// The runs each cluster node had fired before a stage began, by node index.
type PriorRuns = std::collections::BTreeMap<usize, std::collections::BTreeSet<String>>;

pub(super) async fn run_stages(spec: &TrialSpec, env: &StageEnv<'_>) -> Vec<StageEvidence> {
    let mut stages = Vec::new();
    let mut root_grants = std::collections::BTreeSet::new();
    let mut seen_prompt_stage = false;
    for authored in &spec.stages {
        let granted = match env
            .cluster
            .resolve_index(authored.node)
            .map_err(anyhow::Error::from)
            .and_then(|index| env.on_node(index))
        {
            Ok(on) => {
                super::root_grants::grant_pending_root_readers(
                    on.access,
                    on.scope,
                    env.tenant.workspace_root(),
                    &mut root_grants,
                )
                .await
            }
            Err(error) => Err(error),
        };
        if let Err(error) = granted {
            tracing::warn!(error = %gents_protocol::error_chain::ErrorChain(error.as_ref()), "the trial User could not grant pending root readers");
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
                        cancelled: false,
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
        let mut evidence = run_stage(spec, env, stage, stage_seen_prompt).await;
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
        spec.partial_evidence.push_stage(evidence.clone());
        if let Some(bindings) = env.bindings {
            bindings
                .record_finished_async(
                    &stage.stage_id,
                    evidence.terminal_state.map(|state| state.as_str()),
                    evidence.failure_kind.map(OutcomeKind::as_str),
                )
                .await;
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
    pub(super) peer_agent_dids: &'a [String],
    pub(super) cancel: &'a CancellationToken,
    pub(super) cluster: &'a EvalCluster,
    pub(super) tenant: &'a TenantHandle,
    pub(super) pooled_wave_concurrency: Option<usize>,
    pub(super) locator: &'a TrialLocator,
    /// One per cluster node, in node order.
    pub(super) scopes: &'a [TrialScopeHandle],
    pub(super) fixture: Option<&'a FixtureServer>,
    pub(super) bindings: Option<&'a StageBindingStore>,
    pub(super) settle_quiet: Duration,
}

/// What a stage reaches of the cluster node it runs on.
#[derive(Clone, Copy)]
pub(super) struct OnNode<'a> {
    pub(super) index: usize,
    pub(super) node: &'a NodeHandle,
    pub(super) access: &'a gents_store::config_client::ConfigAccess,
    pub(super) scope: &'a TrialScopeHandle,
    pub(super) agent_did: &'a str,
}

impl<'a> StageEnv<'a> {
    pub(super) fn agent_did_for_node(&self, node_index: usize) -> Result<&'a str> {
        match node_index.checked_sub(1) {
            None => Ok(self.agent_did),
            Some(peer) => self
                .peer_agent_dids
                .get(peer)
                .map(String::as_str)
                .with_context(|| format!("the trial installed no subject on node {node_index}")),
        }
    }

    pub(super) fn scope_for_node(&self, node_index: usize) -> Result<&'a TrialScopeHandle> {
        self.scopes
            .get(node_index)
            .with_context(|| format!("the trial holds no scope for node {node_index}"))
    }

    pub(super) fn on_node(&self, index: usize) -> Result<OnNode<'a>> {
        Ok(OnNode {
            index,
            node: self.cluster.node(index)?,
            access: self.tenant.access(index)?,
            scope: self.scope_for_node(index)?,
            agent_did: self.agent_did_for_node(index)?,
        })
    }

    /// Every node of the cluster, which settle together.
    fn settling(&self) -> Result<Vec<SettlingNode<'a>>> {
        (0..self.cluster.len())
            .map(|index| {
                Ok(SettlingNode {
                    node: self.cluster.node(index)?,
                    access: self.tenant.access(index)?,
                    scope: self.scope_for_node(index)?,
                })
            })
            .collect()
    }

    fn subjects(&self, slot: &str) -> Result<Vec<SubjectAgent>> {
        (0..self.cluster.len())
            .map(|index| {
                Ok(SubjectAgent {
                    slot: slot.to_owned(),
                    agent_did: self.agent_did_for_node(index)?.to_owned(),
                })
            })
            .collect()
    }

    /// The runs fired so far on every node a `runs` capture of `captures`
    /// reads, a capture that names no node reading `node_index`.
    async fn prior_runs(&self, captures: &[Capture], node_index: usize) -> Result<PriorRuns> {
        let mut prior = PriorRuns::new();
        for capture in captures {
            if !matches!(capture, Capture::Runs { .. }) {
                continue;
            }
            for index in capture_nodes(self.cluster, capture, node_index)? {
                if let std::collections::btree_map::Entry::Vacant(unread) = prior.entry(index) {
                    unread.insert(prior_runs(self.tenant.access(index)?).await?);
                }
            }
        }
        Ok(prior)
    }
}

/// `stage` as it runs on the node at `node_did`: cluster tokens in its
/// prompts and seed bound, and on a cluster of two or more nodes `$trial` in
/// its prompts. A single-node stage keeps a literal `$trial` in its prompt.
fn bound_to_cluster(stage: &StageSpec, cluster: &EvalCluster, node_did: &str) -> StageSpec {
    let prompt = |text: &str| {
        let bound = expand_cluster_tokens(text, cluster);
        if cluster.len() > 1 {
            bound.replace("$trial", node_did)
        } else {
            bound
        }
    };
    let mut bound = stage.clone();
    bound.prompt = prompt(&stage.prompt);
    if let Some(continuation) = &mut bound.continuation {
        continuation.prompt = prompt(&continuation.prompt);
    }
    if let Some(seed) = &mut bound.seed {
        seed.document = expand_cluster_tokens_in(&seed.document, cluster);
    }
    bound
}

fn unavailable(
    spec: &TrialSpec,
    env: &StageEnv<'_>,
    stage: &StageSpec,
    detail: String,
) -> StageEvidence {
    StageEvidence {
        subject_agent: Some(SubjectAgent {
            slot: spec.agent_slot.clone(),
            agent_did: env.agent_did.to_owned(),
        }),
        stage_id: stage.stage_id.clone(),
        request_id: None,
        terminal_state: None,
        failure_kind: Some(OutcomeKind::Infrastructure),
        failure_detail: Some(detail),
        seed_drifted: false,
        cancelled: false,
        provider_reason: None,
        messages: Vec::new(),
        tool_calls: Vec::new(),
        inference_calls: Vec::new(),
        captures: Default::default(),
        prods: 0,
    }
}

pub(super) async fn run_stage(
    spec: &TrialSpec,
    env: &StageEnv<'_>,
    stage: &StageSpec,
    seen_prompt_stage: bool,
) -> StageEvidence {
    let node_index = match env.cluster.resolve_index(stage.node) {
        Ok(index) => index,
        Err(error) => return unavailable(spec, env, stage, error.to_string()),
    };
    let (on, subjects) = match env
        .on_node(node_index)
        .and_then(|on| Ok((on, env.subjects(&spec.agent_slot)?)))
    {
        Ok(resolved) => resolved,
        Err(error) => {
            return unavailable(
                spec,
                env,
                stage,
                format!("cluster node {node_index} is unavailable: {error:#}"),
            )
        }
    };
    let OnNode { node, access, .. } = on;
    let stage = &bound_to_cluster(stage, env.cluster, node.did());
    let observed = submit_and_observe(spec, env, stage, on, seen_prompt_stage).await;
    let stated = stated_provider_reason_of_calls(&observed.stage_inference.inference_calls);
    let ended_by_backend =
        observed.parked_for_backend || stated.is_some_and(|stated| stated.ended_by_backend);
    let harness_verification = if matches!(
        observed.failure_kind,
        Some(OutcomeKind::Provider | OutcomeKind::Unknown)
    ) || ended_by_backend
    {
        is_untouched_harness_inference(
            access,
            node.did(),
            env.tenant.tenant_id(),
            env.pooled_wave_concurrency,
            &spec.inference,
            &observed.stage_inference,
        )
        .await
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
    let cancelled = stage_cancelled(
        observed.cancelled_by_token,
        observed.cancelled_in_settle,
        outcome,
    );
    StageEvidence {
        subject_agent: Some(SubjectAgent {
            slot: spec.agent_slot.clone(),
            agent_did: on.agent_did.to_owned(),
        }),
        stage_id: stage.stage_id.clone(),
        request_id: observed.request_id.clone(),
        terminal_state: observed.terminal_state,
        provider_reason: outcome.and_then(|(_, reason)| reason),
        failure_kind: outcome.map(|(kind, _)| kind),
        failure_detail,
        seed_drifted: false,
        cancelled,
        messages: observed.evidence.messages,
        tool_calls: observed.evidence.tool_calls,
        inference_calls: observed.evidence.inference_calls,
        captures: run_captures_on_cluster(
            env.cluster,
            env.tenant,
            node_index,
            &env.locator.session_id,
            &stage.captures,
            NodeBindings {
                subjects: &subjects,
                prior_runs: Some(&observed.prior_runs),
            },
            CaptureBindings {
                subject: None,
                evaluator_did: Some(&spec.evaluator_did),
                request_id: observed.request_id.as_deref(),
                seed_doc_id: observed.seed_doc_id.as_deref(),
                prior_runs: None,
                fixture: env.fixture,
            },
        )
        .await,
        prods: observed.prods,
    }
}

pub(super) fn stage_cancelled(
    cancelled_by_token: bool,
    cancelled_in_settle: bool,
    outcome: Option<(OutcomeKind, Option<crate::ProviderReason>)>,
) -> bool {
    let stage_decided_subject_failure = outcome
        .is_some_and(|(kind, reason)| crate::classify(kind, reason) == crate::EvidenceClass::Fail);
    cancelled_by_token || (cancelled_in_settle && !stage_decided_subject_failure)
}

struct ObservedStage {
    request_id: Option<String>,
    seed_doc_id: Option<String>,
    prior_runs: PriorRuns,
    prods: u32,
    terminal_state: Option<RequestLifecycleState>,
    failure_kind: Option<OutcomeKind>,
    failure_detail: Option<String>,
    cancelled_by_token: bool,
    cancelled_in_settle: bool,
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
            prior_runs: PriorRuns::new(),
            prods: 0,
            terminal_state: None,
            failure_kind: Some(OutcomeKind::Infrastructure),
            failure_detail: None,
            cancelled_by_token: false,
            cancelled_in_settle: false,
            parked_for_backend: false,
            failed_fires: Some(Vec::new()),
            stage_inference: StageInferenceSnapshot::default(),
            evidence: RequestEvidence::default(),
        }
    }

    fn cancelled() -> Self {
        Self {
            failure_kind: Some(OutcomeKind::Runtime),
            cancelled_by_token: true,
            ..Self::unsubmitted()
        }
    }
}

async fn observe_stage_terminal(
    access: &gents_store::config_client::ConfigAccess,
    cancel: &CancellationToken,
    node: &NodeHandle,
    request_id: &str,
    remaining: Option<Duration>,
) -> (Result<TerminalObservation>, bool, bool) {
    let watch_started = std::time::Instant::now();
    let stopped;
    let cancelled_by_token;
    let observed = nuclei::select! {
        biased;
        observed = await_submitted_terminal_with_access(access, request_id, remaining, OBSERVATION_GRACE, &NoHook) => {
            stopped = false;
            cancelled_by_token = false;
            observed
        }
        () = cancel.cancelled() => {
            match interrupt_and_settle(access, request_id).await {
                Ok((obs, already_settled)) => {
                    stopped = !already_settled;
                    cancelled_by_token = !already_settled;
                    Ok(obs)
                }
                Err(error) => {
                    stopped = true;
                    cancelled_by_token = true;
                    Err(error)
                }
            }
        }
        // Nothing is left to settle the request; the request may have settled
        // within the same poll, so one last unbounded read first.
        () = node.wait_exited() => {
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
            cancelled_by_token = false;
            settled.ok_or_else(|| anyhow!("the trial runtime exited before the request settled"))
        }
    };
    (observed, stopped, cancelled_by_token)
}

async fn submit_and_observe(
    spec: &TrialSpec,
    env: &StageEnv<'_>,
    stage: &StageSpec,
    on: OnNode<'_>,
    seen_prompt_stage: bool,
) -> ObservedStage {
    let StageEnv {
        cancel,
        locator,
        settle_quiet,
        ..
    } = *env;
    let OnNode {
        index: node_index,
        node,
        access,
        scope,
        ..
    } = on;
    let stage_started = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Nanos, true);
    let deadline = stage.deadline_secs.map(Duration::from_secs);
    let started = Instant::now();
    let prior_runs = match env.prior_runs(&stage.captures, node_index).await {
        Ok(prior) => prior,
        Err(error) => {
            tracing::warn!(
                error = %format!("{error:#}"),
                trial_id = %spec.trial_id,
                stage_id = %stage.stage_id,
                "eval stage could not read the runs fired before it"
            );
            return ObservedStage {
                failure_detail: Some(format!(
                    "the runs fired before the stage could not be read: {error:#}"
                )),
                ..ObservedStage::unsubmitted()
            };
        }
    };
    let settling_nodes = match env.settling() {
        Ok(nodes) => nodes,
        Err(error) => {
            return ObservedStage {
                failure_detail: Some(format!("the trial cluster cannot be observed: {error:#}")),
                ..ObservedStage::unsubmitted()
            };
        }
    };
    let submit = submit(StageSubmitArgs {
        spec,
        env,
        on,
        stage,
        seen_prompt_stage,
        deadline,
        started,
    });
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
                scope.record_seed_doc(doc_id);
            }
            if let Some(bindings) = env.bindings {
                bindings
                    .record_submitted_async(
                        &stage.stage_id,
                        node_index,
                        node.did(),
                        None,
                        seed_doc_id.as_deref(),
                    )
                    .await;
            }
            let mut cancelled_in_settle = false;
            let mut settle_failure = None;
            if stage.settle && !already_quiet && node.is_running() {
                let budget = remaining_of(deadline, started);
                nuclei::select! {
                    biased;
                    () = cancel.cancelled() => {
                        cancelled_in_settle = true;
                    }
                    () = node.wait_exited() => {}
                    quiet = settle_trial(&settling_nodes, settle_quiet, budget) => {
                        settle_failure = unsettled(spec, stage, quiet);
                    }
                }
            }
            let (failed_fires, failure_detail) =
                fires_since(spec, access, scope, stage, &stage_started, None).await;
            return ObservedStage {
                seed_doc_id,
                prior_runs,
                failure_kind: settle_failure
                    .is_some()
                    .then_some(OutcomeKind::Infrastructure),
                failure_detail: settle_failure.or(failure_detail),
                cancelled_in_settle,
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

    scope.record_stage_request(&request_id);
    if let Some(doc_id) = seed_doc_id.as_deref() {
        scope.record_seed_doc(doc_id);
    }
    if let Some(bindings) = env.bindings {
        bindings.record_submitted(
            &stage.stage_id,
            node_index,
            node.did(),
            Some(&request_id),
            seed_doc_id.as_deref(),
        );
    }

    let (observed, stopped, cancelled_by_token) =
        observe_stage_terminal(access, cancel, node, &request_id, remaining).await;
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

    let settling = stage.settle && !stopped && node.is_running() && observed.is_some();
    let mut cancelled_in_settle = false;
    let mut settle_failure = None;
    if settling {
        let budget = remaining_of(deadline, started);
        nuclei::select! {
            biased;
            () = cancel.cancelled() => {
                cancelled_in_settle = true;
            }
            () = node.wait_exited() => {}
            quiet = settle_trial(&settling_nodes, settle_quiet, budget) => {
                settle_failure = unsettled(spec, stage, quiet);
            }
        }
    }

    let (prods, prod_failure, cancelled_in_continue) =
        if settling && settle_failure.is_none() && !cancelled_in_settle && !cancel.is_cancelled() {
            continue_until_done(spec, env, on, &settling_nodes, stage, deadline, started).await
        } else {
            (0, settle_failure, false)
        };
    cancelled_in_settle |= cancelled_in_continue;

    let mut collected = true;
    let mut evidence = collect_request_evidence_with_access(access, &request_id)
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
    let failure_kind = if prod_failure.is_some() {
        Some(OutcomeKind::Infrastructure)
    } else {
        stage_failure_kind(observed.as_ref(), collected, stopped, &evidence)
    };
    if settling && collected {
        if let Err(error) = extend_with_later_requests(
            access,
            node.did(),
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
                failure_detail: prod_failure.or_else(|| {
                    Some(format!(
                        "eval stage evidence of later session requests could not be collected: {error:#}"
                    ))
                }),
                cancelled_by_token,
                cancelled_in_settle,
                parked_for_backend: false,
                failed_fires: Some(Vec::new()),
                stage_inference,
                evidence,
            };
        }
    }

    let (failed_fires, fire_failure_detail) =
        fires_since(spec, access, scope, stage, &stage_started, failure_kind).await;
    let failure_detail = prod_failure.or(fire_failure_detail);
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
        cancelled_by_token,
        cancelled_in_settle,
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
struct StageSubmitArgs<'a> {
    spec: &'a TrialSpec,
    env: &'a StageEnv<'a>,
    on: OnNode<'a>,
    stage: &'a StageSpec,
    seen_prompt_stage: bool,
    deadline: Option<Duration>,
    started: Instant,
}

async fn submit(args: StageSubmitArgs<'_>) -> Result<(Option<String>, StageSubmission)> {
    let StageSubmitArgs {
        spec,
        env,
        on,
        stage,
        seen_prompt_stage,
        deadline,
        started,
    } = args;
    let OnNode {
        index: node_index,
        node,
        access,
        scope,
        agent_did: stage_agent_did,
    } = on;
    let Some(seed) = &stage.seed else {
        let request_id = uuid::Uuid::new_v4().to_string();
        await_session_goal_observation_ready(
            access,
            env.tenant.user_identity(),
            node,
            &env.locator.session_id,
            deadline,
        )
        .await?;
        scope.record_stage_request(&request_id);
        if let Some(bindings) = env.bindings {
            bindings
                .record_submitted_async(
                    &stage.stage_id,
                    node_index,
                    node.did(),
                    Some(&request_id),
                    None,
                )
                .await;
        }
        submit_stage(
            access,
            env.tenant.user_identity(),
            node.did(),
            &env.locator.session_id,
            stage_agent_did,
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
    let action = StageAction::of_seed(&seed.collection, &seed.document)?;
    await_event_sources(node).await?;
    if let Some(action) = action {
        let since = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Nanos, true);
        let wait = FireWait {
            node,
            access,
            scope,
            stage,
            since: &since,
            quiet_for: env.settle_quiet,
        };
        return super::action::run(spec, &wait, &action, seen_prompt_stage).await;
    }
    let bound_document =
        super::install::bind_fixture_actors(&seed.document, node.did(), &spec.evaluator_did);
    let schema = match super::install::resolve_seed_signing_schema(
        spec,
        access,
        &seed.collection,
        &bound_document,
        seen_prompt_stage,
    )
    .await?
    {
        super::install::SeedSigningSchema::Target(schema) => schema,
        super::install::SeedSigningSchema::Incompatible(detail) => {
            return Ok((
                None,
                StageSubmission::Failed {
                    kind: super::install::seed_schema_incompatible_outcome(seen_prompt_stage),
                    detail: Some(detail),
                },
            ));
        }
        super::install::SeedSigningSchema::Unauthored(detail) => anyhow::bail!("{detail}"),
    };
    let since = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Nanos, true);
    seed_and_await_fire_ready(
        &FireWait {
            node,
            access,
            scope,
            stage,
            since: &since,
            quiet_for: env.settle_quiet,
        },
        &spec.evaluator_did,
        Some(&schema),
        seen_prompt_stage,
    )
    .await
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
    on: OnNode<'_>,
    settling_nodes: &[SettlingNode<'_>],
    stage: &StageSpec,
    deadline: Option<Duration>,
    started: Instant,
) -> (u32, Option<String>, bool) {
    let StageEnv {
        cancel, locator, ..
    } = *env;
    let OnNode {
        index: node_index,
        node,
        access,
        scope,
        agent_did,
    } = on;
    let Some(continuation) = &stage.continuation else {
        return (0, None, false);
    };
    let until = stage.captures.iter().find_map(|capture| match capture {
        Capture::Documents {
            name,
            collection,
            filter,
            fields,
            ..
        } if name == &continuation.until => Some((capture, collection, filter, fields)),
        _ => None,
    });
    let Some((until, collection, filter, fields)) = until else {
        return (0, None, false);
    };
    let unreadable = |error: anyhow::Error| {
        tracing::warn!(
            error = %format!("{error:#}"),
            trial_id = %spec.trial_id,
            "eval continuation could not read its until capture"
        );
        format!(
            "eval continuation could not read its until capture {:?}: {error:#}",
            continuation.until
        )
    };
    let until_nodes = capture_nodes(env.cluster, until, node_index)
        .map_err(anyhow::Error::from)
        .and_then(|indexes| {
            indexes
                .into_iter()
                .map(|index| Ok((env.cluster.node(index)?, env.tenant.access(index)?)))
                .collect::<Result<Vec<_>>>()
        });
    let until_nodes = match until_nodes {
        Ok(nodes) => nodes,
        Err(error) => return (0, Some(unreadable(error)), false),
    };
    let filter = &expand_cluster_tokens_in(filter, env.cluster);
    let prod = StageSpec {
        prompt: continuation.prompt.clone(),
        ..stage.clone()
    };
    let mut prods = 0;
    let mut cancelled = false;
    while prods < continuation.max {
        let mut held = false;
        for (until_node, until_access) in &until_nodes {
            match capture_documents_with_access(
                until_access,
                collection,
                filter,
                fields,
                until_node.did(),
            )
            .await
            {
                Ok(rows) => held |= !rows.is_empty(),
                Err(error) => return (prods, Some(unreadable(error)), false),
            }
        }
        if held {
            break;
        }
        if cancel.is_cancelled() {
            cancelled = true;
            break;
        }
        let remaining = remaining_of(deadline, started);
        if remaining.is_some_and(|remaining| remaining.is_zero()) {
            break;
        }
        let request_id = uuid::Uuid::new_v4().to_string();
        let observed = nuclei::select! {
            biased;
            () = cancel.cancelled() => {
                cancelled = true;
                break;
            }
            observed = await_session_goal_observation_ready(
                access,
                env.tenant.user_identity(),
                node,
                &locator.session_id,
                remaining,
            ) => observed,
        };
        if let Err(error) = observed {
            let detail =
                format!("eval continuation could not observe session goal state: {error:#}");
            tracing::warn!(
                error = %format!("{error:#}"),
                trial_id = %spec.trial_id,
                "eval continuation could not observe session goal state"
            );
            return (prods, Some(detail), false);
        }
        let remaining = remaining_of(deadline, started);
        if remaining.is_some_and(|remaining| remaining.is_zero()) {
            break;
        }
        scope.record_stage_request(&request_id);
        if let Err(error) = submit_stage(
            access,
            env.tenant.user_identity(),
            node.did(),
            &locator.session_id,
            agent_did,
            &prod,
            &request_id,
        )
        .await
        {
            let detail = format!("eval continuation prod could not be submitted: {error:#}");
            tracing::warn!(
                error = %format!("{error:#}"),
                trial_id = %spec.trial_id,
                "eval continuation prod could not be submitted"
            );
            return (prods, Some(detail), false);
        }
        prods += 1;
        tracing::info!(target: "gents::eval", trial_id = %spec.trial_id, prods, "continuation prod sent");
        nuclei::select! {
            biased;
            () = cancel.cancelled() => {
                cancelled = true;
                break;
            }
            _ = await_submitted_terminal_with_access(access, &request_id, remaining, OBSERVATION_GRACE, &NoHook) => {}
        }
        let remaining = remaining_of(deadline, started);
        nuclei::select! {
            biased;
            () = cancel.cancelled() => {
                cancelled = true;
                break;
            }
            () = node.wait_exited() => break,
            quiet = settle_trial(settling_nodes, env.settle_quiet, remaining) => {
                if let Some(detail) = unsettled(spec, stage, quiet) {
                    return (prods, Some(detail), false);
                }
            }
        }
    }
    (prods, None, cancelled)
}

/// Why a settle that did not observe the cluster fails its stage; a settle the
/// stage deadline ended is captured with its requests still running.
fn unsettled(spec: &TrialSpec, stage: &StageSpec, quiet: Result<bool>) -> Option<String> {
    match quiet {
        Ok(true) => None,
        Ok(false) => {
            tracing::warn!(
                trial_id = %spec.trial_id,
                stage_id = %stage.stage_id,
                "eval stage deadline ended before the trial was quiet; capturing it with requests still running"
            );
            None
        }
        Err(error) => {
            tracing::warn!(
                error = %format!("{error:#}"),
                trial_id = %spec.trial_id,
                stage_id = %stage.stage_id,
                "eval stage could not observe the trial settling"
            );
            Some(format!(
                "the trial could not be observed settling: {error:#}"
            ))
        }
    }
}

async fn interrupt_and_settle(
    access: &gents_store::config_client::ConfigAccess,
    request_id: &str,
) -> Result<(TerminalObservation, bool)> {
    let row = poll_request_with_access(access, request_id)
        .await?
        .context("cancelled stage request is unavailable")?;
    let disposition = gents_session::request::interrupt::interrupt_request_by_doc_id_with_access(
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
    let already_settled = matches!(
        disposition,
        gents_session::request::interrupt::RequestInterrupt::Settled
    );
    let observed = await_terminal_with_access(
        access,
        request_id,
        Some(Duration::ZERO),
        OBSERVATION_GRACE,
        &NoHook,
    )
    .await?;
    Ok((observed, already_settled))
}

#[cfg(test)]
mod tests;
