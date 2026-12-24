use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::Arc;

use super::ToolDispatchRejection;
use crate::call::lifecycle::ToolCallLifecycle;
use anyhow::{Context, Result};
use chrono::{DateTime, SecondsFormat, Utc};
use defra_node::Node as EmbeddedNode;
use gents_protocol::output::{MessageBlock, MessagePublication, MessageRole, OutputOutcome};
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_protocol::tool_call::{AwaitMode, ToolCallState};
use gents_store::config_client::{ConfigApplyTxn, IdempotentTransactionRetry};

#[derive(Default)]
struct DispatchStartClock(AtomicI64);

/// Strictly monotonic nanosecond timestamp per node for one dispatch attempt.
/// Relies on one active runtime owning a given `execution_generation`, and is
/// paired with `prior_start_attempted` so a fresh handle never adopts an
/// already-running row even under a colliding fixture timestamp.
pub(super) fn unique_dispatch_timestamp(node: &Arc<EmbeddedNode>) -> DateTime<Utc> {
    let clock = gents_store::node_extension::attached_or_default::<DispatchStartClock>(node);
    let now = Utc::now();
    let now_ns = now
        .timestamp_nanos_opt()
        .unwrap_or_else(|| now.timestamp_micros().saturating_mul(1_000));
    let mut prev = clock.0.load(Ordering::Relaxed);
    loop {
        let next = now_ns.max(prev.saturating_add(1));
        match clock
            .0
            .compare_exchange_weak(prev, next, Ordering::AcqRel, Ordering::Relaxed)
        {
            Ok(_) => return DateTime::from_timestamp_nanos(next),
            Err(observed) => prev = observed,
        }
    }
}

/// Lean `ToolDispatch.DispatchStartDecision`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DispatchStartDecision {
    Start,
    Reuse,
    Reject,
}

/// Lean `ToolDispatch.dispatchStartDecision`.
pub(super) fn decide_dispatch_start(
    state: ToolCallState,
    binding_matches: bool,
    started_by_this_attempt: bool,
) -> DispatchStartDecision {
    if !binding_matches {
        return DispatchStartDecision::Reject;
    }
    match state {
        ToolCallState::Pending => DispatchStartDecision::Start,
        ToolCallState::Running if started_by_this_attempt => DispatchStartDecision::Reuse,
        ToolCallState::Running
        | ToolCallState::Completed
        | ToolCallState::Failed
        | ToolCallState::TimedOut
        | ToolCallState::Cancelled => DispatchStartDecision::Reject,
    }
}

pub(super) struct ObservedDispatchExpectation<'a> {
    pub(super) tool_call_id: &'a str,
    pub(super) tool_name: &'a str,
    pub(super) message_sequence: u32,
    pub(super) await_mode: &'a str,
    pub(super) require_await_mode_in_binding: bool,
    pub(super) selected_service_id: Option<&'a str>,
    pub(super) selected_tool_name: Option<&'a str>,
    pub(super) require_selected_in_binding: bool,
    pub(super) expected_deadline: Option<DateTime<Utc>>,
    pub(super) attempt_started_at: DateTime<Utc>,
    pub(super) prior_start_attempted: bool,
}

pub(super) struct ObservedDispatchRow {
    pub(super) decision: DispatchStartDecision,
    pub(super) stored_started_at: Option<DateTime<Utc>>,
}

/// Single owner for decoding a physical `AgentToolCall` row and evaluating Lean
/// `ToolDispatch.dispatchStartDecision`, shared by canonical and spawned start.
pub(super) fn observe_dispatch_row(
    row: &serde_json::Value,
    expected: &ObservedDispatchExpectation<'_>,
) -> ObservedDispatchRow {
    let Some(state) = row["lifecycle_state"]
        .as_str()
        .and_then(ToolCallState::from_persisted)
    else {
        return ObservedDispatchRow {
            decision: DispatchStartDecision::Reject,
            stored_started_at: None,
        };
    };
    let selected_matches = row["selected_service_id"].as_str() == expected.selected_service_id
        && row["selected_tool_name"].as_str() == expected.selected_tool_name;
    let await_mode_matches = row["await_mode"].as_str() == Some(expected.await_mode);
    let deadline_matches = expected.expected_deadline.is_none_or(|deadline| {
        row["deadline_at"]
            .as_str()
            .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
            .map(|value| value.with_timezone(&Utc))
            == Some(deadline)
    });
    let binding_matches = row["tool_call_id"].as_str() == Some(expected.tool_call_id)
        && row["tool_name"].as_str() == Some(expected.tool_name)
        && row["message_sequence"].as_u64() == Some(u64::from(expected.message_sequence))
        && (!expected.require_await_mode_in_binding || await_mode_matches)
        && (!expected.require_selected_in_binding || selected_matches)
        && deadline_matches;
    let stored_started_at = row["started_at"]
        .as_str()
        .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
        .map(|value| value.with_timezone(&Utc));
    let started_by_this_attempt = expected.prior_start_attempted
        && stored_started_at == Some(expected.attempt_started_at)
        && await_mode_matches
        && selected_matches;
    ObservedDispatchRow {
        decision: decide_dispatch_start(state, binding_matches, started_by_this_attempt),
        stored_started_at,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DispatchStartOutcome {
    Started(DateTime<Utc>),
    Reused(DateTime<Utc>),
    Rejected,
}

impl DispatchStartOutcome {
    pub(crate) fn started_at(self) -> Option<DateTime<Utc>> {
        match self {
            Self::Started(started_at) | Self::Reused(started_at) => Some(started_at),
            Self::Rejected => None,
        }
    }
}

impl ToolCallLifecycle {
    pub(crate) fn dispatch_start(&self) -> Result<DispatchStart> {
        self.dispatch_start_at(None)
    }

    pub(crate) fn dispatch_start_at(
        &self,
        fixture_now: Option<DateTime<Utc>>,
    ) -> Result<DispatchStart> {
        let (selected_service_id, selected_tool_name) = match self.selected_tool_identity.as_ref() {
            Some(selected) => (
                Some(selected.service_id.clone()),
                Some(selected.tool_name.clone()),
            ),
            None => (None, None),
        };
        Ok(DispatchStart {
            header: self
                .accepted_header_doc_id
                .clone()
                .context("dispatch requires an accepted tool header binding")?,
            request: self
                .request_doc_id
                .clone()
                .context("dispatch requires an accepted request binding")?,
            generation: self
                .execution_generation
                .clone()
                .context("dispatch requires the accepted execution generation")?,
            arguments: self
                .arguments
                .clone()
                .context("dispatch requires an accepted argument reference")?,
            agent: self.node_did.clone(),
            requester: self.requester_did.clone(),
            session: self.session_id.clone(),
            doc_id: self
                .doc_id
                .clone()
                .context("dispatch requires a physical tool row")?,
            id: self.tool_call_id.clone(),
            call_id: self.call_id.clone(),
            message_sequence: self.message_sequence,
            name: self.tool_name.clone(),
            selected_service_id,
            selected_tool_name,
            await_mode: self.await_mode.as_str(),
            background_limit: self.background_limit(),
            effect: self.plugin_effect_terminal()?,
            deadline: self.deadline_at,
            attempt_started_at: fixture_now
                .unwrap_or_else(|| unique_dispatch_timestamp(&self.node)),
            prior_start_attempted: Arc::new(AtomicBool::new(false)),
        })
    }

    pub(crate) fn mark_started(&mut self, started_at: DateTime<Utc>) {
        self.state = ToolCallState::Running;
        self.started_at = Some(started_at);
    }

    /// The dispatch reads the request document to fence on its lease, so a
    /// renewal committing meanwhile aborts an attempt; renewals are at least
    /// half a lease apart, and an ambiguous commit (e.g., commit timeout or
    /// lost receipt) also spends a retry from the Standard budget
    /// (`tla/BackgroundAdmissionContention`, `tla/ToolDispatchIdempotentStart`).
    pub(in crate::call::lifecycle) async fn start_running_canonical_with_time(
        &mut self,
        fixture_now: Option<DateTime<Utc>>,
    ) -> Result<()> {
        let admission = if self.await_mode == AwaitMode::Background {
            Some(self.admission_gate().await?)
        } else {
            None
        };
        let start = self.dispatch_start_at(fixture_now)?;
        let admission_ref = admission.as_ref();
        let outcome = self
            .access()?
            .transact_idempotent(
                IdempotentTransactionRetry::Standard,
                "tool_call.start_running_canonical",
                move |txn| {
                    let start = start.clone();
                    Box::pin(async move {
                        start_running_in_txn(txn, &start, fixture_now, admission_ref).await
                    })
                },
            )
            .await?;
        let started_at = outcome
            .started_at()
            .context("accepted tool lifecycle binding was altered or is no longer pending")?;
        self.mark_started(started_at);
        Ok(())
    }
}

#[derive(Clone)]
pub struct DispatchStart {
    header: String,
    request: String,
    generation: String,
    arguments: gents_protocol::output::PayloadRef,
    agent: String,
    requester: Option<String>,
    session: String,
    doc_id: String,
    id: String,
    call_id: Option<String>,
    message_sequence: u32,
    name: String,
    selected_service_id: Option<String>,
    selected_tool_name: Option<String>,
    await_mode: &'static str,
    background_limit: gents_protocol::job::BackgroundLimit,
    effect: Option<super::super::plugin_effect::PluginEffectTerminal>,
    deadline: DateTime<Utc>,
    attempt_started_at: DateTime<Utc>,
    prior_start_attempted: Arc<AtomicBool>,
}

pub(crate) async fn start_running_in_txn(
    txn: &ConfigApplyTxn<'_>,
    start: &DispatchStart,
    fixture_now: Option<DateTime<Utc>>,
    admission: Option<&crate::call::hook::persistence::AdmissionGuard>,
) -> Result<DispatchStartOutcome> {
    let lease_now = fixture_now.unwrap_or_else(Utc::now);
    if let Some(effect) = &start.effect {
        super::super::plugin_effect::validate_parent(
            txn,
            &effect.parent,
            &start.header,
            &start.generation,
            start.message_sequence,
            start.deadline,
            true,
        )
        .await?;
        let (arguments, _) = super::super::plugin_effect::arguments_in_txn(
            txn,
            &effect.parent,
            &start.doc_id,
            &start.generation,
            &start.id,
            &start.name,
        )
        .await?;
        anyhow::ensure!(
            arguments == start.arguments,
            "plugin effect dispatch arguments changed"
        );
    } else {
        let (message, _) = gents_session::session::load_canonical_message_in_txn(
            txn,
            &start.header,
            &start.agent,
            start.requester.as_deref(),
        )
        .await?;
        anyhow::ensure!(
            message.session_id == start.session
                && message.request_doc_id.as_deref() == Some(start.request.as_str())
                && message.role == MessageRole::Assistant
                && message.outcome == OutputOutcome::Complete
                && message.sequence == start.message_sequence
                && matches!(message.publication, MessagePublication::RequestExecution {
                    execution_generation: ref accepted_generation
                } if accepted_generation == &start.generation)
                && message.blocks.iter().any(|block| matches!(block,
                    MessageBlock::ToolCall { tool_call_doc_id, id: block_id,
                        call_id: block_call_id, name: block_name,
                        arguments: block_arguments, .. }
                    if tool_call_doc_id == &start.doc_id && block_id == &start.id
                        && block_call_id == &start.call_id && block_name == &start.name
                        && block_arguments == &start.arguments)),
            "accepted header does not bind this exact dispatch"
        );
        let request_row = {
            use gents_protocol::document_query::{
                fields::agent_request as fields, Filter, Query, Selection,
            };
            let rendered = Query::select(
                Selection::doc_id()
                    .field(fields::REQUESTER_DID)
                    .field(fields::LIFECYCLE_STATE)
                    .field(fields::EXECUTION_GENERATION)
                    .field(fields::EXECUTION_LEASE_EXPIRES_AT)
                    .field(fields::INTERRUPT_GENERATION),
            )
            .filter(Filter::eq(fields::DOC_ID, &start.request))
            .filter(Filter::eq(fields::NODE_DID, &start.agent))
            .filter(Filter::eq(fields::SESSION_ID, &start.session))
            .filter(gents_protocol::document_query::filed_under_session(
                &start.agent,
                &start.session,
            ))
            .limit(2)
            .render();
            txn.run(&rendered).await?
        };
        let rows = request_row["data"]["AgentRequest"]
            .as_array()
            .context("dispatch request lookup omitted rows")?;
        anyhow::ensure!(rows.len() == 1, "dispatch request is missing or ambiguous");
        let row = &rows[0];
        if row["requester_did"].as_str() != start.requester.as_deref()
            || RequestLifecycleState::parse_opt(row["lifecycle_state"].as_str())
                != Some(RequestLifecycleState::Processing)
            || row["execution_generation"].as_str() != Some(start.generation.as_str())
            || gents_session::request::interrupt::request_interrupted_at_in_txn(
                txn,
                &start.agent,
                &start.session,
                row["interrupt_generation"].as_i64(),
            )
            .await?
            .is_some()
        {
            return Err(ToolDispatchRejection::LostRequestOwnership.into());
        }
        let expiry = row["execution_lease_expires_at"]
            .as_str()
            .context("dispatch request lease deadline missing")?;
        let expiry = DateTime::parse_from_rfc3339(expiry)?.with_timezone(&Utc);
        anyhow::ensure!(expiry > lease_now, "dispatch request lease has expired");
    }

    let physical = {
        use gents_protocol::document_query::{
            fields::agent_tool_call as fields, Filter, Query, Selection,
        };
        let requester_scope = match start.requester.as_ref() {
            Some(requester) => Filter::eq(fields::REQUESTER_DID, requester),
            None => Filter::is_null(fields::REQUESTER_DID),
        };
        let rendered = Query::select(
            Selection::doc_id()
                .field(fields::TOOL_CALL_ID)
                .field(fields::TOOL_NAME)
                .field(fields::MESSAGE_SEQUENCE)
                .field(fields::LIFECYCLE_STATE)
                .field(fields::STARTED_AT)
                .field(fields::AWAIT_MODE)
                .field(fields::SELECTED_SERVICE_ID)
                .field(fields::SELECTED_TOOL_NAME),
        )
        .filter(Filter::eq(fields::DOC_ID, &start.doc_id))
        .filter(Filter::eq(fields::REQUEST_DOC_ID, &start.request))
        .filter(Filter::eq(fields::SESSION_ID, &start.session))
        .filter(gents_protocol::document_query::filed_under_session(
            &start.agent,
            &start.session,
        ))
        .filter(Filter::eq(fields::NODE_DID, &start.agent))
        .filter(requester_scope)
        .limit(2)
        .render();
        txn.run(&rendered).await?
    };
    let physical_rows = physical["data"]["AgentToolCall"]
        .as_array()
        .context("dispatch physical tool lookup omitted rows")?;
    anyhow::ensure!(
        physical_rows.len() == 1,
        "dispatch physical tool is missing or ambiguous"
    );
    let prior_unconfirmed_start = if txn.prior_commit_unconfirmed() {
        start.prior_start_attempted.load(Ordering::Acquire)
    } else {
        start.prior_start_attempted.store(false, Ordering::Release);
        false
    };
    let observed = observe_dispatch_row(
        &physical_rows[0],
        &ObservedDispatchExpectation {
            tool_call_id: &start.id,
            tool_name: &start.name,
            message_sequence: start.message_sequence,
            await_mode: start.await_mode,
            require_await_mode_in_binding: false,
            selected_service_id: start.selected_service_id.as_deref(),
            selected_tool_name: start.selected_tool_name.as_deref(),
            require_selected_in_binding: false,
            expected_deadline: None,
            attempt_started_at: start.attempt_started_at,
            prior_start_attempted: prior_unconfirmed_start,
        },
    );

    match observed.decision {
        DispatchStartDecision::Reject => return Ok(DispatchStartOutcome::Rejected),
        DispatchStartDecision::Reuse => {
            let started_at = observed
                .stored_started_at
                .context("running dispatch reuse requires stored started_at")?;
            return Ok(DispatchStartOutcome::Reused(started_at));
        }
        DispatchStartDecision::Start => {}
    }

    if start.await_mode == "background" {
        let admission = admission.context("a background dispatch needs its admission gate")?;
        crate::call::hook::persistence::reserve_background_slot_in_txn(
            admission,
            txn,
            &start.request,
            crate::call::hook::persistence::BackgroundSlot::Requested,
            start.background_limit,
            "",
        )
        .await?;
    }
    let update = {
        use gents_protocol::document_query::{
            fields::agent_tool_call as fields, Filter, Input, Update,
        };
        let requester_scope = match start.requester.as_ref() {
            Some(requester) => Filter::eq(fields::REQUESTER_DID, requester),
            None => Filter::is_null(fields::REQUESTER_DID),
        };
        let filter = Filter::eq(fields::DOC_ID, &start.doc_id)
            .and(Filter::eq(fields::REQUEST_DOC_ID, &start.request))
            .and(Filter::eq(fields::SESSION_ID, &start.session))
            .and(gents_protocol::document_query::filed_under_session(
                &start.agent,
                &start.session,
            ))
            .and(Filter::eq(fields::NODE_DID, &start.agent))
            .and(Filter::eq(fields::TOOL_CALL_ID, &start.id))
            .and(Filter::eq(fields::TOOL_NAME, &start.name))
            .and(Filter::eq(fields::MESSAGE_SEQUENCE, start.message_sequence))
            .and(Filter::eq(fields::LIFECYCLE_STATE, "pending"))
            .and(requester_scope);
        let started_at = start
            .attempt_started_at
            .to_rfc3339_opts(SecondsFormat::Nanos, true);
        let mut input = Input::new()
            .set(fields::LIFECYCLE_STATE, "running")
            .set(fields::STARTED_AT, started_at)
            .set(fields::AWAIT_MODE, start.await_mode);
        input = match start.selected_service_id.as_deref() {
            Some(service_id) => input.set(fields::SELECTED_SERVICE_ID, service_id),
            None => input.set_null(fields::SELECTED_SERVICE_ID),
        };
        input = match start.selected_tool_name.as_deref() {
            Some(tool_name) => input.set(fields::SELECTED_TOOL_NAME, tool_name),
            None => input.set_null(fields::SELECTED_TOOL_NAME),
        };
        let rendered = Update::doc(&start.doc_id, input).filter(filter).render();
        txn.run(&rendered).await?
    };
    Ok(
        if update["data"]["update_AgentToolCall"]
            .as_array()
            .is_some_and(|rows| !rows.is_empty())
        {
            start.prior_start_attempted.store(true, Ordering::Release);
            DispatchStartOutcome::Started(start.attempt_started_at)
        } else {
            DispatchStartOutcome::Rejected
        },
    )
}
