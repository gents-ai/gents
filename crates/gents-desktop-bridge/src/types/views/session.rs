use serde::Serialize;

use super::operations::DerivedCancelCauseView;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct QuestionReplyView {
    pub source_doc_id: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub answer: Option<gents_protocol::question::QuestionResponse>,
}

/// Observed physical request ownership; absent lifecycle facts remain unknown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct RequestTurnView {
    pub request_doc_id: String,
    pub request_id: String,
    pub settled: Option<bool>,
    /// Dispatch facts for this physical request. Older rows may have none.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub executed_inference: Option<ExecutedInferenceView>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ExecutedInferenceView {
    pub model_name: String,
    pub reasoning_effort: Option<String>,
    pub service_tier: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct MessageView {
    #[serde(skip)]
    pub(crate) anchors_turn_target: bool,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub question_reply: Option<QuestionReplyView>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub started_goal_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub request_turn: Option<RequestTurnView>,
    pub message_key: String,
    pub request_id: Option<String>,
    pub owns_turn: bool,
    pub sequence: Option<i64>,
    pub role: Option<String>,
    pub display_role: Option<String>,
    pub display_content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub captured_context: Option<Vec<gents_protocol::request_input::CapturedContext>>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub attachments: Option<Vec<gents_protocol::request_input::AttachmentReference>>,
    /// The skills its request selected, which gents takes from the opening
    /// `/name` lines and strips from the text; shown so a sent message still
    /// says which skills shaped the reply.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub selected_skill_ids: Option<Vec<String>>,
    pub reasoning: Option<String>,
    pub has_tool_calls: bool,
    pub has_tool_results: bool,
    /// Durable even while an immutable dependency is still replicating.
    pub reconstruction_state: ReconstructionState,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub reconstruction_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub denied_dependency_doc_id: Option<String>,
    pub runtime_control: bool,
    /// The request whose input this entry publishes; for a folded entry, the
    /// folded request.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub input_request_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub origin: Option<RequestOriginView>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub input_text: Option<String>,
    pub timestamp: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct GoalRetryPresentationView {
    pub cause: String,
    pub attempt: i64,
    pub max: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct CompletionResultRangeView {
    #[cfg_attr(feature = "typegen", ts(type = "number"))]
    pub start_byte: u64,
    #[cfg_attr(feature = "typegen", ts(type = "number"))]
    pub end_byte: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum RequestOriginView {
    #[serde(rename_all = "camelCase")]
    SessionMessage {
        #[serde(skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "typegen", ts(optional))]
        display_body: Option<String>,
        sender_node_did: Option<String>,
        sender_session_id: Option<String>,
        sender_request_id: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Trigger {
        display_body: Option<String>,
        trigger_id: String,
        trigger_kind: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    GoalContinuation {
        retry: Option<GoalRetryPresentationView>,
        goal_id: Option<String>,
        sequence: Option<i64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "typegen", ts(optional))]
        wrapup: Option<bool>,
    },
    #[serde(rename_all = "camelCase")]
    BackgroundCompletion {
        notification: bool,
        tool_call_id: Option<String>,
        reason: Option<String>,
        result_range: Option<CompletionResultRangeView>,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "typegen", ts(optional))]
        tool_call_doc_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "typegen", ts(optional))]
        tool_name: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "typegen", ts(optional))]
        status_kind: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum ReconstructionState {
    Ready,
    Loading,
    Denied,
    Invalid,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct MessageReconstructionView {
    pub state: ReconstructionState,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub denied_dependency_doc_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ToolCallView {
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub node_did: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub request_turn: Option<RequestTurnView>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub background_available: Option<bool>,
    pub tool_call_key: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub tool_call_doc_id: Option<String>,
    pub request_id: Option<String>,
    pub message_sequence: Option<i64>,
    pub tool_name: Option<String>,
    pub tool_call_id: Option<String>,
    pub args: Option<String>,
    pub partial_output_tail: Option<String>,
    pub result: Option<String>,
    pub reconstruction: MessageReconstructionView,
    pub status: Option<String>,
    pub lifecycle_state: Option<String>,
    pub await_mode: Option<String>,
    pub started_at: Option<String>,
    pub deadline_at: Option<String>,
    pub completed_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub denial: Option<CommandDenialView>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub cancel_cause: Option<DerivedCancelCauseView>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub job_progress: Option<gents_protocol::job::JobProgress>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub job_handle: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub job_state: Option<gents_protocol::job::JobState>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub job_origin: Option<gents_protocol::job::JobOrigin>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub job_outcome: Option<gents_protocol::job::JobOutcome>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    #[cfg_attr(feature = "typegen", ts(as = "Option<Vec<String>>", optional))]
    pub job_next_calls: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct CommandDenialView {
    pub category: String,
    pub category_label: String,
    pub rule_id: String,
    pub reason_line: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub denied_command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub denied_argument: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub denied_subcommand: Option<String>,
    pub diagnostic: String,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ToolDiffLineView {
    pub kind: ToolDiffLineKind,
    pub text: String,
    /// Line in the tool's reported excerpt, not a location inferred from arguments.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub line_number: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum ToolDiffLineKind {
    Added,
    Removed,
    Context,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum ToolPresentationView {
    #[serde(rename_all = "camelCase")]
    Command {
        command: String,
        exit_code: Option<i64>,
        timed_out: bool,
        failed: bool,
        duration_ms: Option<i64>,
        cwd: Option<String>,
        execution_mode: Option<String>,
        network_mode: Option<String>,
        stdout: String,
        stderr: String,
        fallback_output: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    FileRead {
        operation: String,
        target: Option<String>,
        returned_count: Option<i64>,
        total_count: Option<i64>,
        truncated: bool,
        body: String,
        fallback_output: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    FileEdit {
        operation: String,
        path: Option<String>,
        /// Only a successful, non-preview native file result confirms a mutation.
        #[serde(skip_serializing_if = "Option::is_none", default)]
        #[cfg_attr(feature = "typegen", ts(optional = nullable))]
        applied: Option<bool>,
        /// Execution-node path; reveal only when that node is local.
        #[cfg_attr(feature = "typegen", ts(optional = nullable))]
        reveal_path: Option<String>,
        created: Option<bool>,
        replacements_applied: Option<i64>,
        diff: Vec<ToolDiffLineView>,
        fallback_output: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Agent {
        action: String,
        name: Option<String>,
        session_id: Option<String>,
        description: Option<String>,
        output: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Process {
        action: String,
        target: Option<String>,
        description: Option<String>,
        output: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Mcp {
        service_id: Option<String>,
        selected_tool_name: Option<String>,
        arguments: Option<String>,
        output: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Generic {
        summary: Option<String>,
        input: Option<String>,
        output: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct RenderedToolCallView {
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub node_did: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub request_turn: Option<RequestTurnView>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub background_available: Option<bool>,
    pub item_key: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub tool_call_doc_id: Option<String>,
    pub tool_name: String,
    pub status_kind: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub request_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub tool_call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub await_mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub started_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub deadline_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub completed_at: Option<String>,
    pub presentation: ToolPresentationView,
    pub reconstruction: MessageReconstructionView,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub partial_output_tail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub denial: Option<CommandDenialView>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub cancel_cause: Option<DerivedCancelCauseView>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub job_progress: Option<gents_protocol::job::JobProgress>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub job_handle: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub job_state: Option<gents_protocol::job::JobState>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub job_origin: Option<gents_protocol::job::JobOrigin>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub job_outcome: Option<gents_protocol::job::JobOutcome>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    #[cfg_attr(feature = "typegen", ts(as = "Option<Vec<String>>", optional))]
    pub job_next_calls: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct PendingQueueEntryView {
    pub request_doc_id: String,
    pub request_id: String,
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub selected_skill_ids: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub captured_context: Option<Vec<gents_protocol::request_input::CapturedContext>>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub attachments: Option<Vec<gents_protocol::request_input::AttachmentReference>>,
    pub editable: bool,
    pub steerable: bool,
    pub edit_group: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct PendingTurnView {
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub question_reply: Option<QuestionReplyView>,
    pub request_id: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub started_goal_id: Option<String>,
    #[serde(skip)]
    #[cfg_attr(feature = "typegen", ts(skip))]
    pub(crate) request_doc_id: Option<String>,
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub captured_context: Option<Vec<gents_protocol::request_input::CapturedContext>>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub attachments: Option<Vec<gents_protocol::request_input::AttachmentReference>>,
    pub selected_skill_ids: Vec<String>,
    pub lifecycle_state: Option<gents_protocol::request_lifecycle::RequestLifecycleState>,
    /// The request whose transcript published this as a folded entry; it is
    /// that turn's input, not a turn.
    pub folded_into_request_id: Option<String>,
    pub origin: Option<RequestOriginView>,
    pub created_at: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct FoldedInputView {
    pub request_id: String,
    pub folded_into_request_id: String,
}

/// Read-only presentation of the latest request's terminal facts; the
/// request remains the owner.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct RequestOutcomeView {
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub stopped_before_running: Option<bool>,
    pub failure_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub cancel_cause: Option<DerivedCancelCauseView>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum RenderedTimelineItem {
    #[serde(rename_all = "camelCase")]
    UserMessage {
        #[serde(skip_serializing_if = "Option::is_none", default)]
        #[cfg_attr(feature = "typegen", ts(optional = nullable))]
        question_reply: Option<QuestionReplyView>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        #[cfg_attr(feature = "typegen", ts(optional = nullable))]
        started_goal_id: Option<String>,
        item_key: String,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        #[cfg_attr(feature = "typegen", ts(optional = nullable))]
        request_id: Option<String>,
        owns_turn: bool,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        #[cfg_attr(feature = "typegen", ts(optional = nullable))]
        input_request_id: Option<String>,
        sequence: Option<i64>,
        content: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        #[cfg_attr(feature = "typegen", ts(optional = nullable))]
        captured_context: Option<Vec<gents_protocol::request_input::CapturedContext>>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        #[cfg_attr(feature = "typegen", ts(optional = nullable))]
        attachments: Option<Vec<gents_protocol::request_input::AttachmentReference>>,
        /// The skills its request selected, which gents takes from the opening
        /// `/name` lines and strips from the text; shown so a sent message still
        /// says which skills shaped the reply.
        #[serde(skip_serializing_if = "Option::is_none", default)]
        #[cfg_attr(feature = "typegen", ts(optional = nullable))]
        selected_skill_ids: Option<Vec<String>>,
        timestamp: Option<String>,
        reconstruction: MessageReconstructionView,
    },
    #[serde(rename_all = "camelCase")]
    AssistantMessage {
        #[serde(skip_serializing_if = "Option::is_none", default)]
        #[cfg_attr(feature = "typegen", ts(optional = nullable))]
        request_turn: Option<RequestTurnView>,
        item_key: String,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        #[cfg_attr(feature = "typegen", ts(optional = nullable))]
        request_id: Option<String>,
        sequence: Option<i64>,
        content: Option<String>,
        reasoning: Option<String>,
        timestamp: Option<String>,
        reconstruction: MessageReconstructionView,
    },
    #[serde(rename_all = "camelCase")]
    ToolGroup {
        item_key: String,
        message_sequence: Option<i64>,
        tools: Vec<RenderedToolCallView>,
    },
    #[serde(rename_all = "camelCase")]
    RequestContextReductionSummary {
        item_key: String,
        sequence: i64,
        request_doc_id: String,
        request_id: String,
        reduction_count: i64,
        compacted_count: i64,
        repaired_count: i64,
        latest_estimated_input_tokens: Option<i64>,
        latest_timestamp: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    SessionCompaction {
        item_key: String,
        sequence: i64,
        messages_compacted: Option<i64>,
        original_tokens: Option<i64>,
        compacted_tokens: Option<i64>,
        timestamp: Option<String>,
        /// What the model reads in place of the compacted messages, so the
        /// person can see what the agent still knows of them.
        #[serde(skip_serializing_if = "Option::is_none", default)]
        #[cfg_attr(feature = "typegen", ts(optional = nullable))]
        summary: Option<String>,
        /// The files the compacted messages read and modified, as the
        /// compaction kept them for the model.
        #[serde(skip_serializing_if = "Option::is_none", default)]
        #[cfg_attr(feature = "typegen", ts(optional = nullable))]
        files_read: Option<Vec<String>>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        #[cfg_attr(feature = "typegen", ts(optional = nullable))]
        files_modified: Option<Vec<String>>,
    },
    #[serde(rename_all = "camelCase")]
    TurnTarget {
        item_key: String,
        request_id: String,
        sequence: i64,
        backend_id: String,
        model_name: String,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        #[cfg_attr(feature = "typegen", ts(optional = nullable))]
        notice: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    PendingUserTurn {
        #[serde(skip_serializing_if = "Option::is_none", default)]
        #[cfg_attr(feature = "typegen", ts(optional = nullable))]
        question_reply: Option<QuestionReplyView>,
        item_key: String,
        request_id: String,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        #[cfg_attr(feature = "typegen", ts(optional = nullable))]
        started_goal_id: Option<String>,
        content: String,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        #[cfg_attr(feature = "typegen", ts(optional = nullable))]
        captured_context: Option<Vec<gents_protocol::request_input::CapturedContext>>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        #[cfg_attr(feature = "typegen", ts(optional = nullable))]
        attachments: Option<Vec<gents_protocol::request_input::AttachmentReference>>,
        selected_skill_ids: Vec<String>,
        lifecycle_state: Option<gents_protocol::request_lifecycle::RequestLifecycleState>,
        folded_into_request_id: Option<String>,
        origin: Option<RequestOriginView>,
        created_at: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    AutomatedInput {
        item_key: String,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        #[cfg_attr(feature = "typegen", ts(optional = nullable))]
        request_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        #[cfg_attr(feature = "typegen", ts(optional = nullable))]
        input_request_id: Option<String>,
        sequence: Option<i64>,
        origin: RequestOriginView,
        content: Option<String>,
        timestamp: Option<String>,
        reconstruction: MessageReconstructionView,
    },
    #[serde(rename_all = "camelCase")]
    LiveAssistant {
        item_key: String,
        content: Option<String>,
        reasoning: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct RetryEligibilityView {
    pub eligible: bool,
    pub denial_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SessionCompactionView {
    pub compaction_key: String,
    pub sequence: Option<i64>,
    pub messages_compacted: Option<i64>,
    pub original_tokens: Option<i64>,
    pub compacted_tokens: Option<i64>,
    pub created_at: Option<String>,
    /// The transcript row that marks this compaction, and the message it is
    /// drawn after, so a list of compactions can open the session there.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub item_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub message_sequence: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SessionContextComponentsView {
    pub messages: i64,
    pub documents: i64,
    pub tool_schemas: i64,
    pub additional_parameters: i64,
    pub output_schema: i64,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SessionRequestContextView {
    pub request_id: String,
    pub call_id: String,
    pub call_sequence: i64,
    pub turn_index: i64,
    pub attempt: i64,
    pub estimator: String,
    pub estimated_input_tokens: i64,
    pub context_window: i64,
    pub compaction_threshold_tokens: i64,
    pub configured_max_output_tokens: Option<i64>,
    pub effective_max_output_tokens: Option<i64>,
    pub compaction_reason: String,
    pub pre_compaction_input_tokens: Option<i64>,
    pub components: SessionContextComponentsView,
}

/// Observable context pressure for the session; `last_request` is exact,
/// prompt-free accounting at the most recent provider boundary.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SessionContextView {
    /// True when durable rows were read to exhaustion; false means only the
    /// bounded page.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub transcript_totals_exact: Option<bool>,
    pub estimated_durable_tokens: i64,
    pub estimated_conversation_tokens: i64,
    pub context_window: i64,
    /// Why the configured window is not usable; `context_window` is the
    /// runtime default only.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub context_window_error: Option<String>,
    pub compaction_threshold: f64,
    pub compaction_threshold_tokens: i64,
    pub compaction_strategy: String,
    pub durable_message_count: i64,
    pub provider_message_count: i64,
    pub total_compacted_messages: i64,
    pub session_compaction_count: Option<i64>,
    pub request_reduction_history_loaded: bool,
    pub compactions: Vec<SessionCompactionView>,
    pub last_request: Option<SessionRequestContextView>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SessionTimelinePageView {
    pub total_items: i64,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub total_items_exact: Option<bool>,
    pub page_items: i64,
    pub has_older: bool,
    pub has_newer: bool,
    pub oldest_item_key: Option<String>,
    pub newest_item_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub query_count: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub queried_rows: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub message_query_limit: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub tool_call_query_limit: Option<i64>,
}

/// Where a transcript rows read starts: the newest rows, or the rows before,
/// after or around a message number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, serde::Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum SessionRowsWindow {
    Tip,
    Before { sequence: i64 },
    After { sequence: i64 },
    Around { sequence: i64 },
}

/// A stretch of a session's display rows, in order, and the message numbers
/// the read proves. Inside `[coveredFrom, coveredThrough]` a number without a
/// row is empty, not unread; `coveredThrough: null` reaches the newest
/// message. `complete` is false when the read came from this computer's copy
/// of a session still arriving, so a later read can add rows inside the span.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SessionRowsView {
    pub session_id: String,
    pub node_did: Option<String>,
    pub rows: Vec<RenderedTimelineItem>,
    pub covered_from: Option<i64>,
    pub covered_through: Option<i64>,
    pub has_older: bool,
    pub has_newer: bool,
    pub complete: bool,
    /// Why this client cannot read the session; no rows come with it.
    pub unreadable: Option<String>,
    pub query_count: i64,
}

/// One message the person sent: its number in the session, its first words
/// and when it was sent. `text` is empty for one of only attachments.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SessionOutlineMessage {
    pub sequence: i64,
    pub text: String,
    pub selected_skill_ids: Option<Vec<String>>,
    pub timestamp: Option<String>,
}

/// The messages the person sent in a session, oldest first, without the
/// replies or tool calls between them. A very long session gives its newest.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SessionOutlineView {
    pub session_id: String,
    pub node_did: String,
    pub messages: Vec<SessionOutlineMessage>,
    /// Why this client cannot read the session; no messages come with it.
    pub unreadable: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SessionProjectionRevisionView {
    pub store_version: u64,
    pub provenance_version: u64,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SessionLiveTextPatchView {
    pub mode: String,
    pub value: String,
    pub byte_len: usize,
    pub hash: String,
}
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SessionLiveDeltaView {
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub live_cursor: Option<String>,
    pub outcome: String,
    pub revision: SessionProjectionRevisionView,
    pub request_id: String,
    pub turn_state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub inference_activity: Option<String>,
    /// The model the provider refused, while `inference_activity` is
    /// `credits_required`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub inference_refused_model: Option<String>,
    pub status: Option<String>,
    pub content: Option<SessionLiveTextPatchView>,
    pub reasoning: Option<SessionLiveTextPatchView>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct DesktopSessionSnapshot {
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub live_cursor: Option<String>,
    pub session_id: String,
    pub node_did: Option<String>,
    pub agent_did: Option<String>,
    pub title: Option<String>,
    pub preview_text: Option<String>,
    pub status: Option<String>,
    /// The session's Goal state from the one owner `desktop_session_goal`
    /// also returns (Lean `SessionObservation.State`): only `observed`
    /// carries a Goal or its verified absence. `None` means this snapshot's
    /// read of it did not complete (Lean `ReadOutcome.incomplete`): a reader
    /// folds it as such (`SessionObservation.step`), so it never shows a Goal
    /// or its absence as current.
    pub goal: Option<crate::types::SessionGoalState>,
    pub turn_state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub inference_activity: Option<String>,
    /// The model the provider refused, while `inference_activity` is
    /// `credits_required`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub inference_refused_model: Option<String>,
    pub latest_request_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub latest_request_doc_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub latest_executed_inference: Option<ExecutedInferenceView>,
    pub retry_eligibility: RetryEligibilityView,
    pub latest_request_outcome: Option<RequestOutcomeView>,
    pub pending_turn: Option<PendingTurnView>,
    pub queued_turns: Vec<PendingTurnView>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub pending_queue: Option<Vec<PendingQueueEntryView>>,
    pub folded_inputs: Vec<FoldedInputView>,
    pub context: SessionContextView,
    pub timeline_items: Vec<RenderedTimelineItem>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub timeline_page: Option<SessionTimelinePageView>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub projection_revision: Option<SessionProjectionRevisionView>,
    #[serde(skip_serializing)]
    #[cfg_attr(feature = "typegen", ts(skip))]
    pub messages: Vec<MessageView>,
    #[serde(skip_serializing)]
    #[cfg_attr(feature = "typegen", ts(skip))]
    pub tool_calls: Vec<ToolCallView>,
}
