use serde_json::json;

use super::ChatStream;
use crate::provider::sse::replay::{body, items, trace};

fn delta(delta: serde_json::Value, finish: Option<&str>) -> serde_json::Value {
    json!({ "choices": [{ "index": 0, "delta": delta, "finish_reason": finish }] })
}

fn call(index: u64, id: Option<&str>, name: Option<&str>, arguments: &str) -> serde_json::Value {
    json!({ "index": index, "id": id, "function": { "name": name, "arguments": arguments } })
}

async fn chat(events: &[serde_json::Value], done: bool) -> Vec<String> {
    let mut stream = body(events);
    if done {
        stream.push_str("data: [DONE]\n\n");
    }
    let whole = trace(&items(&stream, stream.len(), ChatStream::default()).await);
    for chunk in [1, 7, 64] {
        assert_eq!(
            trace(&items(&stream, chunk, ChatStream::default()).await),
            whole,
            "a {chunk}-byte delivery reads the same response"
        );
    }
    whole
}

#[nuclei::test]
async fn tool_call_deltas_are_reassembled_per_index() {
    let read = chat(
        &[
            delta(json!({ "content": "Looking." }), None),
            delta(
                json!({ "tool_calls": [call(0, Some("call_a"), Some("lookup"), "")] }),
                None,
            ),
            delta(
                json!({ "tool_calls": [
                    call(0, None, None, "{\"key\":"),
                    call(1, Some("call_b"), Some("list"), "{}"),
                ] }),
                None,
            ),
            delta(
                json!({ "tool_calls": [call(0, None, None, "\"a b\"}")] }),
                None,
            ),
            delta(json!({}), Some("tool_calls")),
            json!({ "choices": [], "usage": {
                "prompt_tokens": 12, "completion_tokens": 7, "total_tokens": 19
            } }),
        ],
        true,
    )
    .await;
    assert_eq!(
        read,
        [
            "text Looking.",
            "name call_a lookup",
            "arguments call_a {\"key\":",
            "name call_b list",
            "arguments call_b {}",
            "arguments call_a \"a b\"}",
            "call call_a None lookup {\"key\":\"a b\"} raw=Some(\"{\\\"key\\\":\\\"a b\\\"}\") signature=None",
            "call call_b None list {} raw=Some(\"{}\") signature=None",
            "end in=Some(12) out=Some(7) cached=NotAvailable reasoning=None charged=Some(19)",
        ]
    );
}

#[nuclei::test]
async fn a_gateway_reusing_one_index_starts_each_call_with_a_new_id_and_name() {
    let read = chat(
        &[
            delta(
                json!({ "tool_calls": [call(0, Some("call_a"), Some("first"), "{\"n\":1}")] }),
                None,
            ),
            delta(
                json!({ "tool_calls": [call(0, Some("call_b"), Some("second"), "{\"n\":2}")] }),
                None,
            ),
            delta(json!({}), Some("tool_calls")),
        ],
        true,
    )
    .await;
    assert_eq!(
        read,
        [
            "name call_a first",
            "arguments call_a {\"n\":1}",
            "name call_b second",
            "arguments call_b {\"n\":2}",
            "call call_a None first {\"n\":1} raw=Some(\"{\\\"n\\\":1}\") signature=None",
            "call call_b None second {\"n\":2} raw=Some(\"{\\\"n\\\":2}\") signature=None",
            "end in=None out=None cached=NotAvailable reasoning=None charged=None",
        ]
    );
}

#[nuclei::test]
async fn deepseek_cache_hits_survive_without_nested_chat_usage_details() {
    use crate::provider::streaming::RawStreamingChoice;
    use gents_protocol::usage::TokenUsageSummary;

    for hits in [0, 8] {
        let stream = body(&[json!({
            "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}],
            "usage": {
                "prompt_tokens": 32,
                "completion_tokens": 9,
                "total_tokens": 41,
                "prompt_cache_hit_tokens": hits,
                "prompt_cache_miss_tokens": 32 - hits
            }
        })]);
        let read = items(&stream, 7, ChatStream::default()).await;
        let [Ok(RawStreamingChoice::FinalResponse(end))] = read.as_slice() else {
            panic!("expected a final Chat Completions response");
        };
        assert_eq!(end.token_usage.cached_input_tokens, Some(hits));
        let summary = TokenUsageSummary::from_observations([end.token_usage]).unwrap();
        assert_eq!(summary.fresh_input(), Some(32 - hits));
        assert_eq!(summary.charged_total(), Some(41));
    }
}

#[nuclei::test]
async fn plaintext_reasoning_is_read_from_either_field_ahead_of_the_text() {
    let read = chat(
        &[
            delta(json!({ "reasoning_content": "First, " }), None),
            delta(json!({ "reasoning": "then.", "content": "" }), None),
            delta(json!({ "content": "Done" }), Some("stop")),
            json!({ "choices": [], "usage": {
                "prompt_tokens": 32, "completion_tokens": 9, "total_tokens": 41,
                "prompt_tokens_details": { "cached_tokens": 8 },
                "completion_tokens_details": { "reasoning_tokens": 4 }
            } }),
        ],
        true,
    )
    .await;
    assert_eq!(
        read,
        [
            "thinking None First, ",
            "thinking None then.",
            "text Done",
            "end in=Some(32) out=Some(9) cached=NotAvailable reasoning=Some(4) charged=Some(41)",
        ]
    );
}

const UNTERMINATED: &str =
    "error ResponseError: provider stream ended without an explicit protocol terminal event";

#[nuclei::test]
async fn an_error_frame_fails_the_response_with_the_status_it_names() {
    let mut stream = String::from(": keep-alive\n\n");
    stream.push_str(&body(&[
        delta(json!({ "content": "partial" }), None),
        json!({ "error": { "code": 429, "message": "rate limited" } }),
        delta(json!({ "content": "never read" }), None),
    ]));
    let read = items(&stream, 5, ChatStream::default()).await;
    assert_eq!(
        trace(&read),
        [
            "text partial",
            "error HttpError: Invalid status code 429 Too Many Requests with message: rate limited"
        ]
    );
    let Some(Err(error)) = read.into_iter().last() else {
        panic!("the response failed")
    };
    assert_eq!(
        crate::provider::error::loop_failure_cause(&error.into()),
        crate::error::LoopFailureCause::Completion {
            failure: crate::error::CompletionFailure::Http { status: Some(429) },
            reason:
                "HttpError: Invalid status code 429 Too Many Requests with message: rate limited"
                    .into(),
        }
    );
}

#[nuclei::test]
async fn an_event_that_is_not_json_fails_the_response() {
    let stream = body(&[delta(json!({ "content": "partial" }), None)])
        + "data: {\"choices\":[{\"delta\":{\"content\":\"lost\n\n"
        + &body(&[delta(json!({ "content": "never read" }), Some("stop"))])
        + "data: [DONE]\n\n";
    let read = trace(&items(&stream, 5, ChatStream::default()).await);
    assert_eq!(read.len(), 2, "{read:?}");
    assert_eq!(read[0], "text partial");
    assert!(
        read[1].starts_with("error ResponseError: provider stream event is not JSON: "),
        "{read:?}"
    );
}

#[nuclei::test]
async fn a_body_ending_before_any_terminal_evidence_fails_the_response() {
    let read = chat(
        &[
            delta(json!({ "content": "partial" }), None),
            delta(
                json!({ "tool_calls": [call(0, Some("call_a"), Some("lookup"), "{\"key\":")] }),
                None,
            ),
        ],
        false,
    )
    .await;
    assert_eq!(
        read,
        [
            "text partial",
            "name call_a lookup",
            "arguments call_a {\"key\":",
            UNTERMINATED,
        ],
        "a truncated call is never dispatched"
    );
    assert_eq!(chat(&[], false).await, [UNTERMINATED]);
}

#[nuclei::test]
async fn the_response_ends_at_done_on_a_connection_the_server_keeps_open() {
    use crate::provider::sse::replay::kept_alive;
    let usage = json!({ "choices": [], "usage": {
        "prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4
    } });
    let finished = body(&[delta(json!({ "content": "Done" }), Some("stop")), usage]);
    assert!(
        kept_alive(&finished, ChatStream::default()).is_none(),
        "the usage chunk after the finish reason is still awaited"
    );
    let read = kept_alive(&(finished + "data: [DONE]\n\n"), ChatStream::default())
        .expect("nothing is awaited after [DONE]");
    assert_eq!(
        trace(&read),
        [
            "text Done",
            "end in=Some(3) out=Some(1) cached=NotAvailable reasoning=None charged=Some(4)"
        ]
    );
}

#[nuclei::test]
async fn a_finish_reason_is_terminal_evidence_for_a_server_that_sends_no_done() {
    let read = chat(&[delta(json!({ "content": "Done" }), Some("stop"))], false).await;
    assert_eq!(
        read,
        [
            "text Done",
            "end in=None out=None cached=NotAvailable reasoning=None charged=None"
        ]
    );
}

#[nuclei::test]
async fn a_transport_failure_ends_the_response_with_the_typed_failure() {
    use crate::provider::error::CompletionError;
    use crate::provider::http::Error;
    use futures::StreamExt;
    let chunks: Vec<crate::provider::http::Result<bytes::Bytes>> = vec![
        Ok(bytes::Bytes::from(body(&[delta(
            json!({ "content": "partial" }),
            None,
        )]))),
        Err(Error::Instance("connection reset".into())),
    ];
    let read: Vec<_> =
        crate::provider::sse::decode(futures::stream::iter(chunks).boxed(), ChatStream::default())
            .collect()
            .await;
    assert_eq!(
        trace(&read),
        [
            "text partial",
            "error HttpError: Http client error: connection reset"
        ]
    );
    assert!(matches!(
        read.last(),
        Some(Err(CompletionError::HttpError(Error::Instance(_))))
    ));
}

fn tool_calls(calls: serde_json::Value) -> serde_json::Value {
    delta(json!({ "tool_calls": calls }), None)
}

#[nuclei::test]
async fn an_id_or_name_sent_in_fragments_or_repeated_whole_is_one_value() {
    let read = chat(
        &[
            tool_calls(json!([call(0, Some("call_"), Some("look"), "")])),
            tool_calls(json!([call(0, Some("123"), None, "")])),
            tool_calls(json!([call(0, None, Some("up"), "{\"k\":")])),
            tool_calls(json!([call(0, Some("call_123"), Some("lookup"), "1}")])),
            tool_calls(json!([call(1, Some("call_b"), Some("list"), "")])),
            tool_calls(json!([call(1, Some("call_b"), Some("list"), "{}")])),
            delta(json!({}), Some("tool_calls")),
        ],
        true,
    )
    .await;
    assert_eq!(
        read,
        [
            "name call_ look",
            "name call_123 lookup",
            "arguments call_123 {\"k\":",
            "arguments call_123 1}",
            "name call_b list",
            "arguments call_b {}",
            "call call_123 None lookup {\"k\":1} raw=Some(\"{\\\"k\\\":1}\") signature=None",
            "call call_b None list {} raw=Some(\"{}\") signature=None",
            "end in=None out=None cached=NotAvailable reasoning=None charged=None",
        ]
    );
}

#[nuclei::test]
async fn a_new_id_after_whole_arguments_starts_the_next_call_of_a_reused_index() {
    let read = chat(
        &[
            tool_calls(json!([call(
                0,
                Some("call_a"),
                Some("lookup"),
                "{\"n\":1}"
            )])),
            tool_calls(json!([call(0, Some("call_b"), Some("lookup"), "{\"n\":")])),
            tool_calls(json!([call(0, None, None, "2}")])),
            tool_calls(
                json!([{ "id": "call_c", "function": { "name": "lookup", "arguments": "{}" } }]),
            ),
            delta(json!({}), Some("tool_calls")),
        ],
        true,
    )
    .await;
    assert_eq!(
        read,
        [
            "name call_a lookup",
            "arguments call_a {\"n\":1}",
            "name call_b lookup",
            "arguments call_b {\"n\":",
            "arguments call_b 2}",
            "name call_c lookup",
            "arguments call_c {}",
            "call call_a None lookup {\"n\":1} raw=Some(\"{\\\"n\\\":1}\") signature=None",
            "call call_b None lookup {\"n\":2} raw=Some(\"{\\\"n\\\":2}\") signature=None",
            "call call_c None lookup {} raw=Some(\"{}\") signature=None",
            "end in=None out=None cached=NotAvailable reasoning=None charged=None",
        ]
    );
}

#[nuclei::test]
async fn a_new_id_inside_argument_text_fails_the_response_before_any_dispatch() {
    let read = chat(
        &[
            tool_calls(json!([call(0, Some("call_a"), Some("lookup"), "{\"n\":")])),
            tool_calls(json!([call(0, Some("call_b"), Some("lookup"), "1}")])),
            delta(json!({}), Some("tool_calls")),
        ],
        true,
    )
    .await;
    assert_eq!(
        read,
        [
            "name call_a lookup",
            "arguments call_a {\"n\":",
            "error ResponseError: Chat Completions tool call 0 changed its id inside its arguments",
        ]
    );
}

#[nuclei::test]
async fn a_refusal_is_the_visible_answer() {
    let read = chat(
        &[
            delta(json!({ "refusal": "I can't " }), None),
            delta(json!({ "refusal": "help." }), Some("stop")),
        ],
        true,
    )
    .await;
    assert_eq!(read[..2], ["text I can't ", "text help."]);
}

#[nuclei::test]
async fn an_id_and_name_fragmented_together_are_one_call() {
    let read = chat(
        &[
            tool_calls(json!([call(0, Some("call_"), Some("look"), "")])),
            tool_calls(json!([call(0, Some("123"), Some("up"), "{}")])),
            delta(json!({}), Some("tool_calls")),
        ],
        true,
    )
    .await;
    assert_eq!(
        read,
        [
            "name call_ look",
            "name call_123 lookup",
            "arguments call_123 {}",
            "call call_123 None lookup {} raw=Some(\"{}\") signature=None",
            "end in=None out=None cached=NotAvailable reasoning=None charged=None",
        ]
    );
}

#[nuclei::test]
async fn an_error_frame_without_a_message_fails_the_response_by_its_code_or_type() {
    use crate::error::{CompletionFailure, LoopFailureCause};
    use crate::provider::error::loop_failure_cause;
    for (error, expected) in [
        (
            json!({ "code": "rate_limit_exceeded" }),
            "error ProviderError: rate_limit_exceeded",
        ),
        (
            json!({ "type": "overloaded_error" }),
            "error ProviderError: overloaded_error",
        ),
        (
            json!({ "code": "server_error", "type": "api_error" }),
            "error ProviderError: server_error: api_error",
        ),
        (
            json!({ "code": 503 }),
            "error HttpError: Invalid status code: 503 Service Unavailable",
        ),
        (json!({}), "error ProviderError: {}"),
    ] {
        let stream = body(&[
            delta(json!({ "content": "partial" }), None),
            json!({ "error": error }),
            delta(json!({ "content": "never read" }), Some("stop")),
        ]);
        let read = items(&stream, 5, ChatStream::default()).await;
        assert_eq!(trace(&read), ["text partial", expected]);
        let Some(Err(failure)) = read.into_iter().last() else {
            panic!("the response failed")
        };
        let LoopFailureCause::Completion { failure, .. } = loop_failure_cause(&failure.into())
        else {
            panic!("{expected}: a completion failure")
        };
        let text = expected.split_once(": ").expect("a rendered failure").1;
        let classified_by = match failure {
            CompletionFailure::Http { status } => status == Some(503),
            CompletionFailure::Provider(message) => message == text,
            _ => false,
        };
        assert!(classified_by, "{expected}");
    }
    let ended = chat(
        &[
            json!({ "error": null, "choices": [{ "delta": { "content": "Done" }, "finish_reason": "stop" }] }),
        ],
        true,
    )
    .await;
    assert_eq!(ended[0], "text Done", "a null error is no failure");
}

mod request {
    use gents_protocol::message::{
        Audio, AudioMediaType, DocumentSourceKind, Image, ImageMediaType, Message, Text,
        ToolResult, ToolResultContent, UserContent,
    };
    use serde_json::json;

    use crate::openai_chat_wire::request_body;
    use crate::openai_chat_wire::ChatDestination::{self, Compatible, HostedOpenAi};
    use crate::provider::completion::CompletionRequest;
    use crate::provider::wire::WireError;
    use crate::ToolChoice;

    fn text(text: &str) -> UserContent {
        UserContent::Text(Text { text: text.into() })
    }

    fn result(id: &str, output: &str) -> UserContent {
        UserContent::ToolResult(ToolResult {
            id: id.into(),
            call_id: None,
            content: vec![ToolResultContent::Text(Text {
                text: output.into(),
            })],
        })
    }

    #[test]
    fn the_output_cap_is_the_requests_under_the_field_the_destination_reads() {
        let mut request = CompletionRequest::prompt("hi");
        request.additional_params =
            Some(json!({ "max_tokens": 9_999, "max_completion_tokens": 9_999, "top_p": 0.5 }));
        request.max_tokens = Some(64);
        for (destination, model, cap, other) in [
            (
                Compatible,
                "local-model",
                "max_tokens",
                "max_completion_tokens",
            ),
            (
                Compatible,
                "gpt-5-local",
                "max_tokens",
                "max_completion_tokens",
            ),
            (
                Compatible,
                "gpt-6.3-astra",
                "max_tokens",
                "max_completion_tokens",
            ),
            (
                Compatible,
                "vendor/o3-mini",
                "max_tokens",
                "max_completion_tokens",
            ),
            (Compatible, "o3-mini", "max_tokens", "max_completion_tokens"),
            (
                HostedOpenAi,
                "gpt-4.1",
                "max_tokens",
                "max_completion_tokens",
            ),
            (
                HostedOpenAi,
                "gpt-4o",
                "max_tokens",
                "max_completion_tokens",
            ),
            (
                HostedOpenAi,
                "gpt-oss-120b",
                "max_tokens",
                "max_completion_tokens",
            ),
            (
                HostedOpenAi,
                "o3-mini",
                "max_completion_tokens",
                "max_tokens",
            ),
            (
                HostedOpenAi,
                "gpt-5.2",
                "max_completion_tokens",
                "max_tokens",
            ),
            (
                HostedOpenAi,
                "gpt-6.3-astra",
                "max_completion_tokens",
                "max_tokens",
            ),
            (
                HostedOpenAi,
                "gpt-10",
                "max_completion_tokens",
                "max_tokens",
            ),
            (
                HostedOpenAi,
                "ft:gpt-6.3-astra:org::id",
                "max_completion_tokens",
                "max_tokens",
            ),
            (
                HostedOpenAi,
                "ft:o3-mini:org::id",
                "max_completion_tokens",
                "max_tokens",
            ),
            (
                HostedOpenAi,
                "ft:gpt-4.1:org::id",
                "max_tokens",
                "max_completion_tokens",
            ),
        ] {
            let body = request_body(model, &request, None, destination).unwrap();
            assert_eq!(body[cap], 64, "{model}");
            assert!(body.get(other).is_none(), "{model}: {body}");
            assert_eq!(body["top_p"], 0.5);
        }
    }

    #[test]
    fn additional_params_alone_send_one_cap_under_the_field_the_destination_reads() {
        let both = json!({ "max_tokens": 100, "max_completion_tokens": 200 });
        for (destination, model, params, cap, value, other) in [
            (
                Compatible,
                "local-model",
                both.clone(),
                "max_tokens",
                100,
                "max_completion_tokens",
            ),
            (
                HostedOpenAi,
                "o3-mini",
                both,
                "max_completion_tokens",
                200,
                "max_tokens",
            ),
            (
                Compatible,
                "gpt-5-local",
                json!({ "max_completion_tokens": 200 }),
                "max_tokens",
                200,
                "max_completion_tokens",
            ),
            (
                HostedOpenAi,
                "gpt-5.2",
                json!({ "max_tokens": 100 }),
                "max_completion_tokens",
                100,
                "max_tokens",
            ),
            (
                HostedOpenAi,
                "gpt-6.3-astra",
                json!({ "max_tokens": 100 }),
                "max_completion_tokens",
                100,
                "max_tokens",
            ),
        ] {
            let mut request = CompletionRequest::prompt("hi");
            request.additional_params = Some(params);
            let body = request_body(model, &request, None, destination).unwrap();
            assert_eq!(body[cap], value, "{model}: {body}");
            assert!(body.get(other).is_none(), "{model}: {body}");
        }
        let uncapped =
            request_body("m", &CompletionRequest::prompt("hi"), None, Compatible).unwrap();
        assert!(
            uncapped.get("max_tokens").is_none() && uncapped.get("max_completion_tokens").is_none()
        );
    }

    #[test]
    fn only_openais_own_host_is_hosted_openai() {
        for (base_url, expected) in [
            ("https://api.openai.com/v1", HostedOpenAi),
            (" https://api.openai.com/v1/ ", HostedOpenAi),
            ("HTTPS://API.OPENAI.COM/v1", HostedOpenAi),
            ("https://api.openai.com:443/v1", HostedOpenAi),
            ("http://localhost:8000/v1", Compatible),
            ("https://api.openai.com.proxy.test/v1", Compatible),
            ("https://gateway.test/api.openai.com/v1", Compatible),
            ("not a url", Compatible),
        ] {
            assert_eq!(
                ChatDestination::for_base_url(base_url),
                expected,
                "{base_url}"
            );
        }
    }

    #[test]
    fn a_request_without_messages_has_no_body() {
        let request = CompletionRequest::default();
        assert_eq!(
            request_body("m", &request, None, Compatible),
            Err(WireError::NoMessages)
        );
        assert_eq!(
            crate::openrouter_wire::request_body("m", &request),
            Err(WireError::NoMessages)
        );
    }

    #[test]
    fn a_named_tool_choice_names_one_function() {
        let mut request = CompletionRequest::prompt("hi");
        request.tool_choice = Some(ToolChoice::Specific("lookup".into()));
        assert_eq!(
            request_body("m", &request, None, Compatible).unwrap()["tool_choice"],
            json!({ "type": "function", "function": { "name": "lookup" } })
        );
    }

    #[test]
    fn the_parts_around_tool_results_follow_them_in_their_order() {
        let request = CompletionRequest::from_messages(vec![Message::User {
            content: vec![
                text("before"),
                result("call_a", "A"),
                text("between"),
                result("call_b", "B"),
                text("after"),
            ],
        }]);
        assert_eq!(
            request_body("m", &request, None, Compatible).unwrap()["messages"],
            json!([
                { "role": "tool", "tool_call_id": "call_a", "content": "A" },
                { "role": "tool", "tool_call_id": "call_b", "content": "B" },
                { "role": "user", "content": [
                    { "type": "text", "text": "before" },
                    { "type": "text", "text": "between" },
                    { "type": "text", "text": "after" },
                ] },
            ])
        );
    }

    #[test]
    fn base64_media_takes_the_input_audio_type_and_the_default_image_detail() {
        let base64 = |data: &str| DocumentSourceKind::Base64(data.into());
        let request = CompletionRequest::from_messages(vec![Message::User {
            content: vec![
                UserContent::Audio(Audio {
                    data: base64("QUJD"),
                    media_type: Some(AudioMediaType::Wav),
                    additional_params: None,
                }),
                UserContent::Image(Image {
                    data: base64("QUJD"),
                    media_type: Some(ImageMediaType::Png),
                    detail: None,
                    additional_params: None,
                }),
                UserContent::Image(Image {
                    data: DocumentSourceKind::Url("https://img.test/a.png".into()),
                    media_type: None,
                    detail: None,
                    additional_params: None,
                }),
            ],
        }]);
        let body = request_body("m", &request, None, Compatible).unwrap();
        let parts = &body["messages"][0]["content"];
        assert_eq!(parts[0]["type"], "input_audio");
        assert_eq!(parts[0]["input_audio"]["data"], "QUJD");
        assert_eq!(parts[1]["image_url"]["url"], "data:image/png;base64,QUJD");
        assert_eq!(
            parts[1]["image_url"]["detail"],
            parts[2]["image_url"]["detail"]
        );
        assert!(parts[1]["image_url"]["detail"].is_string());
    }
}
