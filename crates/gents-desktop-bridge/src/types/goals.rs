use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SessionGoalView {
    pub node_did: String,
    pub session_id: String,
    pub session_doc_id: String,
    pub observed_at: String,
    pub goal: Option<GoalControlView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub waiting_question_ids: Option<Vec<String>>,
}

pub use gents_observe::goal::SessionGoalNextAction;

/// One session's Goal state as the desktop reads it from its runtime. The
/// state, its next action and an unknown state's reason come from the
/// `gents::goal` owner (Lean `SessionObservation.State`, `next`, `refusal`);
/// this DTO only carries them. Only `observed` carries a verified Goal or a
/// verified absence.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SessionGoalState {
    Observed {
        observation: Box<SessionGoalView>,
        next: SessionGoalNextAction,
    },
    NoReadableSession {
        next: SessionGoalNextAction,
    },
    Unknown {
        cause: gents_observe::goal::SessionGoalUnknownCause,
        next: SessionGoalNextAction,
        /// The refusal a send or Goal change from this state returns.
        reason: String,
    },
}

/// Decimal strings preserve the runtime's signed 64-bit budgets and counters
/// through JavaScript display and form editing.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct GoalControlView {
    pub goal_id: String,
    pub revision: gents_protocol::goal_control::GoalRevision,
    pub objective: String,
    pub status: String,
    pub token_budget: Option<String>,
    pub max_infrastructure_retries: String,
    pub tokens_used: String,
    pub active_time_seconds: String,
    pub continuation_sequence: String,
    pub wrapup_requested: bool,
    pub wrapup_completed: bool,
    /// What the Agent said it needs when it reported the Goal blocked.
    pub blocked_reason: Option<String>,
    pub last_failure: Option<String>,
    pub completion_evidence: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(tag = "kind", rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
pub enum GoalControlAction {
    Create {
        objective: String,
        #[serde(rename = "tokenBudget")]
        token_budget: Option<String>,
    },
    Edit {
        objective: Option<String>,
        #[serde(rename = "tokenBudget")]
        token_budget: Option<String>,
    },
    Pause {},
    Resume {},
    Stop {},
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GoalControlRequest {
    #[serde(default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub client_did: Option<String>,
    #[serde(default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub command_id: Option<String>,
    pub node_did: String,
    pub session_id: Option<String>,
    pub session_doc_id: Option<String>,
    pub expected: Option<gents_protocol::goal_control::GoalRevision>,
    pub agent_did: Option<String>,
    pub action: GoalControlAction,
    pub cwd: Option<String>,
    #[serde(default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub captured_context: Option<Vec<gents_protocol::request_input::CapturedContext>>,
    #[serde(default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub attachments: Option<Vec<gents_protocol::request_input::RequestAttachment>>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct GoalControlResult {
    pub goal_id: String,
    pub session_id: String,
    pub request_id: Option<String>,
    /// Present only after the runtime confirms the signed opening assignment.
    /// A resumed request is a continuation, even when it has a new request ID.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub started_goal_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub submission_receipt: Option<GoalSubmissionReceipt>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GoalSubmissionQuery {
    pub client_did: String,
    pub node_did: String,
    pub command_id: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GoalSubmissionReceipt {
    pub client_did: String,
    pub node_did: String,
    pub session_id: String,
    pub reference: gents_protocol::goal_control::GoalSubmissionReference,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum GoalSubmissionOutcome {
    Applied { result: Box<GoalControlResult> },
    Rejected { reason: String },
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum GoalSubmissionRecovery {
    Retained {
        node_did: String,
        command_id: String,
        session_id: String,
        /// Why the connected runtime cannot take it now, as a live refusal says.
        #[serde(skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "typegen", ts(optional = nullable))]
        refusal: Option<String>,
    },
    Unconfirmed {
        #[serde(rename = "nodeDid")]
        node_did: String,
        #[serde(rename = "commandId")]
        command_id: String,
    },
    Prepared {
        receipt: GoalSubmissionReceipt,
        outcome: Option<GoalSubmissionOutcome>,
        acknowledged: bool,
    },
}

/// Names a saved message by its request identity, or a saved Goal by its
/// command identity.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SubmissionWithdrawRequest {
    pub client_did: String,
    pub node_did: String,
    pub session_id: String,
    pub submission_id: String,
}

pub use crate::client_runtime::SubmissionWithdrawal;
