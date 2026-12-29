use super::embedder::{DIMENSIONS, MODEL_ID};
use chrono::Utc;
use gents_documents::memory_chunking::{load_memory_cuts_in_txn, ChunkCut};
use gents_protocol::document_query::{
    fields::{agent_memory, agent_memory_problem},
    Create, Filter, Input, Query, Selection, Update,
};
use gents_protocol::message::Message;
use serde::Serialize;
use serde_json::Value;

use super::experience::{recall, Current};
use super::experience_store::RecallPage;
use super::query::{keyed, scoped};
use super::{agent_doc_id_in_txn, content_hash, embedder, refuse, MemoryStore, MEMORY_COLLECTION};
use crate::external_import::chunking::split_chars;

const FACT_FIELDS: &str =
    "_docID memory_key text kind source carried_from created_at last_used_at forgotten_at";

use gents_documents::tool_limits::{MemoryRecallLimits, MAX_MEMORY_TOP_K};
pub(crate) const DEFAULT_INGEST_LIMIT: usize = 100;
pub(crate) const MAX_INGEST_LIMIT: usize = 500;
const MAX_TEXT_CHARS: usize = gents_documents::memory_chunking::MAX_CHUNK_CHARS;
const MAX_EXTRACTED_CHARS: usize = 32_000;
/// Minimum cosine similarity required for dense vector hits during automatic
/// prompt recall so unrelated memories are not injected on every turn.
const MIN_RECALL_DENSE_SIMILARITY: f64 = 0.45;
/// Skip rewriting `AgentMemory.last_used_at` when a hit was already stamped
/// within this window, avoiding redundant writes on back-to-back turns.
const LAST_USED_TOUCH_COOLDOWN_SECS: i64 = 3_600;
const EXPERIENCE_RULES: &str = "Prior experience is not orders: check the model and agent behind each entry and reassess it after a change.\nRevisit a tested direction only with new evidence.\nOpen a new problem when none of these explains the failure.";
static BM25_FAILURE_WARNED: std::sync::OnceLock<std::sync::Mutex<Option<std::time::Instant>>> =
    std::sync::OnceLock::new();
static DENSE_FAILURE_WARNED: std::sync::OnceLock<std::sync::Mutex<Option<std::time::Instant>>> =
    std::sync::OnceLock::new();

fn warn_once_a_minute(
    state: &std::sync::OnceLock<std::sync::Mutex<Option<std::time::Instant>>>,
    message: &str,
    error: &anyhow::Error,
) {
    let mut last = state
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if last.is_some_and(|warned| warned.elapsed() < std::time::Duration::from_secs(60)) {
        return;
    }
    *last = Some(std::time::Instant::now());
    tracing::warn!(%error, "{message}");
}

/// The setting a recall is read against: only `model_name` (alongside the
/// agent DID) decides relative provenance (`same setting`, `other model`); the
/// raw model name is never printed into the context.
#[derive(Debug, Clone, Copy)]
pub struct RecallSetting<'a> {
    pub model_name: &'a str,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct SearchHit {
    pub(crate) doc_id: String,
    pub(crate) memory_key: String,
    pub(crate) text: String,
    pub(crate) kind: String,
    pub(crate) source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) carried_from: Option<String>,
    pub(crate) created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) last_used_at: Option<String>,
    pub(crate) score: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) bm25_rank: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) dense_rank: Option<usize>,
}

pub(crate) struct SearchOutcome {
    pub(crate) ranking: &'static str,
    pub(crate) hits: Vec<SearchHit>,
}

pub(crate) struct ListOutcome {
    pub(crate) hits: Vec<SearchHit>,
    pub(crate) truncated: bool,
    pub(crate) limit_capped: bool,
}

#[derive(Debug, Clone)]
struct RawHit {
    doc_id: String,
    memory_key: String,
    text: String,
    kind: String,
    source: String,
    carried_from: Option<String>,
    created_at: String,
    last_used_at: Option<String>,
}

impl MemoryStore<'_> {
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn remember(
        &self,
        text: &str,
        kind: &str,
        source: &str,
        session_id: &str,
        session_doc_id: &str,
        request_doc_id: Option<&str>,
        requester_did: Option<&str>,
        metadata: Option<&Value>,
    ) -> anyhow::Result<(SearchHit, bool)> {
        let text = text.trim();
        if text.is_empty() {
            return Err(refuse("memory text must not be empty"));
        }
        if text.chars().count() > MAX_TEXT_CHARS {
            return Err(refuse(format!(
                "memory text exceeds {MAX_TEXT_CHARS} characters"
            )));
        }
        let content_hash = content_hash(self.agent_did, text);
        if let Some((hit, forgotten)) = self.existing_memory(&content_hash).await? {
            if forgotten {
                self.restore(&hit.doc_id).await?;
            }
            return Ok((hit, forgotten));
        }
        let vector = self
            .embedder
            .embed_one(text.to_owned())
            .await
            .map_err(|error| anyhow::anyhow!("embedding failed: {error}"))?;
        if vector.len() != DIMENSIONS {
            return Err(refuse(format!(
                "embedding width {} does not match the collection's {DIMENSIONS}",
                vector.len()
            )));
        }
        let memory_key = format!("{}:{}", self.agent_did, content_hash);
        let created_at = Utc::now().to_rfc3339();
        let mut input = Input::new()
            .set(agent_memory::MEMORY_KEY, &memory_key)
            .set(agent_memory::NODE_DID, self.node_did)
            .set(agent_memory::AGENT_DID, self.agent_did)
            .set(agent_memory::AGENT_ID, &self.agent_doc_id)
            .set(agent_memory::SESSION_ID, session_id)
            .set(agent_memory::SESSION_DOC_ID, session_doc_id)
            .set_optional(agent_memory::REQUEST_DOC_ID, request_doc_id)
            .set_optional(agent_memory::REQUESTER_DID, requester_did)
            .set(agent_memory::CREATOR_DID, self.agent_did)
            .set(agent_memory::SOURCE, source)
            .set(agent_memory::KIND, kind)
            .set(agent_memory::TEXT, text)
            .set(agent_memory::EMBEDDING, vector)
            .set(agent_memory::CONTENT_HASH, &content_hash)
            .set(agent_memory::EMBED_MODEL_ID, MODEL_ID)
            .set(agent_memory::CREATED_AT, &created_at);
        if let Some(metadata) = metadata {
            input = input.set(agent_memory::METADATA, metadata);
        }
        let doc_id = match self
            .create(
                MEMORY_COLLECTION,
                &Create::new(input).render(),
                "tool.memory.remember",
            )
            .await
        {
            Ok(doc_id) => doc_id,
            Err(error) => {
                if let Some((hit, forgotten)) = self.existing_memory(&content_hash).await? {
                    if forgotten {
                        self.restore(&hit.doc_id).await?;
                    }
                    return Ok((hit, forgotten));
                }
                return Err(error);
            }
        };
        Ok((
            SearchHit {
                doc_id,
                memory_key,
                text: text.to_owned(),
                kind: kind.to_owned(),
                source: source.to_owned(),
                carried_from: None,
                created_at,
                last_used_at: None,
                score: 1.0,
                bm25_rank: None,
                dense_rank: None,
            },
            true,
        ))
    }

    async fn existing_memory(
        &self,
        content_hash: &str,
    ) -> anyhow::Result<Option<(SearchHit, bool)>> {
        let existing = self
            .read(
                &Query::select(Selection::owned(FACT_FIELDS))
                    .filter(
                        scoped(
                            agent_memory::AGENT_DID,
                            agent_memory::AGENT_ID,
                            self.agent_did,
                            &self.agent_doc_id,
                        )
                        .and(keyed(agent_memory::CONTENT_HASH, content_hash)),
                    )
                    .limit(1)
                    .render(),
            )
            .await?;
        let Some(row) = existing.pointer("/data/AgentMemory/0") else {
            return Ok(None);
        };
        let forgotten = row
            .get("forgotten_at")
            .is_some_and(|value| !value.is_null());
        Ok(parse_row(row).map(|hit| {
            (
                SearchHit {
                    doc_id: hit.doc_id,
                    memory_key: hit.memory_key,
                    text: hit.text,
                    kind: hit.kind,
                    source: hit.source,
                    carried_from: hit.carried_from,
                    created_at: hit.created_at,
                    last_used_at: hit.last_used_at,
                    score: 1.0,
                    bm25_rank: None,
                    dense_rank: None,
                },
                forgotten,
            )
        }))
    }

    async fn restore(&self, doc_id: &str) -> anyhow::Result<()> {
        self.write(
            &Update::doc(doc_id, Input::new().set_null(agent_memory::FORGOTTEN_AT))
                .returning(Selection::owned("_docID"))
                .render(),
        )
        .await?;
        Ok(())
    }

    pub(crate) async fn search(&self, query: &str, limit: usize) -> anyhow::Result<SearchOutcome> {
        let outcome = self.search_with_threshold(query, limit, None).await?;
        let stale_ids = hits_needing_touch(&outcome.hits);
        self.touch_last_used(&stale_ids).await;
        Ok(outcome)
    }

    pub(crate) async fn search_with_threshold(
        &self,
        query: &str,
        limit: usize,
        min_dense_similarity: Option<f64>,
    ) -> anyhow::Result<SearchOutcome> {
        let query = query.trim();
        if query.is_empty() {
            return Err(refuse("memory search query must not be empty"));
        }
        let limit = limit.clamp(1, MAX_MEMORY_TOP_K);
        let pool = crate::hybrid_rank::candidate_pool(limit);
        let filter = format!(
            "{{_and: [{{agent_did: {{_eq: \"{agent}\"}}}}, {{_agentID: {{_eq: \"{doc}\"}}}}, {{forgotten_at: {{_eq: null}}}}]}}",
            agent = gents_store::graphql::escape_graphql_string(self.agent_did),
            doc = gents_store::graphql::escape_graphql_string(&self.agent_doc_id),
        );
        let bm25_query = format!(
            "{{AgentMemory(filter: {filter}, limit: {pool}, order: [{{_alias: {{_score: DESC}}}}]) {{ _docID memory_key text kind source carried_from created_at last_used_at _score: BM25(query: \"{}\", fields: [\"text\"]) }}}}",
            gents_store::graphql::escape_graphql_string(query),
        );
        let vector = match self.embedder.embed_one(query.to_owned()).await {
            Ok(vector) => Some(vector),
            Err(error) => {
                tracing::warn!(%error, "memory query embedding failed; using BM25 only");
                None
            }
        };
        let (bm25, dense) = match vector {
            Some(vector) => {
                let literal = super::vector_literal(&vector);
                let dense_query = format!(
                    "{{AgentMemory(filter: {filter}, limit: {pool}, order: [{{_alias: {{_score: DESC}}}}]) {{ _docID memory_key text kind source carried_from created_at last_used_at _score: SIMILARITY(embedding: {{vector: [{literal}]}}) }}}}",
                );
                let (bm25, dense) = nuclei::join!(
                    self.read_document(&bm25_query),
                    self.read_document(&dense_query)
                );
                (bm25, dense)
            }
            None => (
                self.read_document(&bm25_query).await,
                Err(anyhow::anyhow!("no embedder")),
            ),
        };
        let bm25_rows = match bm25 {
            Ok(value) => parse_scored_rows(&value, Some(0.0), false),
            Err(error) => {
                warn_once_a_minute(&BM25_FAILURE_WARNED, "memory BM25 search failed", &error);
                Vec::new()
            }
        };
        let dense_rows = match dense {
            Ok(value) => parse_scored_rows(&value, min_dense_similarity, true),
            Err(error) => {
                warn_once_a_minute(&DENSE_FAILURE_WARNED, "memory dense search failed", &error);
                Vec::new()
            }
        };
        if bm25_rows.is_empty() && dense_rows.is_empty() {
            return Ok(SearchOutcome {
                ranking: "none",
                hits: Vec::new(),
            });
        }
        let ranking = match (bm25_rows.is_empty(), dense_rows.is_empty()) {
            (false, false) => "hybrid",
            (false, true) => "bm25",
            (true, false) => "dense",
            (true, true) => "none",
        };
        Ok(SearchOutcome {
            ranking,
            hits: fuse(bm25_rows, dense_rows, limit),
        })
    }

    /// Best-effort single-transaction timestamp touch on recalled/searched
    /// memory rows so `last_used_at` tracks actual usage without serial
    /// per-row transactions, redundant concurrent writes, or failing a read.
    pub(crate) async fn touch_last_used(&self, doc_ids: &[String]) {
        if doc_ids.is_empty() {
            return;
        }
        let now = Utc::now();
        let used_at = now.to_rfc3339();
        if let Err(error) = self
            .access
            .transact_write("tool.memory.touch_last_used", |txn| {
                let used_at = &used_at;
                Box::pin(async move {
                    for doc_id in doc_ids {
                        let current = txn
                            .run(
                                &Query::select(
                                    Selection::new()
                                        .field(agent_memory::LAST_USED_AT)
                                        .field(agent_memory::FORGOTTEN_AT),
                                )
                                .doc_id(doc_id)
                                .render(),
                            )
                            .await?;
                        let Some(row) = current.pointer("/data/AgentMemory/0") else {
                            continue;
                        };
                        if row
                            .get("forgotten_at")
                            .is_some_and(|value| !value.is_null())
                        {
                            continue;
                        }
                        let existing = row
                            .get("last_used_at")
                            .and_then(Value::as_str)
                            .filter(|value| !value.is_empty());
                        if !needs_last_used_touch(existing, now) {
                            continue;
                        }
                        let mutation = Update::doc(
                            doc_id,
                            Input::new().set(agent_memory::LAST_USED_AT, used_at),
                        )
                        .returning(Selection::owned("_docID"))
                        .render();
                        txn.run(&mutation).await?;
                    }
                    Ok::<(), anyhow::Error>(())
                })
            })
            .await
        {
            tracing::debug!(
                count = doc_ids.len(),
                %error,
                "failed to batch-update AgentMemory.last_used_at"
            );
        }
    }

    pub(crate) async fn list(&self, requested_limit: usize) -> anyhow::Result<ListOutcome> {
        let limit_capped = requested_limit > MAX_MEMORY_TOP_K;
        let limit = requested_limit.clamp(1, MAX_MEMORY_TOP_K);
        let fetch_limit = limit + 1;
        let value = self
            .read_document(&format!(
                "{{AgentMemory(filter: {{_and: [{{agent_did: {{_eq: \"{agent}\"}}}}, {{_agentID: {{_eq: \"{doc}\"}}}}, {{forgotten_at: {{_eq: null}}}}]}}, order: [{{created_at: DESC}}], limit: {fetch_limit}) {{ _docID memory_key text kind source carried_from created_at last_used_at }}}}",
                agent = gents_store::graphql::escape_graphql_string(self.agent_did),
                doc = gents_store::graphql::escape_graphql_string(&self.agent_doc_id),
            ))
            .await?;
        let mut hits: Vec<SearchHit> = parse_rows(&value)
            .into_iter()
            .map(|row| SearchHit {
                doc_id: row.doc_id,
                memory_key: row.memory_key,
                text: row.text,
                kind: row.kind,
                source: row.source,
                carried_from: row.carried_from,
                created_at: row.created_at,
                last_used_at: row.last_used_at,
                score: 0.0,
                bm25_rank: None,
                dense_rank: None,
            })
            .collect();
        let truncated = hits.len() > limit;
        hits.truncate(limit);
        Ok(ListOutcome {
            hits,
            truncated,
            limit_capped,
        })
    }

    pub(crate) async fn forget(&self, memory_key: &str) -> anyhow::Result<usize> {
        let forgotten_at = Utc::now().to_rfc3339();
        let value = self
            .write(
                &Update::matching(
                    scoped(
                        agent_memory::AGENT_DID,
                        agent_memory::AGENT_ID,
                        self.agent_did,
                        &self.agent_doc_id,
                    )
                    .and(keyed(agent_memory::MEMORY_KEY, memory_key))
                    .and(Filter::is_null(agent_memory::FORGOTTEN_AT)),
                    Input::new().set(agent_memory::FORGOTTEN_AT, &forgotten_at),
                )
                .returning(Selection::owned("_docID"))
                .render(),
            )
            .await?;
        Ok(value
            .pointer("/data/update_AgentMemory")
            .and_then(Value::as_array)
            .map(Vec::len)
            .unwrap_or(0))
    }

    async fn ingest_cut(&self) -> anyhow::Result<ChunkCut> {
        let node_did = self.node_did.to_owned();
        self.access
            .transact_readonly("tool.memory.ingest_cut", |txn| {
                let node_did = &node_did;
                Box::pin(async move { load_memory_cuts_in_txn(txn, node_did).await })
            })
            .await
            .map(|cuts| cuts.ingest)
    }

    /// Stores a session's messages as facts. They are the Agent's own memories,
    /// which it may since have forgotten or shared, so a changed cut applies to
    /// later calls and never rewrites them.
    pub(crate) async fn ingest(
        &self,
        session_id: &str,
        session_doc_id: &str,
        limit: usize,
        offset: usize,
    ) -> anyhow::Result<(usize, Option<usize>)> {
        let limit = limit.clamp(1, MAX_INGEST_LIMIT);
        let filed_under = gents_protocol::session::filed_under_filter(self.node_did, session_id);
        let value = self
            .read_document(&format!(
                "{{AgentMessage(filter: {{session_id: {{_eq: \"{}\"}}, node_did: {{_eq: \"{}\"}}, {filed_under}}}, order: [{{sequence: ASC}}], limit: {limit}, offset: {offset}) {{ message_key sequence blocks }}}}",
                gents_store::graphql::escape_graphql_string(session_id),
                gents_store::graphql::escape_graphql_string(self.node_did),
                limit = limit + 1,
                offset = offset,
            ))
            .await?;
        let mut rows = value
            .pointer("/data/AgentMessage")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let truncated = rows.len() > limit;
        rows.truncate(limit);
        let cut = self.ingest_cut().await?;
        let mut stored = 0;
        for row in &rows {
            let mut text = String::new();
            if let Some(blocks) = row.get("blocks") {
                collect_text(blocks, &mut text);
            }
            let text = text.trim();
            if text.is_empty() {
                continue;
            }
            for chunk in chunks(text, cut) {
                let (_, created) = self
                    .remember(
                        &chunk,
                        "message",
                        "session",
                        session_id,
                        session_doc_id,
                        None,
                        None,
                        None,
                    )
                    .await?;
                if created {
                    stored += 1;
                }
            }
        }
        let next = truncated.then_some(offset + rows.len());
        Ok((stored, next))
    }
}

fn parse_rows(value: &Value) -> Vec<RawHit> {
    value
        .pointer("/data/AgentMemory")
        .and_then(Value::as_array)
        .map(|rows| rows.iter().filter_map(parse_row).collect())
        .unwrap_or_default()
}

fn parse_scored_rows(value: &Value, min_score: Option<f64>, inclusive: bool) -> Vec<RawHit> {
    value
        .pointer("/data/AgentMemory")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter(|row| {
                    let Some(score) = row
                        .get("_score")
                        .and_then(Value::as_f64)
                        .filter(|score| score.is_finite())
                    else {
                        return false;
                    };
                    let Some(threshold) = min_score else {
                        return true;
                    };
                    if inclusive {
                        score >= threshold
                    } else {
                        score > threshold
                    }
                })
                .filter_map(parse_row)
                .collect()
        })
        .unwrap_or_default()
}

fn needs_last_used_touch(last_used_at: Option<&str>, now: chrono::DateTime<Utc>) -> bool {
    let Some(stamp) = last_used_at else {
        return true;
    };
    let Ok(parsed) = chrono::DateTime::parse_from_rfc3339(stamp) else {
        return true;
    };
    now.signed_duration_since(parsed.with_timezone(&Utc))
        .num_seconds()
        >= LAST_USED_TOUCH_COOLDOWN_SECS
}

fn hits_needing_touch(hits: &[SearchHit]) -> Vec<String> {
    let now = Utc::now();
    hits.iter()
        .filter(|hit| needs_last_used_touch(hit.last_used_at.as_deref(), now))
        .map(|hit| hit.doc_id.clone())
        .collect()
}

fn parse_row(row: &Value) -> Option<RawHit> {
    Some(RawHit {
        doc_id: row.get("_docID")?.as_str()?.to_owned(),
        memory_key: row
            .get("memory_key")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        text: row
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        kind: row
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        source: row
            .get("source")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        carried_from: row
            .get("carried_from")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_owned),
        created_at: row
            .get("created_at")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        last_used_at: row
            .get("last_used_at")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_owned),
    })
}

fn fuse(bm25: Vec<RawHit>, dense: Vec<RawHit>, limit: usize) -> Vec<SearchHit> {
    crate::hybrid_rank::fuse(bm25, dense, |row| row.doc_id.clone())
        .into_iter()
        .take(limit)
        .map(|hit| SearchHit {
            doc_id: hit.row.doc_id,
            memory_key: hit.row.memory_key,
            text: hit.row.text,
            kind: hit.row.kind,
            source: hit.row.source,
            carried_from: hit.row.carried_from,
            created_at: hit.row.created_at,
            last_used_at: hit.row.last_used_at,
            score: hit.score,
            bm25_rank: hit.bm25_rank,
            dense_rank: hit.dense_rank,
        })
        .collect()
}

// vertexia: session ingest extracts text from AgentMessage.blocks directly;
// switch to the canonical transcript renderer when it exposes a bounded
// plain-text projection.
fn collect_text(value: &Value, out: &mut String) {
    let mut used_chars = out.chars().count();
    collect_text_bounded(value, out, &mut used_chars);
}

fn push_bounded_text(text: &str, out: &mut String, used_chars: &mut usize) {
    if *used_chars >= MAX_EXTRACTED_CHARS {
        return;
    }
    if !out.is_empty() {
        out.push('\n');
        *used_chars += 1;
        if *used_chars >= MAX_EXTRACTED_CHARS {
            return;
        }
    }
    let remaining = MAX_EXTRACTED_CHARS - *used_chars;
    for ch in text.chars().take(remaining) {
        out.push(ch);
        *used_chars += 1;
    }
}

fn collect_text_bounded(value: &Value, out: &mut String, used_chars: &mut usize) {
    if *used_chars >= MAX_EXTRACTED_CHARS {
        return;
    }
    match value {
        Value::String(text) => push_bounded_text(text, out, used_chars),
        Value::Array(items) => {
            for item in items {
                collect_text_bounded(item, out, used_chars);
            }
        }
        Value::Object(map) => {
            if let Some(Value::String(text)) = map.get("text") {
                push_bounded_text(text, out, used_chars);
            } else {
                for value in map.values() {
                    collect_text_bounded(value, out, used_chars);
                }
            }
        }
        _ => {}
    }
}

/// Packs whole words into chunks of at most `cut` characters, each opening
/// with the words of the last that fit in its overlap. A word longer than a
/// chunk is cut inside.
fn chunks(text: &str, cut: ChunkCut) -> Vec<String> {
    let mut chunks = Vec::new();
    let mut words = std::collections::VecDeque::new();
    let mut used = 0;
    let mut carried = 0;
    for word in text.split_whitespace() {
        for piece in split_chars(word, cut.chars(), cut.overlap()) {
            let piece_chars = piece.chars().count();
            if used + piece_chars + usize::from(!words.is_empty()) > cut.chars() {
                if words.len() > carried {
                    chunks.push(words.make_contiguous().join(" "));
                }
                let room = cut.overlap().min(cut.chars() - piece_chars);
                while !words.is_empty() && used + 1 > room {
                    let first: String = words.pop_front().expect("nonempty overlap");
                    used -= first.chars().count() + usize::from(!words.is_empty());
                }
                carried = words.len();
            }
            used += piece_chars + usize::from(!words.is_empty());
            words.push_back(piece);
        }
    }
    if words.len() > carried {
        chunks.push(words.make_contiguous().join(" "));
    }
    chunks
}

fn format_section_with_ids(
    outcome: &SearchOutcome,
    max_chars: usize,
) -> Option<(String, Vec<String>)> {
    let mut section = String::from("<memory>\nStored memory relevant to this turn:\n");
    let mut used = section.chars().count() + "</memory>".len();
    let mut added_ids = Vec::new();
    let mut stale_ids = Vec::new();
    let now = Utc::now();
    for hit in &outcome.hits {
        let origin = if hit.carried_from.is_some() {
            " (carried from another agent)"
        } else {
            ""
        };
        let line = format!("- [{}] {}{origin}\n", hit.kind, hit.text.replace('\n', " "));
        let line_chars = line.chars().count();
        if used + line_chars > max_chars {
            continue;
        }
        used += line_chars;
        section.push_str(&line);
        added_ids.push(hit.doc_id.clone());
        if needs_last_used_touch(hit.last_used_at.as_deref(), now) {
            stale_ids.push(hit.doc_id.clone());
        }
    }
    if added_ids.is_empty() {
        return None;
    }
    section.push_str("</memory>");
    Some((section, stale_ids))
}

#[cfg(test)]
fn format_section(outcome: &SearchOutcome, max_chars: usize) -> Option<String> {
    format_section_with_ids(outcome, max_chars).map(|(section, _)| section)
}

const EXPERIENCE_HEADER: &str = "Problems by root cause (highest first):";

fn omitted_line(omitted: u64, retrieval_capped: bool) -> String {
    match (omitted, retrieval_capped) {
        (0, false) => String::new(),
        (0, true) => format!(
            "Retrieval is capped at {} problems; call memory problems to list them.",
            super::MAX_RECALL_PROBLEMS
        ),
        (count, false) => {
            format!("{count} more not shown; call memory problems to list them.")
        }
        (count, true) => format!(
            "{count} more not shown, and retrieval is capped at {} problems; call memory problems to list them.",
            super::MAX_RECALL_PROBLEMS
        ),
    }
}

const PARTIAL_HISTORY_LINE: &str =
    "Counts above cover the newest attempts only; call memory problem with a problem_key for the full history.";

const PARTIAL_ALIASES_LINE: &str =
    "Alias resolution stopped at its link bound; some merged problems may be listed separately.";

fn partial_scan_line() -> String {
    format!(
        "Open-problem recall scans only the newest {} problems; call memory problems to list older ones.",
        super::experience_store::NEWEST_UNRESOLVED_SCAN
    )
}

fn experience_section(page: &RecallPage, budget: usize) -> Option<String> {
    if page.experience.problems.is_empty() {
        return None;
    }
    let omitted_reserve =
        omitted_line(page.experience.problems.len() as u64, page.retrieval_capped);
    let frame = "<experience>\n".chars().count()
        + EXPERIENCE_HEADER.chars().count()
        + 1
        + EXPERIENCE_RULES.chars().count()
        + 1
        + omitted_reserve.chars().count()
        + 1
        + if page.history_truncated {
            PARTIAL_HISTORY_LINE.chars().count() + 1
        } else {
            0
        }
        + if page.aliases_capped {
            PARTIAL_ALIASES_LINE.chars().count() + 1
        } else {
            0
        }
        + if page.unresolved_scan_capped {
            partial_scan_line().chars().count() + 1
        } else {
            0
        }
        + "</experience>".chars().count();
    let index = recall(&page.experience, &page.ranks, budget.saturating_sub(frame));
    let mut section = String::from("<experience>\n");
    section.push_str(EXPERIENCE_HEADER);
    for line in &index.lines {
        section.push('\n');
        section.push_str(line);
    }
    let omitted = omitted_line(index.omitted, page.retrieval_capped);
    if !omitted.is_empty() {
        section.push('\n');
        section.push_str(&omitted);
    }
    if page.history_truncated {
        section.push('\n');
        section.push_str(PARTIAL_HISTORY_LINE);
    }
    if page.aliases_capped {
        section.push('\n');
        section.push_str(PARTIAL_ALIASES_LINE);
    }
    if page.unresolved_scan_capped {
        section.push('\n');
        section.push_str(&partial_scan_line());
    }
    section.push('\n');
    section.push_str(EXPERIENCE_RULES);
    section.push_str("\n</experience>");
    Some(section)
}

async fn probe_memory_store(
    access: &gents_store::config_client::ConfigAccess,
    node_did: &str,
    agent_did: &str,
) -> anyhow::Result<Option<String>> {
    let node_did = node_did.to_owned();
    let agent_did = agent_did.to_owned();
    access
        .transact_readonly("tool.memory.probe", move |txn| {
            let node_did = node_did.clone();
            let agent_did = agent_did.clone();
            Box::pin(async move {
                let agent_doc_id = agent_doc_id_in_txn(txn, &node_did, &agent_did).await?;
                let facts = txn
                    .run(
                        &Query::select(Selection::owned("_docID"))
                            .filter(
                                scoped(
                                    agent_memory::AGENT_DID,
                                    agent_memory::AGENT_ID,
                                    &agent_did,
                                    &agent_doc_id,
                                )
                                .and(Filter::is_null(agent_memory::FORGOTTEN_AT)),
                            )
                            .limit(1)
                            .render(),
                    )
                    .await?;
                if facts
                    .pointer("/data/AgentMemory")
                    .and_then(Value::as_array)
                    .is_some_and(|rows| !rows.is_empty())
                {
                    return Ok(Some(agent_doc_id));
                }
                let problems = txn
                    .run(
                        &Query::select(Selection::owned("_docID"))
                            .filter(scoped(
                                agent_memory_problem::AGENT_DID,
                                agent_memory_problem::AGENT_ID,
                                &agent_did,
                                &agent_doc_id,
                            ))
                            .limit(1)
                            .render(),
                    )
                    .await?;
                if problems
                    .pointer("/data/AgentMemoryProblem")
                    .and_then(Value::as_array)
                    .is_some_and(|rows| !rows.is_empty())
                {
                    return Ok(Some(agent_doc_id));
                }
                Ok(None)
            })
        })
        .await
}

/// Retrieve a memory section for the current prompt bounded by `limits`, or
/// `None` when there is no memory or retrieval failed. A failure never fails
/// the request, and only an experience budget below that block's own frame is
/// exceeded.
#[allow(clippy::too_many_arguments)]
pub async fn inject(
    node: &std::sync::Arc<defra_node::Node>,
    node_did: &str,
    agent_did: &str,
    access: &gents_store::config_client::ConfigAccess,
    prompt: &str,
    setting: &RecallSetting<'_>,
    limits: &MemoryRecallLimits,
) -> Option<String> {
    if prompt.trim().is_empty() {
        return None;
    }
    let actor = match identity::Did::new(agent_did) {
        Ok(actor) => actor,
        Err(error) => {
            tracing::warn!(%error, "memory agent identity invalid; continuing without memory");
            return None;
        }
    };
    let agent_doc_id = match probe_memory_store(access, node_did, agent_did).await {
        Ok(Some(agent_doc_id)) => agent_doc_id,
        Ok(None) => return None,
        Err(error) => {
            tracing::warn!(%error, "memory availability probe failed; continuing without memory");
            return None;
        }
    };
    let embedder = match embedder().await {
        Ok(embedder) => embedder,
        Err(error) => {
            tracing::warn!(%error, "memory embedder unavailable; continuing without memory");
            return None;
        }
    };
    let store = MemoryStore {
        node,
        node_did,
        actor,
        agent_did,
        agent_doc_id,
        access,
        embedder: &embedder,
    };
    let facts = match store
        .search_with_threshold(prompt, limits.top_k, Some(MIN_RECALL_DENSE_SIMILARITY))
        .await
    {
        Ok(outcome) if !outcome.hits.is_empty() => {
            if let Some((section, used_ids)) =
                format_section_with_ids(&outcome, limits.max_fact_chars)
            {
                store.touch_last_used(&used_ids).await;
                Some(section)
            } else {
                None
            }
        }
        Ok(_) => None,
        Err(error) => {
            tracing::warn!(%error, "memory fact retrieval failed; continuing without facts");
            None
        }
    };
    let current = Current {
        agent_did: agent_did.to_owned(),
        executed_model_name: Some(setting.model_name.to_owned()).filter(|name| !name.is_empty()),
    };
    let experience = match store.recall_page(prompt, &current).await {
        Ok(page) => experience_section(&page, limits.max_experience_chars),
        Err(error) => {
            tracing::warn!(
                %error,
                "memory experience retrieval failed; continuing without experience"
            );
            None
        }
    };
    match (facts, experience) {
        (None, None) => None,
        (facts, experience) => Some(
            [facts, experience]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join("\n"),
        ),
    }
}

pub fn merge_context(existing: Option<Message>, section: String) -> Message {
    match existing {
        Some(Message::User { content }) => {
            if let [gents_protocol::message::UserContent::Text(existing_text)] = content.as_slice()
            {
                let trimmed = existing_text.text.trim();
                if let Some(inner) = trimmed
                    .strip_prefix("<context>")
                    .and_then(|rest| rest.strip_suffix("</context>"))
                {
                    let inner = inner.trim();
                    let body = if inner.is_empty() {
                        section
                    } else {
                        format!("{inner}\n\n{section}")
                    };
                    return Message::user(format!("<context>\n{body}\n</context>"));
                }
            }
            let mut content = content;
            content.push(gents_protocol::message::UserContent::text(section));
            Message::User { content }
        }
        Some(Message::System { content }) => Message::System {
            content: format!("{content}\n{section}"),
        },
        Some(_) | None => Message::user(format!("<context>\n{section}\n</context>")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::experience::{Experience, FoldedProblem};

    fn raw(doc_id: &str) -> RawHit {
        RawHit {
            doc_id: doc_id.to_owned(),
            memory_key: format!("key:{doc_id}"),
            text: format!("text {doc_id}"),
            kind: "fact".to_owned(),
            source: "test".to_owned(),
            carried_from: None,
            created_at: "2026-01-01T00:00:00Z".to_owned(),
            last_used_at: None,
        }
    }

    #[test]
    fn a_capped_problem_scan_is_named_within_the_experience_budget() {
        let page = RecallPage {
            ranks: vec!["p".to_owned()],
            experience: Experience {
                problems: vec![FoldedProblem {
                    problem_key: "p".to_owned(),
                    name: Some("a race".to_owned()),
                    carried_from: None,
                    merged: Vec::new(),
                    attempts: Vec::new(),
                    latest: None,
                    last_active: 0,
                }],
                unattached: Vec::new(),
            },
            history_truncated: false,
            aliases_capped: false,
            retrieval_capped: false,
            unresolved_scan_capped: true,
        };
        let section = experience_section(&page, 1_600).expect("a section");
        assert!(section.contains("newest 50 problems"), "{section}");
        assert!(section.chars().count() <= 1_600, "{section}");
    }

    #[test]
    fn rrf_ranks_a_hit_in_both_lists_first() {
        let hits = fuse(vec![raw("a"), raw("b")], vec![raw("b"), raw("c")], 3);
        assert_eq!(hits.len(), 3);
        assert_eq!(hits[0].doc_id, "b");
        assert_eq!(hits[0].bm25_rank, Some(2));
        assert_eq!(hits[0].dense_rank, Some(1));
        assert!(hits[0].score > hits[1].score);
    }

    #[test]
    fn parse_scored_rows_filters_zero_bm25_and_low_dense_scores() {
        let payload = serde_json::json!({
            "data": {
                "AgentMemory": [
                    { "_docID": "d1", "memory_key": "k1", "text": "exact", "kind": "fact", "source": "agent", "created_at": "2026-01-01T00:00:00Z", "_score": 0.72 },
                    { "_docID": "d2", "memory_key": "k2", "text": "weak", "kind": "fact", "source": "agent", "created_at": "2026-01-01T00:00:00Z", "_score": 0.20 },
                    { "_docID": "d3", "memory_key": "k3", "text": "zero", "kind": "fact", "source": "agent", "created_at": "2026-01-01T00:00:00Z", "_score": 0.0 }
                ]
            }
        });
        let bm25 = parse_scored_rows(&payload, Some(0.0), false);
        let bm25_ids: Vec<&str> = bm25.iter().map(|row| row.doc_id.as_str()).collect();
        assert_eq!(bm25_ids, vec!["d1", "d2"]);

        let dense = parse_scored_rows(&payload, Some(MIN_RECALL_DENSE_SIMILARITY), true);
        let dense_ids: Vec<&str> = dense.iter().map(|row| row.doc_id.as_str()).collect();
        assert_eq!(dense_ids, vec!["d1"]);
    }

    #[test]
    fn chunks_pack_whole_words_and_share_the_configured_overlap() {
        let words: Vec<String> = (0..200).map(|n| format!("word{n:03}")).collect();
        let text = words.join(" ");
        let cut = |chars, overlap| {
            gents_documents::memory_chunking::MemoryCuts::resolve(Some(
                &gents_documents::memory_chunking::MemoryChunking {
                    ingest_chars: Some(chars),
                    ingest_overlap_chars: Some(overlap),
                    ..Default::default()
                },
            ))
            .unwrap()
            .ingest
        };

        assert_eq!(chunks(&text, cut(200, 0)).join(" "), text);
        let shared = chunks(&text, cut(200, 40));
        assert!(shared.iter().all(|chunk| chunk.chars().count() <= 200));
        for pair in shared.windows(2) {
            let opening: Vec<&str> = pair[1].split(' ').take(5).collect();
            assert!(pair[0].ends_with(&opening.join(" ")), "{pair:?}");
        }
        let unbroken = "x".repeat(450);
        assert_eq!(chunks(&unbroken, cut(200, 0)).concat(), unbroken);
    }

    #[test]
    fn collect_text_reads_nested_text_fields() {
        let value = serde_json::json!([
            {"type": "text", "text": "a rule"},
            {"type": "tool_result", "content": {"text": "b output"}},
            {"type": "text", "text": "c note"}
        ]);
        let mut out = String::new();
        collect_text(&value, &mut out);
        assert!(out.contains("a rule"));
        assert!(out.contains("b output"));
        assert!(out.contains("c note"));
    }

    #[test]
    fn content_hash_depends_on_agent_and_text() {
        assert_eq!(
            content_hash("agent-a", "same"),
            content_hash("agent-a", "same")
        );
        assert_ne!(
            content_hash("agent-a", "same"),
            content_hash("agent-b", "same")
        );
        assert_ne!(
            content_hash("agent-a", "same"),
            content_hash("agent-a", "other")
        );
    }

    #[test]
    fn merge_context_preserves_request_context_envelope() {
        let merged = merge_context(
            Some(Message::user("<context>\nbase\n</context>")),
            "<memory>m</memory>".to_owned(),
        );
        assert!(gents_loop::loop_stream::is_request_context_message(&merged));
        let Message::User { content } = merged else {
            panic!("expected a user message");
        };
        assert_eq!(content.len(), 1);

        let standalone = merge_context(None, "<memory>m</memory>".to_owned());
        assert!(gents_loop::loop_stream::is_request_context_message(
            &standalone
        ));
    }

    #[test]
    fn format_section_omits_ranking_metadata_and_bounds_the_text() {
        let max_chars = MemoryRecallLimits::default().max_fact_chars;
        let outcome = SearchOutcome {
            ranking: "hybrid",
            hits: vec![
                SearchHit {
                    doc_id: "doc-oversized".to_owned(),
                    memory_key: "key-oversized".to_owned(),
                    text: "x".repeat(max_chars),
                    kind: "rule".to_owned(),
                    source: "test".to_owned(),
                    carried_from: None,
                    created_at: "2026-01-01T00:00:00Z".to_owned(),
                    last_used_at: None,
                    score: 1.0,
                    bm25_rank: Some(1),
                    dense_rank: Some(1),
                },
                SearchHit {
                    doc_id: "doc-fit".to_owned(),
                    memory_key: "key-fit".to_owned(),
                    text: "short fact".to_owned(),
                    kind: "rule".to_owned(),
                    source: "test".to_owned(),
                    carried_from: Some("did:agent:other".to_owned()),
                    created_at: "2026-01-01T00:00:00Z".to_owned(),
                    last_used_at: None,
                    score: 0.9,
                    bm25_rank: Some(2),
                    dense_rank: Some(2),
                },
            ],
        };
        let section = format_section(&outcome, max_chars).expect("second hit fits");
        assert!(!section.contains("hybrid ranking"), "{section}");
        assert!(!section.contains("did:agent:other"), "{section}");
        assert!(section.contains("short fact (carried from another agent)"));
        assert!(section.chars().count() <= max_chars);
        assert!(
            format_section(&outcome, 16).is_none(),
            "budget smaller than any hit must return None rather than an empty <memory> frame"
        );
    }

    #[test]
    fn parse_scored_rows_drops_null_scores_and_cooldown_skips_recent_touches() {
        let payload = serde_json::json!({
            "data": {
                "AgentMemory": [
                    { "_docID": "doc-null", "memory_key": "k1", "text": "missing embedding", "kind": "fact", "source": "s", "created_at": "2026-01-01T00:00:00Z", "_score": null },
                    { "_docID": "doc-low", "memory_key": "k2", "text": "low sim", "kind": "fact", "source": "s", "created_at": "2026-01-01T00:00:00Z", "_score": 0.2 },
                    { "_docID": "doc-high", "memory_key": "k3", "text": "high sim", "kind": "fact", "source": "s", "created_at": "2026-01-01T00:00:00Z", "_score": 0.8 }
                ]
            }
        });
        let unfiltered = parse_scored_rows(&payload, None, true);
        let ids: Vec<&str> = unfiltered.iter().map(|row| row.doc_id.as_str()).collect();
        assert_eq!(ids, vec!["doc-low", "doc-high"]);

        let thresholded = parse_scored_rows(&payload, Some(0.45), true);
        let ids: Vec<&str> = thresholded.iter().map(|row| row.doc_id.as_str()).collect();
        assert_eq!(ids, vec!["doc-high"]);

        let now = Utc::now();
        let recent = (now - chrono::Duration::minutes(10)).to_rfc3339();
        let stale = (now - chrono::Duration::hours(2)).to_rfc3339();
        assert!(needs_last_used_touch(None, now));
        assert!(!needs_last_used_touch(Some(&recent), now));
        assert!(needs_last_used_touch(Some(&stale), now));
    }

    #[nuclei::test]
    async fn empty_memory_store_short_circuits_without_initializing_embedder() {
        // Other tests can warm the process-wide OnceCell before or during the empty probe.
        const CHILD: &str = "GENTS_EMPTY_MEMORY_COLD_PROCESS";
        if std::env::var_os(CHILD).is_none() {
            let mut command = nuclei::process::Command::new(std::env::current_exe().unwrap());
            command
                .args([
                    "--exact",
                    "memory::facts::tests::empty_memory_store_short_circuits_without_initializing_embedder",
                ])
                .env(CHILD, "1")
                .kill_on_drop(true);
            let output =
                nuclei::time::timeout(gents_store::test_support::STALL_CEILING, command.output())
                    .await
                    .expect("cold memory probe stalled")
                    .expect("start isolated memory probe");
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("test result: ok. 1 passed;"),
                "isolated memory probe failed: {}\n{stdout}\n{}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        assert!(
            !crate::memory::embedder_initialized(),
            "expected a cold process"
        );
        let db = gents_session::test_support::AgentHome::start("memory-empty-short-circuit").await;
        assert_eq!(
            probe_memory_store(&db.agent_access, db.node_did(), db.agent_did())
                .await
                .expect("probe succeeds on empty store"),
            None,
            "empty store probe must return None"
        );
        let setting = RecallSetting {
            model_name: "test-model",
        };
        let section = inject(
            &db.node,
            db.node_did(),
            db.agent_did(),
            &db.agent_access,
            "what did we learn about startup migrations?",
            &setting,
            &MemoryRecallLimits::default(),
        )
        .await;
        assert!(section.is_none(), "empty store must inject nothing");
        assert!(
            !crate::memory::embedder_initialized(),
            "empty store must short-circuit before embedder init"
        );
    }
}
