use std::borrow::Cow;

use gents_protocol::message::{AssistantContent, Message, Text};
use gents_protocol::usage::TokenUsage;
use serde::{Deserialize, Serialize};

use crate::tool::ToolDefinition;
use crate::ToolChoice;

/// One provider call as the loop assembles it. Each wire codec projects it to
/// its provider's request body.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CompletionRequest {
    pub chat_history: Vec<Message>,
    pub tools: Vec<ToolDefinition>,
    pub temperature: Option<f64>,
    pub max_tokens: Option<u64>,
    pub tool_choice: Option<ToolChoice>,
    pub additional_params: Option<serde_json::Value>,
    pub output_schema: Option<serde_json::Value>,
}

impl CompletionRequest {
    /// A request carrying only `messages`.
    pub fn from_messages(messages: Vec<Message>) -> Self {
        Self {
            chat_history: messages,
            ..Self::default()
        }
    }

    /// A request carrying one user text.
    pub fn prompt(text: impl Into<String>) -> Self {
        Self::from_messages(vec![Message::user(text)])
    }

    /// The messages every wire sends, in order, a message without content
    /// as one empty text.
    pub fn wire_messages(&self) -> impl Iterator<Item = Cow<'_, Message>> {
        self.chat_history.iter().map(with_content)
    }
}

fn with_content(message: &Message) -> Cow<'_, Message> {
    match message {
        Message::User { content } if content.is_empty() => Cow::Owned(Message::user("")),
        Message::Assistant {
            id,
            request_id,
            content,
        } if content.is_empty() => Cow::Owned(Message::Assistant {
            id: id.clone(),
            request_id: request_id.clone(),
            content: vec![AssistantContent::Text(Text {
                text: String::new(),
            })],
        }),
        message => Cow::Borrowed(message),
    }
}

/// Token counts a call is charged by.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
    pub cached_input_tokens: u64,
    pub cache_creation_input_tokens: u64,
    pub reasoning_tokens: u64,
}

/// Whether a response reported its cached input tokens.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CachedInputTokensObservation {
    /// The wire has no place for the count.
    #[default]
    NotAvailable,
    Unreported,
    Reported(u64),
}

/// What a response ends with: the usage it charges and what the provider
/// reported about itself.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamEnd {
    pub usage: Option<Usage>,
    /// Only counters the provider sent; a field it left out stays `None`.
    #[serde(default)]
    pub token_usage: TokenUsage,
    /// The provider's response request id (for Claude, the `request-id` header).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// The provider explicitly stopped at its output limit, independently of usage.
    #[serde(skip)]
    pub token_limit_reached: bool,
    #[serde(skip)]
    pub cached_input_tokens: CachedInputTokensObservation,
}
