//! Lean `AcpAdapter`.

use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_protocol::tool_call::ToolCallState;
use gents_protocol::transcript::normalize_markdown_text;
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
    RejectInvalidRequest,
}

pub(super) fn admit_request(
    initialized: bool,
    has_id: bool,
    method: Method,
    session_known: bool,
    turn_active: bool,
) -> RequestAction {
    match (initialized, has_id, method) {
        (false, false, _) => RequestAction::Ignore,
        (false, true, Method::Initialize) => RequestAction::DispatchInitialize,
        (false, true, _) => RequestAction::RejectNotInitialized,
        (true, false, Method::SessionCancel) => {
            if session_known && turn_active {
                RequestAction::DispatchCancel
            } else {
                RequestAction::Ignore
            }
        }
        (true, false, _) => RequestAction::Ignore,
        (true, true, Method::Initialize) => RequestAction::RejectAlreadyInitialized,
        (true, true, Method::SessionNew) => RequestAction::DispatchSessionNew,
        (true, true, Method::SessionLoad) => {
            if turn_active {
                RequestAction::RejectBusy
            } else {
                RequestAction::DispatchSessionLoad
            }
        }
        (true, true, Method::SessionPrompt) => {
            if !session_known {
                RequestAction::RejectUnknownSession
            } else if turn_active {
                RequestAction::RejectBusy
            } else {
                RequestAction::DispatchPrompt
            }
        }
        (true, true, Method::SessionCancel) => RequestAction::RejectInvalidRequest,
        (true, true, Method::Other) => RequestAction::RejectMethodNotFound,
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
pub(super) enum TurnEndReason {
    None,
    TurnBudget,
    Other,
}

impl TurnEndReason {
    pub(super) fn parse(raw: Option<&str>) -> Self {
        match raw.map(str::trim).filter(|value| !value.is_empty()) {
            None => Self::None,
            Some("turn_budget") => Self::TurnBudget,
            Some(_) => Self::Other,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum PromptOutcome {
    EndTurn,
    MaxTurnRequests,
    Cancelled,
    Error,
}

pub(super) fn turn_outcome(
    state: TerminalState,
    end_reason: TurnEndReason,
    cancel_requested: bool,
) -> PromptOutcome {
    if cancel_requested {
        return PromptOutcome::Cancelled;
    }
    match (state, end_reason) {
        (TerminalState::Interrupted, _) => PromptOutcome::Cancelled,
        (_, TurnEndReason::TurnBudget) => PromptOutcome::MaxTurnRequests,
        (TerminalState::Completed | TerminalState::Superseded, _) => PromptOutcome::EndTurn,
        (TerminalState::Failed | TerminalState::Dead, _) => PromptOutcome::Error,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum GentsToolStatus {
    Pending,
    Running,
    Completed,
    Failed,
    TimedOut,
    Cancelled,
    Unknown,
}

impl GentsToolStatus {
    pub(super) fn from_persisted(raw: &str) -> Self {
        match ToolCallState::from_persisted(raw.trim()) {
            Some(ToolCallState::Pending) => Self::Pending,
            Some(ToolCallState::Running) => Self::Running,
            Some(ToolCallState::Completed) => Self::Completed,
            Some(ToolCallState::Failed) => Self::Failed,
            Some(ToolCallState::TimedOut) => Self::TimedOut,
            Some(ToolCallState::Cancelled) => Self::Cancelled,
            None => Self::Unknown,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ToolStatus {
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
        GentsToolStatus::Failed | GentsToolStatus::TimedOut | GentsToolStatus::Cancelled => {
            ToolStatus::Failed
        }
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
}

pub(super) fn stream_delta(
    prefix_matches: bool,
    emitted_len: u64,
    observed_len: u64,
) -> DeltaAction {
    if observed_len == 0 {
        DeltaAction::None
    } else if emitted_len == 0 || (prefix_matches && emitted_len < observed_len) {
        DeltaAction::EmitSuffix
    } else {
        DeltaAction::None
    }
}

/// Computes the next append-only delta for an ACP chunk stream. When raw
/// streaming text transitions to Markdown-normalized terminal presentation,
/// compares normalized forms so trailing/leading whitespace normalization
/// never duplicates already-streamed content.
pub(super) fn advance_stream(emitted: &mut String, observed: &str) -> Option<String> {
    if observed.starts_with(emitted.as_str()) {
        return match stream_delta(true, emitted.len() as u64, observed.len() as u64) {
            DeltaAction::None => None,
            DeltaAction::EmitSuffix => {
                let delta = observed[emitted.len()..].to_owned();
                emitted.push_str(&delta);
                Some(delta)
            }
        };
    }
    if emitted.is_empty() {
        return match stream_delta(true, 0, observed.len() as u64) {
            DeltaAction::None => None,
            DeltaAction::EmitSuffix => {
                emitted.push_str(observed);
                Some(observed.to_owned())
            }
        };
    }
    let emitted_norm = normalize_markdown_text(emitted);
    let observed_norm = normalize_markdown_text(observed);
    let prefix_matches = !emitted_norm.is_empty() && observed_norm.starts_with(&emitted_norm);
    match stream_delta(
        prefix_matches,
        emitted_norm.len() as u64,
        observed_norm.len() as u64,
    ) {
        DeltaAction::None => None,
        DeltaAction::EmitSuffix => {
            let delta = observed_norm[emitted_norm.len()..].to_owned();
            *emitted = observed_norm;
            Some(delta)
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

impl PermissionOutcome {
    pub(super) fn requested_answer(self) -> Option<Answer> {
        match self {
            Self::SelectedOnce => Some(Answer::Once),
            Self::SelectedAlwaysPath => Some(Answer::AlwaysPath),
            Self::SelectedAlwaysFolder => Some(Answer::AlwaysFolder),
            Self::SelectedAlwaysInvocation => Some(Answer::AlwaysInvocation),
            Self::SelectedDeny => Some(Answer::Deny),
            Self::SelectedUnknown | Self::Cancelled | Self::TransportError => None,
        }
    }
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
            admit_request(
                i.initialized,
                i.has_id,
                i.method,
                i.session_known,
                i.turn_active,
            )
        });
    }

    #[test]
    fn turn_outcome_follows_lean() {
        families::acp_adapter_turn_outcome::replay(|i| {
            turn_outcome(i.state, i.end_reason, i.cancel_requested)
        });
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
            let emitted_len = usize::try_from(i.emitted_len).unwrap();
            let observed_len = usize::try_from(i.observed_len).unwrap();
            let mut emitted = "a".repeat(emitted_len);
            let observed = if i.prefix_matches {
                "a".repeat(observed_len)
            } else {
                "b".repeat(observed_len)
            };
            match advance_stream(&mut emitted, &observed) {
                None => DeltaAction::None,
                Some(_) => DeltaAction::EmitSuffix,
            }
        });
    }

    #[test]
    fn permission_resolution_follows_lean() {
        families::acp_adapter_resolve_permission::replay(|i| {
            resolve_permission(i.outcome, i.option_offered)
        });
    }

    #[test]
    fn live_to_published_normalization_never_duplicates() {
        let mut emitted = String::new();
        assert_eq!(
            advance_stream(&mut emitted, "  Hello\r\n\r\n\r\nworld  "),
            Some("  Hello\r\n\r\n\r\nworld  ".to_owned())
        );
        assert_eq!(advance_stream(&mut emitted, "Hello\n\nworld"), None);
        assert_eq!(
            advance_stream(&mut emitted, "Hello\n\nworld!"),
            Some("!".to_owned())
        );
        assert_eq!(advance_stream(&mut emitted, "Completely rewritten"), None);
    }
}
