use std::sync::{Arc, Mutex};

use futures::StreamExt as _;
use gents_loop::backend_provider::BackendProviderKind;
use gents_loop::completion_retry::CompletionRetryPolicy;
use gents_loop::loop_stream::{
    run_loop_stream, FinishOrIntake, LoopConfig, LoopStreamItem, TaggedMessage,
};
use gents_loop::message::Message;
use gents_loop::openai_responses_wire::ResponsesDialect;
use gents_loop::openai_wire::OpenAiWireApi;
use gents_loop::provider::{ProviderClient as _, ProviderModel};
use gents_loop::provider_input::ProviderInputCounter;
use gents_loop::test_support::owned_loop::{
    test_loop_config, EchoTool, RecordedCall, RecordingHook, ResponsesTool,
};
use gents_loop::tool::ToolDyn;
use serde_json::{json, Value};

use super::openai_chat::OpenAiChatClient;
use super::openai_responses::OpenAiResponsesClient;
use super::provider_http::ProviderHttpClient;
use crate::rendered_request::scope::{arming_sink, test_scope};
use crate::rendered_request::{
    context_for_claimed_request, CaptureScopeKind, RenderedRequestCapturingHttpClient,
};
use crate::test_support::agent_request;
use crate::test_support::scripted_backend::{ScriptedBackend, StreamPlan, StreamResponse};

const MODEL: &str = "test-model";
const PROMPT: &str = "echo";

fn argument_failure_cases() -> Vec<Value> {
    serde_json::from_str(include_str!(
        "../../../gents/tests/fixtures/tool_argument_failure.json"
    ))
    .unwrap()
}

/// A backend answering the loop's calls with `turns`, one each, in order.
fn backend(turns: Vec<String>) -> ScriptedBackend {
    ScriptedBackend::start_with_plans(
        MODEL,
        vec![StreamPlan::new(
            PROMPT,
            turns.into_iter().map(StreamResponse::Events).collect(),
        )],
    )
    .unwrap()
}

fn transport() -> RenderedRequestCapturingHttpClient<ProviderHttpClient> {
    RenderedRequestCapturingHttpClient::new(ProviderHttpClient::default())
}

/// Runs the owned loop over `model` to its end: each tool result its hook
/// was told, and the error the loop ended with.
async fn tool_outcomes<M>(
    model: M,
    tool: Box<dyn ToolDyn>,
    mut config: LoopConfig,
) -> (Vec<String>, Option<String>)
where
    M: ProviderModel,
{
    let hook = RecordingHook::default();
    config.on_rendered_request = Some(arming_sink(CaptureScopeKind::Inference));
    config.provider_call.capture = Some(test_scope(
        context_for_claimed_request(
            &agent_request("req-1"),
            "bafy-request-commit",
            MODEL.to_owned(),
            None,
        ),
        Arc::new(|_| Box::pin(async { Ok(()) })),
    ));
    let stream = run_loop_stream(
        model,
        Some(hook.clone()),
        TaggedMessage::unassociated(Message::user(PROMPT)),
        Vec::new(),
        Arc::new(vec![tool]),
        config,
    );
    futures::pin_mut!(stream);
    let mut accepted_turns = 0;
    let mut final_answers = 0;
    let mut error = None;
    while let Some(item) = stream.next().await {
        let item = match item {
            Ok(item) => item,
            Err(failure) => {
                error = Some(failure.to_string());
                break;
            }
        };
        match item {
            LoopStreamItem::AuthoredInputReady { reply, .. }
            | LoopStreamItem::SteeringBoundary { reply, .. } => {
                reply.send(Ok(Default::default())).unwrap()
            }
            LoopStreamItem::FinishOrIntake { reply, .. } => {
                reply.send(Ok(FinishOrIntake::Finished)).unwrap()
            }
            LoopStreamItem::ProviderTurnReady { .. } => accepted_turns += 1,
            LoopStreamItem::Final { .. } => final_answers += 1,
            _ => {}
        }
    }
    if error.is_some() {
        assert_eq!(accepted_turns, 0);
        assert_eq!(final_answers, 0);
    }
    let outcomes = hook
        .calls()
        .into_iter()
        .filter_map(|call| match call {
            RecordedCall::ToolResult { outcome, .. } => Some(outcome),
            _ => None,
        })
        .collect();
    (outcomes, error)
}

fn tool_turn(reason: Option<&str>) -> String {
    let call = json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call","type":"function","function":{"name":"echo","arguments":"{\"text\":\"unfinished"}}]},"finish_reason":null}]});
    let finish = json!({"choices":[{"delta":{},"finish_reason":reason}]});
    format!("data: {call}\n\ndata: {finish}\n\ndata: [DONE]\n\n")
}

#[nuclei::test]
async fn owned_loop_uses_each_turns_wire_finish_reason_for_tool_errors() {
    let backend = backend(vec![
        tool_turn(Some("length")),
        tool_turn(Some("stop")),
        tool_turn(None),
        "data: {\"choices\":[{\"delta\":{\"content\":\"done\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n".into(),
    ]);
    let model = OpenAiChatClient::new("key", backend.endpoint(), transport())
        .unwrap()
        .completion_model(MODEL);
    let calls = Arc::new(Mutex::new(Vec::new()));
    let tool = EchoTool {
        calls: calls.clone(),
        policy_allows: true,
    };
    let (outcomes, error) = tool_outcomes(model, Box::new(tool), test_loop_config()).await;
    assert!(error.is_none(), "{error:?}");
    let cases = argument_failure_cases();
    for (outcome, termination) in outcomes
        .iter()
        .zip(["token_limit", "completed", "unreported"])
    {
        let case = cases
            .iter()
            .find(|case| {
                case["termination"] == termination && case["arguments"] == "{\"text\":\"unfinished"
            })
            .unwrap();
        assert!(
            outcome.contains(&format!("({})", case["kind"].as_str().unwrap())),
            "{termination}: {outcome}"
        );
    }
    assert_eq!(outcomes.len(), 3);
    assert!(calls.lock().unwrap().is_empty());
    assert_eq!(backend.observed_requests(PROMPT), 4);
}

fn responses_turn(
    kind: &str,
    reason: Option<&str>,
    arguments: Option<&str>,
    item_done: bool,
) -> String {
    let incomplete = kind == "response.incomplete";
    let call = arguments.map(|arguments| {
        json!({
            "type": "function_call",
            "id": "fc_1",
            "call_id": "call_1",
            "name": "echo",
            "arguments": arguments,
            "status": if incomplete {"incomplete"} else {"completed"}
        })
    });
    let mut events = Vec::new();
    if let Some(call) = &call {
        let mut added = call.clone();
        added["arguments"] = json!("");
        added["status"] = json!("in_progress");
        events.push(json!({
            "type": "response.output_item.added",
            "output_index": 0,
            "sequence_number": 1,
            "item": added
        }));
        events.push(json!({
            "type": "response.function_call_arguments.delta",
            "output_index": 0,
            "sequence_number": 2,
            "item_id": "fc_1",
            "delta": arguments.unwrap()
        }));
        if item_done {
            events.push(json!({
                "type": "response.output_item.done",
                "output_index": 0,
                "sequence_number": 3,
                "item": call
            }));
        }
    } else {
        events.push(json!({
            "type": "response.output_text.delta",
            "item_id": "msg_1",
            "output_index": 0,
            "content_index": 0,
            "sequence_number": 1,
            "delta": "done"
        }));
    }
    events.push(json!({
        "type": kind,
        "sequence_number": 4,
        "response": {
            "id": "resp_1",
            "object": "response",
            "created_at": 1,
            "status": if incomplete {"incomplete"} else {"completed"},
            "error": null,
            "incomplete_details": reason.map(|reason| json!({"reason": reason})),
            "instructions": null,
            "max_output_tokens": 20,
            "model": MODEL,
            "output": call.into_iter().collect::<Vec<_>>(),
            "usage": {
                "input_tokens": 10,
                "input_tokens_details": {"cached_tokens": 2},
                "output_tokens": 5,
                "output_tokens_details": {"reasoning_tokens": 1},
                "total_tokens": 15
            }
        }
    }));
    events
        .into_iter()
        .map(|event| format!("data: {event}\n\n"))
        .collect()
}

/// The tool results, the arguments the tool ran with, and the loop's error.
async fn responses_outcomes(turns: Vec<String>) -> (Vec<String>, Vec<String>, Option<String>) {
    let expected_calls = turns.len();
    let backend = backend(turns);
    let model = OpenAiResponsesClient::new(
        "key",
        backend.endpoint(),
        transport(),
        Default::default(),
        ResponsesDialect::OpenAi,
    )
    .unwrap()
    .completion_model(MODEL);
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut config = test_loop_config();
    config.retry_policy = CompletionRetryPolicy::no_retry();
    config.provider_input_counter = Arc::new(ProviderInputCounter::new(
        BackendProviderKind::OpenAiCompatible,
        OpenAiWireApi::Responses,
        MODEL,
    ));
    let (outcomes, error) =
        tool_outcomes(model, Box::new(ResponsesTool(calls.clone())), config).await;
    if error.is_none() {
        assert_eq!(backend.observed_requests(PROMPT), expected_calls);
    }
    let executed = calls.lock().unwrap().clone();
    (outcomes, executed, error)
}

#[nuclei::test]
async fn responses_token_limit_arguments_reach_owned_dispatch() {
    for case in argument_failure_cases()
        .iter()
        .filter(|case| case["termination"] == "token_limit")
    {
        for item_done in [false, true] {
            let (outcomes, calls, error) = responses_outcomes(vec![
                responses_turn(
                    "response.incomplete",
                    Some("max_output_tokens"),
                    case["arguments"].as_str(),
                    item_done,
                ),
                responses_turn("response.completed", None, None, false),
            ])
            .await;
            assert!(error.is_none(), "{case} done={item_done}: {error:?}");
            assert!(calls.is_empty());
            assert_eq!(outcomes.len(), 1);
            assert!(
                outcomes[0].contains(&format!("({})", case["kind"].as_str().unwrap())),
                "{case}: {outcomes:?}"
            );
        }
    }
}

#[nuclei::test]
async fn responses_token_limit_does_not_change_valid_calls_or_later_turns() {
    let (outcomes, calls, error) = responses_outcomes(vec![
        responses_turn(
            "response.incomplete",
            Some("max_output_tokens"),
            Some(r#"{"text":"ok"}"#),
            false,
        ),
        responses_turn(
            "response.completed",
            None,
            Some(r#"{"text":"unfinished"#),
            true,
        ),
        responses_turn("response.completed", None, None, false),
    ])
    .await;
    assert!(error.is_none(), "{error:?}");
    assert_eq!(calls, [r#"{"text":"ok"}"#]);
    assert_eq!(outcomes.len(), 2);
    assert!(outcomes[0].contains("OK"));
    let cases = argument_failure_cases();
    let case = cases
        .iter()
        .find(|case| {
            case["termination"] == "completed" && case["arguments"] == r#"{"text":"unfinished"#
        })
        .unwrap();
    assert!(
        outcomes[1].contains(&format!("({})", case["kind"].as_str().unwrap())),
        "{:?}",
        outcomes
    );
}

#[nuclei::test]
async fn a_codex_stream_is_read_to_its_terminal_event_or_fails() {
    use gents_loop::provider::completion::CompletionRequest;
    use gents_loop::test_support::collect_stream::collect_stream;
    let text = responses_turn("response.completed", None, None, false);
    let cut = text.split_inclusive("\n\n").next().unwrap().to_owned();
    let backend = backend(vec![
        text.replace('\n', "\r\n"),
        responses_turn("response.failed", None, None, false),
        cut,
    ]);
    let model = OpenAiResponsesClient::new(
        "key",
        backend.endpoint(),
        transport(),
        Default::default(),
        ResponsesDialect::ChatGptCodex,
    )
    .unwrap()
    .completion_model(MODEL);
    let request = CompletionRequest::prompt(PROMPT);
    let call = Default::default();
    let whole = collect_stream(&model, &request, &call).await.unwrap();
    assert_eq!(whole.text, "done");
    assert_eq!(whole.end.usage.map(|usage| usage.total_tokens), Some(15));
    for expected in ["failed", "without an explicit protocol terminal event"] {
        let error = collect_stream(&model, &request, &call).await.unwrap_err();
        assert!(error.to_string().contains(expected), "{expected}: {error}");
    }
}
