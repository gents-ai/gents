use serde_json::{json, Map, Value};

use crate::provider::wire::{self, WireError};
use crate::provider_patches::ENCRYPTED_REASONING_INCLUDE;

/// The request parameters the Responses API reads, in the order they are
/// sent. Any other additional parameter belongs to another wire and stays off
/// this one.
const SENT: [&str; 13] = [
    "background",
    "text",
    "include",
    "top_p",
    "truncation",
    "user",
    "prompt_cache_key",
    "metadata",
    "parallel_tool_calls",
    "previous_response_id",
    "reasoning",
    "service_tier",
    "store",
];

/// A request's additional parameters, split into what the body places itself
/// and what it passes on.
#[derive(Default)]
pub(super) struct Extra {
    /// Hosted and other provider tools, sent after the request's own.
    pub(super) tools: Vec<Value>,
    pub(super) params: Map<String, Value>,
}

impl Extra {
    pub(super) fn read(additional: Option<&Value>) -> Result<Self, WireError> {
        let mut params = match additional {
            Some(Value::Object(params)) => params.clone(),
            _ => return Ok(Self::default()),
        };
        if matches!(params.get("reasoning"), Some(reasoning) if !reasoning.is_null() && !reasoning.is_object())
        {
            return Err(WireError::ResponsesReasoning);
        }
        params.remove("stream");
        let tools = match params.remove("tools") {
            None => Vec::new(),
            Some(Value::Array(tools)) if tools.iter().all(Value::is_object) => {
                tools.into_iter().map(hosted_tool).collect()
            }
            Some(_) => return Err(WireError::ResponsesTools),
        };
        Ok(Self { tools, params })
    }
}

fn hosted_tool(mut tool: Value) -> Value {
    if tool["type"] == "function" && tool["strict"] == true {
        if let Some(parameters) = tool.get_mut("parameters") {
            wire::sanitize_schema(parameters);
        }
    }
    tool
}

/// `params` written to `body`. Asking for reasoning asks for its encrypted
/// content too, so the reasoning can be replayed without server state; a
/// structured output is sent as `text` unless the parameters already set one.
pub(super) fn write(
    body: &mut Map<String, Value>,
    mut params: Map<String, Value>,
    output_schema: Option<&Value>,
) {
    params.retain(|_, value| !value.is_null());
    if params
        .get("metadata")
        .and_then(Value::as_object)
        .is_some_and(Map::is_empty)
    {
        params.remove("metadata");
    }
    if let Some(Value::Object(reasoning)) = params.get_mut("reasoning") {
        *reasoning = ["effort", "summary"]
            .into_iter()
            .filter_map(|name| {
                let value = reasoning.remove(name).filter(|value| !value.is_null())?;
                Some((name.to_owned(), value))
            })
            .collect();
        let include = params.entry("include").or_insert_with(|| json!([]));
        if let Some(include) = include.as_array_mut() {
            if !include
                .iter()
                .any(|item| item == ENCRYPTED_REASONING_INCLUDE)
            {
                include.push(json!(ENCRYPTED_REASONING_INCLUDE));
            }
        }
    }
    if let Some(schema) = output_schema.filter(|_| !params.contains_key("text")) {
        let mut format = Map::new();
        format.insert("type".into(), json!("json_schema"));
        format.extend(wire::strict_json_schema(schema));
        params.insert("text".into(), json!({"format": format}));
    }
    for name in SENT {
        if let Some(value) = params.remove(name) {
            body.insert(name.into(), value);
        }
    }
}
