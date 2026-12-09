//! What the OpenAI-family wire codecs share: the failures of projecting a
//! request, the pieces of a request body, and the reassembly of streamed tool
//! calls.

use std::collections::BTreeMap;

use gents_protocol::message::{DocumentSourceKind, ToolCall, ToolResult, ToolResultContent};
use serde_json::{json, Map, Value};

use super::error::CompletionError;
use super::http;
use super::sse::Items;
use super::streaming::{RawStreamingChoice, RawStreamingToolCall, ToolCallDeltaContent};
use crate::tool::ToolDefinition;
use crate::ToolChoice;

/// Why a request has no body on a provider's wire.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum WireError {
    #[error(
        "PDF attachments are not supported by the OpenAI Chat Completions transport; use a provider with document support"
    )]
    ChatCompletionsPdf,
    #[error("Chat Completions request has no provider-compatible messages after conversion")]
    NoMessages,
    #[error("OpenAI Responses request input must contain at least one item")]
    NoInput,
    #[error("{0}")]
    Unsupported(&'static str),
    #[error("Unsupported document type: {0}")]
    UnsupportedSource(&'static str),
    #[error("{0} media type required for base64 encoding")]
    MediaTypeRequired(&'static str),
    #[error("{kind} cannot be sent from a {source_kind} source")]
    UnsupportedMediaSource {
        kind: &'static str,
        source_kind: &'static str,
    },
    #[error("An OpenAI-generated ID is required when using OpenAI reasoning items")]
    ReasoningIdRequired,
    #[error("OpenAI Responses `reasoning` in additional_params must be an object")]
    ResponsesReasoning,
    #[error("Invalid OpenAI Responses tools payload in additional_params: tools must be an array of objects")]
    ResponsesTools,
}

pub(crate) fn source_name(source: &DocumentSourceKind) -> &'static str {
    match source {
        DocumentSourceKind::Url(_) => "url",
        DocumentSourceKind::Base64(_) => "base64",
        DocumentSourceKind::Raw(_) => "raw",
        DocumentSourceKind::String(_) => "string",
        DocumentSourceKind::Unknown => "unknown",
    }
}

pub(crate) fn data_url(mime: &str, data: &str) -> String {
    format!("data:{mime};base64,{data}")
}

/// Media as the URL a wire carries: its own URL, or a data URL of its base64
/// bytes under `mime`.
pub(crate) fn media_url(
    kind: &'static str,
    data: &DocumentSourceKind,
    mime: Option<&str>,
) -> Result<String, WireError> {
    match data {
        DocumentSourceKind::Url(url) => Ok(url.clone()),
        DocumentSourceKind::Base64(data) => mime
            .map(|mime| data_url(mime, data))
            .ok_or(WireError::MediaTypeRequired(kind)),
        other => Err(WireError::UnsupportedMediaSource {
            kind,
            source_kind: source_name(other),
        }),
    }
}

/// A tool result's text parts joined by lines. `image` is what an image part
/// is sent as, or why the wire refuses it.
pub(crate) fn tool_result_text(
    result: &ToolResult,
    image: Result<&'static str, &'static str>,
) -> Result<String, WireError> {
    let parts = result
        .content
        .iter()
        .map(|content| match content {
            ToolResultContent::Text(text) => Ok(text.text.as_str()),
            ToolResultContent::Image(_) => image.map_err(WireError::Unsupported),
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(parts.join("\n"))
}

/// A tool call's arguments as the JSON text a provider reads.
pub(crate) fn arguments_text(call: &ToolCall) -> String {
    crate::tool::normalize_tool_call_arguments(
        "egress",
        &call.function.name,
        &call.function.arguments,
    )
    .to_string()
}

pub(crate) fn chat_tool_call(call: &ToolCall) -> Value {
    json!({
        "id": call.id,
        "type": "function",
        "function": {"name": call.function.name, "arguments": arguments_text(call)},
    })
}

pub(crate) fn chat_tools(tools: &[ToolDefinition]) -> Vec<Value> {
    tools
        .iter()
        .map(|tool| {
            json!({
                "type": "function",
                "function": {
                    "name": tool.name,
                    "description": tool.description,
                    "parameters": tool.parameters,
                },
            })
        })
        .collect()
}

/// A tool choice as a mode or the one function it names; `named` gives the
/// wire's shape of a named function.
pub(crate) fn tool_choice(choice: &ToolChoice, named: fn(&str) -> Value) -> Value {
    match choice {
        ToolChoice::Auto => json!("auto"),
        ToolChoice::None => json!("none"),
        ToolChoice::Required => json!("required"),
        ToolChoice::Specific(name) => named(name),
    }
}

pub(crate) fn chat_tool_choice(choice: &ToolChoice) -> Value {
    tool_choice(
        choice,
        |name| json!({"type": "function", "function": {"name": name}}),
    )
}

const CHAT_OUTPUT_CAPS: [&str; 2] = ["max_tokens", "max_completion_tokens"];

/// `extra` merged into a Chat Completions `body`, then its one output cap
/// under `cap`: the request's, the budget owner's, in place of any `extra`
/// named, and otherwise the one `extra` named under either spelling.
pub(crate) fn merge_capped(
    body: &mut Map<String, Value>,
    extra: Option<&Value>,
    cap: &str,
    max_tokens: Option<u64>,
) {
    merge(body, extra);
    let named = CHAT_OUTPUT_CAPS.map(|field| (field, body.remove(field)));
    let extra_cap = |preferred: bool| {
        named
            .iter()
            .find(|(field, value)| (*field == cap) == preferred && value.is_some())
            .and_then(|(_, value)| value.clone())
    };
    let value = max_tokens
        .map(|max_tokens| json!(max_tokens))
        .or_else(|| extra_cap(true))
        .or_else(|| extra_cap(false));
    if let Some(value) = value {
        body.insert(cap.into(), value);
    }
}

/// `schema` as a strict structured output: its name (its title), the schema
/// sanitized, and `strict`.
pub(crate) fn strict_json_schema(schema: &Value) -> Map<String, Value> {
    let name = schema
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("response_schema");
    let mut sanitized = schema.clone();
    sanitize_schema(&mut sanitized);
    let mut format = Map::new();
    format.insert("name".into(), json!(name));
    format.insert("schema".into(), sanitized);
    format.insert("strict".into(), Value::Bool(true));
    format
}

/// OpenAI's strict structured outputs: every object closed with all of its
/// properties required, `$ref` alone in its schema, and `anyOf` for `oneOf`.
pub(crate) fn sanitize_schema(schema: &mut Value) {
    let Value::Object(object) = schema else {
        return;
    };
    if object.contains_key("$ref") {
        object.retain(|key, _| key == "$ref");
        return;
    }
    let is_object = object.get("type").and_then(Value::as_str) == Some("object")
        || object.contains_key("properties");
    if is_object && !object.contains_key("additionalProperties") {
        object.insert("additionalProperties".into(), Value::Bool(false));
    }
    if let Some(Value::Object(properties)) = object.get("properties") {
        let required = properties.keys().cloned().map(Value::String).collect();
        object.insert("required".into(), Value::Array(required));
    }
    for key in ["$defs", "properties"] {
        if let Some(Value::Object(children)) = object.get_mut(key) {
            children.values_mut().for_each(sanitize_schema);
        }
    }
    if let Some(items) = object.get_mut("items") {
        sanitize_schema(items);
    }
    if let Some(one_of) = object.remove("oneOf") {
        match (object.get_mut("anyOf"), one_of) {
            (Some(Value::Array(existing)), Value::Array(mut incoming)) => {
                existing.append(&mut incoming);
            }
            (Some(Value::Array(_)), _) => {}
            (_, one_of) => {
                object.insert("anyOf".into(), one_of);
            }
        }
    }
    for key in ["anyOf", "allOf"] {
        if let Some(Value::Array(variants)) = object.get_mut(key) {
            variants.iter_mut().for_each(sanitize_schema);
        }
    }
}

/// `extra`'s members written over `body`'s.
pub(crate) fn merge(body: &mut Map<String, Value>, extra: Option<&Value>) {
    if let Some(Value::Object(extra)) = extra {
        for (key, value) in extra {
            body.insert(key.clone(), value.clone());
        }
    }
}

/// Streamed Chat Completions argument text as the arguments of a tool call:
/// an empty text is no arguments, and text that is not a JSON object is kept
/// as a string for the loop's repair.
pub(crate) fn chat_arguments(text: &str) -> Value {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Value::Object(Map::new());
    }
    if trimmed.starts_with('{') && trimmed.ends_with('}') {
        if let Ok(parsed) = serde_json::from_str(text) {
            return parsed;
        }
    }
    Value::String(text.to_owned())
}

/// A provider's `error` member as the failure it reports; only `null` is no
/// failure. A numeric `code` that is an HTTP error status is that status, so
/// the failure is classified as the refused response it stands for. An error
/// without a message is reported by its `code` and `type`.
pub(crate) fn provider_error(error: &Value) -> Option<CompletionError> {
    if error.is_null() {
        return None;
    }
    let field = |name: &str| nonempty(error.get(name));
    let code = match error.get("code") {
        Some(Value::Number(code)) => {
            let status = code
                .as_u64()
                .and_then(|code| u16::try_from(code).ok())
                .and_then(|code| ::http::StatusCode::from_u16(code).ok())
                .filter(|status| status.is_client_error() || status.is_server_error());
            if let Some(status) = status {
                let detail = error.as_str().or(field("message")).or(field("type"));
                return Some(CompletionError::HttpError(match detail {
                    Some(detail) => {
                        http::Error::InvalidStatusCodeWithMessage(status, detail.to_owned())
                    }
                    None => http::Error::InvalidStatusCode(status),
                }));
            }
            Some(code.to_string())
        }
        _ => field("code").map(str::to_owned),
    };
    let message = error
        .as_str()
        .or(field("message"))
        .or(field("type"))
        .map(str::to_owned);
    let mut parts: Vec<String> = code.into_iter().chain(message).collect();
    if parts.is_empty() {
        parts.push(error.to_string());
    }
    Some(CompletionError::ProviderError(parts.join(": ")))
}

fn nonempty(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
}

/// A streamed id or name: providers send it whole, whole again on every
/// delta, or in fragments.
fn accumulate(current: &mut String, fragment: &str) {
    if current != fragment {
        current.push_str(fragment);
    }
}

struct OpenCall {
    call: RawStreamingToolCall,
    text: String,
}

impl OpenCall {
    fn new() -> Self {
        Self {
            call: RawStreamingToolCall::empty(),
            text: String::new(),
        }
    }

    fn finish(self) -> RawStreamingToolCall {
        let mut call = self.call;
        call.arguments = chat_arguments(&self.text);
        call.raw_arguments = (!self.text.is_empty()).then_some(self.text);
        call
    }
}

/// Whether a delta at an open call's index starts the next call.
enum Boundary {
    Same,
    Next,
    Ambiguous,
}

/// The tool calls of a Chat Completions stream, reassembled from the deltas
/// of each `index`.
#[derive(Default)]
pub(crate) struct ToolCallDeltas {
    completed: Vec<RawStreamingToolCall>,
    open: BTreeMap<u64, OpenCall>,
}

impl ToolCallDeltas {
    /// One `delta.tool_calls` entry; a delta without an index is index 0's.
    pub(crate) fn push(&mut self, delta: &Value, items: &mut Items) -> Result<(), CompletionError> {
        let index = delta.get("index").and_then(Value::as_u64).unwrap_or(0);
        let id = nonempty(delta.get("id"));
        let function = delta.get("function");
        let name = nonempty(function.and_then(|function| function.get("name")));
        let boundary = self
            .open
            .get(&index)
            .map_or(Boundary::Same, |open| boundary(open, id));
        match boundary {
            Boundary::Same => {}
            Boundary::Next => self
                .completed
                .extend(self.open.remove(&index).map(OpenCall::finish)),
            Boundary::Ambiguous => {
                return Err(CompletionError::ResponseError(format!(
                    "Chat Completions tool call {index} changed its id inside its arguments"
                )))
            }
        }
        let open = self.open.entry(index).or_insert_with(OpenCall::new);
        if let Some(id) = id {
            accumulate(&mut open.call.id, id);
        }
        let delta_item = |open: &OpenCall, content| RawStreamingChoice::ToolCallDelta {
            id: open.call.id.clone(),
            internal_call_id: open.call.internal_call_id.clone(),
            content,
        };
        if let Some(name) = name.filter(|name| open.call.name != *name) {
            open.call.name.push_str(name);
            let name = ToolCallDeltaContent::Name(open.call.name.clone());
            items.push(delta_item(open, name));
        }
        if let Some(chunk) = nonempty(function.and_then(|function| function.get("arguments"))) {
            items.push(delta_item(
                open,
                ToolCallDeltaContent::Delta(chunk.to_owned()),
            ));
            open.text.push_str(chunk);
        }
        Ok(())
    }

    /// The call with provider id `id`, finished or still open.
    pub(crate) fn by_id(&mut self, id: &str) -> Option<&mut RawStreamingToolCall> {
        self.completed
            .iter_mut()
            .chain(self.open.values_mut().map(|open| &mut open.call))
            .find(|call| call.id == id)
    }

    /// Every call: those a reused index finished, in order, then the open
    /// ones in index order.
    pub(crate) fn drain(&mut self) -> Items {
        std::mem::take(&mut self.completed)
            .into_iter()
            .chain(
                std::mem::take(&mut self.open)
                    .into_values()
                    .map(OpenCall::finish),
            )
            .map(RawStreamingChoice::ToolCall)
            .collect()
    }
}

/// Gateways that send every call under one index start the next with a new
/// id. A new id after whole arguments is the next call; before any argument
/// text it is a fragment of this call's id, as a new name is of its name;
/// inside argument text it cannot be told apart.
fn boundary(open: &OpenCall, id: Option<&str>) -> Boundary {
    let new_id = id.is_some_and(|id| !open.call.id.is_empty() && id != open.call.id);
    if !new_id || open.text.is_empty() {
        Boundary::Same
    } else if serde_json::from_str::<Value>(&open.text).is_ok() {
        Boundary::Next
    } else {
        Boundary::Ambiguous
    }
}
