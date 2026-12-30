use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{clamp_limit, guided, SessionHistoryTool, SessionOptions};
use gents_protocol::session::filed_session_scope_filter;
use gents_session::session::tool_presentation::{
    cached_failed_tool_output_in_txn, format_transcript_tool_result, harvest_page_tool_outputs,
    insert_failed_tool_fields, load_tool_call_outcomes_in_txn, ToolCallOutcomeRow,
};
use gents_session::session::TxnCanonicalReader;
use gents_store::config_client::{ConfigAccess, ConfigApplyTxn};
#[cfg(any(test, feature = "test-fixtures"))]
use gents_store::graphql::escape_graphql_string;
use rapidhash::RapidHashMap;

const HELP: &str = r#"Read canonical sessions visible to your authenticated DID through DefraDB ACP. Commands: ["list"], ["count"], ["search"], ["get",SESSION_ID], ["transcript",SESSION_ID], ["sketch",SESSION_ID], ["scan",NEEDLE,SESSION_ID], ["output"], ["help",VERB]. Use {"argv":["help","search"]} for a command's options and syntax. Copied IDs grant no access; ACP determines visibility within the selected node."#;

fn action_help(topic: Option<&str>) -> Result<&'static str> {
    Ok(match topic {
        None => HELP,
        Some("list") => {
            r#"{"argv":["list"],"options":{"filter":{"status":"closed","tag":"release"},"limit":10}}. Archived sessions are hidden unless filter.include_archived=true. Filters: agent_did, include_archived, status (open/closed), tag, created_after (inclusive), created_before (exclusive), text (title or ID substring). Order: created_at descending, then ID descending. Pass next_cursor as options.cursor with the same filter. Limit: 1–100."#
        }
        Some("count") => {
            r#"{"argv":["count"],"options":{"filter":{"status":"closed"}}}. Exact count of authorized sessions, independent of request volume or list limits. Filters are the same as list; no cursor. Use ["help","list"] for filters."#
        }
        Some("search") => {
            r#"{"argv":["search"],"options":{"query":"rollback decision","limit":10,"oneline":false}} (or ["search","rollback decision"]). query is required: searches indexed sessions with hybrid BM25 + vector similarity (and falls back to literal substring scan for exact IDs or unindexed transcripts). Each hit includes its enclosing exchange (opening_user + closing_assistant) and a ready-to-run next_call into transcript. Pass options.oneline=true for compact one-line hits to scan 10–20 results cheaply. Pass filter.include_archived=true to include archived/imported sessions, or filter.tag="imported". filter.text restricts title/ID, not transcript. Pass next_cursor as options.cursor with the same query and filter. Limit: 1–100. Use ["help","list"] for filters."#
        }
        Some("get") => {
            r#"{"argv":["get","<ID>"],"options":{"details":false}} (or options.session_id). Session ID is required; discover it with list or search. Returns the session's identity, state and latest request. options.details=true adds the whole session document with its signed creation receipt, plus timeline, tool/token/context accounting and compaction observations."#
        }
        Some("transcript") => {
            r#"{"argv":["transcript","<ID>"],"options":{"limit":6,"tail":false,"from_sequence":0,"to_sequence":20}} (or options.session_id). Session ID is required; discover it with list or search. Optional from_sequence / to_sequence slice to an inclusive sequence range. Pass options.tail=true (or a positive integer N, treated as tail:true with limit:N when limit is unset) without cursor to return the latest messages (up to limit) in chronological order in one call; when earlier messages exist, has_older=true and older_to_sequence are returned so you can page backwards with to_sequence. If the final message in a tail response is split (text_complete=false), pass the returned next_cursor as options.cursor without tail=true to continue reading it; for an earlier split message in a tail window, read it with from_sequence/to_sequence. Returns canonical text by sequence and role, up to six messages and 8000 characters per chunk; text_offset and text_complete appear only on a split message. A message that called tools lists them in tool_calls, each with the call_id that output reads; failed tool calls include their failure class, denial reason and a concise inline error preview alongside the full_output call, while large successful tool outputs are compactly stubbed. options.details=true adds physical message IDs and payload references. Pass next_cursor as options.cursor with the same session_id and range to continue."#
        }
        Some("sketch") => {
            r#"{"argv":["sketch","<ID>"],"options":{"units":6,"max_chars":4000,"from_sequence":0,"to_sequence":100}} (or options.session_id). Zero-LLM vector-diversity digest over a session's stored embeddings (or live-embedded turns when unindexed). Always anchors the opening user ask and closing reply in chronological order and fills remaining slots via deterministic MMR diversity under options.units (1–24, default 6) and options.max_chars (400–24000, default 4000), optionally scoped to from_sequence..=to_sequence."#
        }
        Some("scan") => {
            r#"{"argv":["scan","<NEEDLE>","<ID>"],"options":{"limit":20,"from_sequence":0,"to_sequence":100}} (or options.query + options.session_id). Exact case-insensitive literal substring search within one authorized session, returning matches in reading order with occurrence counts, surrounding context excerpts, exact sequence numbers, and next_call slices into transcript."#
        }
        Some("output") => {
            r#"{"argv":["output"],"options":{"call_id":"<call_id>"}} (or ["output","<call_id>"]). For a completion notice, use its tool_call_doc_id in options instead of call_id. Returns a tool call's full stored output, including bytes trimmed from the model's view, 16000 bytes per page. call_id comes from a transcript entry's tool_calls, a tool result or a [tool: …] stub; options.session_id defaults to the current session. A stub in your own history shows its call as written: run it here. A stub in another session's transcript shows a call that names the owning session: run that call as shown. For a background agent call the stored output is the child's final reply, not the dispatch receipt. A stub of an agent new or agent message call also shows the child's session_id and request_id (labelled result_session_id and result_request_id in a transcript); these are the real IDs, and the stored output does not repeat them. Continue with the returned next_call: its options.offset_bytes and options.expected_hash keep pages from mixing output versions. If a call_id is ambiguous, pass the options.tool_call_doc_id the error lists."#
        }
        Some(other) => {
            let valid = super::ACTIONS
                .iter()
                .copied()
                .filter(|action| *action != "help")
                .collect::<Vec<_>>()
                .join(", ");
            bail!(guided(
                format!("unknown help topic {other:?}; valid help topics: {valid}"),
                json!({"argv": ["help"]}),
            ))
        }
    })
}

fn missing_search_query(args: &SessionOptions) -> anyhow::Error {
    let mut options = json!({"query":"<text to find>"});
    if let Some(filter) = &args.filter {
        let mut filter = serde_json::to_value(filter).expect("session filter serializes");
        filter
            .as_object_mut()
            .unwrap()
            .retain(|_, value| !value.is_null());
        if let Some(text) = filter.as_object_mut().unwrap().remove("text") {
            if text.as_str().is_some_and(|text| !text.trim().is_empty()) {
                options["query"] = text;
            }
        }
        if !filter.as_object().unwrap().is_empty() {
            options["filter"] = filter;
        }
    }
    if let Some(limit) = args.limit {
        options["limit"] = json!(limit);
    }
    let next = json!({"argv":["search"],"options":options});
    guided(
        "search requires query; filter.text matches only titles and IDs",
        next,
    )
    .into()
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionFilter {
    pub agent_did: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub include_archived: bool,
    pub status: Option<String>,
    pub tag: Option<String>,
    pub created_after: Option<String>,
    pub created_before: Option<String>,
    pub text: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Cursor {
    created_at: String,
    session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hit_sequence: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    indexed_offset: Option<usize>,
    /// Set when paginating into literal scan after indexed search exhausted its
    /// native supplement budget, so imported sessions already searched by
    /// BM25/vector are skipped rather than duplicated.
    #[serde(default, skip_serializing_if = "is_false")]
    native_only: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[cfg(any(test, feature = "test-fixtures"))]
pub fn quoted(value: &str) -> String {
    format!("\"{}\"", escape_graphql_string(value))
}

fn page_view(
    node: &str,
    filter: &SessionFilter,
    cursor: Option<&Cursor>,
) -> Result<gents_session::views::SessionPage> {
    use gents_session::views::{SessionPage, SessionPosition, SessionState};
    Ok(SessionPage {
        input: gents_protocol::operations::session::SessionListInput {
            node_did: Some(node.to_owned()),
            include_archived: filter.include_archived,
            ..Default::default()
        },
        agent_did: filter.agent_did.clone(),
        state: match filter.status.as_deref() {
            None => None,
            Some("open") => Some(SessionState::Open),
            Some("closed") => Some(SessionState::Closed),
            Some(status) => {
                bail!(guided(
                    format!("invalid status '{status}'"),
                    json!({"argv":["help"]})
                ))
            }
        },
        tag: filter.tag.clone(),
        created_after: filter.created_after.clone(),
        created_before: filter.created_before.clone(),
        after: cursor.map(|cursor| SessionPosition {
            created_at: cursor.created_at.clone(),
            session_id: cursor.session_id.clone(),
            node_did: None,
            inclusive: cursor.hit_sequence.is_some(),
        }),
        limit: Some(100),
        ..Default::default()
    })
}

fn matches_text(row: &Value, needle: Option<&str>) -> bool {
    needle.is_none_or(|needle| {
        let needle = needle.to_lowercase();
        row["session_id"]
            .as_str()
            .unwrap_or_default()
            .to_lowercase()
            .contains(&needle)
            || row["title"]["text"]
                .as_str()
                .unwrap_or_default()
                .to_lowercase()
                .contains(&needle)
    })
}

pub(super) fn rows(response: Value, collection: &str) -> Result<Vec<Value>> {
    anyhow::ensure!(
        response
            .get("errors")
            .is_none_or(|e| e.is_null() || e.as_array().is_some_and(Vec::is_empty)),
        "sessions query failed: {}",
        response["errors"]
    );
    let rows = response["data"][collection]
        .as_array()
        .cloned()
        .with_context(|| format!("sessions response omitted {collection}"))?;
    if collection == "AgentSession" {
        for row in &rows {
            gents_protocol::session::decode_session_row(row)?;
        }
    }
    Ok(rows)
}

fn compact(row: &Value, current_session: Option<&str>, agent: &str) -> Value {
    json!({"session_id":row["session_id"],"title":row["title"]["text"],"created_at":row["created_at"],"closed_at":row["closed_at"],"agent_did":row["agent_did"],"tags":row["tags"],"node_did":row["node_did"],"requester_did":row["requester_did"],"is_current":current_session.is_some_and(|id|super::is_current_session(agent,id,row["node_did"].as_str().unwrap_or_default(),row["session_id"].as_str().unwrap_or_default())),"session_doc_id":row["_docID"]})
}

pub const OUTPUT_PAGE_BYTES: usize = 16_000;
/// Search stops reading a session's headers once it has enough hits.
const SEARCH_MESSAGE_PAGE: usize = if cfg!(test) { 1 } else { 100 };

pub(super) const OUTPUT_ORDER: &[&str] = &[
    "text",
    "next_call",
    "complete",
    "offset_bytes",
    "next_offset_bytes",
    "total_bytes",
    "output_hash",
    "tool_name",
    "call_id",
    "tool_call_doc_id",
    "session_id",
];

pub(super) struct AnswerFirst<'a>(pub &'a Value);

impl Serialize for AnswerFirst<'_> {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::{SerializeMap, SerializeSeq};
        match self.0 {
            Value::Object(fields) => {
                let order = [
                    "sessions",
                    "hits",
                    "messages",
                    "count",
                    "session",
                    "help",
                    "session_id",
                    "title",
                    "text",
                    "error_preview",
                    "failure_class",
                    "denial_reason",
                    "excerpt",
                    "closed_at",
                    "created_at",
                    "agent_did",
                    "tags",
                    "message_doc_id",
                    "session_doc_id",
                    "payload_references",
                    "next_cursor",
                    "details",
                    "scope",
                ];
                let mut map = serializer.serialize_map(Some(fields.len()))?;
                for key in order {
                    if let Some(value) = fields.get(key) {
                        map.serialize_entry(key, &AnswerFirst(value))?;
                    }
                }
                for (key, value) in fields {
                    if !order.contains(&key.as_str()) {
                        map.serialize_entry(key, &AnswerFirst(value))?;
                    }
                }
                map.end()
            }
            Value::Array(values) => {
                let mut seq = serializer.serialize_seq(Some(values.len()))?;
                for value in values {
                    seq.serialize_element(&AnswerFirst(value))?;
                }
                seq.end()
            }
            value => value.serialize(serializer),
        }
    }
}

pub(super) async fn run(
    tool: &SessionHistoryTool,
    call: &gents_loop::tool::ToolCallEnvelope,
    args: &SessionOptions,
    action: &str,
    topic: Option<&str>,
) -> Result<Value> {
    if action == "help" {
        return Ok(json!({"help":action_help(topic)?}));
    }
    let current = crate::runtime_context::tool_runtime_context(call);
    if let Some(context) = &current {
        anyhow::ensure!(
            context.node_did.as_deref() == Some(tool.node_did.as_str()),
            guided(
                "sessions requires the running node",
                json!({"argv":["help"]})
            )
        );
    }
    let requester = current
        .as_ref()
        .and_then(|context| context.requester_did.clone());
    let current_session = current.and_then(|context| context.session_id);
    let agent = tool.node_did.clone();
    let identity = tool.actor.clone();
    let args = args.clone();
    let action = action.to_owned();
    ConfigAccess::transact_local_readonly(
        &tool.node,
        Some(identity),
        "tool.sessions.discovery",
        move |txn| {
            let requester = requester.clone();
            let agent = agent.clone();
            let args = args.clone();
            let action = action.clone();
            let current_session = current_session.clone();
            Box::pin(async move {
                execute(
                    txn,
                    &agent,
                    requester.as_deref(),
                    current_session.as_deref(),
                    &args,
                    &action,
                )
                .await
            })
        },
    )
    .await
}

async fn execute(
    txn: &ConfigApplyTxn<'_>,
    agent: &str,
    requester: Option<&str>,
    current_session: Option<&str>,
    args: &SessionOptions,
    action: &str,
) -> Result<Value> {
    let limit = clamp_limit(args.limit).min(100);
    let filter = args.filter.clone().unwrap_or_default();
    anyhow::ensure!(
        args.limit.is_none_or(|limit| (1..=100).contains(&limit)),
        guided("limit must be 1 through 100", json!({"argv":["help"]}))
    );
    if action == "output" {
        return tool_output(txn, agent, current_session, args).await;
    }
    if matches!(action, "get" | "transcript" | "sketch" | "scan") {
        let id = args
            .session_id
            .as_deref()
            .filter(|id| !id.trim().is_empty())
            .with_context(|| guided("session_id required", json!({"argv":["list"]})))?;
        let session = authorized_session(txn, agent, id).await?;
        let agent = session["node_did"]
            .as_str()
            .context("session node DID missing")?;
        let requester = session["requester_did"].as_str();
        if action == "sketch" {
            return super::retrieval::sketch(txn, agent, requester, &session, id, args).await;
        }
        if action == "scan" {
            return super::retrieval::scan(txn, agent, requester, id, args, limit).await;
        }
        if action == "get" {
            let details = if args.details {
                let value = txn
                    .execute(&super::investigation::session_investigation_scoped_query(
                        agent,
                        id,
                        Some(requester),
                    ))
                    .await?;
                let envelope: super::InvestigationEnvelope =
                    super::decode(value.get("data"), "session investigation")?;
                let docs = envelope
                    .requests
                    .iter()
                    .map(|row| row.doc_id.clone().context("request has no physical ID"))
                    .collect::<Result<Vec<_>>>()?;
                let query = super::investigation::session_investigation_calls_scoped_query(
                    agent,
                    id,
                    &docs,
                    Some(requester),
                );
                let mut value = txn.execute(&query).await?;
                retain_children_of(txn, &session, &mut value).await?;
                let calls: super::InvestigationCallsEnvelope =
                    super::decode(value.get("data"), "session investigation calls")?;
                Some(super::investigation::build_session_investigation(
                    agent, id, envelope, calls,
                )?)
            } else {
                None
            };
            return Ok(match details {
                Some(details) => json!({"session":session,"details":details}),
                None => json!({"session":session_summary(session)}),
            });
        }
        return transcript(txn, agent, requester, id, args, limit).await;
    }
    anyhow::ensure!(
        action != "count" || args.cursor.is_none(),
        guided("count does not accept cursor", json!({"argv":["count"]}))
    );
    let cursor = args
        .cursor
        .as_deref()
        .map(serde_json::from_str::<Cursor>)
        .transpose()
        .with_context(|| guided("invalid cursor", json!({"argv":["list"]})))?;
    if action == "count" && filter.text.is_none() {
        let count = txn
            .read_view(&gents_session::views::SessionCount {
                page: page_view(agent, &filter, None)?,
            })
            .await?
            .into_iter()
            .next()
            .context("sessions exact aggregate count missing")?;
        return Ok(
            json!({"count":count,"scope":{"node_did":agent,"requester_did":requester,"visibility":"acp"}}),
        );
    }
    let needle = if action == "search" {
        Some(
            args.query
                .as_deref()
                .filter(|query| !query.trim().is_empty())
                .ok_or_else(|| missing_search_query(args))?,
        )
    } else {
        None
    };
    if let Some(needle) = needle {
        let resume_indexed_offset = cursor.as_ref().and_then(|c| c.indexed_offset);
        if cursor.is_none() || resume_indexed_offset.is_some() {
            let offset = resume_indexed_offset.unwrap_or(0);
            let needed = offset.saturating_add(limit);
            let candidate_cap = needed.saturating_add(1).saturating_mul(4).max(40);
            let indexed = crate::external_import::search_session_chunks_in_txn(
                txn,
                &crate::external_import::ChunkSearchScope {
                    node_did: agent,
                    within: None,
                },
                needle,
                candidate_cap,
            )
            .await?;
            if !indexed.hits.is_empty() {
                let mut lexical_hits: Vec<(Value, Option<String>)> = Vec::new();
                let mut dense_only_hits: Vec<(Value, Option<String>)> = Vec::new();
                let mut indexed_lexical_ranges: rapidhash::RapidHashMap<String, Vec<(i64, i64)>> =
                    rapidhash::RapidHashMap::default();
                for chunk_hit in indexed.hits {
                    let Some(session_row) =
                        authorized_filtered_session(txn, agent, &filter, &chunk_hit.session_id)
                            .await?
                    else {
                        continue;
                    };
                    let session_requester = session_row
                        .get("requester_did")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    let has_bm25 = chunk_hit.bm25_rank.is_some();
                    if has_bm25 {
                        indexed_lexical_ranges
                            .entry(chunk_hit.session_id.clone())
                            .or_default()
                            .push((chunk_hit.turn_start, chunk_hit.turn_end));
                    }
                    let mut hit = json!({
                        "session_id": chunk_hit.session_id,
                        "title": session_row.pointer("/title/text").and_then(Value::as_str),
                        "tags": session_row.get("tags").cloned().unwrap_or(Value::Array(Vec::new())),
                        "chunk_key": chunk_hit.chunk_key,
                        "turn_start": chunk_hit.turn_start,
                        "turn_end": chunk_hit.turn_end,
                        "snippet": chunk_hit.snippet,
                        "score": chunk_hit.score,
                        "bm25_rank": chunk_hit.bm25_rank,
                        "dense_rank": chunk_hit.dense_rank,
                        "created_at": chunk_hit.created_at,
                    });
                    if let Some(ext) = session_row.pointer("/provenance/external_import") {
                        if let Some(obj) = hit.as_object_mut() {
                            obj.insert("external_import".to_owned(), ext.clone());
                        }
                    }
                    if has_bm25 {
                        lexical_hits.push((hit, session_requester));
                    } else {
                        dense_only_hits.push((hit, session_requester));
                    }
                }
                const MAX_NATIVE_SUPPLEMENT_SESSIONS: usize = 32;
                let native_target = needed.saturating_add(1);
                let mut native_hits: Vec<(Value, Option<String>)> = Vec::new();
                let mut native_sessions_scanned = 0usize;
                let mut scan_cursor = None;
                let mut native_scan_truncated = false;
                'native_scan: loop {
                    if native_sessions_scanned >= MAX_NATIVE_SUPPLEMENT_SESSIONS {
                        native_scan_truncated = true;
                        break;
                    }
                    let page = txn
                        .read_view(&page_view(agent, &filter, scan_cursor.as_ref())?)
                        .await?;
                    if page.is_empty() {
                        break;
                    }
                    let exhausted = page.len() < 100;
                    let page_len = page.len();
                    for (idx, row) in page.into_iter().enumerate() {
                        let position = Cursor {
                            hit_sequence: None,
                            indexed_offset: None,
                            native_only: true,
                            created_at: row.session.created_at.clone(),
                            session_id: row.session.session_id.clone(),
                        };
                        let row_val = serde_json::to_value(row)?;
                        scan_cursor = Some(position);
                        if row_val.pointer("/provenance/external_import").is_some() {
                            continue;
                        }
                        if !matches_text(&row_val, filter.text.as_deref()) {
                            continue;
                        }
                        native_sessions_scanned += 1;
                        let session_id = row_val
                            .get("session_id")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        let covered_ranges =
                            indexed_lexical_ranges.get(session_id).map(Vec::as_slice);
                        let row_requester = row_val
                            .get("requester_did")
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                        let session_hits = search_session(
                            txn,
                            &row_val,
                            needle,
                            None,
                            covered_ranges,
                            native_target.saturating_sub(native_hits.len()),
                        )
                        .await?;
                        for (_, hit) in session_hits {
                            native_hits.push((hit, row_requester.clone()));
                            if native_hits.len() == native_target {
                                break 'native_scan;
                            }
                        }
                        if native_sessions_scanned >= MAX_NATIVE_SUPPLEMENT_SESSIONS {
                            if idx + 1 < page_len || !exhausted {
                                native_scan_truncated = true;
                            }
                            break 'native_scan;
                        }
                    }
                    if exhausted {
                        break;
                    }
                }
                let mut combined = Vec::with_capacity(
                    lexical_hits.len() + native_hits.len() + dense_only_hits.len(),
                );
                combined.extend(lexical_hits);
                combined.extend(native_hits);
                combined.extend(dense_only_hits);
                let total = combined.len();
                let raw_page: Vec<(Value, Option<String>)> =
                    combined.into_iter().skip(offset).take(limit).collect();
                if !raw_page.is_empty() {
                    let next_offset = offset + raw_page.len();
                    let page_hits =
                        super::retrieval::enrich_search_hits(txn, agent, raw_page, args.oneline)
                            .await?;
                    let next_cursor = if next_offset < total {
                        Some(serde_json::to_string(&Cursor {
                            created_at: String::new(),
                            session_id: String::new(),
                            hit_sequence: None,
                            indexed_offset: Some(next_offset),
                            native_only: false,
                        })?)
                    } else if native_scan_truncated {
                        scan_cursor
                            .as_ref()
                            .map(serde_json::to_string)
                            .transpose()?
                    } else {
                        None
                    };
                    return Ok(json!({
                        "hits": page_hits,
                        "next_cursor": next_cursor,
                        "search_kind": indexed.ranking,
                    }));
                }
                if resume_indexed_offset.is_some() {
                    let next_cursor = if native_scan_truncated {
                        scan_cursor
                            .as_ref()
                            .map(serde_json::to_string)
                            .transpose()?
                    } else {
                        None
                    };
                    return Ok(json!({
                        "hits": [],
                        "next_cursor": next_cursor,
                        "search_kind": indexed.ranking,
                    }));
                }
            }
        }
    }
    const MAX_LITERAL_SCAN_SESSIONS: usize = 64;
    let mut selected = Vec::new();
    let mut hits: Vec<(Value, Option<String>)> = Vec::new();
    let mut count = 0usize;
    let mut literal_sessions_scanned = 0usize;
    let native_only_continuation = cursor.as_ref().is_some_and(|c| c.native_only);
    let mut scan_cursor = cursor;
    let mut last_selected = None;
    let mut last_hit = None;
    loop {
        let page = txn
            .read_view(&page_view(agent, &filter, scan_cursor.as_ref())?)
            .await?;
        if page.is_empty() {
            break;
        }
        let exhausted = page.len() < 100;
        let page_len = page.len();
        for (idx, row) in page.into_iter().enumerate() {
            let position = Cursor {
                hit_sequence: None,
                indexed_offset: None,
                native_only: native_only_continuation,
                created_at: row.session.created_at.clone(),
                session_id: row.session.session_id.clone(),
            };
            let row = serde_json::to_value(row)?;
            let resume_sequence = scan_cursor
                .as_ref()
                .filter(|cursor| cursor.session_id == position.session_id)
                .and_then(|cursor| cursor.hit_sequence);
            scan_cursor = Some(position.clone());
            if native_only_continuation && row.pointer("/provenance/external_import").is_some() {
                continue;
            }
            if !matches_text(&row, filter.text.as_deref()) {
                continue;
            }
            if let Some(needle) = needle {
                literal_sessions_scanned += 1;
                let row_requester = row
                    .get("requester_did")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let session_hits = search_session(
                    txn,
                    &row,
                    needle,
                    resume_sequence,
                    None,
                    limit.saturating_add(1).saturating_sub(hits.len()),
                )
                .await?;
                for (sequence, hit) in session_hits {
                    if hits.len() == limit {
                        let enriched =
                            super::retrieval::enrich_search_hits(txn, agent, hits, args.oneline)
                                .await?;
                        return Ok(
                            json!({"hits":enriched,"next_cursor":serde_json::to_string(&last_hit)?,"search_kind":"literal_scan"}),
                        );
                    }
                    hits.push((hit, row_requester.clone()));
                    last_hit = Some(Cursor {
                        hit_sequence: Some(sequence),
                        ..position.clone()
                    });
                }
                let more_sessions = idx + 1 < page_len || !exhausted;
                if literal_sessions_scanned >= MAX_LITERAL_SCAN_SESSIONS && more_sessions {
                    let enriched =
                        super::retrieval::enrich_search_hits(txn, agent, hits, args.oneline)
                            .await?;
                    return Ok(
                        json!({"hits":enriched,"next_cursor":serde_json::to_string(&position)?,"search_kind":"literal_scan"}),
                    );
                }
            } else {
                count += 1;
                if action != "count" {
                    if selected.len() == limit {
                        return Ok(
                            json!({"sessions":selected,"next_cursor":serde_json::to_string(&last_selected)? ,"scope":{"node_did":agent,"requester_did":requester}}),
                        );
                    }
                    selected.push(compact(&row, current_session, agent));
                    last_selected = Some(position);
                }
            }
        }
        if exhausted {
            break;
        }
    }
    Ok(if action == "count" {
        json!({"count":count,"scope":{"node_did":agent,"requester_did":requester,"visibility":"acp"}})
    } else if action == "search" {
        let enriched = super::retrieval::enrich_search_hits(txn, agent, hits, args.oneline).await?;
        json!({"hits":enriched,"next_cursor":null,"search_kind":"literal_scan"})
    } else {
        json!({"sessions":selected,"next_cursor":null,"scope":{"node_did":agent,"requester_did":requester}})
    })
}

/// What a caller watching or locating a session reads: null fields and the
/// signed creation receipt are left to `details: true`, which returns the
/// document whole.
fn session_summary(mut session: Value) -> Value {
    if let Some(provenance) = session.get_mut("provenance").and_then(Value::as_object_mut) {
        provenance.remove("creation_receipt");
    }
    fn drop_nulls(value: &mut Value) {
        if let Value::Object(fields) = value {
            fields.retain(|_, field| !field.is_null());
            fields.values_mut().for_each(drop_nulls);
        }
    }
    drop_nulls(&mut session);
    session
}

async fn authorized_filtered_session(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    filter: &SessionFilter,
    id: &str,
) -> Result<Option<Value>> {
    let mut page = page_view(node_did, filter, None)?;
    page.input.session_id = Some(id.to_owned());
    page.limit = Some(2);
    let mut sessions = txn.read_view(&page).await?;
    if sessions.len() != 1 {
        return Ok(None);
    }
    let row = serde_json::to_value(sessions.remove(0))?;
    if !matches_text(&row, filter.text.as_deref()) {
        return Ok(None);
    }
    Ok(Some(row))
}

/// Keeps the child requests the session's own Agent created, whoever reads the
/// session.
async fn retain_children_of(
    txn: &ConfigApplyTxn<'_>,
    session: &Value,
    response: &mut Value,
) -> Result<()> {
    let agent = session["agent_did"]
        .as_str()
        .context("session Agent DID missing")?;
    let Some(children) = response["data"]
        .get_mut("AgentRequest")
        .and_then(Value::as_array_mut)
    else {
        return Ok(());
    };
    let ids = children
        .iter()
        .map(|row| row["_docID"].as_str().map(str::to_owned))
        .collect::<Option<Vec<_>>>()
        .context("child request has no physical ID")?;
    let mut created = std::collections::BTreeSet::new();
    for batch in ids.chunks(query::owners::MAX_OWNER_OBSERVATIONS) {
        let owners = txn.document_owners("AgentRequest", batch).await?;
        created.extend(owners.into_iter().filter_map(|row| {
            (row.owner.as_ref().map(identity::Did::as_str) == Some(agent)).then_some(row.doc_id)
        }));
    }
    children.retain(|row| {
        row["_docID"]
            .as_str()
            .is_some_and(|id| created.contains(id))
    });
    Ok(())
}

async fn authorized_session(txn: &ConfigApplyTxn<'_>, node_did: &str, id: &str) -> Result<Value> {
    let mut sessions = txn
        .read_view(&gents_session::views::SessionPage {
            input: gents_protocol::operations::session::SessionListInput {
                node_did: Some(node_did.to_owned()),
                session_id: Some(id.to_owned()),
                include_archived: true,
                ..Default::default()
            },
            limit: Some(2),
            ..Default::default()
        })
        .await?;
    if sessions.len() != 1 {
        let message = if sessions.is_empty() && id.starts_with("bae-") {
            format!(
                "{id:?} looks like a DefraDB _docID rather than a session_id; pass AgentSession.session_id or call sessions [\"list\"] to discover valid session_id values"
            )
        } else {
            "session is unavailable or ambiguous under ACP".to_owned()
        };
        anyhow::bail!(guided(message, json!({"argv": ["list"]})));
    }
    Ok(serde_json::to_value(sessions.remove(0))?)
}

async fn tool_output(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    current_session: Option<&str>,
    args: &SessionOptions,
) -> Result<Value> {
    let nonblank = |value: &Option<String>| {
        value
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    let session_id = nonblank(&args.session_id)
        .or_else(|| current_session.map(str::to_owned))
        .with_context(|| {
            guided(
                "output needs session_id outside a session",
                json!({"argv":["list"]}),
            )
        })?;
    let call_id = nonblank(&args.call_id);
    let named_doc = nonblank(&args.tool_call_doc_id);
    let session = authorized_session(txn, node_did, &session_id).await?;
    let agent = session["node_did"]
        .as_str()
        .context("session node DID missing")?;
    let requester = session["requester_did"].as_str();
    let transcript_call = json!({"argv":["transcript", session_id]});
    let tool_call_doc_id = match (named_doc, &call_id) {
        (Some(doc), _) => doc,
        (None, Some(key)) => {
            let headers = rows(
                txn.execute(&format!(
                    "{{AgentMessage(filter: {{{}}},order: {{sequence: ASC}}) {{{}}}}}",
                    filed_session_scope_filter(agent, &session_id, requester),
                    gents_protocol::output::rows::AGENT_MESSAGE_FIELDS
                ))
                .await?,
                "AgentMessage",
            )?;
            let mut docs = std::collections::BTreeSet::new();
            for row in &headers {
                let header = gents_protocol::output::rows::decode_transcript_message_row(row)?;
                for block in &header.message.blocks {
                    use gents_protocol::output::MessageBlock;
                    let (MessageBlock::ToolCall {
                        tool_call_doc_id,
                        id,
                        call_id,
                        ..
                    }
                    | MessageBlock::ToolResult {
                        tool_call_doc_id,
                        id,
                        call_id,
                        ..
                    }) = block
                    else {
                        continue;
                    };
                    if id == key || call_id.as_deref() == Some(key.as_str()) {
                        docs.insert(tool_call_doc_id.clone());
                    }
                }
            }
            match docs.len() {
                0 => bail!(guided(
                    format!("no tool call with call_id {key} in session {session_id}; transcript lists each message's tool_calls with their call_id"),
                    transcript_call
                )),
                1 => docs.pop_first().unwrap(),
                _ => bail!(guided(
                    format!(
                        "call_id {key} names {} tool calls in session {session_id}: {}",
                        docs.len(),
                        docs.iter().cloned().collect::<Vec<_>>().join(", ")
                    ),
                    json!({"argv":["output"],"options":{"session_id":session_id,"tool_call_doc_id":docs.first()}})
                )),
            }
        }
        (None, None) => bail!(guided(
            "output requires call_id",
            json!({"argv":["help","output"]})
        )),
    };
    let read = gents_session::tool_call::query::result::load_tool_call_read_in_txn(
        txn,
        &tool_call_doc_id,
        agent,
        &session_id,
        requester,
    )
    .await
    .map_err(|error| guided(format!("{error:#}"), transcript_call.clone()))?;
    let mut next_options = json!({"session_id":session_id});
    match &call_id {
        Some(call_id) => next_options["call_id"] = json!(call_id),
        None => next_options["tool_call_doc_id"] = json!(tool_call_doc_id),
    }
    let next = json!({"argv":["output"],"options":next_options});
    let Some(output) = read.raw_result.as_deref() else {
        if read.result.is_none() || !read.lifecycle_state.is_terminal() {
            bail!(guided(
                format!(
                    "tool call {tool_call_doc_id} has no delivered output yet (state {:?})",
                    read.lifecycle_state
                ),
                next
            ));
        }
        bail!(guided(
            format!("tool call {tool_call_doc_id} has no single text output to page"),
            transcript_call
        ));
    };
    let offset = args.offset_bytes.unwrap_or(0);
    let page = crate::builtin::defra_query::utf8_page(
        output,
        offset,
        args.expected_hash.as_deref(),
        OUTPUT_PAGE_BYTES,
    )
    .map_err(|error| {
        let reason = match error {
            crate::builtin::defra_query::Utf8PageError::MissingHash => {
                "offset_bytes past 0 requires expected_hash"
            }
            crate::builtin::defra_query::Utf8PageError::Changed => {
                "output changed since expected_hash; restart at offset 0"
            }
            crate::builtin::defra_query::Utf8PageError::Offset => {
                "offset_bytes is not a UTF-8 boundary within the output"
            }
        };
        guided(reason, next.clone())
    })?;
    let complete = page.end == output.len();
    let next_call = (!complete).then(|| {
        let mut next = next.clone();
        next["options"]["offset_bytes"] = json!(page.end);
        next["options"]["expected_hash"] = json!(page.hash);
        next
    });
    Ok(json!({
        "text": page.text,
        "next_call": next_call,
        "complete": complete,
        "offset_bytes": offset,
        "next_offset_bytes": page.end,
        "total_bytes": output.len(),
        "output_hash": page.hash,
        "tool_name": read.tool_name,
        "call_id": call_id,
        "tool_call_doc_id": tool_call_doc_id,
        "session_id": session_id,
    }))
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct TranscriptCursor {
    sequence: u32,
    #[serde(default)]
    offset: usize,
}

async fn transcript(
    txn: &ConfigApplyTxn<'_>,
    agent: &str,
    requester: Option<&str>,
    id: &str,
    args: &SessionOptions,
    limit: usize,
) -> Result<Value> {
    super::retrieval::validate_sequence_range("transcript", args.from_sequence, args.to_sequence)?;
    if args.tail && args.cursor.is_some() {
        bail!(guided(
            "tail cannot be combined with cursor; omit cursor to read the latest messages, or pass to_sequence to page earlier",
            json!({"argv":["transcript", id],"options":{"tail":true}})
        ));
    }
    let cursor = args
        .cursor
        .as_deref()
        .map(serde_json::from_str::<TranscriptCursor>)
        .transpose()
        .with_context(|| {
            guided(
                "invalid transcript cursor",
                json!({"argv":["transcript","<ID>"]}),
            )
        })?;
    let lower_clause = match (&cursor, args.from_sequence) {
        (Some(cursor), from) => {
            if cursor.offset == 0 {
                let effective = from.map_or(cursor.sequence, |f| {
                    f.saturating_sub(1).max(cursor.sequence)
                });
                if from.is_some_and(|f| f > cursor.sequence) {
                    format!("_ge: {}", from.unwrap())
                } else {
                    format!("_gt: {effective}")
                }
            } else {
                let effective = from.map_or(cursor.sequence, |f| f.max(cursor.sequence));
                format!("_ge: {effective}")
            }
        }
        (None, Some(from)) => format!("_ge: {from}"),
        (None, None) => String::new(),
    };
    let upper_clause = args
        .to_sequence
        .map(|to| format!("_le: {to}"))
        .unwrap_or_default();
    let bounds = match (lower_clause.is_empty(), upper_clause.is_empty()) {
        (true, true) => String::new(),
        (false, true) => format!(",sequence: {{{lower_clause}}}"),
        (true, false) => format!(",sequence: {{{upper_clause}}}"),
        (false, false) => format!(",sequence: {{{lower_clause}, {upper_clause}}}"),
    };
    let page_limit = limit.min(6);
    let order = if args.tail { "DESC" } else { "ASC" };
    let mut headers = rows(
        txn.execute(&format!(
            "{{AgentMessage(filter: {{{}{bounds}}},order: {{sequence: {order}}},limit: {}) {{{}}}}}",
            filed_session_scope_filter(agent, id, requester),
            page_limit + 1,
            gents_protocol::output::rows::AGENT_MESSAGE_FIELDS
        ))
        .await?,
        "AgentMessage",
    )?;
    let has_older = args.tail && headers.len() > page_limit;
    if args.tail {
        headers.truncate(page_limit);
        headers.reverse();
    }
    let mut reader = TxnCanonicalReader::new(txn, agent, requester);
    let observed = headers
        .iter()
        .map(gents_protocol::output::rows::decode_transcript_message_row)
        .collect::<Result<Vec<_>, _>>()?;
    reader.observe_headers(&observed);
    let doc_ids: Vec<String> = observed
        .iter()
        .take(page_limit)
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
    let outcomes = load_tool_call_outcomes_in_txn(txn, agent, id, requester, &doc_ids).await?;
    let mut loaded_ids = Vec::new();
    let mut loaded_messages = Vec::new();
    for row in headers.iter().take(page_limit) {
        let header_id = row["_docID"]
            .as_str()
            .context("header has no physical ID")?;
        let (header, message) = reader.load_message(header_id).await?;
        loaded_ids.push(header_id);
        loaded_messages.push((header, message));
    }
    let mut failed_outputs = harvest_page_tool_outputs(&loaded_messages);
    let tool_ctx = TranscriptToolContext {
        txn,
        agent,
        requester,
        session_id: id,
        outcomes: &outcomes,
    };
    let mut messages = Vec::new();
    let mut next = None;
    let last_index = loaded_ids.len().saturating_sub(1);
    for (index, (header_id, (header, message))) in
        loaded_ids.iter().zip(loaded_messages.iter()).enumerate()
    {
        let presentation = gents_protocol::transcript::present_message(message);
        let body_markdown = if presentation.has_tool_results {
            render_transcript_message_body(header, message, id, &outcomes)
        } else {
            presentation.body_markdown
        };
        let offset = cursor
            .as_ref()
            .filter(|cursor| cursor.sequence == header.sequence)
            .map_or(0, |cursor| cursor.offset);
        let text: String = body_markdown.chars().skip(offset).take(8000).collect();
        let consumed = offset.saturating_add(text.chars().count());
        let complete = body_markdown.chars().count() <= consumed;
        let mut entry =
            json!({"sequence":header.sequence,"role":presentation.role.label(),"text":text});
        let calls = transcript_tool_calls(&tool_ctx, &mut failed_outputs, &header.blocks).await?;
        if !calls.is_empty() {
            entry["tool_calls"] = json!(calls);
        }
        let results =
            transcript_tool_results(&tool_ctx, &mut failed_outputs, &header.blocks, message)
                .await?;
        if !results.is_empty() {
            entry["tool_results"] = json!(results);
        }
        if offset != 0 || !complete {
            entry["text_offset"] = json!(offset);
            entry["text_complete"] = json!(complete);
        }
        if args.details {
            entry["message_doc_id"] = json!(header_id);
            entry["payload_references"] = json!(header.payload_references());
        }
        messages.push(entry);
        if !complete {
            if args.tail {
                if index == last_index {
                    next = Some(serde_json::to_string(&TranscriptCursor {
                        sequence: header.sequence,
                        offset: consumed,
                    })?);
                }
                continue;
            }
            next = Some(serde_json::to_string(&TranscriptCursor {
                sequence: header.sequence,
                offset: consumed,
            })?);
            break;
        }
        if !args.tail && headers.len() > messages.len() {
            next = Some(serde_json::to_string(&TranscriptCursor {
                sequence: header.sequence,
                offset: 0,
            })?);
        } else {
            next = None;
        }
    }
    let mut response = json!({"messages":messages,"session_id":id,"next_cursor":next});
    if has_older {
        response["has_older"] = json!(true);
        if let Some(first_seq) = loaded_messages.first().map(|(header, _)| header.sequence) {
            if first_seq > 0 {
                response["older_to_sequence"] = json!(first_seq - 1);
            }
        }
    }
    Ok(response)
}

struct TranscriptToolContext<'a, 'txn> {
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
    ctx: &TranscriptToolContext<'_, '_>,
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
    ctx: &TranscriptToolContext<'_, '_>,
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

async fn search_session(
    txn: &ConfigApplyTxn<'_>,
    session: &Value,
    needle: &str,
    resume_sequence: Option<i64>,
    skip_ranges: Option<&[(i64, i64)]>,
    remaining: usize,
) -> Result<Vec<(i64, Value)>> {
    let id = session["session_id"]
        .as_str()
        .context("session ID missing")?;
    let agent = session["node_did"]
        .as_str()
        .context("session node DID missing")?;
    let requester = session["requester_did"].as_str();
    let mut hits = Vec::new();
    if resume_sequence.is_none() && skip_ranges.is_none() && matches_text(session, Some(needle)) {
        hits.push((-1, json!({"session_id":id,"session_doc_id":session["_docID"],"title":session["title"]["text"],"source":"metadata"})));
    }
    let mut reader = TxnCanonicalReader::new(txn, agent, requester);
    let needle_lower = needle.to_lowercase();
    let mut after = resume_sequence;
    'pages: loop {
        let bound = after
            .map(|sequence| format!(",sequence: {{_gt: {sequence}}}"))
            .unwrap_or_default();
        let headers = rows(txn.execute(&format!("{{AgentMessage(filter: {{{}{bound}}},order: {{sequence: ASC}},limit: {SEARCH_MESSAGE_PAGE}) {{{}}}}}",filed_session_scope_filter(agent,id,requester),gents_protocol::output::rows::AGENT_MESSAGE_FIELDS)).await?,"AgentMessage")?;
        let observed = headers
            .iter()
            .map(gents_protocol::output::rows::decode_transcript_message_row)
            .collect::<Result<Vec<_>, _>>()?;
        reader.observe_headers(&observed);
        let exhausted = headers.len() < SEARCH_MESSAGE_PAGE;
        for row in headers {
            if hits.len() >= remaining {
                break 'pages;
            }
            let header_id = row["_docID"].as_str().context("header ID missing")?;
            let sequence = row["sequence"]
                .as_i64()
                .context("message has no sequence")?;
            after = Some(sequence);
            // Filter sequences already covered by BM25 chunks BEFORE counting
            // against `remaining`, so covered hits never starve unindexed tail hits.
            if skip_ranges.is_some_and(|ranges| {
                ranges
                    .iter()
                    .any(|&(start, end)| sequence >= start && sequence <= end)
            }) {
                continue;
            }
            let (header, message) = reader.load_message(header_id).await?;
            let text = gents_protocol::transcript::present_message(&message).body_markdown;
            if let Some(position) = text.to_lowercase().find(&needle_lower) {
                let excerpt: String = text
                    .chars()
                    .skip(
                        text.to_lowercase()[..position]
                            .chars()
                            .count()
                            .saturating_sub(80),
                    )
                    .take(240)
                    .collect();
                hits.push((sequence, json!({"session_id":id,"message_doc_id":header_id,"sequence":header.sequence,"excerpt":excerpt,"payload_references":header.payload_references()})));
            }
        }
        if exhausted {
            break;
        }
    }
    Ok(hits)
}

#[cfg(test)]
mod tests;
