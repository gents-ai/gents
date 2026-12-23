use gents_protocol::message::{
    AssistantContent, Message, Reasoning, ReasoningContent, Text, ToolCall, ToolFunction,
    ToolResult, ToolResultContent, UserContent,
};
use serde_json::json;

use super::*;
use crate::provider::completion::CompletionRequest;
use crate::provider::sse::replay;
use crate::provider::streaming::RawStreamingChoice;
use crate::tool::ToolDefinition;

fn user_request(prompt: &str) -> CompletionRequest {
    CompletionRequest {
        chat_history: vec![
            Message::System {
                content: "Be brief.".into(),
            },
            Message::user(prompt),
        ],
        tools: vec![ToolDefinition {
            name: "read_file".into(),
            description: "Read a file".into(),
            parameters: json!({"type": "object", "properties": {"path": {"type": "string"}}}),
        }],
        temperature: Some(0.5),
        max_tokens: Some(4096),
        additional_params: Some(json!({"generation_config": {"thinking_level": "minimal"}})),
        tool_choice: None,
        output_schema: None,
    }
}

#[test]
fn request_sends_stateless_body_with_clamped_thinking_and_no_temperature() {
    let body = request_body("gemini-4-hydrogen", &user_request("Hi")).expect("request body");
    assert_eq!(body["model"], "gemini-4-hydrogen");
    assert_eq!(body["store"], false);
    assert_eq!(body["stream"], true);
    assert_eq!(body["system_instruction"], "Be brief.");
    assert_eq!(body["tools"][0]["type"], "function");
    assert_eq!(body["tools"][0]["name"], "read_file");
    assert_eq!(body["generation_config"]["thinking_level"], "low");
    assert_eq!(body["generation_config"]["thinking_summaries"], "auto");
    assert_eq!(body["generation_config"]["max_output_tokens"], 4096);
    assert!(body["generation_config"].get("temperature").is_none());
    assert!(body.get("temperature").is_none());
    assert_eq!(
        body["input"],
        json!([{"type": "user_input", "content": [{"type": "text", "text": "Hi"}]}])
    );
}

#[test]
fn thinking_levels_follow_the_lean_model() {
    gents_lean_vocab::families::prompt_assembly_google_thinking_levels::replay(|input| {
        clamp_thinking_level(&input.model, &input.effort).map(str::to_owned)
    });
}

#[test]
fn model_catalog_follows_the_lean_model() {
    let ids: Vec<String> = GOOGLE_AI_ULTRA_MODELS
        .iter()
        .map(|model| model.id.to_owned())
        .collect();
    gents_lean_vocab::families::prompt_assembly_google_thinking_model_vocabulary::replay(&ids);
}

#[test]
fn replays_signed_thought_and_injects_skip_sentinel_for_unsigned_tool_calls() {
    let signed_history = vec![
        Message::user("Read a.py"),
        Message::Assistant {
            id: None,
            request_id: None,
            content: vec![
                AssistantContent::Reasoning(Reasoning::new_with_signature(
                    "Read the file first.",
                    Some("c2lnbmF0dXJl".into()),
                )),
                AssistantContent::ToolCall(ToolCall {
                    id: "call_1".into(),
                    call_id: Some("call_1".into()),
                    function: ToolFunction {
                        name: "read_file".into(),
                        arguments: json!({"path": "a.py"}),
                    },
                    signature: None,
                    additional_params: None,
                    raw_arguments: None,
                }),
            ],
        },
        Message::User {
            content: vec![UserContent::ToolResult(ToolResult {
                id: "call_1".into(),
                call_id: Some("call_1".into()),
                content: vec![ToolResultContent::text("x = 1")],
            })],
        },
    ];
    let body = request_body(
        "gemini-4-hydrogen",
        &CompletionRequest {
            chat_history: signed_history,
            tools: Vec::new(),
            temperature: None,
            max_tokens: None,
            additional_params: None,
            tool_choice: None,
            output_schema: None,
        },
    )
    .expect("signed replay");
    assert_eq!(
        body["input"][1],
        json!({
            "type": "thought",
            "signature": "c2lnbmF0dXJl",
            "summary": [{"type": "text", "text": "Read the file first."}]
        })
    );
    assert_eq!(
        body["input"][2],
        json!({
            "type": "function_call",
            "id": "call_1",
            "name": "read_file",
            "arguments": {"path": "a.py"}
        })
    );
    assert_eq!(
        body["input"][3],
        json!({
            "type": "function_result",
            "call_id": "call_1",
            "name": "read_file",
            "result": "x = 1"
        })
    );

    let unsigned_history = vec![
        Message::user("Read a.py"),
        Message::Assistant {
            id: None,
            request_id: None,
            content: vec![
                AssistantContent::Text(Text {
                    text: "Checking.".into(),
                }),
                AssistantContent::ToolCall(ToolCall {
                    id: "call_2".into(),
                    call_id: None,
                    function: ToolFunction {
                        name: "read_file".into(),
                        arguments: json!({"path": "b.py"}),
                    },
                    signature: None,
                    additional_params: None,
                    raw_arguments: None,
                }),
            ],
        },
    ];
    let unsigned_body = request_body(
        "gemini-4-hydrogen",
        &CompletionRequest {
            chat_history: unsigned_history,
            tools: Vec::new(),
            temperature: None,
            max_tokens: None,
            additional_params: None,
            tool_choice: None,
            output_schema: None,
        },
    )
    .expect("unsigned replay");
    assert_eq!(
        unsigned_body["input"][2],
        json!({"type": "thought", "signature": SKIP_THOUGHT_SIGNATURE})
    );
    assert_eq!(unsigned_body["input"][3]["type"], "function_call");
}

fn sse_frame(data: serde_json::Value) -> String {
    let event_type = data["event_type"].as_str().unwrap_or("message");
    format!("event: {event_type}\ndata: {data}\n\n")
}

#[nuclei::test]
async fn decodes_thought_text_function_call_and_usage_from_sse() {
    let payload = [
        sse_frame(json!({"event_type": "step.start", "index": 0, "step": {"type": "thought"}})),
        sse_frame(json!({
            "event_type": "step.delta",
            "index": 0,
            "delta": {"type": "thought_summary", "content": {"type": "text", "text": "Need the file."}}
        })),
        sse_frame(json!({
            "event_type": "step.delta",
            "index": 0,
            "delta": {"type": "thought_signature", "signature": "c2ln"}
        })),
        sse_frame(json!({"event_type": "step.stop", "index": 0})),
        sse_frame(json!({"event_type": "step.start", "index": 1, "step": {"type": "model_output"}})),
        sse_frame(json!({"event_type": "step.delta", "index": 1, "delta": {"type": "text", "text": "Reading it."}})),
        sse_frame(json!({"event_type": "step.stop", "index": 1})),
        sse_frame(json!({
            "event_type": "step.start",
            "index": 2,
            "step": {"type": "function_call", "id": "call_1", "name": "read_file", "arguments": {}}
        })),
        sse_frame(json!({"event_type": "step.delta", "index": 2, "delta": {"type": "arguments_delta", "arguments": "{\"path\":"}})),
        sse_frame(json!({"event_type": "step.delta", "index": 2, "delta": {"type": "arguments_delta", "arguments": "\"a.py\"}"}})),
        sse_frame(json!({"event_type": "step.stop", "index": 2})),
        sse_frame(json!({
            "event_type": "interaction.completed",
            "interaction": {
                "id": "int_1",
                "status": "requires_action",
                "usage": {
                    "total_tokens": 184,
                    "total_input_tokens": 114,
                    "total_cached_tokens": 10,
                    "total_output_tokens": 26,
                    "total_thought_tokens": 44
                }
            }
        })),
        "event: done\ndata: [DONE]\n\n".to_string(),
    ]
    .concat();

    let items: Vec<_> = replay::items(&payload, 37, GoogleInteractionsStream::default())
        .await
        .into_iter()
        .collect::<Result<Vec<_>, _>>()
        .expect("decoded stream");

    assert!(items.iter().any(|item| matches!(
        item,
        RawStreamingChoice::Reasoning {
            content: ReasoningContent::Text { text, signature },
            ..
        } if text == "Need the file." && signature.as_deref() == Some("c2ln")
    )));
    assert!(items
        .iter()
        .any(|item| matches!(item, RawStreamingChoice::Message(text) if text == "Reading it.")));
    assert!(items.iter().any(|item| matches!(
        item,
        RawStreamingChoice::ToolCall(call)
            if call.id == "call_1" && call.name == "read_file" && call.arguments == json!({"path": "a.py"})
    )));
    let end = items.iter().find_map(|item| match item {
        RawStreamingChoice::FinalResponse(end) => Some(end),
        _ => None,
    });
    let end = end.expect("final response");
    assert_eq!(end.request_id.as_deref(), Some("int_1"));
    assert_eq!(end.token_usage.input_tokens, Some(114));
    assert_eq!(end.token_usage.cached_input_tokens, Some(10));
    assert_eq!(end.token_usage.output_tokens, Some(70));
    assert_eq!(end.token_usage.reasoning_output_tokens, Some(44));
    assert_eq!(end.token_usage.provider_total_tokens, Some(184));
}

#[nuclei::test]
async fn fails_stream_that_ends_before_interaction_completed() {
    let payload = [
        sse_frame(json!({"event_type": "step.start", "index": 0, "step": {"type": "model_output"}})),
        sse_frame(json!({"event_type": "step.delta", "index": 0, "delta": {"type": "text", "text": "Partial"}})),
    ]
    .concat();

    let error = replay::items(&payload, 37, GoogleInteractionsStream::default())
        .await
        .into_iter()
        .collect::<Result<Vec<_>, _>>()
        .expect_err("must reject truncated stream");
    assert!(
        error
            .to_string()
            .contains(crate::provider_stream::UNTERMINATED_EOF),
        "{error}"
    );
}

#[test]
fn classifies_monthly_allowance_not_on_plan_and_per_minute_errors() {
    let allowance_msg = "You've reached your monthly Google AI Ultra allowance in third-party apps. Switch to a Gemini API key or wait for it to reset.";
    let allowance_body =
        json!({"error": {"code": "too_many_requests", "message": allowance_msg}}).to_string();
    let classified =
        classify_http_error(429, Some(1_050_000), &allowance_body, "gemini-4-hydrogen");
    assert!(!classified.retryable);
    assert!(classified.usage_exhausted);
    assert_eq!(classified.reset_secs, Some(1_050_000));
    assert!(
        classified.message.contains("Resets in 12d 3h."),
        "{}",
        classified.message
    );

    // Short default Retry-After is ignored for reset duration.
    let short = classify_http_error(429, Some(30), &allowance_body, "gemini-4-hydrogen");
    assert!(!short.retryable);
    assert!(short.usage_exhausted);
    assert_eq!(short.reset_secs, None);
    assert!(!short.message.contains("Resets in"), "{}", short.message);

    // Zero-limit 429 is not-on-plan and non-retryable.
    let zero_limit = json!({
        "error": {"message": "Rate limit exceeded for model gemini-4-argon (limit: 0 tokens per day)"}
    })
    .to_string();
    let not_plan = classify_http_error(429, None, &zero_limit, "gemini-4-argon");
    assert!(!not_plan.retryable);
    assert!(!not_plan.usage_exhausted);
    assert!(not_plan
        .message
        .contains("is not available on the Google AI Ultra plan"));

    // The free tier states a per-minute zero limit with a Retry-After until
    // the daily reset, after which the limit is still zero.
    let free_tier = json!({"error": {
        "message": "Rate limit exceeded for model gemini-4-neon (limit: 0 input tokens per minute on Free Tier). Please upgrade your tier at https://aistudio.google.com/rate-limit.",
        "code": "too_many_requests"
    }})
    .to_string();
    let free = classify_http_error(429, Some(30_363), &free_tier, "gemini-4-neon");
    assert!(!free.retryable);
    assert!(!free.usage_exhausted);
    assert!(
        free.message.contains("is not available"),
        "{}",
        free.message
    );

    // Per-minute 429 stays retryable.
    let burst = json!({"error": {"message": "Too many requests."}}).to_string();
    let per_min = classify_http_error(429, Some(30), &burst, "gemini-4-hydrogen");
    assert!(per_min.retryable);
    assert!(!per_min.usage_exhausted);

    // JSON array 401 and 403 error shapes.
    let unauth = json!([{"error": {"code": 401, "message": "Invalid credentials."}}]).to_string();
    let classified_401 = classify_http_error(401, None, &unauth, "gemini-4-hydrogen");
    assert!(classified_401
        .message
        .contains("gents accounts login google"));

    let scope_err = json!([{
        "error": {
            "code": 403,
            "message": "Permission denied.",
            "details": [{"@type": "type.googleapis.com/google.rpc.ErrorInfo", "reason": "ACCESS_TOKEN_SCOPE_INSUFFICIENT"}]
        }
    }])
    .to_string();
    assert!(
        classify_http_error(403, None, &scope_err, "gemini-4-hydrogen")
            .message
            .contains("gents accounts login google")
    );

    let disabled = json!([{
        "error": {
            "code": 403,
            "message": "Permission denied.",
            "details": [{"@type": "type.googleapis.com/google.rpc.ErrorInfo", "reason": "SERVICE_DISABLED"}]
        }
    }])
    .to_string();
    assert!(
        classify_http_error(403, None, &disabled, "gemini-4-hydrogen")
            .message
            .contains("currently unavailable in Gents")
    );

    let plan_err = json!({"error": {"message": "Permission denied."}}).to_string();
    assert!(
        classify_http_error(403, None, &plan_err, "gemini-4-hydrogen")
            .message
            .contains("https://ai.dev/ultra")
    );

    let sse_err = "event: error\ndata: {\"error\":{\"message\":\"Function call is missing a thought_signature.\"}}\n\n";
    assert_eq!(
        classify_http_error(400, None, sse_err, "gemini-4-hydrogen").message,
        "400 Function call is missing a thought_signature."
    );
}

#[test]
fn projects_output_schema_and_specific_tool_choice() {
    let schema = json!({
        "type": "object",
        "properties": { "summary": { "type": "string" } },
        "required": ["summary"]
    });
    let body = request_body(
        "gemini-4-hydrogen",
        &CompletionRequest {
            chat_history: vec![Message::user("Summarize")],
            tools: vec![
                ToolDefinition {
                    name: "read_file".into(),
                    description: "Read a file".into(),
                    parameters: json!({"type": "object"}),
                },
                ToolDefinition {
                    name: "write_file".into(),
                    description: "Write a file".into(),
                    parameters: json!({"type": "object"}),
                },
            ],
            temperature: None,
            max_tokens: None,
            additional_params: None,
            tool_choice: Some(crate::ToolChoice::Specific("read_file".into())),
            output_schema: Some(schema.clone()),
        },
    )
    .expect("structured + specific tool request");

    assert_eq!(
        body["response_format"],
        json!({
            "type": "text",
            "mime_type": "application/json",
            "schema": schema
        })
    );
    assert_eq!(body["generation_config"]["tool_choice"], "any");
    let tools = body["tools"].as_array().expect("tools array");
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["name"], "read_file");

    let missing_err = request_body(
        "gemini-4-hydrogen",
        &CompletionRequest {
            chat_history: vec![Message::user("Call unknown")],
            tools: vec![ToolDefinition {
                name: "read_file".into(),
                description: "Read a file".into(),
                parameters: json!({"type": "object"}),
            }],
            temperature: None,
            max_tokens: None,
            additional_params: None,
            tool_choice: Some(crate::ToolChoice::Specific("missing_tool".into())),
            output_schema: None,
        },
    )
    .expect_err("unknown specific tool must fail closed");
    assert!(missing_err.to_string().contains("not in request.tools"));
}

#[test]
fn short_retry_after_does_not_mask_retry_info_or_label_window_wrong() {
    let daily_body = json!({
        "error": {
            "message": "quota exceeded",
            "details": [
                {
                    "@type": "type.googleapis.com/google.rpc.QuotaFailure",
                    "violations": [{"quotaId": "GenerateContentPerDay"}]
                },
                {
                    "@type": "type.googleapis.com/google.rpc.RetryInfo",
                    "retryDelay": "7200s"
                }
            ]
        }
    })
    .to_string();
    let classified = classify_http_error(429, Some(30), &daily_body, "gemini-4-hydrogen");
    assert!(!classified.retryable);
    assert!(classified.usage_exhausted);
    assert_eq!(classified.reset_secs, Some(7200));
    assert_eq!(classified.quota_window, Some("daily"));
}

#[test]
fn rate_limit_classification_follows_the_lean_model() {
    use super::error::{RateLimitFacts, RateLimitKind};
    use gents_lean_vocab::families::google_refusal_classification::{replay, Outcome};
    replay(|input| {
        let facts = RateLimitFacts {
            allowance_window: input.allowance_window.as_deref(),
            stated_window: input.stated_window.as_deref(),
            stated_zero_limit: input.stated_zero_limit,
            upgrade_asked: input.upgrade_asked,
            quota_limit_zero: input.quota_limit_zero,
            quota_window: input.quota_window.as_deref(),
            retry_after_secs: input.retry_after,
            retry_delay_secs: input.retry_delay,
        };
        let (kind, explained, reset_secs, window) = match facts.classify() {
            RateLimitKind::PerMinute => ("per_minute", false, None, None),
            RateLimitKind::NotOnPlan => ("not_on_plan", false, None, None),
            RateLimitKind::Allowance {
                explained,
                reset_secs,
                window,
            } => ("allowance", explained, reset_secs, Some(window.to_owned())),
        };
        Outcome {
            kind: kind.to_owned(),
            explained,
            reset_secs,
            window,
        }
    });
}
