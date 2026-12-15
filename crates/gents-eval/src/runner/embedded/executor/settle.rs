use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use anyhow::Result;
use gents_protocol::request_lifecycle::RequestLifecycleState;
use serde::{Deserialize, Serialize};

use super::evidence::session_requests_with_access;
use super::scope::{non_empty, resolve_trial_requests, RequestRow, TrialScope, TrialScopeHandle};
use crate::runner::embedded::observe::RequestEvidence;
use gents_store::config_client::ConfigAccess;

/// How long every request must stay terminal before the trial counts as quiet:
/// a trigger fire, a queued delivery or a goal continuation writes its request
/// a moment after the document that causes it.
pub(crate) const SETTLE_QUIET: Duration = Duration::from_secs(60);

const SETTLE_POLL: Duration = Duration::from_secs(2);

/// Lean `Eval.TargetAgentAvailability`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum TargetAgentAvailability {
    Enabled,
    DisabledOrMissing,
    Unknown,
}

/// Lean `Eval.QuiescenceRequestState`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum QuiescenceRequestState {
    WorkspaceBindingPending,
    Pending,
    Claimed,
    Processing,
    WaitingForBackend,
    ResumingBackend,
    Completed,
    Failed,
    Superseded,
    Dead,
    Interrupted,
    Unparsed,
}

impl QuiescenceRequestState {
    fn from_wire(raw: Option<&str>) -> Self {
        match raw.and_then(|state| RequestLifecycleState::parse(state).ok()) {
            Some(RequestLifecycleState::WorkspaceBindingPending) => Self::WorkspaceBindingPending,
            Some(RequestLifecycleState::Pending) => Self::Pending,
            Some(RequestLifecycleState::Claimed) => Self::Claimed,
            Some(RequestLifecycleState::Processing) => Self::Processing,
            Some(RequestLifecycleState::WaitingForBackend) => Self::WaitingForBackend,
            Some(RequestLifecycleState::ResumingBackend) => Self::ResumingBackend,
            Some(RequestLifecycleState::Completed) => Self::Completed,
            Some(RequestLifecycleState::Failed) => Self::Failed,
            Some(RequestLifecycleState::Superseded) => Self::Superseded,
            Some(RequestLifecycleState::Dead) => Self::Dead,
            Some(RequestLifecycleState::Interrupted) => Self::Interrupted,
            None => Self::Unparsed,
        }
    }
}

/// Lean `Eval.requestBlocksQuiescence`.
pub(super) fn request_blocks_quiescence(
    state: QuiescenceRequestState,
    target_agent: TargetAgentAvailability,
) -> bool {
    match state {
        QuiescenceRequestState::Completed
        | QuiescenceRequestState::Failed
        | QuiescenceRequestState::Superseded
        | QuiescenceRequestState::Dead
        | QuiescenceRequestState::Interrupted => false,
        QuiescenceRequestState::WorkspaceBindingPending | QuiescenceRequestState::Pending => {
            target_agent != TargetAgentAvailability::DisabledOrMissing
        }
        QuiescenceRequestState::Claimed
        | QuiescenceRequestState::Processing
        | QuiescenceRequestState::WaitingForBackend
        | QuiescenceRequestState::ResumingBackend
        | QuiescenceRequestState::Unparsed => true,
    }
}

fn target_agent_availability(
    scope: &TrialScope,
    enabled_agent_dids: &BTreeSet<String>,
    row: &RequestRow,
) -> TargetAgentAvailability {
    if non_empty(&row.node_did) != Some(scope.node_did.as_str()) {
        return TargetAgentAvailability::Unknown;
    }
    match non_empty(&row.agent_did) {
        None => TargetAgentAvailability::Unknown,
        Some(agent_did) if enabled_agent_dids.contains(agent_did) => {
            TargetAgentAvailability::Enabled
        }
        Some(_) => TargetAgentAvailability::DisabledOrMissing,
    }
}

/// What is left of an opt-in stage deadline; absent means unbounded.
pub(super) fn remaining_of(deadline: Option<Duration>, started: Instant) -> Option<Duration> {
    deadline.map(|deadline| deadline.saturating_sub(started.elapsed()))
}

/// Whether the trial has been quiet for [`SETTLE_QUIET`]: every claimable or
/// in-flight trial request is terminal, and no trial request was added, across
/// consecutive observations.
#[derive(Debug, Default)]
pub(super) struct Quiet {
    since: Option<(Instant, usize)>,
}

impl Quiet {
    pub(super) fn observe(&mut self, counts: (usize, usize), now: Instant) -> bool {
        self.observe_for(counts, now, SETTLE_QUIET)
    }

    pub(super) fn observe_for(
        &mut self,
        (total, running): (usize, usize),
        now: Instant,
        quiet_for: Duration,
    ) -> bool {
        self.since = match self.since {
            Some((since, seen)) if running == 0 && seen == total => Some((since, seen)),
            _ if running == 0 => Some((now, total)),
            _ => None,
        };
        self.since
            .is_some_and(|(since, _)| now.duration_since(since) >= quiet_for)
    }
}

/// Absent `budget` waits until the trial is quiet.
pub(super) async fn settle_trial(
    access: &ConfigAccess,
    scope: &TrialScopeHandle,
    budget: Option<Duration>,
) -> Result<bool> {
    settle_trial_with_quiet(access, scope, SETTLE_QUIET, budget).await
}

pub(super) async fn settle_trial_with_quiet(
    access: &ConfigAccess,
    scope: &TrialScopeHandle,
    quiet_for: Duration,
    budget: Option<Duration>,
) -> Result<bool> {
    let started = Instant::now();
    let mut quiet = Quiet::default();
    loop {
        let current = scope.snapshot();
        if quiet.observe_for(
            request_counts(access, &current).await?,
            Instant::now(),
            quiet_for,
        ) {
            return Ok(true);
        }
        let left = remaining_of(budget, started);
        if left.is_some_and(|left| left.is_zero()) {
            return Ok(false);
        }
        nuclei::time::sleep(left.map_or(SETTLE_POLL, |left| SETTLE_POLL.min(left))).await;
    }
}

/// Every request causally belonging to `scope` visible through `access`, and
/// how many of them still block quiescence (Lean `Eval.requestBlocksQuiescence`).
pub(super) async fn request_counts(
    access: &ConfigAccess,
    scope: &TrialScope,
) -> Result<(usize, usize)> {
    let set = resolve_trial_requests(access, scope).await?;
    let running = set
        .requests
        .iter()
        .filter(|row| {
            let state = QuiescenceRequestState::from_wire(row.lifecycle_state.as_deref());
            let target = target_agent_availability(scope, &set.enabled_agent_dids, row);
            request_blocks_quiescence(state, target)
        })
        .count();
    Ok((set.requests.len(), running))
}

pub(super) async fn extend_with_later_requests(
    access: &ConfigAccess,
    node_did: &str,
    session_id: &str,
    request_id: &str,
    evidence: &mut RequestEvidence,
) -> Result<()> {
    let requests = session_requests_with_access(access, node_did, session_id).await?;
    let later = requests
        .iter()
        .skip_while(|request| request.request_id != request_id)
        .skip(1);
    for request in later {
        let more = crate::runner::embedded::observe::collect_request_evidence_with_access(
            access,
            &request.request_id,
        )
        .await?;
        evidence.messages.extend(more.messages);
        evidence.tool_calls.extend(more.tool_calls);
        evidence.inference_calls.extend(more.inference_calls);
    }
    Ok(())
}

#[cfg(test)]
mod conformance {
    use super::{request_blocks_quiescence, QuiescenceRequestState, TargetAgentAvailability};

    #[test]
    fn request_blocks_quiescence_matches_lean() {
        gents_lean_vocab::families::eval_request_blocks_quiescence::replay::<
            QuiescenceRequestState,
            TargetAgentAvailability,
        >(|input| request_blocks_quiescence(input.state, input.target_agent));
    }
}
