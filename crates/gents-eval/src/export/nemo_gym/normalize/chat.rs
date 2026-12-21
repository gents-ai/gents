use serde_json::{json, Value};

use super::{
    non_empty_content, push_role_message, stringify_arguments, stringify_content, NormalizedItem,
};

pub(super) fn normalize_chat_request(body: &Value) -> Vec<NormalizedItem> {
    let mut out = Vec::new();
    let Some(messages) = body.get("messages").and_then(Value::as_array) else {
        return out;
    };
    for msg in messages {
        normalize_chat_message(msg, &mut out);
    }
    out
}

pub(super) fn normalize_chat_message(msg: &Value, out: &mut Vec<NormalizedItem>) {
    let Some(obj) = msg.as_object() else {
        return;
    };
    let role = obj.get("role").and_then(Value::as_str).unwrap_or("user");
    match role {
        "system" | "developer" => {
            let content = normalize_chat_input_content(obj.get("content"));
            out.push(NormalizedItem::Instruction {
                role: role.to_owned(),
                content,
            });
        }
        "user" => {
            let content = normalize_chat_input_content(obj.get("content"));
            out.push(NormalizedItem::User { content });
        }
        "assistant" => {
            if let Some(reasoning) = obj
                .get("reasoning_content")
                .or_else(|| obj.get("reasoning"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
            {
                out.push(NormalizedItem::Reasoning {
                    text: reasoning.to_owned(),
                });
            }
            let content = obj.get("content");
            if let Some(non_empty) = non_empty_content(content) {
                out.push(NormalizedItem::AssistantMessage { content: non_empty });
            }
            if let Some(tool_calls) = obj.get("tool_calls").and_then(Value::as_array) {
                for call in tool_calls {
                    push_chat_tool_call(call, out);
                }
            }
        }
        "tool" => {
            let call_id = obj
                .get("tool_call_id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let output = stringify_content(obj.get("content"));
            out.push(NormalizedItem::FunctionCallOutput { call_id, output });
        }
        other => {
            let content = normalize_chat_input_content(obj.get("content"));
            push_role_message(other, content, out);
        }
    }
}

fn push_chat_tool_call(call: &Value, out: &mut Vec<NormalizedItem>) {
    let Some(obj) = call.as_object() else {
        return;
    };
    let func = obj.get("function").and_then(Value::as_object);
    let call_id = obj
        .get("id")
        .or_else(|| obj.get("call_id"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let name = func
        .and_then(|f| f.get("name"))
        .or_else(|| obj.get("name"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let arguments = stringify_arguments(
        func.and_then(|f| f.get("arguments"))
            .or_else(|| obj.get("arguments")),
    );
    out.push(NormalizedItem::FunctionCall {
        call_id,
        name,
        arguments,
        status: "completed".to_owned(),
    });
}

fn normalize_chat_input_content(value: Option<&Value>) -> Value {
    match value {
        None | Some(Value::Null) => Value::String(String::new()),
        Some(Value::String(text)) => Value::String(text.clone()),
        Some(Value::Array(blocks)) => {
            let has_non_text = blocks.iter().any(|block| {
                block.get("image_url").is_some()
                    || matches!(
                        block.get("type").and_then(Value::as_str),
                        Some("image_url" | "input_image" | "file" | "input_file")
                    )
            });
            if !has_non_text {
                return Value::String(stringify_content(Some(&Value::Array(blocks.clone()))));
            }
            let normalized = blocks
                .iter()
                .map(normalize_chat_content_part)
                .collect::<Vec<_>>();
            Value::Array(normalized)
        }
        Some(other) => Value::String(other.to_string()),
    }
}

fn normalize_chat_content_part(block: &Value) -> Value {
    let Some(obj) = block.as_object() else {
        return json!({
            "type": "input_text",
            "text": stringify_content(Some(block)),
        });
    };
    match obj.get("type").and_then(Value::as_str) {
        Some("text" | "input_text") => json!({
            "type": "input_text",
            "text": obj.get("text").and_then(Value::as_str).unwrap_or_default(),
        }),
        Some("image_url") => {
            let mut out = serde_json::Map::new();
            out.insert("type".to_owned(), Value::String("input_image".to_owned()));
            match obj.get("image_url") {
                Some(Value::String(url)) => {
                    out.insert("image_url".to_owned(), Value::String(url.clone()));
                }
                Some(Value::Object(img)) => {
                    if let Some(url) = img.get("url").and_then(Value::as_str) {
                        out.insert("image_url".to_owned(), Value::String(url.to_owned()));
                    }
                    if let Some(detail) = img.get("detail").and_then(Value::as_str) {
                        out.insert("detail".to_owned(), Value::String(detail.to_owned()));
                    }
                }
                _ => {}
            }
            Value::Object(out)
        }
        _ => block.clone(),
    }
}
