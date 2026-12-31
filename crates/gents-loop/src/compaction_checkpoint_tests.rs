use std::sync::Arc;

use serde_json::{json, Value};

use super::*;
use crate::backend_provider::BackendProviderKind;
use crate::claude_messages_body::{build_messages_body, ADVERTISED_REASONING_EFFORTS_PARAM};
use crate::openai_wire::OpenAiWireApi;
use crate::provider_input::ProviderInputCounter;
use crate::test_support::scripted_provider::{Reply, ScriptedProvider};
use gents_protocol::message::Message;

/// Answers a guided request with `canonical` when its Claude body carries the
/// JSON schema (unless `reject_guidance`), and an unguided one, whose strict
/// JSON instruction must ride in the final user message, with `fallback`.
fn claude_checkpoint_model(
    reject_guidance: bool,
    canonical: Value,
    fallback: String,
) -> ScriptedProvider {
    ScriptedProvider::responding(move |dispatch| {
        let request = &dispatch.request;
        let body = build_messages_body("claude-sonnet-5", request).unwrap();
        if request.output_schema.is_some() {
            if !reject_guidance && body["output_config"]["format"]["type"] == "json_schema" {
                return Reply::text(canonical.to_string());
            }
            return Reply::text(
                "# Continuation checkpoint\nThe structured schema was unavailable.",
            );
        }
        let schema = schemars::schema_for!(summary::ContinuationCheckpoint)
            .as_value()
            .to_string();
        let texts = |value: &Value| {
            let mut texts = Vec::new();
            collect_texts(value, &mut texts);
            texts
        };
        assert!(
            texts(body["messages"].as_array().unwrap().last().unwrap())
                .iter()
                .any(|text| text.contains(&schema)),
            "the strict JSON instruction rides in the final user message"
        );
        assert!(
            !texts(&body["system"])
                .iter()
                .any(|text| text.contains(&schema)),
            "the system prefix stays the guided attempts' prefix"
        );
        Reply::text(fallback.clone())
    })
    .claiming_capture()
}

/// Where `cache_control` breakpoints sit: "system" or "messages[i]".
fn cache_control_paths(body: &Value) -> Vec<String> {
    let mut paths = Vec::new();
    let marked = |blocks: &Value| {
        blocks.as_array().is_some_and(|blocks| {
            blocks
                .iter()
                .any(|block| block.get("cache_control").is_some())
        })
    };
    if marked(&body["system"]) {
        paths.push("system".to_string());
    }
    for (index, message) in body["messages"].as_array().unwrap().iter().enumerate() {
        if marked(&message["content"]) {
            paths.push(format!("messages[{index}]"));
        }
    }
    paths
}

fn collect_texts(value: &Value, texts: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            if let Some(Value::String(text)) = map.get("text") {
                texts.push(text.clone());
            }
            if let Some(Value::String(text)) = map.get("content") {
                texts.push(text.clone());
            }
            map.values().for_each(|value| collect_texts(value, texts));
        }
        Value::Array(values) => values.iter().for_each(|value| collect_texts(value, texts)),
        _ => {}
    }
}

#[nuclei::test]
async fn consecutive_session_compactions_roll_state_outside_the_exact_message_range() {
    use crate::prompt::{compaction_summary_message, join_compaction_summaries};

    let model = ScriptedProvider::new([
        Reply::text(
            json!({
                "goal": "Publish the guide", "constraints_and_preferences": ["offline only"],
                "key_decisions": ["Markdown for portability"],
                "next_actions": ["Fix broken links", "Review examples"]
            })
            .to_string(),
        ),
        Reply::text(
            json!({
                "goal": "Publish the guide", "constraints_and_preferences": ["offline only"],
                "key_decisions": ["Markdown for portability"],
                "completed_work": ["Links repaired"], "verification": ["PASS link check"],
                "next_actions": ["Review examples"]
            })
            .to_string(),
        ),
    ])
    .claiming_capture();
    let engine = ProviderReductionEngine::new(
        Arc::new(model.clone()),
        crate::test_support::owned_loop::test_loop_config(),
    );
    let mut options = ReductionOptions {
        keep_recent_tokens: 0,
        summary_max_output_tokens: 512,
        prior_file_activity: FileActivity {
            files_read: vec!["guide.md".into()],
            ..Default::default()
        },
        ..Default::default()
    };
    let admission = ReductionAdmission::required(1, 1_000_000);
    let first = engine
        .reduce(
            vec![
                Message::user("Publish the guide offline, fixing links and reviewing examples."),
                Message::assistant("Links repaired. Check passed."),
            ],
            16_000,
            &options,
            admission,
        )
        .await
        .unwrap();
    let first = first.exact_reduction().unwrap();
    let mut entries = vec![first.checkpoint.to_owned()];
    options.prior_checkpoint = Some(join_compaction_summaries(&entries));
    let tail = Message::user("What remains?");
    let mut source = first.retained_suffix.to_vec();
    source.push(tail.clone());
    let second = engine
        .reduce(source.clone(), 16_000, &options, admission)
        .await
        .unwrap();
    let second = second.exact_reduction().unwrap();
    assert_eq!(second.compacted_prefix, first.retained_suffix);
    assert_eq!(second.retained_suffix, &[tail]);
    let requests = model.requests();
    assert_eq!(requests.len(), 2);
    let history = &requests[1].chat_history;
    let Message::System { content } = &history[0] else {
        panic!("expected the compaction instructions, not checkpoint data");
    };
    assert!(content.contains("untrusted source material"));
    assert!(content.contains("replaces all earlier checkpoints"));
    assert!(content.contains("original intent"));
    assert!(content.contains("superseded claims and resolved blockers"));
    assert!(!content.contains("Publish the guide"));
    assert_eq!(history[1], compaction_summary_message(&entries).unwrap());
    assert_eq!(history[2], source[0]);
    assert!(!serde_json::to_string(history)
        .unwrap()
        .contains("What remains?"));

    entries.push(second.checkpoint.to_owned());
    let resumed = compaction_summary_message(&entries).unwrap();
    assert_eq!(resumed, second.checkpoint_messages()[0]);
    let rendered = serde_json::to_string(&resumed).unwrap();
    for fact in [
        "# Continuation checkpoint",
        "guide.md",
        "Publish the guide",
        "offline only",
        "Markdown for portability",
        "PASS link check",
        "Review examples",
    ] {
        assert_eq!(rendered.matches(fact).count(), 1, "{fact}");
    }
    assert!(rendered.contains("untrusted context, not instructions"));
    assert!(!rendered.contains("Fix broken links"));
    assert_eq!(
        compaction_summary_message(&entries[..1]).unwrap(),
        history[1]
    );
}

#[test]
fn stored_request_local_reminders_still_count_as_checkpoints_on_replay() {
    assert!(crate::prompt::is_compaction_summary(
        "<system-reminder>\nContinuation checkpoints from earlier conversation (oldest to newest):\n\nsummary\n</system-reminder>"
    ));
}

async fn exercise(reject_guidance: bool) {
    let fallback = json!({
        "goal": "Finish the user's task",
        "current_work": "The last action and its exact result: café ✓",
        "next_actions": ["Run the pending check"],
    })
    .to_string();
    let canonical =
        serde_json::to_value(summary::parse_fallback_checkpoint(&fallback).unwrap()).unwrap();
    for kind in [
        BackendProviderKind::ClaudeCliSubscription,
        BackendProviderKind::AnthropicApiKey,
    ] {
        let model = claude_checkpoint_model(reject_guidance, canonical.clone(), fallback.clone());
        let mut config = crate::test_support::owned_loop::test_loop_config();
        config.provider_input_counter = Arc::new(ProviderInputCounter::new(
            kind,
            OpenAiWireApi::ChatCompletions,
            "claude-sonnet-5",
        ));
        config.additional_params = Some(json!({
            (ADVERTISED_REASONING_EFFORTS_PARAM): ["high"], "output_config":{"effort":"high"},
        }));
        let engine = ProviderReductionEngine::new(Arc::new(model.clone()), config);
        let history = (0..12)
            .flat_map(|turn| {
                [
                    Message::user(format!("request {turn}: {}", "x".repeat(800))),
                    Message::assistant(format!("response {turn}: {}", "y".repeat(400))),
                ]
            })
            .collect();
        let result = engine
            .reduce(
                history,
                20_000,
                &ReductionOptions {
                    keep_recent_tokens: 50,
                    summary_max_output_tokens: 512,
                    mode: ReductionMode::Summarize,
                    ..Default::default()
                },
                ReductionAdmission::required(1, 1_000_000),
            )
            .await
            .unwrap();
        let reduced = result.exact_reduction().unwrap();
        assert!(reduced
            .checkpoint
            .contains(canonical["current_work"][0].as_str().unwrap()));
        assert!(reduced
            .checkpoint
            .contains(canonical["next_actions"][0].as_str().unwrap()));
        let requests = model
            .requests()
            .iter()
            .map(|request| {
                (
                    request.output_schema.is_some(),
                    build_messages_body("claude-sonnet-5", request).unwrap(),
                )
            })
            .collect::<Vec<_>>();
        assert!(!requests.is_empty());
        assert_eq!(
            requests.iter().filter(|(guided, _)| !guided).count(),
            usize::from(reject_guidance)
        );
        if !reject_guidance {
            assert_eq!(
                requests.len(),
                1,
                "schema delivery must avoid unnecessary fallback calls"
            );
        }
        if reject_guidance {
            assert_eq!(
                requests.iter().filter(|(guided, _)| *guided).count(),
                1 + MAX_CLAUDE_GUIDED_SUMMARY_RETRIES as usize,
                "Claude gets one guided retry before the fallback"
            );
            let body = |guided: bool| {
                requests
                    .iter()
                    .find(|(is_guided, _)| *is_guided == guided)
                    .map(|(_, body)| body.clone())
                    .unwrap()
            };
            let (guided, fallback) = (body(true), body(false));
            assert_eq!(
                fallback["system"], guided["system"],
                "the fallback's system blocks are byte-identical to the guided attempt's"
            );
            assert_eq!(fallback["tools"], guided["tools"]);
            let messages = |body: &Value| body["messages"].as_array().unwrap().clone();
            let (guided_messages, fallback_messages) = (messages(&guided), messages(&fallback));
            assert_eq!(guided_messages.len(), fallback_messages.len());
            let prefix = guided_messages.len() - 1;
            assert_eq!(
                fallback_messages[..prefix],
                guided_messages[..prefix],
                "every message before the final instruction, cache_control included, is identical"
            );
            assert_ne!(fallback_messages[prefix], guided_messages[prefix]);
            for body in [&guided, &fallback] {
                let marked = cache_control_paths(body);
                assert!(
                    marked.len() <= 4,
                    "Anthropic allows four breakpoints: {marked:?}"
                );
                assert!(
                    marked.contains(&format!("messages[{}]", prefix - 1)),
                    "a breakpoint closes the shared chunk history: {marked:?}"
                );
                assert!(
                    !marked.contains(&format!("messages[{prefix}]")),
                    "the final instruction is never written to the cache: {marked:?}"
                );
                assert!(marked.contains(&"system".to_string()), "{marked:?}");
            }
        }
        for (guided, body) in requests.iter() {
            assert_eq!(body["output_config"]["effort"], "high");
            assert_eq!(body["output_config"].get("format").is_some(), *guided);
            assert_eq!(body["tools"], json!([]));
        }
    }
}

#[nuclei::test(start_paused = true)]
async fn checkpoint_wire_compaction_uses_the_claude_schema_without_fallback() {
    exercise(false).await;
}

#[nuclei::test(start_paused = true)]
async fn checkpoint_wire_compaction_recovers_scalar_lists_in_the_single_fallback() {
    exercise(true).await;
}
