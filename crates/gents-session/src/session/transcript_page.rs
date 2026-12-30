//! One page of a session's messages, for every reader of a transcript.

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use gents_protocol::document_query::{
    fields::agent_message as fields, session_scope, Direction, Filter, Query, Selection,
};
use gents_protocol::operations::session::{
    HistorySelectionError, SessionHistoryInput, SessionHistoryMessage, SessionHistoryPage,
};
use gents_protocol::output::rows::{decode_transcript_message_row, AGENT_MESSAGE_FIELDS};
use gents_store::config_client::ConfigApplyTxn;
use rapidhash::RapidHashMap;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::tool_presentation::{
    cached_failed_tool_output_in_txn, format_transcript_tool_result, harvest_page_tool_outputs,
    insert_failed_tool_fields, load_tool_call_outcomes_in_txn, ToolCallOutcomeRow,
};
use super::TxnCanonicalReader;

const DEFAULT_MESSAGES: u32 = 10;
const LONGEST_PAGE: u32 = 50;
/// Characters of one message on one page.
const TEXT_PART: usize = 8000;

/// Lean `SessionHistoryPaging.Position`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Position {
    sequence: u32,
    offset: usize,
}

/// Lean `SessionHistoryPaging.start`.
fn start(cursor: Option<Position>, from_sequence: Option<u32>) -> Position {
    let lower = Position {
        sequence: from_sequence.unwrap_or(0),
        offset: 0,
    };
    cursor
        .filter(|cursor| cursor.sequence >= lower.sequence)
        .unwrap_or(lower)
}

/// Lean `SessionHistoryPaging.next`.
fn next(read: Position, length: usize, part: usize) -> Position {
    let end = read.offset.saturating_add(part);
    if end < length {
        Position {
            offset: end,
            ..read
        }
    } else {
        Position {
            sequence: read.sequence.saturating_add(1),
            offset: 0,
        }
    }
}

/// A message's `created_at` is a UTC time whose fraction and suffix vary by
/// writer, so times are compared up to the second they share.
fn second(at: DateTime<Utc>) -> String {
    at.format("%Y-%m-%dT%H:%M:%S").to_string()
}

fn time(
    field: &'static str,
    value: Option<&String>,
) -> Result<Option<DateTime<Utc>>, HistorySelectionError> {
    value
        .map(|value| {
            DateTime::parse_from_rfc3339(value.trim())
                .map(|at| at.with_timezone(&Utc))
                .map_err(|_| HistorySelectionError::Time {
                    field,
                    value: value.clone(),
                })
        })
        .transpose()
}

/// A checked [`SessionHistoryInput`], for the session its reader resolved.
#[derive(Debug, Clone)]
pub struct HistorySelection {
    limit: usize,
    tail: bool,
    start: Position,
    to_sequence: Option<u32>,
    since: Option<String>,
    until: Option<String>,
    details: bool,
}

impl HistorySelection {
    pub fn of(input: &SessionHistoryInput) -> Result<Self, HistorySelectionError> {
        let limit = input.limit.unwrap_or(DEFAULT_MESSAGES);
        if !(1..=LONGEST_PAGE).contains(&limit) {
            return Err(HistorySelectionError::Limit {
                limit,
                longest: LONGEST_PAGE,
            });
        }
        if let (Some(from), Some(to)) = (input.from_sequence, input.to_sequence) {
            if from > to {
                return Err(HistorySelectionError::Range { from, to });
            }
        }
        if input.tail && input.cursor.is_some() {
            return Err(HistorySelectionError::TailWithCursor);
        }
        let cursor = input
            .cursor
            .as_deref()
            .map(serde_json::from_str::<Position>)
            .transpose()
            .map_err(|_| HistorySelectionError::Cursor)?;
        Ok(Self {
            limit: limit as usize,
            tail: input.tail,
            start: start(cursor, input.from_sequence),
            to_sequence: input.to_sequence,
            since: time("since", input.since.as_ref())?.map(second),
            until: time("until", input.until.as_ref())?.map(second),
            details: input.details,
        })
    }

    pub async fn read_in_txn(
        &self,
        txn: &ConfigApplyTxn<'_>,
        node_did: &str,
        requester_did: Option<&str>,
        session_id: &str,
    ) -> Result<SessionHistoryPage> {
        let mut query = Query::select(Selection::owned(AGENT_MESSAGE_FIELDS))
            .filter(session_scope(node_did, session_id, requester_did))
            .order_by(
                fields::SEQUENCE,
                if self.tail {
                    Direction::Desc
                } else {
                    Direction::Asc
                },
            )
            .limit(self.limit as u64 + 1);
        if self.start.sequence > 0 {
            query = query.filter(Filter::ge(fields::SEQUENCE, i64::from(self.start.sequence)));
        }
        if let Some(to) = self.to_sequence {
            query = query.filter(Filter::le(fields::SEQUENCE, i64::from(to)));
        }
        if let Some(since) = &self.since {
            query = query.filter(Filter::ge(fields::CREATED_AT, since));
        }
        if let Some(until) = &self.until {
            query = query.filter(Filter::lt(fields::CREATED_AT, until));
        }
        let response = txn.run(&query.render()).await?;
        let mut observed = response["data"]["AgentMessage"]
            .as_array()
            .context("history query omitted AgentMessage")?
            .iter()
            .map(decode_transcript_message_row)
            .collect::<Result<Vec<_>, _>>()?;
        let more = observed.len() > self.limit;
        observed.truncate(self.limit);
        if self.tail {
            observed.reverse();
        }
        let mut reader = TxnCanonicalReader::new(txn, node_did, requester_did);
        reader.observe_headers(&observed);
        let tool_calls: Vec<String> = observed
            .iter()
            .flat_map(|row| row.message.blocks.iter())
            .filter_map(|block| match block {
                gents_protocol::output::MessageBlock::ToolCall {
                    tool_call_doc_id, ..
                }
                | gents_protocol::output::MessageBlock::ToolResult {
                    tool_call_doc_id, ..
                } => Some(tool_call_doc_id.clone()),
                _ => None,
            })
            .collect();
        let outcomes =
            load_tool_call_outcomes_in_txn(txn, node_did, session_id, requester_did, &tool_calls)
                .await?;
        let mut loaded = Vec::with_capacity(observed.len());
        for row in &observed {
            loaded.push(reader.load_message(&row.doc_id).await?);
        }
        let mut failed_outputs = harvest_page_tool_outputs(&loaded);
        let tools = ToolContext {
            txn,
            agent: node_did,
            requester: requester_did,
            session_id,
            outcomes: &outcomes,
        };
        let mut messages = Vec::with_capacity(loaded.len());
        let mut unread = None;
        for (row, (header, message)) in observed.iter().zip(&loaded) {
            let presentation = gents_protocol::transcript::present_message(message);
            let body = if presentation.has_tool_results {
                render_transcript_message_body(header, message, session_id, &outcomes)
            } else {
                presentation.body_markdown
            };
            let read = start(
                (self.start.sequence == header.sequence).then_some(self.start),
                Some(header.sequence),
            );
            let length = body.chars().count();
            let after = next(read, length, TEXT_PART);
            let split = after.sequence == header.sequence;
            messages.push(SessionHistoryMessage {
                sequence: header.sequence,
                role: presentation.role.label().to_owned(),
                created_at: header.created_at.clone(),
                text: body.chars().skip(read.offset).take(TEXT_PART).collect(),
                tool_calls: transcript_tool_calls(&tools, &mut failed_outputs, &header.blocks)
                    .await?,
                tool_results: transcript_tool_results(
                    &tools,
                    &mut failed_outputs,
                    &header.blocks,
                    message,
                )
                .await?,
                text_offset: (split || read.offset != 0).then_some(read.offset),
                text_complete: (split || read.offset != 0).then_some(!split),
                message_doc_id: self.details.then(|| row.doc_id.clone()),
                payload_references: self
                    .details
                    .then(|| header.payload_references().into_iter().cloned().collect()),
            });
            unread = Some((split, after));
            if split && !self.tail {
                break;
            }
        }
        let continues =
            |split: bool| split || (!self.tail && (more || messages.len() < loaded.len()));
        let next_cursor = unread
            .filter(|(split, _)| continues(*split))
            .map(|(_, after)| serde_json::to_string(&after))
            .transpose()?;
        let has_older = self.tail && more;
        Ok(SessionHistoryPage {
            session_id: session_id.to_owned(),
            next_cursor,
            has_older,
            older_to_sequence: messages
                .first()
                .filter(|_| has_older)
                .and_then(|first| first.sequence.checked_sub(1)),
            messages,
        })
    }
}

struct ToolContext<'a, 'txn> {
    txn: &'a ConfigApplyTxn<'txn>,
    agent: &'a str,
    requester: Option<&'a str>,
    session_id: &'a str,
    outcomes: &'a RapidHashMap<String, ToolCallOutcomeRow>,
}

fn render_transcript_message_body(
    header: &gents_protocol::output::TranscriptMessage,
    message: &gents_protocol::message::Message,
    session_id: &str,
    outcomes: &RapidHashMap<String, ToolCallOutcomeRow>,
) -> String {
    use gents_protocol::message::{Message, UserContent};
    let Message::User { content } = message else {
        return gents_protocol::transcript::render_message_body_markdown(message);
    };
    content
        .iter()
        .enumerate()
        .filter_map(|(index, item)| match item {
            UserContent::Text(text) if !text.text.trim().is_empty() => Some(
                gents_protocol::transcript::normalize_markdown_text(&text.text),
            ),
            UserContent::ToolResult(tool_result) => {
                let raw =
                    gents_protocol::transcript::render_message_body_markdown(&Message::User {
                        content: vec![UserContent::ToolResult(tool_result.clone())],
                    });
                let (doc_id, call_id) = match header.blocks.get(index) {
                    Some(gents_protocol::output::MessageBlock::ToolResult {
                        tool_call_doc_id,
                        id,
                        call_id,
                        ..
                    }) => (
                        Some(tool_call_doc_id.as_str()),
                        call_id.as_deref().unwrap_or(id.as_str()),
                    ),
                    _ => (
                        None,
                        tool_result
                            .call_id
                            .as_deref()
                            .unwrap_or(tool_result.id.as_str()),
                    ),
                };
                let outcome = doc_id.and_then(|doc_id| outcomes.get(doc_id));
                let tool_name = outcome
                    .and_then(|row| row.tool_name.as_deref())
                    .unwrap_or("unknown");
                let formatted =
                    format_transcript_tool_result(tool_name, call_id, session_id, &raw, outcome);
                (!formatted.trim().is_empty()).then_some(formatted)
            }
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

async fn transcript_tool_calls(
    ctx: &ToolContext<'_, '_>,
    failed_outputs: &mut RapidHashMap<String, Option<String>>,
    blocks: &[gents_protocol::output::MessageBlock],
) -> Result<Vec<Value>> {
    let mut calls = Vec::new();
    for block in blocks {
        let gents_protocol::output::MessageBlock::ToolCall {
            tool_call_doc_id,
            id,
            call_id,
            name,
            ..
        } = block
        else {
            continue;
        };
        let call_id = call_id.as_deref().unwrap_or(id.as_str());
        let outcome = ctx.outcomes.get(tool_call_doc_id);
        if let Some(outcome) = outcome.filter(|row| row.is_failed()) {
            let raw_output = cached_failed_tool_output_in_txn(
                ctx.txn,
                failed_outputs,
                tool_call_doc_id,
                ctx.agent,
                ctx.session_id,
                ctx.requester,
            )
            .await?;
            let mut entry = serde_json::Map::new();
            entry.insert("call_id".into(), json!(call_id));
            entry.insert("tool".into(), json!(name));
            insert_failed_tool_fields(
                &mut entry,
                outcome,
                ctx.session_id,
                call_id,
                raw_output.as_deref(),
            );
            calls.push(Value::Object(entry));
        } else {
            calls.push(json!({"call_id": call_id, "tool": name}));
        }
    }
    Ok(calls)
}

async fn transcript_tool_results(
    ctx: &ToolContext<'_, '_>,
    failed_outputs: &mut RapidHashMap<String, Option<String>>,
    blocks: &[gents_protocol::output::MessageBlock],
    message: &gents_protocol::message::Message,
) -> Result<Vec<Value>> {
    use gents_protocol::message::{Message, UserContent};
    let mut results = Vec::new();
    for (index, block) in blocks.iter().enumerate() {
        let gents_protocol::output::MessageBlock::ToolResult {
            tool_call_doc_id,
            id,
            call_id,
            ..
        } = block
        else {
            continue;
        };
        let call_id = call_id.as_deref().unwrap_or(id.as_str());
        let outcome = ctx.outcomes.get(tool_call_doc_id);
        let tool_name = outcome
            .and_then(|row| row.tool_name.as_deref())
            .unwrap_or("unknown");
        let inline_output = match message {
            Message::User { content } => content
                .get(index)
                .filter(|part| matches!(part, UserContent::ToolResult(_)))
                .map(|part| {
                    gents_protocol::transcript::render_message_body_markdown(&Message::User {
                        content: vec![part.clone()],
                    })
                }),
            _ => None,
        };
        let mut entry = serde_json::Map::new();
        entry.insert("call_id".into(), json!(call_id));
        entry.insert("tool".into(), json!(tool_name));
        if let Some(outcome) = outcome.filter(|row| row.is_failed()) {
            let loaded_output = if inline_output
                .as_deref()
                .is_none_or(|text| text.trim().is_empty())
            {
                cached_failed_tool_output_in_txn(
                    ctx.txn,
                    failed_outputs,
                    tool_call_doc_id,
                    ctx.agent,
                    ctx.session_id,
                    ctx.requester,
                )
                .await?
            } else {
                None
            };
            let effective_output = inline_output
                .as_deref()
                .filter(|text| !text.trim().is_empty())
                .or(loaded_output.as_deref());
            insert_failed_tool_fields(
                &mut entry,
                outcome,
                ctx.session_id,
                call_id,
                effective_output,
            );
        } else if let Some(status) = outcome.and_then(ToolCallOutcomeRow::effective_status) {
            entry.insert("status".into(), json!(status));
        }
        results.push(Value::Object(entry));
    }
    Ok(results)
}

#[cfg(test)]
#[path = "transcript_page_tests.rs"]
mod tests;
