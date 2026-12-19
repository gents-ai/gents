use gents_loop::tool_call_lifecycle::FailureClass;
use gents_protocol::mcp::{CallToolResponse, TaskStatus};
use gents_protocol::tool_call::ToolCallState;

use super::pool::McpCallFailureClass;

pub const DEFAULT_POLL_INTERVAL_MS: u64 = 1_000;
pub const MIN_POLL_INTERVAL_MS: u64 = 100;
pub const MAX_POLL_INTERVAL_MS: u64 = 30_000;
pub const MAX_CONSECUTIVE_POLL_FAILURES: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModernProbeOutcome {
    DiscoveredModern,
    DiscoveredLegacyOnly,
    DiscoveredIncompatible,
    ModernProtocolError,
    AuthRefused,
    NonModernRejection,
    TransportOrServerFailure,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientEraDecision {
    UseModern,
    FallbackToLegacyInitialize,
    FailAuthRefused,
    FailProtocol,
    FailTransport,
}

pub const fn decide_client_era(outcome: ModernProbeOutcome) -> ClientEraDecision {
    match outcome {
        ModernProbeOutcome::DiscoveredModern => ClientEraDecision::UseModern,
        ModernProbeOutcome::DiscoveredLegacyOnly | ModernProbeOutcome::NonModernRejection => {
            ClientEraDecision::FallbackToLegacyInitialize
        }
        ModernProbeOutcome::DiscoveredIncompatible | ModernProbeOutcome::ModernProtocolError => {
            ClientEraDecision::FailProtocol
        }
        ModernProbeOutcome::AuthRefused => ClientEraDecision::FailAuthRefused,
        ModernProbeOutcome::TransportOrServerFailure => ClientEraDecision::FailTransport,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpCallResponseKind {
    Complete,
    InputRequired,
    Task,
}

impl McpCallResponseKind {
    pub const fn of(response: &CallToolResponse) -> Self {
        match response {
            CallToolResponse::Complete(_) => Self::Complete,
            CallToolResponse::InputRequired(_) => Self::InputRequired,
            CallToolResponse::Task(_) => Self::Task,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpCallResponseAction {
    DeliverResult,
    RejectInputRequiredUnsupported,
    RejectUnsolicitedTask,
    HandleTask,
}

pub const fn decide_mcp_call_response(
    tasks_advertised: bool,
    response: McpCallResponseKind,
) -> McpCallResponseAction {
    match response {
        McpCallResponseKind::Complete => McpCallResponseAction::DeliverResult,
        McpCallResponseKind::InputRequired => McpCallResponseAction::RejectInputRequiredUnsupported,
        McpCallResponseKind::Task => {
            if tasks_advertised {
                McpCallResponseAction::HandleTask
            } else {
                McpCallResponseAction::RejectUnsolicitedTask
            }
        }
    }
}

pub const fn mcp_task_status_to_tool_call_state(status: TaskStatus) -> ToolCallState {
    match status {
        TaskStatus::Working | TaskStatus::InputRequired => ToolCallState::Running,
        TaskStatus::Completed => ToolCallState::Completed,
        TaskStatus::Failed => ToolCallState::Failed,
        TaskStatus::Cancelled => ToolCallState::Cancelled,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpTaskCreationAction {
    RunInBackground,
    RunInBackgroundWithAttention,
    SettleInlineCompleted,
    SettleInlineFailed,
}

pub const fn decide_mcp_task_creation(status: TaskStatus) -> McpTaskCreationAction {
    match status {
        TaskStatus::Working => McpTaskCreationAction::RunInBackground,
        TaskStatus::InputRequired => McpTaskCreationAction::RunInBackgroundWithAttention,
        TaskStatus::Completed => McpTaskCreationAction::SettleInlineCompleted,
        TaskStatus::Failed | TaskStatus::Cancelled => McpTaskCreationAction::SettleInlineFailed,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpTaskPollObservation {
    Working,
    InputRequired,
    Completed,
    Failed,
    Cancelled,
    PollTransientFailure,
    PollFatalFailure,
}

impl McpTaskPollObservation {
    pub const fn from_status(status: TaskStatus) -> Self {
        match status {
            TaskStatus::Working => Self::Working,
            TaskStatus::InputRequired => Self::InputRequired,
            TaskStatus::Completed => Self::Completed,
            TaskStatus::Failed => Self::Failed,
            TaskStatus::Cancelled => Self::Cancelled,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpTaskPollAction {
    ContinuePolling,
    OpenOrUpdateAttentionAndPoll,
    CloseAttentionAndPoll,
    SettleCompleted,
    SettleFailed,
    SettleCancelled,
    CancelRemoteAndSettleFailed,
    CancelRemoteAndSettleCancelled,
    CancelRemoteAndSettleTimedOut,
}

pub const fn decide_mcp_task_poll_step(
    local_cancelled: bool,
    deadline_exceeded: bool,
    observation: McpTaskPollObservation,
    attention_open: bool,
    failure_budget_exhausted: bool,
) -> McpTaskPollAction {
    if local_cancelled {
        McpTaskPollAction::CancelRemoteAndSettleCancelled
    } else if deadline_exceeded {
        McpTaskPollAction::CancelRemoteAndSettleTimedOut
    } else {
        match observation {
            McpTaskPollObservation::Completed => McpTaskPollAction::SettleCompleted,
            McpTaskPollObservation::Failed => McpTaskPollAction::SettleFailed,
            McpTaskPollObservation::Cancelled => McpTaskPollAction::SettleCancelled,
            McpTaskPollObservation::PollFatalFailure => {
                McpTaskPollAction::CancelRemoteAndSettleFailed
            }
            McpTaskPollObservation::PollTransientFailure => {
                if failure_budget_exhausted {
                    McpTaskPollAction::CancelRemoteAndSettleFailed
                } else {
                    McpTaskPollAction::ContinuePolling
                }
            }
            McpTaskPollObservation::InputRequired => {
                McpTaskPollAction::OpenOrUpdateAttentionAndPoll
            }
            McpTaskPollObservation::Working => {
                if attention_open {
                    McpTaskPollAction::CloseAttentionAndPoll
                } else {
                    McpTaskPollAction::ContinuePolling
                }
            }
        }
    }
}

pub const fn classify_poll_failure(failure: McpCallFailureClass) -> McpTaskPollObservation {
    match failure {
        McpCallFailureClass::TransportDropped
        | McpCallFailureClass::TimedOut
        | McpCallFailureClass::ConnectFailed => McpTaskPollObservation::PollTransientFailure,
        McpCallFailureClass::AuthRefused
        | McpCallFailureClass::ProtocolOrToolError
        | McpCallFailureClass::Cancelled => McpTaskPollObservation::PollFatalFailure,
    }
}

pub const fn poll_failure_to_failure_class(failure: McpCallFailureClass) -> FailureClass {
    match failure {
        McpCallFailureClass::TransportDropped | McpCallFailureClass::ConnectFailed => {
            FailureClass::Transport
        }
        McpCallFailureClass::AuthRefused => FailureClass::PolicyDenied,
        McpCallFailureClass::TimedOut
        | McpCallFailureClass::ProtocolOrToolError
        | McpCallFailureClass::Cancelled => FailureClass::External,
    }
}

pub const fn clamp_poll_interval_ms(server_poll_ms: Option<u64>) -> u64 {
    let raw = match server_poll_ms {
        Some(value) => value,
        None => DEFAULT_POLL_INTERVAL_MS,
    };
    let capped = if raw < MAX_POLL_INTERVAL_MS {
        raw
    } else {
        MAX_POLL_INTERVAL_MS
    };
    if capped > MIN_POLL_INTERVAL_MS {
        capped
    } else {
        MIN_POLL_INTERVAL_MS
    }
}

pub const fn effective_task_lifetime_ms(
    background_lifetime_ms: u64,
    task_ttl_ms: Option<u64>,
) -> u64 {
    match task_ttl_ms {
        Some(ttl) if ttl > 0 => {
            if background_lifetime_ms < ttl {
                background_lifetime_ms
            } else {
                ttl
            }
        }
        _ => background_lifetime_ms,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_client_era_decision_matches_lean() {
        gents_lean_vocab::families::tool_execution_mcp_protocol_decide_client_era::replay::<
            ClientEraDecision,
            ModernProbeOutcome,
        >(|input| decide_client_era(input.outcome));
    }

    #[test]
    fn mcp_call_response_decision_matches_lean() {
        gents_lean_vocab::families::tool_execution_mcp_protocol_decide_mcp_call_response::replay::<
            McpCallResponseAction,
            McpCallResponseKind,
        >(|input| decide_mcp_call_response(input.tasks_advertised, input.response));
    }

    #[test]
    fn mcp_task_status_to_tool_call_state_matches_lean() {
        gents_lean_vocab::families::tool_execution_mcp_protocol_mcp_task_status_to_tool_call_state::replay::<
            TaskStatus,
            ToolCallState,
        >(|input| mcp_task_status_to_tool_call_state(input.mcp_task_status));
    }

    #[test]
    fn mcp_task_creation_decision_matches_lean() {
        gents_lean_vocab::families::tool_execution_mcp_protocol_decide_mcp_task_creation::replay::<
            McpTaskCreationAction,
            TaskStatus,
        >(|input| decide_mcp_task_creation(input.status));
    }

    #[test]
    fn mcp_task_poll_step_decision_matches_lean() {
        gents_lean_vocab::families::tool_execution_mcp_protocol_decide_mcp_task_poll_step::replay::<
            McpTaskPollAction,
            McpTaskPollObservation,
        >(|input| {
            decide_mcp_task_poll_step(
                input.local_cancelled,
                input.deadline_exceeded,
                input.observation,
                input.attention_open,
                input.failure_budget_exhausted,
            )
        });
    }

    #[test]
    fn mcp_task_poll_interval_clamp_matches_lean() {
        gents_lean_vocab::families::contracts_mcp_task_poll_interval::replay(|input| {
            clamp_poll_interval_ms(input.server_poll_ms)
        });
    }

    #[test]
    fn mcp_task_effective_lifetime_matches_lean() {
        gents_lean_vocab::families::contracts_mcp_task_effective_lifetime::replay(|input| {
            effective_task_lifetime_ms(input.background_lifetime_ms, input.task_ttl_ms)
        });
    }

    #[test]
    fn mcp_task_classify_poll_failure_matches_lean() {
        gents_lean_vocab::families::tool_execution_mcp_protocol_classify_poll_failure::replay::<
            McpCallFailureClass,
            McpTaskPollObservation,
        >(|input| classify_poll_failure(input.call_failure));
    }

    #[test]
    fn mcp_task_poll_failure_to_failure_class_matches_lean() {
        gents_lean_vocab::families::tool_execution_mcp_protocol_poll_failure_to_failure_class::replay::<
            McpCallFailureClass,
            FailureClass,
        >(|input| poll_failure_to_failure_class(input.call_failure));
    }
}
