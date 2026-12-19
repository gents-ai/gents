use gents_protocol::message::{
    AssistantContent, AudioMediaType, DocumentMediaType, DocumentSourceKind, Message,
    ReasoningContent, ToolResult, UserContent,
};
use serde_json::{json, Map, Value};

use crate::backend_provider::BackendProviderKind;
use crate::openai_wire::OpenAiWireApi;
use crate::provider::completion::CompletionRequest;
use crate::provider::wire::{self, WireError};

/// The assistant field a Chat Completions server reads replayed plaintext
/// reasoning from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChatReasoningField {
    Vllm,
    Compatible,
}

impl ChatReasoningField {
    pub fn for_wire(provider: BackendProviderKind, wire: OpenAiWireApi) -> Option<Self> {
        match (provider, wire) {
            (BackendProviderKind::Vllm, OpenAiWireApi::ChatCompletions) => Some(Self::Vllm),
            (BackendProviderKind::OpenAiCompatible, OpenAiWireApi::ChatCompletions) => {
                Some(Self::Compatible)
            }
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Vllm => "reasoning",
            Self::Compatible => "reasoning_content",
        }
    }
}

/// Whose server reads the body.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChatDestination {
    /// OpenAI's own API.
    HostedOpenAi,
    /// Any other server speaking the wire, whatever it names its models.
    Compatible,
}

impl ChatDestination {
    /// External premise: OpenAI serves its API from `api.openai.com` alone.
    pub fn for_base_url(base_url: &str) -> Self {
        let hosted = base_url.trim().parse::<http::Uri>().is_ok_and(|uri| {
            uri.host()
                .is_some_and(|host| host.eq_ignore_ascii_case("api.openai.com"))
        });
        if hosted {
            Self::HostedOpenAi
        } else {
            Self::Compatible
        }
    }
}

/// The body of `request` for `model`, asking for an event stream with its
/// usage. `reasoning` names the field an assistant message's unsigned
/// reasoning text is replayed in; without it reasoning stays off the wire.
pub fn request_body(
    model: &str,
    request: &CompletionRequest,
    reasoning: Option<ChatReasoningField>,
    destination: ChatDestination,
) -> Result<Value, WireError> {
    let mut messages = Vec::new();
    for message in request.wire_messages() {
        refuse_pdf(&message)?;
        messages.extend(message_items(&message, reasoning)?);
    }
    let mut body = body(
        model,
        request,
        messages,
        output_cap(model, destination),
        true,
    )?;
    body.insert("stream_options".into(), json!({"include_usage": true}));
    Ok(Value::Object(body))
}

/// The streamed Chat Completions body of `request` around its `messages`.
/// The request's output cap is written under `cap` after its additional
/// parameters, so they never raise or repeat it. `schema_after_tools` holds a
/// structured output back from a request advertising tools until a tool has
/// answered.
///
/// External premise: servers such as llama.cpp skip tool execution when
/// `response_format` accompanies tools on the first turn.
pub(crate) fn body(
    model: &str,
    request: &CompletionRequest,
    messages: Vec<Value>,
    cap: &str,
    schema_after_tools: bool,
) -> Result<Map<String, Value>, WireError> {
    if messages.is_empty() {
        return Err(WireError::NoMessages);
    }
    let has_tool_result = messages.iter().any(|message| message["role"] == "tool");
    let mut body = Map::new();
    body.insert("model".into(), json!(model));
    body.insert("messages".into(), Value::Array(messages));
    if !request.tools.is_empty() {
        body.insert(
            "tools".into(),
            Value::Array(wire::chat_tools(&request.tools)),
        );
    }
    if let Some(choice) = &request.tool_choice {
        body.insert("tool_choice".into(), wire::chat_tool_choice(choice));
    }
    if let Some(temperature) = request.temperature {
        body.insert("temperature".into(), json!(temperature));
    }
    wire::merge_capped(
        &mut body,
        request.additional_params.as_ref(),
        cap,
        request.max_tokens,
    );
    let held_back = schema_after_tools && !request.tools.is_empty() && !has_tool_result;
    if let Some(schema) = request.output_schema.as_ref().filter(|_| !held_back) {
        body.insert(
            "response_format".into(),
            json!({"type": "json_schema", "json_schema": wire::strict_json_schema(schema)}),
        );
    }
    body.insert("stream".into(), Value::Bool(true));
    Ok(body)
}

/// External premise: OpenAI's reasoning and GPT-5+ models (the o-series,
/// `gpt-5*`, `gpt-6*`, ..., including `ft:` fine-tunes) refuse `max_tokens` on
/// Chat Completions and read `max_completion_tokens`; every other Chat
/// Completions server reads `max_tokens`, whatever its models are named.
fn output_cap(model: &str, destination: ChatDestination) -> &'static str {
    let base = model.strip_prefix("ft:").unwrap_or(model);
    let o_series = base
        .strip_prefix('o')
        .is_some_and(|rest| rest.starts_with(|next: char| next.is_ascii_digit()));
    let gpt_5_plus = base.strip_prefix("gpt-").is_some_and(|rest| {
        let digits = rest
            .as_bytes()
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        rest[..digits].parse::<u32>().is_ok_and(|major| major >= 5)
    });
    if destination == ChatDestination::HostedOpenAi && (o_series || gpt_5_plus) {
        "max_completion_tokens"
    } else {
        "max_tokens"
    }
}

pub(crate) fn system_message(text: &str) -> Value {
    json!({"role": "system", "content": [{"type": "text", "text": text}]})
}

/// The Chat Completions message flattens a document to prose, so a binary PDF
/// is refused rather than sent to the model as base64 text.
fn refuse_pdf(message: &Message) -> Result<(), WireError> {
    let Message::User { content } = message else {
        return Ok(());
    };
    let pdf = content.iter().any(|part| {
        matches!(
            part,
            UserContent::Document(document) if document.media_type == Some(DocumentMediaType::Pdf)
        )
    });
    if pdf {
        Err(WireError::ChatCompletionsPdf)
    } else {
        Ok(())
    }
}

/// Whether `message` reaches the wire at all: an assistant message carrying
/// only reasoning has no Chat Completions form.
pub(crate) fn is_visible(message: &Message) -> bool {
    match message {
        Message::Assistant { content, .. } => {
            content.is_empty()
                || content.iter().any(|part| {
                    matches!(
                        part,
                        AssistantContent::Text(_) | AssistantContent::ToolCall(_)
                    )
                })
        }
        Message::System { .. } | Message::User { .. } => true,
    }
}

fn message_items(
    message: &Message,
    reasoning: Option<ChatReasoningField>,
) -> Result<Vec<Value>, WireError> {
    match message {
        Message::System { content } => Ok(vec![system_message(content)]),
        Message::User { content } => user_items(content),
        Message::Assistant { content, .. } => {
            Ok(assistant_item(content, reasoning)?.into_iter().collect())
        }
    }
}

fn user_items(content: &[UserContent]) -> Result<Vec<Value>, WireError> {
    user_messages(content, tool_item, user_part)
}

/// A user message's tool results as `tool` messages, then its other parts as
/// one `user` message, each in their order. The results lead because a
/// server reads them only directly after the assistant message that called.
pub(crate) fn user_messages(
    content: &[UserContent],
    tool_item: fn(&ToolResult) -> Result<Value, WireError>,
    user_part: fn(&UserContent) -> Result<Value, WireError>,
) -> Result<Vec<Value>, WireError> {
    let mut items = Vec::new();
    let mut parts = Vec::new();
    for part in content {
        match part {
            UserContent::ToolResult(result) => items.push(tool_item(result)?),
            part => parts.push(user_part(part)?),
        }
    }
    if items.is_empty() || !parts.is_empty() {
        items.push(json!({"role": "user", "content": user_content(parts)}));
    }
    Ok(items)
}

/// A lone text part is sent as a string, anything else as parts.
pub(crate) fn user_content(mut parts: Vec<Value>) -> Value {
    match parts.as_mut_slice() {
        [] => Value::String(String::new()),
        [part] if part["type"] == "text" => part["text"].take(),
        _ => Value::Array(parts),
    }
}

fn tool_item(result: &ToolResult) -> Result<Value, WireError> {
    let text = wire::tool_result_text(
        result,
        Err("OpenAI does not support images in tool results. Tool results must be text."),
    )?;
    Ok(json!({"role": "tool", "tool_call_id": result.id, "content": text}))
}

fn user_part(part: &UserContent) -> Result<Value, WireError> {
    match part {
        UserContent::Text(text) => Ok(json!({"type": "text", "text": text.text})),
        UserContent::Image(image) => {
            let mime = image.media_type.as_ref().map(|media| media.to_mime_type());
            let url = wire::media_url("Image", &image.data, mime)?;
            let detail = image.detail.clone().unwrap_or_default();
            Ok(json!({"type": "image_url", "image_url": {"url": url, "detail": detail}}))
        }
        UserContent::Document(document) => match &document.data {
            DocumentSourceKind::Base64(text) | DocumentSourceKind::String(text) => {
                Ok(json!({"type": "text", "text": text}))
            }
            _ => Err(WireError::Unsupported(
                "Documents must be base64 or a string",
            )),
        },
        UserContent::Audio(audio) => match &audio.data {
            DocumentSourceKind::Base64(data) => Ok(json!({
                "type": "input_audio",
                "input_audio": {
                    "data": data,
                    "format": audio.media_type.clone().unwrap_or(AudioMediaType::Mp3),
                },
            })),
            _ => Err(WireError::Unsupported("Audio must be base64 encoded data")),
        },
        UserContent::ToolResult(_) => Err(WireError::Unsupported(
            "Tool result is in unsupported format",
        )),
        UserContent::Video(_) => Err(WireError::Unsupported("Video is in unsupported format")),
    }
}

fn assistant_item(
    content: &[AssistantContent],
    reasoning: Option<ChatReasoningField>,
) -> Result<Option<Value>, WireError> {
    let mut text = Vec::new();
    let mut tool_calls = Vec::new();
    let mut replayed = String::new();
    for part in content {
        match part {
            AssistantContent::Text(part) => text.push(json!({"type": "text", "text": part.text})),
            AssistantContent::ToolCall(call) => tool_calls.push(wire::chat_tool_call(call)),
            AssistantContent::Reasoning(part) => {
                for block in &part.content {
                    if let ReasoningContent::Text {
                        text,
                        signature: None,
                    } = block
                    {
                        replayed.push_str(text);
                    }
                }
            }
            AssistantContent::Image(_) => return Err(WireError::Unsupported(
                "The OpenAI Completions API doesn't support image content in assistant messages!",
            )),
        }
    }
    if text.is_empty() && tool_calls.is_empty() {
        return Ok(None);
    }
    let mut item = Map::new();
    item.insert("role".into(), json!("assistant"));
    if !text.is_empty() {
        item.insert("content".into(), Value::Array(text));
    }
    if !tool_calls.is_empty() {
        item.insert("tool_calls".into(), Value::Array(tool_calls));
    }
    if let Some(field) = reasoning.filter(|_| !replayed.is_empty()) {
        item.insert(field.name().into(), Value::String(replayed));
    }
    Ok(Some(Value::Object(item)))
}
