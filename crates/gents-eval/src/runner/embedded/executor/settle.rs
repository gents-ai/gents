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

/// How long every request must stay terminal before a trial with slow-poll
/// async sources (or an `expect_fire: false` seed check) counts as quiet: a
/// trigger fire, a queued delivery or a goal continuation writes its request a
/// moment after the document that causes it.
pub(crate) const SETTLE_QUIET: Duration = Duration::from_secs(60);

const SETTLE_QUIET_FAST_EVENT: Duration = Duration::from_secs(15);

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

/// Lean `Eval.QuiescenceWindow`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum QuiescenceWindow {
    Immediate,
    FastEvent,
    Full,
}

/// Lean `Eval.settleQuietWindow`.
pub(super) fn settle_quiet_window(
    observable: bool,
    has_fast_event_source: bool,
    has_slow_async_source: bool,
) -> QuiescenceWindow {
    if !observable || has_slow_async_source {
        QuiescenceWindow::Full
    } else if has_fast_event_source {
        QuiescenceWindow::FastEvent
    } else {
        QuiescenceWindow::Immediate
    }
}

async fn observe_async_sources(access: &ConfigAccess, scope: &TrialScope) -> Result<(bool, bool)> {
    let trigger_q = Query::select(
        Selection::doc_id()
            .field(fields::trigger::ENABLED)
            .field(fields::trigger::SOURCE),
    )
    .filter(Filter::eq(fields::trigger::NODE_DID, &scope.node_did));
    let event_source_q = Query::select(Selection::doc_id())
        .filter(Filter::eq(fields::event_source::NODE_DID, &scope.node_did))
        .limit(1);
    let schedule_q = Query::select(Selection::doc_id())
        .filter(Filter::eq(fields::schedule::NODE_DID, &scope.node_did))
        .limit(1);
    let callback_binding_q =
        Query::select(Selection::doc_id().field(fields::callback_binding::ENABLED)).filter(
            Filter::eq(fields::callback_binding::NODE_DID, &scope.node_did),
        );
    let callback_invocation_q =
        Query::select(Selection::doc_id().field(fields::callback_invocation::LIFECYCLE_STATE))
            .filter(Filter::eq(
                fields::callback_invocation::OWNER_NODE_DID,
                &scope.node_did,
            ));
    let command_task_run_q =
        Query::select(Selection::doc_id().field(fields::command_task_run::STATE)).filter(
            Filter::eq(fields::command_task_run::NODE_DID, &scope.node_did),
        );
    let owed_delivery_q =
        Query::select(Selection::doc_id().field(fields::owed_delivery::SETTLEMENT))
            .filter(Filter::eq(fields::owed_delivery::NODE_DID, &scope.node_did));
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
        .plain(&callback_binding_q)
        .plain(&callback_invocation_q)
        .plain(&command_task_run_q)
        .plain(&owed_delivery_q)
        .plain(&goal_q)
        .plain(&bg_tool_q)
        .render();
    let response = access.read(&read).await?;
    Ok(classify_async_sources(&response))
}

fn classify_async_sources(response: &Value) -> (bool, bool) {
    let mut has_fast = !rows(response, "EventSource").is_empty();
    let mut has_slow = !rows(response, "Schedule").is_empty();

    for row in rows(response, "Trigger") {
        if row.get("enabled").and_then(Value::as_bool) == Some(false) {
            continue;
        }
        let is_schedule = row
            .get("source")
            .and_then(|source| source.get("kind"))
            .and_then(Value::as_str)
            == Some("schedule");
        if is_schedule {
            has_slow = true;
        } else {
            has_fast = true;
        }
    }

    if rows(response, "CallbackBinding")
        .iter()
        .any(|row| row.get("enabled").and_then(Value::as_bool) != Some(false))
    {
        has_slow = true;
    }

    if rows(response, "CallbackInvocation").iter().any(|row| {
        !matches!(
            row.get("lifecycle_state").and_then(Value::as_str),
            Some("succeeded" | "denied")
        )
    }) {
        has_slow = true;
    }

    if rows(response, "CommandTaskRun").iter().any(|row| {
        !matches!(
            row.get("state").and_then(Value::as_str),
            Some("succeeded" | "failed" | "timed_out" | "interrupted")
        )
    }) {
        has_slow = true;
    }

    if rows(response, "OwedDelivery").iter().any(|row| {
        !matches!(
            row.get("settlement").and_then(Value::as_str),
            Some("delivered" | "dropped")
        )
    }) {
        has_slow = true;
    }

    if rows(response, "Goal").iter().any(|row| {
        !matches!(
            row.get("status")
                .and_then(Value::as_str)
                .and_then(GoalStatus::parse),
            Some(GoalStatus::Complete | GoalStatus::Stopped)
        )
    }) {
        has_slow = true;
    }

    if rows(response, "AgentToolCall").iter().any(|row| {
        row.get("completion_notification_delivered_at")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
    }) {
        has_slow = true;
    }

    (has_fast, has_slow)
}

/// Absent `budget` waits until the trial is quiet.
pub(super) async fn settle_trial(
    access: &ConfigAccess,
    scope: &TrialScopeHandle,
    quiet_for: Duration,
    budget: Option<Duration>,
) -> Result<bool> {
    let started = Instant::now();
    let mut quiet = Quiet::default();
    loop {
        let current = scope.snapshot();
        let (mut total, mut running) = request_counts(access, &current).await?;
        let effective_quiet = if running > 0 || quiet_for.is_zero() {
            quiet_for
        } else {
            let window = match observe_async_sources(access, &current).await {
                Ok((has_fast, has_slow)) => settle_quiet_window(true, has_fast, has_slow),
                Err(error) => {
                    tracing::warn!(
                        error = %format!("{error:#}"),
                        "eval settle could not observe async sources; falling back to full quiet window"
                    );
                    settle_quiet_window(false, false, false)
                }
            };
            match window {
                QuiescenceWindow::Immediate => {
                    let (total_after, running_after) = request_counts(access, &current).await?;
                    if running_after == 0 && total_after == total {
                        return Ok(true);
                    }
                    total = total_after;
                    running = running_after;
                    quiet_for
                }
                QuiescenceWindow::FastEvent => quiet_for.min(SETTLE_QUIET_FAST_EVENT),
                QuiescenceWindow::Full => quiet_for,
            }
        };
        if quiet.observe((total, running), Instant::now(), effective_quiet) {
            return Ok(true);
        }
        let left = remaining_of(budget, started);
        if left.is_some_and(|left| left.is_zero()) {
            return Ok(false);
        }
        let poll = settle_poll(effective_quiet);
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
    use super::{
        request_blocks_quiescence, settle_quiet_window, QuiescenceRequestState, QuiescenceWindow,
        TargetAgentAvailability,
    };

    #[test]
    fn request_blocks_quiescence_matches_lean() {
        gents_lean_vocab::families::eval_request_blocks_quiescence::replay::<
            QuiescenceRequestState,
            TargetAgentAvailability,
        >(|input| request_blocks_quiescence(input.state, input.target_agent));
    }

    #[test]
    fn settle_quiet_window_matches_lean() {
        gents_lean_vocab::families::eval_settle_quiet_window::replay::<QuiescenceWindow>(|input| {
            settle_quiet_window(
                input.observable,
                input.has_fast_event_source,
                input.has_slow_async_source,
            )
        });
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use serde_json::json;

    use super::{
        classify_async_sources, settle_quiet_window, settle_trial, QuiescenceWindow, Quiet,
        SETTLE_QUIET, SETTLE_QUIET_FAST_EVENT,
    };
    use crate::runner::embedded::executor::install::create_document;
    use crate::runner::embedded::executor::scope::{TrialScope, TrialScopeHandle};
    use crate::runner::embedded::home::EmbeddedHome;
    use gents_store::config_client::ConfigAccess;

    #[test]
    fn quiet_window_requires_stable_terminal_counts_for_duration() {
        let mut quiet = Quiet::default();
        let t0 = Instant::now();
        assert!(!quiet.observe((1, 1), t0, SETTLE_QUIET_FAST_EVENT));
        assert!(!quiet.observe((1, 0), t0 + Duration::from_secs(1), SETTLE_QUIET_FAST_EVENT));
        assert!(!quiet.observe(
            (1, 0),
            t0 + Duration::from_secs(15),
            SETTLE_QUIET_FAST_EVENT
        ));
        assert!(quiet.observe(
            (1, 0),
            t0 + Duration::from_secs(16),
            SETTLE_QUIET_FAST_EVENT
        ));
        assert!(!quiet.observe(
            (2, 0),
            t0 + Duration::from_secs(20),
            SETTLE_QUIET_FAST_EVENT
        ));
        assert!(quiet.observe(
            (2, 0),
            t0 + Duration::from_secs(35),
            SETTLE_QUIET_FAST_EVENT
        ));
    }

    #[test]
    fn classify_async_sources_separates_fast_slow_and_inactive_records() {
        let empty = json!({
            "data": {
                "Trigger": [],
                "EventSource": [],
                "Schedule": [],
                "CallbackBinding": [],
                "CallbackInvocation": [],
                "CommandTaskRun": [],
                "OwedDelivery": [],
                "Goal": [],
                "AgentToolCall": []
            }
        });
        assert_eq!(classify_async_sources(&empty), (false, false));

        let inactive = json!({
            "data": {
                "Trigger": [{"_docID": "t1", "enabled": false, "source": {"kind": "event"}}],
                "EventSource": [],
                "Schedule": [],
                "CallbackBinding": [{"_docID": "c1", "enabled": false}],
                "CallbackInvocation": [
                    {"_docID": "ci1", "lifecycle_state": "succeeded"},
                    {"_docID": "ci2", "lifecycle_state": "denied"}
                ],
                "CommandTaskRun": [
                    {"_docID": "cr1", "state": "succeeded"},
                    {"_docID": "cr2", "state": "failed"},
                    {"_docID": "cr3", "state": "timed_out"},
                    {"_docID": "cr4", "state": "interrupted"}
                ],
                "OwedDelivery": [
                    {"_docID": "od1", "settlement": "delivered"},
                    {"_docID": "od2", "settlement": "dropped"}
                ],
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
        assert_eq!(classify_async_sources(&inactive), (false, false));

        for fast_payload in [
            json!({"data": {"Trigger": [{"_docID": "t1", "enabled": true, "source": {"kind": "event"}}]}}),
            json!({"data": {"EventSource": [{"_docID": "e1"}]}}),
        ] {
            let (fast, slow) = classify_async_sources(&fast_payload);
            assert_eq!(
                settle_quiet_window(true, fast, slow),
                QuiescenceWindow::FastEvent,
                "{fast_payload}"
            );
        }

        for slow_payload in [
            json!({"data": {"Trigger": [{"_docID": "t1", "enabled": true, "source": {"kind": "schedule", "schedule_id": "s1"}}]}}),
            json!({"data": {"Schedule": [{"_docID": "s1"}]}}),
            json!({"data": {"CallbackBinding": [{"_docID": "c1", "enabled": true}]}}),
            json!({"data": {"CallbackInvocation": [{"_docID": "ci1", "lifecycle_state": "running"}]}}),
            json!({"data": {"CallbackInvocation": [{"_docID": "ci1", "lifecycle_state": "failed"}]}}),
            json!({"data": {"CommandTaskRun": [{"_docID": "cr1", "state": "pending"}]}}),
            json!({"data": {"CommandTaskRun": [{"_docID": "cr1", "state": "running"}]}}),
            json!({"data": {"OwedDelivery": [{"_docID": "od1", "settlement": "pending"}]}}),
            json!({"data": {"Goal": [{"_docID": "g1", "status": "active"}]}}),
            json!({"data": {"AgentToolCall": [{"_docID": "tc1", "completion_notification_delivered_at": null}]}}),
        ] {
            let (fast, slow) = classify_async_sources(&slow_payload);
            assert_eq!(
                settle_quiet_window(true, fast, slow),
                QuiescenceWindow::Full,
                "{slow_payload}"
            );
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
            "enabled trigger must observe the quiet window"
        );

        home.node.shutdown().await.expect("shutdown node");
    }
}
