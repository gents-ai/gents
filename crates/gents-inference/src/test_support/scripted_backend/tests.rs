use futures::StreamExt as _;
use gents_loop::provider::completion::CompletionRequest;
use gents_loop::provider::streaming::StreamedAssistantContent;
use gents_loop::provider::{ProviderClient as _, ProviderModel};

use super::*;
use crate::clients::openai_chat::OpenAiChatClient;
use crate::clients::openai_responses::OpenAiResponsesClient;
use crate::clients::provider_http::ProviderHttpClient;

async fn complete(endpoint: String, marker: &'static str) -> net::http::Response {
    net::http::Client::new(gents_store::test_support::test_edge())
        .post(format!("{endpoint}/chat/completions"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(
            json!({ "stream": true, "messages": [{ "role": "user", "content": marker }] })
                .to_string(),
        )
        .send()
        .await
        .unwrap()
}

/// What a production client's stream yielded: its text and the names of the
/// tools it called, and whether it carried reasoning.
#[derive(Debug, Default, PartialEq)]
struct Streamed {
    text: String,
    calls: Vec<String>,
    reasoning: bool,
}

async fn collect(
    mut stream: gents_loop::provider::streaming::CompletionStream,
) -> Result<Streamed, String> {
    let mut streamed = Streamed::default();
    while let Some(item) = stream.next().await {
        match item.map_err(|error| error.to_string())? {
            StreamedAssistantContent::Text(text) => streamed.text.push_str(&text.text),
            StreamedAssistantContent::ToolCall { tool_call, .. } => {
                streamed.calls.push(tool_call.function.name)
            }
            StreamedAssistantContent::Reasoning(_)
            | StreamedAssistantContent::ReasoningDelta { .. } => streamed.reasoning = true,
            _ => {}
        }
    }
    Ok(streamed)
}

/// Streams one completion through `model`, offering one tool when `tool`.
async fn stream<M>(model: M, tool: bool) -> Result<Streamed, String>
where
    M: ProviderModel,
{
    let mut request = CompletionRequest::from_messages(vec![
        gents_loop::message::Message::system("system preamble"),
        gents_loop::message::Message::user("hello"),
    ]);
    request.max_tokens = Some(64);
    if tool {
        request.tools.push(gents_loop::tool::ToolDefinition {
            name: "lookup".to_owned(),
            description: "Look up a test value".to_owned(),
            parameters: json!({ "type": "object", "properties": {} }),
        });
    }
    let stream = model
        .completion_stream(&request, &Default::default())
        .await
        .map_err(|error| error.to_string())?;
    collect(stream).await
}

async fn chat(backend: &ScriptedBackend, tool: bool) -> Result<Streamed, String> {
    let client =
        OpenAiChatClient::new("key", backend.endpoint(), ProviderHttpClient::default()).unwrap();
    stream(client.completion_model("model"), tool).await
}

async fn responses(backend: &ScriptedBackend, tool: bool) -> Result<Streamed, String> {
    let client = OpenAiResponsesClient::new(
        "key",
        backend.endpoint(),
        ProviderHttpClient::default(),
        Default::default(),
        gents_loop::openai_responses_wire::ResponsesDialect::OpenAi,
    )
    .unwrap();
    stream(client.completion_model("model"), tool).await
}

#[nuclei::test]
async fn a_held_call_ends_as_the_test_ends_it() {
    let backend = ScriptedBackend::builder("model")
        .without_usage()
        .start()
        .unwrap();

    let released = backend.hold("released-call");
    let call = nuclei::spawn(complete(backend.endpoint().to_owned(), "released-call"));
    released.entered().await;
    released.release();
    let body = call.join().await.unwrap().text().await.unwrap();
    assert!(body.contains(DEFAULT_REPLY), "{body}");
    assert!(body.contains("[DONE]"), "{body}");
    assert!(!body.contains("prompt_tokens"), "usage is off: {body}");

    let failed = backend.hold("failed-call");
    let call = nuclei::spawn(complete(backend.endpoint().to_owned(), "failed-call"));
    failed.entered().await;
    failed.fail(503, "provider unavailable");
    let response = call.join().await.unwrap();
    assert_eq!(response.status().as_u16(), 503);
    assert!(response
        .text()
        .await
        .unwrap()
        .contains("provider unavailable"));

    let closed = backend.hold("closed-call");
    let call = nuclei::spawn(complete(backend.endpoint().to_owned(), "closed-call"));
    closed.entered().await;
    closed.close();
    let body = call.join().await.unwrap().text().await.unwrap();
    assert!(
        !body.contains("[DONE]"),
        "a closed stream has no terminal event: {body}"
    );
}

#[nuclei::test]
async fn a_call_carrying_several_held_markers_enters_and_waits_for_each() {
    let backend = ScriptedBackend::start("model", vec![]).unwrap();
    let first = backend.hold("first-marker");
    let second = backend.hold("second-marker");
    first.release();

    let call = nuclei::spawn(complete(
        backend.endpoint().to_owned(),
        "first-marker then second-marker",
    ));
    backend
        .state
        .wait_within_stall_ceiling(|inner| (!inner.held_entries.is_empty()).then_some(()))
        .await
        .expect("the call reaches its holds");
    let entered = backend.state.lock().held_entries.clone();
    assert_eq!(entered.get("first-marker"), Some(&1), "{entered:?}");
    assert_eq!(entered.get("second-marker"), Some(&1), "{entered:?}");

    second.fail(400, "the second hold ends the call");
    let response = call.join().await.unwrap();
    assert_eq!(response.status().as_u16(), 400);
}

#[nuclei::test]
async fn usage_is_reported_unless_turned_off() {
    let backend = ScriptedBackend::start("model", Vec::new()).unwrap();
    let body = complete(backend.endpoint().to_owned(), "any")
        .await
        .text()
        .await
        .unwrap();
    assert!(body.contains("prompt_tokens"), "{body}");
}

#[nuclei::test]
async fn the_chat_completions_client_reads_scripted_replies_and_calls() {
    let backend = ScriptedBackend::builder("model")
        .respond(|body| {
            body["tools"]
                .is_array()
                .then(|| StreamResponse::tool_call("call-1", "lookup", r#"{"key":"a"}"#))
        })
        .start()
        .unwrap();
    assert_eq!(
        chat(&backend, false).await.unwrap(),
        Streamed {
            text: DEFAULT_REPLY.to_owned(),
            ..Streamed::default()
        }
    );
    assert_eq!(chat(&backend, true).await.unwrap().calls, ["lookup"]);
    let requests = backend.recorded_requests();
    assert!(requests
        .iter()
        .all(|request| request.path == "/v1/chat/completions"));
    assert_eq!(backend.observed_completion_requests(), 2);
}

#[nuclei::test]
async fn the_responses_client_reads_a_reasoning_tool_turn() {
    let backend = ScriptedBackend::builder("model")
        .unscripted(Unscripted::ReasoningToolTurn)
        .start()
        .unwrap();
    let turn = responses(&backend, true).await.unwrap();
    assert_eq!(turn.calls, ["lookup"]);
    assert!(turn.reasoning, "{turn:?}");
    assert_eq!(
        responses(&backend, false).await.unwrap().text,
        DEFAULT_REPLY
    );
    assert!(backend
        .recorded_requests()
        .iter()
        .all(|request| request.path == "/v1/responses"));
}

#[cfg(feature = "provider-clients")]
async fn google(backend: &ScriptedBackend, model: &str, tool: bool) -> Result<Streamed, String> {
    let client = crate::clients::google_interactions::GoogleInteractionsClient::new(
        backend.endpoint(),
        ProviderHttpClient::default(),
        Default::default(),
    )
    .unwrap();
    stream(client.completion_model(model), tool).await
}

#[cfg(feature = "provider-clients")]
#[nuclei::test]
async fn the_google_interactions_client_reads_a_reasoning_tool_turn() {
    let backend = ScriptedBackend::builder("model")
        .unscripted(Unscripted::ReasoningToolTurn)
        .start()
        .unwrap();
    let turn = google(&backend, "gemini-4-hydrogen", true).await.unwrap();
    assert_eq!(turn.calls, ["lookup"]);
    assert!(turn.reasoning, "{turn:?}");
    assert_eq!(
        google(&backend, "gemini-4-hydrogen", false)
            .await
            .unwrap()
            .text,
        DEFAULT_REPLY
    );
    assert!(backend
        .recorded_requests()
        .iter()
        .all(|request| request.path == "/v1/interactions:createPerUserQuota"));
}

#[cfg(feature = "provider-clients")]
#[nuclei::test]
async fn the_google_interactions_client_reads_a_model_off_the_plan() {
    let zero_limit = json!({"error": {
        "message": "Rate limit exceeded for model gemini-4-neon (limit: 0 input tokens per minute on Free Tier). Please upgrade your tier at https://aistudio.google.com/rate-limit.",
        "code": "too_many_requests"
    }});
    let backend = ScriptedBackend::builder("model")
        .respond(move |_| Some(StreamResponse::status(429, zero_limit.to_string())))
        .start()
        .unwrap();
    let error = google(&backend, "gemini-4-neon", false).await.unwrap_err();
    assert!(error.contains("is not available"), "{error}");
    assert_eq!(backend.observed_completion_requests(), 1, "not retried");
}

#[nuclei::test]
async fn a_gated_reply_streams_its_chunks_around_the_release() {
    let backend = ScriptedBackend::builder("model")
        .respond(|_| {
            Some(StreamResponse::Stream(
                StreamScript::paused("gate", ["first"]).then(vec![StreamChunk::text(" rest")]),
            ))
        })
        .start()
        .unwrap();
    let call = {
        let endpoint = backend.endpoint().to_owned();
        nuclei::spawn(async move { complete(endpoint, "any").await.text().await.unwrap() })
    };
    backend.wait_for_chunks("gate", 1).await;
    assert_eq!(backend.observed_chunks("gate"), 1);
    backend.release("gate");
    let body = call.join().await.unwrap();
    assert!(body.contains("first") && body.contains(" rest"), "{body}");

    let held = ScriptedBackend::start_with_plans(
        "model",
        vec![StreamPlan::new(
            "gated",
            vec![StreamResponse::text("later").after("open")],
        )],
    )
    .unwrap();
    let call = nuclei::spawn(complete(held.endpoint().to_owned(), "gated"));
    held.wait_for_request("gated").await;
    assert!(!call.is_finished());
    held.release("open");
    assert!(call
        .join()
        .await
        .unwrap()
        .text()
        .await
        .unwrap()
        .contains("later"));
}

#[nuclei::test]
async fn the_models_endpoint_lists_every_model_and_can_be_held() {
    let backend = ScriptedBackend::builder("first")
        .models(&["second"])
        .start()
        .unwrap();
    let models = format!("{}/models", backend.endpoint());
    let listed = net::http::get(&models, gents_store::test_support::test_edge())
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&listed).unwrap(),
        json!({
            "data": [{ "id": "first" }, { "id": "second" }],
            "models": [
                { "model": "first", "name": "first" },
                { "model": "second", "name": "second" },
            ],
        })
    );

    let held = backend.hold_models();
    let probe = nuclei::spawn(net::http::get(
        models.clone(),
        gents_store::test_support::test_edge(),
    ));
    held.entered().await;
    assert!(!probe.is_finished());
    held.release();
    assert!(probe.await.unwrap().status().is_success());
}

#[nuclei::test]
async fn a_disconnect_ends_the_request_without_a_response() {
    let backend = ScriptedBackend::builder("model")
        .respond(|_| Some(StreamResponse::Disconnect))
        .start()
        .unwrap();
    let error = net::http::Client::new(gents_store::test_support::test_edge())
        .post(format!("{}/chat/completions", backend.endpoint()))
        .body(r#"{"stream":true,"messages":[]}"#)
        .send()
        .await
        .expect_err("no response");
    assert!(!error.is_timeout(), "{error}");
}
