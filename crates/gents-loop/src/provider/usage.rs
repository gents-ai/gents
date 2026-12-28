use gents_protocol::usage::TokenUsage;
use serde_json::Value;

use super::completion::{CachedInputTokensObservation, StreamEnd, Usage};

/// The counters of a response's `usage` object, under either wire's field
/// names. A counter the provider left out stays `None`.
pub fn observed_token_usage(usage: &Value) -> TokenUsage {
    let number = |name: &str| usage.get(name).and_then(Value::as_u64);
    let detail = |group: &str, name: &str| {
        usage
            .get(group)
            .and_then(|value| value.get(name))
            .and_then(Value::as_u64)
    };
    let mut input = number("input_tokens").or_else(|| number("prompt_tokens"));
    let mut output = number("output_tokens").or_else(|| number("completion_tokens"));
    let mut reported_total = number("total_tokens");
    if input.unwrap_or(0) == 0 && output.unwrap_or(0) == 0 {
        if let Some((context_input, context_output)) = context_counters(usage) {
            input = Some(context_input);
            output = Some(context_output);
            reported_total = Some(context_input.saturating_add(context_output));
        }
    }
    let observed = TokenUsage {
        input_tokens: input,
        output_tokens: output,
        cached_input_tokens: detail("input_tokens_details", "cached_tokens")
            .or_else(|| detail("prompt_tokens_details", "cached_tokens"))
            .or_else(|| number("prompt_cache_hit_tokens"))
            .or_else(|| number("cached_input_tokens")),
        cache_creation_input_tokens: number("cache_creation_input_tokens"),
        reasoning_output_tokens: detail("output_tokens_details", "reasoning_tokens")
            .or_else(|| detail("completion_tokens_details", "reasoning_tokens")),
        provider_total_tokens: reported_total,
        final_response: false,
    };
    TokenUsage {
        final_response: observed != TokenUsage::default(),
        ..observed
    }
}

/// External premise: the xAI Grok proxy reports a subscription call's billing
/// counters as zero and the context the model actually read and wrote under
/// `context_details`. Gents accounts model work, so those counts stand in for
/// counters that are zero or left out.
fn context_counters(usage: &Value) -> Option<(u64, u64)> {
    let context = usage.get("context_details")?;
    let input = context.get("input_tokens")?.as_u64()?;
    let output = context.get("output_tokens")?.as_u64()?;
    (input > 0 || output > 0).then_some((input, output))
}

/// The Responses wire reports cached input under `input_tokens_details`; a
/// usage object that counts `input_tokens` without it is that wire's leaving
/// the count out, and any other is another wire's.
pub fn responses_cached_input_tokens(usage: Option<&Value>) -> CachedInputTokensObservation {
    let Some(usage) = usage else {
        return CachedInputTokensObservation::NotAvailable;
    };
    let cached = usage
        .get("input_tokens_details")
        .and_then(|details| details.get("cached_tokens"))
        .and_then(Value::as_u64);
    match cached {
        Some(tokens) => CachedInputTokensObservation::Reported(tokens),
        None if usage.get("input_tokens").is_some() => CachedInputTokensObservation::Unreported,
        None => CachedInputTokensObservation::NotAvailable,
    }
}

/// The usage a call is charged by, or `None` when the provider's counters do
/// not establish one.
pub fn charged_usage(observed: TokenUsage) -> Option<Usage> {
    let total_tokens = observed.charged_tokens().ok().flatten()?;
    Some(Usage {
        input_tokens: observed.input_tokens?,
        output_tokens: observed.output_tokens?,
        total_tokens,
        cached_input_tokens: observed.cached_input_tokens.unwrap_or(0),
        cache_creation_input_tokens: observed.cache_creation_input_tokens.unwrap_or(0),
        reasoning_tokens: observed.reasoning_output_tokens.unwrap_or(0),
    })
}

/// The end of a response whose final `usage` object is `usage`.
pub fn stream_end(usage: Option<&Value>) -> StreamEnd {
    let token_usage = usage.map(observed_token_usage).unwrap_or_default();
    StreamEnd {
        usage: charged_usage(token_usage),
        token_usage,
        cached_input_tokens: responses_cached_input_tokens(usage),
        ..StreamEnd::default()
    }
}

pub fn charged_usage_total(usage: Usage) -> u64 {
    usage.input_tokens.saturating_add(usage.output_tokens)
}

pub fn contract_usage_input_tokens(usage: &Usage) -> Option<u64> {
    crate::provider_usage::contract_input_tokens(
        usage.input_tokens,
        usage.cached_input_tokens,
        usage.cache_creation_input_tokens,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn raw_provider_counters_follow_the_usage_model_under_either_wire_names() {
        let expected = TokenUsage {
            input_tokens: Some(100),
            output_tokens: Some(20),
            cached_input_tokens: Some(64),
            cache_creation_input_tokens: Some(36),
            reasoning_output_tokens: Some(5),
            provider_total_tokens: Some(120),
            final_response: true,
        };
        for usage in [
            json!({
                "input_tokens":100, "output_tokens":20, "total_tokens":120,
                "input_tokens_details":{"cached_tokens":64},
                "cache_creation_input_tokens":36,
                "output_tokens_details":{"reasoning_tokens":5}
            }),
            json!({
                "prompt_tokens":100, "completion_tokens":20, "total_tokens":120,
                "prompt_tokens_details":{"cached_tokens":64},
                "cache_creation_input_tokens":36,
                "completion_tokens_details":{"reasoning_tokens":5}
            }),
        ] {
            assert_eq!(observed_token_usage(&usage), expected);
        }
    }

    #[test]
    fn a_counter_the_provider_left_out_stays_unknown() {
        assert_eq!(
            observed_token_usage(
                &json!({"input_tokens":100,"output_tokens":20,"total_tokens":120})
            ),
            TokenUsage {
                input_tokens: Some(100),
                output_tokens: Some(20),
                provider_total_tokens: Some(120),
                final_response: true,
                ..Default::default()
            }
        );
        assert_eq!(observed_token_usage(&json!({})), TokenUsage::default());
        for usage in [
            json!({"prompt_tokens_details":{"cached_tokens":64},
                   "completion_tokens_details":{"reasoning_tokens":5}}),
            json!({"input_tokens_details":{"cached_tokens":64},
                   "output_tokens_details":{"reasoning_tokens":5}}),
        ] {
            assert_eq!(
                observed_token_usage(&usage),
                TokenUsage {
                    cached_input_tokens: Some(64),
                    reasoning_output_tokens: Some(5),
                    final_response: true,
                    ..Default::default()
                },
                "counters only in the details are still read: {usage}"
            );
        }
        let end = stream_end(None);
        assert_eq!(end.token_usage, TokenUsage::default());
        assert_eq!(end.usage, None);
    }

    fn context_usage() -> Value {
        json!({
            "input_tokens":0, "output_tokens":0, "total_tokens":0,
            "context_details":{"input_tokens":55,"output_tokens":8}
        })
    }

    fn assert_context_counted(end: &StreamEnd) {
        assert_eq!(end.token_usage.input_tokens, Some(55));
        assert_eq!(end.token_usage.output_tokens, Some(8));
        assert_eq!(end.token_usage.provider_total_tokens, Some(63));
        assert_eq!(end.usage.map(|usage| usage.total_tokens), Some(63));
    }

    #[test]
    fn context_usage_never_replaces_reported_counters() {
        let usage = json!({
            "input_tokens":100, "output_tokens":20, "total_tokens":120,
            "context_details":{"input_tokens":90,"output_tokens":10}
        });
        let observed = observed_token_usage(&usage);
        assert_eq!(observed.input_tokens, Some(100));
        assert_eq!(observed.output_tokens, Some(20));
        assert_eq!(observed.provider_total_tokens, Some(120));
    }

    #[nuclei::test]
    async fn context_usage_fills_zero_counters_of_a_multi_line_event() {
        use crate::provider::streaming::RawStreamingChoice;
        let usage = context_usage();
        for newline in ["\n", "\r\n"] {
            let body = [
                "event: response.completed",
                "data: {\"type\":\"response.completed\",",
                &format!("data: \"response\":{{\"usage\":{usage}}}}}"),
                "",
                "",
            ]
            .join(newline);
            let items = crate::provider::sse::replay::items(
                &body,
                7,
                crate::openai_responses_wire::ResponsesStream::default(),
            )
            .await;
            let [Ok(RawStreamingChoice::FinalResponse(end))] = items.as_slice() else {
                panic!("{newline:?}: {} items", items.len());
            };
            assert_context_counted(end);
        }
    }

    #[test]
    fn only_the_responses_wire_reports_whether_input_was_cached() {
        use CachedInputTokensObservation::{NotAvailable, Reported, Unreported};
        for (usage, expected) in [
            (json!(null), NotAvailable),
            (
                json!({"prompt_tokens":1,"completion_tokens":1}),
                NotAvailable,
            ),
            (
                json!({"input_tokens":1,"output_tokens":1,"output_tokens_details":{}}),
                Unreported,
            ),
            (
                json!({"input_tokens":9,"output_tokens":1,"output_tokens_details":{},
                       "input_tokens_details":{"cached_tokens":7}}),
                Reported(7),
            ),
            (json!({"input_tokens":1,"output_tokens":1}), Unreported),
            (
                json!({"input_tokens":9,"output_tokens":1,
                       "input_tokens_details":{"cached_tokens":7}}),
                Reported(7),
            ),
        ] {
            assert_eq!(
                responses_cached_input_tokens(Some(&usage)),
                expected,
                "{usage}"
            );
        }
        assert_eq!(responses_cached_input_tokens(None), NotAvailable);
    }
}
