use gents_protocol::message::Message;

use super::{history, CompactionError, ExactReduction, FileActivity};
use crate::provider_input::ProviderInputProfile;

pub fn strip_tool_results(
    messages: Vec<Message>,
) -> (Vec<Message>, FileActivity, Vec<history::StubReceipt>) {
    history::strip_tool_results(messages)
}

pub fn sanitize_history_for_provider(
    profile: ProviderInputProfile,
    messages: Vec<Message>,
) -> Vec<Message> {
    history::normalize_assistant_content_order(
        profile,
        history::drop_unpaired_tool_calls(history::drop_orphaned_tool_results(messages)),
    )
}

pub fn provider_view(
    profile: ProviderInputProfile,
    messages: Vec<Message>,
) -> (Vec<Message>, FileActivity, Vec<history::StubReceipt>) {
    let (sourced, activity, receipts) = provider_view_with_sources(profile, messages);
    (
        sourced.into_iter().map(|row| row.message).collect(),
        activity,
        receipts,
    )
}

pub fn provider_view_with_sources(
    profile: ProviderInputProfile,
    messages: Vec<Message>,
) -> (
    Vec<history::SourcedMessage>,
    FileActivity,
    Vec<history::StubReceipt>,
) {
    let (paired, activity, receipts) = association_view_with_sources(messages);
    (
        history::normalize_assistant_content_order_sourced(profile, paired),
        activity,
        receipts,
    )
}

/// The receipts are those of the results the view keeps (Lean
/// `Compaction.providerViewFigures`).
pub fn association_view_with_sources(
    messages: Vec<Message>,
) -> (
    Vec<history::SourcedMessage>,
    FileActivity,
    Vec<history::StubReceipt>,
) {
    association_view_with_sources_preserving(messages, |_| false)
}

/// Like [`association_view_with_sources`], keeping individual tool results
/// verbatim wherever `preserve(target)` holds (Lean `Compaction.preservingSizes`).
pub fn association_view_with_sources_preserving<F>(
    messages: Vec<Message>,
    preserve: F,
) -> (
    Vec<history::SourcedMessage>,
    FileActivity,
    Vec<history::StubReceipt>,
)
where
    F: Fn(history::ToolResultPreserveTarget<'_>) -> bool,
{
    let sourced = history::source_messages(messages);
    let (stripped, activity, receipts) =
        history::strip_tool_results_sourced_preserving(sourced, preserve);
    let paired = pair_sourced(stripped);
    let kept = paired
        .iter()
        .flat_map(|row| history::tool_result_keys(&row.message).map(|key| (row.source_index, key)))
        .collect::<rapidhash::RapidHashSet<_>>();
    let receipts = receipts
        .into_iter()
        .filter(|receipt| kept.contains(&(receipt.source_index, receipt.result_key.clone())))
        .collect();
    (paired, activity, receipts)
}

pub fn sanitize_association_with_sources(messages: Vec<Message>) -> Vec<history::SourcedMessage> {
    pair_sourced(history::source_messages(messages))
}

fn pair_sourced(sourced: Vec<history::SourcedMessage>) -> Vec<history::SourcedMessage> {
    history::drop_unpaired_tool_calls_sourced(history::drop_orphaned_tool_results_sourced(sourced))
}

pub fn compacted_through_sequence(
    profile: ProviderInputProfile,
    rows: &[(u32, Message)],
    provider_prefix_len: usize,
) -> Option<u32> {
    if provider_prefix_len == 0 || rows.is_empty() {
        return None;
    }
    let messages = rows
        .iter()
        .map(|(_, message)| message.clone())
        .collect::<Vec<_>>();
    let (sourced_view, _, _) = provider_view_with_sources(profile, messages.clone());
    if provider_prefix_len > sourced_view.len() {
        return None;
    }

    let split = sourced_view
        .get(provider_prefix_len)
        .map_or(rows.len(), |item| item.source_index);
    if split == 0 {
        return None;
    }
    let (prefix_view, _, _) = provider_view(profile, messages[..split].to_vec());
    if prefix_view.len() != provider_prefix_len {
        return None;
    }
    let (suffix_view, _, _) = provider_view(profile, messages[split..].to_vec());
    let full_view = sourced_view
        .iter()
        .map(|item| &item.message)
        .collect::<Vec<_>>();
    if prefix_view.iter().chain(suffix_view.iter()).eq(full_view) {
        rows[..split].iter().map(|(sequence, _)| *sequence).max()
    } else {
        None
    }
}

/// The prefix lengths of the provider view of `rows` that no session cursor
/// expresses: loading past it would not leave exactly the rest. Only a notice
/// can be out of step with its position, so only notices are asked about.
/// Lean `NoticePlacement.splitCursor`.
pub fn splits_without_cursor(
    profile: ProviderInputProfile,
    rows: &[(u32, Message)],
    notice: impl Fn(usize) -> bool,
    kept: impl Fn(usize, u32) -> bool,
) -> Vec<usize> {
    let notices = (0..rows.len())
        .filter(|&index| notice(index))
        .collect::<Vec<_>>();
    let messages = rows.iter().map(|(_, message)| message.clone()).collect();
    let (view, _, _) = provider_view_with_sources(profile, messages);
    let (mut newest, mut seen) = (0, 0);
    (1..=view.len())
        .filter(|&len| {
            let split = view.get(len).map_or(rows.len(), |item| item.source_index);
            for (sequence, _) in &rows[seen..split.max(seen)] {
                newest = newest.max(*sequence);
            }
            seen = split.max(seen);
            notices
                .iter()
                .any(|&index| kept(index, newest) != (index >= split))
        })
        .collect()
}

/// `rows` are in provider order and `kept` says whether a history loaded past
/// a cursor still holds the row at an index.
pub fn session_cursor_for_reduction(
    profile: ProviderInputProfile,
    rows: &[(u32, Message)],
    kept: impl Fn(usize, u32) -> bool,
    prior_provider_prefix: usize,
    reduction: ExactReduction<'_>,
) -> Result<Option<u32>, CompactionError> {
    let durable_messages = rows
        .iter()
        .map(|(_, message)| message.clone())
        .collect::<Vec<_>>();
    let mut full_canonical = sanitize_history_for_provider(profile, durable_messages);
    if prior_provider_prefix > full_canonical.len() {
        return Err(CompactionError::PrefixExceedsHistory);
    }
    let active_canonical =
        sanitize_history_for_provider(profile, full_canonical.split_off(prior_provider_prefix));
    let active_stripped = history::strip_tool_results(active_canonical.clone()).0;
    if !messages_match_canonical_or_stripped(
        reduction
            .compacted_prefix
            .iter()
            .chain(reduction.retained_suffix.iter()),
        &active_canonical,
        &active_stripped,
    ) {
        return Err(CompactionError::ExactPartition);
    }

    let cumulative_prefix = prior_provider_prefix
        .checked_add(reduction.compacted_prefix.len())
        .ok_or(CompactionError::PrefixOverflow)?;
    let candidate = compacted_through_sequence(profile, rows, cumulative_prefix);
    Ok(candidate.filter(|cursor| {
        let suffix = rows
            .iter()
            .enumerate()
            .filter(|(index, _)| kept(*index, *cursor))
            .map(|(_, (_, message))| message.clone())
            .collect::<Vec<_>>();
        let suffix_canonical = sanitize_history_for_provider(profile, suffix);
        let suffix_stripped = history::strip_tool_results(suffix_canonical.clone()).0;
        messages_match_canonical_or_stripped(
            reduction.retained_suffix.iter(),
            &suffix_canonical,
            &suffix_stripped,
        )
    }))
}

fn messages_match_canonical_or_stripped<'a>(
    actual: impl IntoIterator<Item = &'a Message>,
    canonical: &[Message],
    stripped: &[Message],
) -> bool {
    let mut actual_iter = actual.into_iter();
    for (canonical_msg, stripped_msg) in canonical.iter().zip(stripped.iter()) {
        let Some(actual_msg) = actual_iter.next() else {
            return false;
        };
        if !message_matches_canonical_or_stripped(actual_msg, canonical_msg, stripped_msg) {
            return false;
        }
    }
    actual_iter.next().is_none() && canonical.len() == stripped.len()
}

fn message_matches_canonical_or_stripped(
    actual: &Message,
    canonical: &Message,
    stripped: &Message,
) -> bool {
    if actual == canonical {
        return true;
    }
    let (
        Message::User {
            content: actual_items,
        },
        Message::User {
            content: canonical_items,
        },
        Message::User {
            content: stripped_items,
        },
    ) = (actual, canonical, stripped)
    else {
        return false;
    };
    if actual_items.len() != canonical_items.len() || actual_items.len() != stripped_items.len() {
        return false;
    }
    actual_items
        .iter()
        .zip(canonical_items.iter())
        .zip(stripped_items.iter())
        .all(|((actual_item, canonical_item), stripped_item)| {
            if actual_item == canonical_item {
                true
            } else if let (
                gents_protocol::message::UserContent::ToolResult(actual_result),
                gents_protocol::message::UserContent::ToolResult(stripped_result),
            ) = (actual_item, stripped_item)
            {
                actual_result == stripped_result && history::is_stub_shaped(actual_result)
            } else {
                false
            }
        })
}

pub fn pair_safe_boundary(messages: &[Message], limit: usize) -> usize {
    history::pair_safe_boundary(messages, limit)
}

pub fn split_for_summary(
    messages: Vec<Message>,
    keep_recent_tokens: usize,
    provider: crate::backend_provider::BackendProviderKind,
    wire: crate::openai_wire::OpenAiWireApi,
    model: &str,
) -> Result<(Vec<Message>, Vec<Message>), CompactionError> {
    let counter = crate::provider_input::ProviderInputCounter::new(provider, wire, model);
    history::split_messages_for_summary_with_counter(messages, keep_recent_tokens, &[], &counter)
}

/// Requires published canonical messages from the session reconstruction owner.
/// `Compaction.admitted_projection_prefix_stable` proves that a closed raw turn
/// preserves its provider projection under later appends. Persisting a reduction
/// additionally requires `session_cursor_for_reduction` to resolve its exact split.
pub fn session_prefix_is_stable(messages: &[Message]) -> bool {
    messages.last().is_some_and(is_ordinary_message)
}

pub fn safe_to_reduce(messages: &[Message]) -> bool {
    session_prefix_is_stable(messages)
        && sanitize_association_with_sources(messages.to_vec())
            .into_iter()
            .map(|sourced| sourced.message)
            .eq(messages.iter().cloned())
}

fn is_ordinary_message(message: &Message) -> bool {
    match message {
        Message::Assistant { content, .. } => !content
            .iter()
            .any(|item| matches!(item, gents_protocol::message::AssistantContent::ToolCall(_))),
        Message::User { content } => !content
            .iter()
            .any(|item| matches!(item, gents_protocol::message::UserContent::ToolResult(_))),
        Message::System { .. } => false,
    }
}

#[cfg(test)]
mod candidate_sanitation_conformance {
    use super::*;
    use gents_protocol::message::{
        AssistantContent, Message, Text, ToolCall, ToolFunction, ToolResult, ToolResultContent,
        UserContent,
    };

    #[derive(serde::Deserialize)]
    struct ModeledPart {
        kind: String,
        id: u64,
    }

    #[derive(serde::Deserialize)]
    struct ModeledRow {
        role: String,
        result: Option<u64>,
        content: Vec<ModeledPart>,
    }

    fn modeled_messages(rows: Vec<ModeledRow>) -> Vec<Message> {
        rows.iter()
            .map(|row| {
                if row.role == "assistant" {
                    Message::Assistant {
                        request_id: None,
                        id: None,
                        content: row
                            .content
                            .iter()
                            .map(|part| {
                                if part.kind == "call" {
                                    AssistantContent::ToolCall(ToolCall {
                                        id: part.id.to_string(),
                                        call_id: Some(part.id.to_string()),
                                        raw_arguments: None,
                                        function: ToolFunction {
                                            name: "echo".into(),
                                            arguments: serde_json::json!({}),
                                        },
                                        signature: None,
                                        additional_params: None,
                                    })
                                } else {
                                    AssistantContent::Text(Text {
                                        text: part.id.to_string(),
                                    })
                                }
                            })
                            .collect(),
                    }
                } else if let Some(id) = row.result {
                    Message::User {
                        content: vec![UserContent::ToolResult(ToolResult {
                            id: id.to_string(),
                            call_id: Some(id.to_string()),
                            content: row
                                .content
                                .iter()
                                .map(|part| ToolResultContent::text(part.id.to_string()))
                                .collect(),
                        })],
                    }
                } else {
                    Message::User {
                        content: row
                            .content
                            .iter()
                            .map(|part| {
                                UserContent::Text(Text {
                                    text: part.id.to_string(),
                                })
                            })
                            .collect(),
                    }
                }
            })
            .collect()
    }

    #[test]
    fn generated_provider_sanitation_preserves_complete_content_and_pairs() {
        use gents_lean_vocab::families::prompt_assembly_provider_sanitation_sanitize_history_for_provider as sanitation;
        gents_lean_vocab::families::prompt_assembly_provider_sanitation_sanitize_history_for_provider::replay(|input: &sanitation::Input| {
            sanitize_history_for_provider(
                crate::provider_input::ProviderInputProfile::OpenAiChatCompletions,
                modeled_messages(gents_lean_vocab::family::recode(&input.rows)),
            )
            .into_iter()
            .map(|message| match message {
                Message::Assistant { content, .. } => sanitation::Row {
                    role: "assistant".into(),
                    result: None,
                    content: content
                        .into_iter()
                        .map(|part| match part {
                            AssistantContent::Text(text) => sanitation::Part {
                                kind: "text".into(),
                                id: text.text.parse().unwrap(),
                            },
                            AssistantContent::ToolCall(call) => sanitation::Part {
                                kind: "call".into(),
                                id: call.id.parse().unwrap(),
                            },
                            other => panic!("unexpected modeled assistant content {other:?}"),
                        })
                        .collect(),
                },
                Message::User { content } => {
                    let result = content.iter().find_map(|part| match part {
                        UserContent::ToolResult(result) => Some(result.id.parse().unwrap()),
                        _ => None,
                    });
                    sanitation::Row {
                        role: "user".into(),
                        result,
                        content: content
                            .into_iter()
                            .flat_map(|part| match part {
                                UserContent::Text(text) => vec![sanitation::Part {
                                    kind: "text".into(),
                                    id: text.text.parse().unwrap(),
                                }],
                                UserContent::ToolResult(result) => result
                                    .content
                                    .into_iter()
                                    .map(|part| match part {
                                        ToolResultContent::Text(text) => sanitation::Part {
                                            kind: "text".into(),
                                            id: text.text.parse().unwrap(),
                                        },
                                        other => panic!("unexpected modeled result {other:?}"),
                                    })
                                    .collect(),
                                other => panic!("unexpected modeled user content {other:?}"),
                            })
                            .collect(),
                    }
                }
                other => panic!("unexpected modeled message {other:?}"),
            })
            .collect()
        });
    }

    #[test]
    fn generated_safe_to_reduce_requires_closed_per_turn_pairs() {
        gents_lean_vocab::families::prompt_assembly_provider_sanitation_safe_to_reduce::replay(
            |input| {
                safe_to_reduce(&modeled_messages(gents_lean_vocab::family::recode(
                    &input.rows,
                )))
            },
        );
    }
}

#[cfg(test)]
#[path = "compaction_view_tests.rs"]
mod tests;
