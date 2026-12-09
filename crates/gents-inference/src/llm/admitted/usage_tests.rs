use super::charge;
use gents_loop::provider::usage::stream_end;
use gents_protocol::usage::TokenUsage;

#[test]
fn xai_chat_live_and_durable_usage_share_the_executable_normalization() {
    let expected = TokenUsage {
        input_tokens: Some(32),
        output_tokens: Some(9),
        cached_input_tokens: Some(8),
        cache_creation_input_tokens: None,
        reasoning_output_tokens: Some(110),
        provider_total_tokens: Some(151),
        final_response: true,
    }
    .with_separate_reasoning();
    let mut end = stream_end(Some(&serde_json::json!({
        "prompt_tokens":32,"completion_tokens":9,"total_tokens":151,
        "prompt_tokens_details":{"cached_tokens":8},
        "completion_tokens_details":{"reasoning_tokens":110}
    })));
    let durable = charge(&mut end, true);
    assert_eq!(durable, expected);
    let live = end.usage.unwrap();
    assert_eq!(Some(live.total_tokens), expected.charged_tokens().unwrap());
    assert_eq!(Some(live.input_tokens), expected.input_tokens);
    assert_eq!(Some(live.output_tokens), expected.output_tokens);
}

#[test]
fn live_usage_does_not_charge_missing_or_invalid_raw_counters() {
    for usage in [
        None,
        Some(serde_json::json!({
            "input_tokens":10,"output_tokens":5,"input_tokens_details":{"cached_tokens":11}
        })),
    ] {
        let mut end = stream_end(usage.as_ref());
        charge(&mut end, false);
        assert!(end.usage.is_none());
    }
}
