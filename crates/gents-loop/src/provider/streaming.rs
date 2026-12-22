use std::pin::Pin;
use std::task::{Context, Poll};

use futures::stream::BoxStream;
use futures::Stream;
use gents_protocol::message::{Reasoning, ReasoningContent, Text, ToolCall, ToolFunction};
use rand::distr::{Alphanumeric, SampleString};

use super::completion::StreamEnd;
use super::error::CompletionError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolCallDeltaContent {
    Name(String),
    Delta(String),
}

/// One item of a provider's response stream, as its wire codec parses it.
#[derive(Debug, Clone)]
pub enum RawStreamingChoice<R> {
    Message(String),
    ToolCall(RawStreamingToolCall),
    ToolCallDelta {
        id: String,
        internal_call_id: String,
        content: ToolCallDeltaContent,
    },
    Reasoning {
        id: Option<String>,
        content: ReasoningContent,
    },
    ReasoningDelta {
        id: Option<String>,
        reasoning: String,
    },
    FinalResponse(R),
    MessageId(String),
}

impl<R> RawStreamingChoice<R> {
    pub fn is_visible_output(&self) -> bool {
        match self {
            Self::Message(text) => !text.trim().is_empty(),
            Self::ToolCall(_) => true,
            Self::FinalResponse(_)
            | Self::MessageId(_)
            | Self::ToolCallDelta { .. }
            | Self::Reasoning { .. }
            | Self::ReasoningDelta { .. } => false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RawStreamingToolCall {
    pub id: String,
    /// Names this call within the stream; the provider never sees it.
    pub internal_call_id: String,
    pub call_id: Option<String>,
    pub name: String,
    pub arguments: serde_json::Value,
    /// The provider's argument text, when the codec streamed it.
    pub raw_arguments: Option<String>,
    pub signature: Option<String>,
    pub additional_params: Option<serde_json::Value>,
}

impl RawStreamingToolCall {
    pub fn new(id: String, name: String, arguments: serde_json::Value) -> Self {
        Self {
            id,
            internal_call_id: internal_call_id(),
            call_id: None,
            name,
            arguments,
            raw_arguments: None,
            signature: None,
            additional_params: None,
        }
    }

    pub fn empty() -> Self {
        Self::new(String::new(), String::new(), serde_json::Value::Null)
    }

    pub fn with_internal_call_id(mut self, internal_call_id: String) -> Self {
        self.internal_call_id = internal_call_id;
        self
    }

    pub fn with_call_id(mut self, call_id: String) -> Self {
        self.call_id = Some(call_id);
        self
    }

    pub fn with_raw_arguments(mut self, raw_arguments: Option<String>) -> Self {
        self.raw_arguments = raw_arguments;
        self
    }

    /// The call as the provider made it: arguments unread, and the streamed
    /// text beside them. [`ingested_tool_call`] makes it assistant content.
    pub fn into_tool_call(self) -> ToolCall {
        ToolCall {
            id: self.id,
            call_id: self.call_id,
            function: ToolFunction {
                name: self.name,
                arguments: self.arguments,
            },
            signature: self.signature,
            additional_params: self.additional_params,
            raw_arguments: self.raw_arguments,
        }
    }
}

/// A provider's tool call as assistant content: its arguments an object, and
/// the provider's argument text kept only where it adds to them.
pub fn ingested_tool_call(call: &ToolCall) -> ToolCall {
    let arguments = crate::tool::normalize_tool_call_arguments(
        "ingest",
        &call.function.name,
        &call.function.arguments,
    );
    let raw_arguments = call
        .raw_arguments
        .as_deref()
        .and_then(|text| ToolCall::raw_arguments_for(&arguments, text));
    ToolCall {
        function: ToolFunction {
            name: call.function.name.clone(),
            arguments,
        },
        raw_arguments,
        ..call.clone()
    }
}

/// A fresh [`RawStreamingToolCall::internal_call_id`].
pub fn internal_call_id() -> String {
    Alphanumeric.sample_string(&mut rand::rng(), 21)
}

/// One item of a response as the loop reads it.
#[derive(Debug, Clone)]
pub enum StreamedAssistantContent<R> {
    Text(Text),
    ToolCall {
        tool_call: ToolCall,
        internal_call_id: String,
    },
    ToolCallDelta {
        id: String,
        internal_call_id: String,
        content: ToolCallDeltaContent,
    },
    Reasoning(Reasoning),
    ReasoningDelta {
        id: Option<String>,
        reasoning: String,
    },
    Final(R),
}

/// What a [`ProviderModel`](super::ProviderModel) yields.
pub type ModelStream = BoxStream<'static, Result<RawStreamingChoice<StreamEnd>, CompletionError>>;

/// A provider's response stream as the loop reads it: message ids are kept
/// rather than yielded, and only the first final response is yielded.
pub struct CompletionStream {
    inner: ModelStream,
    final_yielded: bool,
    pub message_id: Option<String>,
}

impl CompletionStream {
    pub fn new(inner: ModelStream) -> Self {
        Self {
            inner,
            final_yielded: false,
            message_id: None,
        }
    }
}

impl Stream for CompletionStream {
    type Item = Result<StreamedAssistantContent<StreamEnd>, CompletionError>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let stream = self.get_mut();
        loop {
            let choice = match stream.inner.as_mut().poll_next(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(None) => return Poll::Ready(None),
                Poll::Ready(Some(Err(error))) => return Poll::Ready(Some(Err(error))),
                Poll::Ready(Some(Ok(choice))) => choice,
            };
            let item = match choice {
                RawStreamingChoice::Message(text) => StreamedAssistantContent::Text(Text { text }),
                RawStreamingChoice::ToolCall(call) => StreamedAssistantContent::ToolCall {
                    internal_call_id: call.internal_call_id.clone(),
                    tool_call: call.into_tool_call(),
                },
                RawStreamingChoice::ToolCallDelta {
                    id,
                    internal_call_id,
                    content,
                } => StreamedAssistantContent::ToolCallDelta {
                    id,
                    internal_call_id,
                    content,
                },
                RawStreamingChoice::Reasoning { id, content } => {
                    StreamedAssistantContent::Reasoning(Reasoning {
                        id,
                        content: vec![content],
                    })
                }
                RawStreamingChoice::ReasoningDelta { id, reasoning } => {
                    StreamedAssistantContent::ReasoningDelta { id, reasoning }
                }
                RawStreamingChoice::FinalResponse(_) if stream.final_yielded => continue,
                RawStreamingChoice::FinalResponse(response) => {
                    stream.final_yielded = true;
                    StreamedAssistantContent::Final(response)
                }
                RawStreamingChoice::MessageId(id) => {
                    stream.message_id = Some(id);
                    continue;
                }
            };
            return Poll::Ready(Some(Ok(item)));
        }
    }
}
