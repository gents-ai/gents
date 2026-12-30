use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use anyhow::Result;
use gents_protocol::document_query::{fields, rows, Filter, Query, QuerySet, Selection};
use gents_protocol::goal_status::GoalStatus;
use gents_protocol::request_lifecycle::RequestLifecycleState;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::evidence::session_requests_with_access;
use super::scope::{non_empty, resolve_trial_requests, RequestRow, TrialScope, TrialScopeHandle};
use crate::runner::embedded::observe::RequestEvidence;
use gents_store::config_client::ConfigAccess;

/// How long every request must stay terminal before a trial with async sources
/// counts as quiet (3x the 5s event-source rescan interval): a trigger fire, a
/// queued delivery or a goal continuation writes its request a moment after
/// the document that causes it.
pub(crate) const SETTLE_QUIET: Duration = Duration::from_secs(15);

const SETTLE_POLL: Duration = Duration::from_secs(2);

const SETTLE_POLL_FLOOR: Duration = Duration::from_millis(50);

fn settle_poll(quiet_for: Duration) -> Duration {
    SETTLE_POLL.min(quiet_for / 2).max(SETTLE_POLL_FLOOR)
}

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

/// Whether the trial has been quiet for the window it is observed with: every
/// claimable or in-flight trial request is terminal, and no trial request was
/// added, across consecutive observations.
#[derive(Debug, Default)]
pub(super) struct Quiet {
    since: Option<(Instant, usize)>,
}

impl Quiet {
    pub(super) fn observe(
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

async fn has_async_sources(access: &ConfigAccess, scope: &TrialScope) -> Result<bool> {
    let trigger_q = Query::select(Selection::doc_id().field(fields::trigger::ENABLED))
        .filter(Filter::eq(fields::trigger::NODE_DID, &scope.node_did));
    let event_source_q = Query::select(Selection::doc_id())
        .filter(Filter::eq(fields::event_source::NODE_DID, &scope.node_did))
        .limit(1);
    let schedule_q = Query::select(Selection::doc_id())
        .filter(Filter::eq(fields::schedule::NODE_DID, &scope.node_did))
        .limit(1);
    let callback_q =
        Query::select(Selection::doc_id().field(fields::callback_binding::ENABLED)).filter(
            Filter::eq(fields::callback_binding::NODE_DID, &scope.node_did),
        );
    let goal_q = Query::select(Selection::doc_id().field(fields::goal::STATUS))
        .filter(Filter::eq(fields::goal::NODE_DID, &scope.node_did));
    let bg_tool_q = Query::select(
        Selection::doc_id().field(fields::agent_tool_call::COMPLETION_NOTIFICATION_DELIVERED_AT),
    )
    .filter(
        Filter::eq(fields::agent_tool_call::NODE_DID, &scope.node_did).and(Filter::eq(
            fields::agent_tool_call::AWAIT_MODE,
            "background",
        )),
    );

    let read = QuerySet::new()
        .plain(&trigger_q)
        .plain(&event_source_q)
        .plain(&schedule_q)
        .plain(&callback_q)
        .plain(&goal_q)
        .plain(&bg_tool_q)
        .render();
    let response = access.read(&read).await?;
    Ok(async_sources_present(&response))
}

fn async_sources_present(response: &Value) -> bool {
    let enabled_trigger = rows(response, "Trigger")
        .iter()
        .any(|row| row.get("enabled").and_then(Value::as_bool) != Some(false));
    if enabled_trigger {
        return true;
    }
    if !rows(response, "EventSource").is_empty() || !rows(response, "Schedule").is_empty() {
        return true;
    }
    let enabled_callback = rows(response, "CallbackBinding")
        .iter()
        .any(|row| row.get("enabled").and_then(Value::as_bool) != Some(false));
    if enabled_callback {
        return true;
    }
    let active_goal = rows(response, "Goal").iter().any(|row| {
        !matches!(
            row.get("status")
                .and_then(Value::as_str)
                .and_then(GoalStatus::parse),
            Some(GoalStatus::Complete | GoalStatus::Stopped)
        )
    });
    if active_goal {
        return true;
    }
    rows(response, "AgentToolCall").iter().any(|row| {
        row.get("completion_notification_delivered_at")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
    })
}

/// Absent `budget` waits until the trial is quiet.
pub(super) async fn settle_trial(
    access: &ConfigAccess,
    scope: &TrialScopeHandle,
    quiet_for: Duration,
    budget: Option<Duration>,
) -> Result<bool> {
    let started = Instant::now();
    let poll = settle_poll(quiet_for);
    let mut quiet = Quiet::default();
    loop {
        let current = scope.snapshot();
        let (total, running) = request_counts(access, &current).await?;
        if running == 0 && (quiet_for.is_zero() || !has_async_sources(access, &current).await?) {
            return Ok(true);
        }
        if quiet.observe((total, running), Instant::now(), quiet_for) {
            return Ok(true);
        }
        let left = remaining_of(budget, started);
        if left.is_some_and(|left| left.is_zero()) {
            return Ok(false);
        }
        nuclei::time::sleep(left.map_or(poll, |left| poll.min(left))).await;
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
    use std::time::{Duration, Instant};

    use serde_json::json;

    use super::{
        async_sources_present, request_blocks_quiescence, settle_trial, QuiescenceRequestState,
        Quiet, TargetAgentAvailability, SETTLE_QUIET,
    };
    use crate::runner::embedded::executor::install::create_document;
    use crate::runner::embedded::executor::scope::{TrialScope, TrialScopeHandle};
    use crate::runner::embedded::home::EmbeddedHome;
    use gents_store::config_client::ConfigAccess;

    #[test]
    fn request_blocks_quiescence_matches_lean() {
        gents_lean_vocab::families::eval_request_blocks_quiescence::replay::<
            QuiescenceRequestState,
            TargetAgentAvailability,
        >(|input| request_blocks_quiescence(input.state, input.target_agent));
    }

    #[test]
    fn quiet_window_requires_stable_terminal_counts_for_duration() {
        let mut quiet = Quiet::default();
        let t0 = Instant::now();
        assert!(!quiet.observe((1, 1), t0, SETTLE_QUIET));
        assert!(!quiet.observe((1, 0), t0 + Duration::from_secs(1), SETTLE_QUIET));
        assert!(!quiet.observe((1, 0), t0 + Duration::from_secs(15), SETTLE_QUIET));
        assert!(quiet.observe((1, 0), t0 + Duration::from_secs(16), SETTLE_QUIET));
        assert!(!quiet.observe((2, 0), t0 + Duration::from_secs(20), SETTLE_QUIET));
        assert!(quiet.observe((2, 0), t0 + Duration::from_secs(35), SETTLE_QUIET));
    }

    #[test]
    fn async_sources_present_filters_inactive_and_terminal_records() {
        let empty = json!({
            "data": {
                "Trigger": [],
                "EventSource": [],
                "Schedule": [],
                "CallbackBinding": [],
                "Goal": [],
                "AgentToolCall": []
            }
        });
        assert!(!async_sources_present(&empty));

        let inactive = json!({
            "data": {
                "Trigger": [{"_docID": "t1", "enabled": false}],
                "EventSource": [],
                "Schedule": [],
                "CallbackBinding": [{"_docID": "c1", "enabled": false}],
                "Goal": [
                    {"_docID": "g1", "status": "complete"},
                    {"_docID": "g2", "status": "stopped"}
                ],
                "AgentToolCall": [{
                    "_docID": "tc1",
                    "completion_notification_delivered_at": "2026-01-01T00:00:00Z"
                }]
            }
        });
        assert!(!async_sources_present(&inactive));

        for active_payload in [
            json!({"data": {"Trigger": [{"_docID": "t1", "enabled": true}]}}),
            json!({"data": {"EventSource": [{"_docID": "e1"}]}}),
            json!({"data": {"Schedule": [{"_docID": "s1"}]}}),
            json!({"data": {"CallbackBinding": [{"_docID": "c1", "enabled": true}]}}),
            json!({"data": {"Goal": [{"_docID": "g1", "status": "active"}]}}),
            json!({"data": {"AgentToolCall": [{"_docID": "tc1", "completion_notification_delivered_at": null}]}}),
        ] {
            assert!(async_sources_present(&active_payload), "{active_payload}");
        }
    }

    #[nuclei::test]
    async fn settle_trial_returns_immediately_without_async_sources_and_waits_when_present() {
        let home = EmbeddedHome::create_temp("adaptive-settle").await.unwrap();
        let access = ConfigAccess::local(home.node.clone());
        let scope = TrialScopeHandle::new(TrialScope::new(home.did(), "s-1"));

        assert!(
            settle_trial(&access, &scope, SETTLE_QUIET, Some(Duration::ZERO))
                .await
                .unwrap(),
            "zero async sources must settle immediately without sleeping SETTLE_QUIET"
        );

        create_document(
            &access,
            "eval.test.disabled_trigger",
            "Trigger",
            &json!({
                "trigger_id": "disabled-trig",
                "node_did": home.did(),
                "task_id": "t",
                "enabled": false,
                "source": {"kind": "manual"}
            }),
            None,
        )
        .await
        .unwrap();
        assert!(
            settle_trial(&access, &scope, SETTLE_QUIET, Some(Duration::ZERO))
                .await
                .unwrap(),
            "disabled trigger must still settle immediately"
        );

        create_document(
            &access,
            "eval.test.enabled_trigger",
            "Trigger",
            &json!({
                "trigger_id": "enabled-trig",
                "node_did": home.did(),
                "task_id": "t",
                "enabled": true,
                "source": {"kind": "manual"}
            }),
            None,
        )
        .await
        .unwrap();
        assert!(
            !settle_trial(&access, &scope, SETTLE_QUIET, Some(Duration::ZERO))
                .await
                .unwrap(),
            "enabled trigger must observe the full SETTLE_QUIET window"
        );

        home.node.shutdown().await.expect("shutdown node");
    }
}
