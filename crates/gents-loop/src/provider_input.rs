use std::borrow::Cow;

use gents_protocol::request_input::RequestInputError;
use serde_json::Value;

use crate::backend_provider::BackendProviderKind;
use crate::claude_messages_body::AssistantCodecError;
use crate::openai_chat_wire::{ChatDestination, ChatReasoningField};
use crate::openai_responses_wire::ResponsesDialect;
use crate::openai_wire::OpenAiWireApi;
use crate::provider::completion::CompletionRequest;
use crate::provider::wire::WireError;

pub mod message_time;

#[derive(Debug, thiserror::Error)]
pub enum ProviderInputError {
    #[error("provider request must be an object")]
    NotAnObject,
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    RequestInput(#[from] RequestInputError),
    #[error(transparent)]
    Attachment(#[from] gents_protocol::request_input::AttachmentError),
    #[error("Invalid attachment representation in the transcript")]
    AttachmentRepresentation,
    #[error("Text attachment is not base64 encoded")]
    TextAttachmentNotBase64,
    #[error("Text attachment has no name")]
    TextAttachmentUnnamed,
    #[error(transparent)]
    TextAttachmentDecode(#[from] base64::DecodeError),
    #[error(transparent)]
    TextAttachmentUtf8(#[from] std::string::FromUtf8Error),
    #[error(transparent)]
    Codec(#[from] AssistantCodecError),
    #[error(transparent)]
    MessagesBody(#[from] crate::claude_messages_body::MessagesBodyError),
    #[error(transparent)]
    Wire(#[from] WireError),
    #[error("provider input component estimate overflow")]
    ComponentOverflow,
    #[error("provider output schema estimate overflow")]
    OutputSchemaOverflow,
    #[error(
        "provider input component partition exceeded total: classified={classified}, total={total}"
    )]
    ComponentPartition { classified: usize, total: usize },
    #[error("provider input field estimate overflow")]
    FieldOverflow,
    #[error("serializing provider input for token estimate")]
    EstimateSerialize(#[source] serde_json::Error),
}

pub fn supports_plaintext_reasoning_replay(
    provider: BackendProviderKind,
    wire: OpenAiWireApi,
) -> bool {
    ChatReasoningField::for_wire(provider, wire).is_some()
}

type Result<T, E = ProviderInputError> = std::result::Result<T, E>;

#[path = "provider_input_budget.rs"]
pub mod budget;

pub mod replay_frontier;
pub mod routing_affinity;
pub mod tool_result_text;

#[cfg(test)]
pub(crate) mod tool_call_identity_tests;

#[cfg(test)]
mod estimate_fallback_tests;

/// Native capture metadata belongs to immutable documents. Convert each typed
/// snapshot to provider text before request accounting and durable HTTP capture;
/// never send the storage marker as an opaque provider parameter.
pub fn captured_context_for_provider(
    mut message: gents_protocol::message::Message,
) -> Result<gents_protocol::message::Message> {
    use gents_protocol::message::{Message, UserContent};
    use gents_protocol::request_input::{CapturedContext, CapturedContextSource};
    let attached = gents_protocol::request_input::RequestAttachment::from_message(&message);
    let tagged = match &message {
        Message::User { content } => content
            .iter()
            .filter(|part| {
                let params = match part {
                    UserContent::Image(i) => &i.additional_params,
                    UserContent::Document(d) => &d.additional_params,
                    _ => return false,
                };
                params
                    .as_ref()
                    .is_some_and(|p| p.get("gents_attachment").is_some())
            })
            .count(),
        _ => 0,
    };
    if tagged != attached.len() {
        return Err(ProviderInputError::AttachmentRepresentation);
    }
    gents_protocol::request_input::RequestInput {
        attachments: attached,
        ..Default::default()
    }
    .validate_attachments()?;
    if let Message::User { content } = &mut message {
        for part in content {
            if let UserContent::Document(document) = part {
                if document.media_type == Some(gents_protocol::message::DocumentMediaType::Txt)
                    && document
                        .additional_params
                        .as_ref()
                        .is_some_and(|p| p.get("gents_attachment").is_some())
                {
                    use base64::Engine;
                    let gents_protocol::message::DocumentSourceKind::Base64(data) = &document.data
                    else {
                        return Err(ProviderInputError::TextAttachmentNotBase64);
                    };
                    let name = document
                        .additional_params
                        .as_ref()
                        .and_then(|p| p.get("gents_attachment"))
                        .and_then(serde_json::Value::as_str)
                        .ok_or(ProviderInputError::TextAttachmentUnnamed)?;
                    let text =
                        String::from_utf8(base64::engine::general_purpose::STANDARD.decode(data)?)?;
                    *part = UserContent::text(format!(
                        "Attached file {}:\n\n{text}",
                        serde_json::to_string(name)?
                    ));
                    continue;
                }
            }
            let params = match part {
                UserContent::Image(i) => &mut i.additional_params,
                UserContent::Document(d) => &mut d.additional_params,
                _ => continue,
            };
            if let Some(serde_json::Value::Object(object)) = params {
                object.remove("gents_attachment");
                if object.is_empty() {
                    *params = None;
                }
            }

            if let UserContent::Document(document) = part {
                if let Some(context) = CapturedContext::from_document(document)? {
                    let heading = if context.source == CapturedContextSource::Composer {
                        "Composer context (captured text; URI identifies its source):"
                    } else {
                        "Editor context (captured text; URI identifies its editor location):"
                    };
                    *part = UserContent::text(format!(
                        "{heading}\n{}",
                        serde_json::to_string(&context)?,
                    ));
                }
            }
        }
    }
    Ok(message)
}

/// `message` with a filler of the same length in place of each stored file it
/// names, no longer than the largest file a request may carry: base64, so it
/// is also a text of that length.
pub fn stand_in(
    message: &gents_protocol::message::Message,
) -> Cow<'_, gents_protocol::message::Message> {
    use base64::Engine;
    if !crate::request_files::names_a_file(message) {
        return Cow::Borrowed(message);
    }
    let largest = gents_protocol::request_input::MAX_ATTACHMENT_ENCODED_BYTES / 4 * 3;
    let mut message = message.clone();
    for (key, _, source) in crate::request_files::references(&mut message) {
        *source = gents_protocol::message::DocumentSourceKind::Base64(
            base64::engine::general_purpose::STANDARD.encode(vec![b'x'; key.size.min(largest)]),
        );
    }
    Cow::Owned(message)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub enum ServiceTier {
    Default,
    Fast,
}

impl ServiceTier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Fast => "fast",
        }
    }

    pub fn wire_value(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Fast => "priority",
        }
    }

    /// Applied to a projected body before accounting and capture.
    pub fn apply(self, body: &mut Value) -> Result<()> {
        body.as_object_mut()
            .ok_or(ProviderInputError::NotAnObject)?
            .insert("service_tier".into(), self.wire_value().into());
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderInputProfile {
    OpenAiChatCompletions,
    OpenAiResponsesNormalized,
    OpenRouterChatCompletions,
    ChatGptCodexResponses,
    XaiResponses,
    ClaudeMessages,
    GoogleInteractions,
}

impl ProviderInputProfile {
    pub fn carries_tool_result_images(self) -> bool {
        matches!(self, Self::ClaudeMessages | Self::GoogleInteractions)
    }

    pub fn replay_wire(self) -> Option<crate::claude_messages_body::ReplayWire> {
        use crate::claude_messages_body::ReplayWire;
        match self {
            Self::ClaudeMessages => Some(ReplayWire::ClaudeMessages),
            Self::OpenAiResponsesNormalized | Self::ChatGptCodexResponses | Self::XaiResponses => {
                Some(ReplayWire::Responses)
            }
            Self::GoogleInteractions => Some(ReplayWire::GoogleInteractions),
            Self::OpenAiChatCompletions | Self::OpenRouterChatCompletions => None,
        }
    }

    pub fn resolve(provider: BackendProviderKind, wire: OpenAiWireApi) -> Self {
        match (provider, wire) {
            (
                BackendProviderKind::OpenAiCompatible
                | BackendProviderKind::Vllm
                | BackendProviderKind::XaiGrokOAuth,
                OpenAiWireApi::ChatCompletions,
            ) => Self::OpenAiChatCompletions,
            (
                BackendProviderKind::OpenAiCompatible | BackendProviderKind::Vllm,
                OpenAiWireApi::Responses,
            ) => Self::OpenAiResponsesNormalized,
            (BackendProviderKind::OpenRouter, _) => Self::OpenRouterChatCompletions,
            (BackendProviderKind::ChatGptCodex, _) => Self::ChatGptCodexResponses,
            (BackendProviderKind::XaiGrokOAuth, OpenAiWireApi::Responses) => Self::XaiResponses,
            (BackendProviderKind::ClaudeCliSubscription, _)
            | (BackendProviderKind::AnthropicApiKey, _)
            | (BackendProviderKind::AnthropicCompatible, _)
            | (BackendProviderKind::ClaudeBedrock, _)
            | (BackendProviderKind::ClaudeVertex, _)
            | (BackendProviderKind::ClaudeFoundry, _)
            | (BackendProviderKind::ClaudeAnthropicAws, _)
            | (BackendProviderKind::ClaudeMantle, _)
            | (BackendProviderKind::ClaudeGoogleCloud, _)
            | (BackendProviderKind::ClaudeGateway, _) => Self::ClaudeMessages,
            (BackendProviderKind::GoogleAiUltra, _) => Self::GoogleInteractions,
        }
    }

    pub const fn estimator_name(self) -> &'static str {
        match self {
            Self::OpenAiChatCompletions => "openai_chat_wire_json_bytes_div_4_v1",
            Self::OpenAiResponsesNormalized => "openai_responses_wire_json_bytes_div_4_v1",
            Self::OpenRouterChatCompletions => "openrouter_chat_wire_json_bytes_div_4_v1",
            Self::ChatGptCodexResponses => "chatgpt_codex_wire_json_bytes_div_4_v1",
            Self::XaiResponses => "xai_responses_wire_json_bytes_div_4_v1",
            Self::ClaudeMessages => "claude_messages_wire_json_bytes_div_4_v1",
            Self::GoogleInteractions => "google_interactions_wire_json_bytes_div_4_v1",
        }
    }
}

#[derive(Clone, Debug)]
pub struct ProviderInputCounter {
    profile: ProviderInputProfile,
    model: String,
    service_tier: Option<ServiceTier>,
    replay_plaintext_reasoning: bool,
    chat_reasoning_field: Option<ChatReasoningField>,
    chat_destination: ChatDestination,
    message_time_mode: gents_protocol::message_time::MessageTimeMode,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderInputProjection {
    pub components: gents_protocol::rendered_request::ContextInputComponents,
    pub estimated_input_tokens: usize,
    pub estimator: &'static str,
}

impl ProviderInputCounter {
    pub fn new(
        provider: BackendProviderKind,
        wire: OpenAiWireApi,
        model: impl Into<String>,
    ) -> Self {
        Self {
            profile: ProviderInputProfile::resolve(provider, wire),
            model: model.into(),
            service_tier: None,
            replay_plaintext_reasoning: false,
            chat_reasoning_field: ChatReasoningField::for_wire(provider, wire),
            chat_destination: ChatDestination::Compatible,
            message_time_mode: Default::default(),
        }
    }

    /// The server a Chat Completions profile's bodies are read by.
    pub fn with_chat_destination(mut self, destination: ChatDestination) -> Self {
        self.chat_destination = destination;
        self
    }

    pub fn with_service_tier(mut self, service_tier: Option<ServiceTier>) -> Self {
        self.service_tier = service_tier;
        self
    }

    pub fn with_plaintext_reasoning_replay(mut self, enabled: bool) -> Self {
        self.replay_plaintext_reasoning = enabled && self.chat_reasoning_field.is_some();
        self
    }

    pub fn replays_plaintext_reasoning(&self) -> bool {
        self.replay_plaintext_reasoning
    }

    /// The field this counter's requests replay unsigned reasoning text in.
    pub fn chat_reasoning_field(&self) -> Option<ChatReasoningField> {
        self.chat_reasoning_field
            .filter(|_| self.replay_plaintext_reasoning)
    }

    pub fn with_message_time_mode(
        mut self,
        mode: gents_protocol::message_time::MessageTimeMode,
    ) -> Self {
        self.message_time_mode = mode;
        self
    }

    pub(crate) fn message_time_mode(&self) -> gents_protocol::message_time::MessageTimeMode {
        self.message_time_mode
    }

    pub fn profile(&self) -> ProviderInputProfile {
        self.profile
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub fn project_request(&self, request: &CompletionRequest) -> Result<ProviderInputProjection> {
        projected_accounting(self.estimated_body(request)?, self.profile.estimator_name())
    }

    pub fn estimate_request(&self, request: &CompletionRequest) -> Result<usize> {
        estimate_input_body(self.estimated_body(request)?)
    }

    fn estimated_body(&self, request: &CompletionRequest) -> Result<Value> {
        let mut body = self.project_body(request)?;
        if self.profile == ProviderInputProfile::ClaudeMessages {
            if let Some(messages) = body.get_mut("messages") {
                charge_claude_images(messages);
            }
        }
        Ok(body)
    }

    /// The body this profile's client sends for `request`.
    pub fn project_body(&self, request: &CompletionRequest) -> Result<Value> {
        use crate::provider_patches::{patch_instructions_value, patch_store_false_value};
        let responses =
            |dialect| crate::openai_responses_wire::request_body(&self.model, request, dialect);
        let mut body = match self.profile {
            ProviderInputProfile::OpenAiChatCompletions => crate::openai_chat_wire::request_body(
                &self.model,
                request,
                self.chat_reasoning_field(),
                self.chat_destination,
            )?,
            ProviderInputProfile::OpenAiResponsesNormalized => responses(ResponsesDialect::OpenAi)?,
            ProviderInputProfile::OpenRouterChatCompletions => {
                crate::openrouter_wire::request_body(&self.model, request)?
            }
            ProviderInputProfile::ChatGptCodexResponses => {
                let mut body = responses(ResponsesDialect::ChatGptCodex)?;
                patch_instructions_value(&mut body);
                body
            }
            ProviderInputProfile::XaiResponses => {
                let mut body = responses(ResponsesDialect::Xai)?;
                patch_store_false_value(&mut body);
                body
            }
            ProviderInputProfile::ClaudeMessages => {
                crate::claude_messages_body::build_messages_body(&self.model, request)?
            }
            ProviderInputProfile::GoogleInteractions => {
                crate::google_interactions_wire::request_body(&self.model, request)?
            }
        };
        if let Some(tier) = self.service_tier {
            tier.apply(&mut body)?;
        }
        Ok(body)
    }

    /// The provider-input estimate of `messages` sent alone, without preamble
    /// or tools; callers add those from the whole request's estimate. An
    /// estimate only sizes decisions, so it never fails a request: a slice the
    /// wire projection rejects is counted by its serialized bytes instead, and
    /// the rejection is logged with its full cause chain. Requests built from
    /// the same slice still fail or succeed on their own.
    pub fn estimate_message_request(
        &self,
        messages: &[gents_protocol::message::Message],
    ) -> Result<usize> {
        let messages = if messages.iter().any(crate::request_files::names_a_file) {
            let sized = messages
                .iter()
                .map(|message| stand_in(message).into_owned());
            Cow::Owned(sized.collect())
        } else {
            Cow::Borrowed(messages)
        };
        match self.project_message_request(&messages) {
            Ok(tokens) => Ok(tokens),
            Err(error) => {
                let tokens = message_byte_estimate(&messages);
                tracing::warn!(
                    profile = ?self.profile,
                    model = %self.model,
                    messages = messages.len(),
                    fallback_tokens = tokens,
                    error = %gents_protocol::error_chain::ErrorChain(&error),
                    "provider-input projection of compactable messages failed; using a byte estimate"
                );
                Ok(tokens)
            }
        }
    }

    fn project_message_request(
        &self,
        messages: &[gents_protocol::message::Message],
    ) -> Result<usize> {
        if messages.is_empty() {
            return Ok(0);
        }
        if self.profile == ProviderInputProfile::OpenAiChatCompletions
            && !messages.iter().any(crate::openai_chat_wire::is_visible)
        {
            return Ok(0);
        }
        self.estimate_request(&CompletionRequest::from_messages(messages.to_vec()))
    }

    /// The wire body of a request carrying only `messages`: its history field
    /// holds them exactly as this profile renders them in any request's history.
    pub fn project_message_body(
        &self,
        messages: &[gents_protocol::message::Message],
    ) -> Result<Value> {
        self.project_body(&CompletionRequest::from_messages(messages.to_vec()))
    }
}

/// Conservative ceiling: undercounting could admit a request over provider context.
pub const CLAUDE_IMAGE_TOKENS: usize = 4_784;

fn charge_claude_images(value: &mut Value) {
    match value {
        Value::Object(map) if map.get("type").and_then(Value::as_str) == Some("image") => {
            if let Some(source) = map.get_mut("source") {
                *source = Value::String("x".repeat(CLAUDE_IMAGE_TOKENS * 4));
            }
        }
        Value::Object(map) => map.values_mut().for_each(charge_claude_images),
        Value::Array(items) => items.iter_mut().for_each(charge_claude_images),
        _ => {}
    }
}

fn projected_accounting(
    mut body: Value,
    estimator: &'static str,
) -> Result<ProviderInputProjection> {
    remove_output_limits(&mut body);

    let messages = field_estimate(
        &body,
        &[
            "messages",
            "system",
            "system_instruction",
            "input",
            "instructions",
        ],
    )?;
    let tool_schemas = field_estimate(&body, &["tools", "tool_choice"])?;
    let claude_schema = body
        .get("output_config")
        .and_then(|config| config.get("format"))
        .map(estimate_json)
        .transpose()?
        .unwrap_or(0);
    let output_schema = field_estimate(&body, &["response_format", "text"])?
        .checked_add(claude_schema)
        .ok_or(ProviderInputError::OutputSchemaOverflow)?;
    let estimated_input_tokens = estimate_input_body(body)?;
    let classified = messages
        .checked_add(tool_schemas)
        .and_then(|total| total.checked_add(output_schema))
        .ok_or(ProviderInputError::ComponentOverflow)?;
    let additional_parameters = estimated_input_tokens.checked_sub(classified).ok_or(
        ProviderInputError::ComponentPartition {
            classified,
            total: estimated_input_tokens,
        },
    )?;
    let components = gents_protocol::rendered_request::ContextInputComponents {
        messages,
        documents: 0,
        tool_schemas,
        additional_parameters,
        output_schema,
    };

    Ok(ProviderInputProjection {
        components,
        estimated_input_tokens,
        estimator,
    })
}

pub fn estimate_input_body(mut body: Value) -> Result<usize> {
    remove_output_limits(&mut body);
    estimate_json(&body)
}

fn remove_output_limits(body: &mut Value) {
    if let Some(object) = body.as_object_mut() {
        for field in ["max_tokens", "max_completion_tokens", "max_output_tokens"] {
            object.remove(field);
        }
        if let Some(Value::Object(config)) = object.get_mut("generation_config") {
            config.remove("max_output_tokens");
            if config.is_empty() {
                object.remove("generation_config");
            }
        }
    }
}

fn field_estimate(value: &Value, fields: &[&str]) -> Result<usize> {
    let Some(object) = value.as_object() else {
        return Ok(0);
    };
    fields.iter().try_fold(0usize, |total, field| {
        let field_tokens = object
            .get(*field)
            .map(estimate_json)
            .transpose()?
            .unwrap_or(0);
        total
            .checked_add(field_tokens)
            .ok_or(ProviderInputError::FieldOverflow)
    })
}

/// Serialized bytes / 4 of `messages`, the fallback when the wire projection
/// rejects them.
fn message_byte_estimate(messages: &[gents_protocol::message::Message]) -> usize {
    serde_json::to_vec(messages)
        .map(|bytes| bytes.len())
        .unwrap_or_else(|_| format!("{messages:?}").len())
        .div_ceil(4)
        .max(1)
}

pub fn estimate_json(value: &Value) -> Result<usize> {
    Ok(serde_json::to_vec(value)
        .map_err(ProviderInputError::EstimateSerialize)?
        .len()
        / 4)
}

#[cfg(test)]
mod pushdown_tests;

#[cfg(test)]
mod conformance {
    use super::ServiceTier;

    #[test]
    fn service_tiers_are_the_lean_service_tiers() {
        gents_lean_vocab::families::prompt_assembly_service_tier_tier_vocabulary::replay(&[
            ServiceTier::Default,
            ServiceTier::Fast,
        ]);
    }
}
