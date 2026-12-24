//! Premises the Google Interactions wire rests on, checked through the
//! production client against Google's public Interactions API with an API
//! key: the plan's per-user-quota method answers only an approved client.
//! Run with `GEMINI_API_KEY` set and `--ignored`; `GEMINI_LIVE_MODELS`, a
//! comma-separated list, narrows the catalog to the models the key can use
//! (the free tier refuses some and caps each model's daily requests), and its
//! first model runs the tool-call and structured-output turns.

use std::sync::{Arc, Mutex};

use futures::StreamExt as _;
use gents_loop::backend_provider::BackendProviderKind;
use gents_loop::google_interactions_wire::{clamp_thinking_level, GOOGLE_AI_ULTRA_MODELS};
use gents_loop::loop_stream::{
    run_loop_stream, FinishOrIntake, LoopConfig, LoopStreamItem, StructuredOutputConfig,
    TaggedMessage,
};
use gents_loop::message::Message;
use gents_loop::openai_wire::OpenAiWireApi;
use gents_loop::provider::http::HeaderMap;
use gents_loop::provider::ProviderClient as _;
use gents_loop::provider_input::ProviderInputCounter;
use gents_loop::test_support::owned_loop::{test_loop_config, EchoTool};
use gents_loop::tool::ToolDyn;
use serde_json::{json, Value};

use super::google_interactions::{default_backend_endpoint, GoogleInteractionsClient};
use crate::test_support::doubles::GoogleApiKeyTransport;

/// The catalog models `GEMINI_LIVE_MODELS` names, in its order, or the whole
/// catalog, default model first.
fn live_models() -> Vec<&'static str> {
    let catalog = GOOGLE_AI_ULTRA_MODELS.iter().map(|model| model.id);
    match std::env::var("GEMINI_LIVE_MODELS") {
        Ok(list) => list
            .split(',')
            .filter_map(|id| catalog.clone().find(|known| *known == id.trim()))
            .collect(),
        Err(_) => catalog.collect(),
    }
}

fn config(model: &str, effort: &str) -> LoopConfig {
    let mut config = test_loop_config();
    config.provider_input_counter = Arc::new(ProviderInputCounter::new(
        BackendProviderKind::GoogleAiUltra,
        OpenAiWireApi::ChatCompletions,
        model,
    ));
    config.additional_params =
        clamp_thinking_level(model, effort).map(|level| json!({ "thinking_level": level }));
    config
}

/// Runs the owned loop to its end: the final answer, or the error it ended with.
async fn run(
    model: &str,
    prompt: &str,
    tools: Vec<Box<dyn ToolDyn>>,
    config: LoopConfig,
) -> Result<String, String> {
    let key = std::env::var("GEMINI_API_KEY").expect("GEMINI_API_KEY holds a Gemini API key");
    let client = GoogleInteractionsClient::new(
        default_backend_endpoint(),
        GoogleApiKeyTransport::new(&key),
        HeaderMap::new(),
    )
    .expect("the Google client");
    let stream = run_loop_stream(
        client.completion_model(model),
        None::<gents_loop::session_hook::NoopSessionHook>,
        TaggedMessage::unassociated(Message::user(prompt)),
        Vec::new(),
        Arc::new(tools),
        config,
    );
    futures::pin_mut!(stream);
    let mut answer = None;
    while let Some(item) = stream.next().await {
        match item.map_err(|failure| failure.to_string())? {
            LoopStreamItem::AuthoredInputReady { reply, .. }
            | LoopStreamItem::SteeringBoundary { reply, .. } => {
                reply.send(Ok(Default::default())).unwrap()
            }
            LoopStreamItem::FinishOrIntake { reply, .. } => {
                reply.send(Ok(FinishOrIntake::Finished)).unwrap()
            }
            LoopStreamItem::Final { text, .. } => answer = Some(text),
            _ => {}
        }
    }
    answer.ok_or_else(|| "the loop ended without an answer".to_owned())
}

#[nuclei::test]
#[ignore = "calls Google's Interactions API; set GEMINI_API_KEY and pass --ignored"]
async fn every_catalog_model_answers_at_its_lowest_and_highest_thinking_level() {
    for model in live_models() {
        for effort in ["minimal", "max"] {
            let answer = run(
                model,
                "Reply with one word.",
                Vec::new(),
                config(model, effort),
            )
            .await;
            assert!(
                answer.as_ref().is_ok_and(|text| !text.trim().is_empty()),
                "{model} at {effort}: {answer:?}"
            );
        }
    }
}

#[nuclei::test]
#[ignore = "calls Google's Interactions API; set GEMINI_API_KEY and pass --ignored"]
async fn a_tool_call_round_trips_with_its_signed_thoughts() {
    let model = live_models()[0];
    let calls = Arc::new(Mutex::new(Vec::new()));
    let tool = EchoTool {
        calls: calls.clone(),
        policy_allows: true,
    };
    let answer = run(
        model,
        "Call the echo tool once with the text \"ping\", then tell me what it returned.",
        vec![Box::new(tool)],
        config(model, "high"),
    )
    .await;
    assert!(answer.is_ok(), "{answer:?}");
    assert!(
        !calls.lock().unwrap().is_empty(),
        "the model called the tool"
    );
}

#[nuclei::test]
#[ignore = "calls Google's Interactions API; set GEMINI_API_KEY and pass --ignored"]
async fn a_structured_output_turn_answers_in_the_schema() {
    let model = live_models()[0];
    let mut config = config(model, "low");
    config.structured_output = Some(StructuredOutputConfig::with_schema::<Value>(json!({
        "type": "object",
        "properties": { "answer": { "type": "integer" } },
        "required": ["answer"],
    })));
    let answer = run(model, "What is 2 + 3?", Vec::new(), config).await;
    let value: Value =
        serde_json::from_str(answer.as_deref().expect("an answer")).expect("the answer is JSON");
    assert!(value["answer"].is_i64(), "{value}");
}
