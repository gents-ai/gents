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

const TASK: &str = "Report what each file holds.";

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

/// Reduces a running request's `messages` to `budget` tokens, `fixed` of which
/// its other layers take, and returns the reduced history with its checkpoint.
async fn reduce(
    model: ScriptedProvider,
    messages: Vec<Message>,
    fixed: usize,
    budget: usize,
) -> (ReductionResult, Vec<Message>, String) {
    let engine =
        ProviderReductionEngine::new(std::sync::Arc::new(model), scheduled_origin_config());
    let admission = ReductionAdmission::required(estimate(&messages) + fixed, budget);
    let result = engine
        .reduce(
            messages,
            1_000_000,
            &ReductionOptions {
                close_loop: true,
                original_task: Some(text_msg("user", TASK)),
                summary_max_output_tokens: 512,
                ..Default::default()
            },
            admission,
        )
        .await
        .expect("a reducible history is always reduced");
    let exact = required_reduction(&result);
    let checkpoint = exact.checkpoint.to_owned();
    let reduced = exact.checkpoint_messages();
    (result, reduced, checkpoint)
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
