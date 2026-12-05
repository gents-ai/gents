use gents_protocol::message::{AssistantContent, Message, ReasoningContent, UserContent};
use gents_session::session::SequencedMessage;
use sha2::{Digest as _, Sha256};

use crate::external_import::chunking::{PreparedChunk, CHUNK_CHARS};

const CHUNK_OVERLAP_CHARS: usize = 300;
const TOOL_ARG_SUMMARY_CHARS: usize = 160;

#[derive(Debug, Clone)]
pub(crate) struct RenderedNativeMessage {
    pub sequence: i64,
    pub entry: String,
}

pub(crate) fn render_native_messages(messages: &[SequencedMessage]) -> Vec<RenderedNativeMessage> {
    messages
        .iter()
        .filter_map(|item| {
            let entry = render_message_entry(&item.message)?;
            Some(RenderedNativeMessage {
                sequence: i64::from(item.sequence),
                entry,
            })
        })
        .collect()
}

pub(crate) fn build_native_chunks(
    session_id: &str,
    session_title: Option<&str>,
    starting_chunk_index: i64,
    rendered: &[RenderedNativeMessage],
    target_end_seq: i64,
) -> Vec<PreparedChunk> {
    if rendered.is_empty() {
        return Vec::new();
    }

    let mut chunks = Vec::new();
    let mut next_index = starting_chunk_index;
    let mut buffer = String::new();
    let mut start_seq: Option<i64> = None;
    let mut end_seq: i64 = 0;

    if starting_chunk_index == 1 {
        if let Some(title) = session_title.map(str::trim).filter(|t| !t.is_empty()) {
            buffer.push_str("Title: ");
            buffer.push_str(title);
        }
    }

    for item in rendered {
        if item.entry.chars().count() > CHUNK_CHARS {
            flush_chunk(
                session_id,
                &mut chunks,
                &mut next_index,
                &mut buffer,
                &mut start_seq,
                end_seq,
            );
            for piece in split_chars(&item.entry, CHUNK_CHARS, CHUNK_OVERLAP_CHARS) {
                chunks.push(PreparedChunk {
                    chunk_index: next_index,
                    turn_start: item.sequence,
                    turn_end: item.sequence,
                    content_hash: chunk_hash(session_id, &piece),
                    text: piece,
                });
                next_index += 1;
            }
            continue;
        }
        let projected_chars = buffer.chars().count() + item.entry.chars().count() + 2;
        if !buffer.is_empty() && start_seq.is_some() && projected_chars > CHUNK_CHARS {
            flush_chunk(
                session_id,
                &mut chunks,
                &mut next_index,
                &mut buffer,
                &mut start_seq,
                end_seq,
            );
        }
        if start_seq.is_none() {
            start_seq = Some(item.sequence);
        }
        end_seq = item.sequence;
        if !buffer.is_empty() {
            buffer.push_str("\n\n");
        }
        buffer.push_str(&item.entry);
    }

    flush_chunk(
        session_id,
        &mut chunks,
        &mut next_index,
        &mut buffer,
        &mut start_seq,
        end_seq,
    );

    // Ensure trailing non-text messages in `(snapshot_watermark ..= target_end_seq]`
    // still advance the durable `max_turn_end` watermark so sweeps never rescan them.
    if let Some(last) = chunks.last_mut() {
        if target_end_seq > last.turn_end {
            last.turn_end = target_end_seq;
        }
    }

    chunks
}

fn render_message_entry(message: &Message) -> Option<String> {
    match message {
        Message::System { content } => {
            let trimmed = content.trim();
            (!trimmed.is_empty()).then(|| format!("System: {trimmed}"))
        }
        Message::User { content } => {
            let mut parts = Vec::new();
            for block in content {
                if let UserContent::Text(text) = block {
                    let trimmed = text.text.trim();
                    if !trimmed.is_empty() {
                        parts.push(trimmed.to_owned());
                    }
                }
            }
            (!parts.is_empty()).then(|| format!("User: {}", parts.join("\n")))
        }
        Message::Assistant { content, .. } => {
            let mut parts = Vec::new();
            for block in content {
                match block {
                    AssistantContent::Text(text) => {
                        let trimmed = text.text.trim();
                        if !trimmed.is_empty() {
                            parts.push(trimmed.to_owned());
                        }
                    }
                    AssistantContent::ToolCall(call) => {
                        let name = call.function.name.trim();
                        if !name.is_empty() {
                            let arg_preview = summarize_tool_args(&call.function.arguments);
                            if arg_preview.is_empty() {
                                parts.push(format!("[tool: {name}]"));
                            } else {
                                parts.push(format!("[tool: {name} {arg_preview}]"));
                            }
                        }
                    }
                    AssistantContent::Reasoning(reasoning) => {
                        for item in &reasoning.content {
                            if let ReasoningContent::Summary(summary) = item {
                                let trimmed = summary.trim();
                                if !trimmed.is_empty() {
                                    parts.push(trimmed.to_owned());
                                }
                            }
                        }
                    }
                    AssistantContent::Image(_) => {}
                }
            }
            (!parts.is_empty()).then(|| format!("Assistant: {}", parts.join("\n")))
        }
    }
}

fn summarize_tool_args(args: &serde_json::Value) -> String {
    let Some(map) = args.as_object() else {
        return String::new();
    };
    const INTERESTING_KEYS: &[&str] = &[
        "path",
        "file_path",
        "query",
        "command",
        "url",
        "pattern",
        "session_id",
    ];
    let mut bits = Vec::new();
    for key in INTERESTING_KEYS {
        if let Some(val) = map.get(*key).and_then(serde_json::Value::as_str) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                bits.push(format!("{key}={}", truncate_chars(trimmed, 80)));
            }
        }
    }
    truncate_chars(&bits.join(" "), TOOL_ARG_SUMMARY_CHARS)
}

fn flush_chunk(
    session_id: &str,
    chunks: &mut Vec<PreparedChunk>,
    next_index: &mut i64,
    buffer: &mut String,
    start_seq: &mut Option<i64>,
    end_seq: i64,
) {
    let text = buffer.trim();
    if text.is_empty() {
        buffer.clear();
        *start_seq = None;
        return;
    }
    let turn_start = start_seq.unwrap_or(end_seq.max(1));
    chunks.push(PreparedChunk {
        chunk_index: *next_index,
        turn_start,
        turn_end: end_seq.max(turn_start),
        content_hash: chunk_hash(session_id, text),
        text: text.to_owned(),
    });
    *next_index += 1;
    buffer.clear();
    *start_seq = None;
}

fn split_chars(text: &str, max_chars: usize, overlap: usize) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max_chars {
        return vec![text.to_owned()];
    }
    let step = max_chars.saturating_sub(overlap).max(1);
    let mut parts = Vec::new();
    let mut start = 0;
    while start < chars.len() {
        let end = (start + max_chars).min(chars.len());
        let slice: String = chars[start..end].iter().collect();
        if !slice.trim().is_empty() {
            parts.push(slice);
        }
        if end == chars.len() {
            break;
        }
        start += step;
    }
    parts
}

fn truncate_chars(input: &str, max_chars: usize) -> String {
    let mut iter = input.chars();
    let collected: String = iter.by_ref().take(max_chars).collect();
    if iter.next().is_some() {
        format!("{collected}...")
    } else {
        collected
    }
}

fn chunk_hash(session_id: &str, text: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(session_id.as_bytes());
    hasher.update(b":");
    hasher.update(text.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}
