use gents_protocol::message::{
    AssistantContent, DocumentMediaType, DocumentSourceKind, Message, Reasoning, ReasoningContent,
    ToolCall, ToolResult, UserContent,
};
use serde_json::{json, Map, Value};

use super::params;
use crate::provider::completion::CompletionRequest;
use crate::provider::wire::{self, WireError};
use crate::tool::ToolDefinition;

/// Which server reads the input items, and so which stored ids it accepts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResponsesDialect {
    /// OpenAI and servers compatible with it: a function call names its item
    /// only by an id OpenAI issued, and every assistant message is a
    /// completed item with an id.
    OpenAi,
    /// The ChatGPT Codex backend: function-call item ids as for OpenAI.
    ChatGptCodex,
    /// xAI: every id is sent as stored.
    Xai,
}

/// The OpenAI function-call item ID a stored tool-call ID may be presented as:
/// only provider-issued `fc_` handles paired with reasoning in the same
/// assistant message; a foreign native ID or a handle without reasoning is
/// omitted (`PromptAssembly.ToolCallIdentity.openAiItemId`).
pub fn openai_function_call_item_id(id: &str, has_reasoning: bool) -> Option<&str> {
    (has_reasoning && id.starts_with("fc_")).then_some(id)
}

/// The body of `request` for `model`, asking for an event stream.
pub fn request_body(
    model: &str,
    request: &CompletionRequest,
    dialect: ResponsesDialect,
) -> Result<Value, WireError> {
    let mut input = Vec::new();
    for message in request.wire_messages() {
        let first = input.len();
        input.extend(message_items(&message, dialect)?);
        if dialect == ResponsesDialect::OpenAi {
            name_assistant_items(&mut input, first);
        }
    }
    if input.is_empty() {
        return Err(WireError::NoInput);
    }
    let extra = params::Extra::read(request.additional_params.as_ref())?;

    let mut body = Map::new();
    body.insert("input".into(), Value::Array(input));
    body.insert("model".into(), json!(model));
    if let Some(max_tokens) = request.max_tokens {
        body.insert("max_output_tokens".into(), json!(max_tokens));
    }
    body.insert("stream".into(), Value::Bool(true));
    if let Some(temperature) = request.temperature {
        body.insert("temperature".into(), json!(temperature));
    }
    if let Some(choice) = &request.tool_choice {
        let named = |name: &str| json!({"type": "function", "name": name});
        body.insert("tool_choice".into(), wire::tool_choice(choice, named));
    }
    let tools: Vec<Value> = request.tools.iter().map(tool).chain(extra.tools).collect();
    if !tools.is_empty() {
        body.insert("tools".into(), Value::Array(tools));
    }
    params::write(
        &mut body,
        extra.params,
        request.output_schema.as_ref(),
        dialect,
    );
    Ok(Value::Object(body))
}

fn tool(tool: &ToolDefinition) -> Value {
    let mut item = Map::new();
    item.insert("type".into(), json!("function"));
    item.insert("name".into(), json!(tool.name));
    if !tool.parameters.is_null() {
        item.insert("parameters".into(), tool.parameters.clone());
    }
    if !tool.description.is_empty() {
        item.insert("description".into(), json!(tool.description));
    }
    Value::Object(item)
}

fn system_item(text: &str) -> Value {
    json!({
        "type": "message",
        "role": "system",
        "content": [{"type": "input_text", "text": text}],
    })
}

fn user_item(part: Value) -> Value {
    json!({"type": "message", "role": "user", "content": [part]})
}

/// An assistant message the provider did not issue has no id; OpenAI reads
/// one from its position in the input.
fn name_assistant_items(input: &mut [Value], first: usize) {
    for (index, item) in input.iter_mut().enumerate().skip(first) {
        if item["role"] == "assistant" && item.get("id").is_none() {
            item["id"] = json!(format!("msg_gents_{index}"));
        }
    }
}

fn message_items(message: &Message, dialect: ResponsesDialect) -> Result<Vec<Value>, WireError> {
    match message {
        Message::System { content } => Ok(vec![system_item(content)]),
        Message::User { content } => {
            let mut items = Vec::new();
            for part in content {
                user_items(part, &mut items)?;
            }
            Ok(items)
        }
        Message::Assistant { id, content, .. } => {
            let has_reasoning = content
                .iter()
                .any(|part| matches!(part, AssistantContent::Reasoning(_)));
            let mut reasoning = Vec::new();
            let mut items = Vec::new();
            let mut text = Vec::new();
            let mut text_at = 0;
            for part in content {
                match part {
                    AssistantContent::Text(part) => {
                        if text.is_empty() {
                            text_at = items.len();
                        }
                        text.push(output_text(&part.text, dialect));
                    }
                    AssistantContent::ToolCall(call) => {
                        items.push(function_call(call, dialect, has_reasoning))
                    }
                    AssistantContent::Reasoning(part) => reasoning.push(reasoning_item(part)?),
                    AssistantContent::Image(_) => {
                        return Err(WireError::Unsupported(
                            "Assistant image content is not supported in OpenAI Responses API",
                        ))
                    }
                }
            }
            if !text.is_empty() {
                items.insert(
                    text_at,
                    assistant_message(
                        assistant_message_id(id.as_deref(), dialect, has_reasoning),
                        text,
                    ),
                );
            }
            reasoning.append(&mut items);
            Ok(reasoning)
        }
    }
}

fn user_items(part: &UserContent, items: &mut Vec<Value>) -> Result<(), WireError> {
    match part {
        UserContent::Text(text) => {
            items.push(user_item(json!({"type": "input_text", "text": text.text})));
        }
        UserContent::ToolResult(result) => items.push(function_call_output(result)?),
        UserContent::Document(document) if document.media_type == Some(DocumentMediaType::Pdf) => {
            let (field, value) = match &document.data {
                DocumentSourceKind::Url(url) => ("file_url", url.clone()),
                DocumentSourceKind::Base64(data) => {
                    ("file_data", wire::data_url("application/pdf", data))
                }
                other => return Err(unsupported_source(other)),
            };
            items.push(user_item(json!({
                "type": "input_file",
                field: value,
                "filename": "document.pdf",
            })));
        }
        UserContent::Document(document) => match &document.data {
            DocumentSourceKind::Base64(text) | DocumentSourceKind::String(text) => {
                items.push(user_item(json!({"type": "input_text", "text": text})));
            }
            other => return Err(unsupported_source(other)),
        },
        UserContent::Image(image) => {
            let mime = image.media_type.as_ref().map(|media| media.to_mime_type());
            items.push(user_item(json!({
                "type": "input_image",
                "image_url": wire::media_url("Image", &image.data, Some(mime.unwrap_or("")))?,
                "detail": image.detail.clone().unwrap_or_default(),
            })))
        }
        UserContent::Audio(_) => return Err(WireError::Unsupported("Unsupported message: audio")),
        UserContent::Video(_) => return Err(WireError::Unsupported("Unsupported message: video")),
    }
    Ok(())
}

fn unsupported_source(source: &DocumentSourceKind) -> WireError {
    match source {
        DocumentSourceKind::Raw(_) => {
            WireError::Unsupported("Raw file data not supported, encode as base64 first")
        }
        other => WireError::UnsupportedSource(wire::source_name(other)),
    }
}

/// A tool result as the one output of its call: its text parts joined, and
/// an empty output for a result without content, so the call always has one.
fn function_call_output(result: &ToolResult) -> Result<Value, WireError> {
    let output = wire::tool_result_text(result, Err("OpenAI Responses tool results must be text"))?;
    Ok(json!({
        "type": "function_call_output",
        "call_id": result.call_id.as_ref().unwrap_or(&result.id),
        "output": output,
        "status": "completed",
    }))
}

fn output_text(text: &str, dialect: ResponsesDialect) -> Value {
    let mut part = Map::new();
    part.insert("type".into(), json!("output_text"));
    part.insert("text".into(), json!(text));
    if dialect == ResponsesDialect::OpenAi {
        part.insert("annotations".into(), json!([]));
    }
    Value::Object(part)
}

/// The assistant message item ID emitted on the wire
/// (`PromptAssembly.ToolCallIdentity.openAiAssistantMessageId`).
pub fn openai_assistant_message_id(id: Option<&str>, has_reasoning: bool) -> Option<&str> {
    has_reasoning
        .then_some(id.filter(|value| !value.is_empty()))
        .flatten()
}

fn assistant_message_id(
    id: Option<&str>,
    dialect: ResponsesDialect,
    has_reasoning: bool,
) -> Option<&str> {
    match dialect {
        ResponsesDialect::Xai => id.filter(|value| !value.is_empty()),
        ResponsesDialect::OpenAi | ResponsesDialect::ChatGptCodex => {
            openai_assistant_message_id(id, has_reasoning)
        }
    }
}

/// An assistant message's text parts as one item under its id.
fn assistant_message(id: Option<&str>, parts: Vec<Value>) -> Value {
    let mut item = Map::new();
    item.insert("type".into(), json!("message"));
    item.insert("role".into(), json!("assistant"));
    item.insert("content".into(), Value::Array(parts));
    if let Some(id) = id.filter(|id| !id.is_empty()) {
        item.insert("id".into(), json!(id));
    }
    item.insert("status".into(), json!("completed"));
    Value::Object(item)
}

/// A call the provider did not issue has no item id of its own: its call id
/// is the id it was stored under.
fn function_call(call: &ToolCall, dialect: ResponsesDialect, has_reasoning: bool) -> Value {
    let id = match dialect {
        ResponsesDialect::Xai => Some(call.id.as_str()),
        ResponsesDialect::OpenAi | ResponsesDialect::ChatGptCodex => {
            openai_function_call_item_id(&call.id, has_reasoning)
        }
    };
    let mut item = Map::new();
    item.insert("type".into(), json!("function_call"));
    if let Some(id) = id {
        item.insert("id".into(), json!(id));
    }
    item.insert("arguments".into(), json!(wire::arguments_text(call)));
    item.insert(
        "call_id".into(),
        json!(call.call_id.as_ref().unwrap_or(&call.id)),
    );
    item.insert("name".into(), json!(call.function.name));
    item.insert("status".into(), json!("completed"));
    Value::Object(item)
}

/// A reasoning item has one opaque payload: the first encrypted or redacted
/// block. Its text and summaries are its summary.
fn reasoning_item(reasoning: &Reasoning) -> Result<Value, WireError> {
    let id = reasoning
        .id
        .as_ref()
        .ok_or(WireError::ReasoningIdRequired)?;
    let mut summary = Vec::new();
    let mut encrypted = None;
    for block in &reasoning.content {
        match block {
            ReasoningContent::Text { text, .. } | ReasoningContent::Summary(text) => {
                summary.push(json!({"type": "summary_text", "text": text}));
            }
            ReasoningContent::Encrypted(data) | ReasoningContent::Redacted { data } => {
                encrypted.get_or_insert(data);
            }
        }
    }
    let mut item = Map::new();
    item.insert("type".into(), json!("reasoning"));
    item.insert("id".into(), json!(id));
    item.insert("summary".into(), Value::Array(summary));
    if let Some(encrypted) = encrypted {
        item.insert("encrypted_content".into(), json!(encrypted));
    }
    Ok(Value::Object(item))
}
