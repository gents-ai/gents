use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use gents_documents::CallbackHandler;
use gents_protocol::document_query::{fields, Filter, Query, QuerySet, Selection};
use gents_protocol::goal_status::GoalStatus;
use gents_protocol::request_lifecycle::RequestLifecycleState;
use rapidhash::RapidHashMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::evidence::session_requests_with_access;
use super::scope::{non_empty, resolve_trial_requests, RequestRow, TrialScope, TrialScopeHandle};
use crate::runner::cluster::NodeHandle;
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

fn required_rows<'a>(
    data: &'a serde_json::Map<String, Value>,
    collection: &str,
) -> Result<&'a [Value]> {
    data.get(collection)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .ok_or_else(|| anyhow!("async source observation omitted {collection} rows"))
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
    let callback_q = Query::select(
        Selection::doc_id()
            .field(fields::callback::CALLBACK_ID)
            .field(fields::callback::HANDLER),
    )
    .filter(Filter::eq(fields::callback::NODE_DID, &scope.node_did));
    let callback_binding_q =
        Query::select(Selection::doc_id().field(fields::callback_binding::ENABLED)).filter(
            Filter::eq(fields::callback_binding::NODE_DID, &scope.node_did),
        );
    let callback_invocation_q = Query::select(
        Selection::doc_id()
            .field(fields::callback_invocation::CALLBACK_ID)
            .field(fields::callback_invocation::LIFECYCLE_STATE)
            .field(fields::callback_invocation::ATTEMPTS)
            .field(fields::callback_invocation::ACTION_JOURNAL),
    )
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
        .plain(&callback_q)
        .plain(&callback_binding_q)
        .plain(&callback_invocation_q)
        .plain(&command_task_run_q)
        .plain(&owed_delivery_q)
        .plain(&goal_q)
        .plain(&bg_tool_q)
        .render();
    let response = access.read_for_decision(&read).await?;
    classify_async_sources(&response)
}

enum CallbackLookup<'a> {
    Unique(&'a Value),
    Ambiguous,
}

fn failed_callback_invocation_is_final(
    callbacks_by_id: &RapidHashMap<&str, CallbackLookup<'_>>,
    row: &Value,
) -> bool {
    let Some(callback_id) = row.get("callback_id").and_then(Value::as_str) else {
        return false;
    };
    let Some(CallbackLookup::Unique(handler_raw)) = callbacks_by_id.get(callback_id) else {
        return false;
    };
    let Ok(handler) = serde_json::from_value::<CallbackHandler>((*handler_raw).clone()) else {
        return false;
    };
    let action_journal = row.get("action_journal").and_then(Value::as_str);
    let attempts = row.get("attempts").and_then(Value::as_i64).unwrap_or(0);
    gents_automation::triggers::callback::invocation_is_final_for_handler(
        &handler,
        "failed",
        action_journal,
        attempts,
    )
    .unwrap_or(false)
}

fn classify_async_sources(response: &Value) -> Result<(bool, bool)> {
    let data = response
        .get("data")
        .and_then(Value::as_object)
        .context("async source observation omitted data")?;
    let triggers = required_rows(data, "Trigger")?;
    let event_sources = required_rows(data, "EventSource")?;
    let schedules = required_rows(data, "Schedule")?;
    let callbacks = required_rows(data, "Callback")?;
    let callback_bindings = required_rows(data, "CallbackBinding")?;
    let callback_invocations = required_rows(data, "CallbackInvocation")?;
    let command_task_runs = required_rows(data, "CommandTaskRun")?;
    let owed_deliveries = required_rows(data, "OwedDelivery")?;
    let goals = required_rows(data, "Goal")?;
    let bg_tools = required_rows(data, "AgentToolCall")?;

    let mut has_fast = !event_sources.is_empty();
    let mut has_slow = !schedules.is_empty();

    for row in triggers {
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

    if callback_bindings
        .iter()
        .any(|row| row.get("enabled").and_then(Value::as_bool) != Some(false))
    {
        has_slow = true;
    }

    if !has_slow && !callback_invocations.is_empty() {
        let mut callbacks_by_id: RapidHashMap<&str, CallbackLookup<'_>> =
            RapidHashMap::with_capacity_and_hasher(callbacks.len(), Default::default());
        for row in callbacks {
            let Some(id) = row.get("callback_id").and_then(Value::as_str) else {
                continue;
            };
            let entry = match row.get("handler") {
                Some(handler) => CallbackLookup::Unique(handler),
                None => CallbackLookup::Ambiguous,
            };
            callbacks_by_id
                .entry(id)
                .and_modify(|existing| *existing = CallbackLookup::Ambiguous)
                .or_insert(entry);
        }
        for row in callback_invocations {
            match row.get("lifecycle_state").and_then(Value::as_str) {
                Some("succeeded" | "denied") => {}
                Some("failed") => {
                    if !failed_callback_invocation_is_final(&callbacks_by_id, row) {
                        has_slow = true;
                        break;
                    }
                }
                _ => {
                    has_slow = true;
                    break;
                }
            }
        }
    }

    if command_task_runs.iter().any(|row| {
        !matches!(
            row.get("state").and_then(Value::as_str),
            Some("succeeded" | "failed" | "timed_out" | "interrupted")
        )
    }) {
        has_slow = true;
    }

    if owed_deliveries.iter().any(|row| {
        !matches!(
            row.get("settlement").and_then(Value::as_str),
            Some("delivered" | "dropped")
        )
    }) {
        has_slow = true;
    }

    if goals.iter().any(|row| {
        !matches!(
            row.get("status")
                .and_then(Value::as_str)
                .and_then(GoalStatus::parse),
            Some(GoalStatus::Complete | GoalStatus::Stopped)
        )
    }) {
        has_slow = true;
    }

    if bg_tools.iter().any(|row| {
        row.get("completion_notification_delivered_at")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
    }) {
        has_slow = true;
    }

    Ok((has_fast, has_slow))
}

/// How long past its deadline an observation that is already under way may
/// run before it is abandoned.
pub(super) const OBSERVATION_GRACE: Duration = Duration::from_secs(30);

/// Lean `Eval.SettleNodeObservation`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum SettleNodeObservation {
    Counted,
    Departed,
    Unobservable,
}

/// Lean `Eval.settleNodeObservation`.
pub(super) fn settle_node_observation(
    running: bool,
    read_succeeded: bool,
) -> SettleNodeObservation {
    if !running {
        SettleNodeObservation::Departed
    } else if read_succeeded {
        SettleNodeObservation::Counted
    } else {
        SettleNodeObservation::Unobservable
    }
}

/// One cluster node as a settle observes it.
#[derive(Clone, Copy)]
pub(super) struct SettlingNode<'a> {
    pub(super) node: &'a NodeHandle,
    pub(super) access: &'a ConfigAccess,
    pub(super) scope: &'a TrialScopeHandle,
}

async fn read_cluster_counts(
    nodes: &[SettlingNode<'_>],
    budget: Option<Duration>,
    started: Instant,
) -> Result<Option<(usize, usize)>> {
    let mut counts = (0, 0);
    for settling in nodes {
        let scope = settling.scope.snapshot();
        let read = request_counts(settling.access, &scope);
        let read = match remaining_of(budget, started) {
            Some(left) => match nuclei::time::timeout(left + OBSERVATION_GRACE, read).await {
                Ok(read) => read,
                Err(_) => return Ok(None),
            },
            None => read.await,
        };
        let observed = settle_node_observation(settling.node.is_running(), read.is_ok());
        if observed == SettleNodeObservation::Departed {
            continue;
        }
        let (total, running) = read.with_context(|| {
            format!(
                "reading the trial requests of running node {}",
                settling.node.did()
            )
        })?;
        counts = (counts.0 + total, counts.1 + running);
    }
    Ok(Some(counts))
}

async fn observe_cluster_async_sources(nodes: &[SettlingNode<'_>]) -> Result<(bool, bool)> {
    // Multi-node clusters can receive replicated writes from peers without
    // local triggers/schedules, so they always keep the full quiet window.
    if nodes.len() > 1 {
        return Ok((false, true));
    }
    let Some(settling) = nodes.first() else {
        return Ok((false, false));
    };
    if !settling.node.is_running() {
        return Ok((false, false));
    }
    let scope = settling.scope.snapshot();
    observe_async_sources(settling.access, &scope).await
}

/// Absent `budget` waits until the trial is quiet. `nodes` are quiet together:
/// a request one node's replicated write fires on another restarts the window
/// for all of them. A read still pending `OBSERVATION_GRACE` after the budget
/// ends the settle unquiet.
pub(super) async fn settle_trial(
    nodes: &[SettlingNode<'_>],
    quiet_for: Duration,
    budget: Option<Duration>,
) -> Result<bool> {
    let started = Instant::now();
    let mut quiet = Quiet::default();
    loop {
        let Some((total, running)) = read_cluster_counts(nodes, budget, started).await? else {
            return Ok(false);
        };
        let effective_quiet = if running > 0 || quiet_for.is_zero() {
            quiet_for
        } else {
            let window = match observe_cluster_async_sources(nodes).await {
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
                QuiescenceWindow::Immediate => Duration::ZERO,
                QuiescenceWindow::FastEvent => quiet_for.min(SETTLE_QUIET_FAST_EVENT),
                QuiescenceWindow::Full => quiet_for,
            }
        };
        if quiet.observe((total, running), Instant::now(), effective_quiet) {
            if quiet_for.is_zero() {
                return Ok(true);
            }
            let Some((total_after, running_after)) =
                read_cluster_counts(nodes, budget, started).await?
            else {
                return Ok(false);
            };
            if running_after == 0 && total_after == total {
                return Ok(true);
            }
            let _ = quiet.observe((total_after, running_after), Instant::now(), quiet_for);
        }
        let left = remaining_of(budget, started);
        if left.is_some_and(|left| left.is_zero()) {
            return Ok(false);
        }
        let poll = settle_poll(effective_quiet);
        nuclei::time::sleep(left.map_or(poll, |left| poll.min(left))).await;
    }
}

#[cfg(test)]
async fn settle_trial_with<Clock, Wait, WaitFut, ReadCounts, CountsFut, ReadSources, SourcesFut>(
    quiet_for: Duration,
    budget: Option<Duration>,
    mut now: Clock,
    mut wait: Wait,
    mut read_counts: ReadCounts,
    mut read_sources: ReadSources,
) -> Result<bool>
where
    Clock: FnMut() -> Instant,
    Wait: FnMut(Duration) -> WaitFut,
    WaitFut: std::future::Future<Output = ()>,
    ReadCounts: FnMut() -> CountsFut,
    CountsFut: std::future::Future<Output = Result<(usize, usize)>>,
    ReadSources: FnMut() -> SourcesFut,
    SourcesFut: std::future::Future<Output = Result<(bool, bool)>>,
{
    let started = now();
    let mut quiet = Quiet::default();
    loop {
        let (total, running) = read_counts().await?;
        let effective_quiet = if running > 0 || quiet_for.is_zero() {
            quiet_for
        } else {
            let window = match read_sources().await {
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
                QuiescenceWindow::Immediate => Duration::ZERO,
                QuiescenceWindow::FastEvent => quiet_for.min(SETTLE_QUIET_FAST_EVENT),
                QuiescenceWindow::Full => quiet_for,
            }
        };
        if quiet.observe((total, running), now(), effective_quiet) {
            if quiet_for.is_zero() {
                return Ok(true);
            }
            let (total_after, running_after) = read_counts().await?;
            if running_after == 0 && total_after == total {
                return Ok(true);
            }
            let _ = quiet.observe((total_after, running_after), now(), quiet_for);
        }
        let left = budget.map(|deadline| deadline.saturating_sub(now().duration_since(started)));
        if left.is_some_and(|left| left.is_zero()) {
            return Ok(false);
        }
        let poll = settle_poll(effective_quiet);
        wait(left.map_or(poll, |left| poll.min(left))).await;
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
        request_blocks_quiescence, settle_node_observation, settle_quiet_window,
        QuiescenceRequestState, QuiescenceWindow, SettleNodeObservation, TargetAgentAvailability,
    };

    #[test]
    fn settle_node_observation_matches_lean() {
        gents_lean_vocab::families::eval_settle_node_observation::replay::<SettleNodeObservation>(
            |input| settle_node_observation(input.running, input.read_succeeded),
        );
    }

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
        classify_async_sources, observe_async_sources, settle_quiet_window, settle_trial,
        settle_trial_with, QuiescenceWindow, Quiet, SETTLE_QUIET, SETTLE_QUIET_FAST_EVENT,
    };
    use crate::runner::embedded::executor::install::create_document;
    use crate::runner::embedded::executor::scope::{TrialScope, TrialScopeHandle};
    use crate::runner::embedded::home::EmbeddedHome;
    use gents_store::config_client::ConfigAccess;

    fn empty_snapshot() -> serde_json::Value {
        json!({
            "data": {
                "Trigger": [],
                "EventSource": [],
                "Schedule": [],
                "Callback": [],
                "CallbackBinding": [],
                "CallbackInvocation": [],
                "CommandTaskRun": [],
                "OwedDelivery": [],
                "Goal": [],
                "AgentToolCall": []
            }
        })
    }

    fn with_collection(collection: &str, rows: serde_json::Value) -> serde_json::Value {
        let mut payload = empty_snapshot();
        payload["data"][collection] = rows;
        payload
    }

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
    fn classify_async_sources_separates_fast_slow_inactive_and_rejects_incomplete() {
        assert_eq!(
            classify_async_sources(&empty_snapshot()).unwrap(),
            (false, false)
        );

        for incomplete in [
            json!({}),
            json!({"data": {}}),
            with_collection("Trigger", serde_json::Value::Null),
            with_collection("Callback", serde_json::Value::Null),
            with_collection("Goal", json!({"not": "an array"})),
        ] {
            assert!(
                classify_async_sources(&incomplete).is_err(),
                "incomplete snapshot must fail closed: {incomplete}"
            );
        }

        let inactive = classify_async_sources(&json!({
            "data": {
                "Trigger": [{"_docID": "t1", "enabled": false, "source": {"kind": "event"}}],
                "EventSource": [],
                "Schedule": [],
                "Callback": [{
                    "_docID": "cb1",
                    "callback_id": "cb-exhausted",
                    "handler": {
                        "kind": "plugin",
                        "plugin": "test/cb",
                        "digest": "sha256:0",
                        "max_attempts": 2
                    }
                }],
                "CallbackBinding": [{"_docID": "c1", "enabled": false}],
                "CallbackInvocation": [
                    {"_docID": "ci1", "lifecycle_state": "succeeded"},
                    {"_docID": "ci2", "lifecycle_state": "denied"},
                    {
                        "_docID": "ci3",
                        "callback_id": "cb-exhausted",
                        "lifecycle_state": "failed",
                        "attempts": 2,
                        "action_journal": "[]"
                    }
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
        }))
        .unwrap();
        assert_eq!(inactive, (false, false));

        for fast_payload in [
            with_collection(
                "Trigger",
                json!([{"_docID": "t1", "enabled": true, "source": {"kind": "event"}}]),
            ),
            with_collection("EventSource", json!([{"_docID": "e1"}])),
        ] {
            let (has_fast, has_slow) = classify_async_sources(&fast_payload).unwrap();
            assert_eq!(
                settle_quiet_window(true, has_fast, has_slow),
                QuiescenceWindow::FastEvent,
                "{fast_payload}"
            );
        }

        let mut retryable_failed_payload = empty_snapshot();
        retryable_failed_payload["data"]["Callback"] = json!([{
            "_docID": "cb1",
            "callback_id": "cb-retryable",
            "handler": {
                "kind": "plugin",
                "plugin": "test/cb",
                "digest": "sha256:0",
                "max_attempts": 3
            }
        }]);
        retryable_failed_payload["data"]["CallbackInvocation"] = json!([{
            "_docID": "ci1",
            "callback_id": "cb-retryable",
            "lifecycle_state": "failed",
            "attempts": 1,
            "action_journal": "[]"
        }]);

        let mut duplicate_callback_id_payload = empty_snapshot();
        duplicate_callback_id_payload["data"]["Callback"] = json!([
            {
                "_docID": "cb1",
                "callback_id": "cb-shared",
                "handler": {
                    "kind": "plugin",
                    "plugin": "test/cb",
                    "digest": "sha256:0",
                    "max_attempts": 3
                }
            },
            {
                "_docID": "cb2",
                "callback_id": "cb-shared",
                "handler": {
                    "kind": "plugin",
                    "plugin": "test/cb",
                    "digest": "sha256:0",
                    "max_attempts": 1
                }
            }
        ]);
        duplicate_callback_id_payload["data"]["CallbackInvocation"] = json!([{
            "_docID": "ci1",
            "callback_id": "cb-shared",
            "lifecycle_state": "failed",
            "attempts": 2,
            "action_journal": "[]"
        }]);

        for slow_payload in [
            with_collection(
                "Trigger",
                json!([{"_docID": "t1", "enabled": true, "source": {"kind": "schedule", "schedule_id": "s1"}}]),
            ),
            with_collection("Schedule", json!([{"_docID": "s1"}])),
            with_collection(
                "CallbackBinding",
                json!([{"_docID": "c1", "enabled": true}]),
            ),
            with_collection(
                "CallbackInvocation",
                json!([{"_docID": "ci1", "lifecycle_state": "running"}]),
            ),
            with_collection(
                "CallbackInvocation",
                json!([{"_docID": "ci1", "callback_id": "missing-cb", "lifecycle_state": "failed", "attempts": 3}]),
            ),
            retryable_failed_payload,
            duplicate_callback_id_payload,
            with_collection(
                "CommandTaskRun",
                json!([{"_docID": "cr1", "state": "pending"}]),
            ),
            with_collection(
                "CommandTaskRun",
                json!([{"_docID": "cr1", "state": "running"}]),
            ),
            with_collection(
                "OwedDelivery",
                json!([{"_docID": "od1", "settlement": "pending"}]),
            ),
            with_collection("Goal", json!([{"_docID": "g1", "status": "active"}])),
            with_collection(
                "AgentToolCall",
                json!([{"_docID": "tc1", "completion_notification_delivered_at": null}]),
            ),
        ] {
            let (has_fast, has_slow) = classify_async_sources(&slow_payload).unwrap();
            assert_eq!(
                settle_quiet_window(true, has_fast, has_slow),
                QuiescenceWindow::Full,
                "{slow_payload}"
            );
        }
    }

    #[nuclei::test]
    async fn timed_window_rechecks_request_counts_on_full_to_fast_event_transition() {
        let base = Instant::now();
        let clock_secs = std::cell::Cell::new(0u64);
        let count_reads = std::sync::atomic::AtomicUsize::new(0);
        let source_reads = std::sync::atomic::AtomicUsize::new(0);
        let observed = std::cell::RefCell::new(Vec::<(u64, usize, usize)>::new());

        let settled = settle_trial_with(
            SETTLE_QUIET,
            Some(gents_store::test_support::UNREACHED_DEADLINE),
            || base + Duration::from_secs(clock_secs.get()),
            |_| {
                let next = match clock_secs.get() {
                    0 => 20,
                    t => t + 15,
                };
                clock_secs.set(next);
                std::future::ready(())
            },
            || {
                let step = count_reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let counts = match step {
                    0 | 1 => (1, 0),
                    2 => (2, 1),
                    _ => (2, 0),
                };
                observed
                    .borrow_mut()
                    .push((clock_secs.get(), counts.0, counts.1));
                std::future::ready(Ok(counts))
            },
            || {
                let step = source_reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                async move {
                    match step {
                        0 => Ok((true, true)),
                        1 => Ok((true, false)),
                        _ => Ok((false, false)),
                    }
                }
            },
        )
        .await
        .unwrap();

        assert!(settled);
        let history = observed.into_inner();
        let wake_idx = history
            .iter()
            .position(|(t, total, running)| *t == 20 && *total == 2 && *running == 1);
        let wake_finished = wake_idx.and_then(|idx| {
            history[idx + 1..]
                .iter()
                .position(|(t, total, running)| *t > 20 && *total == 2 && *running == 0)
                .map(|offset| idx + 1 + offset)
        });
        assert!(
            wake_idx.is_some(),
            "Full -> FastEvent transition at t=20s must recheck counts at t=20s and observe the running wake request before waiting again; saw {history:?}"
        );
        assert!(
            wake_finished.is_some(),
            "settle must wait until the observed wake request completes after t=20s before settling; saw {history:?}"
        );
    }

    #[nuclei::test]
    async fn settle_trial_returns_immediately_without_async_sources_and_waits_when_present() {
        let home = EmbeddedHome::create_temp("adaptive-settle").await.unwrap();
        let access =
            ConfigAccess::local_as(home.node.clone(), ::identity::Did::new(home.did()).unwrap());
        let scope = TrialScopeHandle::new(TrialScope::new(home.did(), "s-1"));
        let node = crate::runner::cluster::NodeHandle::new(
            gents_store::config_client::GraphqlEndpoint::anonymous(""),
            Box::new(crate::test_support::doubles::StaticNodeControl {
                node_did: home.did().to_owned(),
                ..Default::default()
            }),
        );
        let settling = [super::SettlingNode {
            node: &node,
            access: &access,
            scope: &scope,
        }];

        assert!(
            settle_trial(&settling, SETTLE_QUIET, Some(Duration::ZERO))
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
            settle_trial(&settling, SETTLE_QUIET, Some(Duration::ZERO))
                .await
                .unwrap(),
            "disabled trigger must still settle immediately"
        );

        let agent =
            gents_session::test_support::ensure_fixture_agent(&access, home.did(), "did:key:agent")
                .await;
        create_document(
            &access,
            "eval.test.exhausted_callback",
            "Callback",
            &json!({
                "callback_id": "cb-exhausted",
                "node_did": home.did(),
                "display_name": "Exhausted",
                "handler": {
                    "kind": "plugin",
                    "plugin": "test/cb",
                    "digest": "sha256:0",
                    "max_attempts": 2
                },
                "enabled": true
            }),
            None,
        )
        .await
        .unwrap();
        create_document(
            &access,
            "eval.test.exhausted_failed_invocation",
            "CallbackInvocation",
            &json!({
                "_agentID": agent,
                "invocation_id": "inv-exhausted",
                "owner_node_did": home.did(),
                "agent_did": "did:key:agent",
                "callback_id": "cb-exhausted",
                "configuration_generation": "gen-1",
                "idempotency_key": "idem-exhausted",
                "lifecycle_state": "failed",
                "attempts": 2,
                "action_journal": "[]",
                "created_at": "2026-01-01T00:00:00Z"
            }),
            None,
        )
        .await
        .unwrap();
        let snapshot = scope.snapshot();
        assert_eq!(
            observe_async_sources(&access, &snapshot).await.unwrap(),
            (false, false),
            "exhausted failed CallbackInvocation with present Callback must not force a 60s window"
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
        assert_eq!(
            observe_async_sources(&access, &snapshot).await.unwrap(),
            (true, false),
            "enabled trigger alone must select the fast-event tier"
        );
        assert!(
            !settle_trial(&settling, SETTLE_QUIET, Some(Duration::ZERO))
                .await
                .unwrap(),
            "enabled trigger must observe the quiet window"
        );

        create_document(
            &access,
            "eval.test.retryable_callback",
            "Callback",
            &json!({
                "callback_id": "cb-retryable",
                "node_did": home.did(),
                "display_name": "Retryable",
                "handler": {
                    "kind": "plugin",
                    "plugin": "test/cb",
                    "digest": "sha256:0",
                    "max_attempts": 3
                },
                "enabled": true
            }),
            None,
        )
        .await
        .unwrap();
        create_document(
            &access,
            "eval.test.retryable_failed_invocation",
            "CallbackInvocation",
            &json!({
                "_agentID": agent,
                "invocation_id": "inv-retryable",
                "owner_node_did": home.did(),
                "agent_did": "did:key:agent",
                "callback_id": "cb-retryable",
                "configuration_generation": "gen-1",
                "idempotency_key": "idem-retryable",
                "lifecycle_state": "failed",
                "attempts": 1,
                "action_journal": "[]",
                "created_at": "2026-01-01T00:00:00Z"
            }),
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            observe_async_sources(&access, &snapshot).await.unwrap(),
            (true, true),
            "retryable failed CallbackInvocation must keep the slow-poll window"
        );

        home.node.shutdown().await.expect("shutdown node");
    }
}
