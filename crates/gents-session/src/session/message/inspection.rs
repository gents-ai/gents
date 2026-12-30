use rapidhash::{HashSetExt, RapidHashMap, RapidHashSet};
use std::sync::Arc;

use anyhow::{Context, Result};
use defra_node::Node as EmbeddedNode;
use gents_protocol::message::{AssistantContent, Message, UserContent};
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_protocol::row::AgentRequestRow;
use gents_protocol::session::FILED_UNDER_SELECTION;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::session::tool_presentation::{
    cached_failed_tool_output_in_txn, harvest_page_tool_outputs, insert_failed_tool_fields,
    load_tool_call_outcomes_in_txn, ToolCallOutcomeRow,
};
use crate::session::TxnCanonicalReader;
use gents_documents::AgentToolConfig;
use gents_protocol::session::SessionScope;
use gents_store::config_client::{ConfigAccess, ConfigApplyTxn};
use gents_store::graphql::escape_graphql_string;

const TEXT_CHARS: usize = 8_000;
pub const TOOL_PREVIEW_CHARS: usize = 240;
const STATUS_LIMIT: usize = 20;
const RUNNING_NEXT_HINT: &str =
    "end your turn — the reply is delivered automatically as a message when finished; do not sleep-poll";

fn request_is_in_flight(request: Option<&Value>) -> bool {
    request
        .and_then(|req| req.get("lifecycle_state"))
        .and_then(Value::as_str)
        .and_then(|state| RequestLifecycleState::parse(state).ok())
        .is_some_and(|parsed| !parsed.is_terminal())
}

/// The one answer for a request id that cannot be read without a session:
/// unknown, owned by another requester, belonging to the calling session, or
/// whose session is not messageable. One text keeps these cases
/// indistinguishable, so the answer never reveals that a request exists.
pub const REQUEST_NOT_READABLE: &str = "request is not found or its session is not messageable; discover sessions with agent (argv: [\"sessions\"])";

/// Fail-closed answer when one requester holds the same request id twice.
pub const REQUEST_AMBIGUOUS: &str = "request_id matches more than one request; pass session_id";

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentSessionReadArgs {
    /// The session to read. When absent, `request_id` names the request and
    /// its one owning session is looked up (same node, own requests only).
    pub session_id: Option<String>,
    #[serde(default)]
    pub view: ReadView,
    pub limit: Option<usize>,
    pub cursor: Option<String>,
    pub request_id: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadView {
    #[default]
    Last,
    Recent,
    Status,
}

/// Lean `Session.AgentReadTarget.OptionalId`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum OptionalId {
    Absent,
    Blank,
    Present,
}

impl OptionalId {
    fn from_option(value: Option<&str>) -> Self {
        match value {
            None => Self::Absent,
            Some(text) if text.trim().is_empty() => Self::Blank,
            Some(_) => Self::Present,
        }
    }
}

/// Lean `Session.AgentReadTarget.ReadArgValidation`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ReadArgValidation {
    Ok,
    BlankSessionId,
    MissingId,
    RecentOrCursorRequiresSession,
    LimitOutOfRange,
    CursorRequiresRecent,
    BlankRequestId,
}

/// Lean `Session.AgentReadTarget.validateArgs`.
fn validate_read_args(
    session_id: OptionalId,
    request_id: OptionalId,
    view: ReadView,
    has_cursor: bool,
    limit_valid: bool,
) -> ReadArgValidation {
    let has_session = session_id != OptionalId::Absent;
    let has_request = request_id != OptionalId::Absent;
    if session_id == OptionalId::Blank {
        ReadArgValidation::BlankSessionId
    } else if !has_session && !has_request {
        ReadArgValidation::MissingId
    } else if !has_session && (view == ReadView::Recent || has_cursor) {
        ReadArgValidation::RecentOrCursorRequiresSession
    } else if !limit_valid {
        ReadArgValidation::LimitOutOfRange
    } else if view != ReadView::Recent && has_cursor {
        ReadArgValidation::CursorRequiresRecent
    } else if request_id == OptionalId::Blank {
        ReadArgValidation::BlankRequestId
    } else {
        ReadArgValidation::Ok
    }
}

impl AgentSessionReadArgs {
    /// The trimmed session id, when one was given.
    pub fn session_id(&self) -> Option<&str> {
        self.session_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
    }

    /// The trimmed request id, when one was given.
    pub fn request_id(&self) -> Option<&str> {
        self.request_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
    }

    pub fn validate(&self) -> Result<()> {
        match validate_read_args(
            OptionalId::from_option(self.session_id.as_deref()),
            OptionalId::from_option(self.request_id.as_deref()),
            self.view,
            self.cursor.is_some(),
            self.limit.is_none_or(|limit| (1..=6).contains(&limit)),
        ) {
            ReadArgValidation::Ok => {}
            ReadArgValidation::BlankSessionId => {
                anyhow::bail!("session_id must be non-empty when provided")
            }
            ReadArgValidation::MissingId => anyhow::bail!(
                "session_id or options.request_id is required; discover them with agent (argv: [\"sessions\"])"
            ),
            ReadArgValidation::RecentOrCursorRequiresSession => {
                anyhow::bail!("view=recent and cursor require session_id")
            }
            ReadArgValidation::LimitOutOfRange => {
                anyhow::bail!("limit must be between 1 and 6")
            }
            ReadArgValidation::CursorRequiresRecent => {
                anyhow::bail!("cursor is supported only for recent messages")
            }
            ReadArgValidation::BlankRequestId => {
                anyhow::bail!("request_id must be non-empty when provided")
            }
        }
        if let Some(cursor) = &self.cursor {
            let cursor: Cursor = serde_json::from_str(cursor).context(
                "invalid recent cursor; restart agent read with options.view=\"recent\"",
            )?;
            anyhow::ensure!(
                Some(cursor.session_id.as_str()) == self.session_id(),
                "cursor belongs to another session; restart agent read with options.view=\"recent\""
            );
        }
        Ok(())
    }

    pub fn validate_target(&self, target: &SessionScope) -> Result<()> {
        self.validate()?;
        if let Some(cursor) = &self.cursor {
            let cursor: Cursor = serde_json::from_str(cursor)?;
            anyhow::ensure!(cursor.node_did == target.node_did && cursor.requester_did == target.requester_did, "cursor belongs to another session scope; restart agent_session_read with view=recent");
        }
        Ok(())
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Cursor {
    node_did: String,
    requester_did: Option<String>,
    session_id: String,
    before_sequence: u32,
}

fn quoted(value: &str) -> String {
    format!("\"{}\"", escape_graphql_string(value))
}

fn rows(response: &Value, collection: &str) -> Result<Vec<Value>> {
    response["data"][collection]
        .as_array()
        .cloned()
        .with_context(|| format!("session inspection omitted {collection}"))
}

fn bounded(text: &str, limit: usize) -> (String, bool) {
    let mut chars = text.chars();
    let result = chars.by_ref().take(limit).collect();
    (result, chars.next().is_some())
}

/// Only ordinary transcript text enters the body; tool arguments, reasoning
/// and provider captures are never returned by this interface.
fn visible_text(message: &Message) -> String {
    let text_only = match message {
        Message::User { content } => Message::User {
            content: content
                .iter()
                .filter(|part| matches!(part, UserContent::Text(_)))
                .cloned()
                .collect(),
        },
        Message::Assistant { id, content, .. } => Message::Assistant {
            request_id: None,
            id: id.clone(),
            content: content
                .iter()
                .filter(|part| matches!(part, AssistantContent::Text(_)))
                .cloned()
                .collect(),
        },
        Message::System { .. } => return String::new(),
    };
    gents_protocol::transcript::render_message_body_markdown(&text_only)
}

async fn request_row(
    txn: &ConfigApplyTxn<'_>,
    scope: &str,
    doc_id: &str,
) -> Result<Option<AgentRequestRow>> {
    let response = txn.execute(&format!("{{AgentRequest(filter: {{{scope}, _docID: {{_eq: {}}}}}, limit: 1) {{_docID request_id lifecycle_state failure_reason created_at claimed_at terminalized_at request_hop caused_by_parent_tool_call_doc_id}}}}", quoted(doc_id))).await?;
    rows(&response, "AgentRequest")?
        .into_iter()
        .next()
        .map(serde_json::from_value)
        .transpose()
        .context("decoding inspected request")
}

async fn request_row_by_request_id(
    txn: &ConfigApplyTxn<'_>,
    filed_scope: &str,
    request_id: &str,
) -> Result<Option<AgentRequestRow>> {
    let response = txn.execute(&format!("{{AgentRequest(filter: {{{filed_scope}, request_id: {{_eq: {}}}}}, limit: 1) {{_docID request_id lifecycle_state failure_reason created_at claimed_at terminalized_at request_hop caused_by_parent_tool_call_doc_id}}}}", quoted(request_id))).await?;
    rows(&response, "AgentRequest")?
        .into_iter()
        .next()
        .map(serde_json::from_value)
        .transpose()
        .context("decoding inspected request")
}

/// Whether `caller`'s session currently has an outstanding direct
/// session-message (`agent`) background `AgentToolCall` awaiting `request` —
/// i.e. completion of `request` will actually wake `caller`'s session
/// automatically (excluding workflow plugin jobs, which wake the job driver).
async fn caller_has_outstanding_background_call(
    txn: &ConfigApplyTxn<'_>,
    caller: &gents_protocol::row::AgentRequest,
    request: Option<&AgentRequestRow>,
) -> Result<bool> {
    let Some(tool_call_doc_id) = request
        .and_then(|row| row.caused_by_parent_tool_call_doc_id.as_deref())
        .map(str::trim)
        .filter(|id| !id.is_empty())
    else {
        return Ok(false);
    };
    use gents_protocol::document_query::{
        fields::agent_tool_call as fields, session_scope, Filter, Query, Selection,
    };
    let rendered = Query::select(Selection::<fields::Doc>::owned("_docID"))
        .filter(session_scope(
            &caller.node_did,
            &caller.session_id,
            caller.requester_did.as_deref(),
        ))
        .filter(Filter::eq(fields::DOC_ID, tool_call_doc_id))
        .filter(Filter::eq(
            fields::TOOL_NAME,
            gents_protocol::tool_names::AGENT_TOOL_NAME,
        ))
        .filter(Filter::eq(fields::AWAIT_MODE, "background"))
        .filter(Filter::is_null(fields::SPAWNED_BY_TOOL_CALL_DOC_ID))
        .filter(Filter::any_of(
            fields::LIFECYCLE_STATE,
            ["pending", "running"],
        ))
        .limit(1)
        .render();
    let response = txn.run(&rendered).await?;
    Ok(!rows(&response, "AgentToolCall")?.is_empty())
}

fn request_summary(row: &AgentRequestRow) -> Value {
    let (reason, truncated) = bounded(
        row.failure_reason.as_deref().unwrap_or_default(),
        TOOL_PREVIEW_CHARS,
    );
    json!({"request_id": row.request_id, "lifecycle_state": row.lifecycle_state,
        "terminal_reason": if reason.is_empty() { None } else { Some(reason) },
        "reason_truncated": truncated, "created_at": row.created_at,
        "claimed_at": row.claimed_at, "terminalized_at": row.terminalized_at,
        "causal_hop": row.request_hop})
}

async fn tools_in_flight(txn: &ConfigApplyTxn<'_>, scope: &str) -> Result<Value> {
    let response = txn.execute(&format!("{{AgentToolCall(filter: {{{scope}, lifecycle_state: {{_in: [\"pending\", \"running\"]}}}}, order: {{started_at: ASC}}, limit: {}) {{tool_call_key tool_name lifecycle_state started_at}}}}", STATUS_LIMIT + 1)).await?;
    let rows = rows(&response, "AgentToolCall")?;
    let now = chrono::Utc::now();
    let tools = rows.iter().take(STATUS_LIMIT).map(|row| {
        let elapsed = row["started_at"].as_str().and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok()).map(|at| (now - at.with_timezone(&chrono::Utc)).num_seconds().max(0));
        json!({"tool_call_id": row["tool_call_key"], "name": row["tool_name"], "status": row["lifecycle_state"], "started_at": row["started_at"], "elapsed_seconds": elapsed})
    }).collect::<Vec<_>>();
    Ok(json!({"items": tools, "truncated": rows.len() > STATUS_LIMIT}))
}

/// Persisted AgentRequest inputs omit the field entirely when they equal
/// `RequestInput::default()` (canonical writer), so storage represents them as
/// absent or null; `AgentRequestRow` decodes that through `Option`. A present
/// value must still satisfy the strict input contract and fails loudly.
///
/// Errors are constructed fresh from the request id only: the serde cause can
/// embed raw persisted values, so it is never chained into the error.
fn decode_queued_input(row: &Value) -> Result<gents_protocol::request_input::RequestInput> {
    let input: Option<gents_protocol::request_input::RequestInput> =
        serde_json::from_value(row["input"].clone()).map_err(|_| {
            anyhow::anyhow!(
                "decoding queued session input for request {}",
                row["request_id"]
            )
        })?;
    Ok(input.unwrap_or_default())
}

async fn queued_steering(txn: &ConfigApplyTxn<'_>, scope: &str) -> Result<Value> {
    let response = txn.execute(&format!("{{AgentRequest(filter: {{{scope}, purpose: {{_eq: \"normal\"}}, lifecycle_state: {{_eq: \"{pending}\"}}}}, order: [{{created_at: ASC}}, {{request_id: ASC}}], limit: {}) {{request_id input created_at}}}}", STATUS_LIMIT + 1, pending = RequestLifecycleState::Pending.as_str())).await?;
    let pending = rows(&response, "AgentRequest")?;
    let mut queued = Vec::new();
    for row in pending.iter().take(STATUS_LIMIT) {
        let input = decode_queued_input(row)?;
        if let Some(queue) = input
            .queue
            .filter(|queue| queue.source == gents_protocol::request_input::QueueSource::Steering)
        {
            queued.push(json!({"request_id": row["request_id"], "created_at": row["created_at"], "queued_after_request_id": queue.queued_after_request_id}));
        }
    }
    Ok(json!({"items": queued, "truncated": pending.len() > STATUS_LIMIT}))
}

async fn messages(
    txn: &ConfigApplyTxn<'_>,
    target: &SessionScope,
    args: &AgentSessionReadArgs,
    request_doc_id: Option<&str>,
) -> Result<Value> {
    let scope = gents_protocol::session::filed_session_scope_filter(
        &target.node_did,
        &target.session_id,
        target.requester_did.as_deref(),
    );
    let request_filter = request_doc_id
        .map(|doc_id| format!(", request_doc_id: {{_eq: {}}}", quoted(doc_id)))
        .unwrap_or_default();
    let cursor = args
        .cursor
        .as_deref()
        .map(serde_json::from_str::<Cursor>)
        .transpose()
        .context("invalid cursor; next call: agent_session_read with session_id and view=recent")?;
    if let Some(cursor) = &cursor {
        anyhow::ensure!(
            cursor.node_did == target.node_did
                && cursor.requester_did == target.requester_did
                && cursor.session_id == target.session_id,
            "cursor belongs to another session; restart agent_session_read with view=recent"
        );
    }
    let bounds = cursor
        .map(|cursor| format!(", sequence: {{_lt: {}}}", cursor.before_sequence))
        .unwrap_or_default();
    let role = if args.view == ReadView::Last {
        ", role: {_eq: \"assistant\"}"
    } else {
        ""
    };
    let limit = if args.view == ReadView::Last {
        1
    } else {
        args.limit.unwrap_or(6)
    };
    let response = txn.execute(&format!("{{AgentMessage(filter: {{{scope}{request_filter}{bounds}{role}}}, order: {{sequence: DESC}}, limit: {}) {{{}}}}}", limit + 1, gents_protocol::output::rows::AGENT_MESSAGE_FIELDS)).await?;
    let headers = rows(&response, "AgentMessage")?
        .iter()
        .map(|row| {
            gents_protocol::output::rows::decode_transcript_message_row(row)
                .map_err(anyhow::Error::from)
        })
        .collect::<Result<Vec<_>>>()?;
    let doc_ids = selected_tool_call_doc_ids(&headers, limit);
    let tool_calls = load_tool_call_outcomes_in_txn(
        txn,
        &target.node_did,
        &target.session_id,
        target.requester_did.as_deref(),
        &doc_ids,
    )
    .await?;
    let mut reader =
        TxnCanonicalReader::new(txn, &target.node_did, target.requester_did.as_deref());
    reader.observe_headers(&headers);
    let mut loaded_doc_ids = Vec::new();
    let mut loaded_messages = Vec::new();
    for row in headers.iter().take(limit) {
        let (header, message) = reader.load_message(&row.doc_id).await?;
        loaded_doc_ids.push(row.doc_id.clone());
        loaded_messages.push((header, message));
    }
    let mut failed_outputs = harvest_page_tool_outputs(&loaded_messages);
    let mut text_budget = TEXT_CHARS;
    let mut result = Vec::new();
    for (doc_id, (header, message)) in loaded_doc_ids.iter().zip(loaded_messages.iter()) {
        let presentation = gents_protocol::transcript::present_message(message);
        let (text, truncated) = bounded(&visible_text(message), text_budget);
        text_budget -= text.chars().count();
        let tools = tool_summaries(
            txn,
            target,
            &tool_calls,
            &mut failed_outputs,
            header,
            message,
        )
        .await?;
        result.push(json!({"message_doc_id": doc_id, "sequence": header.sequence, "role": presentation.role.label(), "created_at": header.created_at, "text": text, "text_truncated": truncated, "tools": tools}));
    }
    let next = if args.view == ReadView::Recent && headers.len() > limit {
        headers
            .get(limit - 1)
            .map(|row| {
                serde_json::to_string(&Cursor {
                    node_did: target.node_did.clone(),
                    requester_did: target.requester_did.clone(),
                    session_id: target.session_id.clone(),
                    before_sequence: row.message.sequence,
                })
            })
            .transpose()?
    } else {
        None
    };
    result.reverse();
    Ok(json!({"items": result, "next_cursor": next}))
}

fn selected_tool_call_doc_ids(
    headers: &[gents_protocol::output::rows::TranscriptMessageRow],
    message_limit: usize,
) -> Vec<String> {
    let mut seen = RapidHashSet::new();
    let mut doc_ids = Vec::new();
    for header in headers.iter().take(message_limit) {
        let mut count = 0;
        for block in &header.message.blocks {
            let doc_id = match block {
                gents_protocol::output::MessageBlock::ToolCall {
                    tool_call_doc_id, ..
                }
                | gents_protocol::output::MessageBlock::ToolResult {
                    tool_call_doc_id, ..
                } => tool_call_doc_id,
                _ => continue,
            };
            if count == STATUS_LIMIT {
                break;
            }
            count += 1;
            if seen.insert(doc_id.clone()) {
                doc_ids.push(doc_id.clone());
            }
        }
    }
    doc_ids
}

async fn tool_summaries(
    txn: &ConfigApplyTxn<'_>,
    target: &SessionScope,
    tool_calls: &RapidHashMap<String, ToolCallOutcomeRow>,
    failed_outputs: &mut RapidHashMap<String, Option<String>>,
    header: &gents_protocol::output::TranscriptMessage,
    message: &Message,
) -> Result<Value> {
    let mut summaries = Vec::new();
    for (index, block) in header.blocks.iter().enumerate() {
        let (doc_id, block_call_id) = match block {
            gents_protocol::output::MessageBlock::ToolCall {
                tool_call_doc_id,
                id,
                call_id,
                ..
            }
            | gents_protocol::output::MessageBlock::ToolResult {
                tool_call_doc_id,
                id,
                call_id,
                ..
            } => (tool_call_doc_id, call_id.as_deref().unwrap_or(id.as_str())),
            _ => continue,
        };
        if summaries.len() == STATUS_LIMIT {
            break;
        }
        let row = tool_calls
            .get(doc_id)
            .context("canonical tool summary references an unavailable call")?;
        let inline_result = match message {
            Message::User { content } => content
                .get(index)
                .filter(|part| matches!(part, UserContent::ToolResult(_)))
                .map(|part| {
                    gents_protocol::transcript::render_message_body_markdown(&Message::User {
                        content: vec![part.clone()],
                    })
                }),
            _ => None,
        };
        if row.is_failed() {
            let loaded_output = if inline_result
                .as_deref()
                .is_none_or(|text| text.trim().is_empty())
            {
                cached_failed_tool_output_in_txn(
                    txn,
                    failed_outputs,
                    doc_id,
                    &target.node_did,
                    &target.session_id,
                    target.requester_did.as_deref(),
                )
                .await?
            } else {
                None
            };
            let effective_output = inline_result
                .as_deref()
                .filter(|text| !text.trim().is_empty())
                .or(loaded_output.as_deref());
            let mut summary = serde_json::Map::new();
            summary.insert("tool_call_id".into(), json!(row.tool_call_key));
            summary.insert("call_id".into(), json!(block_call_id));
            summary.insert("name".into(), json!(row.tool_name));
            let error_preview = insert_failed_tool_fields(
                &mut summary,
                row,
                &target.session_id,
                block_call_id,
                effective_output,
            );
            let (preview, truncated) = match inline_result.as_deref() {
                Some(raw) if !raw.trim().is_empty() => bounded(raw, TOOL_PREVIEW_CHARS),
                _ => match error_preview {
                    Some(preview) => (preview.text, preview.truncated),
                    None => (String::new(), false),
                },
            };
            summary.insert("result_preview".into(), json!(preview));
            summary.insert("preview_truncated".into(), json!(truncated));
            summaries.push(Value::Object(summary));
        } else {
            let (preview, truncated) = bounded(
                inline_result.as_deref().unwrap_or_default(),
                TOOL_PREVIEW_CHARS,
            );
            summaries.push(json!({
                "tool_call_id": row.tool_call_key,
                "name": row.tool_name,
                "status": row.lifecycle_state_raw,
                "result_preview": preview,
                "preview_truncated": truncated,
            }));
        }
    }
    let count = header
        .blocks
        .iter()
        .filter(|block| {
            matches!(
                block,
                gents_protocol::output::MessageBlock::ToolCall { .. }
                    | gents_protocol::output::MessageBlock::ToolResult { .. }
            )
        })
        .count();
    Ok(json!({"items": summaries, "truncated": count > STATUS_LIMIT}))
}

/// Which session an `agent read` addresses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadSession {
    /// The session named by the caller, or the one session that owns the
    /// named request.
    Session(String),
    /// The request id alone cannot be read; answer with
    /// [`REQUEST_NOT_READABLE`].
    RequestNotReadable,
    /// The caller holds more than one request with this id; answer with
    /// [`REQUEST_AMBIGUOUS`].
    RequestAmbiguous,
}

/// Lean `Session.AgentReadTarget.OwnerMatch`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum OwnerMatch {
    Zero,
    One,
    Many,
}

/// Lean `Session.AgentReadTarget.ReadSessionDecision`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ReadSessionDecision {
    UseNamedSession,
    UseResolvedSession,
    RequestNotReadable,
    RequestAmbiguous,
}

/// Lean `Session.AgentReadTarget.resolveReadSession`.
fn resolve_read_session_decision(
    has_session_id: bool,
    has_request_id: bool,
    owner_match: OwnerMatch,
    owner_empty: bool,
    owner_is_caller: bool,
    target_matches: bool,
) -> ReadSessionDecision {
    if has_session_id {
        ReadSessionDecision::UseNamedSession
    } else if !has_request_id {
        ReadSessionDecision::RequestNotReadable
    } else {
        match owner_match {
            OwnerMatch::Zero => ReadSessionDecision::RequestNotReadable,
            OwnerMatch::Many => ReadSessionDecision::RequestAmbiguous,
            OwnerMatch::One => {
                if owner_empty || owner_is_caller || !target_matches {
                    ReadSessionDecision::RequestNotReadable
                } else {
                    ReadSessionDecision::UseResolvedSession
                }
            }
        }
    }
}

/// Picks the session an `agent read` addresses. A given `session_id` is used
/// as it is. Without one, the request id is looked up among this node's
/// requests whose requester is the caller; the row's session must then pass
/// the same send-target checks as a named session. The read is never
/// forwarded: the request resolves to its one owning session or to no
/// session at all.
pub async fn read_session(
    node: &Arc<EmbeddedNode>,
    caller: &gents_protocol::row::AgentRequest,
    tools: &AgentToolConfig,
    args: &AgentSessionReadArgs,
) -> Result<ReadSession> {
    if let Some(session_id) = args.session_id() {
        debug_assert_eq!(
            resolve_read_session_decision(
                true,
                args.request_id().is_some(),
                OwnerMatch::Zero,
                false,
                false,
                false
            ),
            ReadSessionDecision::UseNamedSession
        );
        return Ok(ReadSession::Session(session_id.to_owned()));
    }
    let Some(request_id) = args.request_id() else {
        debug_assert_eq!(
            resolve_read_session_decision(false, false, OwnerMatch::Zero, false, false, false),
            ReadSessionDecision::RequestNotReadable
        );
        return Ok(ReadSession::RequestNotReadable);
    };
    let identity: identity::Did = caller
        .agent_did
        .parse()
        .context("session inspection requires a valid caller DID")?;
    let access = ConfigAccess::local_as(node.clone(), identity);
    let response = access
        .execute(&format!(
            "{{AgentRequest(filter: {{node_did: {{_eq: {}}}, request_id: {{_eq: {}}}, requester_did: {{_eq: {}}}}}) {{{FILED_UNDER_SELECTION}}}}}",
            quoted(&caller.node_did),
            quoted(request_id),
            quoted(&caller.agent_did),
        ))
        .await?;
    let mut owners = rows(&response, "AgentRequest")?;
    owners.retain(gents_protocol::session::filed_under_named_session);
    let (owner_match, session_id) = match owners.as_slice() {
        [] => (OwnerMatch::Zero, String::new()),
        [row] => (
            OwnerMatch::One,
            row["session_id"].as_str().unwrap_or_default().to_owned(),
        ),
        _ => (OwnerMatch::Many, String::new()),
    };
    let owner_empty = session_id.is_empty();
    let owner_is_caller = !owner_empty && session_id == caller.session_id;
    let target_matches = if owner_match == OwnerMatch::One && !owner_empty && !owner_is_caller {
        super::resolve_send_target(
            node,
            &caller.node_did,
            &caller.agent_did,
            tools,
            &session_id,
        )
        .await?
        .is_some_and(|target| target.session_id == session_id)
    } else {
        false
    };
    match resolve_read_session_decision(
        false,
        true,
        owner_match,
        owner_empty,
        owner_is_caller,
        target_matches,
    ) {
        ReadSessionDecision::UseNamedSession | ReadSessionDecision::UseResolvedSession => {
            Ok(ReadSession::Session(session_id))
        }
        ReadSessionDecision::RequestNotReadable => Ok(ReadSession::RequestNotReadable),
        ReadSessionDecision::RequestAmbiguous => Ok(ReadSession::RequestAmbiguous),
    }
}

pub async fn agent_session_read(
    node: &Arc<EmbeddedNode>,
    goals: &dyn super::SessionMessageGoals,
    caller: &gents_protocol::row::AgentRequest,
    tools: &AgentToolConfig,
    args: &AgentSessionReadArgs,
) -> Result<Value> {
    args.validate()?;
    let session_id = match read_session(node, caller, tools, args).await? {
        ReadSession::Session(session_id) => session_id,
        ReadSession::RequestNotReadable => anyhow::bail!(REQUEST_NOT_READABLE),
        ReadSession::RequestAmbiguous => anyhow::bail!(REQUEST_AMBIGUOUS),
    };
    anyhow::ensure!(session_id != caller.session_id, "agent_session_read cannot address the calling session; use sessions to inspect this conversation");
    let target = super::resolve_send_target(
        node,
        &caller.node_did,
        &caller.agent_did,
        tools,
        &session_id,
    )
    .await?
    .context("session is not messageable; discover available sessions with agent_session_list")?;
    let target = super::target_scope(&caller.agent_did, &target);
    args.validate_target(&target)?;
    // Captured before the first contributing lookup (active_session_request).
    let observation_started_at =
        chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let identity: identity::Did = caller
        .agent_did
        .parse()
        .context("session inspection requires a valid caller DID")?;
    let access = ConfigAccess::local_as(node.clone(), identity.clone());
    let active = crate::request::interrupt::active_session_request_with_access(
        &access,
        &target.session_id,
        &target.node_did,
        target.requester_did.as_deref(),
    )
    .await?;
    ConfigAccess::transact_local_readonly(node, Some(identity), "agent_session.read", |txn| {
        let target = target.clone();
        let active = active.clone();
        let args = args.clone();
        let observation_started_at = observation_started_at.clone();
        Box::pin(async move {
            let scope = gents_protocol::session::filed_session_scope_filter(&target.node_did, &target.session_id, target.requester_did.as_deref());
            let response = {
                use gents_protocol::document_query::{
                    fields::agent_session::Doc as AgentSession, session_scope, Query, Selection,
                };
                txn.run(
                    &Query::select(Selection::<AgentSession>::owned(
                        gents_protocol::session::AGENT_SESSION_FIELDS,
                    ))
                    .filter(session_scope(
                        &target.node_did,
                        &target.session_id,
                        target.requester_did.as_deref(),
                    ))
                    .limit(2)
                    .render(),
                )
                .await?
            };
            let sessions = rows(&response, "AgentSession")?;
            anyhow::ensure!(sessions.len() == 1, "inspected session is unavailable or ambiguous");
            let session = gents_protocol::session::decode_session_row(&sessions[0])?.session;
            anyhow::ensure!(super::target::session_target_allowed(&session, &caller.node_did, &caller.agent_did, tools), "inspected session is no longer messageable");
            let requested_id = args
                .request_id
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty());
            let (request, inspected_row, message_request_doc_id, request_missing) = if let Some(req_id) = requested_id {
                match request_row_by_request_id(txn, &scope, req_id).await? {
                    Some(row) => {
                        let summary = request_summary(&row);
                        let doc_id = row.doc_id.clone();
                        (Some(summary), Some(row), doc_id, false)
                    }
                    None => (None, None, None, true),
                }
            } else {
                let unobserved = if active.is_none() {
                    match session.observation.as_ref().and_then(|view| view.latest_request.as_ref()) {
                        Some(observed) if request_row(txn, &scope, &observed.request_doc_id).await?.is_none() => Some(observed),
                        _ => None,
                    }
                } else { None };
                let latest = crate::session::load_latest_request_in_txn(txn, &target.node_did, &target.session_id, Some(target.requester_did.as_deref())).await?;
                let doc_id = active.as_ref().and_then(|row| row.doc_id.as_deref()).or_else(|| latest.as_ref().map(|head| head.observed.request_doc_id.as_str()));
                let (request, inspected_row) = match unobserved {
                    Some(observed) => (
                        Some(json!({"request_id": observed.request_id, "lifecycle_state": observed.lifecycle_state, "available": false})),
                        None,
                    ),
                    None => match doc_id {
                        Some(id) => match request_row(txn, &scope, id).await? {
                            Some(row) => (Some(request_summary(&row)), Some(row)),
                            None => (None, None),
                        },
                        None => (None, None),
                    },
                };
                (request, inspected_row, None, false)
            };
            let mut result = json!({"ok": true, "session_id": target.session_id, "stopped_at": session.stopped_at, "view": args.view, "request": request});
            let mut in_flight = request_is_in_flight(result.get("request"));
            if args.view == ReadView::Status {
                let tools_running = tools_in_flight(txn, &scope).await?;
                if tools_running["items"]
                    .as_array()
                    .is_some_and(|items| !items.is_empty())
                {
                    in_flight = true;
                }
                result["tools_in_flight"] = tools_running;
                result["queued_steering"] = queued_steering(txn, &scope).await?;
                result["goal"] = match goals.session_goal_in_txn(txn, &target.node_did, &target.session_id).await? {
                    Some(goal) => { let (objective, truncated) = bounded(&goal.objective, TOOL_PREVIEW_CHARS); json!({"goal_id": goal.goal_id, "status": goal.status, "objective": objective, "objective_truncated": truncated, "tokens_used": goal.tokens_used, "token_budget": goal.token_budget, "active_time_seconds": goal.active_time_seconds}) },
                    None => Value::Null,
                };
                result["observation_started_at"] = json!(observation_started_at);
            } else if request_missing {
                result["messages"] = json!({"items": [], "next_cursor": null});
            } else {
                result["messages"] = messages(txn, &target, &args, message_request_doc_id.as_deref()).await?;
            }
            if in_flight
                && caller_has_outstanding_background_call(txn, caller, inspected_row.as_ref()).await?
            {
                result["next"] = json!(RUNNING_NEXT_HINT);
            }
            Ok(result)
        })
    }).await
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn bounded_inspection_excludes_reasoning_and_tool_arguments() {
        let message = Message::Assistant {
            request_id: None,
            id: None,
            content: vec![
                AssistantContent::Text(gents_protocol::message::Text {
                    text: "界".repeat(TEXT_CHARS + 1),
                }),
                AssistantContent::Reasoning(gents_protocol::message::Reasoning::new(
                    "private reasoning",
                )),
            ],
        };
        let (text, truncated) = bounded(&visible_text(&message), TEXT_CHARS);
        assert!(truncated);
        assert_eq!(text, "界".repeat(TEXT_CHARS));
        assert!(!text.contains("private reasoning"));
    }

    #[test]
    fn queued_input_decode_accepts_canonical_default_and_fails_malformed() {
        let request_id = "pending-request";
        // Canonical writer omits `input` when it equals the default.
        let absent = json!({"request_id": request_id, "input": Value::Null});
        let decoded = decode_queued_input(&absent).unwrap();
        assert!(decoded.queue.is_none());
        let missing = json!({"request_id": request_id});
        assert!(decode_queued_input(&missing).unwrap().queue.is_none());
        // Canonical steering input still round-trips.
        let steering = json!({"request_id": request_id, "input": {"queue": {
            "source": "steering", "policy": "append", "delivery": "steer",
            "queued_after_request_id": "active-request"}}});
        let decoded = decode_queued_input(&steering).unwrap();
        assert_eq!(
            decoded.queue.expect("steering queue").source,
            gents_protocol::request_input::QueueSource::Steering
        );
        // A present value that violates the strict input contract stays an
        // error naming the request; it must not decode silently, and the
        // error must be payload-free on every rendering: the serde cause can
        // embed raw persisted values, so no rendering may leak them.
        let secret = "sentinel-secret-payload";
        for malformed_input in [
            json!({"unmodeled": secret}),
            json!(format!("string where a struct was required: {secret}")),
        ] {
            let row = json!({"request_id": request_id, "input": malformed_input});
            let error = decode_queued_input(&row).unwrap_err();
            for rendered in [
                error.to_string(),
                format!("{error:#}"),
                format!("{error:?}"),
            ] {
                assert!(rendered.contains(request_id), "{rendered}");
                assert!(!rendered.contains(secret), "{rendered}");
                assert!(!rendered.contains("unmodeled"), "{rendered}");
                assert!(!rendered.contains("invalid type"), "{rendered}");
            }
        }
    }

    #[test]
    fn validate_read_args_conforms_to_lean() {
        use gents_lean_vocab::families::session_agent_read_target_validate_args as fam;
        let cursor = serde_json::to_string(&Cursor {
            node_did: "node".to_owned(),
            requester_did: None,
            session_id: "s-1".to_owned(),
            before_sequence: 4,
        })
        .unwrap();
        fam::replay::<OptionalId, ReadArgValidation, ReadView>(|i| {
            let args = AgentSessionReadArgs {
                session_id: match i.session_id {
                    OptionalId::Absent => None,
                    OptionalId::Blank => Some("   ".to_owned()),
                    OptionalId::Present => Some("s-1".to_owned()),
                },
                request_id: match i.request_id {
                    OptionalId::Absent => None,
                    OptionalId::Blank => Some("   ".to_owned()),
                    OptionalId::Present => Some("r-42".to_owned()),
                },
                view: i.view,
                cursor: i.has_cursor.then(|| cursor.clone()),
                limit: Some(if i.limit_valid { 3 } else { 0 }),
            };
            match args.validate() {
                Ok(()) => ReadArgValidation::Ok,
                Err(err) => match err.to_string().as_str() {
                    "session_id must be non-empty when provided" => {
                        ReadArgValidation::BlankSessionId
                    }
                    "session_id or options.request_id is required; discover them with agent (argv: [\"sessions\"])" => {
                        ReadArgValidation::MissingId
                    }
                    "view=recent and cursor require session_id" => {
                        ReadArgValidation::RecentOrCursorRequiresSession
                    }
                    "limit must be between 1 and 6" => ReadArgValidation::LimitOutOfRange,
                    "cursor is supported only for recent messages" => {
                        ReadArgValidation::CursorRequiresRecent
                    }
                    "request_id must be non-empty when provided" => {
                        ReadArgValidation::BlankRequestId
                    }
                    other => panic!("unexpected validation error for {i:?}: {other}"),
                },
            }
        });
    }

    #[test]
    fn resolve_read_session_conforms_to_lean() {
        use gents_lean_vocab::families::session_agent_read_target_resolve_read_session as fam;
        fam::replay::<OwnerMatch, ReadSessionDecision>(|i| {
            resolve_read_session_decision(
                i.has_session_id,
                i.has_request_id,
                i.owner_match,
                i.owner_empty,
                i.owner_is_caller,
                i.target_matches,
            )
        });
    }

    #[test]
    fn read_command_parsing_and_cursor_session_binding() {
        let parse_read = |raw: &str| {
            let crate::session::message::AgentCommand::Read(args) =
                crate::session::message::parse_agent_command_str(raw).unwrap()
            else {
                panic!("expected Read command");
            };
            args
        };
        let req_only = parse_read(r#"{"argv":["read"],"options":{"request_id":"r-42"}}"#);
        assert_eq!(req_only.session_id, None);
        assert_eq!(req_only.request_id(), Some("r-42"));
        req_only.validate().unwrap();

        let positional = parse_read(r#"{"argv":["read","s-1"],"options":{"request_id":"r-42"}}"#);
        assert_eq!(positional.session_id.as_deref(), Some("s-1"));
        assert_eq!(positional.request_id.as_deref(), Some("r-42"));

        let neither =
            crate::session::message::parse_agent_command_str(r#"{"argv":["read"]}"#).unwrap_err();
        assert_eq!(neither.path, "/session_id");
        assert!(neither.message.contains("options.request_id"), "{neither}");

        let cursor = serde_json::to_string(&Cursor {
            node_did: "node".to_owned(),
            requester_did: None,
            session_id: "s-1".to_owned(),
            before_sequence: 4,
        })
        .unwrap();
        let mismatched = AgentSessionReadArgs {
            session_id: Some("s-2".to_owned()),
            view: ReadView::Recent,
            cursor: Some(cursor),
            ..Default::default()
        };
        assert!(mismatched
            .validate()
            .unwrap_err()
            .to_string()
            .contains("cursor belongs to another session"));
    }

    #[test]
    fn request_in_flight_classification_matches_lifecycle_states() {
        for state in [
            "workspaceBindingPending",
            "pending",
            "claimed",
            "processing",
            "waitingForBackend",
            "resumingBackend",
        ] {
            assert!(
                request_is_in_flight(Some(&json!({"lifecycle_state": state}))),
                "expected in-flight for {state}"
            );
        }
        for state in [
            "completed",
            "failed",
            "superseded",
            "dead",
            "interrupted",
            "running",
        ] {
            assert!(
                !request_is_in_flight(Some(&json!({"lifecycle_state": state}))),
                "expected non-in-flight for {state}"
            );
        }
        assert!(!request_is_in_flight(None));
        assert!(!request_is_in_flight(Some(&Value::Null)));
    }
}
