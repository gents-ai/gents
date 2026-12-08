use serde_json::Value;

use crate::openrouter_wire::StreamedDetails;
use crate::provider::error::CompletionError;
use crate::provider::sse::{EventDecoder, Items};
use crate::provider::streaming::RawStreamingChoice;
use crate::provider::usage::stream_end;
use crate::provider::wire::{self, ToolCallDeltas};
use crate::provider_stream::ProviderStreamProtocol;

/// A streamed Chat Completions response. Its tool calls are yielded once it
/// ends, after everything the model said.
#[derive(Default)]
pub struct ChatStream {
    tool_calls: ToolCallDeltas,
    usage: Option<Value>,
    details: Option<StreamedDetails>,
}

impl ChatStream {
    /// OpenRouter's stream, whose reasoning details carry the signatures a
    /// replay returns.
    pub fn openrouter() -> Self {
        Self {
            details: Some(StreamedDetails::default()),
            ..Self::default()
        }
    }

    fn choice(&mut self, choice: &Value, items: &mut Items) -> Result<(), CompletionError> {
        let delta = &choice["delta"];
        let text = |name: &str| {
            delta
                .get(name)
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
        };
        for call in delta["tool_calls"].as_array().into_iter().flatten() {
            self.tool_calls.push(call, items)?;
        }
        let detailed = self
            .details
            .as_mut()
            .is_some_and(|details| details.push(delta));
        let reasoning = text("reasoning_content").or_else(|| text("reasoning"));
        if let Some(reasoning) = reasoning.filter(|_| !detailed) {
            items.push(RawStreamingChoice::ReasoningDelta {
                id: None,
                reasoning: reasoning.to_owned(),
            });
        }
        for visible in [text("content"), text("refusal")].into_iter().flatten() {
            items.push(RawStreamingChoice::Message(visible.to_owned()));
        }
        Ok(())
    }
}

impl EventDecoder for ChatStream {
    const PROTOCOL: ProviderStreamProtocol = ProviderStreamProtocol::ChatCompletions;

    fn event(&mut self, chunk: &Value) -> Result<Items, CompletionError> {
        if let Some(error) = chunk.get("error").and_then(wire::provider_error) {
            return Err(error);
        }
        if let Some(usage) = chunk.get("usage").filter(|usage| usage.is_object()) {
            self.usage = Some(usage.clone());
        }
        let mut items = Vec::new();
        if let Some(choice) = chunk.get("choices").and_then(|choices| choices.get(0)) {
            self.choice(choice, &mut items)?;
        }
        Ok(items)
    }

    fn finish(mut self) -> Result<Items, CompletionError> {
        let mut items = match self.details.take() {
            Some(details) => details.finish(&mut self.tool_calls),
            None => Vec::new(),
        };
        items.extend(self.tool_calls.drain());
        items.push(RawStreamingChoice::FinalResponse(stream_end(
            self.usage.as_ref(),
        )));
        Ok(items)
    }
}
