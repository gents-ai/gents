use serde_json::{json, Value};

use super::{push_role_message, stringify_arguments, stringify_content, NormalizedItem};

pub(super) fn normalize_anthropic_request(body: &Value) -> Vec<NormalizedItem> {
    let mut out = Vec::new();
    if let Some(system) = body.get("system") {
        let text = stringify_content(Some(system));
        if !text.is_empty() {
            out.push(NormalizedItem::Instruction {
                role: "system".to_owned(),
                content: Value::String(text),
            });
        }
    }
    if let Some(messages) = body.get("messages").and_then(Value::as_array) {
        for msg in messages {
            normalize_anthropic_message(msg, &mut out);
        }
    }
    out
}

pub(super) fn normalize_anthropic_message(msg: &Value, out: &mut Vec<NormalizedItem>) {
    let Some(obj) = msg.as_object() else {
        return;
    };
    let role = obj.get("role").and_then(Value::as_str).unwrap_or("user");
    let Some(content) = obj.get("content") else {
        return;
    };
    match content {
        Value::String(text) => push_role_message(role, Value::String(text.clone()), out),
        Value::Array(blocks) => normalize_anthropic_blocks(role, blocks, out),
        other => push_role_message(role, Value::String(stringify_content(Some(other))), out),
    }
}

pub(super) fn has_anthropic_content_blocks(item: &Value) -> bool {
    item.get("content")
        .and_then(Value::as_array)
        .is_some_and(|blocks| {
            blocks.iter().any(|block| {
                matches!(
                    block.get("type").and_then(Value::as_str),
                    Some("tool_use" | "tool_result" | "thinking" | "redacted_thinking")
                )
            })
        })
}

fn normalize_anthropic_blocks(role: &str, blocks: &[Value], out: &mut Vec<NormalizedItem>) {
    let mut content_parts: Vec<Value> = Vec::new();
    let flush_parts = |parts: &mut Vec<Value>, out: &mut Vec<NormalizedItem>| {
        if parts.is_empty() {
            return;
        }
        let all_text = parts
            .iter()
            .all(|part| part.get("type").and_then(Value::as_str) == Some("input_text"));
        if all_text {
            let joined = parts
                .drain(..)
                .filter_map(|part| part.get("text").and_then(Value::as_str).map(str::to_owned))
                .collect::<Vec<_>>()
                .join("\n");
            push_role_message(role, Value::String(joined), out);
        } else {
            let taken = std::mem::take(parts);
            push_role_message(role, Value::Array(taken), out);
        }
    };

    for block in blocks {
        let Some(obj) = block.as_object() else {
            continue;
        };
        match obj.get("type").and_then(Value::as_str) {
            Some("thinking") => {
                flush_parts(&mut content_parts, out);
                if let Some(text) = obj
                    .get("thinking")
                    .or_else(|| obj.get("text"))
                    .and_then(Value::as_str)
                    .filter(|text| !text.is_empty())
                {
                    out.push(NormalizedItem::Reasoning {
                        text: text.to_owned(),
                    });
                }
            }
            Some("redacted_thinking") => {
                flush_parts(&mut content_parts, out);
                out.push(NormalizedItem::Reasoning {
                    text: "[redacted_thinking]".to_owned(),
                });
            }
            Some("tool_use") => {
                flush_parts(&mut content_parts, out);
                let call_id = obj
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let name = obj
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let arguments = stringify_arguments(obj.get("input"));
                out.push(NormalizedItem::FunctionCall {
                    call_id,
                    name,
                    arguments,
                    status: "completed".to_owned(),
                });
            }
            Some("tool_result") => {
                flush_parts(&mut content_parts, out);
                let call_id = obj
                    .get("tool_use_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let raw_output = stringify_content(obj.get("content"));
                let is_error = obj
                    .get("is_error")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let output = if is_error {
                    if raw_output.is_empty() {
                        "[tool_error]".to_owned()
                    } else {
                        format!("[tool_error] {raw_output}")
                    }
                } else {
                    raw_output
                };
                out.push(NormalizedItem::FunctionCallOutput { call_id, output });
            }
            Some("text") => {
                if let Some(text) = obj
                    .get("text")
                    .and_then(Value::as_str)
                    .filter(|text| !text.is_empty())
                {
                    content_parts.push(json!({
                        "type": "input_text",
                        "text": text,
                    }));
                }
            }
            Some("image") => {
                if let Some(part) = normalize_anthropic_image(obj) {
                    content_parts.push(part);
                }
            }
            Some("document") => {
                let label = anthropic_document_label(obj);
                content_parts.push(json!({
                    "type": "input_text",
                    "text": label,
                }));
            }
            Some(other) => {
                content_parts.push(json!({
                    "type": "input_text",
                    "text": format!("[unsupported_block:{other}]"),
                }));
            }
            None => {}
        }
    }
    flush_parts(&mut content_parts, out);
}

fn normalize_anthropic_image(obj: &serde_json::Map<String, Value>) -> Option<Value> {
    let source = obj.get("source")?.as_object()?;
    let url = match source.get("type").and_then(Value::as_str) {
        Some("url") => source.get("url").and_then(Value::as_str)?.to_owned(),
        Some("base64") => {
            let media_type = source
                .get("media_type")
                .and_then(Value::as_str)
                .unwrap_or("application/octet-stream");
            let data = source
                .get("data")
                .and_then(Value::as_str)
                .unwrap_or_default();
            format!("data:{media_type};base64,{data}")
        }
        _ => return None,
    };
    Some(json!({
        "type": "input_image",
        "image_url": url,
    }))
}

fn anthropic_document_label(obj: &serde_json::Map<String, Value>) -> String {
    let source = obj.get("source").and_then(Value::as_object);
    if let Some(text) = source
        .and_then(|src| src.get("data"))
        .and_then(Value::as_str)
        .filter(|_| {
            source
                .and_then(|src| src.get("type"))
                .and_then(Value::as_str)
                == Some("text")
        })
    {
        return text.to_owned();
    }
    let media_type = source
        .and_then(|src| src.get("media_type"))
        .and_then(Value::as_str)
        .unwrap_or("application/octet-stream");
    format!("[document:{media_type}]")
}
