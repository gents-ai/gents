//! A plugin gets one user message and one text result, not an agent turn.
use std::sync::Arc;

use futures::StreamExt;
use gents_inference::llm::backend_client::{build_profile_client, with_backend_client};
use gents_inference::llm::reasoning::profile_call_params;
use gents_inference::resolved::ResolvedInference;
use gents_inference::usage_observation::UsageCache;
use gents_loop::backend_provider::BackendProviderKind;
use gents_loop::provider::completion::CompletionRequest;
use gents_loop::provider::streaming::{ModelStream, RawStreamingChoice};
use gents_loop::provider::{ProviderClient, ProviderModel};
use gents_loop::provider_call::ProviderCall;
use gents_protocol::message::{DocumentSourceKind, Image, ImageMediaType, Message, UserContent};

use super::{token_limit, ModelEndpoint, ModelProfileVisibility, Request, MAX_RESULT_BYTES};

pub(super) async fn ask(
    endpoint: &ModelEndpoint,
    visibility: &ModelProfileVisibility,
    inference: &ResolvedInference,
    request: &Request,
    usage: Arc<UsageCache>,
) -> Result<String, String> {
    const UNAVAILABLE: &str = "the selected model profile is unavailable";
    let node = visibility.access.local_node().ok_or(UNAVAILABLE)?;
    let actor = visibility.access.actor_did().ok_or(UNAVAILABLE)?;
    let backend = &inference.backend;
    let client = build_profile_client(
        usage,
        node.clone(),
        backend,
        &inference.profile,
        &actor,
        endpoint.connect_timeout,
    )
    .await
    .map_err(|_| UNAVAILABLE)?;
    let mut content = vec![UserContent::text(&request.prompt)];
    content.extend(request.images.iter().map(|image| {
        UserContent::Image(Image {
            data: DocumentSourceKind::Base64(image.data_base64.clone()),
            media_type: ImageMediaType::from_mime_type(&image.mime),
            ..Default::default()
        })
    }));
    let kind = backend.provider_kind;
    let limit = token_limit(request.max_tokens, endpoint.max_output_tokens);
    let completion = CompletionRequest {
        chat_history: vec![Message::User { content }],
        max_tokens: Some(limit),
        additional_params: profile_call_params(inference, limit).map_err(|_| UNAVAILABLE)?,
        ..Default::default()
    };
    // Session already holds the shared backend permit. No tools, capture,
    // transcript, files, routing affinity or additional admission context.
    let call = ProviderCall::default();
    let stream = with_backend_client!(&client, |client| {
        client
            .completion_model(&endpoint.model)
            .stream(&completion, &call)
            .await
    })
    .map_err(|_| "the model request failed")?;
    answer(stream, kind == BackendProviderKind::ChatGptCodex, limit).await
}

// Codex strips max_output_tokens; require its terminal usage rather than
// passing through an answer whose output budget cannot be verified.
fn within_limit(codex: bool, truncated: bool, reported: Option<u64>, limit: u64) -> bool {
    !truncated && reported.map_or(!codex, |tokens| tokens <= limit)
}

async fn answer(mut stream: ModelStream, codex: bool, limit: u64) -> Result<String, String> {
    use RawStreamingChoice::*;
    let mut text = String::new();
    while let Some(item) = stream.next().await {
        match item.map_err(|_| "the model answer was cut off")? {
            Message(delta) => {
                if delta.len() > MAX_RESULT_BYTES - text.len() {
                    return Err("the model answer was too large".to_owned());
                }
                text.push_str(&delta);
            }
            Reasoning { .. } | ReasoningDelta { .. } | MessageId(_) => {}
            ToolCall(_) | ToolCallDelta { .. } => {
                return Err("the model requested a tool".to_owned())
            }
            FinalResponse(end) => {
                if !within_limit(
                    codex,
                    end.token_limit_reached,
                    end.token_usage.output_tokens,
                    limit,
                ) {
                    return Err("the model answer did not meet the token budget".to_owned());
                }
                if text.trim().is_empty() {
                    return Err("the model answer had no text".to_owned());
                }
                return Ok(text);
            }
        }
    }
    Err("the model answer was cut off".to_owned())
}

#[test]
fn plugin_output_limits_follow_the_lean_model() {
    gents_lean_vocab::families::plugin_resources_model_limit::replay(|i| {
        within_limit(i.codex, i.truncated, i.reported, i.limit)
    });
}
