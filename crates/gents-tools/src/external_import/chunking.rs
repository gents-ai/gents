use anyhow::{Context as _, Result};
use gents_memory_embed::{DIMENSIONS, MODEL_ID};
use gents_protocol::document_query::{fields::session_search_chunk, Filter, Query, Selection};
use gents_protocol::output::MessageRole;
use gents_store::config_client::ConfigApplyTxn;
use gents_store::graphql::escape_graphql_string;
use rapidhash::RapidHashMap;
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use super::types::{DiscoveredSession, DiscoveredTurn};

pub(crate) const CHUNK_CHARS: usize = 4_000;
const CHUNK_OVERLAP_CHARS: usize = 300;
const RRF_K: f64 = 60.0;
const CHUNK_SELECT: &str =
    "_docID chunk_key session_id chunk_index turn_start turn_end text created_at";

#[derive(Debug, Clone)]
pub(crate) struct PreparedChunk {
    pub chunk_index: i64,
    pub turn_start: i64,
    pub turn_end: i64,
    pub text: String,
    pub content_hash: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SessionChunkHit {
    pub doc_id: String,
    pub chunk_key: String,
    pub session_id: String,
    pub chunk_index: i64,
    pub turn_start: i64,
    pub turn_end: i64,
    pub snippet: String,
    pub created_at: String,
    pub score: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bm25_rank: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dense_rank: Option<usize>,
}

pub struct HybridChunkSearch {
    pub ranking: &'static str,
    pub hits: Vec<SessionChunkHit>,
}

pub(crate) fn build_session_chunks(
    session: &DiscoveredSession,
    starting_chunk_index: i64,
    turns_slice: &[DiscoveredTurn],
    include_overview: bool,
) -> Vec<PreparedChunk> {
    let mut chunks = Vec::new();
    let mut next_index = starting_chunk_index;

    if include_overview {
        let overview = render_overview_chunk(session);
        if !overview.is_empty() {
            let last_seq = session
                .turns
                .last()
                .map(|turn| i64::from(turn.sequence))
                .unwrap_or(0);
            chunks.push(PreparedChunk {
                chunk_index: next_index,
                turn_start: 0,
                turn_end: last_seq,
                content_hash: chunk_hash(&session.session_id, &overview),
                text: overview,
            });
            next_index += 1;
        }
    }

    let mut buffer = String::new();
    let mut start_seq: Option<i64> = None;
    let mut end_seq: i64 = 0;

    for turn in turns_slice {
        let role_label = match turn.role {
            MessageRole::User => "User",
            MessageRole::Assistant => "Assistant",
            MessageRole::System => "System",
        };
        let entry = format!("{role_label}: {}", turn.text.trim());
        if entry.chars().count() > CHUNK_CHARS {
            flush_chunk(
                &session.session_id,
                &mut chunks,
                &mut next_index,
                &mut buffer,
                &mut start_seq,
                end_seq,
            );
            for piece in split_chars(&entry, CHUNK_CHARS, CHUNK_OVERLAP_CHARS) {
                chunks.push(PreparedChunk {
                    chunk_index: next_index,
                    turn_start: i64::from(turn.sequence),
                    turn_end: i64::from(turn.sequence),
                    content_hash: chunk_hash(&session.session_id, &piece),
                    text: piece,
                });
                next_index += 1;
            }
            continue;
        }
        let projected_chars = buffer.chars().count() + entry.chars().count() + 2;
        if !buffer.is_empty() && projected_chars > CHUNK_CHARS {
            flush_chunk(
                &session.session_id,
                &mut chunks,
                &mut next_index,
                &mut buffer,
                &mut start_seq,
                end_seq,
            );
        }
        if start_seq.is_none() {
            start_seq = Some(i64::from(turn.sequence));
        }
        end_seq = i64::from(turn.sequence);
        if !buffer.is_empty() {
            buffer.push_str("\n\n");
        }
        buffer.push_str(&entry);
    }

    flush_chunk(
        &session.session_id,
        &mut chunks,
        &mut next_index,
        &mut buffer,
        &mut start_seq,
        end_seq,
    );
    chunks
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
    let turn_start = start_seq.unwrap_or(end_seq);
    chunks.push(PreparedChunk {
        chunk_index: *next_index,
        turn_start,
        turn_end: end_seq,
        content_hash: chunk_hash(session_id, text),
        text: text.to_owned(),
    });
    *next_index += 1;
    buffer.clear();
    *start_seq = None;
}

fn render_overview_chunk(session: &DiscoveredSession) -> String {
    let mut lines = Vec::new();
    if let Some(title) = session.title.as_deref() {
        lines.push(format!("Title: {title}"));
    }
    lines.push(format!("Source: {}", session.source.as_str()));
    if let Some(repo) = session.repo_name.as_deref() {
        lines.push(format!("Project: {repo}"));
    }
    if let Some(path) = session.project_path.as_deref() {
        lines.push(format!("Path: {path}"));
    }
    if let Some(branch) = session.git_branch.as_deref() {
        lines.push(format!("Branch: {branch}"));
    }
    if !session.models.is_empty() {
        lines.push(format!("Models: {}", session.models.join(", ")));
    }
    let mut settings = Vec::new();
    if let Some(effort) = session.reasoning_effort.as_deref() {
        settings.push(format!("effort={effort}"));
    }
    if let Some(tier) = session.service_tier.as_deref() {
        settings.push(format!("tier={tier}"));
    }
    if let Some(sandbox) = session.sandbox_mode.as_deref() {
        settings.push(format!("sandbox={sandbox}"));
    }
    if let Some(approval) = session.approval_policy.as_deref() {
        settings.push(format!("approval={approval}"));
    }
    if !settings.is_empty() {
        lines.push(format!("Settings: {}", settings.join(", ")));
    }
    if !session.files_touched.is_empty() {
        let sample: Vec<&str> = session
            .files_touched
            .iter()
            .take(12)
            .map(String::as_str)
            .collect();
        lines.push(format!("Files: {}", sample.join(", ")));
    }
    if let Some(first_user) = session
        .turns
        .iter()
        .find(|turn| turn.role == MessageRole::User)
    {
        lines.push(format!(
            "Opening: {}",
            super::adapters::truncate_chars(&first_user.text, 500)
        ));
    }
    if let Some(last_assistant) = session
        .turns
        .iter()
        .rev()
        .find(|turn| turn.role == MessageRole::Assistant)
    {
        lines.push(format!(
            "Conclusion: {}",
            super::adapters::truncate_chars(&last_assistant.text, 500)
        ));
    }
    lines.join("\n")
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

pub(crate) struct ChunkIndexScope<'a> {
    pub node_did: &'a str,
    pub session_id: &'a str,
    pub session_doc_id: &'a str,
    pub agent_did: &'a str,
    pub requester_did: Option<&'a str>,
    pub creator_did: &'a str,
    pub created_at: &'a str,
}

pub(crate) async fn embed_chunks(chunks: &[PreparedChunk]) -> Result<Vec<Vec<f32>>> {
    if chunks.is_empty() {
        return Ok(Vec::new());
    }
    let embedder = crate::memory::embedder().await?;
    let mut all = Vec::with_capacity(chunks.len());
    for batch in chunks.chunks(128) {
        let texts: Vec<String> = batch.iter().map(|chunk| chunk.text.clone()).collect();
        let vectors = embedder
            .embed(texts)
            .await
            .map_err(|error| anyhow::anyhow!("session chunk embedding failed: {error}"))?;
        for vector in &vectors {
            anyhow::ensure!(
                vector.len() == DIMENSIONS,
                "session chunk embedding width {} != {DIMENSIONS}",
                vector.len()
            );
        }
        all.extend(vectors);
    }
    Ok(all)
}

pub(crate) async fn supersede_existing_chunks_in_txn(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    session_id: &str,
    superseded_at: &str,
) -> Result<()> {
    let rendered = Query::select(Selection::owned("_docID"))
        .filter(Filter::all([
            Filter::eq(session_search_chunk::NODE_DID, node_did),
            Filter::eq(session_search_chunk::SESSION_ID, session_id),
            Filter::is_null(session_search_chunk::SUPERSEDED_AT),
        ]))
        .render();
    let response = txn
        .execute_with_variables(&rendered.document, &rendered.variables)
        .await?;
    let rows = response
        .pointer("/data/SessionSearchChunk")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for row in rows {
        if let Some(doc_id) = row.get("_docID").and_then(Value::as_str) {
            let mutation = format!(
                "mutation($input: SessionSearchChunkMutationInputArg!) {{ update_SessionSearchChunk(docID: \"{}\", input: $input) {{ _docID }} }}",
                escape_graphql_string(doc_id)
            );
            txn.execute_client_signed_update(
                &mutation,
                &serde_json::json!({ "input": { "superseded_at": superseded_at } }),
                gents_protocol::schemas::SESSION_SEARCH_CHUNK,
            )
            .await?;
        }
    }
    Ok(())
}

pub(crate) async fn max_existing_chunk_index_in_txn(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    session_id: &str,
) -> Result<Option<i64>> {
    let rendered = Query::select(Selection::owned("chunk_index"))
        .filter(Filter::all([
            Filter::eq(session_search_chunk::NODE_DID, node_did),
            Filter::eq(session_search_chunk::SESSION_ID, session_id),
        ]))
        .render();
    let response = txn
        .execute_with_variables(&rendered.document, &rendered.variables)
        .await?;
    let max = response
        .pointer("/data/SessionSearchChunk")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|row| row.get("chunk_index").and_then(Value::as_i64))
        .max();
    Ok(max)
}

pub(crate) async fn write_session_chunks_in_txn(
    txn: &ConfigApplyTxn<'_>,
    scope: &ChunkIndexScope<'_>,
    chunks: &[PreparedChunk],
    embeddings: &[Vec<f32>],
) -> Result<usize> {
    if chunks.is_empty() {
        return Ok(0);
    }
    const CREATE_CHUNK_MUTATION: &str =
        "mutation($input: SessionSearchChunkMutationInputArg!) { create_SessionSearchChunk(input: $input) { _docID } }";
    const CREATE_CHUNK_BATCH_MUTATION: &str =
        "mutation($input: [SessionSearchChunkMutationInputArg!]!) { create_SessionSearchChunk(input: $input) { _docID } }";

    let mut inputs = Vec::with_capacity(chunks.len());
    for (chunk, vector) in chunks.iter().zip(embeddings) {
        let chunk_key = format!("{}:chunk:{}", scope.session_id, chunk.chunk_index);
        let mut input = serde_json::json!({
            "chunk_key": chunk_key,
            "session_id": scope.session_id,
            "session_doc_id": scope.session_doc_id,
            "node_did": scope.node_did,
            "agent_did": scope.agent_did,
            "creator_did": scope.creator_did,
            "parent_linked": true,
            "chunk_index": chunk.chunk_index,
            "turn_start": chunk.turn_start,
            "turn_end": chunk.turn_end,
            "text": chunk.text,
            "embedding": vector,
            "embed_model_id": MODEL_ID,
            "content_hash": chunk.content_hash,
            "created_at": scope.created_at,
        });
        if let Some(requester) = scope.requester_did {
            input["requester_did"] = serde_json::json!(requester);
        }
        inputs.push(input);
    }

    let doc_ids: Vec<String> = if txn.supports_batch_create() {
        let response = txn
            .execute_with_variables(
                CREATE_CHUNK_BATCH_MUTATION,
                &serde_json::json!({ "input": inputs }),
            )
            .await
            .context("batch creating SessionSearchChunk rows")?;
        response
            .pointer("/data/create_SessionSearchChunk")
            .and_then(Value::as_array)
            .context("batch create_SessionSearchChunk missing array result")?
            .iter()
            .map(|row| {
                row.get("_docID")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .context("batch create_SessionSearchChunk row missing _docID")
            })
            .collect::<Result<Vec<_>>>()?
    } else {
        let mut ids = Vec::with_capacity(inputs.len());
        for input in inputs {
            let response = txn
                .execute_client_signed_create(
                    CREATE_CHUNK_MUTATION,
                    &serde_json::json!({ "input": input }),
                    gents_protocol::schemas::SESSION_SEARCH_CHUNK,
                )
                .await
                .context("creating SessionSearchChunk")?;
            ids.push(gents_store::graphql::created_doc_id(
                &response,
                "SessionSearchChunk",
            )?);
        }
        ids
    };

    // `children` inherits `read` via `parent->read` from `AgentSession` and `update`/`delete` via `parent->delete`.
    for doc_id in &doc_ids {
        txn.add_resource_relationship(
            "SessionSearchChunk",
            doc_id,
            "parent",
            "sessions",
            scope.session_doc_id,
        )
        .await?;
    }
    Ok(doc_ids.len())
}

/// Hybrid BM25 + DiskANN RRF (`k = 60`) search over `SessionSearchChunk`,
/// mirroring `AgentMemory` (`crates/gents-tools/src/memory/facts.rs`).
/// Short-circuits without loading embedder weights when no chunks exist.
pub async fn search_session_chunks_in_txn(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    query: &str,
    limit: usize,
) -> Result<HybridChunkSearch> {
    let query = query.trim();
    if query.is_empty() {
        return Ok(HybridChunkSearch {
            ranking: "none",
            hits: Vec::new(),
        });
    }
    let probe = Query::select(Selection::owned("_docID"))
        .filter(Filter::all([
            Filter::eq(session_search_chunk::NODE_DID, node_did),
            Filter::is_null(session_search_chunk::SUPERSEDED_AT),
        ]))
        .limit(1)
        .render();
    let probe_res = txn
        .execute_with_variables(&probe.document, &probe.variables)
        .await?;
    let has_any = probe_res
        .pointer("/data/SessionSearchChunk/0/_docID")
        .and_then(Value::as_str)
        .is_some();
    if !has_any {
        return Ok(HybridChunkSearch {
            ranking: "none",
            hits: Vec::new(),
        });
    }

    let limit = limit.clamp(1, 100);
    let candidate_limit = (limit * 3).clamp(10, 150);
    let filter = format!(
        "{{_and: [{{node_did: {{_eq: \"{}\"}}}}, {{superseded_at: {{_eq: null}}}}]}}",
        escape_graphql_string(node_did),
    );
    let bm25_query = format!(
        "{{SessionSearchChunk(filter: {filter}, limit: {candidate_limit}, order: [{{_alias: {{_score: DESC}}}}]) {{ {CHUNK_SELECT} _score: BM25(query: \"{}\", fields: [\"text\"]) }}}}",
        escape_graphql_string(query),
    );

    let vector = match crate::memory::embedder().await {
        Ok(embedder) => match embedder.embed_one(query.to_owned()).await {
            Ok(vector) => Some(vector),
            Err(error) => {
                tracing::warn!(%error, "session search query embedding failed; using BM25 only");
                None
            }
        },
        Err(error) => {
            tracing::warn!(%error, "session search embedder unavailable; using BM25 only");
            None
        }
    };

    let (bm25, dense) = match vector {
        Some(vector) => {
            let literal = crate::memory::vector_literal(&vector);
            let dense_query = format!(
                "{{SessionSearchChunk(filter: {filter}, limit: {candidate_limit}, order: [{{_alias: {{_score: DESC}}}}]) {{ {CHUNK_SELECT} _score: SIMILARITY(embedding: {{vector: [{literal}]}}) }}}}",
            );
            let (bm25, dense) = tokio::join!(txn.execute(&bm25_query), txn.execute(&dense_query));
            (
                bm25.map_err(anyhow::Error::from),
                dense.map_err(anyhow::Error::from),
            )
        }
        None => (
            txn.execute(&bm25_query).await.map_err(anyhow::Error::from),
            Err(anyhow::anyhow!("no embedder")),
        ),
    };

    let bm25_rows = bm25
        .map(|value| parse_chunk_rows(&value))
        .unwrap_or_default();
    let dense_rows = dense
        .map(|value| parse_chunk_rows(&value))
        .unwrap_or_default();
    let ranking = match (bm25_rows.is_empty(), dense_rows.is_empty()) {
        (false, false) => "hybrid",
        (false, true) => "bm25",
        (true, false) => "dense",
        (true, true) => "none",
    };
    Ok(HybridChunkSearch {
        ranking,
        hits: fuse_chunks(bm25_rows, dense_rows, limit),
    })
}

struct RawChunkHit {
    doc_id: String,
    chunk_key: String,
    session_id: String,
    chunk_index: i64,
    turn_start: i64,
    turn_end: i64,
    text: String,
    created_at: String,
}

fn parse_chunk_rows(value: &Value) -> Vec<RawChunkHit> {
    value
        .pointer("/data/SessionSearchChunk")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(|row| {
                    Some(RawChunkHit {
                        doc_id: row.get("_docID")?.as_str()?.to_owned(),
                        chunk_key: row
                            .get("chunk_key")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        session_id: row.get("session_id")?.as_str()?.to_owned(),
                        chunk_index: row.get("chunk_index").and_then(Value::as_i64).unwrap_or(0),
                        turn_start: row.get("turn_start").and_then(Value::as_i64).unwrap_or(0),
                        turn_end: row.get("turn_end").and_then(Value::as_i64).unwrap_or(0),
                        text: row
                            .get("text")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        created_at: row
                            .get("created_at")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn fuse_chunks(
    bm25: Vec<RawChunkHit>,
    dense: Vec<RawChunkHit>,
    limit: usize,
) -> Vec<SessionChunkHit> {
    let mut fused: RapidHashMap<String, SessionChunkHit> = RapidHashMap::default();
    for (rank, row) in bm25.into_iter().enumerate() {
        let contribution = 1.0 / (RRF_K + (rank + 1) as f64);
        let hit = fused
            .entry(row.doc_id.clone())
            .or_insert_with(|| SessionChunkHit {
                doc_id: row.doc_id.clone(),
                chunk_key: row.chunk_key.clone(),
                session_id: row.session_id.clone(),
                chunk_index: row.chunk_index,
                turn_start: row.turn_start,
                turn_end: row.turn_end,
                snippet: super::adapters::truncate_chars(&row.text, 320),
                created_at: row.created_at.clone(),
                score: 0.0,
                bm25_rank: None,
                dense_rank: None,
            });
        hit.score += contribution;
        hit.bm25_rank = Some(rank + 1);
    }
    for (rank, row) in dense.into_iter().enumerate() {
        let contribution = 1.0 / (RRF_K + (rank + 1) as f64);
        let hit = fused
            .entry(row.doc_id.clone())
            .or_insert_with(|| SessionChunkHit {
                doc_id: row.doc_id.clone(),
                chunk_key: row.chunk_key.clone(),
                session_id: row.session_id.clone(),
                chunk_index: row.chunk_index,
                turn_start: row.turn_start,
                turn_end: row.turn_end,
                snippet: super::adapters::truncate_chars(&row.text, 320),
                created_at: row.created_at.clone(),
                score: 0.0,
                bm25_rank: None,
                dense_rank: None,
            });
        hit.score += contribution;
        hit.dense_rank = Some(rank + 1);
    }
    let mut hits: Vec<SessionChunkHit> = fused.into_values().collect();
    hits.sort_by(|left, right| {
        right
            .score
            .total_cmp(&left.score)
            .then_with(|| left.chunk_key.cmp(&right.chunk_key))
    });
    hits.truncate(limit);
    hits
}
