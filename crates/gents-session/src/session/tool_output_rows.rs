use anyhow::{Context, Result};
use gents_protocol::output::reconstruction::{reconstruct_stream, ObservedSegment};
use gents_protocol::output::rows::{
    decode_scoped_request_output_segments, filed_request_output_segments_query, RequestOutputScope,
};
use gents_protocol::output::{OutputSource, OutputWriter, PayloadRef};
use serde::Deserialize;

/// Reads without an actor. Output segments are Agent-owned and invisible to
/// it, so it exists only for unowned fixtures; runtime readers use
/// [`observe_canonical_tool_output_with_access`] with the owning Agent.
#[cfg(any(test, feature = "test-fixtures"))]
pub async fn canonical_tool_output(
    node: &defra_node::Node,
    tool_doc_id: &str,
    request_doc_id: &str,
    session_id: &str,
    node_did: &str,
    requester_did: Option<&str>,
) -> Result<String> {
    let response = gents_store::graphql::graphql_with_transaction_retry(
        node,
        &filed_request_output_segments_query(RequestOutputScope {
            node_did,
            session_id,
            request_doc_id,
        }),
        "query canonical tool output",
    )
    .await?;
    let values = response
        .data
        .as_ref()
        .and_then(|data| data.get("AgentOutputSegment"))
        .and_then(serde_json::Value::as_array)
        .context("canonical tool output query omitted segments")?;
    let rows =
        decode_scoped_request_output_segments(values, node_did, Some(session_id), requester_did)?;
    Ok(canonical_tool_output_from_rows(rows, tool_doc_id, request_doc_id)?.into_text())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CanonicalToolOutputObservation {
    Open(String),
    Closed(String),
}

impl CanonicalToolOutputObservation {
    pub fn into_text(self) -> String {
        match self {
            Self::Open(text) | Self::Closed(text) => text,
        }
    }
}

pub async fn observe_canonical_tool_output_with_access(
    access: &gents_store::config_client::ConfigAccess,
    tool_doc_id: &str,
    request_doc_id: &str,
    session_id: &str,
    node_did: &str,
    requester_did: Option<&str>,
) -> Result<CanonicalToolOutputObservation> {
    let response = access
        .execute(&filed_request_output_segments_query(RequestOutputScope {
            node_did,
            session_id,
            request_doc_id,
        }))
        .await?;
    let values = response
        .pointer("/data/AgentOutputSegment")
        .and_then(serde_json::Value::as_array)
        .context("canonical tool output query omitted segments")?;
    let rows =
        decode_scoped_request_output_segments(values, node_did, Some(session_id), requester_did)?;
    canonical_tool_output_from_rows(rows, tool_doc_id, request_doc_id)
}

pub fn canonical_tool_output_from_rows(
    rows: Vec<gents_protocol::output::rows::OutputSegmentRow>,
    tool_doc_id: &str,
    request_doc_id: &str,
) -> Result<CanonicalToolOutputObservation> {
    let source = OutputSource::ToolCall {
        tool_call_doc_id: tool_doc_id.to_owned(),
    };
    let rows = rows
        .into_iter()
        .filter(|row| row.segment.source == source)
        .collect::<Vec<_>>();
    let close = rows
        .iter()
        .filter(|row| row.segment.close.is_some())
        .collect::<Vec<_>>();
    let observations = rows
        .iter()
        .map(|row| ObservedSegment {
            doc_id: &row.doc_id,
            segment: &row.segment,
        })
        .collect::<Vec<_>>();
    if close.is_empty() {
        let writer = OutputWriter::ToolExecution {
            tool_call_doc_id: tool_doc_id.to_owned(),
        };
        let extent = gents_protocol::output::extent::inspect_open_source(
            &observations,
            request_doc_id,
            &source,
            &writer,
        )?;
        if extent.streams.is_empty() {
            return Ok(CanonicalToolOutputObservation::Open(String::new()));
        }
        anyhow::ensure!(
            extent.streams.len() == 1
                && matches!(
                    extent.streams[0].declaration.payload,
                    gents_protocol::output::StreamPayload::ToolOutput
                ),
            "open tool output source does not have one ToolOutput stream"
        );
        return Ok(CanonicalToolOutputObservation::Open(
            extent.streams[0].text.clone(),
        ));
    }
    anyhow::ensure!(
        close.len() == 1,
        "tool output is unresolved or has conflicting closures"
    );
    let stream = reconstruct_stream(
        &observations,
        &[],
        &[],
        &PayloadRef {
            close_doc_id: close[0].doc_id.clone(),
            stream: 0,
        },
    )
    .map_err(anyhow::Error::from)?;
    anyhow::ensure!(
        matches!(
            stream.declaration.payload,
            gents_protocol::output::StreamPayload::ToolOutput
        ),
        "tool output source stream is not a ToolOutput stream"
    );
    Ok(CanonicalToolOutputObservation::Closed(stream.text))
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackgroundToolArgs {
    pub tool_name: String,
    pub args: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessToolParams {
    pub argv: Vec<String>,
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub options: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct ProcessCommandError {
    pub path: &'static str,
    pub message: String,
}

impl ProcessCommandError {
    pub fn new(path: &'static str, message: impl Into<String>) -> Self {
        Self {
            path,
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessWaitArgs {
    pub tool_call_id: String,
    pub timeout_secs: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessReadArgs {
    pub tool_call_id: String,
    pub offset: u64,
    pub max_tokens: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessListArgs {
    pub status: Option<String>,
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessCancelArgs {
    pub tool_call_id: String,
    pub reason: Option<String>,
}

#[derive(Debug, Clone)]
pub enum ProcessCommand {
    Help(Option<String>),
    Spawn(BackgroundToolArgs),
    Wait(ProcessWaitArgs),
    Read(ProcessReadArgs),
    List(ProcessListArgs),
    Cancel(ProcessCancelArgs),
}

const KNOWN_PROCESS_VERBS: &str = "spawn, wait, read, list, cancel, or help";

fn reject_unknown_process_options(
    options: &serde_json::Map<String, serde_json::Value>,
    allowed: &[&str],
    verb: &str,
) -> std::result::Result<(), ProcessCommandError> {
    for key in options.keys() {
        if !allowed.contains(&key.as_str()) {
            let expected = if allowed.is_empty() {
                "none".to_owned()
            } else {
                allowed.join(", ")
            };
            return Err(ProcessCommandError::new(
                "/options",
                format!(
                    "unknown option '{key}' for process {verb}; allowed options: {expected}. Call process with {{\"argv\":[\"help\",\"{verb}\"]}} for usage."
                ),
            ));
        }
    }
    Ok(())
}

fn process_positional_or_option(
    argv: &[String],
    options: &serde_json::Map<String, serde_json::Value>,
    option_key: &str,
    path: &'static str,
    verb: &str,
) -> std::result::Result<String, ProcessCommandError> {
    if argv.len() > 2 {
        return Err(ProcessCommandError::new(
            "/argv",
            format!("process {verb} accepts at most one positional argument ({option_key})"),
        ));
    }
    let positional = argv.get(1).map(|value| value.trim().to_owned());
    let from_option = match options.get(option_key) {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(value)) => Some(value.trim().to_owned()),
        Some(_) => {
            return Err(ProcessCommandError::new(
                path,
                format!("options.{option_key} must be a string"),
            ));
        }
    };
    let resolved = match (positional, from_option) {
        (Some(pos), Some(opt)) => {
            if pos != opt {
                return Err(ProcessCommandError::new(
                    path,
                    format!(
                        "positional {option_key} '{pos}' conflicts with options.{option_key} '{opt}'"
                    ),
                ));
            }
            pos
        }
        (Some(pos), None) => pos,
        (None, Some(opt)) => opt,
        (None, None) => String::new(),
    };
    if resolved.is_empty() {
        return Err(ProcessCommandError::new(
            path,
            format!("{option_key} is required"),
        ));
    }
    Ok(resolved)
}

fn process_help_topic(argv: &[String]) -> Option<String> {
    match argv {
        [first] if first == "help" || first == "--help" || first == "-h" => None,
        [first, topic, ..] if first == "help" => {
            let trimmed = topic.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        }
        [verb, ..] => {
            let trimmed = verb.trim();
            (!trimmed.is_empty() && trimmed != "--help" && trimmed != "-h")
                .then(|| trimmed.to_owned())
        }
        [] => None,
    }
}

impl ProcessToolParams {
    pub fn verb(&self) -> gents_protocol::tool_names::ProcessVerb {
        gents_protocol::tool_names::ProcessVerb::classify_argv(&self.argv)
    }

    pub fn parse(&self) -> std::result::Result<ProcessCommand, ProcessCommandError> {
        use gents_protocol::tool_names::{is_help_argv, ProcessVerb};
        if self.argv.is_empty() {
            return Err(ProcessCommandError::new(
                "/argv",
                format!("argv must start with a verb: {KNOWN_PROCESS_VERBS}"),
            ));
        }
        if is_help_argv(&self.argv) {
            if !self.options.is_empty() {
                return Err(ProcessCommandError::new(
                    "/options",
                    "help takes no options; call process with {\"argv\":[\"help\"]}",
                ));
            }
            return Ok(ProcessCommand::Help(process_help_topic(&self.argv)));
        }
        match self.verb() {
            ProcessVerb::Spawn => {
                reject_unknown_process_options(&self.options, &["tool", "arguments"], "spawn")?;
                let tool_name = process_positional_or_option(
                    &self.argv,
                    &self.options,
                    "tool",
                    "/options/tool",
                    "spawn",
                )?;
                let args = match self.options.get("arguments") {
                    None | Some(serde_json::Value::Null) => serde_json::Map::new(),
                    Some(serde_json::Value::Object(map)) => map.clone(),
                    Some(_) => {
                        return Err(ProcessCommandError::new(
                            "/options/arguments",
                            "options.arguments must be a JSON object",
                        ));
                    }
                };
                Ok(ProcessCommand::Spawn(BackgroundToolArgs {
                    tool_name,
                    args,
                }))
            }
            ProcessVerb::Wait => {
                reject_unknown_process_options(
                    &self.options,
                    &["handle", "timeout_secs", "timeout_ms"],
                    "wait",
                )?;
                let tool_call_id = process_positional_or_option(
                    &self.argv,
                    &self.options,
                    "handle",
                    "/handle",
                    "wait",
                )?;
                let secs = match self.options.get("timeout_secs") {
                    None | Some(serde_json::Value::Null) => None,
                    Some(value) => Some(value.as_u64().ok_or_else(|| {
                        ProcessCommandError::new(
                            "/options/timeout_secs",
                            "options.timeout_secs must be a non-negative integer",
                        )
                    })?),
                };
                let ms = match self.options.get("timeout_ms") {
                    None | Some(serde_json::Value::Null) => None,
                    Some(value) => Some(value.as_u64().ok_or_else(|| {
                        ProcessCommandError::new(
                            "/options/timeout_ms",
                            "options.timeout_ms must be a non-negative integer",
                        )
                    })?),
                };
                let timeout_secs = match (secs, ms) {
                    (Some(_), Some(_)) => {
                        return Err(ProcessCommandError::new(
                            "/options",
                            "provide at most one of options.timeout_secs or options.timeout_ms",
                        ));
                    }
                    (Some(s), None) => Some(s),
                    (None, Some(ms)) => Some(ms.div_ceil(1000).max(1)),
                    (None, None) => None,
                };
                Ok(ProcessCommand::Wait(ProcessWaitArgs {
                    tool_call_id,
                    timeout_secs,
                }))
            }
            ProcessVerb::Read => {
                reject_unknown_process_options(
                    &self.options,
                    &["handle", "offset", "max_tokens"],
                    "read",
                )?;
                let tool_call_id = process_positional_or_option(
                    &self.argv,
                    &self.options,
                    "handle",
                    "/handle",
                    "read",
                )?;
                let offset = match self.options.get("offset") {
                    None | Some(serde_json::Value::Null) => 0,
                    Some(value) => value.as_u64().ok_or_else(|| {
                        ProcessCommandError::new(
                            "/options/offset",
                            "options.offset must be a non-negative integer",
                        )
                    })?,
                };
                let max_tokens = match self.options.get("max_tokens") {
                    None | Some(serde_json::Value::Null) => 4096,
                    Some(value) => value
                        .as_u64()
                        .and_then(|v| u32::try_from(v).ok())
                        .ok_or_else(|| {
                            ProcessCommandError::new(
                                "/options/max_tokens",
                                "options.max_tokens must be a positive integer",
                            )
                        })?,
                };
                Ok(ProcessCommand::Read(ProcessReadArgs {
                    tool_call_id,
                    offset,
                    max_tokens,
                }))
            }
            ProcessVerb::List => {
                if self.argv.len() > 1 {
                    return Err(ProcessCommandError::new(
                        "/argv",
                        "process list takes no positional arguments",
                    ));
                }
                reject_unknown_process_options(&self.options, &["status", "limit"], "list")?;
                let status = match self.options.get("status") {
                    None | Some(serde_json::Value::Null) => None,
                    Some(serde_json::Value::String(s)) => {
                        if !matches!(s.as_str(), "running" | "terminal" | "all") {
                            return Err(ProcessCommandError::new(
                                "/options/status",
                                "options.status must be running, terminal, or all",
                            ));
                        }
                        Some(s.clone())
                    }
                    Some(_) => {
                        return Err(ProcessCommandError::new(
                            "/options/status",
                            "options.status must be a string (running, terminal, or all)",
                        ));
                    }
                };
                let limit = match self.options.get("limit") {
                    None | Some(serde_json::Value::Null) => None,
                    Some(value) => Some(
                        value
                            .as_u64()
                            .and_then(|v| u32::try_from(v).ok())
                            .ok_or_else(|| {
                                ProcessCommandError::new(
                                    "/options/limit",
                                    "options.limit must be a positive integer",
                                )
                            })?,
                    ),
                };
                Ok(ProcessCommand::List(ProcessListArgs { status, limit }))
            }
            ProcessVerb::Cancel => {
                reject_unknown_process_options(&self.options, &["handle", "reason"], "cancel")?;
                let tool_call_id = process_positional_or_option(
                    &self.argv,
                    &self.options,
                    "handle",
                    "/handle",
                    "cancel",
                )?;
                let reason = match self.options.get("reason") {
                    None | Some(serde_json::Value::Null) => None,
                    Some(serde_json::Value::String(s)) => {
                        if s.trim().is_empty() {
                            return Err(ProcessCommandError::new(
                                "/options/reason",
                                "reason must be omitted or non-empty",
                            ));
                        }
                        Some(s.clone())
                    }
                    Some(_) => {
                        return Err(ProcessCommandError::new(
                            "/options/reason",
                            "options.reason must be a string",
                        ));
                    }
                };
                Ok(ProcessCommand::Cancel(ProcessCancelArgs {
                    tool_call_id,
                    reason,
                }))
            }
            ProcessVerb::Help => unreachable!("handled by is_help_argv"),
            ProcessVerb::Unknown => {
                let verb = self.argv.first().map(String::as_str).unwrap_or("");
                Err(ProcessCommandError::new(
                    "/argv/0",
                    format!(
                        "unknown process verb '{verb}'; expected {KNOWN_PROCESS_VERBS}. Call process with {{\"argv\":[\"help\"]}}."
                    ),
                ))
            }
        }
    }
}

pub fn parse_process_command_str(
    args: &str,
) -> std::result::Result<ProcessCommand, ProcessCommandError> {
    let params: ProcessToolParams = serde_json::from_str(args).map_err(|error| {
        ProcessCommandError::new("/", format!("invalid process arguments: {error}"))
    })?;
    params.parse()
}

pub fn spawned_tool_call_id(parent_doc_id: &str) -> String {
    format!("spawned:{parent_doc_id}")
}

pub fn spawned_tool_call_key(parent_doc_id: &str) -> String {
    format!("{parent_doc_id}:spawned-background")
}

fn parse_process_spawn_args_value(value: &serde_json::Value) -> Result<BackgroundToolArgs> {
    let params: ProcessToolParams =
        serde_json::from_value(value.clone()).context("decode process spawn arguments")?;
    match params.parse()? {
        ProcessCommand::Spawn(spawn) => Ok(spawn),
        _ => anyhow::bail!("process invocation is not a spawn command"),
    }
}

pub fn parse_process_spawn_args(args: &str) -> Result<BackgroundToolArgs> {
    let value: serde_json::Value =
        serde_json::from_str(args).context("decode process spawn arguments JSON")?;
    parse_process_spawn_args_value(&value)
}
