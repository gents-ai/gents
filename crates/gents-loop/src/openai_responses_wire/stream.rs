use serde_json::{json, Value};

use super::output::{function_call, reasoning_content};
use crate::provider::error::CompletionError;
use crate::provider::sse::{EventDecoder, Items};
use crate::provider::streaming::{internal_call_id, RawStreamingChoice, ToolCallDeltaContent};
use crate::provider::usage::stream_end;
use crate::provider::wire;
use crate::provider_stream::ProviderStreamProtocol;

/// A function call of the response, by its item id.
struct Call {
    /// The internal call id its deltas were yielded under.
    internal: String,
    item: Value,
    arguments: String,
    /// Its argument text is whole.
    done: bool,
    /// `item` is the output item the server finished it with.
    item_done: bool,
}

/// A streamed Responses response. Each finished tool call is yielded once,
/// when the response ends, after everything the model said, in the order of
/// the response's output.
#[derive(Default)]
pub struct ResponsesStream {
    calls: Vec<Call>,
    usage: Option<Value>,
    output_limit: bool,
}

impl ResponsesStream {
    fn call(&mut self, id: &str) -> &mut Call {
        let at = match self.calls.iter().position(|call| call.item["id"] == id) {
            Some(at) => at,
            None => {
                self.calls.push(Call {
                    internal: internal_call_id(),
                    item: json!({"type": "function_call", "id": id}),
                    arguments: String::new(),
                    done: false,
                    item_done: false,
                });
                self.calls.len() - 1
            }
        };
        &mut self.calls[at]
    }

    fn item_added(&mut self, item: &Value) -> Items {
        let (Some("function_call"), Some(id), Some(name)) = (
            item["type"].as_str(),
            item["id"].as_str(),
            item["name"].as_str(),
        ) else {
            return Vec::new();
        };
        let call = self.call(id);
        if !call.done {
            call.item = item.clone();
        }
        vec![RawStreamingChoice::ToolCallDelta {
            id: id.to_owned(),
            internal_call_id: call.internal.clone(),
            content: ToolCallDeltaContent::Name(name.to_owned()),
        }]
    }

    fn item_done(&mut self, item: &Value) -> Items {
        let id = item["id"].as_str();
        match item["type"].as_str() {
            Some("function_call") => {
                if let Some(id) = id {
                    let call = self.call(id);
                    call.item = item.clone();
                    call.done = true;
                    call.item_done = true;
                }
                Vec::new()
            }
            Some("reasoning") => reasoning_content(item)
                .into_iter()
                .map(|content| RawStreamingChoice::Reasoning {
                    id: id.map(str::to_owned),
                    content,
                })
                .collect(),
            Some("message") => id
                .map(|id| RawStreamingChoice::MessageId(id.to_owned()))
                .into_iter()
                .collect(),
            _ => Vec::new(),
        }
    }

    /// `response.function_call_arguments.done`: the call's whole argument
    /// text, on servers that send no `response.output_item.done` for it.
    fn arguments_done(&mut self, event: &Value) {
        let Some(id) = event["item_id"].as_str() else {
            return;
        };
        let call = self.call(id);
        if call.done {
            return;
        }
        call.item["arguments"] = event["arguments"].clone();
        if let Some(name) = event.get("name").filter(|name| name.is_string()) {
            call.item["name"] = name.clone();
        }
        call.done = true;
    }

    /// The terminal response: its usage, and its output as the calls it
    /// made. A call the events never finished is finished by its output item,
    /// one finished only by its argument text takes what it lacks from that
    /// item, and the calls take the output's order.
    fn ended(&mut self, response: &Value) {
        if let Some(usage) = response.get("usage").filter(|usage| usage.is_object()) {
            self.usage = Some(usage.clone());
        }
        let output: Vec<&Value> = response["output"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|item| item["type"] == "function_call")
            .collect();
        for item in &output {
            let Some(id) = item["id"].as_str() else {
                continue;
            };
            let call = self.call(id);
            if call.item_done {
                continue;
            }
            if call.done {
                fill_missing(&mut call.item, item);
            } else {
                call.item = (*item).clone();
            }
            call.done = true;
            call.item_done = true;
        }
        self.calls.sort_by_key(|call| {
            output
                .iter()
                .position(|item| item["id"] == call.item["id"])
                .unwrap_or(usize::MAX)
        });
    }
}

fn fill_missing(held: &mut Value, terminal: &Value) {
    let (Some(held), Some(terminal)) = (held.as_object_mut(), terminal.as_object()) else {
        return;
    };
    for (name, value) in terminal {
        let present = held
            .get(name)
            .is_some_and(|held| !held.is_null() && held.as_str() != Some(""));
        if !present {
            held.insert(name.clone(), value.clone());
        }
    }
}

/// The error an `error` event states: its `error` member, or the event's own
/// fields without the `type` that only names the event.
fn error_frame(event: &Value) -> Option<Value> {
    if let Some(stated) = event.get("error").filter(|error| !error.is_null()) {
        return Some(stated.clone());
    }
    let mut own = event.as_object()?.clone();
    own.remove("type");
    ["message", "code"]
        .iter()
        .any(|name| own.contains_key(*name))
        .then_some(Value::Object(own))
}

fn failure(error: Option<&Value>) -> CompletionError {
    error.and_then(wire::provider_error).unwrap_or_else(|| {
        CompletionError::ProviderError(
            "OpenAI response stream returned a failed response".to_owned(),
        )
    })
}

impl EventDecoder for ResponsesStream {
    const PROTOCOL: ProviderStreamProtocol = ProviderStreamProtocol::Responses;

    fn event(&mut self, event: &Value) -> Result<Items, CompletionError> {
        let delta = || event["delta"].as_str().unwrap_or_default().to_owned();
        let item_id = || event["item_id"].as_str().map(str::to_owned);
        Ok(match event["type"].as_str().unwrap_or_default() {
            "response.output_item.added" => self.item_added(&event["item"]),
            "response.output_item.done" => self.item_done(&event["item"]),
            "response.output_text.delta" | "response.refusal.delta" => {
                vec![RawStreamingChoice::Message(delta())]
            }
            "response.reasoning_text.delta" => vec![RawStreamingChoice::ReasoningDelta {
                id: item_id(),
                reasoning: delta(),
            }],
            "response.reasoning_summary_text.delta" => vec![RawStreamingChoice::ReasoningDelta {
                id: None,
                reasoning: delta(),
            }],
            "response.function_call_arguments.delta" => match item_id() {
                Some(id) => {
                    let delta = delta();
                    let call = self.call(&id);
                    if !call.done {
                        call.arguments.push_str(&delta);
                    }
                    vec![RawStreamingChoice::ToolCallDelta {
                        internal_call_id: call.internal.clone(),
                        id,
                        content: ToolCallDeltaContent::Delta(delta),
                    }]
                }
                None => Vec::new(),
            },
            "response.function_call_arguments.done" => {
                self.arguments_done(event);
                Vec::new()
            }
            "response.completed" => {
                self.ended(&event["response"]);
                Vec::new()
            }
            "response.incomplete" => {
                let response = &event["response"];
                let reason = response["incomplete_details"]["reason"]
                    .as_str()
                    .unwrap_or("unknown reason");
                if reason != "max_output_tokens" {
                    return Err(CompletionError::ProviderError(format!(
                        "OpenAI response stream was incomplete: {reason}"
                    )));
                }
                self.output_limit = true;
                self.ended(response);
                Vec::new()
            }
            "response.failed" => return Err(failure(event["response"].get("error"))),
            "error" => return Err(failure(error_frame(event).as_ref())),
            _ => Vec::new(),
        })
    }

    fn finish(self) -> Result<Items, CompletionError> {
        let mut items = self
            .calls
            .into_iter()
            .filter(|call| {
                call.done
                    || (self.output_limit
                        && !call.arguments.trim().is_empty()
                        && serde_json::from_str::<Value>(&call.arguments).is_err())
            })
            .map(|mut call| {
                if !call.done {
                    call.item["arguments"] = Value::String(call.arguments.clone());
                }
                function_call(&call.item, call.internal).map(RawStreamingChoice::ToolCall)
            })
            .collect::<Result<Items, _>>()?;
        items.push(RawStreamingChoice::FinalResponse(stream_end(
            self.usage.as_ref(),
        )));
        Ok(items)
    }
}
