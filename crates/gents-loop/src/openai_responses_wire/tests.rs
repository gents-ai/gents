use serde_json::json;

use super::ResponsesStream;
use crate::provider::sse::replay::{body, items, trace};
use crate::provider::streaming::RawStreamingChoice;

async fn responses(events: &[serde_json::Value]) -> Vec<String> {
    let stream = body(events);
    let whole = trace(&items(&stream, stream.len(), ResponsesStream::default()).await);
    for chunk in [1, 7, 64] {
        assert_eq!(
            trace(&items(&stream, chunk, ResponsesStream::default()).await),
            whole,
            "a {chunk}-byte delivery reads the same response"
        );
    }
    whole
}

fn function_call(arguments: &str) -> serde_json::Value {
    json!({
        "type": "function_call", "id": "fc_1", "call_id": "call_1",
        "name": "lookup", "arguments": arguments,
    })
}

fn completed() -> serde_json::Value {
    json!({ "type": "response.completed", "response": { "usage": {
        "input_tokens": 40, "output_tokens": 12, "total_tokens": 52,
        "input_tokens_details": { "cached_tokens": 30 },
        "output_tokens_details": { "reasoning_tokens": 5 }
    } } })
}

#[nuclei::test]
async fn tool_call_deltas_share_one_call_yielded_after_everything_said() {
    let events = [
        json!({ "type": "response.created", "response": {} }),
        json!({ "type": "response.output_item.added", "item": function_call("") }),
        json!({ "type": "response.function_call_arguments.delta", "item_id": "fc_1", "delta": "{\"key\":" }),
        json!({ "type": "response.function_call_arguments.delta", "item_id": "fc_1", "delta": "\"a\"}" }),
        json!({ "type": "response.output_item.done", "item": function_call("{\"key\":\"a\"}") }),
        json!({ "type": "response.output_text.delta", "item_id": "msg_1", "delta": "Looking " }),
        json!({ "type": "response.output_text.delta", "item_id": "msg_1", "delta": "it up." }),
        json!({ "type": "response.output_item.done", "item": { "type": "message", "id": "msg_1" } }),
        completed(),
    ];
    assert_eq!(
        responses(&events).await,
        [
            "name fc_1 lookup",
            "arguments fc_1 {\"key\":",
            "arguments fc_1 \"a\"}",
            "text Looking ",
            "text it up.",
            "message msg_1",
            "call fc_1 Some(\"call_1\") lookup {\"key\":\"a\"} raw=Some(\"{\\\"key\\\":\\\"a\\\"}\") signature=None",
            "end in=Some(40) out=Some(12) cached=Reported(30) reasoning=Some(5) charged=Some(52)",
        ]
    );
    let read = items(&body(&events), 13, ResponsesStream::default()).await;
    let internal: Vec<&str> = read
        .iter()
        .filter_map(|item| match item {
            Ok(RawStreamingChoice::ToolCallDelta {
                internal_call_id, ..
            }) => Some(internal_call_id.as_str()),
            Ok(RawStreamingChoice::ToolCall(call)) => Some(call.internal_call_id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(internal.len(), 4);
    assert!(
        internal.iter().all(|id| *id == internal[0]),
        "the deltas and the call they build carry one internal id: {internal:?}"
    );
}

#[nuclei::test]
async fn reasoning_streams_as_plaintext_deltas_then_its_summary_and_encrypted_content() {
    let read = responses(&[
        json!({ "type": "response.reasoning_summary_text.delta", "item_id": "rs_1", "delta": "Weighing " }),
        json!({ "type": "response.reasoning_summary_text.delta", "item_id": "rs_1", "delta": "options." }),
        json!({ "type": "response.reasoning_text.delta", "item_id": "rs_1", "delta": "raw thought" }),
        json!({ "type": "response.output_item.done", "item": {
            "type": "reasoning", "id": "rs_1",
            "summary": [{ "type": "summary_text", "text": "Weighing options." }],
            "encrypted_content": "gAAAA-opaque",
        } }),
        json!({ "type": "response.output_item.done", "item": {
            "type": "reasoning", "id": "rs_2", "summary": [], "encrypted_content": "gAAAA-only",
        } }),
        json!({ "type": "response.output_text.delta", "delta": "Answer." }),
        completed(),
    ])
    .await;
    assert_eq!(
        read,
        [
            "thinking None Weighing ",
            "thinking None options.",
            "thinking Some(\"rs_1\") raw thought",
            "reasoning Some(\"rs_1\") Summary(\"Weighing options.\")",
            "reasoning Some(\"rs_1\") Encrypted(\"gAAAA-opaque\")",
            "reasoning Some(\"rs_2\") Encrypted(\"gAAAA-only\")",
            "text Answer.",
            "end in=Some(40) out=Some(12) cached=Reported(30) reasoning=Some(5) charged=Some(52)",
        ]
    );
}

#[nuclei::test]
async fn usage_without_cache_details_is_unreported_and_absent_usage_charges_nothing() {
    let unreported = responses(&[
        json!({ "type": "response.output_text.delta", "delta": "Hi" }),
        json!({ "type": "response.completed", "response": { "usage": {
            "input_tokens": 3, "output_tokens": 1, "total_tokens": 4,
            "output_tokens_details": { "reasoning_tokens": 0 }
        } } }),
    ])
    .await;
    assert_eq!(
        unreported,
        [
            "text Hi",
            "end in=Some(3) out=Some(1) cached=Unreported reasoning=Some(0) charged=Some(4)",
        ]
    );
    let absent = responses(&[
        json!({ "type": "response.output_text.delta", "delta": "Hi" }),
        json!({ "type": "response.completed", "response": { "usage": null } }),
    ])
    .await;
    assert_eq!(
        absent,
        [
            "text Hi",
            "end in=None out=None cached=NotAvailable reasoning=None charged=None",
        ]
    );
}

#[nuclei::test]
async fn failed_and_error_frames_fail_the_response_with_the_provider_wording() {
    let failed = responses(&[
        json!({ "type": "response.output_text.delta", "delta": "partial" }),
        json!({ "type": "response.failed", "response": { "error": {
            "code": "server_error", "message": "The model overloaded"
        } } }),
        json!({ "type": "response.output_text.delta", "delta": "never read" }),
    ])
    .await;
    assert_eq!(
        failed,
        [
            "text partial",
            "error ProviderError: server_error: The model overloaded"
        ]
    );
    let error = responses(&[json!({
        "type": "error", "code": "rate_limit_exceeded", "message": "Slow down"
    })])
    .await;
    assert_eq!(
        error,
        ["error ProviderError: rate_limit_exceeded: Slow down"]
    );
    let unnamed = responses(&[json!({ "type": "response.failed", "response": {} })]).await;
    assert_eq!(
        unnamed,
        ["error ProviderError: OpenAI response stream returned a failed response"]
    );
}

#[nuclei::test]
async fn a_response_cut_at_its_output_limit_keeps_its_usage_and_finished_calls() {
    let cut = responses(&[
        json!({ "type": "response.output_text.delta", "delta": "partial" }),
        json!({ "type": "response.output_item.done", "item": function_call("{\"key\":\"a\"}") }),
        json!({ "type": "response.incomplete", "response": {
            "incomplete_details": { "reason": "max_output_tokens" },
            "output": [
                function_call("{\"key\":\"a\"}"),
                { "type": "function_call", "id": "fc_2", "call_id": "call_2", "name": "list", "arguments": "{\"cut" },
            ],
            "usage": { "input_tokens": 9, "output_tokens": 64, "total_tokens": 73,
                       "input_tokens_details": { "cached_tokens": 0 },
                       "output_tokens_details": { "reasoning_tokens": 0 } },
        } }),
        json!({ "type": "response.output_text.delta", "delta": "never read" }),
    ])
    .await;
    assert_eq!(
        cut,
        [
            "text partial",
            "call fc_1 Some(\"call_1\") lookup {\"key\":\"a\"} raw=Some(\"{\\\"key\\\":\\\"a\\\"}\") signature=None",
            "call fc_2 Some(\"call_2\") list \"{\\\"cut\" raw=Some(\"{\\\"cut\") signature=None",
            "end in=Some(9) out=Some(64) cached=Reported(0) reasoning=Some(0) charged=Some(73)",
        ]
    );
    let filtered = responses(&[json!({ "type": "response.incomplete", "response": {
        "incomplete_details": { "reason": "content_filter" }
    } })])
    .await;
    assert_eq!(
        filtered,
        ["error ProviderError: OpenAI response stream was incomplete: content_filter"]
    );
}

#[nuclei::test]
async fn a_partial_call_at_the_output_limit_keeps_its_streamed_arguments() {
    let read = responses(&[
        json!({ "type": "response.output_item.added", "item": function_call("") }),
        json!({ "type": "response.function_call_arguments.delta", "item_id": "fc_1", "delta": "{\"key\":" }),
        json!({ "type": "response.function_call_arguments.delta", "item_id": "fc_1", "delta": "\"cut" }),
        json!({ "type": "response.incomplete", "response": {
            "incomplete_details": { "reason": "max_output_tokens" },
            "output": [],
        } }),
    ])
    .await;
    assert_eq!(
        read,
        [
            "name fc_1 lookup",
            "arguments fc_1 {\"key\":",
            "arguments fc_1 \"cut",
            "call fc_1 Some(\"call_1\") lookup \"{\\\"key\\\":\\\"cut\" raw=Some(\"{\\\"key\\\":\\\"cut\") signature=None",
            "end in=None out=None cached=NotAvailable reasoning=None charged=None",
        ]
    );
}

#[nuclei::test]
async fn unfinished_calls_with_whitespace_or_valid_json_are_not_emitted_at_output_limit() {
    for delta in ["   ", "{\"key\":\"ok\"}"] {
        let read = responses(&[
            json!({ "type": "response.output_item.added", "item": function_call("") }),
            json!({ "type": "response.function_call_arguments.delta", "item_id": "fc_1", "delta": delta }),
            json!({ "type": "response.incomplete", "response": {
                "incomplete_details": { "reason": "max_output_tokens" },
                "output": [],
            } }),
        ])
        .await;
        assert!(
            !read.iter().any(|entry| entry.starts_with("call ")),
            "unfinished call with delta {delta:?} must not be emitted as executable ToolCall: {read:?}"
        );
    }
}

const UNTERMINATED: &str =
    "error ResponseError: provider stream ended without an explicit protocol terminal event";

#[nuclei::test]
async fn an_event_that_is_not_json_or_a_body_without_a_terminal_event_fails_the_response() {
    let unreadable = body(&[json!({ "type": "response.output_text.delta", "delta": "partial" })])
        + "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"lo\n\n"
        + &body(&[completed()]);
    let read = trace(&items(&unreadable, 9, ResponsesStream::default()).await);
    assert_eq!(read.len(), 2, "{read:?}");
    assert_eq!(read[0], "text partial");
    assert!(
        read[1].starts_with("error ResponseError: provider stream event is not JSON: "),
        "{read:?}"
    );

    let cut = responses(&[
        json!({ "type": "response.output_item.added", "item": function_call("") }),
        json!({ "type": "response.function_call_arguments.delta", "item_id": "fc_1", "delta": "{\"key\":" }),
        json!({ "type": "response.output_item.done", "item": function_call("{\"key\":\"a\"}") }),
        json!({ "type": "response.output_text.delta", "delta": "partial" }),
    ])
    .await;
    assert_eq!(
        cut,
        [
            "name fc_1 lookup",
            "arguments fc_1 {\"key\":",
            "text partial",
            UNTERMINATED,
        ],
        "a call of a response that never ended is never dispatched"
    );
}

#[nuclei::test]
async fn the_response_ends_at_its_terminal_event_on_a_connection_the_server_keeps_open() {
    use crate::provider::sse::replay::kept_alive;
    let text = json!({ "type": "response.output_text.delta", "delta": "Hi" });
    assert!(kept_alive(
        &body(std::slice::from_ref(&text)),
        ResponsesStream::default()
    )
    .is_none());
    let end = "end in=Some(40) out=Some(12) cached=Reported(30) reasoning=Some(5) charged=Some(52)";
    let mut incomplete = completed();
    incomplete["type"] = json!("response.incomplete");
    incomplete["response"]["incomplete_details"] = json!({ "reason": "max_output_tokens" });
    for terminal in [completed(), incomplete] {
        let read = kept_alive(&body(&[text.clone(), terminal]), ResponsesStream::default())
            .expect("nothing is awaited after the terminal event");
        assert_eq!(trace(&read), ["text Hi", end]);
    }
    let failed =
        json!({ "type": "response.failed", "response": { "error": { "message": "boom" } } });
    let read = kept_alive(&body(&[text, failed]), ResponsesStream::default())
        .expect("nothing is awaited after a failure");
    assert_eq!(trace(&read), ["text Hi", "error ProviderError: boom"]);
}

#[nuclei::test]
async fn each_finished_call_is_yielded_once_in_the_order_of_the_output() {
    let call = |id: &str, arguments: &str| {
        json!({
            "type": "function_call", "id": id, "call_id": format!("call_{id}"),
            "name": "lookup", "arguments": arguments,
        })
    };
    let mut terminal = completed();
    terminal["response"]["output"] = json!([
        call("fc_0", "{\"n\":0}"),
        call("fc_1", "{\"n\":1}"),
        { "type": "message", "id": "msg_1" },
        call("fc_2", "{\"n\":2}"),
    ]);
    let read = responses(&[
        json!({ "type": "response.output_item.added", "item": call("fc_2", "") }),
        json!({ "type": "response.function_call_arguments.delta", "item_id": "fc_2", "delta": "{\"n\":2}" }),
        json!({ "type": "response.function_call_arguments.done", "item_id": "fc_2", "arguments": "{\"n\":2}" }),
        json!({ "type": "response.output_item.added", "item": call("fc_1", "") }),
        json!({ "type": "response.function_call_arguments.done", "item_id": "fc_1", "arguments": "{\"n\":1}" }),
        json!({ "type": "response.output_item.done", "item": call("fc_1", "{\"n\":1}") }),
        terminal,
    ])
    .await;
    let calls: Vec<&String> = read
        .iter()
        .filter(|line| line.starts_with("call "))
        .collect();
    assert_eq!(
        calls,
        [
            "call fc_0 Some(\"call_fc_0\") lookup {\"n\":0} raw=Some(\"{\\\"n\\\":0}\") signature=None",
            "call fc_1 Some(\"call_fc_1\") lookup {\"n\":1} raw=Some(\"{\\\"n\\\":1}\") signature=None",
            "call fc_2 Some(\"call_fc_2\") lookup {\"n\":2} raw=Some(\"{\\\"n\\\":2}\") signature=None",
        ]
    );
}

#[nuclei::test]
async fn a_call_finished_only_by_its_arguments_event_is_a_call() {
    let read = responses(&[
        json!({ "type": "response.output_item.added", "item": function_call("") }),
        json!({ "type": "response.function_call_arguments.done", "item_id": "fc_1", "arguments": "{\"key\":\"a\"}" }),
        json!({ "type": "response.output_item.added", "item": {
            "type": "function_call", "id": "fc_open", "call_id": "call_open", "name": "lookup", "arguments": "",
        } }),
        completed(),
    ])
    .await;
    assert_eq!(
        read,
        [
            "name fc_1 lookup",
            "name fc_open lookup",
            "call fc_1 Some(\"call_1\") lookup {\"key\":\"a\"} raw=Some(\"{\\\"key\\\":\\\"a\\\"}\") signature=None",
            "end in=Some(40) out=Some(12) cached=Reported(30) reasoning=Some(5) charged=Some(52)",
        ],
        "a call whose item never finished is not a call"
    );
}

#[nuclei::test]
async fn a_call_finished_by_its_argument_text_takes_what_it_lacks_from_the_terminal_output() {
    let mut terminal = completed();
    terminal["response"]["output"] = json!([
        { "type": "function_call", "id": "fc_2", "call_id": "call_2", "name": "list", "arguments": "{\"stale\":true}" },
        { "type": "message", "id": "msg_1" },
        function_call("{\"key\":\"a\"}"),
    ]);
    let events = [
        json!({ "type": "response.output_item.done", "item": function_call("{\"key\":\"a\"}") }),
        json!({ "type": "response.function_call_arguments.delta", "item_id": "fc_2", "delta": "{\"n\":2}" }),
        json!({ "type": "response.function_call_arguments.done", "item_id": "fc_2", "arguments": "{\"n\":2}" }),
        terminal,
    ];
    assert_eq!(
        responses(&events).await,
        [
            "arguments fc_2 {\"n\":2}",
            "call fc_2 Some(\"call_2\") list {\"n\":2} raw=Some(\"{\\\"n\\\":2}\") signature=None",
            "call fc_1 Some(\"call_1\") lookup {\"key\":\"a\"} raw=Some(\"{\\\"key\\\":\\\"a\\\"}\") signature=None",
            "end in=Some(40) out=Some(12) cached=Reported(30) reasoning=Some(5) charged=Some(52)",
        ],
        "the call keeps its own arguments and the output's name, call id and order"
    );
}

#[nuclei::test]
async fn a_finished_call_without_its_name_fails_the_response() {
    let events = [
        json!({ "type": "response.output_text.delta", "delta": "partial" }),
        json!({ "type": "response.function_call_arguments.done", "item_id": "fc_9", "arguments": "{}" }),
        completed(),
    ];
    assert_eq!(
        responses(&events).await,
        [
            "text partial",
            "error ResponseError: OpenAI Responses function call finished without its `name`",
        ]
    );
}

#[nuclei::test]
async fn a_failure_without_a_message_is_reported_by_its_code_or_type() {
    for (event, expected) in [
        (
            json!({ "type": "error", "code": "rate_limit_exceeded" }),
            "error ProviderError: rate_limit_exceeded",
        ),
        (
            json!({ "type": "error", "error": { "type": "overloaded_error" } }),
            "error ProviderError: overloaded_error",
        ),
        (
            json!({ "type": "response.failed", "response": { "error": { "code": "server_error" } } }),
            "error ProviderError: server_error",
        ),
        (
            json!({ "type": "response.failed", "response": { "error": null } }),
            "error ProviderError: OpenAI response stream returned a failed response",
        ),
        (
            json!({ "type": "error" }),
            "error ProviderError: OpenAI response stream returned a failed response",
        ),
    ] {
        assert_eq!(responses(&[event]).await, [expected]);
    }
}

mod request {
    use gents_protocol::message::{
        AssistantContent, Message, Reasoning, ReasoningContent, Text, ToolCall, ToolFunction,
        ToolResult, ToolResultContent, UserContent,
    };
    use serde_json::json;

    use crate::openai_responses_wire::{request_body, ResponsesDialect};
    use crate::provider::completion::CompletionRequest;
    use crate::provider::wire::WireError;
    use crate::ToolChoice;

    fn text(text: &str) -> Text {
        Text { text: text.into() }
    }

    #[test]
    fn reasoning_that_is_not_an_object_is_refused_and_a_summary_alone_gains_no_effort() {
        let mut request = CompletionRequest::prompt("hi");
        for reasoning in [json!("high"), json!(true), json!(["high"]), json!(3)] {
            request.additional_params = Some(json!({ "reasoning": reasoning }));
            assert_eq!(
                request_body("m", &request, ResponsesDialect::OpenAi),
                Err(WireError::ResponsesReasoning),
                "{reasoning}"
            );
        }
        for (reasoning, sent) in [
            (
                json!({ "summary": "auto" }),
                Some(json!({ "summary": "auto" })),
            ),
            (
                json!({ "summary": "auto", "effort": "low", "other": 1 }),
                Some(json!({ "effort": "low", "summary": "auto" })),
            ),
            (json!({ "effort": null, "summary": null }), Some(json!({}))),
            (json!(null), None),
        ] {
            request.additional_params = Some(json!({ "reasoning": reasoning }));
            let body = request_body("m", &request, ResponsesDialect::OpenAi).unwrap();
            assert_eq!(body.get("reasoning"), sent.as_ref(), "{reasoning}");
        }
    }

    #[test]
    fn a_named_tool_choice_names_one_function() {
        let mut request = CompletionRequest::prompt("hi");
        request.tool_choice = Some(ToolChoice::Specific("lookup".into()));
        assert_eq!(
            request_body("m", &request, ResponsesDialect::OpenAi).unwrap()["tool_choice"],
            json!({ "type": "function", "name": "lookup" })
        );
    }

    #[test]
    fn multipart_history_keeps_one_message_per_id_and_one_output_per_call() {
        let result = |id: &str, parts: &[&str]| {
            UserContent::ToolResult(ToolResult {
                id: id.into(),
                call_id: None,
                content: parts
                    .iter()
                    .map(|part| ToolResultContent::Text(text(part)))
                    .collect(),
            })
        };
        let call = |id: &str| {
            AssistantContent::ToolCall(ToolCall::new(
                id.into(),
                ToolFunction::new("lookup".into(), json!({})),
            ))
        };
        let request = CompletionRequest::from_messages(vec![
            Message::Assistant {
                id: Some("msg_1".into()),
                request_id: None,
                content: vec![
                    AssistantContent::Text(text("First.")),
                    call("call_a"),
                    AssistantContent::Text(text("Second.")),
                    call("call_b"),
                ],
            },
            Message::User {
                content: vec![result("call_a", &["one", "two"]), result("call_b", &[])],
            },
        ]);
        let body = request_body("m", &request, ResponsesDialect::Xai).unwrap();
        assert_eq!(
            body["input"],
            json!([
                { "type": "message", "role": "assistant", "id": "msg_1", "status": "completed", "content": [
                    { "type": "output_text", "text": "First." },
                    { "type": "output_text", "text": "Second." },
                ] },
                { "type": "function_call", "id": "call_a", "call_id": "call_a", "name": "lookup", "arguments": "{}", "status": "completed" },
                { "type": "function_call", "id": "call_b", "call_id": "call_b", "name": "lookup", "arguments": "{}", "status": "completed" },
                { "type": "function_call_output", "call_id": "call_a", "output": "one\ntwo", "status": "completed" },
                { "type": "function_call_output", "call_id": "call_b", "output": "", "status": "completed" },
            ])
        );
    }

    #[test]
    fn openai_and_codex_omit_provider_item_ids_when_reasoning_is_absent_and_preserve_when_paired() {
        let tool_call = AssistantContent::ToolCall(ToolCall {
            id: "fc_011d".into(),
            call_id: Some("call_011d".into()),
            raw_arguments: None,
            function: ToolFunction::new("lookup".into(), json!({"q": "x"})),
            signature: None,
            additional_params: None,
        });
        let tool_result = Message::User {
            content: vec![UserContent::ToolResult(ToolResult {
                id: "fc_011d".into(),
                call_id: Some("call_011d".into()),
                content: vec![ToolResultContent::Text(text("ok"))],
            })],
        };
        let without_reasoning = CompletionRequest::from_messages(vec![
            Message::user("hi"),
            Message::Assistant {
                id: Some("msg_0801".into()),
                request_id: None,
                content: vec![AssistantContent::Text(text("checking")), tool_call.clone()],
            },
            tool_result.clone(),
        ]);

        let openai_unpaired = request_body(
            "gpt-6.3-astra",
            &without_reasoning,
            ResponsesDialect::OpenAi,
        )
        .unwrap();
        let input = openai_unpaired["input"].as_array().unwrap();
        assert_eq!(input[1]["type"], "message");
        assert_eq!(input[1]["id"], "msg_gents_1");
        assert_eq!(input[2]["type"], "function_call");
        assert!(input[2].get("id").is_none(), "{openai_unpaired}");
        assert_eq!(input[2]["call_id"], "call_011d");

        let codex_unpaired = request_body(
            "gpt-6.3-astra",
            &without_reasoning,
            ResponsesDialect::ChatGptCodex,
        )
        .unwrap();
        let input = codex_unpaired["input"].as_array().unwrap();
        assert_eq!(input[1]["type"], "message");
        assert!(input[1].get("id").is_none(), "{codex_unpaired}");
        assert_eq!(input[2]["type"], "function_call");
        assert!(input[2].get("id").is_none(), "{codex_unpaired}");
        assert_eq!(input[2]["call_id"], "call_011d");

        let with_reasoning = CompletionRequest::from_messages(vec![
            Message::user("hi"),
            Message::Assistant {
                id: Some("msg_0801".into()),
                request_id: None,
                content: vec![
                    AssistantContent::Reasoning(Reasoning {
                        id: Some("rs_0801".into()),
                        content: vec![ReasoningContent::Encrypted("sealed-1".into())],
                    }),
                    AssistantContent::Text(text("checking")),
                    tool_call,
                ],
            },
            tool_result,
        ]);

        for dialect in [ResponsesDialect::OpenAi, ResponsesDialect::ChatGptCodex] {
            let body = request_body("gpt-6.3-astra", &with_reasoning, dialect).unwrap();
            let input = body["input"].as_array().unwrap();
            assert_eq!(input[1]["type"], "reasoning");
            assert_eq!(input[1]["id"], "rs_0801");
            assert_eq!(input[2]["type"], "message");
            assert_eq!(input[2]["id"], "msg_0801", "{dialect:?}: {body}");
            assert_eq!(input[3]["type"], "function_call");
            assert_eq!(input[3]["id"], "fc_011d", "{dialect:?}: {body}");
            assert_eq!(input[3]["call_id"], "call_011d");
        }
    }

    #[test]
    fn prompt_cache_key_is_left_alone_up_to_64_chars_and_hashed_when_longer() {
        for key in ["", "session-1", &"a".repeat(63), &"b".repeat(64)] {
            let mut request = CompletionRequest::prompt("hi");
            request.additional_params = Some(json!({ "prompt_cache_key": key }));
            let body = request_body("gpt-6.3-astra", &request, ResponsesDialect::OpenAi).unwrap();
            assert_eq!(body["prompt_cache_key"], key);
        }

        let long_trigger_session = format!(
            "trigger-session:56:did:key:z6MkpTHR8VNsBxYAAWHut2Geadd9jSwuBV8xRoAnwWsdvktH:schedule:{}",
            "x".repeat(110)
        );
        assert!(long_trigger_session.len() > 64);
        let mut request = CompletionRequest::prompt("hi");
        request.additional_params = Some(json!({ "prompt_cache_key": long_trigger_session }));
        for dialect in [ResponsesDialect::OpenAi, ResponsesDialect::ChatGptCodex] {
            let body = request_body("gpt-6.3-astra", &request, dialect).unwrap();
            let shortened = body["prompt_cache_key"].as_str().unwrap();
            assert_eq!(shortened.len(), 64, "{dialect:?}");
            assert!(
                shortened
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
                "{dialect:?}: {shortened}"
            );
            let body_again = request_body("gpt-6.3-astra", &request, dialect).unwrap();
            assert_eq!(body_again["prompt_cache_key"], shortened);
        }

        let xai_body = request_body("grok-4.7", &request, ResponsesDialect::Xai).unwrap();
        assert_eq!(xai_body["prompt_cache_key"], long_trigger_session);

        let body = request_body("gpt-6.3-astra", &request, ResponsesDialect::OpenAi).unwrap();
        let shortened = body["prompt_cache_key"].as_str().unwrap().to_owned();

        request.additional_params = Some(json!({ "prompt_cache_key": shortened }));
        let idempotent = request_body("gpt-6.3-astra", &request, ResponsesDialect::OpenAi).unwrap();
        assert_eq!(idempotent["prompt_cache_key"], shortened);

        request.additional_params = Some(json!({ "prompt_cache_key": "a".repeat(65) }));
        let other = request_body("gpt-6.3-astra", &request, ResponsesDialect::OpenAi).unwrap();
        assert_eq!(other["prompt_cache_key"].as_str().unwrap().len(), 64);
        assert_ne!(other["prompt_cache_key"], shortened);
    }
}
