use super::{BackendProviderKind, OpenAiWireApi};
use rig::completion::{AssistantContent, CompletionRequest, Message};
use rig::message::ReasoningContent;
use serde_json::Value;

#[derive(Clone, Copy, Debug)]
pub(super) enum ChatReasoningField {
    Vllm,
    Compatible,
}

impl ChatReasoningField {
    pub(super) fn for_wire(provider: BackendProviderKind, wire: OpenAiWireApi) -> Option<Self> {
        match (provider, wire) {
            (BackendProviderKind::Vllm, OpenAiWireApi::ChatCompletions) => Some(Self::Vllm),
            (BackendProviderKind::OpenAiCompatible, OpenAiWireApi::ChatCompletions) => {
                Some(Self::Compatible)
            }
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Vllm => "reasoning",
            Self::Compatible => "reasoning_content",
        }
    }
}

#[derive(Clone, Debug)]
pub struct ChatReasoningReplay {
    field: ChatReasoningField,
    assistant_reasoning: Vec<Option<String>>,
}

#[derive(Debug, thiserror::Error)]
pub enum ChatReasoningReplayError {
    #[error("Chat Completions reasoning replay did not match the serialized assistant messages")]
    AssistantMessageMismatch,
}

impl ChatReasoningReplay {
    pub(super) fn from_request(
        request: &CompletionRequest,
        field: ChatReasoningField,
    ) -> Option<Self> {
        let assistant_reasoning: Vec<_> = request
            .chat_history
            .iter()
            .filter_map(|message| {
                let Message::Assistant { content, .. } = message else {
                    return None;
                };
                // Rig projects each assistant with text or tool calls to one wire message.
                content
                    .iter()
                    .any(|part| {
                        matches!(
                            part,
                            AssistantContent::Text(_) | AssistantContent::ToolCall(_)
                        )
                    })
                    .then(|| {
                        let text: String = content
                            .iter()
                            .filter_map(|part| match part {
                                AssistantContent::Reasoning(reasoning) => Some(reasoning),
                                _ => None,
                            })
                            .flat_map(|reasoning| reasoning.content.iter())
                            .filter_map(|part| match part {
                                ReasoningContent::Text {
                                    text,
                                    signature: None,
                                } => Some(text.as_str()),
                                _ => None,
                            })
                            .collect();
                        (!text.is_empty()).then_some(text)
                    })
            })
            .collect();
        assistant_reasoning
            .iter()
            .any(Option::is_some)
            .then_some(Self {
                field,
                assistant_reasoning,
            })
    }

    pub fn apply(&self, body: &mut Value) -> Result<(), ChatReasoningReplayError> {
        let messages = body
            .get_mut("messages")
            .and_then(Value::as_array_mut)
            .ok_or(ChatReasoningReplayError::AssistantMessageMismatch)?;
        let mut assistant = messages
            .iter_mut()
            .filter(|message| message["role"] == "assistant");
        for reasoning in &self.assistant_reasoning {
            let message = assistant
                .next()
                .ok_or(ChatReasoningReplayError::AssistantMessageMismatch)?;
            if let Some(text) = reasoning {
                message[self.field.name()] = Value::String(text.clone());
            }
        }
        if assistant.next().is_some() {
            return Err(ChatReasoningReplayError::AssistantMessageMismatch);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider_input::{messages_only_request, ProviderInputCounter};
    use gents_protocol::message::{AssistantContent, Message, Reasoning, ToolCall, ToolFunction};

    #[test]
    fn chat_reasoning_wire_field_follows_the_lean_model() {
        let request = messages_only_request(&[
            Message::user("Check the session."),
            Message::Assistant {
                id: None,
                request_id: None,
                content: vec![
                    AssistantContent::Reasoning(Reasoning::new("tool reasoning")),
                    AssistantContent::ToolCall(ToolCall::new(
                        "call".into(),
                        ToolFunction::new("sessions".into(), serde_json::json!({"argv": ["list"]})),
                    )),
                ],
            },
        ])
        .unwrap();
        gents_lean_vocab::families::prompt_assembly_plaintext_replay_field_name::replay(|input| {
            let provider = BackendProviderKind::parse_optional(Some(&input.provider)).unwrap();
            let api = OpenAiWireApi::parse_optional(Some(&input.api))
                .unwrap()
                .unwrap();
            let counter = ProviderInputCounter::new(provider, api, "test-model")
                .with_plaintext_reasoning_replay(true);
            let replay = counter.chat_reasoning_replay(&request)?;
            let mut body = serde_json::json!({
                "messages": [
                    {"role": "user", "content": "Check the session."},
                    {"role": "assistant", "tool_calls": [
                        {"id": "call", "type": "function", "function": {
                            "name": "sessions", "arguments": r#"{"argv":["list"]}"#
                        }}
                    ]},
                ],
            });
            replay.apply(&mut body).unwrap();
            let assistant = &body["messages"][1];
            ["reasoning", "reasoning_content"]
                .into_iter()
                .find(|field| assistant[*field] == "tool reasoning")
                .map(str::to_owned)
        });
    }
}
