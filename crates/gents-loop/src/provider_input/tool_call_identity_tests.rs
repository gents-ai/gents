use super::*;
use gents_protocol::message::{
    AssistantContent, Message, Reasoning, ReasoningContent, Text, ToolCall, ToolFunction,
    ToolResult, ToolResultContent, UserContent,
};
use serde_json::json;

pub(crate) type Identity = (String, Option<String>, Option<String>);

#[derive(Debug, PartialEq)]
pub(crate) struct Observed {
    pub id: String,
    pub call_id: Option<String>,
    pub openai_item_id: Option<String>,
    pub openai_message_id: Option<String>,
}

pub(crate) fn messages(identities: &[Identity], has_reasoning: bool) -> Vec<Message> {
    let mut messages = vec![Message::user("Earlier request")];
    for (index, (id, call_id, message_id)) in identities.iter().enumerate() {
        let mut content = Vec::new();
        if has_reasoning {
            content.push(AssistantContent::Reasoning(Reasoning {
                id: Some(format!("rs_{index}")),
                content: vec![ReasoningContent::Encrypted(format!("sealed-{index}"))],
            }));
        }
        content.push(AssistantContent::Text(Text {
            text: format!("checking-{index}"),
        }));
        content.push(AssistantContent::ToolCall(ToolCall {
            raw_arguments: None,
            id: id.clone(),
            call_id: call_id.clone(),
            function: ToolFunction {
                name: "inspect".into(),
                arguments: json!({"path": format!("file-{index}")}),
            },
            signature: None,
            additional_params: None,
        }));
        messages.push(Message::Assistant {
            request_id: None,
            id: message_id.clone(),
            content,
        });
        messages.push(Message::User {
            content: vec![UserContent::ToolResult(ToolResult {
                id: id.clone(),
                call_id: call_id.clone(),
                content: vec![ToolResultContent::text(format!("result-{index}"))],
            })],
        });
    }
    messages.push(Message::user("Continue this session"));
    messages
}

pub(crate) fn counter(provider: BackendProviderKind) -> ProviderInputCounter {
    ProviderInputCounter::new(provider, OpenAiWireApi::Responses, "test-model")
}

pub(crate) fn body_identities(body: &Value) -> Vec<(Value, Value)> {
    let input = body["input"].as_array().unwrap();
    let calls = input
        .iter()
        .filter(|item| item["type"] == "function_call")
        .collect::<Vec<_>>();
    let results = input
        .iter()
        .filter(|item| item["type"] == "function_call_output")
        .collect::<Vec<_>>();
    assert_eq!(calls.len(), results.len());
    calls
        .iter()
        .zip(results)
        .enumerate()
        .map(|(index, (call, result))| {
            assert_eq!(result["call_id"], call["call_id"]);
            assert_eq!(call["name"], "inspect");
            let args = match &call["arguments"] {
                Value::String(text) => serde_json::from_str::<Value>(text).unwrap(),
                value => value.clone(),
            };
            assert_eq!(args, json!({"path": format!("file-{index}")}));
            assert_eq!(result["output"], format!("result-{index}"));
            (call["id"].clone(), call["call_id"].clone())
        })
        .collect()
}

pub(crate) fn body_assistant_message_ids(body: &Value) -> Vec<Option<String>> {
    body["input"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["type"] == "message" && item["role"] == "assistant")
        .map(|item| item.get("id").and_then(Value::as_str).map(str::to_string))
        .collect()
}

pub(crate) fn observed_identities(openai: &Value, codex: &Value, xai: &Value) -> Vec<Observed> {
    let openai_calls = body_identities(openai);
    assert_eq!(body_identities(codex), openai_calls);
    let xai_calls = body_identities(xai);
    assert_eq!(openai_calls.len(), xai_calls.len());
    let openai_msgs = body_assistant_message_ids(openai);
    let codex_msgs = body_assistant_message_ids(codex);
    assert_eq!(openai_msgs.len(), openai_calls.len());
    assert_eq!(codex_msgs.len(), openai_calls.len());
    openai_calls
        .into_iter()
        .zip(xai_calls)
        .zip(openai_msgs.into_iter().zip(codex_msgs))
        .map(|(((item_id, openai_call_id), (id, call_id)), (openai_msg, codex_msg))| {
            assert_eq!(openai_call_id, call_id);
            match &codex_msg {
                Some(stored) => assert_eq!(openai_msg.as_deref(), Some(stored.as_str())),
                None => assert!(
                    openai_msg
                        .as_deref()
                        .is_some_and(|assigned| assigned.starts_with("msg_gents_")),
                    "OpenAI dialect must assign a synthetic msg_gents_ id when omitted: {openai_msg:?}"
                ),
            }
            Observed {
                id: serde_json::from_value(id).unwrap(),
                call_id: serde_json::from_value(call_id).unwrap(),
                openai_item_id: serde_json::from_value(item_id).unwrap(),
                openai_message_id: codex_msg,
            }
        })
        .collect()
}

fn request(identities: &[Identity], has_reasoning: bool) -> CompletionRequest {
    let mut history = vec![Message::system("System instructions")];
    history.extend(messages(identities, has_reasoning));
    CompletionRequest::from_messages(history)
}

#[test]
fn production_responses_projection_follows_the_lean_tool_identity_model() {
    use gents_lean_vocab::families::provider_tool_identity_projected::{
        HistoryInput, IdentityWire,
    };
    gents_lean_vocab::families::provider_tool_identity_projected::replay(|case: &HistoryInput| {
        let identities = case
            .input
            .iter()
            .map(|wire| {
                (
                    wire.id.clone(),
                    wire.call_id.clone(),
                    wire.message_id.clone(),
                )
            })
            .collect::<Vec<_>>();
        let request = request(&identities, case.has_reasoning);
        let stored = request.clone();
        let bodies = [
            BackendProviderKind::OpenAiCompatible,
            BackendProviderKind::ChatGptCodex,
            BackendProviderKind::XaiGrokOAuth,
        ]
        .map(|provider| {
            let counter = counter(provider);
            let body = counter.project_body(&request).unwrap();
            assert_eq!(counter.project_body(&request).unwrap(), body);
            assert!(counter.estimate_request(&request).unwrap() > 0);
            assert_eq!(request, stored);
            body
        });
        observed_identities(&bodies[0], &bodies[1], &bodies[2])
            .into_iter()
            .zip(&identities)
            .map(|(observed, (_, _, message_id))| IdentityWire {
                id: observed.id,
                call_id: observed.call_id,
                openai_item_id: observed.openai_item_id,
                message_id: message_id.clone(),
                openai_message_id: observed.openai_message_id,
            })
            .collect()
    });
}

/// The identities a profile's wire body threads: a Responses body names each
/// call by its `call_id`; every other wire names it by the stored id alone and
/// leaves the stored `call_id` as it is.
fn wire_identities(
    counter: &ProviderInputCounter,
    identities: &[Identity],
    has_reasoning: bool,
) -> Vec<Identity> {
    let request = request(identities, has_reasoning);
    let body = counter.project_body(&request).unwrap();
    assert_eq!(request, self::request(identities, has_reasoning));
    match counter.profile() {
        ProviderInputProfile::OpenAiResponsesNormalized
        | ProviderInputProfile::ChatGptCodexResponses
        | ProviderInputProfile::XaiResponses => identities
            .iter()
            .zip(body_identities(&body))
            .map(|((id, _, message_id), (_, call_id))| {
                (
                    id.clone(),
                    serde_json::from_value(call_id).unwrap(),
                    message_id.clone(),
                )
            })
            .collect(),
        _ => identities.to_vec(),
    }
}

#[test]
fn production_tool_identity_normalization_follows_the_lean_tool_identity_model() {
    use gents_lean_vocab::families::provider_tool_identity_normalized::{
        HistoryInput, IdentityWire,
    };
    gents_lean_vocab::families::provider_tool_identity_normalized::replay(|case: &HistoryInput| {
        let identities = case
            .input
            .iter()
            .map(|wire| {
                (
                    wire.id.clone(),
                    wire.call_id.clone(),
                    wire.message_id.clone(),
                )
            })
            .collect::<Vec<_>>();
        let counters = if case.responses {
            [
                BackendProviderKind::OpenAiCompatible,
                BackendProviderKind::ChatGptCodex,
                BackendProviderKind::XaiGrokOAuth,
            ]
            .map(counter)
        } else {
            [
                BackendProviderKind::AnthropicApiKey,
                BackendProviderKind::OpenAiCompatible,
                BackendProviderKind::OpenRouter,
            ]
            .map(|provider| {
                ProviderInputCounter::new(provider, OpenAiWireApi::ChatCompletions, "test-model")
            })
        };
        let observed = counters
            .iter()
            .map(|counter| {
                let normalized = wire_identities(counter, &identities, case.has_reasoning);
                assert_eq!(
                    counter
                        .project_body(&request(&normalized, case.has_reasoning))
                        .unwrap(),
                    counter
                        .project_body(&request(&identities, case.has_reasoning))
                        .unwrap(),
                    "{:?}",
                    counter.profile()
                );
                assert_eq!(
                    wire_identities(counter, &normalized, case.has_reasoning),
                    normalized
                );
                normalized
            })
            .collect::<Vec<_>>();
        assert!(observed.windows(2).all(|pair| pair[0] == pair[1]));
        observed[0]
            .iter()
            .map(|(id, call_id, message_id)| IdentityWire {
                id: id.clone(),
                call_id: call_id.clone(),
                openai_item_id: crate::openai_responses_wire::openai_function_call_item_id(
                    id,
                    case.has_reasoning,
                )
                .map(str::to_string),
                message_id: message_id.clone(),
                openai_message_id: crate::openai_responses_wire::openai_assistant_message_id(
                    message_id.as_deref(),
                    case.has_reasoning,
                )
                .map(str::to_string),
            })
            .collect()
    });
}
