use anyhow::{Context, Result};
use gents_protocol::output::PayloadPresentation;
use gents_protocol::tool_call::ToolCallState;
use gents_store::config_client::ConfigApplyTxn;
use rapidhash::{HashMapExt, HashSetExt, RapidHashMap, RapidHashSet};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

pub const INLINE_ERROR_PREVIEW_MAX_BYTES: usize = 300;

pub fn render_presentation(source: &str, presentation: &PayloadPresentation) -> Result<String> {
    match presentation {
        PayloadPresentation::Full => Ok(source.to_owned()),
        PayloadPresentation::Composed { parts } => {
            let mut rendered = String::new();
            for part in parts {
                match part {
                    gents_protocol::output::PresentationPart::Literal { text } => {
                        rendered.push_str(text)
                    }
                    gents_protocol::output::PresentationPart::OutputRange {
                        start_byte,
                        end_byte,
                    } => {
                        let start = usize::try_from(*start_byte)?;
                        let end = usize::try_from(*end_byte)?;
                        anyhow::ensure!(
                            start <= end
                                && end <= source.len()
                                && source.is_char_boundary(start)
                                && source.is_char_boundary(end),
                            "tool presentation range is not a UTF-8 source boundary"
                        );
                        rendered.push_str(&source[start..end]);
                    }
                }
            }
            Ok(rendered)
        }
    }
}

/// Lean `TranscriptViews.ObservedToolCallState`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObservedToolCallState {
    #[default]
    Absent,
    Pending,
    Running,
    Completed,
    Failed,
    TimedOut,
    Cancelled,
}

impl From<Option<ToolCallState>> for ObservedToolCallState {
    fn from(state: Option<ToolCallState>) -> Self {
        match state {
            None => Self::Absent,
            Some(ToolCallState::Pending) => Self::Pending,
            Some(ToolCallState::Running) => Self::Running,
            Some(ToolCallState::Completed) => Self::Completed,
            Some(ToolCallState::Failed) => Self::Failed,
            Some(ToolCallState::TimedOut) => Self::TimedOut,
            Some(ToolCallState::Cancelled) => Self::Cancelled,
        }
    }
}

/// Lean `TranscriptViews.ToolResultPresentation`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TranscriptToolResultPresentation {
    InlineErrorPreview,
    CompactStub,
    Verbatim,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ToolResultPresentationInput {
    pub lifecycle_state: ObservedToolCallState,
    pub status_failed: bool,
    pub has_failure_class: bool,
    pub has_denial_reason: bool,
    pub has_cancel_cause: bool,
    pub output_exceeds_stub: bool,
}

/// Lean `TranscriptViews.toolCallIsFailed`.
pub fn tool_call_is_failed(
    lifecycle_state: ObservedToolCallState,
    status_failed: bool,
    has_failure_class: bool,
    has_denial_reason: bool,
    has_cancel_cause: bool,
) -> bool {
    let state_failed = matches!(
        lifecycle_state,
        ObservedToolCallState::Failed
            | ObservedToolCallState::TimedOut
            | ObservedToolCallState::Cancelled
    );
    state_failed || status_failed || has_failure_class || has_denial_reason || has_cancel_cause
}

/// Lean `TranscriptViews.toolResultPresentation`.
pub fn transcript_tool_result_presentation(
    input: ToolResultPresentationInput,
) -> TranscriptToolResultPresentation {
    if tool_call_is_failed(
        input.lifecycle_state,
        input.status_failed,
        input.has_failure_class,
        input.has_denial_reason,
        input.has_cancel_cause,
    ) {
        TranscriptToolResultPresentation::InlineErrorPreview
    } else if input.output_exceeds_stub {
        TranscriptToolResultPresentation::CompactStub
    } else {
        TranscriptToolResultPresentation::Verbatim
    }
}

#[derive(Debug, Clone, Default)]
pub struct ToolCallOutcomeRow {
    pub doc_id: String,
    pub tool_call_key: Option<String>,
    pub tool_call_id: Option<String>,
    pub tool_name: Option<String>,
    pub lifecycle_state: Option<ToolCallState>,
    pub lifecycle_state_raw: Option<String>,
    pub status: Option<String>,
    pub tool_failure_class: Option<String>,
    pub denial_reason: Option<String>,
    pub cancel_cause: Option<String>,
}

fn nonblank(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|text| !text.is_empty())
}

impl ToolCallOutcomeRow {
    pub fn failure_class(&self) -> Option<&str> {
        nonblank(self.tool_failure_class.as_deref())
    }

    pub fn denial_reason(&self) -> Option<&str> {
        nonblank(self.denial_reason.as_deref())
    }

    pub fn cancel_cause(&self) -> Option<&str> {
        nonblank(self.cancel_cause.as_deref())
    }

    pub fn effective_status(&self) -> Option<&str> {
        nonblank(self.lifecycle_state_raw.as_deref()).or_else(|| nonblank(self.status.as_deref()))
    }

    pub fn status_failed(&self) -> bool {
        nonblank(self.status.as_deref()) == Some("failed")
    }

    pub fn is_failed(&self) -> bool {
        tool_call_is_failed(
            ObservedToolCallState::from(self.lifecycle_state),
            self.status_failed(),
            self.failure_class().is_some(),
            self.denial_reason().is_some(),
            self.cancel_cause().is_some(),
        )
    }

    pub fn presentation(&self, output_exceeds_stub: bool) -> TranscriptToolResultPresentation {
        transcript_tool_result_presentation(ToolResultPresentationInput {
            lifecycle_state: ObservedToolCallState::from(self.lifecycle_state),
            status_failed: self.status_failed(),
            has_failure_class: self.failure_class().is_some(),
            has_denial_reason: self.denial_reason().is_some(),
            has_cancel_cause: self.cancel_cause().is_some(),
            output_exceeds_stub,
        })
    }

    fn from_row_value(row: &Value) -> Result<Self> {
        let doc_id = row["_docID"]
            .as_str()
            .context("tool-call outcome row omitted _docID")?
            .to_owned();
        let string_field = |key: &str| row[key].as_str().map(str::to_owned);
        let lifecycle_state_raw = string_field("lifecycle_state");
        let lifecycle_state = lifecycle_state_raw
            .as_deref()
            .and_then(ToolCallState::from_persisted);
        Ok(Self {
            doc_id,
            tool_call_key: string_field("tool_call_key"),
            tool_call_id: string_field("tool_call_id"),
            tool_name: string_field("tool_name"),
            lifecycle_state,
            lifecycle_state_raw,
            status: string_field("status"),
            tool_failure_class: string_field("tool_failure_class"),
            denial_reason: string_field("denial_reason"),
            cancel_cause: string_field("cancel_cause"),
        })
    }
}

pub async fn load_tool_call_outcomes_in_txn(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
    doc_ids: &[String],
) -> Result<RapidHashMap<String, ToolCallOutcomeRow>> {
    let mut seen = RapidHashSet::new();
    let unique_ids: Vec<&str> = doc_ids
        .iter()
        .map(String::as_str)
        .filter(|id| !id.trim().is_empty() && seen.insert(*id))
        .collect();
    if unique_ids.is_empty() {
        return Ok(RapidHashMap::new());
    }
    let rendered = {
        use gents_protocol::document_query::{
            fields::agent_tool_call as fields, session_scope, Filter, Query, Selection,
        };
        Query::select(
            Selection::doc_id()
                .field(fields::TOOL_CALL_KEY)
                .field(fields::TOOL_CALL_ID)
                .field(fields::TOOL_NAME)
                .field(fields::LIFECYCLE_STATE)
                .field(fields::STATUS)
                .field(fields::TOOL_FAILURE_CLASS)
                .field(fields::DENIAL_REASON)
                .field(fields::CANCEL_CAUSE),
        )
        .filter(session_scope(node_did, session_id, requester_did))
        .filter(Filter::any_of(fields::DOC_ID, unique_ids))
        .render()
    };
    let response = txn.run(&rendered).await?;
    let rows = response["data"]["AgentToolCall"]
        .as_array()
        .context("tool-call outcome query omitted AgentToolCall")?;
    let mut map = RapidHashMap::with_capacity(rows.len());
    for row in rows {
        let outcome = ToolCallOutcomeRow::from_row_value(row)?;
        map.insert(outcome.doc_id.clone(), outcome);
    }
    Ok(map)
}

pub fn harvest_page_tool_outputs(
    loaded: &[(
        gents_protocol::output::TranscriptMessage,
        gents_protocol::message::Message,
    )],
) -> RapidHashMap<String, Option<String>> {
    use gents_protocol::message::{Message, UserContent};
    let mut outputs: RapidHashMap<String, Option<String>> = RapidHashMap::new();
    for (header, message) in loaded {
        let Message::User { content } = message else {
            continue;
        };
        for (index, block) in header.blocks.iter().enumerate() {
            let gents_protocol::output::MessageBlock::ToolResult {
                tool_call_doc_id, ..
            } = block
            else {
                continue;
            };
            let Some(part @ UserContent::ToolResult(_)) = content.get(index) else {
                continue;
            };
            let raw = gents_protocol::transcript::render_message_body_markdown(&Message::User {
                content: vec![part.clone()],
            });
            let harvested = (!raw.trim().is_empty()).then_some(raw);
            let slot = outputs.entry(tool_call_doc_id.clone()).or_insert(None);
            if slot.is_none() && harvested.is_some() {
                *slot = harvested;
            }
        }
    }
    outputs
}

pub async fn load_failed_tool_output_in_txn(
    txn: &ConfigApplyTxn<'_>,
    tool_call_doc_id: &str,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
) -> Result<Option<String>> {
    use gents_store::config_client::TransactionFailure;
    let read = match crate::tool_call::query::result::load_tool_call_read_in_txn(
        txn,
        tool_call_doc_id,
        node_did,
        session_id,
        requester_did,
    )
    .await
    {
        Ok(read) => read,
        Err(error) => {
            if error.config_client_error().is_some() && !error.permission_denied() {
                return Err(error);
            }
            return Ok(None);
        }
    };
    Ok(read
        .raw_result
        .filter(|text| !text.trim().is_empty())
        .or_else(|| {
            read.result
                .as_ref()
                .map(gents_protocol::transcript::render_message_body_markdown)
                .filter(|text| !text.trim().is_empty())
        }))
}

pub async fn cached_failed_tool_output_in_txn(
    txn: &ConfigApplyTxn<'_>,
    cache: &mut RapidHashMap<String, Option<String>>,
    tool_call_doc_id: &str,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
) -> Result<Option<String>> {
    if let Some(cached) = cache.get(tool_call_doc_id) {
        return Ok(cached.clone());
    }
    let loaded =
        load_failed_tool_output_in_txn(txn, tool_call_doc_id, node_did, session_id, requester_did)
            .await?;
    cache.insert(tool_call_doc_id.to_owned(), loaded.clone());
    Ok(loaded)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineErrorPreview {
    pub text: String,
    pub truncated: bool,
}

fn extract_preview_text(raw: &str) -> String {
    if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(raw) {
        if let Some(message) = map
            .get("message")
            .and_then(Value::as_str)
            .and_then(|s| nonblank(Some(s)))
        {
            return message.to_owned();
        }
        if let Some(error) = map
            .get("error")
            .and_then(|value| {
                value
                    .as_str()
                    .or_else(|| value.get("message").and_then(Value::as_str))
            })
            .and_then(|s| nonblank(Some(s)))
        {
            return error.to_owned();
        }
        if let Some(reason) = map
            .get("reason")
            .and_then(Value::as_str)
            .and_then(|s| nonblank(Some(s)))
        {
            return reason.to_owned();
        }
    }
    raw.to_owned()
}

fn collapse_single_line(text: &str) -> String {
    let mut collapsed = String::with_capacity(text.len());
    let mut in_space = true;
    for ch in text.chars() {
        if ch.is_whitespace() {
            if !in_space {
                collapsed.push(' ');
                in_space = true;
            }
        } else if !ch.is_control() {
            collapsed.push(ch);
            in_space = false;
        }
    }
    if collapsed.ends_with(' ') {
        collapsed.pop();
    }
    collapsed
}

fn truncate_utf8_preview(single_line: String, max_bytes: usize) -> InlineErrorPreview {
    if single_line.len() <= max_bytes {
        return InlineErrorPreview {
            text: single_line,
            truncated: false,
        };
    }
    const ELLIPSIS: &str = "…";
    if max_bytes <= ELLIPSIS.len() {
        let cut = gents_loop::compaction::history::floor_char_boundary(&single_line, max_bytes);
        return InlineErrorPreview {
            text: single_line[..cut].to_owned(),
            truncated: true,
        };
    }
    let cut = gents_loop::compaction::history::floor_char_boundary(
        &single_line,
        max_bytes - ELLIPSIS.len(),
    );
    let prefix = single_line[..cut].trim_end();
    InlineErrorPreview {
        text: format!("{prefix}{ELLIPSIS}"),
        truncated: true,
    }
}

pub fn inline_error_preview(
    raw_output: Option<&str>,
    outcome: Option<&ToolCallOutcomeRow>,
    max_bytes: usize,
) -> Option<InlineErrorPreview> {
    let fallback = outcome.and_then(|row| {
        row.denial_reason()
            .or_else(|| row.cancel_cause())
            .or_else(|| row.failure_class())
    });
    let source = raw_output
        .and_then(|raw| nonblank(Some(raw)))
        .map(extract_preview_text)
        .or_else(|| fallback.map(str::to_owned))?;
    let collapsed = collapse_single_line(&source);
    let single_line = if collapsed.is_empty() {
        collapse_single_line(fallback?)
    } else {
        collapsed
    };
    if single_line.is_empty() {
        return None;
    }
    Some(truncate_utf8_preview(single_line, max_bytes))
}

pub fn full_output_recovery_call(session_id: &str, call_id: &str) -> Value {
    json!({"argv": ["output"], "options": {"session_id": session_id, "call_id": call_id}})
}

/// The transcript stub for a successful tool result of `session_id`, the
/// session that owns the call. Its recovery call names that session, so a
/// reader of another session's transcript can run it as shown. When the
/// result is a dispatch receipt, the stub also keeps the receipt's IDs,
/// labelled `result_session_id` and `result_request_id` so they are not
/// mistaken for the owning session.
pub fn compact_tool_result_stub(
    tool_name: &str,
    call_id: &str,
    session_id: &str,
    rendered_output: &str,
) -> String {
    let recovery = full_output_recovery_call(session_id, call_id);
    let (result_session_id, result_request_id) =
        gents_loop::receipt_ids::receipt_ids(rendered_output);
    let result_session = result_session_id
        .map(|id| format!(", result_session_id: {id}"))
        .unwrap_or_default();
    let result_request = result_request_id
        .map(|id| format!(", result_request_id: {id}"))
        .unwrap_or_default();
    let byte_count = rendered_output.len();
    format!(
        "[tool: {tool_name}, call_id: {call_id}{result_session}{result_request}, \
         {byte_count} bytes, omitted in transcript — full output: sessions {recovery}]"
    )
}

pub fn format_transcript_tool_result(
    tool_name: &str,
    call_id: &str,
    session_id: &str,
    rendered_output: &str,
    outcome: Option<&ToolCallOutcomeRow>,
) -> String {
    let compact = compact_tool_result_stub(tool_name, call_id, session_id, rendered_output);
    let output_exceeds_stub = compact.len() < rendered_output.len();
    let decision = outcome.map_or_else(
        || {
            transcript_tool_result_presentation(ToolResultPresentationInput {
                output_exceeds_stub,
                ..Default::default()
            })
        },
        |row| row.presentation(output_exceeds_stub),
    );
    match decision {
        TranscriptToolResultPresentation::Verbatim => rendered_output.to_owned(),
        TranscriptToolResultPresentation::CompactStub => compact,
        TranscriptToolResultPresentation::InlineErrorPreview => {
            let mut parts = vec![
                format!("tool: {tool_name}"),
                format!("call_id: {call_id}"),
                format!(
                    "status: {}",
                    outcome
                        .and_then(ToolCallOutcomeRow::effective_status)
                        .unwrap_or("failed")
                ),
            ];
            if let Some(failure_class) = outcome.and_then(ToolCallOutcomeRow::failure_class) {
                parts.push(format!("failure_class: {failure_class}"));
            }
            if let Some(denial_reason) = outcome.and_then(ToolCallOutcomeRow::denial_reason) {
                let bounded = truncate_utf8_preview(
                    collapse_single_line(denial_reason),
                    INLINE_ERROR_PREVIEW_MAX_BYTES,
                );
                parts.push(format!("denial_reason: {}", bounded.text));
            }
            if let Some(cancel_cause) = outcome.and_then(ToolCallOutcomeRow::cancel_cause) {
                let bounded = truncate_utf8_preview(
                    collapse_single_line(cancel_cause),
                    INLINE_ERROR_PREVIEW_MAX_BYTES,
                );
                parts.push(format!("cancel_cause: {}", bounded.text));
            }
            let has_output = !rendered_output.trim().is_empty();
            if has_output {
                parts.push(format!("{} bytes", rendered_output.len()));
            }
            let preview = inline_error_preview(
                has_output.then_some(rendered_output),
                outcome,
                INLINE_ERROR_PREVIEW_MAX_BYTES,
            );
            let mut out = format!("[{}", parts.join(", "));
            if let Some(preview) = preview {
                out.push_str(" — error: ");
                out.push_str(&preview.text);
            }
            if has_output {
                let recovery = full_output_recovery_call(session_id, call_id);
                out.push_str(" — full output: sessions ");
                out.push_str(&recovery.to_string());
            }
            out.push(']');
            out
        }
    }
}

pub fn insert_failed_tool_fields(
    entry: &mut Map<String, Value>,
    outcome: &ToolCallOutcomeRow,
    session_id: &str,
    call_id: &str,
    raw_output: Option<&str>,
) -> Option<InlineErrorPreview> {
    entry.insert(
        "status".into(),
        json!(outcome.effective_status().unwrap_or("failed")),
    );
    if let Some(failure_class) = outcome.failure_class() {
        entry.insert("failure_class".into(), json!(failure_class));
    }
    if let Some(denial_reason) = outcome.denial_reason() {
        entry.insert("denial_reason".into(), json!(denial_reason));
    }
    if let Some(cancel_cause) = outcome.cancel_cause() {
        entry.insert("cancel_cause".into(), json!(cancel_cause));
    }
    let preview = inline_error_preview(raw_output, Some(outcome), INLINE_ERROR_PREVIEW_MAX_BYTES);
    if let Some(ref preview) = preview {
        entry.insert("error_preview".into(), json!(preview.text));
        if preview.truncated {
            entry.insert("error_preview_truncated".into(), json!(true));
        }
    }
    if raw_output.is_some_and(|text| !text.trim().is_empty()) {
        entry.insert(
            "full_output".into(),
            full_output_recovery_call(session_id, call_id),
        );
    }
    preview
}

#[cfg(test)]
#[path = "tool_presentation_stub_ids_tests.rs"]
mod stub_ids_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transcript_tool_result_presentation_matches_lean() {
        gents_lean_vocab::families::transcript_views_tool_result_presentation::replay::<
            ObservedToolCallState,
            TranscriptToolResultPresentation,
        >(|i| {
            transcript_tool_result_presentation(ToolResultPresentationInput {
                lifecycle_state: i.lifecycle_state,
                status_failed: i.status_failed,
                has_failure_class: i.has_failure_class,
                has_denial_reason: i.has_denial_reason,
                has_cancel_cause: i.has_cancel_cause,
                output_exceeds_stub: i.output_exceeds_stub,
            })
        });
    }

    #[test]
    fn inline_error_preview_collapses_lines_extracts_json_and_truncates_utf8_cleanly() {
        let structured = json!({
            "allowed_values": "x".repeat(500),
            "message": "missing collection EmberRule\n  on line 42",
            "ok": false
        })
        .to_string();
        let preview =
            inline_error_preview(Some(&structured), None, INLINE_ERROR_PREVIEW_MAX_BYTES).unwrap();
        assert_eq!(preview.text, "missing collection EmberRule on line 42");
        assert!(!preview.truncated);

        let multibyte = format!("plugin error: {}", "界".repeat(200));
        let bounded =
            inline_error_preview(Some(&multibyte), None, INLINE_ERROR_PREVIEW_MAX_BYTES).unwrap();
        assert!(bounded.truncated);
        assert!(bounded.text.len() <= INLINE_ERROR_PREVIEW_MAX_BYTES);
        assert!(bounded.text.ends_with('…'));
        assert!(bounded.text.starts_with("plugin error: 界"));

        let denied = ToolCallOutcomeRow {
            lifecycle_state: Some(ToolCallState::Failed),
            lifecycle_state_raw: Some("failed".into()),
            tool_failure_class: Some("commandDenied".into()),
            denial_reason: Some("command 'rm' is forbidden".into()),
            ..Default::default()
        };
        let fallback = inline_error_preview(None, Some(&denied), INLINE_ERROR_PREVIEW_MAX_BYTES)
            .expect("denial_reason supplies preview when output is absent");
        assert_eq!(fallback.text, "command 'rm' is forbidden");
        assert!(!fallback.truncated);

        let with_controls = "\x1b[31mboom\x00\x07\x7f\n  second line";
        let sanitized =
            inline_error_preview(Some(with_controls), None, INLINE_ERROR_PREVIEW_MAX_BYTES)
                .unwrap();
        assert_eq!(sanitized.text, "[31mboom second line");
        assert!(!sanitized.text.chars().any(char::is_control));

        let malformed_json = "{\"message\": \"unterminated\n  trailing detail";
        let malformed =
            inline_error_preview(Some(malformed_json), None, INLINE_ERROR_PREVIEW_MAX_BYTES)
                .unwrap();
        assert_eq!(
            malformed.text,
            "{\"message\": \"unterminated trailing detail"
        );

        let cancelled = ToolCallOutcomeRow {
            lifecycle_state: Some(ToolCallState::Cancelled),
            lifecycle_state_raw: Some("cancelled".into()),
            cancel_cause: Some("deadline\nreached".into()),
            ..Default::default()
        };
        let cancel_fallback = inline_error_preview(
            Some("  \n\t  "),
            Some(&cancelled),
            INLINE_ERROR_PREVIEW_MAX_BYTES,
        )
        .expect("cancel_cause supplies preview when output is whitespace-only");
        assert_eq!(cancel_fallback.text, "deadline reached");
        let rendered_cancelled = format_transcript_tool_result(
            "bash",
            "call-cancel",
            "sub-1",
            "   \n\t ",
            Some(&cancelled),
        );
        assert!(rendered_cancelled.contains("cancel_cause: deadline reached"));
        assert!(rendered_cancelled.contains("error: deadline reached"));
        assert!(!rendered_cancelled.contains("bytes"));
        assert!(!rendered_cancelled.contains("full output:"));
        assert!(!rendered_cancelled.contains('\n'));
    }

    #[test]
    fn format_transcript_tool_result_stubs_large_success_and_inlines_failed_preview() {
        let large_ok = "a".repeat(2048);
        let ok_row = ToolCallOutcomeRow {
            lifecycle_state: Some(ToolCallState::Completed),
            lifecycle_state_raw: Some("completed".into()),
            status: Some("completed".into()),
            ..Default::default()
        };
        let rendered_ok =
            format_transcript_tool_result("read", "call-ok", "sub-1", &large_ok, Some(&ok_row));
        assert!(rendered_ok.starts_with("[tool: read, call_id: call-ok, 2048 bytes"));
        assert!(rendered_ok.contains("full output: sessions"));
        assert!(!rendered_ok.contains(&"a".repeat(50)));

        let small_ok = "ok";
        assert_eq!(
            format_transcript_tool_result("read", "call-small", "sub-1", small_ok, Some(&ok_row)),
            "ok"
        );

        let large_err = format!(
            "plugin ember_isles_rules failed: missing table EmberRule\n{}",
            "detail ".repeat(300)
        );
        let failed_row = ToolCallOutcomeRow {
            lifecycle_state: Some(ToolCallState::Failed),
            lifecycle_state_raw: Some("failed".into()),
            status: Some("failed".into()),
            tool_failure_class: Some("toolReturnedError".into()),
            ..Default::default()
        };
        let rendered_err = format_transcript_tool_result(
            "ember_isles_rules",
            "call-err",
            "sub-1",
            &large_err,
            Some(&failed_row),
        );
        assert!(rendered_err.contains("failure_class: toolReturnedError"));
        assert!(rendered_err
            .contains("error: plugin ember_isles_rules failed: missing table EmberRule"));
        assert!(rendered_err.contains("full output: sessions"));
        assert!(!rendered_err.contains('\n'));
    }
}
