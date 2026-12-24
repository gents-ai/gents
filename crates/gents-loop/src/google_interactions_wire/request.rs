use gents_protocol::message::{
    AssistantContent, DocumentSourceKind, Image, Message, Reasoning, ReasoningContent, ToolCall,
    ToolResult, ToolResultContent, UserContent,
};
use rapidhash::RapidHashMap;
use serde_json::{json, Map, Value};

use super::models::clamp_thinking_level;
use crate::provider::completion::CompletionRequest;
use crate::provider::wire::{self, WireError};
use crate::tool::ToolDefinition;
use crate::ToolChoice;

/// Signature value Google documents for replaying function calls that have no
/// signed thought step from the same model (e.g. after switching models mid-turn).
pub const SKIP_THOUGHT_SIGNATURE: &str = "skip_thought_signature_validator";

pub fn request_body(model: &str, request: &CompletionRequest) -> Result<Value, WireError> {
    let mut system_parts = Vec::new();
    let mut steps = Vec::new();
    let mut tool_names: RapidHashMap<String, String> = RapidHashMap::default();

    for message in request.wire_messages() {
        match message.as_ref() {
            Message::System { content } => {
                if !content.is_empty() {
                    system_parts.push(content.clone());
                }
            }
            Message::User { content } => {
                convert_user_content(content, &tool_names, &mut steps)?;
            }
            Message::Assistant { content, .. } => {
                convert_assistant_content(content, &mut tool_names, &mut steps)?;
            }
        }
    }

    if steps.is_empty() {
        return Err(WireError::Unsupported(
            "Google Interactions request input must contain at least one step",
        ));
    }

    let mut body = Map::new();
    body.insert("model".into(), json!(model));
    body.insert("store".into(), Value::Bool(false));
    body.insert("stream".into(), Value::Bool(true));

    if !system_parts.is_empty() {
        body.insert(
            "system_instruction".into(),
            json!(system_parts.join("\n\n")),
        );
    }

    if !request.tools.is_empty() {
        let selected_tools: Vec<&ToolDefinition> = match &request.tool_choice {
            Some(ToolChoice::Specific(name)) => {
                let matched: Vec<&ToolDefinition> = request
                    .tools
                    .iter()
                    .filter(|tool| tool.name == *name)
                    .collect();
                if matched.is_empty() {
                    return Err(WireError::Unsupported(
                        "Google Interactions specific tool_choice names a tool not in request.tools",
                    ));
                }
                matched
            }
            _ => request.tools.iter().collect(),
        };
        let tools: Vec<Value> = selected_tools.into_iter().map(convert_tool).collect();
        body.insert("tools".into(), Value::Array(tools));
    }

    if let Some(schema) = &request.output_schema {
        body.insert(
            "response_format".into(),
            json!({
                "type": "text",
                "mime_type": "application/json",
                "schema": schema,
            }),
        );
    }

    if let Some(generation_config) = build_generation_config(model, request) {
        body.insert("generation_config".into(), Value::Object(generation_config));
    }

    body.insert("input".into(), Value::Array(steps));
    Ok(Value::Object(body))
}

fn convert_tool(tool: &ToolDefinition) -> Value {
    let mut item = Map::new();
    item.insert("type".into(), json!("function"));
    item.insert("name".into(), json!(tool.name));
    if !tool.description.is_empty() {
        item.insert("description".into(), json!(tool.description));
    }
    if !tool.parameters.is_null() {
        item.insert("parameters".into(), tool.parameters.clone());
    }
    Value::Object(item)
}

/// External premise: the Interactions API refuses `top_k` (400, unknown
/// parameter) and ignores an in-range `temperature` and `top_p`, so the
/// request's sampling settings are not sent.
fn build_generation_config(model: &str, request: &CompletionRequest) -> Option<Map<String, Value>> {
    let mut config = Map::new();
    if let Some(requested) = requested_thinking_level(request.additional_params.as_ref()) {
        if let Some(level) = clamp_thinking_level(model, requested) {
            config.insert("thinking_level".into(), json!(level));
            config.insert("thinking_summaries".into(), json!("auto"));
        }
    }
    if let Some(max_tokens) = request.max_tokens {
        config.insert("max_output_tokens".into(), json!(max_tokens));
    }
    if !request.tools.is_empty() {
        if let Some(choice) = &request.tool_choice {
            let wire_choice = match choice {
                ToolChoice::Auto => Some("auto"),
                ToolChoice::None => Some("none"),
                ToolChoice::Required | ToolChoice::Specific(_) => Some("any"),
            };
            if let Some(wire_choice) = wire_choice {
                config.insert("tool_choice".into(), json!(wire_choice));
            }
        }
    }
    (!config.is_empty()).then_some(config)
}

fn requested_thinking_level(params: Option<&Value>) -> Option<&str> {
    let params = params?;
    params
        .pointer("/generation_config/thinking_level")
        .and_then(Value::as_str)
        .or_else(|| params.get("thinking_level").and_then(Value::as_str))
}

fn convert_user_content(
    content: &[UserContent],
    tool_names: &RapidHashMap<String, String>,
    steps: &mut Vec<Value>,
) -> Result<(), WireError> {
    let mut user_parts = Vec::new();
    let flush_user = |parts: &mut Vec<Value>, steps: &mut Vec<Value>| {
        if !parts.is_empty() {
            steps.push(json!({
                "type": "user_input",
                "content": std::mem::take(parts),
            }));
        }
    };
    for part in content {
        match part {
            UserContent::Text(text) => {
                if !text.text.is_empty() {
                    user_parts.push(json!({"type": "text", "text": text.text}));
                }
            }
            UserContent::Image(image) => {
                user_parts.push(convert_image(image)?);
            }
            UserContent::Document(document) => match &document.data {
                DocumentSourceKind::String(text) => {
                    if !text.is_empty() {
                        user_parts.push(json!({"type": "text", "text": text}));
                    }
                }
                DocumentSourceKind::Base64(data) => {
                    let mime = document
                        .media_type
                        .as_ref()
                        .map(|media| media.to_mime_type())
                        .ok_or(WireError::MediaTypeRequired("Document"))?;
                    user_parts.push(json!({
                        "type": "document",
                        "mime_type": mime,
                        "data": data,
                    }));
                }
                DocumentSourceKind::Url(uri) => {
                    user_parts.push(json!({
                        "type": "document",
                        "uri": uri,
                    }));
                }
                other => {
                    return Err(WireError::UnsupportedMediaSource {
                        kind: "Document",
                        source_kind: wire::source_name(other),
                    });
                }
            },
            UserContent::ToolResult(result) => {
                flush_user(&mut user_parts, steps);
                steps.push(convert_tool_result(result, tool_names)?);
            }
            UserContent::Audio(_) | UserContent::Video(_) => {
                return Err(WireError::Unsupported(
                    "Audio and video inputs are not yet supported on Google Interactions",
                ));
            }
        }
    }
    flush_user(&mut user_parts, steps);
    Ok(())
}

fn convert_image(image: &Image) -> Result<Value, WireError> {
    match &image.data {
        DocumentSourceKind::Base64(data) => {
            let mime = image
                .media_type
                .as_ref()
                .map(|media| media.to_mime_type())
                .ok_or(WireError::MediaTypeRequired("Image"))?;
            Ok(json!({
                "type": "image",
                "mime_type": mime,
                "data": data,
            }))
        }
        DocumentSourceKind::Url(uri) => {
            let mut obj = Map::new();
            obj.insert("type".into(), json!("image"));
            obj.insert("uri".into(), json!(uri));
            if let Some(mime) = image.media_type.as_ref().map(|media| media.to_mime_type()) {
                obj.insert("mime_type".into(), json!(mime));
            }
            Ok(Value::Object(obj))
        }
        other => Err(WireError::UnsupportedMediaSource {
            kind: "Image",
            source_kind: wire::source_name(other),
        }),
    }
}

fn convert_tool_result(
    result: &ToolResult,
    tool_names: &RapidHashMap<String, String>,
) -> Result<Value, WireError> {
    let call_id = result.call_id.as_deref().unwrap_or(&result.id);
    let mut text_parts = Vec::new();
    let mut images = Vec::new();
    for item in &result.content {
        match item {
            ToolResultContent::Text(text) => text_parts.push(text.text.as_str()),
            ToolResultContent::Image(image) => images.push(convert_image(image)?),
        }
    }
    let joined_text = text_parts.join("\n");
    let result_value = if images.is_empty() {
        Value::String(joined_text)
    } else {
        let mut parts = Vec::with_capacity(images.len() + usize::from(!joined_text.is_empty()));
        if !joined_text.is_empty() {
            parts.push(json!({"type": "text", "text": joined_text}));
        }
        parts.extend(images);
        Value::Array(parts)
    };
    let mut step = Map::new();
    step.insert("type".into(), json!("function_result"));
    step.insert("call_id".into(), json!(call_id));
    if let Some(name) = tool_names
        .get(call_id)
        .or_else(|| tool_names.get(&result.id))
    {
        step.insert("name".into(), json!(name));
    }
    step.insert("result".into(), result_value);
    Ok(Value::Object(step))
}

fn convert_assistant_content(
    content: &[AssistantContent],
    tool_names: &mut RapidHashMap<String, String>,
    steps: &mut Vec<Value>,
) -> Result<(), WireError> {
    let mut signed = false;
    for part in content {
        match part {
            AssistantContent::Reasoning(reasoning) => {
                if let Some((step, has_signature)) = convert_reasoning(reasoning) {
                    signed |= has_signature;
                    steps.push(step);
                }
            }
            AssistantContent::Text(text) => {
                if text.text.is_empty() {
                    continue;
                }
                let block = json!({"type": "text", "text": text.text});
                let merged = steps.last_mut().and_then(|previous| {
                    (previous.get("type").and_then(Value::as_str) == Some("model_output"))
                        .then(|| previous.get_mut("content").and_then(Value::as_array_mut))
                        .flatten()
                });
                if let Some(items) = merged {
                    items.push(block);
                } else {
                    steps.push(json!({"type": "model_output", "content": [block]}));
                }
            }
            AssistantContent::ToolCall(call) => {
                if !signed {
                    steps.push(json!({
                        "type": "thought",
                        "signature": SKIP_THOUGHT_SIGNATURE,
                    }));
                    signed = true;
                }
                let (call_id, step) = convert_tool_call(call);
                tool_names.insert(call.id.clone(), call.function.name.clone());
                tool_names.insert(call_id, call.function.name.clone());
                steps.push(step);
            }
            AssistantContent::Image(_) => {
                return Err(WireError::Unsupported(
                    "Assistant image content is not supported in Google Interactions API",
                ));
            }
        }
    }
    Ok(())
}

fn convert_reasoning(reasoning: &Reasoning) -> Option<(Value, bool)> {
    let mut summary_text = String::new();
    let mut signature: Option<String> = None;
    for item in &reasoning.content {
        match item {
            ReasoningContent::Text {
                text,
                signature: sig,
            } => {
                if !text.is_empty() {
                    summary_text.push_str(text);
                }
                if let Some(sig) = sig.as_deref().filter(|s| !s.is_empty()) {
                    signature = Some(sig.to_owned());
                }
            }
            ReasoningContent::Summary(text) => {
                if !text.is_empty() {
                    summary_text.push_str(text);
                }
            }
            ReasoningContent::Encrypted(sig) if !sig.is_empty() => {
                signature = Some(sig.clone());
            }
            ReasoningContent::Encrypted(_) | ReasoningContent::Redacted { .. } => {}
        }
    }
    let has_summary = !summary_text.trim().is_empty();
    let has_signature = signature.is_some();
    if !has_summary && !has_signature {
        return None;
    }
    let mut step = Map::new();
    step.insert("type".into(), json!("thought"));
    if let Some(sig) = signature {
        step.insert("signature".into(), json!(sig));
    }
    if has_summary {
        step.insert(
            "summary".into(),
            json!([{"type": "text", "text": summary_text}]),
        );
    }
    Some((Value::Object(step), has_signature))
}

fn convert_tool_call(call: &ToolCall) -> (String, Value) {
    let id = call.call_id.clone().unwrap_or_else(|| call.id.clone());
    let arguments = crate::tool::normalize_tool_call_arguments(
        "egress",
        &call.function.name,
        &call.function.arguments,
    );
    let step = json!({
        "type": "function_call",
        "id": id,
        "name": call.function.name,
        "arguments": arguments,
    });
    (id, step)
}
