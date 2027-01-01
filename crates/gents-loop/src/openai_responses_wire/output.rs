use gents_protocol::message::ReasoningContent;
use serde_json::{Map, Value};

use crate::provider::error::CompletionError;
use crate::provider::streaming::RawStreamingToolCall;

/// A reasoning item's summaries, then its encrypted content.
pub(super) fn reasoning_content(item: &Value) -> Vec<ReasoningContent> {
    let summaries = item["summary"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|summary| summary["text"].as_str())
        .map(|text| ReasoningContent::Summary(text.to_owned()));
    let encrypted = item["encrypted_content"]
        .as_str()
        .map(|data| ReasoningContent::Encrypted(data.to_owned()));
    summaries.chain(encrypted).collect()
}

/// A finished `function_call` output item as a tool call under
/// `internal_call_id`. Argument text that is not JSON, as when the output
/// stopped inside it, is kept as text for the loop's repair. A call without
/// its item id or name cannot be answered, so it fails the response.
pub(super) fn function_call(
    item: &Value,
    internal_call_id: String,
) -> Result<RawStreamingToolCall, CompletionError> {
    let text = |name: &str| item[name].as_str().filter(|text| !text.is_empty());
    let required = |name: &str| {
        text(name).map(str::to_owned).ok_or_else(|| {
            CompletionError::ResponseError(format!(
                "OpenAI Responses function call finished without its `{name}`"
            ))
        })
    };
    let (arguments, raw) = match &item["arguments"] {
        Value::String(raw)
            if raw
                .trim_matches(|c| matches!(c, ' ' | '\t' | '\r' | '\n'))
                .is_empty() =>
        {
            (Value::Object(Map::new()), None)
        }
        Value::String(raw) => (
            match serde_json::from_str::<Value>(raw) {
                Ok(Value::Object(map)) => Value::Object(map),
                _ => Value::String(raw.clone()),
            },
            Some(raw.clone()),
        ),
        other => (other.clone(), None),
    };
    let mut call = RawStreamingToolCall::new(required("id")?, required("name")?, arguments)
        .with_raw_arguments(raw)
        .with_internal_call_id(internal_call_id);
    call.call_id = text("call_id").map(str::to_owned);
    Ok(call)
}
