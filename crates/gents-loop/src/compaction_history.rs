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
    F: Fn(usize) -> bool,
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
                let keep_verbatim = preserve(source_index);
                let items: Vec<UserContent> = content
                    .into_iter()
                    .map(|item| match item {
                        UserContent::ToolResult(tool_result) if !keep_verbatim => {
                            let result_key = tool_result_key(&tool_result);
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
    /// 36-byte IDs the stub is 266 bytes. The stored compact `agent new`
    /// receipt is 268 bytes and the `agent message` receipt 287 bytes, so
    /// both are stubbed, `agent new` by a margin of only 2 bytes. The margins
    /// move with the call id length; the pinned receipt tests in
    /// `compaction_history_stub_ids_tests.rs` fail if the stub wording moves
    /// either receipt across the floor.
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

pub fn split_messages_for_summary_with_counter(
    messages: Vec<Message>,
    keep_recent_tokens: usize,
    counter: &crate::provider_input::ProviderInputCounter,
) -> Result<(Vec<Message>, Vec<Message>), super::CompactionError> {
    split_messages_for_summary_with_counter_bounded(messages, keep_recent_tokens, counter, None)
}

pub fn split_messages_for_summary_with_counter_bounded(
    messages: Vec<Message>,
    keep_recent_tokens: usize,
    counter: &crate::provider_input::ProviderInputCounter,
    max_compacted_prefix_messages: Option<usize>,
) -> Result<(Vec<Message>, Vec<Message>), super::CompactionError> {
    if messages.len() <= 1 {
        if max_compacted_prefix_messages.is_some() {
            return Err(super::ReductionError::CannotFit.into());
        }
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
    let mut split_index = pair_safe_boundary(&messages, raw_split_index);

    if let Some(max_prefix) = max_compacted_prefix_messages {
        split_index = protected_pair_safe_split_index(&messages, raw_split_index, max_prefix)
            .ok_or(super::ReductionError::CannotFit)?;
    }

    let retained_tokens = counter.estimate_message_request(&messages[split_index..])?;
    if max_compacted_prefix_messages.is_none()
        && split_index < raw_split_index
        && retained_tokens > keep_recent_tokens
        && pair_safe_boundary(&messages, messages.len()) == messages.len()
    {
        split_index = messages.len();
    }

    if split_index == 0 {
        return Ok((Vec::new(), messages));
    }

    let old_messages = messages[..split_index].to_vec();
    let recent_messages = messages[split_index..].to_vec();
    Ok((old_messages, recent_messages))
}

pub fn protected_pair_safe_split_index(
    messages: &[Message],
    raw_split_index: usize,
    max_prefix: usize,
) -> Option<usize> {
    let split =
        pair_safe_boundary(messages, raw_split_index).min(pair_safe_boundary(messages, max_prefix));
    (split > 0).then_some(split)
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
    split_messages_for_summary_with_counter(messages, keep_recent_tokens, &counter)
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
const STUB_SESSION_ID: &str = ", session_id: ";
const STUB_REQUEST_ID: &str = ", request_id: ";

const TRUNCATION_MARKERS: [&str; 4] = crate::truncation::TRUNCATION_NOTICE_PREFIXES;

/// What a stub states about the result it replaced. Rebuilding a stub from
/// these facts gives the same text, so a second pass leaves it unchanged.
struct StubFacts {
    byte_count: usize,
    truncated: bool,
    session_id: Option<String>,
    request_id: Option<String>,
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

fn parse_stub(tool_result: &ToolResult) -> Option<StubFacts> {
    let [ToolResultContent::Text(text)] = tool_result.content.as_slice() else {
        return None;
    };
    let (body, _recovery) = text
        .text
        .strip_prefix(STUB_HEAD)?
        .strip_suffix(STUB_TAIL)?
        .rsplit_once(&format!("{STUB_JOIN}{STUB_RECOVERY}"))?;
    let (body, truncated) = match body.strip_suffix(STUB_TRUNCATED) {
        Some(head) => (head, true),
        None => (body, false),
    };
    let (head, count) = body.rsplit_once(", ")?;
    let byte_count = count.strip_suffix(" bytes")?.parse().ok()?;
    let (session_id, request_id) = stub_ids_after_call_id(head, &tool_result_key(tool_result));
    Some(StubFacts {
        byte_count,
        truncated,
        session_id,
        request_id,
    })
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
    let (session_id, request_id) = match existing {
        Some(facts) => (facts.session_id, facts.request_id),
        None => single_text(tool_result).map_or((None, None), receipt_ids),
    };

    let call_id = tool_result_key(tool_result);
    let info = tool_calls.get(&call_id);
    let tool_name = info.map_or("unknown", |info| info.name.as_str());
    let argument = info
        .and_then(|info| info.file_path.as_deref())
        .map(|path| format!("({path})"))
        .unwrap_or_default();
    let truncated = if truncated { STUB_TRUNCATED } else { "" };
    let session = session_id
        .map(|id| format!("{STUB_SESSION_ID}{id}"))
        .unwrap_or_default();
    let request = request_id
        .map(|id| format!("{STUB_REQUEST_ID}{id}"))
        .unwrap_or_default();

    let recovery = serde_json::json!({"argv": ["output"], "options": {"call_id": call_id}});
    format!(
        "{STUB_HEAD}{tool_name}{argument}, call_id: {call_id}{session}{request}, \
         {byte_count} bytes{truncated}{STUB_JOIN}{STUB_RECOVERY}{recovery}{STUB_TAIL}"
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
    }
}

fn tool_call_key(tool_call: &ToolCall) -> String {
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
    is_read: bool,
    is_write: bool,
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
}
