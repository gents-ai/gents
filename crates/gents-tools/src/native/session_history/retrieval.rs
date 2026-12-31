use anyhow::{bail, Context, Result};
use gents_protocol::document_query::{fields::session_search_chunk, Filter, Query, Selection};
use gents_protocol::session::filed_session_scope_filter;
use gents_session::session::TxnCanonicalReader;
use gents_store::config_client::ConfigApplyTxn;
use serde_json::{json, Value};

use super::discovery::rows;
use super::{guided, SessionOptions};
use crate::external_import::chunking::is_overview;

const DEFAULT_SKETCH_UNITS: usize = 6;
const MAX_SKETCH_UNITS: usize = 24;
const DEFAULT_SKETCH_MAX_CHARS: usize = 4_000;
const MIN_SKETCH_MAX_CHARS: usize = 400;
const MAX_SKETCH_MAX_CHARS: usize = 24_000;
const MMR_LAMBDA: f64 = 0.65;
const EXCHANGE_SCAN_LIMIT: usize = 12;
const EXCHANGE_PREVIEW_CHARS: usize = 240;
const ONELINE_PREVIEW_CHARS: usize = 120;
const SCAN_PAGE_SIZE: usize = 100;
const SCAN_CONTEXT_BEFORE: usize = 90;
const SCAN_EXCERPT_CHARS: usize = 240;
const MAX_UNINDEXED_SKETCH_TURNS: usize = 200;

pub(super) fn validate_sequence_range(
    action: &str,
    from_sequence: Option<u32>,
    to_sequence: Option<u32>,
) -> Result<()> {
    if let (Some(from), Some(to)) = (from_sequence, to_sequence) {
        if from > to {
            bail!(guided(
                format!("from_sequence ({from}) must be <= to_sequence ({to})"),
                json!({"argv": ["help", action]})
            ));
        }
    }
    Ok(())
}

pub(super) fn sequence_range_clause(
    from_sequence: Option<u32>,
    to_sequence: Option<u32>,
) -> String {
    match (from_sequence, to_sequence) {
        (Some(from), Some(to)) => format!(",sequence: {{_ge: {from}, _le: {to}}}"),
        (Some(from), None) => format!(",sequence: {{_ge: {from}}}"),
        (None, Some(to)) => format!(",sequence: {{_le: {to}}}"),
        (None, None) => String::new(),
    }
}

pub(super) fn transcript_next_call(
    session_id: &str,
    from_sequence: Option<u32>,
    to_sequence: Option<u32>,
) -> Value {
    let mut options = serde_json::Map::new();
    if let Some(from) = from_sequence {
        options.insert("from_sequence".to_owned(), json!(from));
    }
    if let Some(to) = to_sequence {
        options.insert("to_sequence".to_owned(), json!(to));
    }
    if options.is_empty() {
        options.insert("limit".to_owned(), json!(6));
    }
    json!({
        "argv": ["transcript", session_id],
        "options": Value::Object(options),
    })
}

fn truncate_single_line(text: &str, max_chars: usize) -> String {
    let collapsed: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_chars(&collapsed, max_chars)
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut iter = text.chars();
    let collected: String = iter.by_ref().take(max_chars).collect();
    if iter.next().is_some() {
        format!("{collected}…")
    } else {
        collected
    }
}

struct ExchangeContext {
    from_sequence: u32,
    to_sequence: u32,
    opening_user: Option<String>,
    closing_assistant: Option<String>,
}

async fn load_exchange_context(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    requester: Option<&str>,
    session_id: &str,
    turn_start: u32,
    turn_end: u32,
) -> Result<ExchangeContext> {
    let mut reader = TxnCanonicalReader::new(txn, node_did, requester);

    let prev_headers = rows(
        txn.execute(&format!(
            "{{AgentMessage(filter: {{{},sequence: {{_le: {turn_start}}}}},order: {{sequence: DESC}},limit: {EXCHANGE_SCAN_LIMIT}) {{{}}}}}",
            filed_session_scope_filter(node_did, session_id, requester),
            gents_protocol::output::rows::AGENT_MESSAGE_FIELDS
        ))
        .await?,
        "AgentMessage",
    )?;
    let next_headers = rows(
        txn.execute(&format!(
            "{{AgentMessage(filter: {{{},sequence: {{_ge: {turn_end}}}}},order: {{sequence: ASC}},limit: {EXCHANGE_SCAN_LIMIT}) {{{}}}}}",
            filed_session_scope_filter(node_did, session_id, requester),
            gents_protocol::output::rows::AGENT_MESSAGE_FIELDS
        ))
        .await?,
        "AgentMessage",
    )?;

    let mut decoded_prev = Vec::with_capacity(prev_headers.len());
    for row in &prev_headers {
        decoded_prev.push(gents_protocol::output::rows::decode_transcript_message_row(
            row,
        )?);
    }
    let mut decoded_next = Vec::with_capacity(next_headers.len());
    for row in &next_headers {
        decoded_next.push(gents_protocol::output::rows::decode_transcript_message_row(
            row,
        )?);
    }
    reader.observe_headers(&decoded_prev);
    reader.observe_headers(&decoded_next);

    let mut opening_seq = turn_start;
    let mut opening_user: Option<String> = None;
    for row in &prev_headers {
        let Some(header_id) = row["_docID"].as_str() else {
            continue;
        };
        let (header, message) = reader.load_message(header_id).await?;
        let presented = gents_protocol::transcript::present_message(&message);
        if presented.role == gents_protocol::transcript::PresentedMessageRole::User {
            let text = presented.body_markdown.trim();
            if !text.is_empty() {
                opening_seq = header.sequence;
                opening_user = Some(truncate_chars(text, EXCHANGE_PREVIEW_CHARS));
                break;
            }
        }
    }

    let mut closing_seq = turn_end;
    let mut closing_assistant: Option<String> = None;
    for row in &next_headers {
        let Some(header_id) = row["_docID"].as_str() else {
            continue;
        };
        let (header, message) = reader.load_message(header_id).await?;
        let presented = gents_protocol::transcript::present_message(&message);
        if presented.role == gents_protocol::transcript::PresentedMessageRole::Assistant {
            let text = presented.body_markdown.trim();
            if !text.is_empty() {
                closing_seq = header.sequence;
                closing_assistant = Some(truncate_chars(text, EXCHANGE_PREVIEW_CHARS));
                break;
            }
        }
    }

    Ok(ExchangeContext {
        from_sequence: opening_seq.min(turn_start),
        to_sequence: closing_seq.max(turn_end),
        opening_user,
        closing_assistant,
    })
}

pub(super) async fn enrich_search_hits(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    hits: Vec<(Value, Option<String>)>,
    oneline: bool,
) -> Result<Vec<Value>> {
    let mut out = Vec::with_capacity(hits.len());
    for (mut hit, hit_requester) in hits {
        let session_id = hit
            .get("session_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        if session_id.is_empty() {
            out.push(hit);
            continue;
        }
        let range = extract_hit_turn_range(&hit);
        let (next_call, exchange_val) = if let Some((turn_start, turn_end)) = range {
            let exchange = load_exchange_context(
                txn,
                node_did,
                hit_requester.as_deref(),
                &session_id,
                turn_start,
                turn_end,
            )
            .await
            .ok();
            match exchange {
                Some(ex) => {
                    let call = transcript_next_call(
                        &session_id,
                        Some(ex.from_sequence),
                        Some(ex.to_sequence),
                    );
                    let mut ex_obj = serde_json::Map::new();
                    ex_obj.insert("from_sequence".to_owned(), json!(ex.from_sequence));
                    ex_obj.insert("to_sequence".to_owned(), json!(ex.to_sequence));
                    if let Some(opening) = ex.opening_user {
                        ex_obj.insert("opening_user".to_owned(), json!(opening));
                    }
                    if let Some(closing) = ex.closing_assistant {
                        ex_obj.insert("closing_assistant".to_owned(), json!(closing));
                    }
                    (call, Some(Value::Object(ex_obj)))
                }
                None => (
                    transcript_next_call(&session_id, Some(turn_start), Some(turn_end)),
                    None,
                ),
            }
        } else {
            (transcript_next_call(&session_id, None, None), None)
        };

        if oneline {
            out.push(format_oneline_hit(&hit, &session_id, range, next_call));
            continue;
        }

        if let Some(obj) = hit.as_object_mut() {
            if let Some(exchange) = exchange_val {
                obj.insert("exchange".to_owned(), exchange);
            }
            obj.insert("next_call".to_owned(), next_call);
        }
        out.push(hit);
    }
    Ok(out)
}

fn extract_hit_turn_range(hit: &Value) -> Option<(u32, u32)> {
    if let (Some(start), Some(end)) = (
        hit.get("turn_start").and_then(Value::as_u64),
        hit.get("turn_end").and_then(Value::as_u64),
    ) {
        let start = u32::try_from(start).ok()?;
        let end = u32::try_from(end).ok()?;
        return Some((start.min(end), start.max(end)));
    }
    if let Some(seq) = hit.get("sequence").and_then(Value::as_u64) {
        let seq = u32::try_from(seq).ok()?;
        return Some((seq, seq));
    }
    None
}

fn format_oneline_hit(
    hit: &Value,
    session_id: &str,
    range: Option<(u32, u32)>,
    next_call: Value,
) -> Value {
    let source = hit
        .pointer("/external_import/source")
        .and_then(Value::as_str)
        .unwrap_or("native");
    let repo = hit
        .pointer("/external_import/repo_name")
        .and_then(Value::as_str);
    let title = hit.get("title").and_then(Value::as_str);
    let raw_preview = hit
        .get("snippet")
        .and_then(Value::as_str)
        .or_else(|| hit.get("excerpt").and_then(Value::as_str))
        .or(title)
        .unwrap_or("");
    let preview = truncate_single_line(raw_preview, ONELINE_PREVIEW_CHARS);

    let origin = match repo {
        Some(repo_name) if !repo_name.is_empty() => format!("{source}/{repo_name}"),
        _ => source.to_owned(),
    };
    let span = match range {
        Some((s, e)) if s == e => format!("#{s}"),
        Some((s, e)) => format!("#{s}-{e}"),
        None => "#meta".to_owned(),
    };
    let heading = match title {
        Some(t) if !t.trim().is_empty() => format!("{} — ", truncate_single_line(t, 60)),
        _ => String::new(),
    };
    let line = format!("[{origin} {span}] {heading}{preview}");

    let mut obj = serde_json::Map::new();
    obj.insert("line".to_owned(), json!(line));
    obj.insert("session_id".to_owned(), json!(session_id));
    obj.insert("source".to_owned(), json!(source));
    if let Some(repo_name) = repo {
        obj.insert("repo_name".to_owned(), json!(repo_name));
    }
    if let Some((start, end)) = range {
        obj.insert("turn_start".to_owned(), json!(start));
        obj.insert("turn_end".to_owned(), json!(end));
    }
    if let Some(score) = hit.get("score").and_then(Value::as_f64) {
        obj.insert("score".to_owned(), json!(score));
    }
    obj.insert("next_call".to_owned(), next_call);
    Value::Object(obj)
}

#[derive(Debug, Clone)]
struct SketchCandidate {
    chunk_index: i64,
    turn_start: u32,
    turn_end: u32,
    role: Option<String>,
    text: String,
    embedding: Vec<f32>,
}

#[derive(Debug, Clone)]
struct SketchAnchor {
    kind: &'static str,
    sequence: u32,
    role: String,
    text: String,
}

#[derive(Debug, Clone)]
struct SketchUnit {
    kind: &'static str,
    turn_start: u32,
    turn_end: u32,
    role: Option<String>,
    text: String,
}

pub(super) async fn sketch(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    requester: Option<&str>,
    session: &Value,
    session_id: &str,
    args: &SessionOptions,
) -> Result<Value> {
    validate_sequence_range("sketch", args.from_sequence, args.to_sequence)?;
    let units_budget = args
        .units
        .unwrap_or(DEFAULT_SKETCH_UNITS)
        .clamp(1, MAX_SKETCH_UNITS);
    let max_chars = args
        .max_chars
        .unwrap_or(DEFAULT_SKETCH_MAX_CHARS)
        .clamp(MIN_SKETCH_MAX_CHARS, MAX_SKETCH_MAX_CHARS);

    let (opening, closing) = load_range_anchors(
        txn,
        node_did,
        requester,
        session_id,
        args.from_sequence,
        args.to_sequence,
    )
    .await?;

    let indexed_candidates = load_indexed_sketch_candidates(
        txn,
        node_did,
        session_id,
        args.from_sequence,
        args.to_sequence,
    )
    .await?;

    let (method, candidates) = if !indexed_candidates.is_empty() {
        ("mmr_indexed", indexed_candidates)
    } else {
        load_unindexed_sketch_candidates(
            txn,
            node_did,
            requester,
            session_id,
            args.from_sequence,
            args.to_sequence,
        )
        .await?
    };

    let total_considered = candidates.len();
    let units = assemble_sketch_units(opening, closing, &candidates, units_budget, max_chars);
    let chars_used: usize = units.iter().map(|u| u.text.chars().count()).sum();
    let source = session
        .pointer("/provenance/external_import/source")
        .and_then(Value::as_str)
        .unwrap_or("native");

    let rendered_units: Vec<Value> = units
        .into_iter()
        .map(|unit| {
            let mut obj = serde_json::Map::new();
            obj.insert("kind".to_owned(), json!(unit.kind));
            obj.insert("turn_start".to_owned(), json!(unit.turn_start));
            obj.insert("turn_end".to_owned(), json!(unit.turn_end));
            if let Some(role) = unit.role {
                obj.insert("role".to_owned(), json!(role));
            }
            obj.insert("text".to_owned(), json!(unit.text));
            obj.insert(
                "next_call".to_owned(),
                transcript_next_call(session_id, Some(unit.turn_start), Some(unit.turn_end)),
            );
            Value::Object(obj)
        })
        .collect();

    Ok(json!({
        "session_id": session_id,
        "title": session.pointer("/title/text").and_then(Value::as_str),
        "source": source,
        "method": method,
        "range": {
            "from_sequence": args.from_sequence,
            "to_sequence": args.to_sequence,
        },
        "total_units_considered": total_considered,
        "chars_used": chars_used,
        "max_chars": max_chars,
        "units": rendered_units,
    }))
}

async fn load_range_anchors(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    requester: Option<&str>,
    session_id: &str,
    from_sequence: Option<u32>,
    to_sequence: Option<u32>,
) -> Result<(Option<SketchAnchor>, Option<SketchAnchor>)> {
    let range_clause = sequence_range_clause(from_sequence, to_sequence);
    let mut reader = TxnCanonicalReader::new(txn, node_did, requester);

    let first_headers = rows(
        txn.execute(&format!(
            "{{AgentMessage(filter: {{{}{range_clause}}},order: {{sequence: ASC}},limit: {EXCHANGE_SCAN_LIMIT}) {{{}}}}}",
            filed_session_scope_filter(node_did, session_id, requester),
            gents_protocol::output::rows::AGENT_MESSAGE_FIELDS
        ))
        .await?,
        "AgentMessage",
    )?;
    let last_headers = rows(
        txn.execute(&format!(
            "{{AgentMessage(filter: {{{}{range_clause}}},order: {{sequence: DESC}},limit: {EXCHANGE_SCAN_LIMIT}) {{{}}}}}",
            filed_session_scope_filter(node_did, session_id, requester),
            gents_protocol::output::rows::AGENT_MESSAGE_FIELDS
        ))
        .await?,
        "AgentMessage",
    )?;

    let mut observed = Vec::with_capacity(first_headers.len() + last_headers.len());
    for row in first_headers.iter().chain(last_headers.iter()) {
        observed.push(gents_protocol::output::rows::decode_transcript_message_row(
            row,
        )?);
    }
    reader.observe_headers(&observed);

    let mut opening: Option<SketchAnchor> = None;
    let mut fallback_first: Option<SketchAnchor> = None;
    for row in &first_headers {
        let Some(header_id) = row["_docID"].as_str() else {
            continue;
        };
        let (header, message) = reader.load_message(header_id).await?;
        let presented = gents_protocol::transcript::present_message(&message);
        let text = presented.body_markdown.trim();
        if text.is_empty() {
            continue;
        }
        let anchor = SketchAnchor {
            kind: "opening",
            sequence: header.sequence,
            role: presented.role.label().to_owned(),
            text: text.to_owned(),
        };
        if fallback_first.is_none() {
            fallback_first = Some(anchor.clone());
        }
        if presented.role == gents_protocol::transcript::PresentedMessageRole::User {
            opening = Some(anchor);
            break;
        }
    }
    let opening = opening.or(fallback_first);

    let mut closing: Option<SketchAnchor> = None;
    let mut fallback_last: Option<SketchAnchor> = None;
    for row in &last_headers {
        let Some(header_id) = row["_docID"].as_str() else {
            continue;
        };
        let (header, message) = reader.load_message(header_id).await?;
        if opening
            .as_ref()
            .is_some_and(|op| op.sequence == header.sequence)
        {
            continue;
        }
        let presented = gents_protocol::transcript::present_message(&message);
        let text = presented.body_markdown.trim();
        if text.is_empty() {
            continue;
        }
        let anchor = SketchAnchor {
            kind: "closing",
            sequence: header.sequence,
            role: presented.role.label().to_owned(),
            text: text.to_owned(),
        };
        if fallback_last.is_none() {
            fallback_last = Some(anchor.clone());
        }
        if presented.role == gents_protocol::transcript::PresentedMessageRole::Assistant {
            closing = Some(anchor);
            break;
        }
    }
    let closing = closing.or(fallback_last);

    Ok((opening, closing))
}

async fn load_indexed_sketch_candidates(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    session_id: &str,
    from_sequence: Option<u32>,
    to_sequence: Option<u32>,
) -> Result<Vec<SketchCandidate>> {
    let rendered = Query::select(Selection::owned(
        "chunk_key chunk_index turn_start turn_end text embedding",
    ))
    .filter(Filter::all([
        Filter::eq(session_search_chunk::NODE_DID, node_did),
        Filter::eq(session_search_chunk::SESSION_ID, session_id),
        gents_protocol::document_query::filed_under_session(node_did, session_id),
        Filter::is_null(session_search_chunk::SUPERSEDED_AT),
    ]))
    .limit(500)
    .render();
    let response = txn
        .execute_with_variables(&rendered.document, &rendered.variables)
        .await?;
    let Some(chunk_rows) = response
        .pointer("/data/SessionSearchChunk")
        .and_then(Value::as_array)
    else {
        return Ok(Vec::new());
    };

    let mut all = Vec::new();
    let mut overviews = Vec::new();
    for row in chunk_rows {
        let chunk_index = row.get("chunk_index").and_then(Value::as_i64).unwrap_or(0);
        let turn_start = row
            .get("turn_start")
            .and_then(Value::as_i64)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0);
        let turn_end = row
            .get("turn_end")
            .and_then(Value::as_i64)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(turn_start);
        let text = row
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_owned();
        if text.is_empty() {
            continue;
        }
        let embedding: Vec<f32> = row
            .get("embedding")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_f64)
                    .map(|val| val as f32)
                    .collect()
            })
            .unwrap_or_default();
        if embedding.is_empty() {
            continue;
        }
        let chunk_key = row
            .get("chunk_key")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let kind = if is_overview(chunk_key, chunk_index, i64::from(turn_start)) {
            &mut overviews
        } else {
            &mut all
        };
        kind.push(SketchCandidate {
            chunk_index,
            turn_start: turn_start.min(turn_end),
            turn_end: turn_start.max(turn_end),
            role: None,
            text,
            embedding,
        });
    }

    // The overview spans the whole session: it stands in only when no chunk of
    // a turn does.
    if all.is_empty() {
        all = overviews;
    }
    all.retain(|c| {
        from_sequence.is_none_or(|from| c.turn_end >= from)
            && to_sequence.is_none_or(|to| c.turn_start <= to)
    });
    all.sort_by_key(|c| (c.turn_start, c.chunk_index));
    Ok(all)
}

async fn load_unindexed_sketch_candidates(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    requester: Option<&str>,
    session_id: &str,
    from_sequence: Option<u32>,
    to_sequence: Option<u32>,
) -> Result<(&'static str, Vec<SketchCandidate>)> {
    let range_clause = sequence_range_clause(from_sequence, to_sequence);
    let headers = rows(
        txn.execute(&format!(
            "{{AgentMessage(filter: {{{}{range_clause}}},order: {{sequence: ASC}},limit: {MAX_UNINDEXED_SKETCH_TURNS}) {{{}}}}}",
            filed_session_scope_filter(node_did, session_id, requester),
            gents_protocol::output::rows::AGENT_MESSAGE_FIELDS
        ))
        .await?,
        "AgentMessage",
    )?;
    if headers.is_empty() {
        return Ok(("stride_fallback", Vec::new()));
    }
    let mut reader = TxnCanonicalReader::new(txn, node_did, requester);
    let observed = headers
        .iter()
        .map(gents_protocol::output::rows::decode_transcript_message_row)
        .collect::<Result<Vec<_>, _>>()?;
    reader.observe_headers(&observed);

    let mut raw_turns: Vec<(u32, String, String)> = Vec::new();
    for row in &headers {
        let Some(header_id) = row["_docID"].as_str() else {
            continue;
        };
        let (header, message) = reader.load_message(header_id).await?;
        let presented = gents_protocol::transcript::present_message(&message);
        let text = presented.body_markdown.trim();
        if !text.is_empty() {
            raw_turns.push((
                header.sequence,
                presented.role.label().to_owned(),
                text.to_owned(),
            ));
        }
    }
    if raw_turns.is_empty() {
        return Ok(("stride_fallback", Vec::new()));
    }

    let texts: Vec<String> = raw_turns
        .iter()
        .map(|(_, role, text)| format!("{role}: {}", truncate_chars(text, 1_200)))
        .collect();
    if let Ok(embedder) = crate::memory::embedder().await {
        if let Ok(vectors) = embedder.embed(texts).await {
            if vectors.len() == raw_turns.len() {
                let candidates = raw_turns
                    .into_iter()
                    .zip(vectors)
                    .enumerate()
                    .map(|(idx, ((seq, role, text), embedding))| SketchCandidate {
                        chunk_index: idx as i64,
                        turn_start: seq,
                        turn_end: seq,
                        role: Some(role),
                        text,
                        embedding,
                    })
                    .collect();
                return Ok(("mmr_live_embed", candidates));
            }
        }
    }

    let candidates = raw_turns
        .into_iter()
        .enumerate()
        .map(|(idx, (seq, role, text))| SketchCandidate {
            chunk_index: idx as i64,
            turn_start: seq,
            turn_end: seq,
            role: Some(role),
            text,
            embedding: Vec::new(),
        })
        .collect();
    Ok(("stride_fallback", candidates))
}

fn assemble_sketch_units(
    opening: Option<SketchAnchor>,
    closing: Option<SketchAnchor>,
    candidates: &[SketchCandidate],
    units_budget: usize,
    max_chars: usize,
) -> Vec<SketchUnit> {
    let mut anchored = Vec::new();
    let opening_seq = opening.as_ref().map(|a| a.sequence);
    let closing_seq = closing.as_ref().map(|a| a.sequence);
    if let Some(op) = opening {
        anchored.push(SketchUnit {
            kind: op.kind,
            turn_start: op.sequence,
            turn_end: op.sequence,
            role: Some(op.role),
            text: op.text,
        });
    }
    if let Some(cl) = closing {
        if anchored.len() < units_budget {
            anchored.push(SketchUnit {
                kind: cl.kind,
                turn_start: cl.sequence,
                turn_end: cl.sequence,
                role: Some(cl.role),
                text: cl.text,
            });
        }
    }

    let remaining_slots = units_budget.saturating_sub(anchored.len());
    if remaining_slots > 0 && !candidates.is_empty() {
        let filtered: Vec<&SketchCandidate> = candidates
            .iter()
            .filter(|c| {
                let is_only_opening =
                    opening_seq.is_some_and(|seq| c.turn_start == seq && c.turn_end == seq);
                let is_only_closing =
                    closing_seq.is_some_and(|seq| c.turn_start == seq && c.turn_end == seq);
                !is_only_opening && !is_only_closing
            })
            .collect();
        let pool: Vec<&SketchCandidate> = if filtered.is_empty() {
            candidates.iter().collect()
        } else {
            filtered
        };
        let has_embeddings = pool.iter().all(|c| !c.embedding.is_empty());
        let picked_indices = if has_embeddings {
            let vectors: Vec<&[f32]> = pool.iter().map(|c| c.embedding.as_slice()).collect();
            select_mmr_indices(&vectors, remaining_slots, MMR_LAMBDA)
        } else {
            select_stride_indices(pool.len(), remaining_slots)
        };
        for idx in picked_indices {
            let cand = pool[idx];
            anchored.push(SketchUnit {
                kind: "diverse",
                turn_start: cand.turn_start,
                turn_end: cand.turn_end,
                role: cand.role.clone(),
                text: cand.text.clone(),
            });
        }
    }

    anchored.sort_by_key(|unit| {
        let kind_rank = match unit.kind {
            "opening" => 0u8,
            "diverse" => 1u8,
            "closing" => 2u8,
            _ => 3u8,
        };
        (unit.turn_start, unit.turn_end, kind_rank)
    });

    apply_char_budget(anchored, max_chars)
}

fn apply_char_budget(mut units: Vec<SketchUnit>, max_chars: usize) -> Vec<SketchUnit> {
    if units.is_empty() {
        return units;
    }
    let total_chars: usize = units.iter().map(|u| u.text.chars().count()).sum();
    if total_chars <= max_chars {
        return units;
    }
    let count = units.len();
    let per_unit = (max_chars / count).max(60);
    let mut remaining = max_chars;
    for (idx, unit) in units.iter_mut().enumerate() {
        let slots_left = count - idx;
        let fair_share = (remaining / slots_left).max(per_unit.min(remaining));
        let len = unit.text.chars().count();
        if len > fair_share {
            let cap = fair_share.saturating_sub(1);
            unit.text = truncate_chars(&unit.text, cap);
        }
        let used = unit.text.chars().count();
        remaining = remaining.saturating_sub(used);
    }
    units
}

fn select_stride_indices(len: usize, k: usize) -> Vec<usize> {
    if len == 0 || k == 0 {
        return Vec::new();
    }
    if k >= len {
        return (0..len).collect();
    }
    if k == 1 {
        return vec![len / 2];
    }
    let mut out = Vec::with_capacity(k);
    for step in 0..k {
        let idx = step * (len - 1) / (k - 1);
        if !out.contains(&idx) {
            out.push(idx);
        }
    }
    out
}

pub(crate) fn select_mmr_indices(vectors: &[&[f32]], k: usize, lambda: f64) -> Vec<usize> {
    let n = vectors.len();
    if n == 0 || k == 0 {
        return Vec::new();
    }
    let dim = vectors[0].len();
    if dim == 0 {
        return select_stride_indices(n, k);
    }
    let target = k.min(n);

    let normalized: Vec<Vec<f64>> = vectors.iter().map(|vec| normalize_vector(vec)).collect();
    let mut centroid = vec![0.0f64; dim];
    for vec in &normalized {
        for (slot, val) in centroid.iter_mut().zip(vec.iter()) {
            *slot += *val;
        }
    }
    let centroid = normalize_f64(&centroid);

    let relevance: Vec<f64> = normalized.iter().map(|v| dot_f64(v, &centroid)).collect();
    let mut selected: Vec<usize> = Vec::with_capacity(target);
    let mut chosen = vec![false; n];

    for _ in 0..target {
        let mut best_idx: Option<usize> = None;
        let mut best_score = f64::NEG_INFINITY;
        for idx in 0..n {
            if chosen[idx] {
                continue;
            }
            let redundancy = selected
                .iter()
                .map(|&sel| dot_f64(&normalized[idx], &normalized[sel]))
                .fold(0.0f64, f64::max);
            let score = if selected.is_empty() {
                relevance[idx]
            } else {
                lambda * relevance[idx] - (1.0 - lambda) * redundancy
            };
            if score > best_score {
                best_score = score;
                best_idx = Some(idx);
            }
        }
        match best_idx {
            Some(idx) => {
                chosen[idx] = true;
                selected.push(idx);
            }
            None => break,
        }
    }
    selected
}

fn normalize_vector(raw: &[f32]) -> Vec<f64> {
    let vals: Vec<f64> = raw.iter().map(|&x| f64::from(x)).collect();
    normalize_f64(&vals)
}

fn normalize_f64(vals: &[f64]) -> Vec<f64> {
    let norm = vals.iter().map(|v| v * v).sum::<f64>().sqrt();
    if norm <= f64::EPSILON {
        vec![0.0; vals.len()]
    } else {
        vals.iter().map(|v| v / norm).collect()
    }
}

fn dot_f64(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b.iter()).map(|(x, y)| x * y).sum()
}

pub(super) async fn scan(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    requester: Option<&str>,
    session_id: &str,
    args: &SessionOptions,
    limit: usize,
) -> Result<Value> {
    validate_sequence_range("scan", args.from_sequence, args.to_sequence)?;
    let needle = args
        .query
        .as_deref()
        .map(str::trim)
        .filter(|q| !q.is_empty())
        .with_context(|| {
            guided(
                "scan requires query (needle) and session_id",
                json!({"argv": ["help", "scan"]}),
            )
        })?;
    let needle_lower = needle.to_lowercase();
    let max_matches = args.limit.unwrap_or(20).min(limit).clamp(1, 100);

    let mut reader = TxnCanonicalReader::new(txn, node_did, requester);
    let mut matches = Vec::new();
    let mut truncated = false;
    let mut after: Option<u32> = None;

    'pages: loop {
        let lower_clause = match (after, args.from_sequence) {
            (Some(seq), _) => format!("_gt: {seq}"),
            (None, Some(from)) => format!("_ge: {from}"),
            (None, None) => String::new(),
        };
        let upper_clause = args
            .to_sequence
            .map(|to| format!("_le: {to}"))
            .unwrap_or_default();
        let seq_filter = match (lower_clause.is_empty(), upper_clause.is_empty()) {
            (true, true) => String::new(),
            (false, true) => format!(",sequence: {{{lower_clause}}}"),
            (true, false) => format!(",sequence: {{{upper_clause}}}"),
            (false, false) => format!(",sequence: {{{lower_clause}, {upper_clause}}}"),
        };
        let headers = rows(
            txn.execute(&format!(
                "{{AgentMessage(filter: {{{}{seq_filter}}},order: {{sequence: ASC}},limit: {SCAN_PAGE_SIZE}) {{{}}}}}",
                filed_session_scope_filter(node_did, session_id, requester),
                gents_protocol::output::rows::AGENT_MESSAGE_FIELDS
            ))
            .await?,
            "AgentMessage",
        )?;
        if headers.is_empty() {
            break;
        }
        let observed = headers
            .iter()
            .map(gents_protocol::output::rows::decode_transcript_message_row)
            .collect::<Result<Vec<_>, _>>()?;
        reader.observe_headers(&observed);
        let exhausted = headers.len() < SCAN_PAGE_SIZE;

        for row in headers {
            let header_id = row["_docID"].as_str().context("header ID missing")?;
            let seq = row["sequence"]
                .as_i64()
                .and_then(|v| u32::try_from(v).ok())
                .context("message has invalid sequence")?;
            after = Some(seq);
            let (header, message) = reader.load_message(header_id).await?;
            let presented = gents_protocol::transcript::present_message(&message);
            let text = presented.body_markdown;
            let lowered = text.to_lowercase();
            let occurrences = lowered.matches(&needle_lower).count();
            if occurrences == 0 {
                continue;
            }
            if matches.len() >= max_matches {
                truncated = true;
                break 'pages;
            }
            let first_pos = lowered.find(&needle_lower).unwrap_or(0);
            let char_offset = lowered[..first_pos].chars().count();
            let excerpt: String = text
                .chars()
                .skip(char_offset.saturating_sub(SCAN_CONTEXT_BEFORE))
                .take(SCAN_EXCERPT_CHARS)
                .collect();
            let ctx_from = header.sequence.saturating_sub(1);
            let ctx_to = header.sequence.saturating_add(1);
            matches.push(json!({
                "sequence": header.sequence,
                "role": presented.role.label(),
                "occurrences": occurrences,
                "excerpt": excerpt,
                "next_call": transcript_next_call(session_id, Some(ctx_from), Some(ctx_to)),
            }));
        }
        if exhausted {
            break;
        }
    }

    Ok(json!({
        "session_id": session_id,
        "query": needle,
        "range": {
            "from_sequence": args.from_sequence,
            "to_sequence": args.to_sequence,
        },
        "total_matches": matches.len(),
        "truncated": truncated,
        "matches": matches,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mmr_prefers_diverse_vectors_deterministically() {
        let a = [1.0f32, 0.0, 0.0];
        let a_dup = [0.99f32, 0.01, 0.0];
        let b = [0.0f32, 1.0, 0.0];
        let c = [0.0f32, 0.0, 1.0];
        let vecs: Vec<&[f32]> = vec![&a, &a_dup, &b, &c];

        let picked = select_mmr_indices(&vecs, 3, MMR_LAMBDA);
        assert_eq!(picked.len(), 3);
        // Must pick b and c plus only one of {a, a_dup}, never both duplicates while skipping an orthogonal topic.
        assert!(
            picked.contains(&2),
            "must include orthogonal vector b: {picked:?}"
        );
        assert!(
            picked.contains(&3),
            "must include orthogonal vector c: {picked:?}"
        );
        assert!(picked.contains(&0) || picked.contains(&1));

        // Deterministic across repeated calls
        assert_eq!(picked, select_mmr_indices(&vecs, 3, MMR_LAMBDA));
    }

    #[test]
    fn char_budget_enforces_upper_bound() {
        let units = vec![
            SketchUnit {
                kind: "opening",
                turn_start: 0,
                turn_end: 0,
                role: Some("user".into()),
                text: "a".repeat(1_500),
            },
            SketchUnit {
                kind: "diverse",
                turn_start: 5,
                turn_end: 7,
                role: None,
                text: "b".repeat(1_500),
            },
            SketchUnit {
                kind: "closing",
                turn_start: 10,
                turn_end: 10,
                role: Some("assistant".into()),
                text: "c".repeat(1_500),
            },
        ];
        let budgeted = apply_char_budget(units, 900);
        let total: usize = budgeted.iter().map(|u| u.text.chars().count()).sum();
        assert!(total <= 900, "expected <= 900 chars, got {total}");
    }

    #[test]
    fn oneline_hit_includes_provenance_range_and_next_call() {
        let hit = json!({
            "session_id": "ext:claude:abc",
            "title": "Cutover health check",
            "snippet": "Line one\nLine two with details",
            "turn_start": 4,
            "turn_end": 7,
            "score": 0.032,
            "external_import": {
                "source": "claude",
                "repo_name": "gents"
            }
        });
        let call = transcript_next_call("ext:claude:abc", Some(4), Some(7));
        let formatted = format_oneline_hit(&hit, "ext:claude:abc", Some((4, 7)), call);
        let line = formatted["line"].as_str().unwrap();
        assert!(line.starts_with("[claude/gents #4-7] Cutover health check — "));
        assert!(!line.contains('\n'));
        assert_eq!(
            formatted["next_call"]["argv"],
            json!(["transcript", "ext:claude:abc"])
        );
        assert_eq!(formatted["next_call"]["options"]["from_sequence"], json!(4));
        assert_eq!(formatted["next_call"]["options"]["to_sequence"], json!(7));
    }
}
