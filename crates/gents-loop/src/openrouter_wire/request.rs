use gents_protocol::message::{
    AssistantContent, DocumentMediaType, DocumentSourceKind, Message, ToolResult, UserContent,
};
use serde_json::{json, Map, Value};

use super::reasoning::{block_details, tool_call_detail, ReasoningDetail};
use crate::openai_chat_wire::{system_message, user_messages};
use crate::provider::completion::CompletionRequest;
use crate::provider::wire::{self, WireError};

/// The body of `request` for `model`, asking for an event stream.
pub fn request_body(model: &str, request: &CompletionRequest) -> Result<Value, WireError> {
    let mut messages = Vec::new();
    for message in request.wire_messages() {
        match &*message {
            Message::System { content } => messages.push(system_message(content)),
            Message::User { content } => {
                messages.extend(user_messages(content, tool_item, user_part)?)
            }
            Message::Assistant { content, .. } => messages.push(assistant_item(content)?),
        }
    }
    let body = crate::openai_chat_wire::body(model, request, messages, "max_tokens", false)?;
    Ok(Value::Object(body))
}

fn tool_item(result: &ToolResult) -> Result<Value, WireError> {
    let text = wire::tool_result_text(result, Ok("[Image content not supported in tool results]"))?;
    Ok(json!({"role": "tool", "tool_call_id": result.id, "content": text}))
}

fn user_part(part: &UserContent) -> Result<Value, WireError> {
    match part {
        UserContent::Text(text) => Ok(json!({"type": "text", "text": text.text})),
        UserContent::Image(image) => {
            let mime = image.media_type.as_ref().map(|media| media.to_mime_type());
            let mut image_url = Map::new();
            image_url.insert(
                "url".into(),
                json!(wire::media_url("Image", &image.data, mime)?),
            );
            if let Some(detail) = &image.detail {
                image_url.insert("detail".into(), json!(detail));
            }
            Ok(json!({"type": "image_url", "image_url": image_url}))
        }
        UserContent::Document(document) => {
            let mime = document
                .media_type
                .as_ref()
                .map_or("application/pdf", |media| media.to_mime_type());
            let file_data = match &document.data {
                DocumentSourceKind::String(text) => {
                    return Ok(json!({"type": "text", "text": text}))
                }
                data => wire::media_url("Document", data, Some(mime))?,
            };
            let mut file = Map::new();
            if let Some(media_type) = &document.media_type {
                file.insert("filename".into(), json!(filename(media_type)));
            }
            file.insert("file_data".into(), json!(file_data));
            Ok(json!({"type": "file", "file": file}))
        }
        UserContent::Audio(audio) => match (&audio.data, &audio.media_type) {
            (DocumentSourceKind::Base64(data), Some(format)) => Ok(json!({
                "type": "input_audio",
                "input_audio": {"data": data, "format": format},
            })),
            (DocumentSourceKind::Base64(_), None) => Err(WireError::MediaTypeRequired("Audio")),
            (other, _) => Err(WireError::UnsupportedMediaSource {
                kind: "Audio",
                source_kind: wire::source_name(other),
            }),
        },
        UserContent::Video(video) => {
            let mime = video.media_type.as_ref().map(|media| media.to_mime_type());
            Ok(json!({
                "type": "video_url",
                "video_url": {"url": wire::media_url("Video", &video.data, mime)?},
            }))
        }
        UserContent::ToolResult(_) => Err(WireError::Unsupported(
            "Tool results should be handled as separate messages",
        )),
    }
}

fn filename(media_type: &DocumentMediaType) -> &'static str {
    match media_type {
        DocumentMediaType::Pdf => "document.pdf",
        DocumentMediaType::Txt => "document.txt",
        DocumentMediaType::Html => "document.html",
        DocumentMediaType::Markdown => "document.md",
        DocumentMediaType::Csv => "document.csv",
        DocumentMediaType::Xml => "document.xml",
        _ => "document",
    }
}

fn assistant_item(content: &[AssistantContent]) -> Result<Value, WireError> {
    let mut text = Vec::new();
    let mut tool_calls = Vec::new();
    let mut details: Vec<ReasoningDetail> = Vec::new();
    for part in content {
        match part {
            AssistantContent::Text(part) => text.push(json!({"type": "text", "text": part.text})),
            AssistantContent::ToolCall(call) => {
                details.extend(tool_call_detail(call));
                tool_calls.push(wire::chat_tool_call(call));
            }
            AssistantContent::Reasoning(reasoning) => {
                let blocks = block_details(reasoning, details.len());
                details.extend(blocks);
            }
            AssistantContent::Image(_) => {
                return Err(WireError::Unsupported(
                    "OpenRouter currently doesn't support images.",
                ))
            }
        }
    }
    let mut item = Map::new();
    item.insert("role".into(), json!("assistant"));
    item.insert("content".into(), Value::Array(text));
    if !tool_calls.is_empty() {
        item.insert("tool_calls".into(), Value::Array(tool_calls));
    }
    if !details.is_empty() {
        item.insert("reasoning_details".into(), json!(details));
    }
    Ok(Value::Object(item))
}
