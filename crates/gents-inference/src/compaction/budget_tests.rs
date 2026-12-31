//! A reduction ends under its budget whatever the history, with a wire request
//! a thinking backend accepts.

use crate::llm::message::{
    AssistantContent, Message, Text, ToolCall, ToolFunction, ToolResult, ToolResultContent,
    UserContent,
};
use gents_loop::test_support::scripted_provider::{Reply, ScriptedProvider};
use proptest::prelude::*;
use proptest::strategy::ValueTree;
use proptest::test_runner::TestRunner;

use super::test_fixtures::*;
use super::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

const TASK: &str = "Delete the old module.";
const STEERING: &str = "Do not delete it, only deprecate it.";

/// One finished tool round: the calls of round `round`, then their results of
/// `bytes` each.
fn round(round: usize, calls: usize, bytes: usize) -> [Message; 2] {
    let id = |call: usize| format!("call-{round}-{call}");
    [
        Message::Assistant {
            request_id: None,
            id: None,
            content: (0..calls)
                .map(|call| {
                    AssistantContent::ToolCall(ToolCall {
                        raw_arguments: None,
                        id: id(call),
                        call_id: Some(id(call)),
                        function: ToolFunction {
                            name: "read".to_owned(),
                            arguments: serde_json::json!({ "path": format!("{round}-{call}") }),
                        },
                        signature: None,
                        additional_params: None,
                    })
                })
                .collect(),
        },
        Message::User {
            content: (0..calls)
                .map(|call| {
                    UserContent::ToolResult(ToolResult {
                        id: id(call),
                        call_id: Some(id(call)),
                        content: vec![ToolResultContent::Text(Text {
                            text: "x".repeat(bytes),
                        })],
                    })
                })
                .collect(),
        },
    ]
}

fn history(rounds: &[(usize, usize)]) -> Vec<Message> {
    let mut messages = vec![text_msg("user", TASK)];
    for (index, (calls, bytes)) in rounds.iter().enumerate() {
        messages.extend(round(index, *calls, *bytes));
    }
    messages
}

fn refused_summaries() -> ScriptedProvider {
    ScriptedProvider::responding(|_| {
        Reply::provider_error(
            r#"HTTP 400 Bad Request body={"type":"error","error":{"type":"invalid_request_error","message":"refused"}}"#,
        )
    })
}

fn estimate(messages: &[Message]) -> usize {
    scheduled_origin_config()
        .provider_input_counter
        .estimate_message_request(messages)
        .unwrap()
}

/// The options of a running request whose authored inputs are `instructions`.
fn running_request(instructions: &[&str]) -> ReductionOptions {
    ReductionOptions {
        close_loop: true,
        instructions: instructions
            .iter()
            .map(|text| text_msg("user", text))
            .collect(),
        summary_max_output_tokens: 512,
        ..Default::default()
    }
}

/// Reduces a running request's `messages` to `budget` tokens, `fixed` of which
/// its other layers take, and returns the reduced history with its checkpoint.
async fn reduce(
    model: ScriptedProvider,
    messages: Vec<Message>,
    fixed: usize,
    budget: usize,
) -> (ReductionResult, Vec<Message>, String) {
    reduce_as(running_request(&[TASK]), model, messages, fixed, budget).await
}

async fn reduce_as(
    options: ReductionOptions,
    model: ScriptedProvider,
    messages: Vec<Message>,
    fixed: usize,
    budget: usize,
) -> (ReductionResult, Vec<Message>, String) {
    let engine = engine(model);
    let admission = ReductionAdmission::required(estimate(&messages) + fixed, budget);
    let result = engine
        .reduce(messages, 1_000_000, &options, admission)
        .await
        .expect("a reducible history is always reduced");
    let exact = required_reduction(&result);
    let checkpoint = exact.checkpoint.to_owned();
    let reduced = exact.checkpoint_messages();
    (result, reduced, checkpoint)
}

fn engine(model: ScriptedProvider) -> ProviderReductionEngine {
    ProviderReductionEngine::new(std::sync::Arc::new(model), scheduled_origin_config())
}

fn answered_summaries() -> ScriptedProvider {
    mock_summary_model(&valid_summary_json())
}

/// A summary with every list it renders full of long items.
fn long_summaries() -> ScriptedProvider {
    let items = vec!["read on and report what it holds ".repeat(20); 8];
    mock_summary_model(
        &serde_json::json!({
            "goal": "g".repeat(1_000),
            "completed_work": items,
            "next_actions": items,
        })
        .to_string(),
    )
}

/// Nothing retained follows a changed prefix: no model turn and no tool result
/// survives beside the checkpoint.
fn assert_loop_closed(reduced: &[Message]) {
    assert!(!reduced.is_empty());
    for message in reduced {
        let Message::User { content } = message else {
            panic!("a model turn survived the reduction: {message:?}");
        };
        assert!(content
            .iter()
            .all(|item| !matches!(item, UserContent::ToolResult(_))));
    }
}

#[nuclei::test]
async fn one_oversized_tool_output_is_cut_and_names_how_to_read_it() {
    let (_, reduced, checkpoint) = reduce(
        mock_summary_model(&valid_summary_json()),
        history(&[(1, 400_000)]),
        0,
        10_000,
    )
    .await;

    assert!(estimate(&reduced) <= 10_000);
    assert_loop_closed(&reduced);
    assert!(
        checkpoint.contains("of 400000 bytes shown; read the rest with sessions"),
        "{checkpoint}"
    );
    assert!(
        checkpoint.contains(r#""call_id":"call-0-0""#),
        "{checkpoint}"
    );
    assert!(checkpoint.contains(TASK));
}

#[nuclei::test]
async fn parallel_results_that_alone_exceed_the_budget_are_all_still_named() {
    let (result, reduced, checkpoint) =
        reduce(refused_summaries(), history(&[(40, 12_000)]), 0, 8_000).await;

    assert!(result.digest);
    assert!(estimate(&reduced) <= 8_000);
    assert_loop_closed(&reduced);
    for call in 0..40 {
        assert!(
            checkpoint.contains(&format!("[call call-0-{call}]")),
            "{call}"
        );
    }
}

#[nuclei::test]
async fn a_failed_summary_call_still_reduces_and_states_the_task() {
    let (result, reduced, checkpoint) = reduce(
        refused_summaries(),
        history(&[(2, 20_000), (3, 100)]),
        1_000,
        12_000,
    )
    .await;

    assert!(result.digest);
    assert!(estimate(&reduced) + 1_000 <= 12_000);
    assert_loop_closed(&reduced);
    assert!(checkpoint.contains("You are in the middle of a request"));
    assert!(checkpoint.contains(TASK));
}

#[nuclei::test]
async fn unanswered_prompts_that_alone_exceed_the_budget_are_reduced() {
    let mut messages = vec![text_msg("user", &"An earlier prompt. ".repeat(2_000)); 3];
    messages.push(text_msg("user", TASK));
    let (_, reduced, checkpoint) = reduce(refused_summaries(), messages, 0, 4_000).await;

    assert!(estimate(&reduced) <= 4_000);
    assert!(matches!(&reduced[..], [_, last] if *last == text_msg("user", TASK)));
    assert!(checkpoint.contains("An earlier prompt."));
    assert!(!checkpoint.contains("You are in the middle of a request"));
}

#[nuclei::test]
async fn the_replaced_checkpoint_is_not_counted_against_the_summary() {
    let prior = "An earlier checkpoint. ".repeat(1_000);
    let replaced = estimate(&[text_msg("user", &prior)]);
    let messages = history(&[(1, 40_000)]);
    let admission = ReductionAdmission::required(estimate(&messages) + replaced, replaced + 2_000);
    let result = ProviderReductionEngine::new(
        std::sync::Arc::new(mock_summary_model(&valid_summary_json())),
        scheduled_origin_config(),
    )
    .reduce(
        messages,
        1_000_000,
        &ReductionOptions {
            close_loop: true,
            prior_checkpoint: Some(prior),
            summary_max_output_tokens: 512,
            ..Default::default()
        },
        admission,
    )
    .await
    .unwrap();

    assert!(!result.digest);
}

#[nuclei::test]
async fn steering_compacted_out_of_a_closed_loop_is_stated_again() {
    let mut messages = history(&[(2, 20_000)]);
    messages.push(text_msg("user", STEERING));
    messages.extend(round(1, 2, 20_000));
    messages.extend(round(2, 1, 100));
    let options = running_request(&[TASK, STEERING]);

    // A summary that leaves the steering out, and a digest with little room.
    let models: [(fn() -> ScriptedProvider, usize); 2] =
        [(answered_summaries, 20_000), (refused_summaries, 3_000)];
    for (model, budget) in models {
        let (_, mut reduced, checkpoint) =
            reduce_as(options.clone(), model(), messages.clone(), 1_000, budget).await;

        assert!(estimate(&reduced) + 1_000 <= budget);
        let restated = checkpoint.split_once("## Original task").expect("task").1;
        assert!(restated.contains(STEERING), "{checkpoint}");

        // A later reduction no longer holds the steering message itself.
        reduced.extend(round(3, 2, 20_000 + budget));
        let (_, _, checkpoint) = reduce_as(options.clone(), model(), reduced, 1_000, budget).await;

        assert_eq!(checkpoint.matches("## Original task").count(), 1);
        let restated = checkpoint.split_once("## Original task").expect("task").1;
        assert!(restated.contains(STEERING), "{checkpoint}");
    }
}

#[nuclei::test]
async fn later_instructions_over_the_room_are_cut_and_say_so() {
    let long = format!("{STEERING} {}", "Keep the history. ".repeat(20_000));
    let mut messages = history(&[(1, 100)]);
    messages.push(text_msg("user", &long));
    messages.extend(round(1, 1, 100));

    let (_, reduced, checkpoint) = reduce_as(
        running_request(&[TASK, &long]),
        refused_summaries(),
        messages,
        0,
        8_000,
    )
    .await;

    assert!(estimate(&reduced) <= 8_000);
    let restated = checkpoint
        .split_once("## Later instructions")
        .expect("cut")
        .1;
    assert!(restated.contains(STEERING), "{checkpoint}");
    assert!(restated.contains("bytes cut]"), "{checkpoint}");
}

#[nuclei::test]
async fn the_runtime_context_of_a_compacted_loop_is_stated_again() {
    let rule = "Always answer in French.";
    let context = text_msg("user", &format!("<context>\n{rule}\n</context>"));
    let mut messages = vec![context.clone()];
    messages.extend(history(&[(2, 20_000), (1, 100)]));
    let options = ReductionOptions {
        request_context: Some(context),
        ..running_request(&[TASK])
    };

    for model in [answered_summaries, refused_summaries] {
        let (_, _, checkpoint) =
            reduce_as(options.clone(), model(), messages.clone(), 0, 12_000).await;

        assert!(checkpoint.contains(rule), "{checkpoint}");
    }
}

#[nuclei::test]
async fn a_reduction_leaves_headroom_when_one_can_be_reached() {
    let messages = history(&[(2, 20_000), (1, 100)]);
    let (whole, _, _) = reduce(long_summaries(), messages.clone(), 0, 100_000).await;
    assert!(!whole.digest);
    // The same summary now fits the budget but fills nine tenths of it.
    let budget = whole.compacted_token_estimate * 10 / 9;

    let (result, reduced, _) = reduce(long_summaries(), messages, 0, budget).await;

    assert!(result.digest);
    assert!(
        estimate(&reduced) <= budget * 4 / 5,
        "{}",
        estimate(&reduced)
    );
}

#[nuclei::test]
async fn a_reduction_before_a_request_starts_can_keep_an_oversized_summary() {
    let messages = history(&[(2, 20_000), (1, 100)]);
    let options = |keep_oversized_summary| ReductionOptions {
        keep_oversized_summary,
        keep_recent_tokens: 100,
        summary_max_output_tokens: 512,
        ..Default::default()
    };
    let (whole, _, _) = reduce_as(
        options(false),
        long_summaries(),
        messages.clone(),
        0,
        100_000,
    )
    .await;
    let budget = whole.compacted_token_estimate * 3 / 4;

    let (kept, _, _) =
        reduce_as(options(true), long_summaries(), messages.clone(), 0, budget).await;
    let (replaced, reduced, _) =
        reduce_as(options(false), long_summaries(), messages, 0, budget).await;

    assert!(!kept.digest);
    assert_eq!(
        kept.compacted_token_estimate,
        whole.compacted_token_estimate
    );
    assert!(replaced.digest);
    assert!(estimate(&reduced) <= budget);
}

#[nuclei::test]
async fn a_summary_call_that_outlives_the_deadline_ends_the_reduction() {
    let start = chrono::Utc::now();
    let called = Arc::new(AtomicBool::new(false));
    let calling = called.clone();
    let model = ScriptedProvider::responding(move |_| {
        calling.store(true, Ordering::SeqCst);
        Reply::provider_error("HTTP 400 Bad Request body=too slow")
    });
    let engine = engine(model).with_now(Arc::new(move || {
        let spent = if called.load(Ordering::SeqCst) { 20 } else { 0 };
        start + chrono::Duration::seconds(spent)
    }));
    let options = ReductionOptions {
        deadline: Some(start + chrono::Duration::seconds(10)),
        ..running_request(&[TASK])
    };
    let messages = history(&[(2, 20_000), (1, 100)]);
    let admission = ReductionAdmission::required(estimate(&messages), 12_000);

    let result = engine
        .reduce(messages, 1_000_000, &options, admission)
        .await;

    assert!(result.is_err(), "reduced past its deadline");
}

#[nuclei::test]
async fn a_summary_is_kept_when_the_latest_round_alone_does_not_fit() {
    let (result, reduced, _) = reduce(answered_summaries(), history(&[(60, 100)]), 0, 1_500).await;

    assert!(!result.digest);
    assert!(estimate(&reduced) <= 1_500);
}

#[nuclei::test]
async fn later_instructions_are_not_dropped_for_a_listing() {
    let options = running_request(&[TASK, STEERING]);

    let (_, _, checkpoint) = reduce_as(
        options,
        answered_summaries(),
        history(&[(60, 100)]),
        0,
        1_500,
    )
    .await;

    assert!(checkpoint.contains(STEERING), "{checkpoint}");
}

#[nuclei::test]
async fn later_instructions_outlast_the_history_in_a_digest() {
    let steering = STEERING.repeat(60);
    let options = running_request(&[TASK, &steering]);

    let (_, _, checkpoint) = reduce_as(
        options,
        refused_summaries(),
        history(&[(60, 100)]),
        0,
        1_500,
    )
    .await;

    assert!(checkpoint.contains(&steering), "{checkpoint}");
}

#[nuclei::test]
async fn a_summary_gives_way_to_a_digest_that_states_the_instructions_whole() {
    let steering = STEERING.repeat(140);
    let options = running_request(&[TASK, &steering]);
    let mut summary: serde_json::Value = serde_json::from_str(&valid_summary_json()).unwrap();
    summary["goal"] = "g".repeat(2_000).into();
    let model = mock_summary_model(&summary.to_string());

    let (_, _, checkpoint) = reduce_as(options, model, history(&[(2, 20_000)]), 0, 1_800).await;

    assert!(checkpoint.contains(&steering), "{checkpoint}");
}

#[test]
fn admission_for_a_stripped_view_counts_the_view_not_what_it_replaced() {
    let measured = history(&[(1, 40_000)]);
    let view = history(&[(1, 100)]);
    let admission = ReductionAdmission::required(estimate(&measured) + 500, 9_000);

    let admission = engine(answered_summaries())
        .admission_for_view(admission, &measured, &view)
        .unwrap();

    assert_eq!(admission.input_tokens(), estimate(&view) + 500);
    assert_eq!(admission.effective_input_budget(), 9_000);
}

#[nuclei::test]
async fn a_history_whose_fixed_parts_fit_is_reduced_under_budget() {
    let strategy = (
        prop::collection::vec(0usize..30_000, 0..4),
        prop::collection::vec((1usize..9, 0usize..30_000), 0..10),
        0usize..5_000,
        500usize..40_000,
        any::<bool>(),
    );
    let mut runner = TestRunner::deterministic();
    for case in 0..48 {
        let (unanswered, rounds, fixed, room, summaries_answer) =
            strategy.new_tree(&mut runner).unwrap().current();
        if unanswered.is_empty() && rounds.is_empty() {
            continue;
        }
        let mut messages = unanswered
            .iter()
            .map(|bytes| text_msg("user", &"y".repeat(*bytes)))
            .collect::<Vec<_>>();
        messages.extend(history(&rounds));
        let budget = fixed + room;
        let model = if summaries_answer {
            mock_summary_model(&valid_summary_json())
        } else {
            refused_summaries()
        };
        let (_, reduced, _) = reduce(model, messages, fixed, budget).await;
        assert!(
            estimate(&reduced) + fixed <= budget,
            "case {case}: {unanswered:?} {rounds:?}: {} + {fixed} > {budget}",
            estimate(&reduced)
        );
        assert_loop_closed(&reduced);
    }
}
