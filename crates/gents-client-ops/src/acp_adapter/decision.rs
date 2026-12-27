//! Lean `AcpAdapter`.

use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_session::plugin_approval::Answer;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Method {
    Initialize,
    SessionNew,
    SessionLoad,
    SessionPrompt,
    SessionCancel,
    Other,
}

impl Method {
    pub(super) fn parse(name: &str) -> Self {
        match name {
            "initialize" => Self::Initialize,
            "session/new" => Self::SessionNew,
            "session/load" => Self::SessionLoad,
            "session/prompt" => Self::SessionPrompt,
            "session/cancel" => Self::SessionCancel,
            _ => Self::Other,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum RequestAction {
    DispatchInitialize,
    DispatchSessionNew,
    DispatchSessionLoad,
    DispatchPrompt,
    DispatchCancel,
    Ignore,
    RejectNotInitialized,
    RejectAlreadyInitialized,
    RejectUnknownSession,
    RejectBusy,
    RejectMethodNotFound,
}

pub(super) fn admit_request(
    initialized: bool,
    method: Method,
    session_known: bool,
    turn_active: bool,
) -> RequestAction {
    match (initialized, method) {
        (false, Method::Initialize) => RequestAction::DispatchInitialize,
        (false, Method::SessionCancel) => RequestAction::Ignore,
        (false, _) => RequestAction::RejectNotInitialized,
        (true, Method::Initialize) => RequestAction::RejectAlreadyInitialized,
        (true, Method::SessionNew) => RequestAction::DispatchSessionNew,
        (true, Method::SessionLoad) => {
            if turn_active {
                RequestAction::RejectBusy
            } else {
                RequestAction::DispatchSessionLoad
            }
        }
        (true, Method::SessionPrompt) => {
            if !session_known {
                RequestAction::RejectUnknownSession
            } else if turn_active {
                RequestAction::RejectBusy
            } else {
                RequestAction::DispatchPrompt
            }
        }
        (true, Method::SessionCancel) => {
            if session_known && turn_active {
                RequestAction::DispatchCancel
            } else {
                RequestAction::Ignore
            }
        }
        (true, Method::Other) => RequestAction::RejectMethodNotFound,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum TerminalState {
    Completed,
    Interrupted,
    Failed,
    Dead,
    Superseded,
}

impl TerminalState {
    pub(super) fn from_lifecycle(state: RequestLifecycleState) -> Option<Self> {
        match state {
            RequestLifecycleState::Completed => Some(Self::Completed),
            RequestLifecycleState::Interrupted => Some(Self::Interrupted),
            RequestLifecycleState::Failed => Some(Self::Failed),
            RequestLifecycleState::Dead => Some(Self::Dead),
            RequestLifecycleState::Superseded => Some(Self::Superseded),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum PromptOutcome {
    EndTurn,
    Cancelled,
    Error,
}

pub(super) fn turn_outcome(state: TerminalState, cancel_requested: bool) -> PromptOutcome {
    if cancel_requested {
        return PromptOutcome::Cancelled;
    }
    match state {
        TerminalState::Interrupted => PromptOutcome::Cancelled,
        TerminalState::Completed | TerminalState::Superseded => PromptOutcome::EndTurn,
        TerminalState::Failed | TerminalState::Dead => PromptOutcome::Error,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum GentsToolStatus {
    Pending,
    Running,
    Completed,
    Error,
    Cancelled,
    Unknown,
}

impl GentsToolStatus {
    pub(super) fn parse(status: &str) -> Self {
        match status.trim().to_ascii_lowercase().as_str() {
            "pending" | "queued" => Self::Pending,
            "running" | "in_progress" | "active" => Self::Running,
            "completed" | "ok" | "succeeded" => Self::Completed,
            "error" | "failed" | "denied" => Self::Error,
            "cancelled" | "canceled" | "interrupted" => Self::Cancelled,
            _ => Self::Unknown,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    Pending,
    InProgress,
    Completed,
    Failed,
}

pub(super) fn tool_status(status: GentsToolStatus) -> ToolStatus {
    match status {
        GentsToolStatus::Pending => ToolStatus::Pending,
        GentsToolStatus::Running | GentsToolStatus::Unknown => ToolStatus::InProgress,
        GentsToolStatus::Completed => ToolStatus::Completed,
        GentsToolStatus::Error | GentsToolStatus::Cancelled => ToolStatus::Failed,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ToolEmission {
    None,
    Create,
    Update,
}

pub(super) fn tool_update(
    seen_before: bool,
    status_changed: bool,
    output_changed: bool,
) -> ToolEmission {
    if !seen_before {
        ToolEmission::Create
    } else if status_changed || output_changed {
        ToolEmission::Update
    } else {
        ToolEmission::None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum DeltaAction {
    None,
    EmitSuffix,
    ResetAndEmit,
}

pub(super) fn stream_delta(
    prefix_matches: bool,
    emitted_len: u64,
    observed_len: u64,
) -> DeltaAction {
    if observed_len == 0 {
        DeltaAction::None
    } else if prefix_matches {
        if emitted_len < observed_len {
            DeltaAction::EmitSuffix
        } else {
            DeltaAction::None
        }
    } else {
        DeltaAction::ResetAndEmit
    }
}

pub(super) fn advance_stream<'a>(emitted: &mut String, observed: &'a str) -> Option<&'a str> {
    let prefix_matches = observed.starts_with(emitted.as_str());
    match stream_delta(prefix_matches, emitted.len() as u64, observed.len() as u64) {
        DeltaAction::None => None,
        DeltaAction::EmitSuffix => {
            let delta = &observed[emitted.len()..];
            emitted.push_str(delta);
            Some(delta)
        }
        DeltaAction::ResetAndEmit => {
            emitted.clear();
            emitted.push_str(observed);
            Some(observed)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum PermissionOutcome {
    SelectedOnce,
    SelectedAlwaysPath,
    SelectedAlwaysFolder,
    SelectedAlwaysInvocation,
    SelectedDeny,
    SelectedUnknown,
    Cancelled,
    TransportError,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ApprovalAnswer {
    Once,
    AlwaysPath,
    AlwaysFolder,
    AlwaysInvocation,
    Deny,
}

impl From<ApprovalAnswer> for Answer {
    fn from(answer: ApprovalAnswer) -> Self {
        match answer {
            ApprovalAnswer::Once => Self::Once,
            ApprovalAnswer::AlwaysPath => Self::AlwaysPath,
            ApprovalAnswer::AlwaysFolder => Self::AlwaysFolder,
            ApprovalAnswer::AlwaysInvocation => Self::AlwaysInvocation,
            ApprovalAnswer::Deny => Self::Deny,
        }
    }
}

pub(super) fn resolve_permission(
    outcome: PermissionOutcome,
    option_offered: bool,
) -> ApprovalAnswer {
    if !option_offered {
        return ApprovalAnswer::Deny;
    }
    match outcome {
        PermissionOutcome::SelectedOnce => ApprovalAnswer::Once,
        PermissionOutcome::SelectedAlwaysPath => ApprovalAnswer::AlwaysPath,
        PermissionOutcome::SelectedAlwaysFolder => ApprovalAnswer::AlwaysFolder,
        PermissionOutcome::SelectedAlwaysInvocation => ApprovalAnswer::AlwaysInvocation,
        PermissionOutcome::SelectedDeny
        | PermissionOutcome::SelectedUnknown
        | PermissionOutcome::Cancelled
        | PermissionOutcome::TransportError => ApprovalAnswer::Deny,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_lean_vocab::families;

    #[test]
    fn request_admission_follows_lean() {
        families::acp_adapter_admit_request::replay(|i| {
            admit_request(i.initialized, i.method, i.session_known, i.turn_active)
        });
    }

    #[test]
    fn turn_outcome_follows_lean() {
        families::acp_adapter_turn_outcome::replay(|i| turn_outcome(i.state, i.cancel_requested));
    }

    #[test]
    fn tool_status_follows_lean() {
        families::acp_adapter_tool_status::replay(|i| tool_status(i.gents_tool_status));
    }

    #[test]
    fn tool_update_emission_follows_lean() {
        families::acp_adapter_tool_update::replay(|i| {
            tool_update(i.seen_before, i.status_changed, i.output_changed)
        });
    }

    #[test]
    fn stream_delta_extraction_follows_lean() {
        families::acp_adapter_stream_deltas::replay(|i| {
            stream_delta(i.prefix_matches, i.emitted_len, i.observed_len)
        });
    }

    #[test]
    fn permission_resolution_follows_lean() {
        families::acp_adapter_resolve_permission::replay(|i| {
            resolve_permission(i.outcome, i.option_offered)
        });
    }
}
