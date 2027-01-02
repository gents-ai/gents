use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::error::Error;

use serde::{Deserialize, Serialize};

use super::NextCall;
use crate::served_target::ServedTurn;
use crate::session::{AgentSession, SessionRowError};

pub type SessionOrderKey = (
    Reverse<Option<String>>,
    Reverse<Option<String>>,
    String,
    Option<String>,
);

pub fn session_order_key(
    updated_at: Option<&str>,
    created_at: Option<&str>,
    session_id: &str,
    requester_did: Option<&str>,
) -> SessionOrderKey {
    (
        Reverse(updated_at.map(str::to_owned)),
        Reverse(created_at.map(str::to_owned)),
        session_id.to_owned(),
        requester_did.map(str::to_owned),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    Open,
    Closed,
    Archived,
}

impl SessionState {
    pub fn of(session: &AgentSession) -> Self {
        if session.archived_at.is_some() {
            Self::Archived
        } else if session.closed_at.is_some() {
            Self::Closed
        } else {
            Self::Open
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Closed => "closed",
            Self::Archived => "archived",
        }
    }
}

/// Why retention keeps a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeepReason {
    NoLimit,
    Unknown,
    LiveRequest,
    OpenWork,
    ActiveGoal,
    NamedBy,
    KeptParent,
    RecentActivity,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetentionPlanInput {
    pub node_did: String,
    pub older_than_secs: u64,
    /// Unix seconds.
    pub now: u64,
    pub include_kept: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RetentionPlanRow {
    pub session_id: String,
    pub agent_did: Option<String>,
    pub title: Option<String>,
    pub last_activity_at: Option<String>,
    pub delete: bool,
    pub reason: Option<KeepReason>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RetentionPlan {
    pub would_delete: usize,
    pub kept: BTreeMap<KeepReason, usize>,
    pub sessions: Vec<RetentionPlanRow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClosedSession {
    pub session_id: String,
    pub session_doc_id: String,
    /// The number of the closing. None when an earlier run removed the marker.
    pub closing: Option<i64>,
}

/// Asks for the removal of sessions the caller has closed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionRemovalInput {
    pub node_did: String,
    pub older_than_secs: u64,
    pub sessions: Vec<ClosedSession>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRemoval {
    pub removed: Vec<String>,
    /// Named, but in use again, open or closed by another run; the caller opens its own again.
    pub kept: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionListInput {
    pub node_did: Option<String>,
    pub requester_did: Option<String>,
    pub session_id: Option<String>,
    pub include_archived: bool,
    pub since: Option<String>,
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OutstandingBackgroundWork {
    pub tool_call_doc_id: String,
    pub tool_call_id: String,
    pub tool_name: String,
    pub request_id: String,
    pub lifecycle_state: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settlement_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SteerStatus {
    Pending,
    Folded,
    Replaced,
    Removed,
    Expired,
    Ran,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SteerReceipt {
    pub request_id: String,
    pub status: SteerStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settled_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub by_request: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_by_turn: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionEntry {
    #[serde(flatten)]
    pub session: AgentSession,
    pub state: SessionState,
    pub request_count: u64,
    /// The turn budget the session's latest request was enforced under, read
    /// from the pin its first claim wrote. Absent before any claim, and for
    /// requests that predate the pin.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_budget: Option<u64>,
    /// Provider turns the latest request dispatched, read from its rendered
    /// captures' turn indices. Absent when nothing was captured.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turns_used: Option<u64>,
    /// Why the latest request ended: its failure reason when it failed, and
    /// its terminal lifecycle state otherwise. Absent while it is still
    /// running.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_reason: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub outstanding_background_work: Vec<OutstandingBackgroundWork>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub turn_targets: Vec<ServedTurn>,
    /// What became of each message sent to steer this session, oldest first.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub steers: Vec<SteerReceipt>,
}

/// The turn a session's latest request is reported with. `budget` is the
/// claim-pinned allowance, `used` the turns actually dispatched, and `end_reason`
/// the terminal reason; every part is absent when the row that carries it is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionTurnReport {
    pub budget: Option<u64>,
    pub used: Option<u64>,
    pub end_reason: Option<String>,
}

/// An absent `requester_did` selects the session of that node and id whatever
/// its requester; a present one must match the session's requester exactly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionRef {
    pub node_did: String,
    pub session_id: String,
    pub requester_did: Option<String>,
}

/// Which messages of a session to read. Without `tail` a page runs forward from
/// the start of the selection, or from `cursor`; with it, the page holds the
/// selection's newest messages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionHistoryInput {
    pub session: SessionRef,
    pub limit: Option<u32>,
    pub tail: bool,
    /// Inclusive.
    pub from_sequence: Option<u32>,
    /// Inclusive.
    pub to_sequence: Option<u32>,
    /// Inclusive RFC 3339 time, to the second.
    pub since: Option<String>,
    /// Exclusive RFC 3339 time, to the second.
    pub until: Option<String>,
    /// The `next_cursor` of an earlier page.
    pub cursor: Option<String>,
    /// What tools returned, in the message text; without it a result is its
    /// tool and state.
    pub tool_output: bool,
    pub details: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SessionHistoryMessage {
    pub sequence: u32,
    pub role: String,
    pub created_at: String,
    pub text: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<serde_json::Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tool_results: Vec<serde_json::Value>,
    /// Present when `text` is only a part of the message.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_offset: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_complete: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_doc_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payload_references: Option<Vec<crate::output::PayloadRef>>,
}

/// Messages in reading order.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SessionHistoryPage {
    pub messages: Vec<SessionHistoryMessage>,
    pub session_id: String,
    pub next_cursor: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub has_older: bool,
    /// The `to_sequence` of the page before this one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub older_to_sequence: Option<u32>,
}

#[derive(Debug, thiserror::Error)]
pub enum HistorySelectionError {
    #[error("limit must be 1 through {longest}, got {limit}")]
    Limit { limit: u32, longest: u32 },
    #[error("from_sequence ({from}) must be <= to_sequence ({to})")]
    Range { from: u32, to: u32 },
    #[error("{field} must be an RFC 3339 time such as 2026-12-29T09:00:00Z, got {value:?}")]
    Time { field: &'static str, value: String },
    #[error("since must be at least a second before until")]
    Times,
    #[error("invalid transcript cursor; pass the next_cursor of an earlier page unchanged")]
    Cursor,
    #[error("tail cannot be combined with cursor; omit cursor to read the latest messages, or pass to_sequence to page earlier")]
    TailWithCursor,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRenameInput {
    pub session: SessionRef,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionRenameReceipt {
    pub node_did: String,
    pub session_id: String,
    pub title: String,
}

/// An absent `expected_revision` fences the change at the revision the
/// operation read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionArchiveInput {
    pub session: SessionRef,
    pub expected_revision: Option<u64>,
    pub archived: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionForkBoundary {
    UserTurn(u32),
    BeforeMessage {
        message_key: String,
        child_session_id: String,
        client_did: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionForkInput {
    pub source: SessionRef,
    pub boundary: SessionForkBoundary,
    pub target_agent_did: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct SessionForkCopied {
    pub messages: u32,
    pub tool_calls: u32,
    pub tool_results: u32,
    pub compaction_entries: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionForkReceipt {
    pub node_did: String,
    pub source_session_id: String,
    pub session_id: String,
    pub copied: Option<SessionForkCopied>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStopStatus {
    Stopping,
    StopRequested,
}

impl SessionStopStatus {
    pub fn of(interrupted_a_request: bool) -> Self {
        if interrupted_a_request {
            Self::Stopping
        } else {
            Self::StopRequested
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stopping => "stopping",
            Self::StopRequested => "stop_requested",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionStopReceipt {
    pub node_did: String,
    pub session_id: String,
    pub status: SessionStopStatus,
    pub interrupted_request_id: Option<String>,
    pub drained_request_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionResumeReceipt {
    pub node_did: String,
    pub session_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionAccessRole {
    Reader,
    Replier,
}

impl SessionAccessRole {
    pub const ALL: [Self; 2] = [Self::Reader, Self::Replier];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Reader => "reader",
            Self::Replier => "replier",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|role| role.as_str() == value)
    }
}

pub const SESSION_ACCESS_GRANT_PATH: &str = "/sessions/access/grant";
pub const SESSION_ACCESS_REVOKE_PATH: &str = "/sessions/access/revoke";
pub const SESSION_REMOVAL_PATH: &str = "/sessions/remove";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionAccessInput {
    pub session: SessionRef,
    pub subject_did: String,
    pub role: SessionAccessRole,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionAccessListInput {
    pub session: Option<SessionRef>,
    pub include_revoked: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionAccessGrantView {
    pub doc_id: String,
    pub session_doc_id: String,
    pub node_did: String,
    pub session_id: String,
    pub agent_did: String,
    pub subject_did: String,
    pub role: SessionAccessRole,
    pub granted_by_did: String,
    pub granted_at: String,
    pub revoked_at: Option<String>,
    pub revoked_by_did: Option<String>,
}

impl SessionAccessGrantView {
    pub fn active(&self) -> bool {
        self.revoked_at.is_none()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionAccessReceipt {
    pub grant: SessionAccessGrantView,
    pub keeps_read: bool,
    pub keeps_reply: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionAccessRevokeReceipt {
    pub session_doc_id: String,
    pub node_did: String,
    pub session_id: String,
    pub subject_did: String,
    pub role: SessionAccessRole,
    pub kept_read: bool,
    pub kept_reply: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ResumeBlocker {
    Requests,
    ToolCalls,
    BackgroundExecutions,
    Processes,
    PluginJobs,
}

impl ResumeBlocker {
    fn describe(self) -> &'static str {
        match self {
            Self::Requests => "session work is still settling",
            Self::ToolCalls => "a tool call of the session is still settling",
            Self::BackgroundExecutions => "a background execution of the session is still active",
            Self::Processes => "a process of the session has not been observed exited",
            Self::PluginJobs => "a plugin job step of the session is still executing",
        }
    }
}

impl std::fmt::Display for ResumeBlocker {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.describe())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SessionOperationError {
    #[error("{0} is required")]
    FieldRequired(&'static str),
    #[error("{field} must be a valid DID, got {value:?}")]
    InvalidDid { field: &'static str, value: String },
    #[error("this operation needs an authenticated client identity")]
    IdentityRequired,
    #[error("session {session_id} was not found on node {node_did} in this client's scope")]
    NotFound {
        node_did: String,
        session_id: String,
    },
    #[error("session id {session_id} names more than one session on node {node_did}; name its requester")]
    Ambiguous {
        node_did: String,
        session_id: String,
    },
    #[error("session {session_id} is not a valid session document: {source}")]
    InvalidDocument {
        session_id: String,
        #[source]
        source: SessionRowError,
    },
    #[error("session {session_id} has no requester, so a client cannot change it")]
    RequesterMissing { session_id: String },
    #[error(
        "archive revision {revision} is out of range; read the session for its current revision"
    )]
    RevisionOutOfRange { revision: u64 },
    #[error(transparent)]
    HistorySelection(#[from] HistorySelectionError),
    #[error("session {session_id} belongs to another requester than this caller")]
    RequesterMismatch { session_id: String },
    #[error("session {session_id} has an active request and cannot be forked; interrupt it or fork an earlier turn after it settles")]
    ForkSourceBusy { session_id: String },
    #[error("user turn {at_user_turn} is out of range; session {session_id} has {user_messages} user messages")]
    ForkTurnOutOfRange {
        session_id: String,
        at_user_turn: u32,
        user_messages: u32,
    },
    #[error("the selected message {message_key} is missing, ambiguous or not editable: {reason}")]
    ForkMessageNotEditable { message_key: String, reason: String },
    #[error("the saved edit belongs to another client {client_did}; fork with this client's own identity")]
    ForkClientMismatch { client_did: String },
    #[error(
        "child session id {child_session_id:?} must be nonblank and keep its exact canonical form"
    )]
    ForkChildNotCanonical { child_session_id: String },
    #[error("forking to a different agent is unavailable; fork without naming an agent")]
    CrossAgentForkUnavailable,
    #[error("target agent {agent_did} was not found; name one of the node's enabled agents")]
    AgentUnavailable { agent_did: String },
    #[error("fork {session_id} was created but its access relationships are incomplete; fork recovery completes them")]
    ForkRelationshipsIncomplete {
        session_id: String,
        #[source]
        source: Box<dyn Error + Send + Sync>,
    },
    #[error("fork {session_id} has incomplete relationships and its retained creation intent is required to finish it")]
    ForkRecoveryIntentRequired { session_id: String },
    #[error(
        "the retention list requires the administrator of node {node_did}: other callers do not see every session and what still uses it"
    )]
    NodeAdministratorRequired { node_did: String },
    #[error(
        "session control is supported only on this runtime's own node; {node_did} is another node"
    )]
    RemoteNodeUnsupported { node_did: String },
    #[error("session {session_id} cannot resume yet: {blocker}; read the session and resume after it settles")]
    ResumeBlocked {
        session_id: String,
        blocker: ResumeBlocker,
    },
    #[error("session {session_id} cannot resume: its retained process ownership could not be verified; retry after runtime recovery")]
    ProcessOwnershipUnverifiable {
        session_id: String,
        #[source]
        source: Box<dyn Error + Send + Sync>,
    },
    #[error(transparent)]
    Passthrough(crate::error_chain::PassedThrough),
}

impl SessionOperationError {
    pub fn passthrough<E>(error: E) -> Self
    where
        E: crate::error_chain::PassedSource,
    {
        Self::Passthrough(crate::error_chain::PassedThrough::new(error))
    }

    /// Passes a typed owner error through as itself, the first error on the
    /// chain.
    pub fn passthrough_error<E>(error: E) -> Self
    where
        E: Error + Send + Sync + 'static,
    {
        Self::Passthrough(crate::error_chain::PassedThrough::error(error))
    }

    pub fn code(&self) -> &'static str {
        match self {
            Self::FieldRequired(_) => "field_required",
            Self::InvalidDid { .. } => "invalid_did",
            Self::IdentityRequired => "identity_required",
            Self::NotFound { .. } => "session_not_found",
            Self::Ambiguous { .. } => "session_ambiguous",
            Self::InvalidDocument { .. } => "session_invalid_document",
            Self::RequesterMissing { .. } => "session_requester_missing",
            Self::RevisionOutOfRange { .. } => "archive_revision_out_of_range",
            Self::HistorySelection(_) => "history_selection_invalid",
            Self::RequesterMismatch { .. } => "session_requester_mismatch",
            Self::ForkSourceBusy { .. } => "fork_source_busy",
            Self::ForkTurnOutOfRange { .. } => "fork_turn_out_of_range",
            Self::ForkMessageNotEditable { .. } => "fork_message_not_editable",
            Self::ForkClientMismatch { .. } => "fork_client_mismatch",
            Self::ForkChildNotCanonical { .. } => "fork_child_not_canonical",
            Self::CrossAgentForkUnavailable => "cross_agent_fork_unavailable",
            Self::AgentUnavailable { .. } => "agent_unavailable",
            Self::ForkRelationshipsIncomplete { .. } => "fork_relationships_incomplete",
            Self::ForkRecoveryIntentRequired { .. } => "fork_recovery_intent_required",
            Self::RemoteNodeUnsupported { .. } => "remote_node_unsupported",
            Self::NodeAdministratorRequired { .. } => "node_administrator_required",
            Self::ResumeBlocked { .. } => "resume_blocked",
            Self::ProcessOwnershipUnverifiable { .. } => "process_ownership_unverifiable",
            Self::Passthrough(_) => "failed",
        }
    }

    pub fn next_call(&self) -> Option<NextCall> {
        Some(match self {
            Self::Passthrough(_) => return None,
            Self::ForkTurnOutOfRange { .. }
            | Self::ForkMessageNotEditable { .. }
            | Self::ForkChildNotCanonical { .. }
            | Self::CrossAgentForkUnavailable => NextCall::VerbHelp {
                resource: "session",
                verb: "fork",
            },
            Self::FieldRequired(_)
            | Self::InvalidDid { .. }
            | Self::RevisionOutOfRange { .. }
            | Self::HistorySelection(_) => NextCall::ResourceHelp {
                resource: "session",
            },
            Self::IdentityRequired
            | Self::ForkClientMismatch { .. }
            | Self::NodeAdministratorRequired { .. }
            | Self::RemoteNodeUnsupported { .. } => NextCall::Inspect { resource: "node" },
            Self::NotFound { .. } | Self::Ambiguous { .. } | Self::RequesterMismatch { .. } => {
                NextCall::List {
                    resource: "session",
                }
            }
            Self::InvalidDocument { .. }
            | Self::RequesterMissing { .. }
            | Self::ForkRelationshipsIncomplete { .. }
            | Self::ForkRecoveryIntentRequired { .. } => NextCall::Inspect {
                resource: "session",
            },
            Self::ForkSourceBusy { .. }
            | Self::ResumeBlocked { .. }
            | Self::ProcessOwnershipUnverifiable { .. } => NextCall::Inspect {
                resource: "request",
            },
            Self::AgentUnavailable { .. } => NextCall::List { resource: "agent" },
        })
    }

    pub fn source_passthrough(&self) -> Option<&(dyn Error + Send + Sync + 'static)> {
        match self {
            Self::Passthrough(error) => Some(error.get()),
            Self::ForkRelationshipsIncomplete { source, .. }
            | Self::ProcessOwnershipUnverifiable { source, .. } => Some(source.as_ref()),
            _ => None,
        }
    }
}

#[cfg(test)]
mod recap_wire_tests {
    use super::*;

    fn entry(observation: serde_json::Value) -> SessionEntry {
        let session: AgentSession = serde_json::from_value(serde_json::json!({
            "session_id": "s1", "node_did": "n", "requester_did": "u", "agent_did": "a",
            "created_at": "2030-01-01T00:00:00Z", "observation": observation,
        }))
        .unwrap();
        SessionEntry {
            state: SessionState::of(&session),
            session,
            request_count: 1,
            turn_budget: None,
            turns_used: None,
            end_reason: None,
            outstanding_background_work: Vec::new(),
            turn_targets: Vec::new(),
            steers: Vec::new(),
        }
    }

    #[test]
    fn a_sessions_json_carries_its_recap_as_text_at_and_request_id() {
        let observation = |recap: serde_json::Value| {
            serde_json::json!({
                "last_activity_at": "2030-01-01T00:00:00Z",
                "latest_request": {
                    "request_doc_id": "bae-1", "request_id": "r1", "lifecycle_state": "completed",
                },
                "recap": recap,
            })
        };
        let recap = serde_json::json!({
            "text": "Parser fixed. Next, say whether to ship.",
            "at": "2030-01-01T00:00:05Z",
            "request_id": "r1",
        });

        let shown = serde_json::to_value(entry(observation(recap.clone()))).unwrap();

        assert_eq!(shown["observation"]["recap"], recap);
        let without = serde_json::to_value(entry(serde_json::json!({
            "last_activity_at": "2030-01-01T00:00:00Z",
        })))
        .unwrap();
        assert_eq!(without["observation"]["recap"], serde_json::Value::Null);
        let extra = serde_json::json!({"text": "t", "at": "2030-01-01T00:00:05Z",
            "request_id": "r1", "tone": "calm"});
        assert!(serde_json::from_value::<AgentSession>(serde_json::json!({
            "session_id": "s1", "node_did": "n", "requester_did": "u", "agent_did": "a",
            "created_at": "2030-01-01T00:00:00Z",
            "observation": observation(extra),
        }))
        .is_err());
    }
}
