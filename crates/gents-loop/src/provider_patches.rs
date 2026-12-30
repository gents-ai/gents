use bytes::Bytes;
use serde_json::Value;

/// A Responses body as the ChatGPT Codex backend accepts it
/// (`PromptAssembly.ResponsesStorage.codexRequest`).
pub fn patch_instructions_value(value: &mut Value) {
    let Some(request) = value.as_object_mut() else {
        return;
    };
    let mut instructions: Vec<String> = request
        .get("instructions")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .into_iter()
        .collect();
    if let Some(Value::Array(items)) = request.get_mut("input") {
        items.retain(|item| {
            let system = item.get("role").and_then(Value::as_str) == Some("system");
            if system {
                instructions.extend(system_texts(item));
            }
            !system
        });
    }
    let hoisted = instructions.join(INSTRUCTION_SEPARATOR);
    if hoisted.len() > CODEX_INLINE_INSTRUCTION_LIMIT {
        request.insert(
            "instructions".to_string(),
            Value::String(CODEX_DEVELOPER_BASE_INSTRUCTIONS.to_string()),
        );
        let developer = developer_item(hoisted);
        if let Some(Value::Array(items)) = request.get_mut("input") {
            items.insert(0, developer);
        } else {
            request.insert("input".to_string(), Value::Array(vec![developer]));
        }
    } else {
        request.insert("instructions".to_string(), Value::String(hoisted));
    }
    request.insert("store".to_string(), Value::Bool(false));
    request.insert("stream".to_string(), Value::Bool(true));
    for unsupported in CHATGPT_CODEX_UNSUPPORTED_PARAMS {
        request.remove(unsupported);
    }
    if let Some(Value::Array(tools)) = request.get_mut("tools") {
        for tool in tools.iter_mut().filter_map(Value::as_object_mut) {
            tool.insert("strict".to_string(), Value::Bool(false));
        }
    }
    request_encrypted_reasoning_when_stateless(value);
}

/// [`patch_instructions_value`] over an encoded body, for a transport that
/// holds only its bytes; `None` when the body already has that form.
pub fn patch_instructions_body(body: &[u8]) -> Option<Bytes> {
    rewritten(body, |value| {
        let original = value.clone();
        patch_instructions_value(value);
        *value != original
    })
}

fn rewritten(body: &[u8], rewrite: fn(&mut Value) -> bool) -> Option<Bytes> {
    let mut value = serde_json::from_slice::<Value>(body).ok()?;
    if !rewrite(&mut value) {
        return None;
    }
    serde_json::to_vec(&value).ok().map(Bytes::from)
}

const INSTRUCTION_SEPARATOR: &str = "\n\n";

/// Maximum UTF-8 byte length kept inline in top-level `instructions` on Codex
/// (`PromptAssembly.ResponsesStorage.codexInlineInstructionLimit`).
pub const CODEX_INLINE_INSTRUCTION_LIMIT: usize = 128;

/// Constant top-level `instructions` sent when larger instructions are promoted
/// to a leading `developer` input item
/// (`PromptAssembly.ResponsesStorage.codexDeveloperBaseInstructions`).
pub const CODEX_DEVELOPER_BASE_INSTRUCTIONS: &str = "Follow the developer instructions.";

const CHATGPT_CODEX_UNSUPPORTED_PARAMS: [&str; 3] = ["max_output_tokens", "temperature", "top_p"];

fn developer_item(text: String) -> Value {
    serde_json::json!({
        "type": "message",
        "role": "developer",
        "content": [{"type": "input_text", "text": text}],
    })
}

fn system_texts(item: &Value) -> Vec<String> {
    match item.get("content") {
        Some(Value::String(text)) => vec![text.clone()],
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    }
}

/// A Responses body kept stateless unless it says otherwise; whether it
/// changed.
pub fn patch_store_false_value(value: &mut Value) -> bool {
    let Some(request) = value.as_object_mut() else {
        return false;
    };
    let unset = !request.contains_key("store");
    if unset {
        request.insert("store".to_string(), Value::Bool(false));
    }
    request_encrypted_reasoning_when_stateless(value) || unset
}

/// [`patch_store_false_value`] over an encoded body, for a transport that
/// holds only its bytes; `None` when the body is unchanged.
pub fn patch_store_false(body: &[u8]) -> Option<Bytes> {
    rewritten(body, patch_store_false_value)
}

pub const ENCRYPTED_REASONING_INCLUDE: &str = "reasoning.encrypted_content";

/// Only reasoning-model transports may add this include: OpenAI rejects it for
/// non-reasoning models, while stateless responses need it to replay reasoning.
pub fn request_encrypted_reasoning_when_stateless(value: &mut Value) -> bool {
    if value.get("store") != Some(&Value::Bool(false)) {
        return false;
    }
    let requested = Value::String(ENCRYPTED_REASONING_INCLUDE.to_string());
    match value.get_mut("include") {
        Some(Value::Array(include)) => {
            if include.contains(&requested) {
                return false;
            }
            include.push(requested);
        }
        _ => value["include"] = Value::Array(vec![requested]),
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn system_item(text: &str) -> Value {
        json!({
            "type": "message",
            "role": "system",
            "content": [{"type": "input_text", "text": text}],
        })
    }

    fn developer_test_item(text: &str) -> Value {
        json!({
            "type": "message",
            "role": "developer",
            "content": [{"type": "input_text", "text": text}],
        })
    }

    fn user_item(text: &str) -> Value {
        json!({
            "type": "message",
            "role": "user",
            "content": [{"type": "input_text", "text": text}],
        })
    }

    fn patched(body: Value) -> Value {
        let bytes = patch_instructions_body(&serde_json::to_vec(&body).unwrap()).unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[test]
    fn production_codex_patch_follows_the_lean_codex_request() {
        use gents_lean_vocab::families::contracts_prompt_assembly_codex_request::{
            replay, CodexItemWire, CodexRequestInput, CodexRequestOutput,
        };
        replay(|case: &CodexRequestInput| {
            let mut body = serde_json::Map::new();
            for param in &case.params {
                body.insert(param.clone(), json!(1));
            }
            if let Some(instructions) = &case.instructions {
                body.insert("instructions".into(), json!(instructions));
            }
            let input: Vec<Value> = case
                .input
                .iter()
                .map(|item| match (item.role.as_str(), item.text.as_deref()) {
                    ("system", Some(text)) => system_item(text),
                    ("developer", Some(text)) => developer_test_item(text),
                    _ => user_item("hi"),
                })
                .collect();
            body.insert("input".into(), Value::Array(input));
            body.insert(
                "tools".into(),
                json!([
                    {"type": "function", "name": "strict", "strict": true},
                    {"type": "function", "name": "unset"},
                ]),
            );
            let body = patched(Value::Object(body));
            assert_eq!(
                patch_instructions_body(&serde_json::to_vec(&body).unwrap()),
                None,
                "case {}: patched body must be idempotent",
                case.name
            );
            CodexRequestOutput {
                instructions: body["instructions"].as_str().unwrap().to_owned(),
                input: body["input"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|item| match item["role"].as_str() {
                        Some("system") => CodexItemWire {
                            role: "system".to_owned(),
                            text: Some(item["content"][0]["text"].as_str().unwrap().to_owned()),
                        },
                        Some("developer") => CodexItemWire {
                            role: "developer".to_owned(),
                            text: Some(item["content"][0]["text"].as_str().unwrap().to_owned()),
                        },
                        _ => CodexItemWire {
                            role: "other".to_owned(),
                            text: None,
                        },
                    })
                    .collect(),
                params: case
                    .params
                    .iter()
                    .filter(|param| body.get(param.as_str()).is_some())
                    .cloned()
                    .collect(),
                store: body.get("store").and_then(Value::as_bool),
                stream: body["stream"] == true,
                encrypted_include: body["include"]
                    .as_array()
                    .is_some_and(|include| include.contains(&json!(ENCRYPTED_REASONING_INCLUDE))),
                strict_tools: body["tools"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|tool| tool["strict"] != false),
            }
        });
    }

    #[test]
    fn every_system_item_reaches_instructions_in_order() {
        let body = patched(json!({
            "model": "gpt-5.2",
            "input": [system_item("First."), user_item("hi"), system_item("Second.")],
        }));
        assert_eq!(body["instructions"], "First.\n\nSecond.");
        assert_eq!(body["input"], json!([user_item("hi")]));
    }

    #[test]
    fn a_body_without_system_items_still_gets_the_transport_fields() {
        let body = patched(json!({
            "model": "gpt-5.2",
            "input": [user_item("hi")],
            "store": true,
            "stream": false,
            "max_output_tokens": 64,
            "temperature": 0.2,
            "top_p": 0.9,
            "tools": [{"type": "function", "name": "inspect", "strict": true}],
        }));
        assert_eq!(
            body,
            json!({
                "model": "gpt-5.2",
                "input": [user_item("hi")],
                "instructions": "",
                "store": false,
                "stream": true,
                "include": [ENCRYPTED_REASONING_INCLUDE],
                "tools": [{"type": "function", "name": "inspect", "strict": false}],
            })
        );
    }

    #[test]
    fn a_patched_body_is_left_alone() {
        let body = patched(json!({"input": [system_item("First."), user_item("hi")]}));
        assert_eq!(
            patch_instructions_body(&serde_json::to_vec(&body).unwrap()),
            None
        );
    }
}
