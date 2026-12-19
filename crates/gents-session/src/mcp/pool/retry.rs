use gents_protocol::mcp::ToolAnnotations;

use crate::mcp::client::McpClientError;

/// Default per-call retry budget for retry-safe MCP `call_tool` calls.
pub const DEFAULT_MCP_CALL_MAX_RETRIES: usize = 1;

/// Global upper bound on retries per MCP `call_tool` invocation.
pub const MAX_ALLOWED_MCP_CALL_RETRIES: usize = 3;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpToolRetryMetadata {
    #[default]
    Absent,
    NonIdempotent,
    ReadOnly,
    Idempotent,
}

impl McpToolRetryMetadata {
    pub fn from_annotations(annotations: Option<&ToolAnnotations>) -> Self {
        match annotations {
            Some(annotations) => {
                Self::from_hints(annotations.read_only_hint, annotations.idempotent_hint)
            }
            None => Self::Absent,
        }
    }

    pub const fn from_hints(read_only_hint: Option<bool>, idempotent_hint: Option<bool>) -> Self {
        match (read_only_hint, idempotent_hint) {
            (_, Some(false)) => Self::NonIdempotent,
            (Some(true), None | Some(true)) => Self::ReadOnly,
            (None | Some(false), Some(true)) => Self::Idempotent,
            (None | Some(false), None) => Self::Absent,
        }
    }

    pub const fn allows_replay(self) -> bool {
        matches!(self, Self::ReadOnly | Self::Idempotent)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct McpCallRetryPolicy {
    pub metadata: McpToolRetryMetadata,
    pub max_retries: usize,
}

impl Default for McpCallRetryPolicy {
    fn default() -> Self {
        Self {
            metadata: McpToolRetryMetadata::Absent,
            max_retries: DEFAULT_MCP_CALL_MAX_RETRIES,
        }
    }
}

impl McpCallRetryPolicy {
    pub const fn for_metadata(metadata: McpToolRetryMetadata) -> Self {
        Self {
            metadata,
            max_retries: DEFAULT_MCP_CALL_MAX_RETRIES,
        }
    }

    pub const fn with_max_retries(mut self, max_retries: usize) -> Self {
        self.max_retries = max_retries;
        self
    }

    pub const fn effective_budget(self) -> usize {
        if self.max_retries < MAX_ALLOWED_MCP_CALL_RETRIES {
            self.max_retries
        } else {
            MAX_ALLOWED_MCP_CALL_RETRIES
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpCallFailureClass {
    TransportDropped,
    AuthRefused,
    ConnectFailed,
    ProtocolOrToolError,
    TimedOut,
    Cancelled,
}

impl McpCallFailureClass {
    pub const fn is_transient_transport(self) -> bool {
        matches!(self, Self::TransportDropped)
    }

    pub fn from_client_error(error: &McpClientError) -> Self {
        match error {
            McpClientError::Transport(_) | McpClientError::StreamClosed => Self::TransportDropped,
            McpClientError::AuthRefused(_) => Self::AuthRefused,
            McpClientError::Timeout(_) => Self::TimedOut,
            McpClientError::Edge(_)
            | McpClientError::UnexpectedStatus { .. }
            | McpClientError::Rpc(_)
            | McpClientError::Protocol(_) => Self::ProtocolOrToolError,
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct McpCallFailure {
    pub(crate) class: McpCallFailureClass,
    pub(crate) message: String,
}

impl McpCallFailure {
    pub const fn class(&self) -> McpCallFailureClass {
        self.class
    }

    pub(crate) fn from_client_error(error: McpClientError) -> Self {
        Self::from_client_error_for("call_tool", error)
    }

    pub(crate) fn from_client_error_for(operation: &str, error: McpClientError) -> Self {
        Self {
            class: McpCallFailureClass::from_client_error(&error),
            message: format!("{operation}: {error}"),
        }
    }

    pub(crate) fn new(class: McpCallFailureClass, message: impl Into<String>) -> Self {
        Self {
            class,
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpCallPhase {
    InitialCall,
    InputRequiredContinuation,
}

impl McpCallPhase {
    pub const fn allows_initial_replay(self) -> bool {
        matches!(self, Self::InitialCall)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpCallRetryDecision {
    FailFinal,
    EvictAndRetry,
}

pub const fn decide_mcp_call_retry_step(
    phase: McpCallPhase,
    metadata: McpToolRetryMetadata,
    failure: McpCallFailureClass,
    budget_available: bool,
) -> McpCallRetryDecision {
    if phase.allows_initial_replay()
        && metadata.allows_replay()
        && failure.is_transient_transport()
        && budget_available
    {
        McpCallRetryDecision::EvictAndRetry
    } else {
        McpCallRetryDecision::FailFinal
    }
}

pub const fn decide_mcp_call_retry_in_phase(
    phase: McpCallPhase,
    policy: McpCallRetryPolicy,
    failure: McpCallFailureClass,
    retries_used: usize,
) -> McpCallRetryDecision {
    decide_mcp_call_retry_step(
        phase,
        policy.metadata,
        failure,
        retries_used < policy.effective_budget(),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpTaskOperation {
    TasksGet,
    TasksCancel,
}

impl McpTaskOperation {
    pub const fn retry_metadata(self) -> McpToolRetryMetadata {
        match self {
            Self::TasksGet => McpToolRetryMetadata::ReadOnly,
            Self::TasksCancel => McpToolRetryMetadata::Idempotent,
        }
    }
}

pub const fn decide_mcp_task_operation_retry(
    operation: McpTaskOperation,
    failure: McpCallFailureClass,
    budget_available: bool,
) -> McpCallRetryDecision {
    decide_mcp_call_retry_step(
        McpCallPhase::InitialCall,
        operation.retry_metadata(),
        failure,
        budget_available,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_task_operation_retry_matches_lean() {
        gents_lean_vocab::families::tool_execution_mcp_retry_decide_mcp_task_operation_retry::replay::<
            McpCallFailureClass,
            McpCallRetryDecision,
            McpTaskOperation,
        >(|input| {
            decide_mcp_task_operation_retry(
                input.operation,
                input.failure,
                input.budget_available,
            )
        });
    }
}
