//! Lean `AcpAdapter`.

use gents_protocol::output::rows::provider_message_key;
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_protocol::tool_call::ToolCallState;
use gents_protocol::transcript::normalize_markdown_text;
use gents_session::plugin_approval::Answer;
use gents_session::request::streaming::canonical::partial_message_key;
use gents_session::session::CanonicalSelectedSource;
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

#[derive(PartialEq, Eq)]
pub(super) enum StreamSource {
    Selected(CanonicalSelectedSource),
    Terminal(String),
}

impl StreamSource {
    fn matches(&self, observed: &Self) -> bool {
        match (self, observed) {
            (Self::Selected(selected), Self::Terminal(key)) => {
                provider_message_key(&selected.request_doc_id, &selected.source) == *key
                    || partial_message_key(&selected.request_doc_id, &selected.source)
                        .is_ok_and(|recovery| recovery == *key)
            }
            _ => self == observed,
        }
    }
}

#[derive(Default)]
pub(super) struct StreamCursor {
    source: Option<StreamSource>,
    pub(super) emitted_body: String,
    pub(super) emitted_reasoning: String,
}

fn starts_stream(has_source: bool, same_call: bool) -> bool {
    has_source && !same_call
}

impl StreamCursor {
    pub(super) fn select(&mut self, observed: Option<StreamSource>) {
        let same_call = self
            .source
            .as_ref()
            .zip(observed.as_ref())
            .is_some_and(|(current, next)| current.matches(next));
        if starts_stream(observed.is_some(), same_call) {
            self.source = observed;
            self.emitted_body.clear();
            self.emitted_reasoning.clear();
        }
    }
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
    fn stream_selection_follows_lean() {
        families::acp_adapter_starts_stream::replay(|i| {
            use gents_protocol::output::{OutputSource, OutputWriter};
            use gents_protocol::rendered_request::{CaptureScope, CaptureScopeKind};

            let selected = |seq, attempt| CanonicalSelectedSource {
                request_doc_id: "request".into(),
                source: OutputSource::ProviderTurn {
                    scope: CaptureScope {
                        kind: CaptureScopeKind::Inference,
                        seq,
                    },
                    turn_index: 0,
                    attempt,
                },
                writer: OutputWriter::RequestExecution {
                    execution_generation: "generation".into(),
                },
            };

            let first = selected(0, 0);
            let check = |observed| {
                let mut cursor = StreamCursor {
                    source: Some(StreamSource::Selected(first.clone())),
                    emitted_body: "body".into(),
                    emitted_reasoning: "thought".into(),
                };
                cursor.select(observed);
                let reset = cursor.emitted_body.is_empty();
                if reset {
                    assert!(cursor.emitted_reasoning.is_empty());
                } else {
                    assert_eq!(cursor.emitted_body, "body");
                    assert_eq!(cursor.emitted_reasoning, "thought");
                }
                reset
            };
            let changed = u32::from(!i.same_call);
            let observed = |source| i.has_source.then_some(source);
            let reset = check(observed(StreamSource::Selected(selected(0, changed))));
            let reclaimed = selected(changed.into(), 0);
            assert_eq!(
                check(observed(StreamSource::Selected(reclaimed.clone()))),
                reset
            );
            let request = &reclaimed.request_doc_id;
            let source = &reclaimed.source;
            for key in [
                provider_message_key(request, source),
                partial_message_key(request, source).unwrap(),
            ] {
                assert_eq!(check(observed(StreamSource::Terminal(key))), reset);
            }
            reset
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
