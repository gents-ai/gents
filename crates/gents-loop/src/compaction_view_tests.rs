use gents_protocol::message::{
    AssistantContent, Message, Text, ToolCall, ToolFunction, ToolResult, ToolResultContent,
    UserContent,
};

use super::sanitize_history_for_provider;
use crate::provider_input::ProviderInputProfile;

fn scoped_call(id: u64) -> AssistantContent {
    AssistantContent::ToolCall(ToolCall {
        raw_arguments: None,
        id: id.to_string(),
        call_id: Some(id.to_string()),
        function: ToolFunction {
            name: "echo".to_string(),
            arguments: serde_json::json!({}),
        },
        signature: None,
        additional_params: None,
    })
}

fn scoped_result(id: u64) -> Message {
    Message::User {
        content: vec![UserContent::ToolResult(ToolResult {
            id: id.to_string(),
            call_id: Some(id.to_string()),
            content: vec![ToolResultContent::Text(Text {
                text: format!("{id}-result"),
            })],
        })],
    }
}

fn scenario_messages(
    steps: &[gents_lean_vocab::families::provider_view_call_keys_sanitize::StepWire],
) -> Vec<Message> {
    steps
        .iter()
        .map(|step| match step.kind.as_str() {
            "calls" => Message::Assistant {
                request_id: None,
                id: None,
                content: step.call_ids.iter().map(|id| scoped_call(*id)).collect(),
            },
            "result" => scoped_result(step.call_ids.first().copied().unwrap_or(0)),
            other => panic!("unknown scenario step kind {other:?}"),
        })
        .collect()
}

fn calls_and_results(messages: &[Message]) -> (usize, usize) {
    let mut calls = 0;
    let mut results = 0;
    for message in messages {
        match message {
            Message::Assistant { content, .. } => {
                calls += content
                    .iter()
                    .filter(|item| matches!(item, AssistantContent::ToolCall(_)))
                    .count();
            }
            Message::User { content } => {
                results += content
                    .iter()
                    .filter(|item| matches!(item, UserContent::ToolResult(_)))
                    .count();
            }
            Message::System { .. } => {}
        }
    }
    (calls, results)
}

#[test]
fn provider_view_call_keys_match_the_lean_turn_model() {
    gents_lean_vocab::families::provider_view_call_keys_sanitize::replay(
        |input: &gents_lean_vocab::families::provider_view_call_keys_sanitize::Scenario| {
            let messages = scenario_messages(&input.steps);
            let out = sanitize_history_for_provider(
                ProviderInputProfile::OpenAiChatCompletions,
                messages.clone(),
            );
            let (call_count, result_count) = calls_and_results(&out);
            gents_lean_vocab::families::provider_view_call_keys_sanitize::ViewOutput {
                identity: out == messages,
                call_count: call_count as u64,
                result_count: result_count as u64,
            }
        },
    );
}

/// A tagged provider view carries the stubs it reported on their rows, none
/// for an orphan it drops; projecting or sanitizing it again neither adds nor
/// loses one.
#[test]
fn tagged_projection_carries_each_reported_stub_once() {
    use crate::loop_stream::{provider_view_tagged, sanitize_tagged_history, TaggedMessage};
    let large = |id: u64| Message::User {
        content: vec![UserContent::ToolResult(ToolResult {
            id: id.to_string(),
            call_id: Some(id.to_string()),
            content: vec![ToolResultContent::Text(Text {
                text: "x".repeat(2_000),
            })],
        })],
    };
    let rows = vec![
        large(9),
        Message::Assistant {
            request_id: None,
            id: None,
            content: vec![scoped_call(1)],
        },
        large(1),
    ]
    .into_iter()
    .map(TaggedMessage::unassociated)
    .collect();
    let receipts = |rows: &[TaggedMessage]| {
        rows.iter()
            .map(|row| row.stub_receipts.len())
            .sum::<usize>()
    };
    let once = provider_view_tagged(rows).unwrap();
    assert_eq!(receipts(&once), 1);
    let twice = provider_view_tagged(once.clone()).unwrap();
    assert_eq!(twice, once);
    assert_eq!(receipts(&sanitize_tagged_history(twice).unwrap()), 1);
}

#[test]
fn session_cursor_rejects_modified_unstripped_tool_output_with_same_stub() {
    use super::{provider_view, session_cursor_for_reduction, CompactionError, ExactReduction};

    let make_rows = |payload: String| {
        vec![
            (1u32, Message::user("start")),
            (
                2u32,
                Message::Assistant {
                    request_id: None,
                    id: None,
                    content: vec![scoped_call(1)],
                },
            ),
            (
                3u32,
                Message::User {
                    content: vec![UserContent::ToolResult(ToolResult {
                        id: "1".to_string(),
                        call_id: Some("1".to_string()),
                        content: vec![ToolResultContent::Text(Text { text: payload })],
                    })],
                },
            ),
            (4u32, Message::user("tail")),
        ]
    };
    let canonical_rows = make_rows("A".repeat(2_000));
    let canonical_msgs: Vec<Message> = canonical_rows.iter().map(|(_, m)| m.clone()).collect();
    let profile = ProviderInputProfile::OpenAiChatCompletions;

    // Preserved verbatim tool output resolves its cursor.
    let verbatim_cursor = session_cursor_for_reduction(
        profile,
        &canonical_rows,
        |index, cursor| canonical_rows[index].0 > cursor,
        0,
        ExactReduction {
            compacted_prefix: &canonical_msgs[..3],
            retained_suffix: &canonical_msgs[3..],
            checkpoint: "summary",
        },
    )
    .expect("verbatim reduction is valid");
    assert_eq!(verbatim_cursor, Some(3));

    // Actually stubbed tool output also resolves its cursor.
    let stripped_msgs = provider_view(profile, canonical_msgs.clone()).0;
    let stripped_cursor = session_cursor_for_reduction(
        profile,
        &canonical_rows,
        |index, cursor| canonical_rows[index].0 > cursor,
        0,
        ExactReduction {
            compacted_prefix: &stripped_msgs[..3],
            retained_suffix: &stripped_msgs[3..],
            checkpoint: "summary",
        },
    )
    .expect("stripped reduction is valid");
    assert_eq!(stripped_cursor, Some(3));

    // Different unstripped payload with identical byte length & call ID must be rejected
    // even though stripping both produces identical stubs.
    let forged_msgs: Vec<Message> = make_rows("B".repeat(2_000))
        .into_iter()
        .map(|(_, m)| m)
        .collect();
    let error = session_cursor_for_reduction(
        profile,
        &canonical_rows,
        |index, cursor| canonical_rows[index].0 > cursor,
        0,
        ExactReduction {
            compacted_prefix: &forged_msgs[..3],
            retained_suffix: &forged_msgs[3..],
            checkpoint: "summary",
        },
    )
    .expect_err("modified unstripped tool output must fail exact partition check");
    assert!(matches!(error, CompactionError::ExactPartition));
}
