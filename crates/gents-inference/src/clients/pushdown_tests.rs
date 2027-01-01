use futures::StreamExt;
use gents_loop::openai_responses_wire::ResponsesDialect;
use gents_loop::provider::completion::CompletionRequest;
use gents_loop::provider::http::{HeaderMap, Transport};
use gents_loop::provider::{ProviderClient, ProviderModel};
use serde_json::Value;
use std::sync::Arc;

use crate::backends::provider::BackendProviderKind;
use crate::clients::openai_chat::OpenAiChatClient;
use crate::clients::openai_responses::OpenAiResponsesClient;
use crate::llm::message::{AssistantContent, Message, Reasoning};
use crate::test_support::doubles::RecordingTransport;
use gents_loop::openai_wire::OpenAiWireApi;
use gents_loop::provider_input::{ProviderInputCounter, ProviderInputProfile};

fn core_request(reasoning: &str) -> CompletionRequest {
    let messages = vec![
        Message::system("system preamble"),
        Message::Assistant {
            request_id: None,
            id: None,
            content: vec![AssistantContent::Reasoning(
                Reasoning::new(reasoning).with_id("rs_test".to_string()),
            )],
        },
        Message::user("visible prompt"),
    ];
    CompletionRequest {
        chat_history: messages,
        tools: vec![gents_loop::tool::ToolDefinition {
            name: "lookup".to_string(),
            description: "Look up a test value".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {"key": {"type": "string"}},
                "required": ["key"]
            }),
        }],
        temperature: Some(0.2),
        max_tokens: Some(128),
        tool_choice: Some(gents_loop::ToolChoice::Auto),
        additional_params: Some(serde_json::json!({
            "top_p": 0.9,
            "parallel_tool_calls": false
        })),
        output_schema: Some(serde_json::json!({
            "title": "ProviderInputAnswer",
            "type": "object",
            "properties": {"answer": {"type": "string"}},
            "required": ["answer"]
        })),
    }
}

use crate::test_support::StaticBearer;

/// The body the terminal transport received for `request` streamed through
/// `model`.
async fn sent_body<M>(
    model: &M,
    terminal: &RecordingTransport,
    request: &CompletionRequest,
) -> Value
where
    M: ProviderModel,
{
    if let Ok(mut response) = model.stream(request, &Default::default()).await {
        let _ = response.next().await;
    }
    terminal.bodies().pop().expect("captured wire body")
}

fn responses_model<T>(
    transport: T,
    dialect: ResponsesDialect,
    tier: Option<crate::resolved::ServiceTier>,
) -> crate::clients::openai_responses::OpenAiResponsesModel<T>
where
    T: Transport + Clone + 'static,
{
    OpenAiResponsesClient::new(
        "test-key",
        "http://provider.invalid",
        transport,
        HeaderMap::default(),
        dialect,
    )
    .expect("Responses client")
    .with_service_tier(tier)
    .completion_model("test-model")
}

#[nuclei::test]
async fn chat_projection_matches_the_wire_body_and_omits_reasoning() {
    let counter = ProviderInputCounter::new(
        BackendProviderKind::OpenAiCompatible,
        OpenAiWireApi::ChatCompletions,
        "test-model",
    );
    let request = core_request(&"private-reasoning-sentinel".repeat(128 * 1024));
    let projected_body = counter.project_body(&request).expect("provider body");
    assert!(!projected_body
        .to_string()
        .contains("private-reasoning-sentinel"));

    let terminal = RecordingTransport::default();
    let model = OpenAiChatClient::new("test-key", "http://provider.invalid", terminal.clone())
        .expect("OpenAI Chat client")
        .completion_model("test-model");
    assert_eq!(projected_body, sent_body(&model, &terminal, &request).await);
}

#[test]
fn megabytes_of_chat_history_reasoning_do_not_change_provider_accounting() {
    let counter = ProviderInputCounter::new(
        BackendProviderKind::OpenAiCompatible,
        OpenAiWireApi::ChatCompletions,
        "test-model",
    );
    let small = counter
        .project_request(&core_request("small hidden thought"))
        .expect("small projection");
    let huge = counter
        .project_request(&core_request(&"huge hidden thought".repeat(200_000)))
        .expect("huge projection");
    let small_body = counter
        .project_body(&core_request("small hidden thought"))
        .expect("small provider body");
    let huge_body = counter
        .project_body(&core_request(&"huge hidden thought".repeat(200_000)))
        .expect("huge provider body");

    assert_eq!(small_body, huge_body);
    assert_eq!(small.estimated_input_tokens, huge.estimated_input_tokens);
    assert_eq!(
        small.components.estimated_input_tokens(),
        small.estimated_input_tokens,
        "diagnostic components must partition the authoritative total"
    );
    assert!(small.components.tool_schemas > 0);
}

#[test]
fn component_partition_stays_exact_across_json_remainders() {
    let counter = ProviderInputCounter::new(
        BackendProviderKind::OpenAiCompatible,
        OpenAiWireApi::ChatCompletions,
        "test-model",
    );
    for length in 0..16 {
        let mut request = core_request("hidden");
        request.additional_params = Some(serde_json::json!({"remainder": "x".repeat(length)}));
        let projection = counter.project_request(&request).unwrap();
        assert_eq!(
            projection.components.estimated_input_tokens(),
            projection.estimated_input_tokens,
            "component partition drifted for a {length}-byte payload"
        );
    }
}

#[nuclei::test]
async fn normalized_responses_projection_matches_the_terminal_wire_body() {
    let terminal = RecordingTransport::default();
    let model = responses_model(terminal.clone(), ResponsesDialect::OpenAi, None);
    let request = core_request("provider-visible reasoning");
    let counter = ProviderInputCounter::new(
        BackendProviderKind::OpenAiCompatible,
        OpenAiWireApi::Responses,
        "test-model",
    );
    let projected_body = counter.project_body(&request).expect("provider body");

    assert_eq!(projected_body, sent_body(&model, &terminal, &request).await);
}

#[nuclei::test]
async fn codex_responses_projection_matches_the_terminal_rewritten_body() {
    let terminal = RecordingTransport::default();
    let transport = crate::clients::chatgpt_codex::ChatGptCodexHttpClient::with_inner(
        Arc::new(StaticBearer::new("test-oauth-token")),
        terminal.clone(),
    );
    let model = responses_model(transport, ResponsesDialect::ChatGptCodex, None);
    let request = core_request("codex-visible reasoning");
    let counter = ProviderInputCounter::new(
        BackendProviderKind::ChatGptCodex,
        OpenAiWireApi::Responses,
        "test-model",
    );
    let projected_body = counter.project_body(&request).expect("provider body");

    assert_eq!(projected_body, sent_body(&model, &terminal, &request).await);
}

#[nuclei::test]
async fn codex_responses_projection_matches_the_terminal_rewritten_body_for_promoted_instructions()
{
    let terminal = RecordingTransport::default();
    let transport = crate::clients::chatgpt_codex::ChatGptCodexHttpClient::with_inner(
        Arc::new(StaticBearer::new("test-oauth-token")),
        terminal.clone(),
    );
    let model = responses_model(transport, ResponsesDialect::ChatGptCodex, None);
    let mut request = core_request("codex-visible reasoning");
    let long_preamble = "You are Gents. ".repeat(16);
    request.chat_history[0] = Message::system(long_preamble.clone());
    let counter = ProviderInputCounter::new(
        BackendProviderKind::ChatGptCodex,
        OpenAiWireApi::Responses,
        "test-model",
    );
    let projected_body = counter.project_body(&request).expect("provider body");
    let wire_body = sent_body(&model, &terminal, &request).await;

    assert_eq!(projected_body, wire_body);
    let leading = &wire_body["input"][0];
    assert_eq!(leading["type"], "message");
    assert_eq!(leading["role"], "developer");
    assert_eq!(leading["content"][0]["type"], "input_text");
    assert_eq!(leading["content"][0]["text"], long_preamble);
}

fn xai_model(terminal: &RecordingTransport) -> impl ProviderModel {
    responses_model(
        crate::clients::xai_grok::XaiGrokOAuthHttpClient::with_inner(
            Arc::new(StaticBearer::new("test-oauth-token")),
            terminal.clone(),
        ),
        ResponsesDialect::Xai,
        None,
    )
}

#[nuclei::test]
async fn xai_responses_projection_matches_the_terminal_rewritten_body() {
    let terminal = RecordingTransport::default();
    let request = core_request("xai-visible reasoning");
    let counter = ProviderInputCounter::new(
        BackendProviderKind::XaiGrokOAuth,
        OpenAiWireApi::Responses,
        "test-model",
    );
    let projected_body = counter.project_body(&request).expect("provider body");

    assert_eq!(
        projected_body,
        sent_body(&xai_model(&terminal), &terminal, &request).await
    );
}

#[nuclei::test]
async fn openrouter_projection_matches_the_wire_body() {
    let terminal = RecordingTransport::default();
    let model =
        OpenAiChatClient::openrouter("test-key", "http://provider.invalid", terminal.clone())
            .expect("OpenRouter client")
            .completion_model("test-model");
    let request = core_request("openrouter-visible-reasoning");
    let counter = ProviderInputCounter::new(
        BackendProviderKind::OpenRouter,
        OpenAiWireApi::ChatCompletions,
        "test-model",
    );
    let projected_body = counter.project_body(&request).expect("provider body");

    let actual = sent_body(&model, &terminal, &request).await;
    assert_eq!(projected_body, actual);
    assert!(actual.to_string().contains("openrouter-visible-reasoning"));
    assert_eq!(actual["max_tokens"], 128);
}

fn claude_image_request(images: usize, as_images: bool) -> CompletionRequest {
    use crate::llm::message::{
        DocumentSourceKind, Image, ImageMediaType, ToolCall, ToolFunction, ToolResultContent,
        UserContent,
    };
    let part = |index: usize| {
        if as_images {
            ToolResultContent::Image(Image {
                data: if index.is_multiple_of(2) {
                    DocumentSourceKind::Base64("iVBORw0KGgo=".into())
                } else {
                    DocumentSourceKind::Url("https://example.com/a.png".into())
                },
                media_type: Some(ImageMediaType::Png),
                detail: None,
                additional_params: None,
            })
        } else {
            ToolResultContent::text("[image]")
        }
    };
    let messages = vec![
        Message::user("draw it"),
        Message::Assistant {
            request_id: None,
            id: None,
            content: vec![AssistantContent::ToolCall(ToolCall::new(
                "toolu_1".into(),
                ToolFunction::new("plugin".into(), serde_json::json!({})),
            ))],
        },
        Message::User {
            content: vec![UserContent::tool_result(
                "toolu_1",
                (0..images).map(part).collect(),
            )],
        },
    ];
    let mut request = core_request("unused");
    request.chat_history = messages;
    request
}

#[test]
fn claude_images_are_estimated_at_their_token_ceiling() {
    use gents_loop::provider_input::CLAUDE_IMAGE_TOKENS;
    const IMAGES: usize = 3;
    let counter = ProviderInputCounter::new(
        BackendProviderKind::AnthropicApiKey,
        OpenAiWireApi::ChatCompletions,
        "claude-sonnet-5",
    );
    let with_images = counter
        .estimate_request(&claude_image_request(IMAGES, true))
        .unwrap();
    let without = counter
        .estimate_request(&claude_image_request(IMAGES, false))
        .unwrap();
    assert!(with_images >= IMAGES * CLAUDE_IMAGE_TOKENS, "{with_images}");
    assert_eq!(
        counter
            .project_request(&claude_image_request(IMAGES, true))
            .unwrap()
            .estimated_input_tokens,
        with_images
    );

    let window = with_images;
    let output = gents_loop::provider_input::budget::configured_output_ceiling(Some(1_024));
    assert!(gents_loop::provider_input::budget::can_dispatch(
        without, window, output
    ));
    assert!(!gents_loop::provider_input::budget::can_dispatch(
        with_images,
        window,
        output
    ));
}

#[test]
fn claude_messages_projection_is_the_messages_body_regardless_of_wire() {
    let mut request = core_request("claude-visible reasoning");
    request.chat_history = vec![
        Message::Assistant {
            request_id: None,
            id: None,
            content: vec![AssistantContent::Reasoning(Reasoning {
                id: None,
                content: vec![crate::llm::message::ReasoningContent::Text {
                    text: "claude-visible reasoning".to_owned(),
                    signature: Some("provider-signature".to_owned()),
                }],
            })],
        },
        Message::user("visible prompt"),
    ];
    for kind in [
        BackendProviderKind::ClaudeCliSubscription,
        BackendProviderKind::AnthropicApiKey,
    ] {
        for wire in [OpenAiWireApi::ChatCompletions, OpenAiWireApi::Responses] {
            let counter = ProviderInputCounter::new(kind, wire, "claude-sonnet-5");
            assert_eq!(counter.profile(), ProviderInputProfile::ClaudeMessages);
            assert_eq!(
                counter.project_body(&request).expect("provider body"),
                crate::clients::claude_messages::build_messages_body("claude-sonnet-5", &request)
                    .expect("Claude body")
            );
        }
    }
    let projection = ProviderInputCounter::new(
        BackendProviderKind::ClaudeCliSubscription,
        OpenAiWireApi::ChatCompletions,
        "claude-sonnet-5",
    )
    .project_request(&request)
    .expect("projection");
    assert_eq!(
        projection.estimator,
        "claude_messages_wire_json_bytes_div_4_v1"
    );
    assert!(projection.components.messages > 0);
    assert!(projection.components.tool_schemas > 0);
    assert_eq!(projection.components.documents, 0);
}

fn requests_encrypted_reasoning(body: &Value) -> bool {
    body["include"].as_array().is_some_and(|include| {
        include
            .iter()
            .any(|item| item == "reasoning.encrypted_content")
    })
}

#[nuclei::test]
async fn xai_wire_body_without_effort_requests_encrypted_reasoning() {
    let request = core_request("xai-visible reasoning");
    assert!(request
        .additional_params
        .as_ref()
        .is_some_and(|params| params.get("reasoning").is_none()));
    let terminal = RecordingTransport::default();
    let body = sent_body(&xai_model(&terminal), &terminal, &request).await;

    assert_eq!(body["store"], false);
    assert!(body.get("reasoning").is_none());
    assert!(requests_encrypted_reasoning(&body), "{body}");
}

#[nuclei::test]
async fn openai_responses_wire_body_never_adds_encrypted_reasoning_even_when_stateless() {
    let mut request = core_request("openai-visible reasoning");
    request.additional_params = Some(serde_json::json!({ "store": false }));
    let counter = ProviderInputCounter::new(
        BackendProviderKind::OpenAiCompatible,
        OpenAiWireApi::Responses,
        "test-model",
    );
    let projected_body = counter.project_body(&request).expect("provider body");
    let terminal = RecordingTransport::default();
    let model = responses_model(terminal.clone(), ResponsesDialect::OpenAi, None);
    let body = sent_body(&model, &terminal, &request).await;

    assert_eq!(projected_body, body);
    assert_eq!(body["store"], false);
    assert!(body.get("reasoning").is_none());
    assert!(!requests_encrypted_reasoning(&body), "{body}");
}

#[nuclei::test]
async fn openai_responses_wire_body_leaves_include_to_the_server_default_store() {
    let request = core_request("openai-visible reasoning");
    let terminal = RecordingTransport::default();
    let model = responses_model(terminal.clone(), ResponsesDialect::OpenAi, None);
    let body = sent_body(&model, &terminal, &request).await;

    assert!(body.get("store").is_none());
    assert!(!requests_encrypted_reasoning(&body), "{body}");
}

#[test]
fn service_tier_validation_follows_the_lean_model() {
    gents_lean_vocab::families::contracts_service_tier_validation::replay(|input| {
        let family = BackendProviderKind::parse_optional(Some(&input.family)).expect("Lean family");
        let tier: Option<crate::resolved::ServiceTier> =
            serde_json::from_value(serde_json::to_value(&input.requested).unwrap())
                .expect("Lean tier");
        gents_lean_vocab::families::contracts_service_tier_validation::ServiceTierAllowed {
            allowed: crate::resolved::validate_service_tier(family, tier).is_ok(),
        }
    });
}

#[nuclei::test]
async fn service_tier_transport_follows_the_lean_model() {
    for case in gents_lean_vocab::families::contracts_service_tier_transport::cases() {
        let tier: Option<crate::resolved::ServiceTier> =
            serde_json::from_value(serde_json::to_value(&case.input.requested).unwrap()).unwrap();
        let family = BackendProviderKind::parse_optional(Some(&case.input.family)).unwrap();
        let terminal = RecordingTransport::default();
        let request = core_request("service tier selection");
        let counter = ProviderInputCounter::new(family, OpenAiWireApi::Responses, "test-model")
            .with_service_tier(tier);
        let expected = counter.project_body(&request).unwrap();
        let actual = match family {
            BackendProviderKind::ChatGptCodex => {
                let transport = crate::clients::chatgpt_codex::ChatGptCodexHttpClient::with_inner(
                    Arc::new(StaticBearer::new("test-oauth-token")),
                    terminal.clone(),
                )
                .with_policy(crate::clients::chatgpt_codex::ChatGptCodexPolicy);
                let model = responses_model(transport, ResponsesDialect::ChatGptCodex, tier);
                sent_body(&model, &terminal, &request).await
            }
            BackendProviderKind::OpenAiCompatible => {
                let model = responses_model(terminal.clone(), ResponsesDialect::OpenAi, tier);
                sent_body(&model, &terminal, &request).await
            }
            other => panic!("no Responses transport carries a service tier for {other:?}"),
        };
        assert_eq!(actual, expected, "{:?}", case.input);
        case.check(
            gents_lean_vocab::families::contracts_service_tier_transport::ServiceTierWire {
                wire: actual
                    .get("service_tier")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            },
        );
    }
}
