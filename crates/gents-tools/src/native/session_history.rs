use gents_protocol::tool_names::SESSION_HISTORY_TOOL_NAME;
use std::collections::BTreeMap;
use std::sync::Arc;

#[cfg(any(test, feature = "test-fixtures"))]
pub mod discovery;
#[cfg(not(any(test, feature = "test-fixtures")))]
mod discovery;
mod inference;
mod investigation;
#[cfg(any(test, feature = "test-fixtures"))]
mod investigation_fixture;
use investigation::{
    AgentDetailRow, CompactionConfigDetailRow, ContextDetailRow, ProfileDetailRow,
    ToolCallDetailRow,
};
#[cfg(any(test, feature = "test-fixtures"))]
pub use investigation_fixture::load_session_investigation;
mod retrieval;
mod snapshot;
pub use snapshot::load_session_history_snapshot_with_access;

use anyhow::{Context, Result};
use defra_node::Node as EmbeddedNode;
use gents_loop::tool::ToolDefinition;
use gents_loop::tool::{Tool, ToolDyn};
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_protocol::row::AgentRequestRow;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use gents_store::graphql::escape_graphql_string;

use crate::guided_failure::GuidedFailure;

const ACTIONS: [&str; 9] = [
    "help",
    "list",
    "count",
    "search",
    "get",
    "transcript",
    "sketch",
    "scan",
    "output",
];

pub fn is_current_session(
    caller_owner: &str,
    caller_session: &str,
    listed_owner: &str,
    listed_session: &str,
) -> bool {
    caller_owner == listed_owner && caller_session == listed_session
}

const DEFAULT_LIMIT: usize = 10;
const MAX_LIMIT: usize = 1000;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionHistoryParams {
    pub argv: Vec<String>,
    #[serde(default)]
    pub options: serde_json::Map<String, Value>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SessionOptions {
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub filter: Option<discovery::SessionFilter>,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub details: bool,
    #[serde(default)]
    pub call_id: Option<String>,
    #[serde(default)]
    pub tool_call_doc_id: Option<String>,
    #[serde(default)]
    pub offset_bytes: Option<usize>,
    #[serde(default)]
    pub expected_hash: Option<String>,
    #[serde(default)]
    pub oneline: bool,
    #[serde(default)]
    pub from_sequence: Option<u32>,
    #[serde(default)]
    pub to_sequence: Option<u32>,
    #[serde(default)]
    pub tail: bool,
    #[serde(default)]
    pub units: Option<usize>,
    #[serde(default)]
    pub max_chars: Option<usize>,
}

impl SessionHistoryParams {
    fn parse(self) -> Result<(String, Option<String>, SessionOptions)> {
        let argv = self.argv;
        let mut raw_options = self.options;
        anyhow::ensure!(
            !argv.is_empty(),
            guided("argv requires a sessions command", json!({"argv":["help"]}))
        );
        let words: Vec<&str> = argv.iter().map(String::as_str).collect();
        if words[0] == "help" || words.last() == Some(&"--help") {
            let topic = if words.as_slice() == ["--help"] {
                None
            } else if words[0] == "help" {
                anyhow::ensure!(
                    words.len() <= 2,
                    guided("help accepts at most one topic", json!({"argv":["help"]}))
                );
                words.get(1).copied().map(str::to_owned)
            } else {
                anyhow::ensure!(
                    words.len() == 2,
                    guided("help accepts at most one topic", json!({"argv":["help"]}))
                );
                Some(words[0].to_owned())
            };
            anyhow::ensure!(
                raw_options.is_empty(),
                guided("help does not accept options", json!({"argv":["help"]}))
            );
            let topic = topic.map(|t| {
                if t == "read" {
                    "transcript".to_owned()
                } else {
                    t
                }
            });
            return Ok(("help".to_owned(), topic, SessionOptions::default()));
        }
        let action = match argv[0].trim() {
            "read" => "transcript".to_owned(),
            other => other.to_owned(),
        };
        if !ACTIONS.contains(&action.as_str()) {
            let valid = ACTIONS.join(", ");
            let (hint, next_call) = match action.as_str() {
                "messages" | "turns" | "history" => {
                    let mut next_argv = vec!["transcript".to_owned()];
                    if let Some(id) = argv.get(1) {
                        next_argv.push(id.clone());
                    }
                    (
                        format!(
                            "unsupported sessions action {action:?}; use \"transcript\" (for message turns), \"get\" (for metadata), or one of: {valid}"
                        ),
                        if next_argv.len() == 2 {
                            json!({"argv": next_argv})
                        } else {
                            json!({"argv": ["help", "transcript"]})
                        },
                    )
                }
                "inspect" | "show" | "describe" => {
                    let next = match argv.get(1) {
                        Some(id) => json!({"argv": ["get", id]}),
                        None => json!({"argv": ["help", "get"]}),
                    };
                    (
                        format!(
                            "unsupported sessions action {action:?}; use \"get\" (for metadata), \"transcript\" (for turns), or one of: {valid}"
                        ),
                        next,
                    )
                }
                "close" | "stop" | "archive" | "end" | "cancel" | "resume" => (
                    format!(
                        "unsupported sessions action {action:?}; sessions is read-only — use the agent tool (e.g. agent stop, interrupt, or resume) for session lifecycle control. Valid sessions verbs: {valid}"
                    ),
                    json!({"argv": ["help"]}),
                ),
                _ => (
                    format!("unsupported sessions action {action:?}; valid verbs: {valid}"),
                    json!({"argv": ["help"]}),
                ),
            };
            anyhow::bail!(guided(hint, next_call));
        }
        let positional_keys: Vec<&str> = match (action.as_str(), argv.len()) {
            ("list" | "count", 1) => Vec::new(),
            ("search", 1) => Vec::new(),
            ("search", 2) => vec!["query"],
            ("get" | "transcript" | "sketch", 1) => Vec::new(),
            ("get" | "transcript" | "sketch", 2) => vec!["session_id"],
            ("scan", 1) => Vec::new(),
            ("scan", 2) => vec!["session_id"],
            ("scan", 3) => vec!["query", "session_id"],
            ("output", 1) => Vec::new(),
            ("output", 2) => vec!["call_id"],
            _ => anyhow::bail!(guided(
                format!("unexpected positional arguments for sessions {action}"),
                json!({"argv":["help", action]})
            )),
        };
        for (key, value) in positional_keys.into_iter().zip(argv.into_iter().skip(1)) {
            match raw_options.get(key) {
                None => {
                    raw_options.insert(key.to_owned(), Value::String(value));
                }
                Some(existing) if existing.as_str() == Some(value.as_str()) => {}
                Some(_) => anyhow::bail!(guided(
                    format!("{key} in argv conflicts with options.{key}; send one of them"),
                    json!({"argv":["help", action]})
                )),
            }
        }
        let allowed: &[&str] = match action.as_str() {
            "list" => &["limit", "cursor", "filter"],
            "count" => &["filter", "cursor"],
            "search" => &["query", "limit", "cursor", "filter", "oneline"],
            "get" => &["session_id", "details"],
            "transcript" => &[
                "session_id",
                "limit",
                "cursor",
                "details",
                "from_sequence",
                "to_sequence",
                "tail",
            ],
            "sketch" => &[
                "session_id",
                "units",
                "max_chars",
                "from_sequence",
                "to_sequence",
            ],
            "scan" => &[
                "query",
                "session_id",
                "limit",
                "from_sequence",
                "to_sequence",
            ],
            "output" => &[
                "call_id",
                "tool_call_doc_id",
                "session_id",
                "offset_bytes",
                "expected_hash",
            ],
            _ => &[],
        };
        let option_hint = if !raw_options
            .keys()
            .all(|key| allowed.contains(&key.as_str()))
        {
            let extra = if action == "transcript"
                && (raw_options.contains_key("max_chars") || raw_options.contains_key("units"))
            {
                "; units/max_chars belong to sketch, not transcript (use limit, from_sequence, to_sequence)"
            } else if action == "list" && raw_options.contains_key("agent") {
                "; pass agent_did inside options.filter: {\"agent_did\": \"...\"}"
            } else {
                ""
            };
            Some(format!(
                "unexpected option for sessions {action}; accepted options: {allowed:?}{extra}"
            ))
        } else {
            None
        };
        if let Some(hint) = option_hint {
            anyhow::bail!(guided(hint, json!({"argv": ["help", action]})));
        }
        if let Some(tail_val) = raw_options.get("tail").cloned() {
            match tail_val {
                Value::Bool(_) => {}
                Value::Number(num) => {
                    let count = num
                        .as_u64()
                        .and_then(|v| usize::try_from(v).ok())
                        .filter(|&v| v >= 1)
                        .ok_or_else(|| {
                            guided(
                                format!(
                                    "invalid options for sessions {action}: tail must be a boolean or a positive integer (>= 1)"
                                ),
                                json!({"argv": ["help", action]}),
                            )
                        })?;
                    raw_options.insert("tail".to_owned(), Value::Bool(true));
                    if raw_options
                        .get("limit")
                        .is_none_or(|existing| existing.is_null())
                    {
                        raw_options.insert("limit".to_owned(), Value::Number(count.into()));
                    }
                }
                _ => {
                    anyhow::bail!(guided(
                        format!(
                            "invalid options for sessions {action}: tail must be a boolean or a positive integer (>= 1)"
                        ),
                        json!({"argv": ["help", action]}),
                    ));
                }
            }
        }
        let options: SessionOptions =
            serde_json::from_value(Value::Object(raw_options)).map_err(|error| {
                guided(
                    format!("invalid options for sessions {action}: {error}"),
                    json!({"argv":["help", action]}),
                )
            })?;
        Ok((action, None, options))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionHistorySnapshot {
    pub node_did: String,
    pub limit: usize,
    pub sessions: Vec<SessionHistoryRow>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionHistoryRow {
    pub session_id: String,
    #[serde(default)]
    pub is_current: bool,
    pub agent_did: Option<String>,
    pub title: Option<gents_protocol::session::SessionTitle>,
    pub tags: Vec<String>,
    pub created_at: Option<String>,
    pub closed_at: Option<String>,
    pub latest_request_id: Option<String>,
    pub latest_request_lifecycle_state: Option<RequestLifecycleState>,
    pub latest_request_created_at: Option<String>,
    pub request_count: i64,
    pub message_count: i64,
    pub latest_message_at: Option<String>,
    pub compaction_count: i64,
    pub last_compacted_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SessionInvestigationSnapshot {
    pub node_did: String,
    pub session_id: String,
    pub requests: Vec<SessionRequestEvent>,
    pub tool_calls: SessionToolCallStats,
    pub token_usage: SessionTokenUsage,
    pub parent_inclusive_audit_usage:
        Vec<gents_session::usage::title_audit_usage::ParentAuditUsageObservation>,
    pub compactions: Vec<SessionCompactionEvent>,
    pub latest_context: Option<super::context_budget::LastRequestContextSnapshot>,
    pub compaction_strategy: gents_inference::compaction::CompactionStrategy,
    pub compaction_threshold: Option<f64>,
    pub context_window: Option<i64>,
    pub parent_request_ids: Vec<String>,
    pub child_session_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionRequestEvent {
    pub request_id: String,
    pub lifecycle_state: Option<String>,
    pub created_at: Option<String>,
    pub terminalized_at: Option<String>,
    pub failure_reason: Option<String>,
    pub deadline: Option<String>,
    pub retry_count: Option<i64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionToolCallStats {
    pub total: i64,
    pub by_tool: BTreeMap<String, i64>,
    pub by_status: BTreeMap<String, i64>,
    pub total_latency_ms: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionTokenUsage {
    pub model_calls: i64,
    pub calls_with_usage: i64,
    pub calls_missing_usage: i64,
    pub input_tokens: Option<u64>,
    pub cached_input_tokens: Option<u64>,
    pub cache_creation_input_tokens: Option<u64>,
    pub reasoning_output_tokens: Option<u64>,
    pub provider_total_tokens: Option<u64>,
    pub fresh_input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub charged_tokens: Option<u64>,
    #[serde(default)]
    pub api_duration_ms: Option<u64>,
    pub incomplete: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionCompactionEvent {
    pub scope: String,
    pub created_at: Option<String>,
    pub messages_compacted: Option<i64>,
    pub original_tokens: Option<i64>,
    pub compacted_tokens: Option<i64>,
    pub compacted_through_sequence: Option<i64>,
    pub request_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct InvestigationEnvelope {
    #[serde(rename = "AgentSession", default)]
    sessions: Vec<SessionRow>,
    #[serde(rename = "AgentRequest", default)]
    requests: Vec<AgentRequestRow>,
    #[serde(rename = "AgentToolCall", default)]
    tool_calls: Vec<ToolCallDetailRow>,
    #[serde(rename = "CompactionEntry", default)]
    compactions: Vec<CompactionRow>,
    #[serde(rename = "ProviderContextReduction", default)]
    provider_reductions: Vec<CompactionRow>,
    #[serde(rename = "Agent", default)]
    agents: Vec<AgentDetailRow>,
    #[serde(rename = "AgentContext", default)]
    contexts: Vec<ContextDetailRow>,
    #[serde(rename = "CompactionConfig", default)]
    compactions_config: Vec<CompactionConfigDetailRow>,
    #[serde(rename = "InferenceProfile", default)]
    profiles: Vec<ProfileDetailRow>,
}

#[derive(Debug, Deserialize)]
struct InvestigationCallsEnvelope {
    #[serde(rename = "InferenceCall", default)]
    inference_calls: Vec<InferenceDetailRow>,
    #[serde(rename = "AgentRequest", default)]
    child_requests: Vec<AgentRequestRow>,
}

#[derive(Debug, Clone, Deserialize)]
struct SessionRow {
    #[serde(default)]
    session_id: String,
    #[serde(default)]
    agent_did: Option<String>,
    #[serde(default)]
    title: Option<gents_protocol::session::SessionTitle>,
    #[serde(default, deserialize_with = "deserialize_null_tags")]
    tags: Vec<String>,
    #[serde(default)]
    created_at: Option<String>,
    #[serde(default)]
    closed_at: Option<String>,
    #[serde(default)]
    observation: Option<gents_protocol::session::SessionObservation>,
}

#[derive(Debug, Clone, Deserialize)]
struct CompactionRow {
    #[serde(default)]
    created_at: Option<String>,
    #[serde(default)]
    messages_compacted: Option<i64>,
    #[serde(default)]
    original_tokens: Option<i64>,
    #[serde(default)]
    compacted_tokens: Option<i64>,
    #[serde(default)]
    compacted_through_sequence: Option<i64>,
    #[serde(default)]
    request_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct InferenceDetailRow {
    #[serde(default)]
    started_at: Option<String>,
    #[serde(default)]
    ended_at: Option<String>,
    #[serde(default)]
    call_kind: Option<String>,
    #[serde(default)]
    call_state: Option<String>,
    #[serde(default)]
    request_id: String,
    #[serde(default)]
    call_id: String,
    #[serde(default)]
    call_seq: i64,
    #[serde(default)]
    queued_at: Option<String>,
    #[serde(flatten)]
    usage: gents_protocol::usage::TokenUsageColumns,
    #[serde(default)]
    context_accounting_json: Option<String>,
}

#[derive(Debug)]
pub struct SessionHistoryToolError(anyhow::Error);

impl std::fmt::Display for SessionHistoryToolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:#}", self.0)
    }
}

impl std::error::Error for SessionHistoryToolError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.0.root_cause())
    }
}

impl From<anyhow::Error> for SessionHistoryToolError {
    fn from(error: anyhow::Error) -> Self {
        Self(error)
    }
}

#[derive(Clone)]
pub struct SessionHistoryTool {
    actor: identity::Did,
    node: Arc<EmbeddedNode>,
    node_did: String,
}

impl SessionHistoryTool {
    pub fn new(node: Arc<EmbeddedNode>, node_did: impl Into<String>, actor: identity::Did) -> Self {
        Self {
            actor,
            node,
            node_did: node_did.into(),
        }
    }
}

impl Tool for SessionHistoryTool {
    const NAME: &'static str = SESSION_HISTORY_TOOL_NAME;

    type Error = SessionHistoryToolError;
    type Args = SessionHistoryParams;
    type Output = String;

    /// Anthropic Messages rejects `oneOf`, `allOf` and `anyOf` at the top
    /// level of `input_schema`, so per-action requirements are enforced by
    /// `call` with a recovery hint rather than by conditional schema clauses.
    async fn definition(&self, _prompt: String) -> ToolDefinition {
        ToolDefinition {
            name: Self::NAME.to_string(),
            description: r#"Inspect sessions, transcripts, sketches, and stored tool outputs readable through DefraDB ACP. Call {"argv":[VERB,...],"options"?:{...}}. Verbs & options: list (filter, limit, cursor), count (filter), search [query] (query, limit, cursor, filter, oneline), get <session_id> (details), transcript <session_id> (limit, cursor, from_sequence, to_sequence, tail: true|N, details), sketch <session_id> (units, max_chars, from_sequence, to_sequence), scan <needle> <session_id> (limit, from_sequence, to_sequence), output [call_id] (session_id, tool_call_doc_id, offset_bytes, expected_hash), help [verb]. Session commands take AgentSession.session_id (not _docID bae-...). Older tool results may appear as [tool: … full output: sessions {…}]: call this tool with that JSON to read the call's stored output (for a background agent call, the child's final reply, not the dispatch receipt). A stub of an agent new or agent message call also shows the child's session_id and request_id (labelled result_session_id and result_request_id in a transcript); these are the real IDs, and the stored output does not repeat them."#.into(),
            parameters: json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["argv"],
                "properties": {
                    "argv": {
                        "type": "array",
                        "items": {"type": "string"},
                        "minItems": 1,
                        "description": "Command words, e.g. [\"list\"], [\"get\",SESSION_ID], [\"transcript\",SESSION_ID], [\"output\"], [\"help\",\"search\"]."
                    },
                    "options": {
                        "type": "object",
                        "additionalProperties": true,
                        "description": "Verb-specific options: list(filter,limit,cursor); transcript(limit,cursor,from_sequence,to_sequence,tail:true|N,details); sketch(units,max_chars); search(query,limit,oneline); see [\"help\",VERB]."
                    }
                }
            }),
        }
    }

    async fn call(
        &self,
        args: Self::Args,
        context: &gents_loop::tool::ToolCallEnvelope,
    ) -> Result<Self::Output, Self::Error> {
        let (action, topic, options) = args
            .parse()
            .map_err(|error| GuidedFailure::or_help(Self::NAME, error))?;
        let value = discovery::run(self, context, &options, &action, topic.as_deref())
            .await
            .map_err(|error| GuidedFailure::or_help(Self::NAME, error))?;
        Ok(if action == "output" {
            serde_json::to_string(
                &gents_session::session::output_render::Ordered::reading_order(
                    value,
                    discovery::OUTPUT_ORDER,
                ),
            )
        } else {
            serde_json::to_string(&discovery::AnswerFirst(&value))
        }
        .context("serialize sessions result")?)
    }
}

pub fn build_session_history_tool(
    node: Arc<EmbeddedNode>,
    node_did: impl Into<String>,
    actor: identity::Did,
) -> Box<dyn ToolDyn> {
    Box::new(SessionHistoryTool::new(node, node_did, actor))
}

fn guided(reason: impl Into<String>, call: Value) -> GuidedFailure {
    GuidedFailure::new(SESSION_HISTORY_TOOL_NAME, reason, call)
}

fn clamp_limit(limit: Option<usize>) -> usize {
    limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT)
}

fn quoted_graphql_list(values: &[String]) -> String {
    values
        .iter()
        .map(|value| format!(r#""{}""#, escape_graphql_string(value)))
        .collect::<Vec<_>>()
        .join(", ")
}

fn decode<T>(data: Option<&Value>, label: &str) -> Result<T>
where
    T: serde::de::DeserializeOwned,
{
    let data = data
        .filter(|data| data.is_object())
        .cloned()
        .with_context(|| format!("{label} query response missing object data"))?;
    serde_json::from_value(data).with_context(|| format!("decoding {label} query response"))
}

fn clean(value: Option<&String>) -> Option<String> {
    value
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
}

fn deserialize_null_tags<'de, D>(deserializer: D) -> std::result::Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<Vec<String>>::deserialize(deserializer)?.unwrap_or_default())
}

#[cfg(test)]
mod tests;
