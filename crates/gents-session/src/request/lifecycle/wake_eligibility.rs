use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_protocol::row::AgentRequestRow;
use rapidhash::RapidHashSet;

#[cfg(feature = "embedded-node")]
use anyhow::{Context, Result};
#[cfg(feature = "embedded-node")]
use gents_store::config_client::ConfigApplyTxn;
#[cfg(feature = "embedded-node")]
use rapidhash::RapidHashMap;

pub(crate) const ACTIVE_OR_COMPLETED_INTERACTIVE_STATES: &[&str] = &[
    RequestLifecycleState::Pending.as_str(),
    RequestLifecycleState::Claimed.as_str(),
    RequestLifecycleState::Processing.as_str(),
    RequestLifecycleState::WaitingForBackend.as_str(),
    RequestLifecycleState::ResumingBackend.as_str(),
    RequestLifecycleState::Completed.as_str(),
];

/// Lean `BackgroundCompletion.WakeSkipReason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WakeSkipReason {
    ParentFailed,
    ParentInterrupted,
    AlreadyConsumed,
    SessionMissing,
    SessionClosedOrArchived,
}

impl WakeSkipReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ParentFailed => "parent_failed",
            Self::ParentInterrupted => "parent_interrupted",
            Self::AlreadyConsumed => "already_consumed",
            Self::SessionMissing => "session_missing",
            Self::SessionClosedOrArchived => "session_closed_or_archived",
        }
    }

    pub fn settlement_reason(self) -> &'static str {
        match self {
            Self::ParentFailed => "not resumed: the parent request failed",
            Self::ParentInterrupted => "not resumed: the parent request was interrupted",
            Self::AlreadyConsumed => "notifications already consumed",
            Self::SessionMissing => "not resumed: session is missing",
            Self::SessionClosedOrArchived => "not resumed: session is closed or archived",
        }
    }
}

/// Lean `BackgroundCompletion.CompletionWakeDisposition`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionWakeDisposition {
    Wake,
    SettleWithoutWake(WakeSkipReason),
}

impl CompletionWakeDisposition {
    pub fn skip_reason(self) -> Option<WakeSkipReason> {
        match self {
            Self::Wake => None,
            Self::SettleWithoutWake(reason) => Some(reason),
        }
    }
}

/// Lean `BackgroundCompletion.completionWakeDisposition`.
pub fn completion_wake_disposition(
    parent_state: RequestLifecycleState,
    session_exists: bool,
    session_open: bool,
    parent_has_later_active_or_completed_turn: bool,
    parent_redrivable: bool,
    completion_already_consumed: bool,
) -> CompletionWakeDisposition {
    if !session_exists {
        CompletionWakeDisposition::SettleWithoutWake(WakeSkipReason::SessionMissing)
    } else if !session_open {
        CompletionWakeDisposition::SettleWithoutWake(WakeSkipReason::SessionClosedOrArchived)
    } else if completion_already_consumed {
        CompletionWakeDisposition::SettleWithoutWake(WakeSkipReason::AlreadyConsumed)
    } else if parent_state == RequestLifecycleState::Interrupted
        && !parent_has_later_active_or_completed_turn
    {
        CompletionWakeDisposition::SettleWithoutWake(WakeSkipReason::ParentInterrupted)
    } else if matches!(
        parent_state,
        RequestLifecycleState::Failed | RequestLifecycleState::Dead
    ) && !parent_has_later_active_or_completed_turn
        && !parent_redrivable
    {
        CompletionWakeDisposition::SettleWithoutWake(WakeSkipReason::ParentFailed)
    } else {
        CompletionWakeDisposition::Wake
    }
}

/// Lean `BackgroundCompletion.claimWakeDisposition`.
pub fn claim_wake_disposition(
    parent_state: RequestLifecycleState,
    session_exists: bool,
    session_open: bool,
    parent_has_later_active_or_completed_turn: bool,
    parent_redrivable: bool,
    has_unacknowledged_notifications: bool,
) -> CompletionWakeDisposition {
    completion_wake_disposition(
        parent_state,
        session_exists,
        session_open,
        parent_has_later_active_or_completed_turn,
        parent_redrivable,
        !has_unacknowledged_notifications,
    )
}

/// Lean `BackgroundCompletion.RedriveDecision`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RedriveDecision {
    Ineligible,
    Coalesced,
    Deferred,
    Redriven,
}

impl RedriveDecision {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ineligible => "ineligible",
            Self::Coalesced => "coalesced",
            Self::Deferred => "deferred",
            Self::Redriven => "redriven",
        }
    }
}

/// Lean `BackgroundCompletion.redriveCandidateEligible`.
#[allow(clippy::too_many_arguments)]
pub fn redrive_candidate_decision(
    budget_open: bool,
    session_exists: bool,
    session_open: bool,
    is_session_head: bool,
    has_unacknowledged_notifications: bool,
    parent_failed: bool,
    explicitly_resumed: bool,
    pending_sibling: bool,
    backoff_due: bool,
) -> RedriveDecision {
    if !budget_open
        || !session_exists
        || !session_open
        || !is_session_head
        || !has_unacknowledged_notifications
        || (parent_failed && !explicitly_resumed)
    {
        RedriveDecision::Ineligible
    } else if pending_sibling {
        RedriveDecision::Coalesced
    } else if !backoff_due {
        RedriveDecision::Deferred
    } else {
        RedriveDecision::Redriven
    }
}

/// Lean `BackgroundCompletion.selectRedriveBatch`: filters non-redrivable rows
/// and deduplicates per session BEFORE applying `limit`, returning `(batch, has_more_eligible)`.
pub fn select_redrive_batch<T, K, S, D>(
    limit: usize,
    rows: Vec<T>,
    session_key: S,
    decision: D,
) -> (Vec<T>, bool)
where
    K: Eq + std::hash::Hash,
    S: Fn(&T) -> K,
    D: Fn(&T) -> RedriveDecision,
{
    let mut seen = RapidHashSet::default();
    let mut selected = Vec::with_capacity(limit.min(rows.len()));
    let mut has_more_eligible = false;
    for row in rows {
        if decision(&row) != RedriveDecision::Redriven {
            continue;
        }
        if !seen.insert(session_key(&row)) {
            continue;
        }
        if selected.len() < limit {
            selected.push(row);
        } else {
            has_more_eligible = true;
            break;
        }
    }
    (selected, has_more_eligible)
}

pub fn session_is_open(session: &gents_protocol::session::AgentSession) -> bool {
    session.archived_at.is_none() && session.closed_at.is_none() && session.stopped_at.is_none()
}

pub fn is_failed_or_interrupted_parent(state: RequestLifecycleState) -> bool {
    matches!(
        state,
        RequestLifecycleState::Failed
            | RequestLifecycleState::Dead
            | RequestLifecycleState::Interrupted
    )
}

#[cfg(feature = "embedded-node")]
#[derive(Debug, Clone)]
pub struct ParentWakeContext {
    pub parent_state: RequestLifecycleState,
    pub session_exists: bool,
    pub session_open: bool,
    pub parent_has_later_active_or_completed_turn: bool,
    pub parent_redrivable: bool,
}

#[cfg(feature = "embedded-node")]
impl ParentWakeContext {
    pub fn parent_blocks_wake(&self) -> bool {
        self.parent_state == RequestLifecycleState::Interrupted
            || (matches!(
                self.parent_state,
                RequestLifecycleState::Failed | RequestLifecycleState::Dead
            ) && !self.parent_redrivable)
    }
}

#[cfg(feature = "embedded-node")]
#[derive(Debug, Default, Clone)]
pub struct AcknowledgedNotifications {
    acknowledged_by_wake: RapidHashMap<String, u64>,
    any_completed_interactive_max_user_sequence: Option<u64>,
    later_completed_interactive_max_user_sequence: Option<u64>,
}

#[cfg(feature = "embedded-node")]
impl AcknowledgedNotifications {
    pub fn from_maps(
        acknowledged_by_wake: RapidHashMap<String, u64>,
        any_completed_interactive_max_user_sequence: Option<u64>,
        later_completed_interactive_max_user_sequence: Option<u64>,
    ) -> Self {
        Self {
            acknowledged_by_wake,
            any_completed_interactive_max_user_sequence,
            later_completed_interactive_max_user_sequence,
        }
    }

    /// A notification is consumed if a completed wake acknowledged it, or if a
    /// completed interactive turn saw it in the transcript. Earlier queued
    /// interactive work that arrived before a pending wake (`created_at <= wake.created_at`)
    /// runs ahead of the wake in FIFO order (`CompletionContinuation.claimContinuation?`)
    /// without consuming notifications bound to that wake.
    pub fn is_consumed(
        &self,
        message_key: &str,
        sequence: u64,
        bound_to_current_wake: bool,
    ) -> bool {
        if self
            .acknowledged_by_wake
            .get(message_key)
            .is_some_and(|cutoff| sequence <= *cutoff)
        {
            return true;
        }
        let interactive_cutoff = if bound_to_current_wake {
            self.later_completed_interactive_max_user_sequence
        } else {
            self.any_completed_interactive_max_user_sequence
        };
        interactive_cutoff.is_some_and(|interactive_seq| sequence < interactive_seq)
    }
}

#[cfg(feature = "embedded-node")]
fn effective_parent_state(
    raw_state: RequestLifecycleState,
    interrupt_generation: Option<i64>,
    marker_generation: Option<i64>,
) -> RequestLifecycleState {
    if !raw_state.is_terminal()
        && marker_generation.is_some_and(|current| {
            crate::session::interrupt_marker::running_interrupted(interrupt_generation, current)
        })
    {
        RequestLifecycleState::Interrupted
    } else {
        raw_state
    }
}

pub(crate) fn later_interactive_turns_query(
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
    min_created_at: Option<&str>,
) -> gents_protocol::document_query::Query<gents_protocol::document_query::fields::agent_request::Doc>
{
    use gents_protocol::document_query::{
        fields::agent_request as fields, session_scope, Filter, Query, Selection,
    };
    let mut query = Query::select(
        Selection::doc_id()
            .field(fields::REQUEST_ID)
            .field(fields::PURPOSE)
            .field(fields::CREATED_AT),
    )
    .filter(session_scope(node_did, session_id, requester_did))
    .filter(Filter::eq(fields::EXECUTION_ORIGIN, "interactive"))
    .filter(Filter::any_of(
        fields::LIFECYCLE_STATE,
        ACTIVE_OR_COMPLETED_INTERACTIVE_STATES.iter().copied(),
    ));
    if let Some(created_at) = min_created_at {
        query = query.filter(Filter::ge(fields::CREATED_AT, created_at));
    }
    query
}

pub(crate) fn has_later_interactive_turn(
    interactive_rows: &[AgentRequestRow],
    parent_doc_id: &str,
    parent_created_at: Option<&str>,
    parent_request_id: &str,
) -> bool {
    interactive_rows.iter().any(|row| {
        is_later_interactive_turn(row, parent_doc_id, parent_created_at, parent_request_id)
    })
}

fn is_later_interactive_turn(
    candidate: &AgentRequestRow,
    parent_doc_id: &str,
    parent_created_at: Option<&str>,
    parent_request_id: &str,
) -> bool {
    if candidate.doc_id.as_deref() == Some(parent_doc_id) {
        return false;
    }
    if candidate
        .purpose
        .is_some_and(|p| p != gents_protocol::request_admission::RequestPurpose::Normal)
    {
        return false;
    }
    match (candidate.created_at.as_deref(), parent_created_at) {
        (Some(cand_at), Some(parent_at)) => {
            cand_at > parent_at
                || (cand_at == parent_at && candidate.request_id.as_str() > parent_request_id)
        }
        _ => false,
    }
}

#[cfg(feature = "embedded-node")]
pub async fn resolve_originating_parent_doc_id_in_txn(
    txn: &ConfigApplyTxn<'_>,
    wake_doc_id: &str,
) -> Result<Option<String>> {
    use gents_protocol::document_query::{
        fields::agent_request as fields, Filter, Query, Selection,
    };
    let mut current_doc_id = wake_doc_id.to_owned();
    for _ in 0..64 {
        let query = Query::select(
            Selection::doc_id()
                .field(fields::RETRY_PARENT_REQUEST_DOC_ID)
                .field(fields::CAUSED_BY_PARENT_REQUEST_DOC_ID),
        )
        .filter(Filter::eq(fields::DOC_ID, &current_doc_id))
        .limit(1)
        .render();
        let response = txn.run(&query).await?;
        let Some(row) = response
            .pointer("/data/AgentRequest/0")
            .and_then(serde_json::Value::as_object)
        else {
            return Ok(None);
        };
        if let Some(retry_parent) = row
            .get("retry_parent_request_doc_id")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            current_doc_id = retry_parent.to_owned();
            continue;
        }
        return Ok(row
            .get("caused_by_parent_request_doc_id")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned));
    }
    Ok(None)
}

#[cfg(feature = "embedded-node")]
pub async fn load_parent_wake_context_in_txn(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
    parent_request_doc_id: Option<&str>,
    marker_generation: Option<i64>,
) -> Result<ParentWakeContext> {
    use gents_protocol::document_query::{
        fields::agent_request as fields, Filter, Query, Selection,
    };

    let session = gents_store::config_client::agent_session::load_agent_session_row_in_txn(
        txn,
        node_did,
        session_id,
        requester_did,
    )
    .await?;
    let session_exists = session.is_some();
    let session_open = session
        .as_ref()
        .is_some_and(|row| session_is_open(&row.session));

    let Some(parent_doc_id) = parent_request_doc_id else {
        return Ok(ParentWakeContext {
            parent_state: RequestLifecycleState::Completed,
            session_exists,
            session_open,
            parent_has_later_active_or_completed_turn: false,
            parent_redrivable: false,
        });
    };

    let parent_query = Query::select(
        Selection::doc_id()
            .field(fields::REQUEST_ID)
            .field(fields::SESSION_ID)
            .field(fields::LIFECYCLE_STATE)
            .field(fields::CREATED_AT)
            .field(fields::INTERRUPT_GENERATION)
            .field(fields::EXECUTION_ORIGIN)
            .field(fields::RETRY_COUNT)
            .field(fields::INPUT),
    )
    .filter(Filter::eq(fields::DOC_ID, parent_doc_id))
    .limit(2)
    .render();
    let parent_response = txn.run(&parent_query).await?;
    let parent_rows: Vec<AgentRequestRow> =
        serde_json::from_value(parent_response["data"]["AgentRequest"].clone())
            .context("decode parent request row")?;
    let Some(parent_row) = parent_rows.first() else {
        return Ok(ParentWakeContext {
            parent_state: RequestLifecycleState::Completed,
            session_exists,
            session_open,
            parent_has_later_active_or_completed_turn: false,
            parent_redrivable: false,
        });
    };
    let raw_state = parent_row
        .lifecycle_state
        .unwrap_or(RequestLifecycleState::Completed);
    let parent_state = effective_parent_state(
        raw_state,
        parent_row.interrupt_generation,
        marker_generation,
    );

    if !is_failed_or_interrupted_parent(parent_state) {
        return Ok(ParentWakeContext {
            parent_state,
            session_exists,
            session_open,
            parent_has_later_active_or_completed_turn: false,
            parent_redrivable: false,
        });
    }

    let parent_redrivable = if parent_state == RequestLifecycleState::Failed
        && parent_row.execution_origin.as_deref() == Some("scheduled")
        && super::background_wake_recovery::background_queue_key(parent_row)?.is_some()
    {
        let pin = crate::request::retry_budget::read_pins_in_txn(txn, node_did, &[parent_doc_id])
            .await?
            .remove(parent_doc_id);
        let retry_count = parent_row.retry_count.unwrap_or(0);
        crate::request::retry_budget::successor_budget_remains(true, retry_count, pin)
    } else {
        false
    };

    if parent_redrivable {
        return Ok(ParentWakeContext {
            parent_state,
            session_exists,
            session_open,
            parent_has_later_active_or_completed_turn: false,
            parent_redrivable: true,
        });
    }

    let interactive_query = later_interactive_turns_query(
        node_did,
        session_id,
        requester_did,
        parent_row.created_at.as_deref(),
    );
    let interactive_response = txn.run(&interactive_query.render()).await?;
    let interactive_rows: Vec<AgentRequestRow> =
        serde_json::from_value(interactive_response["data"]["AgentRequest"].clone())
            .context("decode interactive request rows")?;
    let parent_has_later_active_or_completed_turn = has_later_interactive_turn(
        &interactive_rows,
        parent_doc_id,
        parent_row.created_at.as_deref(),
        &parent_row.request_id,
    );

    Ok(ParentWakeContext {
        parent_state,
        session_exists,
        session_open,
        parent_has_later_active_or_completed_turn,
        parent_redrivable: false,
    })
}

#[cfg(feature = "embedded-node")]
fn completed_interactive_requests_query(
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
    exclude_request_doc_id: Option<&str>,
) -> gents_protocol::document_query::Query<gents_protocol::document_query::fields::agent_request::Doc>
{
    use gents_protocol::document_query::{
        fields::agent_request as request, session_scope, Filter, Query, Selection,
    };
    let mut query = Query::select(
        Selection::doc_id()
            .field(request::PURPOSE)
            .field(request::CREATED_AT),
    )
    .filter(session_scope(node_did, session_id, requester_did))
    .filter(Filter::eq(
        request::LIFECYCLE_STATE,
        RequestLifecycleState::Completed.as_str(),
    ))
    .filter(Filter::eq(request::EXECUTION_ORIGIN, "interactive"));
    if let Some(exclude) = exclude_request_doc_id {
        query = query.filter(Filter::ne(request::DOC_ID, exclude));
    }
    query
}

#[cfg(feature = "embedded-node")]
async fn interactive_user_sequence_cutoffs_in_txn(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
    interactive_rows: Option<&[serde_json::Value]>,
    wake_created_at: Option<&str>,
    max_sequence: Option<u32>,
) -> Result<(Option<u64>, Option<u64>)> {
    use gents_protocol::document_query::{
        fields::agent_message as message, session_scope, Filter, Query, Selection,
    };
    let mut interactive_doc_ids = Vec::new();
    let mut later_doc_ids = RapidHashSet::default();
    for row in interactive_rows.into_iter().flatten() {
        if !row["purpose"].as_str().is_none_or(|p| p == "normal") {
            continue;
        }
        let Some(doc_id) = row["_docID"].as_str() else {
            continue;
        };
        interactive_doc_ids.push(doc_id.to_owned());
        let is_later = match (row["created_at"].as_str(), wake_created_at) {
            (Some(cand_at), Some(wake_at)) => cand_at > wake_at,
            (_, None) => true,
            _ => false,
        };
        if is_later {
            later_doc_ids.insert(doc_id.to_owned());
        }
    }
    if interactive_doc_ids.is_empty() {
        return Ok((None, None));
    }
    let mut min_user_seq_by_request = RapidHashMap::<String, u64>::default();
    for chunk in interactive_doc_ids.chunks(64) {
        let mut msg_query = Query::select(
            Selection::new()
                .field(message::SEQUENCE)
                .field(message::MESSAGE_KEY)
                .field(message::REQUEST_DOC_ID)
                .field(message::PUBLICATION),
        )
        .filter(session_scope(node_did, session_id, requester_did))
        .filter(Filter::eq(message::ROLE, "user"))
        .filter(Filter::any_of(
            message::REQUEST_DOC_ID,
            chunk.iter().map(String::as_str),
        ));
        if let Some(cutoff) = max_sequence {
            msg_query = msg_query.filter(Filter::le(message::SEQUENCE, cutoff));
        }
        let msg_response = txn.run(&msg_query.render()).await?;
        for row in msg_response
            .pointer("/data/AgentMessage")
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
        {
            if row["message_key"].as_str().is_some_and(
                gents_protocol::background_completion::is_background_completion_notification_message_key,
            ) {
                continue;
            }
            if row["publication"]["kind"].as_str() == Some("tool_delivery") {
                continue;
            }
            if let (Some(req_doc_id), Some(seq)) =
                (row["request_doc_id"].as_str(), row["sequence"].as_u64())
            {
                min_user_seq_by_request
                    .entry(req_doc_id.to_owned())
                    .and_modify(|cur| *cur = (*cur).min(seq))
                    .or_insert(seq);
            }
        }
    }
    let any_max = min_user_seq_by_request.values().copied().max();
    let later_max = min_user_seq_by_request
        .iter()
        .filter(|(doc_id, _)| later_doc_ids.contains(doc_id.as_str()))
        .map(|(_, seq)| *seq)
        .max();
    Ok((any_max, later_max))
}

/// Loads `(any_completed_interactive_max_user_sequence, later_completed_interactive_max_user_sequence)`
/// for completed interactive turns in this session.
#[cfg(feature = "embedded-node")]
pub async fn load_completed_interactive_user_sequence_cutoffs_in_txn(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
    exclude_request_doc_id: Option<&str>,
    wake_created_at: Option<&str>,
    max_sequence: Option<u32>,
) -> Result<(Option<u64>, Option<u64>)> {
    let query = completed_interactive_requests_query(
        node_did,
        session_id,
        requester_did,
        exclude_request_doc_id,
    );
    let response = txn.run(&query.render()).await?;
    interactive_user_sequence_cutoffs_in_txn(
        txn,
        node_did,
        session_id,
        requester_did,
        response
            .pointer("/data/AgentRequest")
            .and_then(serde_json::Value::as_array)
            .map(Vec::as_slice),
        wake_created_at,
        max_sequence,
    )
    .await
}

/// Loads every completed wake's acknowledged notification keys AND the highest
/// user-message sequence of completed interactive turns in this session.
#[cfg(feature = "embedded-node")]
pub async fn load_acknowledged_notifications_in_txn(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
    exclude_request_doc_id: Option<&str>,
    wake_created_at: Option<&str>,
    max_sequence: Option<u32>,
) -> Result<AcknowledgedNotifications> {
    use gents_protocol::document_query::{
        fields::agent_request as request, session_scope, Filter, Query, QuerySet, Selection,
    };

    let scope = session_scope(node_did, session_id, requester_did);
    let mut completed_wakes = Query::select(
        Selection::doc_id()
            .field(request::BACKGROUND_COMPLETION_INPUT_THROUGH_SEQUENCE)
            .field(request::BACKGROUND_COMPLETION_NOTIFICATION_KEYS_JSON),
    )
    .filter(scope)
    .filter(Filter::eq(
        request::LIFECYCLE_STATE,
        RequestLifecycleState::Completed.as_str(),
    ))
    .filter(Filter::not_null(
        request::BACKGROUND_COMPLETION_NOTIFICATION_KEYS_JSON,
    ));
    if let Some(exclude) = exclude_request_doc_id {
        completed_wakes = completed_wakes.filter(Filter::ne(request::DOC_ID, exclude));
    }
    if let Some(cutoff) = max_sequence {
        completed_wakes = completed_wakes.filter(Filter::le(
            request::BACKGROUND_COMPLETION_INPUT_THROUGH_SEQUENCE,
            cutoff,
        ));
    }

    let completed_interactive = completed_interactive_requests_query(
        node_did,
        session_id,
        requester_did,
        exclude_request_doc_id,
    );

    let rendered = QuerySet::new()
        .root("wakes", &completed_wakes)
        .root("interactive", &completed_interactive)
        .render();
    let response = txn.run(&rendered).await?;

    let mut acknowledged_by_wake = RapidHashMap::default();
    if let Some(rows) = response.pointer("/data/wakes").and_then(|v| v.as_array()) {
        for row in rows {
            let Some(keys_json) = row["background_completion_notification_keys_json"].as_str()
            else {
                continue;
            };
            let Some(through) = row["background_completion_input_through_sequence"].as_u64() else {
                continue;
            };
            let keys = super::notification_receipt_keys(keys_json)?;
            for key in keys {
                acknowledged_by_wake
                    .entry(key)
                    .and_modify(|prior: &mut u64| *prior = (*prior).max(through))
                    .or_insert(through);
            }
        }
    }

    let (
        any_completed_interactive_max_user_sequence,
        later_completed_interactive_max_user_sequence,
    ) = interactive_user_sequence_cutoffs_in_txn(
        txn,
        node_did,
        session_id,
        requester_did,
        response
            .pointer("/data/interactive")
            .and_then(|v| v.as_array())
            .map(Vec::as_slice),
        wake_created_at,
        max_sequence,
    )
    .await?;

    Ok(AcknowledgedNotifications {
        acknowledged_by_wake,
        any_completed_interactive_max_user_sequence,
        later_completed_interactive_max_user_sequence,
    })
}

/// Returns whether this session has at least one unacknowledged background
/// completion notification `AgentMessage`.
#[cfg(feature = "embedded-node")]
pub async fn session_has_unacknowledged_notifications_in_txn(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
    wake_doc_id: Option<&str>,
    wake_created_at: Option<&str>,
) -> Result<bool> {
    use gents_protocol::document_query::{
        fields::agent_message as message, session_scope, Query, Selection,
    };
    let ack = load_acknowledged_notifications_in_txn(
        txn,
        node_did,
        session_id,
        requester_did,
        wake_doc_id,
        wake_created_at,
        None,
    )
    .await?;
    let query = Query::select(
        Selection::new()
            .field(message::SEQUENCE)
            .field(message::MESSAGE_KEY)
            .field(message::REQUEST_DOC_ID),
    )
    .filter(session_scope(node_did, session_id, requester_did))
    .filter(gents_protocol::background_completion::notification_message_key_filter())
    .render();
    let response = txn.run(&query).await?;
    let Some(rows) = response
        .pointer("/data/AgentMessage")
        .and_then(|v| v.as_array())
    else {
        return Ok(false);
    };
    Ok(rows.iter().any(|row| {
        let Some(key) = row["message_key"].as_str() else {
            return false;
        };
        let Some(seq) = row["sequence"].as_u64() else {
            return false;
        };
        let bound_to_wake =
            wake_doc_id.is_some_and(|doc_id| row["request_doc_id"].as_str() == Some(doc_id));
        !ack.is_consumed(key, seq, bound_to_wake)
    }))
}

#[cfg(test)]
mod conformance_tests {
    use super::*;

    #[test]
    fn completion_wake_skip_reason_matches_lean_owner() {
        gents_lean_vocab::families::background_completion_completion_wake_skip_reason::replay::<
            RequestLifecycleState,
            String,
        >(|input| {
            completion_wake_disposition(
                input.parent_state,
                input.session_exists,
                input.session_open,
                input.parent_has_later_active_or_completed_turn,
                input.parent_redrivable,
                input.completion_already_consumed,
            )
            .skip_reason()
            .map(|reason| reason.as_str().to_owned())
        });
    }

    #[test]
    fn claim_wake_skip_reason_matches_lean_owner() {
        gents_lean_vocab::families::background_completion_claim_wake_skip_reason::replay::<
            RequestLifecycleState,
            String,
        >(|input| {
            claim_wake_disposition(
                input.parent_state,
                input.session_exists,
                input.session_open,
                input.parent_has_later_active_or_completed_turn,
                input.parent_redrivable,
                input.has_unacknowledged_notifications,
            )
            .skip_reason()
            .map(|reason| reason.as_str().to_owned())
        });
    }

    #[test]
    fn redrive_candidate_eligible_matches_lean_owner() {
        gents_lean_vocab::families::background_completion_redrive_candidate_eligible::replay(
            |input| {
                redrive_candidate_decision(
                    input.budget_open,
                    input.session_exists,
                    input.session_open,
                    input.is_session_head,
                    input.has_unacknowledged_notifications,
                    input.parent_failed,
                    input.explicitly_resumed,
                    input.pending_sibling,
                    input.backoff_due,
                )
                .as_str()
                .to_owned()
            },
        );
    }

    #[test]
    fn redrive_batch_selection_matches_lean_owner() {
        use gents_lean_vocab::families::wake_redrive_sweep_batch_selection;
        wake_redrive_sweep_batch_selection::replay(|input| {
            let limit = usize::try_from(input.limit).expect("batch limit fits usize");
            let (selected, has_more_eligible) = select_redrive_batch(
                limit,
                input.rows.clone(),
                |row| row.session_id,
                |row| {
                    let retry_count = i64::try_from(row.retry_count).unwrap();
                    let max_retries = i64::try_from(row.max_retries).unwrap();
                    let budget_open = crate::request::retry_budget::successor_budget_remains(
                        true,
                        retry_count,
                        Some(max_retries),
                    );
                    let backoff_secs =
                        super::super::background_wake_retry_delay(retry_count).num_seconds() as u64;
                    redrive_candidate_decision(
                        budget_open,
                        row.session_exists,
                        row.session_open,
                        row.is_session_head,
                        row.has_unacknowledged_notifications,
                        row.parent_failed,
                        row.explicitly_resumed,
                        row.pending_sibling,
                        row.elapsed_seconds >= backoff_secs,
                    )
                },
            );
            wake_redrive_sweep_batch_selection::BatchOutput {
                selected_session_ids: selected.into_iter().map(|row| row.session_id).collect(),
                has_more_eligible,
            }
        });
    }
}
