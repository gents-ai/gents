use serde_json::json;

use crate::openai_chat_wire::ChatStream;
use crate::provider::sse::replay::{body, items, trace};

fn delta(delta: serde_json::Value, finish: Option<&str>) -> serde_json::Value {
    json!({ "choices": [{ "index": 0, "delta": delta, "finish_reason": finish }] })
}

#[nuclei::test]
async fn an_encrypted_reasoning_detail_signs_the_open_tool_call_it_names() {
    let stream = body(&[
        delta(json!({ "reasoning": "Checking the " }), None),
        delta(json!({ "reasoning": "weather." }), None),
        delta(
            json!({
                "tool_calls": [
                    { "index": 0, "id": "call_a", "function": { "name": "weather", "arguments": "{\"city\":" } },
                    { "index": 1, "id": "call_b", "function": { "name": "time", "arguments": "{}" } },
                ],
                "reasoning_details": [
                    { "type": "reasoning.encrypted", "id": "call_a", "format": "google-gemini-v1", "index": 0, "data": "SIGNED" },
                    { "type": "reasoning.encrypted", "id": "rs_other", "data": "OPAQUE" },
                ],
            }),
            None,
        ),
        delta(
            json!({ "tool_calls": [
                { "index": 0, "function": { "arguments": "\"Oslo\"}" } },
            ] }),
            None,
        ),
        delta(json!({}), Some("tool_calls")),
        json!({ "choices": [], "usage": {
            "prompt_tokens": 20, "completion_tokens": 6, "total_tokens": 26
        } }),
    ]) + "data: [DONE]\n\n";
    let whole = items(&stream, stream.len(), ChatStream::openrouter()).await;
    for chunk in [1, 9] {
        assert_eq!(
            trace(&items(&stream, chunk, ChatStream::openrouter()).await),
            trace(&whole)
        );
    }
    assert_eq!(
        trace(&whole),
        [
            "thinking None Checking the ",
            "thinking None weather.",
            "name call_a weather",
            "arguments call_a {\"city\":",
            "name call_b time",
            "arguments call_b {}",
            "arguments call_a \"Oslo\"}",
            "reasoning Some(\"rs_other\") Encrypted(\"OPAQUE\")",
            "call call_a None weather {\"city\":\"Oslo\"} raw=Some(\"{\\\"city\\\":\\\"Oslo\\\"}\") signature=Some(\"SIGNED\")",
            "call call_b None time {} raw=Some(\"{}\") signature=None",
            "end in=Some(20) out=Some(6) cached=NotAvailable reasoning=None charged=Some(26)",
        ]
    );
    let signed = whole
        .iter()
        .find_map(|item| match item {
            Ok(crate::provider::streaming::RawStreamingChoice::ToolCall(call)) => {
                call.additional_params.clone()
            }
            _ => None,
        })
        .expect("the signed call keeps its detail");
    assert_eq!(
        signed,
        json!({ "type": "reasoning.encrypted", "id": "call_a", "format": "google-gemini-v1", "index": 0, "data": "SIGNED" })
    );
    assert_eq!(
        trace(&items(&stream, stream.len(), ChatStream::default()).await)[7],
        "call call_a None weather {\"city\":\"Oslo\"} raw=Some(\"{\\\"city\\\":\\\"Oslo\\\"}\") signature=None",
        "only OpenRouter's stream signs tool calls"
    );
}

#[nuclei::test]
async fn an_error_frame_or_an_early_end_fails_the_response() {
    let failed = body(&[
        delta(json!({ "content": "partial" }), None),
        json!({ "error": { "code": 502, "message": "Provider returned error" } }),
    ]);
    assert_eq!(
        trace(&items(&failed, 11, ChatStream::openrouter()).await),
        [
            "text partial",
            "error HttpError: Invalid status code 502 Bad Gateway with message: Provider returned error"
        ]
    );
    let cut = String::from(": OPENROUTER PROCESSING\n\n")
        + &body(&[delta(json!({ "content": "partial" }), None)]);
    assert_eq!(
        trace(&items(&cut, 11, ChatStream::openrouter()).await),
        [
            "text partial",
            "error ResponseError: provider stream ended without an explicit protocol terminal event"
        ]
    );
}

#[nuclei::test]
async fn reasoning_details_are_reassembled_across_deltas_apart_from_the_calls_they_sign() {
    let stream = body(&[
        delta(
            json!({ "reasoning": "Weighing ", "reasoning_details": [
                { "type": "reasoning.text", "id": "rs_1", "index": 0, "text": "Weighing " },
            ] }),
            None,
        ),
        delta(
            json!({ "reasoning": "it.", "reasoning_details": [
                { "type": "reasoning.text", "index": 0, "text": "it." },
            ] }),
            None,
        ),
        delta(
            json!({ "reasoning_details": [
                { "type": "reasoning.text", "index": 0, "signature": "SIG" },
                { "type": "reasoning.encrypted", "id": "call_a", "index": 1, "data": "ENC-" },
            ] }),
            None,
        ),
        delta(
            json!({ "tool_calls": [
                { "index": 0, "id": "call_a", "function": { "name": "weather", "arguments": "{}" } },
            ] }),
            None,
        ),
        delta(
            json!({ "reasoning_details": [
                { "type": "reasoning.encrypted", "id": "call_a", "index": 1, "data": "TAIL" },
            ] }),
            Some("tool_calls"),
        ),
    ]) + "data: [DONE]\n\n";
    let whole = trace(&items(&stream, stream.len(), ChatStream::openrouter()).await);
    assert_eq!(
        trace(&items(&stream, 9, ChatStream::openrouter()).await),
        whole
    );
    assert_eq!(
        whole,
        [
            "name call_a weather",
            "arguments call_a {}",
            "reasoning Some(\"rs_1\") Text { text: \"Weighing it.\", signature: Some(\"SIG\") }",
            "call call_a None weather {} raw=Some(\"{}\") signature=Some(\"ENC-TAIL\")",
            "end in=None out=None cached=NotAvailable reasoning=None charged=None",
        ]
    );
}

mod request {
    use gents_protocol::message::{Message, Text, ToolResult, ToolResultContent, UserContent};
    use serde_json::json;

    use crate::openrouter_wire::request_body;
    use crate::provider::completion::CompletionRequest;
    use crate::tool::ToolDefinition;

    #[test]
    fn the_output_cap_is_sent_and_extras_cannot_replace_or_repeat_it() {
        let mut request = CompletionRequest::prompt("hi");
        request.max_tokens = Some(64);
        for model in ["anthropic/claude-sonnet-5", "openai/o3-mini"] {
            assert_eq!(request_body(model, &request).unwrap()["max_tokens"], 64);
        }
        request.additional_params = Some(json!({
            "max_tokens": 9_999, "max_completion_tokens": 9_999, "provider": { "sort": "price" },
        }));
        let body = request_body("openai/o3-mini", &request).unwrap();
        assert_eq!(body["max_tokens"], 64);
        assert!(body.get("max_completion_tokens").is_none(), "{body}");
        assert_eq!(body["provider"]["sort"], "price");
    }

    #[test]
    fn an_output_schema_is_sent_as_the_response_format() {
        let mut request = CompletionRequest::prompt("hi");
        request.output_schema = Some(json!({
            "title": "Answer", "type": "object", "properties": { "answer": { "type": "string" } },
        }));
        let format = &request_body("m", &request).unwrap()["response_format"];
        assert_eq!(format["type"], "json_schema");
        assert_eq!(format["json_schema"]["name"], "Answer");
        assert_eq!(
            format["json_schema"]["schema"]["required"],
            json!(["answer"])
        );
    }

    #[test]
    fn an_output_schema_is_sent_beside_advertised_tools_before_any_tool_result() {
        let mut request = CompletionRequest::prompt("hi");
        request.output_schema = Some(json!({ "title": "Answer", "type": "object" }));
        request.tools = vec![ToolDefinition {
            name: "lookup".into(),
            description: "Looks things up.".into(),
            parameters: json!({ "type": "object" }),
        }];
        let body = request_body("m", &request).unwrap();
        assert_eq!(body["tools"][0]["function"]["name"], "lookup");
        assert_eq!(body["response_format"]["json_schema"]["name"], "Answer");
        assert_eq!(body["stream"], true);

        let chat = crate::openai_chat_wire::request_body(
            "m",
            &request,
            None,
            crate::openai_chat_wire::ChatDestination::Compatible,
        )
        .unwrap();
        assert!(
            chat.get("response_format").is_none(),
            "a compatible server's schema waits for a tool result: {chat}"
        );
    }

    #[test]
    fn the_parts_around_tool_results_follow_them_in_their_order() {
        let text = |text: &str| UserContent::Text(Text { text: text.into() });
        let request = CompletionRequest::from_messages(vec![Message::User {
            content: vec![
                text("before"),
                UserContent::ToolResult(ToolResult {
                    id: "call_a".into(),
                    call_id: None,
                    content: vec![ToolResultContent::Text(Text { text: "A".into() })],
                }),
                text("after"),
            ],
        }]);
        assert_eq!(
            request_body("m", &request).unwrap()["messages"],
            json!([
                { "role": "tool", "tool_call_id": "call_a", "content": "A" },
                { "role": "user", "content": [
                    { "type": "text", "text": "before" },
                    { "type": "text", "text": "after" },
                ] },
            ])
        );
    }
}

#[nuclei::test]
async fn reasoning_details_are_grouped_by_id_in_index_order() {
    let stream = body(&[
        delta(
            json!({
                "content": "It is sunny.",
                "reasoning": "ignored once details are present",
                "reasoning_details": [
                    { "type": "reasoning.encrypted", "id": "rs_1", "index": 1, "data": "ENC" },
                    { "type": "reasoning.text", "id": "rs_1", "index": 0, "text": "Plain.", "signature": "sig" },
                    { "type": "reasoning.summary", "id": "rs_2", "index": 0, "summary": "Short." },
                ],
            }),
            Some("stop"),
        ),
        json!({ "choices": [], "usage": {
            "prompt_tokens": 5, "completion_tokens": 4, "total_tokens": 9
        } }),
    ]) + "data: [DONE]\n\n";
    assert_eq!(
        trace(&items(&stream, 9, ChatStream::openrouter()).await),
        [
            "text It is sunny.",
            "reasoning Some(\"rs_1\") Text { text: \"Plain.\", signature: Some(\"sig\") }",
            "reasoning Some(\"rs_1\") Encrypted(\"ENC\")",
            "reasoning Some(\"rs_2\") Summary(\"Short.\")",
            "end in=Some(5) out=Some(4) cached=NotAvailable reasoning=None charged=Some(9)",
        ]
    );
}

#[nuclei::test]
async fn a_signature_sent_in_fragments_is_kept_whole_with_its_format_and_index() {
    let stream = body(&[
        delta(
            json!({ "reasoning_details": [
                { "type": "reasoning.text", "id": "rs_1", "format": "anthropic-claude-v1", "index": 0, "text": "Weighing it." },
            ] }),
            None,
        ),
        delta(
            json!({ "reasoning_details": [{ "type": "reasoning.text", "index": 0, "signature": "SIG-" }] }),
            None,
        ),
        delta(
            json!({ "reasoning_details": [{ "type": "reasoning.text", "signature": "MID-" }] }),
            None,
        ),
        delta(
            json!({ "reasoning_details": [{ "type": "reasoning.text", "index": 0, "signature": "TAIL" }] }),
            Some("stop"),
        ),
    ]) + "data: [DONE]\n\n";
    assert_eq!(
        trace(&items(&stream, 9, ChatStream::openrouter()).await)[0],
        "reasoning Some(\"rs_1\") Text { text: \"Weighing it.\", signature: Some(\"SIG-MID-TAIL\") }"
    );

    let stream = body(&[
        delta(
            json!({
                "tool_calls": [
                    { "index": 0, "id": "call_a", "function": { "name": "weather", "arguments": "{}" } },
                ],
                "reasoning_details": [{ "type": "reasoning.encrypted", "id": "call_a", "data": "ENC-" }],
            }),
            None,
        ),
        delta(
            json!({ "reasoning_details": [
                { "type": "reasoning.encrypted", "format": "google-gemini-v1", "index": 2, "data": "TAIL" },
            ] }),
            Some("tool_calls"),
        ),
    ]) + "data: [DONE]\n\n";
    let signed = items(&stream, 9, ChatStream::openrouter())
        .await
        .into_iter()
        .find_map(|item| match item {
            Ok(crate::provider::streaming::RawStreamingChoice::ToolCall(call)) => {
                call.additional_params
            }
            _ => None,
        });
    assert_eq!(
        signed,
        Some(
            json!({ "type": "reasoning.encrypted", "id": "call_a", "format": "google-gemini-v1", "index": 2, "data": "ENC-TAIL" })
        )
    );
}

#[nuclei::test]
async fn an_encrypted_detail_signs_a_call_whose_index_a_later_call_reused() {
    let call = |id: &str, arguments: &str| {
        json!({ "tool_calls": [
            { "index": 0, "id": id, "function": { "name": "weather", "arguments": arguments } },
        ] })
    };
    let stream = body(&[
        delta(call("call_a", "{\"city\":\"Oslo\"}"), None),
        delta(call("call_b", "{\"city\":\"Rome\"}"), None),
        delta(
            json!({ "reasoning_details": [
                { "type": "reasoning.encrypted", "id": "call_a", "data": "SIGN-A" },
                { "type": "reasoning.encrypted", "id": "call_b", "data": "SIGN-B" },
            ] }),
            Some("tool_calls"),
        ),
    ]) + "data: [DONE]\n\n";
    let read = trace(&items(&stream, 9, ChatStream::openrouter()).await);
    assert_eq!(
        read[4..6],
        [
            "call call_a None weather {\"city\":\"Oslo\"} raw=Some(\"{\\\"city\\\":\\\"Oslo\\\"}\") signature=Some(\"SIGN-A\")",
            "call call_b None weather {\"city\":\"Rome\"} raw=Some(\"{\\\"city\\\":\\\"Rome\\\"}\") signature=Some(\"SIGN-B\")",
        ],
        "{read:?}"
    );
}
