use rapidhash::RapidHashMap;
use serde_json::Value;

use super::{
    non_empty_content, push_role_message, stringify_arguments, stringify_content, NormalizedItem,
};

const VALID_FUNCTION_CALL_STATUSES: &[&str] = &["in_progress", "completed", "incomplete"];

pub(super) fn normalize_responses_request(body: &Value) -> Vec<NormalizedItem> {
    let mut out = Vec::new();
    if let Some(instructions) = body
        .get("instructions")
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
    {
        out.push(NormalizedItem::Instruction {
            role: "system".to_owned(),
            content: Value::String(instructions.to_owned()),
        });
    }
    match body.get("input") {
        Some(Value::String(text)) if !text.is_empty() => {
            out.push(NormalizedItem::User {
                content: Value::String(text.clone()),
            });
        }
        Some(Value::Array(items)) => {
            for item in items {
                normalize_responses_item(item, &mut out);
            }
        }
        _ => {}
    }
    out
}

pub(super) fn normalize_responses_item(item: &Value, out: &mut Vec<NormalizedItem>) {
    let Some(obj) = item.as_object() else {
        if let Some(text) = item.as_str() {
            out.push(NormalizedItem::User {
                content: Value::String(text.to_owned()),
            });
        }
        return;
    };
    match obj.get("type").and_then(Value::as_str) {
        Some("reasoning") => {
            let text = extract_reasoning_text(obj);
            if !text.is_empty() {
                out.push(NormalizedItem::Reasoning { text });
            }
        }
        Some("function_call") => {
            let call_id = obj
                .get("call_id")
                .or_else(|| obj.get("id"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let name = obj
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let arguments = stringify_arguments(obj.get("arguments"));
            let status = obj
                .get("status")
                .and_then(Value::as_str)
                .filter(|value| VALID_FUNCTION_CALL_STATUSES.contains(value))
                .unwrap_or("completed")
                .to_owned();
            out.push(NormalizedItem::FunctionCall {
                call_id,
                name,
                arguments,
                status,
            });
        }
        Some("function_call_output") => {
            let call_id = obj
                .get("call_id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let output = stringify_content(obj.get("output"));
            out.push(NormalizedItem::FunctionCallOutput { call_id, output });
        }
        Some("message") | None => {
            let Some(role) = obj.get("role").and_then(Value::as_str) else {
                return;
            };
            let content = obj
                .get("content")
                .cloned()
                .unwrap_or_else(|| Value::String(String::new()));
            push_role_message(role, content, out);
        }
        Some(_) => {
            if let Some(role) = obj.get("role").and_then(Value::as_str) {
                if let Some(content) = non_empty_content(obj.get("content")) {
                    push_role_message(role, content, out);
                }
            }
        }
    }
}

pub(super) fn collect_responses_tool_ids(value: &Value, map: &mut RapidHashMap<String, String>) {
    let Some(obj) = value.as_object() else {
        return;
    };
    if obj.get("type").and_then(Value::as_str) == Some("function_call") {
        if let (Some(item_id), Some(call_id)) = (
            obj.get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty()),
            obj.get("call_id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty()),
        ) {
            if item_id != call_id {
                map.entry(item_id.to_owned())
                    .or_insert_with(|| call_id.to_owned());
            }
        }
    }
}

fn extract_reasoning_text(obj: &serde_json::Map<String, Value>) -> String {
    let mut parts = Vec::new();
    if let Some(summary) = obj.get("summary").and_then(Value::as_array) {
        for block in summary {
            if let Some(text) = block.get("text").and_then(Value::as_str) {
                if !text.is_empty() {
                    parts.push(text.to_owned());
                }
            }
        }
    }
    if parts.is_empty() {
        if let Some(text) = obj.get("text").and_then(Value::as_str) {
            if !text.is_empty() {
                parts.push(text.to_owned());
            }
        } else if let Some(content) = obj.get("content") {
            let text = stringify_content(Some(content));
            if !text.is_empty() {
                parts.push(text);
            }
        }
    }
    parts.join("\n")
}
