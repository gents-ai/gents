use rapidhash::{HashMapExt, RapidHashMap};

use gents_protocol::message::{
    AssistantContent, Message, Text, ToolCall, ToolResult, ToolResultContent, UserContent,
};

use super::summary::dedupe_paths;
use super::FileActivity;
use crate::provider_input::ProviderInputProfile;
use crate::receipt_ids::{receipt_ids, valid_receipt_id};

#[derive(Debug)]
pub struct SourcedMessage {
    pub source_index: usize,
    pub block_indices: Vec<usize>,
    pub message: Message,
}

pub(crate) fn source_messages(messages: Vec<Message>) -> Vec<SourcedMessage> {
    messages
        .into_iter()
        .enumerate()
        .map(|(source_index, message)| SourcedMessage {
            source_index,
            block_indices: match &message {
                Message::Assistant { content, .. } => (0..content.len()).collect(),
                _ => Vec::new(),
            },
            message,
        })
        .collect()
}

fn messages_only(messages: Vec<SourcedMessage>) -> Vec<Message> {
    messages.into_iter().map(|item| item.message).collect()
}

pub fn strip_tool_results(
    messages: Vec<Message>,
) -> (Vec<Message>, FileActivity, Vec<StubReceipt>) {
    let (messages, file_activity, receipts) = strip_tool_results_sourced(source_messages(messages));
    (messages_only(messages), file_activity, receipts)
}

/// A stub the reducer reports (Lean `Compaction.reportsStub`): where it
/// replaced which result, and what it measured. Made only by stripping, so
/// text shaped like a stub never yields one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StubReceipt {
    pub source_index: usize,
    pub result_key: String,
    pub sizes: StubSizes,
}

/// The figures of `receipts` (Lean `Compaction.stripFigures`).
pub fn stubbing_figures<'a>(
    receipts: impl IntoIterator<Item = &'a StubReceipt>,
) -> gents_protocol::rendered_request::HistoryStubbing {
    receipts.into_iter().fold(
        gents_protocol::rendered_request::HistoryStubbing::default(),
        |mut figures, receipt| {
            figures.stubbed_results += 1;
            figures.original_bytes += receipt.sizes.original_bytes;
            figures.stub_bytes += receipt.sizes.stub_bytes;
            figures
        },
    )
}

/// Per-result target inspected by preservation closures (Lean
/// `Compaction.preservingSizes`).
#[derive(Debug, Clone, Copy)]
pub struct ToolResultPreserveTarget<'a> {
    pub source_index: usize,
    pub call_id: &'a str,
    pub tool_name: Option<&'a str>,
    pub original_bytes: usize,
}

pub fn strip_tool_results_sourced(
    messages: Vec<SourcedMessage>,
) -> (Vec<SourcedMessage>, FileActivity, Vec<StubReceipt>) {
    strip_tool_results_sourced_preserving(messages, |_| false)
}

pub fn strip_tool_results_sourced_preserving<F>(
    messages: Vec<SourcedMessage>,
    preserve: F,
) -> (Vec<SourcedMessage>, FileActivity, Vec<StubReceipt>)
where
    F: Fn(ToolResultPreserveTarget<'_>) -> bool,
{
    let mut receipts = Vec::new();
    let file_activity = extract_file_activity_iter(messages.iter().map(|item| &item.message));
    let mut stripped_messages = Vec::with_capacity(messages.len());
    let mut tool_calls = RapidHashMap::new();

    for SourcedMessage {
        source_index,
        block_indices,
        message,
    } in messages
    {
        match message {
            Message::Assistant {
                id,
                request_id,
                content,
            } => {
                record_tool_calls(&content, &mut tool_calls);
                stripped_messages.push(SourcedMessage {
                    source_index,
                    block_indices,
                    message: Message::Assistant {
                        request_id,
                        id,
                        content,
                    },
                });
            }
            Message::User { content } => {
                let items: Vec<UserContent> = content
                    .into_iter()
                    .map(|item| match item {
                        UserContent::ToolResult(tool_result) => {
                            let result_key = tool_result_key(&tool_result);
                            let target = ToolResultPreserveTarget {
                                source_index,
                                call_id: result_key.as_str(),
                                tool_name: tool_calls
                                    .get(&result_key)
                                    .map(|info| info.name.as_str()),
                                original_bytes: tool_result_byte_count(&tool_result),
                            };
                            if preserve(target) {
                                return UserContent::ToolResult(tool_result);
                            }
                            let (result, sizes) = strip_tool_result(tool_result, &tool_calls);
                            if sizes.reported() {
                                receipts.push(StubReceipt {
                                    source_index,
                                    result_key,
                                    sizes,
                                });
                            }
                            UserContent::ToolResult(result)
                        }
                        other => other,
                    })
                    .collect();

                stripped_messages.push(SourcedMessage {
                    source_index,
                    block_indices,
                    message: Message::User { content: items },
                });
            }
            Message::System { content } => {
                stripped_messages.push(SourcedMessage {
                    source_index,
                    block_indices,
                    message: Message::System { content },
                });
            }
        }
    }

    (stripped_messages, file_activity, receipts)
}

/// The calls a tool result's stub may name: those of the latest assistant
/// message that made any. A call id repeated in one message names its first
/// call, as the sanitizer keeps the first, so a result measures the same in
/// the raw history and in the provider view.
fn record_tool_calls(
    content: &[AssistantContent],
    tool_calls: &mut RapidHashMap<String, ToolCallInfo>,
) {
    let opens_turn = content
        .iter()
        .any(|item| matches!(item, AssistantContent::ToolCall(_)));
    if opens_turn {
        tool_calls.clear();
    }
    for item in content {
        if let AssistantContent::ToolCall(tool_call) = item {
            tool_calls
                .entry(tool_call_key(tool_call))
                .or_insert_with(|| ToolCallInfo::from(tool_call));
        }
    }
}

/// What stripping measures for one tool result: the UTF-8 bytes of its
/// payload (non-text blocks by their JSON encoding) and of the stub that
/// would replace it, and whether the payload already has a stub's shape. The
/// Lean model's `Compaction.StubSizes`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StubSizes {
    pub original_bytes: usize,
    pub stub_bytes: usize,
    pub stub_shaped: bool,
}

impl StubSizes {
    /// The no-expansion floor (Lean `Compaction.stubEligible`): a stub
    /// replaces a result only when it is strictly smaller.
    ///
    /// Dispatch receipts need no exemption from this floor: their stub keeps
    /// the receipt's `session_id` and `request_id`, so the IDs survive whether
    /// the receipt stays whole or is stubbed. With a 30-byte call id and
    /// 36-byte IDs the stub is 286 bytes. The stored compact `agent new`
    /// receipt is 268 bytes (stays verbatim) and the `agent message` receipt
    /// is 287 bytes (stubbed by 1 byte). The margins move with the call id
    /// length; the pinned receipt tests in `compaction_history_stub_ids_tests.rs`
    /// fail if the stub wording moves either receipt across the floor.
    pub fn stub_saves_bytes(self) -> bool {
        self.stub_bytes < self.original_bytes
    }

    /// Lean `Compaction.reportsStub`.
    pub fn reported(self) -> bool {
        self.stub_saves_bytes() && !self.stub_shaped
    }
}

/// Measures one tool result: its sizes and the stub that would replace it.
/// The one measurement both stripping and the tests use.
fn measure_tool_result(
    tool_result: &ToolResult,
    tool_calls: &RapidHashMap<String, ToolCallInfo>,
) -> (StubSizes, String) {
    let existing = parse_stub(tool_result);
    let stub_shaped = existing.is_some();
    let stub = stub_candidate(tool_result, existing, tool_calls);
    let sizes = StubSizes {
        original_bytes: tool_result_byte_count(tool_result),
        stub_bytes: stub.len(),
        stub_shaped,
    };
    (sizes, stub)
}

/// Measures every tool result in `messages`, in order, as
/// `strip_tool_results` measures it when deciding whether to stub it.
/// Test support: the conformance replay checks fixture sizes against it.
#[cfg(any(test, feature = "test-fixtures"))]
pub fn tool_result_stub_sizes(messages: &[Message]) -> Vec<StubSizes> {
    let mut tool_calls = RapidHashMap::new();
    let mut sizes = Vec::new();
    for message in messages {
        match message {
            Message::Assistant { content, .. } => record_tool_calls(content, &mut tool_calls),
            Message::User { content } => {
                sizes.extend(content.iter().filter_map(|item| match item {
                    UserContent::ToolResult(tool_result) => {
                        Some(measure_tool_result(tool_result, &tool_calls).0)
                    }
                    _ => None,
                }));
            }
            Message::System { .. } => {}
        }
    }
    sizes
}

fn resolved_keys_per_turn<'a>(
    len: usize,
    messages: impl IntoIterator<Item = &'a Message>,
) -> Vec<rapidhash::RapidHashSet<String>> {
    let mut per_turn = vec![rapidhash::RapidHashSet::default(); len];
    let mut active_turn: Option<usize> = None;
    for (index, message) in messages.into_iter().enumerate() {
        match message {
            Message::Assistant { .. } => active_turn = Some(index),
            Message::User { content } => {
                let mut has_plain_content = false;
                for item in content.iter() {
                    match item {
                        UserContent::ToolResult(tool_result) => {
                            if let Some(turn) = active_turn {
                                per_turn[turn].insert(tool_result_key(tool_result));
                            }
                        }
                        _ => has_plain_content = true,
                    }
                }
                if has_plain_content {
                    active_turn = None;
                }
            }
            _ => active_turn = None,
        }
    }
    per_turn
}

pub fn drop_unpaired_tool_calls(messages: Vec<Message>) -> Vec<Message> {
    messages_only(drop_unpaired_tool_calls_sourced(source_messages(messages)))
}

pub fn drop_unpaired_tool_calls_sourced(messages: Vec<SourcedMessage>) -> Vec<SourcedMessage> {
    let resolved_per_turn =
        resolved_keys_per_turn(messages.len(), messages.iter().map(|item| &item.message));

    let mut kept_messages = Vec::with_capacity(messages.len());
    for (index, sourced) in messages.into_iter().enumerate() {
        let SourcedMessage {
            source_index,
            block_indices,
            message,
        } = sourced;
        match message {
            Message::Assistant {
                id,
                request_id,
                content,
            } => {
                let resolved = &resolved_per_turn[index];
                let mut announced: rapidhash::RapidHashSet<String> =
                    rapidhash::RapidHashSet::default();
                let mut kept_indices = Vec::new();
                let kept: Vec<AssistantContent> = content
                    .into_iter()
                    .enumerate()
                    .filter_map(|(index, item)| {
                        let keep = match &item {
                            AssistantContent::ToolCall(tool_call) => {
                                let key = tool_call_key(tool_call);
                                resolved.contains(&key) && announced.insert(key)
                            }
                            _ => true,
                        };
                        if keep {
                            kept_indices.extend(block_indices.get(index).copied());
                            Some(item)
                        } else {
                            None
                        }
                    })
                    .collect();
                if !kept.is_empty() {
                    kept_messages.push(SourcedMessage {
                        source_index,
                        block_indices: kept_indices,
                        message: Message::Assistant {
                            request_id,
                            id,
                            content: kept,
                        },
                    });
                }
            }
            other => kept_messages.push(SourcedMessage {
                source_index,
                block_indices,
                message: other,
            }),
        }
    }
    kept_messages
}

pub fn drop_orphaned_tool_results(messages: Vec<Message>) -> Vec<Message> {
    messages_only(drop_orphaned_tool_results_sourced(source_messages(
        messages,
    )))
}

pub fn drop_orphaned_tool_results_sourced(messages: Vec<SourcedMessage>) -> Vec<SourcedMessage> {
    let mut pending_calls: rapidhash::RapidHashSet<String> = rapidhash::RapidHashSet::default();
    let mut kept_messages = Vec::with_capacity(messages.len());
    for SourcedMessage {
        source_index,
        block_indices,
        message,
    } in messages
    {
        match message {
            Message::Assistant {
                id,
                request_id,
                content,
            } => {
                pending_calls.clear();
                for item in content.iter() {
                    if let AssistantContent::ToolCall(tool_call) = item {
                        pending_calls.insert(tool_call_key(tool_call));
                    }
                }
                kept_messages.push(SourcedMessage {
                    source_index,
                    block_indices,
                    message: Message::Assistant {
                        request_id,
                        id,
                        content,
                    },
                });
            }
            Message::User { content } => {
                let has_plain_content = content
                    .iter()
                    .any(|item| !matches!(item, UserContent::ToolResult(_)));
                let kept: Vec<UserContent> = content
                    .into_iter()
                    .filter(|item| match item {
                        UserContent::ToolResult(tool_result) => {
                            pending_calls.remove(&tool_result_key(tool_result))
                        }
                        _ => true,
                    })
                    .collect();
                if has_plain_content {
                    pending_calls.clear();
                }
                if !kept.is_empty() {
                    kept_messages.push(SourcedMessage {
                        source_index,
                        block_indices,
                        message: Message::User { content: kept },
                    });
                }
            }
            other => {
                pending_calls.clear();
                kept_messages.push(SourcedMessage {
                    source_index,
                    block_indices,
                    message: other,
                });
            }
        }
    }
    kept_messages
}

pub fn normalize_assistant_content_order(
    profile: ProviderInputProfile,
    messages: Vec<Message>,
) -> Vec<Message> {
    messages_only(normalize_assistant_content_order_sourced(
        profile,
        source_messages(messages),
    ))
}

pub fn normalize_assistant_content_order_sourced(
    profile: ProviderInputProfile,
    messages: Vec<SourcedMessage>,
) -> Vec<SourcedMessage> {
    if profile == ProviderInputProfile::ClaudeMessages {
        return messages;
    }
    messages
        .into_iter()
        .map(|sourced| {
            let SourcedMessage {
                source_index,
                block_indices,
                message,
            } = sourced;
            let mut block_indices = block_indices;
            let message = match message {
                Message::Assistant {
                    id,
                    request_id,
                    content,
                } => {
                    let mut text = Vec::new();
                    let mut middle = Vec::new();
                    let mut calls = Vec::new();
                    for (index, item) in content.into_iter().enumerate() {
                        let position = block_indices.get(index).copied();
                        match item {
                            item @ AssistantContent::Text(_) => text.push((position, item)),
                            item @ AssistantContent::ToolCall(_) => calls.push((position, item)),
                            other => middle.push((position, other)),
                        }
                    }
                    let ordered: Vec<_> = text.into_iter().chain(middle).chain(calls).collect();
                    block_indices = ordered.iter().filter_map(|(index, _)| *index).collect();
                    let ordered = ordered.into_iter().map(|(_, item)| item).collect();
                    Message::Assistant {
                        request_id,
                        id,
                        content: ordered,
                    }
                }
                other => other,
            };
            SourcedMessage {
                source_index,
                block_indices,
                message,
            }
        })
        .collect()
}

pub fn pretruncate_tool_results(messages: Vec<Message>, max_chars: usize) -> Vec<Message> {
    messages
        .into_iter()
        .map(|message| match message {
            Message::User { content } => {
                let items: Vec<UserContent> = content
                    .into_iter()
                    .map(|item| match item {
                        UserContent::ToolResult(mut tool_result) => {
                            let truncated_contents: Vec<ToolResultContent> = tool_result
                                .content
                                .into_iter()
                                .map(|content| truncate_tool_result_content(content, max_chars))
                                .collect();
                            tool_result.content = truncated_contents;
                            UserContent::ToolResult(tool_result)
                        }
                        other => other,
                    })
                    .collect();

                Message::User { content: items }
            }
            other => other,
        })
        .collect()
}

/// Splits so that the retained suffix keeps about `keep_recent_tokens`, never
/// inside a tool pair nor after a prefix length in `unsplittable`.
pub fn split_messages_for_summary_with_counter(
    messages: Vec<Message>,
    keep_recent_tokens: usize,
    unsplittable: &[usize],
    counter: &crate::provider_input::ProviderInputCounter,
) -> Result<(Vec<Message>, Vec<Message>), super::CompactionError> {
    if messages.len() <= 1 {
        return Ok((Vec::new(), messages));
    }

    let mut low = 0usize;
    let mut high = messages.len() - 1;
    let mut split_index = messages.len() - 1;
    while low <= high {
        let index = low + (high - low) / 2;
        let fits = counter.estimate_message_request(&messages[index..])? <= keep_recent_tokens;
        if fits {
            split_index = index;
            if index == 0 {
                break;
            }
            high = index - 1;
        } else {
            low = index + 1;
        }
    }

    let raw_split_index = split_index;
    let splits = |boundary: &usize| !unsplittable.contains(boundary);
    let mut split_index = pair_safe_boundaries(&messages[..raw_split_index])
        .into_iter()
        .rev()
        .find(splits)
        .unwrap_or(0);

    let retained_tokens = counter.estimate_message_request(&messages[split_index..])?;
    if split_index < raw_split_index && retained_tokens > keep_recent_tokens {
        if let Some(next_boundary) = pair_safe_boundaries(&messages)
            .into_iter()
            .find(|boundary| *boundary > raw_split_index && splits(boundary))
        {
            split_index = next_boundary;
        }
    }

    if split_index == 0 {
        return Ok((Vec::new(), messages));
    }

    let old_messages = messages[..split_index].to_vec();
    let recent_messages = messages[split_index..].to_vec();
    Ok((old_messages, recent_messages))
}

/// A message a person or the runtime authored: not a tool result, and not an
/// earlier checkpoint.
fn is_authored(message: &Message) -> bool {
    let Message::User { content } = message else {
        return false;
    };
    content.iter().all(|item| match item {
        UserContent::ToolResult(_) => false,
        UserContent::Text(text) => !crate::prompt::is_compaction_summary(&text.text),
        _ => true,
    })
}

/// The split that closes a tool loop (Lean `Compaction.closedLoopSplit`):
/// everything before the trailing authored messages is compacted, so nothing
/// retained follows a changed prefix. `None` when nothing precedes them, or a
/// call before them has no result yet.
pub fn closed_loop_split(messages: &[Message]) -> Option<usize> {
    let authored = messages.iter().rev().take_while(|m| is_authored(m)).count();
    let split = messages.len() - authored;
    (split > 0 && pair_safe_boundaries(&messages[..split]).last() == Some(&split)).then_some(split)
}

/// The splits that close a tool loop, least compacted first: before every
/// trailing authored message ([`closed_loop_split`]), then before the last one
/// only, for authored messages that together do not fit.
pub fn closed_loop_splits(messages: &[Message]) -> [Option<usize>; 2] {
    let all = closed_loop_split(messages);
    let last = messages.len().checked_sub(1).filter(|&split| {
        split > 0
            && Some(split) != all
            && messages.last().is_some_and(is_authored)
            && pair_safe_boundaries(&messages[..split]).last() == Some(&split)
    });
    [all, last]
}

pub fn split_messages_for_summary(
    messages: Vec<Message>,
    keep_recent_tokens: usize,
) -> (Vec<Message>, Vec<Message>) {
    let counter = crate::provider_input::ProviderInputCounter::new(
        crate::backend_provider::BackendProviderKind::OpenAiCompatible,
        crate::openai_wire::OpenAiWireApi::ChatCompletions,
        "test-model",
    );
    split_messages_for_summary_with_counter(messages, keep_recent_tokens, &[], &counter)
        .expect("test provider projection should succeed")
}

pub fn pair_safe_boundary(messages: &[Message], limit: usize) -> usize {
    let limit = limit.min(messages.len());
    pair_safe_boundaries(&messages[..limit])
        .last()
        .copied()
        .unwrap_or(0)
}

pub fn pair_safe_boundaries(messages: &[Message]) -> Vec<usize> {
    let mut pending: rapidhash::RapidHashSet<String> = rapidhash::RapidHashSet::default();
    let mut boundaries = Vec::new();

    for (index, message) in messages.iter().enumerate() {
        match message {
            Message::Assistant { content, .. } => {
                pending = content
                    .iter()
                    .filter_map(|item| match item {
                        AssistantContent::ToolCall(tool_call) => Some(tool_call_key(tool_call)),
                        _ => None,
                    })
                    .collect();
            }
            Message::User { content } => {
                let has_plain_content = content
                    .iter()
                    .any(|item| !matches!(item, UserContent::ToolResult(_)));
                for item in content {
                    if let UserContent::ToolResult(tool_result) = item {
                        pending.remove(&tool_result_key(tool_result));
                    }
                }
                if has_plain_content {
                    pending.clear();
                }
            }
            Message::System { .. } => pending.clear(),
        }
        if pending.is_empty() {
            boundaries.push(index + 1);
        }
    }

    boundaries
}

pub fn extract_file_activity(messages: &[Message]) -> FileActivity {
    extract_file_activity_iter(messages.iter())
}

fn extract_file_activity_iter<'a>(messages: impl IntoIterator<Item = &'a Message>) -> FileActivity {
    let mut activity = FileActivity::default();
    let mut pending: RapidHashMap<String, ToolCallInfo> = RapidHashMap::new();

    for message in messages {
        match message {
            Message::Assistant { content, .. } => {
                let opens_turn = content
                    .iter()
                    .any(|item| matches!(item, AssistantContent::ToolCall(_)));
                if opens_turn {
                    pending.clear();
                }
                for item in content.iter() {
                    if let AssistantContent::ToolCall(tool_call) = item {
                        pending.insert(tool_call_key(tool_call), ToolCallInfo::from(tool_call));
                    }
                }
            }
            Message::User { content } => {
                for item in content.iter() {
                    if let UserContent::ToolResult(tool_result) = item {
                        if let Some(info) = pending.get(&tool_result_key(tool_result)) {
                            push_file_activity(&mut activity, info);
                        }
                    }
                }
            }
            Message::System { .. } => {}
        }
    }

    dedupe_paths(&mut activity.files_read);
    dedupe_paths(&mut activity.files_modified);
    activity.commands_run = super::bound_commands(activity.commands_run);
    activity
}

fn truncate_tool_result_content(content: ToolResultContent, max_chars: usize) -> ToolResultContent {
    match content {
        ToolResultContent::Text(text) if text.text.len() > max_chars => {
            let cut = floor_char_boundary(&text.text, max_chars);
            let truncated = format!(
                "{}… [pre-truncated {}/{} chars for compaction]",
                &text.text[..cut],
                cut,
                text.text.len()
            );
            ToolResultContent::Text(Text { text: truncated })
        }
        other => other,
    }
}

pub fn floor_char_boundary(text: &str, mut index: usize) -> usize {
    if index >= text.len() {
        return text.len();
    }
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

const STUB_HEAD: &str = "[tool: ";
const STUB_RECOVERY: &str = "full output: sessions ";
const STUB_TAIL: &str = "]";
const STUB_JOIN: &str = " — ";
const STUB_TRUNCATED: &str = ", truncated";
const STUB_REASON: &str = ", pruned for context";
const STUB_SESSION_ID: &str = ", session_id: ";
const STUB_REQUEST_ID: &str = ", request_id: ";
const MAX_STUB_ARG_BYTES: usize = 60;
const MAX_STUB_ERR_HINT_BYTES: usize = 72;
const MAX_STUB_DETAIL_BYTES: usize = 120;

const TRUNCATION_MARKERS: [&str; 4] = crate::truncation::TRUNCATION_NOTICE_PREFIXES;

/// What a stub states about the result it replaced. Rebuilding a stub from
/// these facts gives the same text, so a second pass leaves it unchanged.
struct StubFacts {
    byte_count: usize,
    truncated: bool,
    session_id: Option<String>,
    request_id: Option<String>,
    /// Text preceding `, call_id: {call_id}` inside `[tool: ...]`; validated
    /// against the real call's `{tool_name}{argument}` prefix on rebuild.
    prefix_before_call_id: Option<String>,
}

/// The IDs of a stub, read only from the fields directly after the result's
/// own `call_id` field. `head` is the stub text before the byte count;
/// `call_id` is the result's call id, taken from the result and not from the
/// text.
///
/// The anchor is the field `, call_id: {call_id}` (the rightmost one, since
/// an ID holds no space and so cannot contain it). What follows it must be,
/// in order and nothing else: an optional `, session_id: ` field, then an
/// optional `, request_id: ` field, then the end of `head`. Anything else
/// after the anchor (a longer call id such as `yz` for `y`, or other text)
/// yields no IDs, so a label inside the tool name, a tool argument such as a
/// path, or the call id itself yields nothing. Each value is validated on
/// the way in, so stub-shaped text a tool wrote can carry no more than a
/// valid ID that was already visible in that text. A `request_id` that fails
/// validation is dropped without losing the `session_id` before it. Stubs
/// written before IDs were kept have neither field and parse as before.
fn stub_ids_after_call_id(head: &str, call_id: &str) -> (Option<String>, Option<String>) {
    let Some((_, fields)) = head.rsplit_once(&format!(", call_id: {call_id}")) else {
        return (None, None);
    };
    let (session_value, rest) = match fields.strip_prefix(STUB_SESSION_ID) {
        // A valid ID holds no `,`, so the session value ends at the first one.
        Some(after) => match after.split_once(',') {
            Some((value, _)) => (Some(value), &after[value.len()..]),
            None => (Some(after), ""),
        },
        None => (None, fields),
    };
    let request_value = if rest.is_empty() {
        None
    } else if let Some(value) = rest.strip_prefix(STUB_REQUEST_ID) {
        Some(value)
    } else {
        return (None, None);
    };
    let checked = |value: Option<&str>| {
        value
            .filter(|value| valid_receipt_id(value))
            .map(str::to_owned)
    };
    (checked(session_value), checked(request_value))
}

pub(crate) fn is_stub_shaped(tool_result: &ToolResult) -> bool {
    parse_stub(tool_result).is_some()
}

fn parse_stub(tool_result: &ToolResult) -> Option<StubFacts> {
    let [ToolResultContent::Text(text)] = tool_result.content.as_slice() else {
        return None;
    };
    let (body, _recovery) = text
        .text
        .strip_prefix(STUB_HEAD)?
        .strip_suffix(STUB_TAIL)?
        .rsplit_once(&format!("{STUB_JOIN}{STUB_RECOVERY}"))?;
    let body = body.strip_suffix(STUB_REASON).unwrap_or(body);
    let (body, truncated) = match body.strip_suffix(STUB_TRUNCATED) {
        Some(head) => (head, true),
        None => (body, false),
    };
    let (head, count) = body.rsplit_once(", ")?;
    let byte_count = count.strip_suffix(" bytes")?.parse().ok()?;
    let call_id = tool_result_key(tool_result);
    let (session_id, request_id) = stub_ids_after_call_id(head, &call_id);
    let prefix_before_call_id = head
        .rsplit_once(&format!(", call_id: {call_id}"))
        .map(|(prefix, _)| prefix.to_owned());
    Some(StubFacts {
        byte_count,
        truncated,
        session_id,
        request_id,
        prefix_before_call_id,
    })
}

fn sanitize_stub_segment(raw: &str, max_bytes: usize) -> String {
    let mut cleaned = String::with_capacity(raw.len().min(max_bytes));
    let mut prev_space = false;
    for ch in raw.chars() {
        let mapped = match ch {
            '\r' | '\n' | '\t' => ' ',
            c if c.is_control() => ' ',
            ']' => ')',
            '"' => '\'',
            c => c,
        };
        if mapped == ' ' {
            if !prev_space && !cleaned.is_empty() {
                cleaned.push(' ');
                prev_space = true;
            }
        } else {
            cleaned.push(mapped);
            prev_space = false;
        }
    }
    let trimmed = cleaned.trim();
    // Neutralize any text that could shift the rightmost `, call_id:` anchor
    // or mimic the recovery sentinel.
    let safe = trimmed
        .replace(", call_id:", ", call-id:")
        .replace(STUB_JOIN, " - ");
    if safe.len() <= max_bytes {
        safe
    } else {
        let cut = floor_char_boundary(&safe, max_bytes.saturating_sub(3));
        format!("{}...", safe[..cut].trim_end())
    }
}

fn first_nonempty_line(text: &str) -> Option<&str> {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && *line != "(empty)")
}

fn extract_bash_detail(text: &str) -> Option<String> {
    if let Some(rest) = text.strip_prefix(crate::live_output::COMMAND_OUTPUT_META_PREFIX) {
        let (meta_line, body) = rest.split_once('\n').unwrap_or((rest, ""));
        let meta: serde_json::Value = serde_json::from_str(meta_line.trim()).ok()?;
        let timed_out = meta
            .get("timed_out")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let ok = meta
            .get("ok")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(true);
        let status = if timed_out {
            "timeout".to_owned()
        } else if let Some(code) = meta.get("exit_code").and_then(serde_json::Value::as_i64) {
            format!("exit {code}")
        } else if let Some(s) = meta.get("status").and_then(serde_json::Value::as_str) {
            sanitize_stub_segment(s, 24)
        } else if ok {
            "exit 0".to_owned()
        } else {
            "failed".to_owned()
        };
        if !ok || timed_out {
            let err_source = body
                .split_once("\nstderr:\n")
                .map(|(_, stderr)| stderr)
                .and_then(first_nonempty_line)
                .or_else(|| {
                    body.split_once("stdout:\n")
                        .map(|(_, stdout)| {
                            stdout.split_once("\nstderr:\n").map_or(stdout, |(s, _)| s)
                        })
                        .and_then(first_nonempty_line)
                });
            if let Some(line) = err_source {
                let hint = sanitize_stub_segment(line, MAX_STUB_ERR_HINT_BYTES);
                if !hint.is_empty() {
                    return Some(format!(", {status}, err \"{hint}\""));
                }
            }
        }
        return Some(format!(", {status}"));
    }
    if text.starts_with("command: ")
        || text.starts_with("timed out after ")
        || text.starts_with("command cancelled")
    {
        let cancelled = text.starts_with("command cancelled");
        let timed_out = text.starts_with("timed out after ");
        let exit_code = text.lines().find_map(|line| {
            line.strip_prefix("exit_code: ")
                .and_then(|v| v.trim().parse::<i64>().ok())
        });
        let status = if cancelled {
            "cancelled".to_owned()
        } else if timed_out {
            "timeout".to_owned()
        } else {
            let code = exit_code?;
            format!("exit {code}")
        };
        if cancelled || timed_out || exit_code.is_some_and(|c| c != 0) {
            let err_source = text
                .split_once("\nstderr:\n")
                .map(|(_, stderr)| stderr)
                .and_then(first_nonempty_line);
            if let Some(line) = err_source {
                let hint = sanitize_stub_segment(line, MAX_STUB_ERR_HINT_BYTES);
                if !hint.is_empty() {
                    return Some(format!(", {status}, err \"{hint}\""));
                }
            }
        }
        return Some(format!(", {status}"));
    }
    None
}

fn extract_script_detail(text: &str) -> Option<String> {
    let rest = [
        "plugin gents/script failed:",
        "plugin gents/script timed out:",
        "plugin gents/script ran out of fuel:",
        "plugin gents/script exceeded memory limit:",
        "plugin gents/script was refused:",
        "plugin gents/script did not return a result:",
    ]
    .into_iter()
    .find_map(|prefix| text.strip_prefix(prefix))?;
    let hint = first_nonempty_line(rest)
        .map(|line| sanitize_stub_segment(line, MAX_STUB_ERR_HINT_BYTES))
        .filter(|h| !h.is_empty());
    match hint {
        Some(h) => Some(format!(", err \"{h}\"")),
        None => Some(", failed".to_owned()),
    }
}

fn extract_result_detail(tool_name: &str, tool_result: &ToolResult) -> Option<String> {
    let text = single_text(tool_result)?;
    let detail = if tool_name == "script" {
        extract_script_detail(text)
    } else {
        extract_bash_detail(text)
    }?;
    if detail.len() <= MAX_STUB_DETAIL_BYTES {
        Some(detail)
    } else {
        let cut = floor_char_boundary(&detail, MAX_STUB_DETAIL_BYTES.saturating_sub(4));
        if detail.contains("err \"") {
            Some(format!("{}...\"", detail[..cut].trim_end()))
        } else {
            Some(format!("{}...", detail[..cut].trim_end()))
        }
    }
}

fn validated_existing_detail(prefix_before_call_id: &str, expected_prefix: &str) -> Option<String> {
    let suffix = prefix_before_call_id.strip_prefix(expected_prefix)?;
    if suffix.is_empty() || !suffix.starts_with(", ") || suffix.len() > MAX_STUB_DETAIL_BYTES {
        return None;
    }
    if suffix.contains(", call_id:")
        || suffix.contains(STUB_JOIN)
        || suffix.chars().any(|c| c.is_control() || c == ']')
    {
        return None;
    }
    Some(suffix.to_owned())
}

fn strip_tool_result(
    mut tool_result: ToolResult,
    tool_calls: &RapidHashMap<String, ToolCallInfo>,
) -> (ToolResult, StubSizes) {
    let (sizes, stub) = measure_tool_result(&tool_result, tool_calls);
    if sizes.stub_saves_bytes() {
        tool_result.content = vec![ToolResultContent::Text(Text { text: stub })];
    }
    (tool_result, sizes)
}

/// The stub that would replace `tool_result`. A result that already is a
/// stub rebuilds to itself, so it is never replaced again.
fn stub_candidate(
    tool_result: &ToolResult,
    existing: Option<StubFacts>,
    tool_calls: &RapidHashMap<String, ToolCallInfo>,
) -> String {
    let byte_count = existing
        .as_ref()
        .map_or_else(|| tool_result_byte_count(tool_result), |it| it.byte_count);
    let truncated = existing
        .as_ref()
        .map_or_else(|| tool_result_was_truncated(tool_result), |it| it.truncated);
    let call_id = tool_result_key(tool_result);
    let info = tool_calls.get(&call_id);
    let tool_name = info.map_or("unknown", |info| info.name.as_str());
    let argument = info
        .and_then(|info| {
            info.file_path
                .as_deref()
                .or(info.command_summary.as_deref())
        })
        .map(|arg| format!("({arg})"))
        .unwrap_or_default();
    let expected_prefix = format!("{tool_name}{argument}");
    let detail = match existing.as_ref() {
        Some(facts) => facts
            .prefix_before_call_id
            .as_deref()
            .and_then(|prefix| validated_existing_detail(prefix, &expected_prefix)),
        None => extract_result_detail(tool_name, tool_result),
    }
    .unwrap_or_default();
    let (session_id, request_id) = match existing {
        Some(facts) => (facts.session_id, facts.request_id),
        None => single_text(tool_result).map_or((None, None), receipt_ids),
    };
    let truncated = if truncated { STUB_TRUNCATED } else { "" };
    let session = session_id
        .map(|id| format!("{STUB_SESSION_ID}{id}"))
        .unwrap_or_default();
    let request = request_id
        .map(|id| format!("{STUB_REQUEST_ID}{id}"))
        .unwrap_or_default();

    let recovery_call_id = info
        .and_then(|info| info.recovery_call_id.as_deref())
        .unwrap_or(&call_id);
    let recovery = recovery_arguments(recovery_call_id);
    format!(
        "{STUB_HEAD}{expected_prefix}{detail}, call_id: {call_id}{session}{request}, \
         {byte_count} bytes{truncated}{STUB_REASON}{STUB_JOIN}{STUB_RECOVERY}{recovery}{STUB_TAIL}"
    )
}

/// The text of a result that is exactly one text block.
fn single_text(tool_result: &ToolResult) -> Option<&str> {
    match tool_result.content.as_slice() {
        [ToolResultContent::Text(text)] => Some(text.text.as_str()),
        _ => None,
    }
}

fn tool_result_byte_count(tool_result: &ToolResult) -> usize {
    tool_result
        .content
        .iter()
        .map(|content| match content {
            ToolResultContent::Text(text) => text.text.len(),
            other => serde_json::to_string(other).map_or(0, |value| value.len()),
        })
        .sum()
}

fn tool_result_was_truncated(tool_result: &ToolResult) -> bool {
    tool_result.content.iter().any(|content| match content {
        ToolResultContent::Text(text) => TRUNCATION_MARKERS
            .iter()
            .any(|marker| text.text.contains(marker)),
        _ => false,
    })
}

fn push_file_activity(activity: &mut FileActivity, info: &ToolCallInfo) {
    if let Some(path) = &info.file_path {
        if info.is_write {
            activity.files_modified.push(path.clone());
        } else if info.is_read {
            activity.files_read.push(path.clone());
        }
    } else if info.name == SHELL_TOOL {
        activity.commands_run.extend(info.command_summary.clone());
    }
}

fn recovery_arguments(call_id: &str) -> serde_json::Value {
    serde_json::json!({"argv": ["output"], "options": {"call_id": call_id}})
}

/// How to read `tool_call`'s output again.
pub(super) fn output_recovery(tool_call: &ToolCall) -> String {
    let recovered =
        extract_recovery_call_id(&tool_call.function.name, &tool_call.function.arguments);
    let call_id = recovered.unwrap_or_else(|| tool_call_key(tool_call));
    format!("sessions {}", recovery_arguments(&call_id))
}

pub(super) fn tool_call_key(tool_call: &ToolCall) -> String {
    tool_call
        .call_id
        .clone()
        .unwrap_or_else(|| tool_call.id.clone())
}

/// The keys of the tool results `message` carries.
pub(crate) fn tool_result_keys(message: &Message) -> impl Iterator<Item = String> + '_ {
    let content = match message {
        Message::User { content } => content.as_slice(),
        _ => &[],
    };
    content.iter().filter_map(|item| match item {
        UserContent::ToolResult(result) => Some(tool_result_key(result)),
        _ => None,
    })
}

pub(crate) fn tool_result_key(tool_result: &ToolResult) -> String {
    tool_result
        .call_id
        .clone()
        .unwrap_or_else(|| tool_result.id.clone())
}

#[derive(Debug, Clone)]
struct ToolCallInfo {
    name: String,
    file_path: Option<String>,
    command_summary: Option<String>,
    recovery_call_id: Option<String>,
    is_read: bool,
    is_write: bool,
}

const SHELL_TOOL: &str = "bash";

fn extract_command_summary(name: &str, arguments: &serde_json::Value) -> Option<String> {
    if name == SHELL_TOOL {
        let cmd = arguments
            .get("command")
            .and_then(serde_json::Value::as_str)?;
        let mut combined = cmd.to_owned();
        if let Some(args) = arguments.get("args").and_then(serde_json::Value::as_array) {
            for arg in args.iter().filter_map(serde_json::Value::as_str) {
                combined.push(' ');
                combined.push_str(arg);
            }
        }
        let summary = sanitize_stub_segment(&combined, MAX_STUB_ARG_BYTES);
        return (!summary.is_empty()).then_some(summary);
    }
    if name == "script" {
        if let Some(topic) = arguments.get("help").and_then(serde_json::Value::as_str) {
            let s = sanitize_stub_segment(&format!("help:{topic}"), MAX_STUB_ARG_BYTES);
            return (!s.is_empty()).then_some(s);
        }
        if let Some(query) = arguments
            .get("discover")
            .and_then(serde_json::Value::as_str)
        {
            let s = sanitize_stub_segment(&format!("discover:{query}"), MAX_STUB_ARG_BYTES);
            return (!s.is_empty()).then_some(s);
        }
    }
    None
}

fn extract_recovery_call_id(name: &str, arguments: &serde_json::Value) -> Option<String> {
    if name != "sessions" {
        return None;
    }
    let argv = arguments
        .get("argv")
        .and_then(serde_json::Value::as_array)?;
    if argv.first().and_then(serde_json::Value::as_str) != Some("output") {
        return None;
    }
    let raw = arguments
        .get("options")
        .and_then(|o| o.get("call_id"))
        .and_then(serde_json::Value::as_str)
        .or_else(|| argv.get(1).and_then(serde_json::Value::as_str))?;
    valid_receipt_id(raw).then(|| raw.to_owned())
}

pub fn is_read_tool(name: &str) -> bool {
    matches!(
        name,
        "list_files" | "glob" | "grep" | "read" | "cat" | "search" | "find"
    )
}

pub fn is_write_tool(name: &str) -> bool {
    matches!(name, "write" | "edit" | "replace" | "apply_patch")
}

impl From<&ToolCall> for ToolCallInfo {
    fn from(tool_call: &ToolCall) -> Self {
        let arguments = &tool_call.function.arguments;
        let file_path = arguments
            .get("file_path")
            .or_else(|| arguments.get("path"))
            .and_then(|value| value.as_str())
            .map(ToOwned::to_owned);
        let name = tool_call.function.name.clone();
        let command_summary = extract_command_summary(&name, arguments);
        let recovery_call_id = extract_recovery_call_id(&name, arguments);
        if name == gents_protocol::tool_names::DB_TOOL_NAME {
            let argv: Vec<String> = arguments
                .get("argv")
                .and_then(|value| value.as_array())
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| item.as_str().map(ToOwned::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            let read_only = gents_protocol::tool_names::db_is_read_footprint(&argv);
            return Self {
                is_read: read_only,
                is_write: !read_only,
                name,
                file_path,
                command_summary,
                recovery_call_id,
            };
        }
        // A dry-run preview writes nothing; credit only the read.
        let dry_run = arguments
            .get("dry_run")
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        let writes = is_write_tool(&name);

        Self {
            is_read: is_read_tool(&name) || (writes && dry_run),
            is_write: writes && !dry_run,
            name,
            file_path,
            command_summary,
            recovery_call_id,
        }
    }
}

#[cfg(test)]
#[path = "compaction_history_stub_ids_tests.rs"]
mod stub_ids_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use gents_protocol::message::ToolFunction;
    use serde_json::json;

    fn db_call(argv: serde_json::Value) -> ToolCallInfo {
        ToolCallInfo::from(&ToolCall {
            id: "call-1".into(),
            call_id: None,
            function: ToolFunction {
                name: gents_protocol::tool_names::DB_TOOL_NAME.into(),
                arguments: json!({"argv": argv}),
            },
            raw_arguments: None,
            signature: None,
            additional_params: None,
        })
    }

    #[test]
    fn db_tool_calls_classify_by_read_footprint() {
        for read_argv in [
            json!(["help"]),
            json!(["query", "find"]),
            json!(["schema", "collection", "list"]),
            json!(["p2p", "status"]),
        ] {
            let info = db_call(read_argv.clone());
            assert!(info.is_read && !info.is_write, "{read_argv}: {info:?}");
        }
        for write_argv in [
            json!(["mutate", "create"]),
            json!(["schema", "collection", "create"]),
            json!(["p2p", "pairings", "apply"]),
        ] {
            let info = db_call(write_argv.clone());
            assert!(!info.is_read && info.is_write, "{write_argv}: {info:?}");
        }
    }

    #[test]
    fn shell_commands_are_listed_once_each_at_their_newest_position() {
        use gents_protocol::message::{
            AssistantContent, Text, ToolResult, ToolResultContent, UserContent,
        };

        let pair = |index: usize, command: &str| {
            let id = format!("call-{index}");
            [
                Message::Assistant {
                    id: None,
                    request_id: None,
                    content: vec![AssistantContent::ToolCall(ToolCall {
                        id: id.clone(),
                        call_id: Some(id.clone()),
                        function: ToolFunction {
                            name: "bash".into(),
                            arguments: json!({"command": command}),
                        },
                        raw_arguments: None,
                        signature: None,
                        additional_params: None,
                    })],
                },
                Message::User {
                    content: vec![UserContent::ToolResult(ToolResult {
                        id: id.clone(),
                        call_id: Some(id),
                        content: vec![ToolResultContent::Text(Text { text: "ok".into() })],
                    })],
                },
            ]
        };
        let messages: Vec<Message> = ["ls", "git status", "ls"]
            .iter()
            .enumerate()
            .flat_map(|(index, command)| pair(index, command))
            .collect();
        let activity = extract_file_activity(&messages);
        assert_eq!(activity.commands_run, ["git status", "ls"]);
        assert!(activity.files_read.is_empty() && activity.files_modified.is_empty());
    }

    #[test]
    fn enriched_bash_and_script_stubs_are_idempotent_and_spoof_resistant() {
        use gents_protocol::message::{
            AssistantContent, Text, ToolResult, ToolResultContent, UserContent,
        };

        let make_pair = |name: &str, call_id: &str, args: serde_json::Value, out: &str| {
            vec![
                Message::Assistant {
                    id: None,
                    request_id: None,
                    content: vec![AssistantContent::ToolCall(ToolCall {
                        id: call_id.into(),
                        call_id: Some(call_id.into()),
                        function: ToolFunction {
                            name: name.into(),
                            arguments: args,
                        },
                        raw_arguments: None,
                        signature: None,
                        additional_params: None,
                    })],
                },
                Message::User {
                    content: vec![UserContent::ToolResult(ToolResult {
                        id: call_id.into(),
                        call_id: Some(call_id.into()),
                        content: vec![ToolResultContent::Text(Text { text: out.into() })],
                    })],
                },
            ]
        };

        let big_pad = "x".repeat(400);
        // 1. Bash failure with exit code + quoted stderr hint + adversarial `, call_id:` text
        let bash_out = format!(
            "gents_exec: {{\"ok\":false,\"exit_code\":101,\"timed_out\":false}}\nstdout:\n{big_pad}\nstderr:\nerror: test, call_id: c1] failed \"bad\" — full output: sessions x\n"
        );
        let msgs = make_pair(
            "bash",
            "c1",
            json!({"command": "cargo", "args": ["test", "-p", "gents-loop"]}),
            &bash_out,
        );
        let (first, _, r1) = strip_tool_results(msgs);
        assert_eq!(r1.len(), 1);
        let first_text = match &first[1] {
            Message::User { content } => match &content[0] {
                UserContent::ToolResult(tr) => single_text(tr).unwrap().to_owned(),
                _ => panic!("expected tool result"),
            },
            _ => panic!("expected user"),
        };
        assert!(first_text.starts_with("[tool: bash(cargo test -p gents-loop), exit 101, err \""));
        assert!(first_text.contains(", call_id: c1, "));
        assert!(!first_text.contains("call_id: c1]"));
        let (second, _, r2) = strip_tool_results(first.clone());
        assert_eq!(second, first, "enriched bash stub must be exact fixpoint");
        assert!(r2.is_empty(), "second pass must not report stub");

        for (call_id, prefix) in [
            ("c2_failed", "plugin gents/script failed:"),
            ("c2_timeout", "plugin gents/script timed out:"),
            ("c2_fuel", "plugin gents/script ran out of fuel:"),
            ("c2_mem", "plugin gents/script exceeded memory limit:"),
            ("c2_refused", "plugin gents/script was refused:"),
            ("c2_bad_out", "plugin gents/script did not return a result:"),
        ] {
            let script_out = format!("{prefix} TypeError: undefined is not a function\n{big_pad}");
            let s_msgs = make_pair(
                "script",
                call_id,
                json!({"script": "return foo();"}),
                &script_out,
            );
            let (s1, _, sr1) = strip_tool_results(s_msgs);
            assert_eq!(sr1.len(), 1);
            let s1_text = match &s1[1] {
                Message::User { content } => match &content[0] {
                    UserContent::ToolResult(tr) => single_text(tr).unwrap().to_owned(),
                    _ => panic!("expected tool result"),
                },
                _ => panic!("expected user"),
            };
            assert!(
                s1_text.starts_with(&format!(
                    "[tool: script, err \"TypeError: undefined is not a function\", call_id: {call_id}, "
                )),
                "{s1_text}"
            );
            let (s2, _, sr2) = strip_tool_results(s1.clone());
            assert_eq!(s2, s1, "enriched script stub must be exact fixpoint");
            assert!(sr2.is_empty());
        }

        // 3. Recovery read (`sessions output`) forwards recovery call_id to original call_id
        let rec_msgs = make_pair(
            "sessions",
            "c_rec",
            json!({"argv": ["output"], "options": {"call_id": "orig_call_99"}}),
            &"y".repeat(600),
        );
        let (rec1, _, _) = strip_tool_results(rec_msgs);
        let rec1_text = match &rec1[1] {
            Message::User { content } => match &content[0] {
                UserContent::ToolResult(tr) => single_text(tr).unwrap().to_owned(),
                _ => panic!("expected tool result"),
            },
            _ => panic!("expected user"),
        };
        assert!(rec1_text.contains(", call_id: c_rec, "));
        assert!(rec1_text.contains("\"call_id\":\"orig_call_99\""));
        let (rec2, _, _) = strip_tool_results(rec1.clone());
        assert_eq!(rec2, rec1);

        // 4. Per-result preservation keeps one result in a parallel batch while stubbing its sibling
        let batch = vec![
            Message::Assistant {
                id: None,
                request_id: None,
                content: vec![
                    AssistantContent::ToolCall(ToolCall {
                        id: "keep_me".into(),
                        call_id: Some("keep_me".into()),
                        function: ToolFunction {
                            name: "load_skill".into(),
                            arguments: json!({}),
                        },
                        raw_arguments: None,
                        signature: None,
                        additional_params: None,
                    }),
                    AssistantContent::ToolCall(ToolCall {
                        id: "stub_me".into(),
                        call_id: Some("stub_me".into()),
                        function: ToolFunction {
                            name: "read".into(),
                            arguments: json!({"path": "a.rs"}),
                        },
                        raw_arguments: None,
                        signature: None,
                        additional_params: None,
                    }),
                ],
            },
            Message::User {
                content: vec![
                    UserContent::ToolResult(ToolResult {
                        id: "keep_me".into(),
                        call_id: Some("keep_me".into()),
                        content: vec![ToolResultContent::Text(Text {
                            text: "k".repeat(4_000),
                        })],
                    }),
                    UserContent::ToolResult(ToolResult {
                        id: "stub_me".into(),
                        call_id: Some("stub_me".into()),
                        content: vec![ToolResultContent::Text(Text {
                            text: "s".repeat(4_000),
                        })],
                    }),
                ],
            },
        ];
        let (out, _, receipts) =
            strip_tool_results_sourced_preserving(source_messages(batch), |target| {
                target.tool_name == Some("load_skill")
            });
        assert_eq!(receipts.len(), 1);
        assert_eq!(receipts[0].result_key, "stub_me");
        if let Message::User { content } = &out[1].message {
            match (&content[0], &content[1]) {
                (UserContent::ToolResult(kept), UserContent::ToolResult(stubbed)) => {
                    assert_eq!(single_text(kept).unwrap().len(), 4_000);
                    assert!(single_text(stubbed)
                        .unwrap()
                        .starts_with("[tool: read(a.rs), call_id: stub_me"));
                }
                _ => panic!("expected two tool results"),
            }
        } else {
            panic!("expected user message");
        }
    }
}
