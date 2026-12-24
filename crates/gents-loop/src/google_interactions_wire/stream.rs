use gents_protocol::message::ReasoningContent;
use gents_protocol::usage::TokenUsage;
use rapidhash::RapidHashMap;
use serde_json::{json, Value};

use crate::provider::completion::{CachedInputTokensObservation, StreamEnd};
use crate::provider::error::CompletionError;
use crate::provider::sse::{EventDecoder, Items};
use crate::provider::streaming::{
    internal_call_id, RawStreamingChoice, RawStreamingToolCall, ToolCallDeltaContent,
};
use crate::provider::usage::charged_usage;
use crate::provider_stream::ProviderStreamProtocol;

enum OpenStep {
    Thought {
        summary: String,
        signature: Option<String>,
    },
    ModelOutput,
    FunctionCall {
        id: String,
        internal_call_id: String,
        name: String,
        arguments: String,
        initial_arguments: Option<Value>,
    },
}

/// Decodes Google Interactions SSE step events (`step.start`, `step.delta`,
/// `step.stop`, `interaction.completed`, `error`) into Gents stream choices.
#[derive(Default)]
pub struct GoogleInteractionsStream {
    steps: RapidHashMap<u64, OpenStep>,
    completed_status: Option<String>,
    usage: Option<Value>,
    interaction_id: Option<String>,
}

impl GoogleInteractionsStream {
    fn handle_start(&mut self, index: u64, step: &Value) -> Items {
        match step.get("type").and_then(Value::as_str) {
            Some("thought") => {
                let signature = step
                    .get("signature")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                self.steps.insert(
                    index,
                    OpenStep::Thought {
                        summary: String::new(),
                        signature,
                    },
                );
                Vec::new()
            }
            Some("model_output") => {
                self.steps.insert(index, OpenStep::ModelOutput);
                Vec::new()
            }
            Some("function_call") => {
                let id = step
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let name = step
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let initial_arguments = step
                    .get("arguments")
                    .filter(|args| args.as_object().is_some_and(|map| !map.is_empty()))
                    .cloned();
                let internal = internal_call_id();
                self.steps.insert(
                    index,
                    OpenStep::FunctionCall {
                        id: id.clone(),
                        internal_call_id: internal.clone(),
                        name: name.clone(),
                        arguments: String::new(),
                        initial_arguments,
                    },
                );
                if name.is_empty() {
                    Vec::new()
                } else {
                    vec![RawStreamingChoice::ToolCallDelta {
                        id,
                        internal_call_id: internal,
                        content: ToolCallDeltaContent::Name(name),
                    }]
                }
            }
            _ => Vec::new(),
        }
    }

    fn handle_delta(&mut self, index: u64, delta: &Value) -> Items {
        let Some(step) = self.steps.get_mut(&index) else {
            return Vec::new();
        };
        match (step, delta.get("type").and_then(Value::as_str)) {
            (OpenStep::ModelOutput, Some("text")) => delta
                .get("text")
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
                .map(|text| RawStreamingChoice::Message(text.to_owned()))
                .into_iter()
                .collect(),
            (OpenStep::Thought { summary, .. }, Some("thought_summary")) => {
                let text = delta
                    .get("content")
                    .filter(|content| content.get("type").and_then(Value::as_str) == Some("text"))
                    .and_then(|content| content.get("text"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if text.is_empty() {
                    return Vec::new();
                }
                summary.push_str(text);
                vec![RawStreamingChoice::ReasoningDelta {
                    id: None,
                    reasoning: text.to_owned(),
                }]
            }
            (OpenStep::Thought { signature, .. }, Some("thought_signature")) => {
                if let Some(chunk) = delta.get("signature").and_then(Value::as_str) {
                    signature.get_or_insert_with(String::new).push_str(chunk);
                }
                Vec::new()
            }
            (
                OpenStep::FunctionCall {
                    id,
                    internal_call_id,
                    arguments,
                    ..
                },
                Some("arguments_delta"),
            ) => {
                let Some(chunk) = delta
                    .get("arguments")
                    .and_then(Value::as_str)
                    .filter(|chunk| !chunk.is_empty())
                else {
                    return Vec::new();
                };
                arguments.push_str(chunk);
                vec![RawStreamingChoice::ToolCallDelta {
                    id: id.clone(),
                    internal_call_id: internal_call_id.clone(),
                    content: ToolCallDeltaContent::Delta(chunk.to_owned()),
                }]
            }
            _ => Vec::new(),
        }
    }

    fn handle_stop(&mut self, index: u64) -> Items {
        let Some(step) = self.steps.remove(&index) else {
            return Vec::new();
        };
        match step {
            OpenStep::ModelOutput => Vec::new(),
            OpenStep::Thought { summary, signature } => {
                if summary.is_empty() && signature.is_none() {
                    return Vec::new();
                }
                vec![RawStreamingChoice::Reasoning {
                    id: None,
                    content: ReasoningContent::Text {
                        text: summary,
                        signature,
                    },
                }]
            }
            OpenStep::FunctionCall {
                id,
                internal_call_id,
                name,
                arguments,
                initial_arguments,
            } => {
                let (parsed, raw_arguments) = if arguments.trim().is_empty() {
                    (initial_arguments.unwrap_or_else(|| json!({})), None)
                } else {
                    match serde_json::from_str::<Value>(&arguments) {
                        Ok(value) => (value, Some(arguments)),
                        Err(_) => (Value::String(arguments.clone()), Some(arguments)),
                    }
                };
                let call = RawStreamingToolCall::new(id.clone(), name, parsed)
                    .with_internal_call_id(internal_call_id)
                    .with_call_id(id)
                    .with_raw_arguments(raw_arguments);
                vec![RawStreamingChoice::ToolCall(call)]
            }
        }
    }

    fn handle_completed(&mut self, interaction: &Value) -> Result<Items, CompletionError> {
        let mut items = Vec::new();
        if let Some(id) = interaction
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
        {
            self.interaction_id = Some(id.to_owned());
            items.push(RawStreamingChoice::MessageId(id.to_owned()));
        }
        if let Some(usage) = interaction.get("usage").filter(|u| u.is_object()) {
            self.usage = Some(usage.clone());
        }
        let status = interaction
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        self.completed_status = Some(status.to_owned());
        if !matches!(status, "completed" | "requires_action" | "incomplete") {
            return Err(CompletionError::ProviderError(format!(
                "Google interaction ended with status {status}"
            )));
        }
        Ok(items)
    }
}

fn interactions_stream_end(usage: Option<&Value>, interaction_id: Option<String>) -> StreamEnd {
    let Some(usage) = usage else {
        return StreamEnd {
            request_id: interaction_id,
            ..StreamEnd::default()
        };
    };
    let num = |name: &str| usage.get(name).and_then(Value::as_u64);
    let total_input = num("total_input_tokens");
    let cached = num("total_cached_tokens");
    let total_output = num("total_output_tokens");
    let thought = num("total_thought_tokens");
    let total_tokens = num("total_tokens");

    // Google Interactions reports `total_input_tokens` inclusive of cached
    // tokens and `total_output_tokens` separate from `total_thought_tokens`.
    let output = match (total_output, thought) {
        (Some(out), Some(reasoning)) => Some(out.saturating_add(reasoning)),
        (Some(out), None) => Some(out),
        (None, Some(reasoning)) => Some(reasoning),
        (None, None) => None,
    };
    let observed = TokenUsage {
        input_tokens: total_input,
        output_tokens: output,
        cached_input_tokens: cached,
        cache_creation_input_tokens: None,
        reasoning_output_tokens: thought,
        provider_total_tokens: total_tokens,
        final_response: false,
    };
    let token_usage = TokenUsage {
        final_response: observed != TokenUsage::default(),
        ..observed
    };
    let cached_input_tokens = match cached {
        Some(tokens) => CachedInputTokensObservation::Reported(tokens),
        None if total_input.is_some() => CachedInputTokensObservation::Unreported,
        None => CachedInputTokensObservation::NotAvailable,
    };
    StreamEnd {
        usage: charged_usage(token_usage),
        token_usage,
        request_id: interaction_id,
        cached_input_tokens,
        token_limit_reached: false,
    }
}

impl EventDecoder for GoogleInteractionsStream {
    const PROTOCOL: ProviderStreamProtocol = ProviderStreamProtocol::GoogleInteractions;

    fn event(&mut self, value: &Value) -> Result<Items, CompletionError> {
        let event_type = value
            .get("event_type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        match event_type {
            "step.start" => {
                let Some(index) = value.get("index").and_then(Value::as_u64) else {
                    return Ok(Vec::new());
                };
                Ok(self.handle_start(index, &value["step"]))
            }
            "step.delta" => {
                let Some(index) = value.get("index").and_then(Value::as_u64) else {
                    return Ok(Vec::new());
                };
                Ok(self.handle_delta(index, &value["delta"]))
            }
            "step.stop" => {
                let Some(index) = value.get("index").and_then(Value::as_u64) else {
                    return Ok(Vec::new());
                };
                Ok(self.handle_stop(index))
            }
            "interaction.completed" => self.handle_completed(&value["interaction"]),
            "error" => {
                let message = value
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .unwrap_or("Google stream error");
                Err(CompletionError::ProviderError(message.to_owned()))
            }
            _ => Ok(Vec::new()),
        }
    }

    fn finish(mut self) -> Result<Items, CompletionError> {
        if self.completed_status.is_none() {
            return Err(CompletionError::ProviderError(
                "Google stream ended before interaction.completed".to_owned(),
            ));
        }
        Ok(vec![RawStreamingChoice::FinalResponse(
            interactions_stream_end(self.usage.as_ref(), self.interaction_id.take()),
        )])
    }
}
