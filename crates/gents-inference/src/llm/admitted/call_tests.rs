use std::sync::Arc;

use futures::StreamExt;
use gents_loop::openai_responses_wire::ResponsesDialect;
use gents_loop::provider::completion::CompletionRequest;
use gents_loop::provider::http::{HeaderMap, HeaderValue};
use gents_loop::provider::{ProviderClient, ProviderModel};
use gents_loop::provider_call::admission::AdmissionCallContext;
use gents_loop::provider_call::ProviderCall;
use gents_loop::provider_input::routing_affinity::RoutingAffinity;

use crate::test_support::doubles::RecordingTransport;

/// Sends one streaming request through `model` for `call` and drains its stream.
async fn stream_once<M>(model: &M, call: &ProviderCall)
where
    M: ProviderModel,
{
    if let Ok(mut stream) = model.stream(&CompletionRequest::prompt("hi"), call).await {
        while stream.next().await.is_some() {}
    }
}

fn header(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

#[nuclei::test]
async fn a_calls_admission_session_tags_the_chat_completions_request() {
    let recorder = RecordingTransport::default();
    let model = crate::clients::openai_chat::OpenAiChatClient::new(
        "key",
        "http://provider.invalid/v1",
        crate::clients::inference_http::SessionTaggingHttpClient::new(recorder.clone()),
    )
    .unwrap()
    .completion_model("model");
    let admission = AdmissionCallContext::for_request(
        &crate::test_support::agent_request("req-tagged"),
        "agent",
        "backend",
    );

    let admitted = ProviderCall {
        admission: Some(admission.clone()),
        ..Default::default()
    };
    stream_once(&model, &admitted).await;
    stream_once(&model, &ProviderCall::default()).await;

    let sent = recorder.sent();
    assert_eq!(sent.len(), 2);
    assert_eq!(
        header(&sent[0], "x-session-id").as_deref(),
        Some(admission.session_id())
    );
    assert_eq!(header(&sent[1], "x-session-id"), None);
}

#[nuclei::test]
async fn codex_calls_sharing_an_affinity_carry_its_session_and_retained_turn_state() {
    let mut first_reply = HeaderMap::new();
    first_reply.insert("x-codex-turn-state", HeaderValue::from_static("turn-1"));
    let recorder = RecordingTransport::replying(vec![first_reply, HeaderMap::new()]);
    let http = crate::clients::chatgpt_codex::ChatGptCodexHttpClient::with_inner(
        Arc::new(crate::clients::claude_subscription::StaticBearer::new(
            "token",
        )),
        recorder.clone(),
    )
    .with_policy(crate::clients::chatgpt_codex::ChatGptCodexPolicy);
    let client = crate::clients::openai_responses::OpenAiResponsesClient::new(
        "chatgpt-oauth-managed",
        crate::clients::chatgpt_codex::default_backend_endpoint(),
        http,
        crate::clients::chatgpt_codex::build_chatgpt_codex_headers(None, false, None).unwrap(),
        ResponsesDialect::ChatGptCodex,
    )
    .unwrap();
    let model = client.completion_model("gpt-5-codex");
    let affinity = RoutingAffinity::start(true, true, Some("session-1".into()));
    assert!(affinity.is_some());
    let call = ProviderCall {
        routing_affinity: affinity,
        ..Default::default()
    };

    stream_once(&model, &call).await;
    stream_once(&model, &call).await;

    let sent = recorder.sent();
    assert_eq!(sent.len(), 2);
    for request in &sent {
        assert_eq!(header(request, "session_id").as_deref(), Some("session-1"));
        assert_eq!(
            header(request, "x-client-request-id").as_deref(),
            Some("session-1")
        );
    }
    assert_eq!(header(&sent[0], "x-codex-turn-state"), None);
    assert_eq!(
        header(&sent[1], "x-codex-turn-state").as_deref(),
        Some("turn-1")
    );
}

#[test]
fn effort_refusal_names_the_profile_field_and_accepted_values() {
    let context = super::EffortRefusalContext {
        profile_id: "opencode-coder".into(),
        model_name: "glm-5.4".into(),
        reasoning_effort: gents_documents::inference_defaults::ReasoningEffort::Medium,
    };
    let error = gents_loop::provider::error::CompletionError::ProviderError(
        "Invalid status code 400 Bad Request with message: \
         Model does not support disabling thinking. Please use low, high, or max."
            .into(),
    );
    let message = super::enrich_effort_refusal(Some(&context), error).to_string();
    assert!(
        message.contains(
            "profile opencode-coder: reasoning_effort 'medium' isn't accepted by glm-5.4; \
             it accepts low, high or max"
        ),
        "{message}"
    );
}
