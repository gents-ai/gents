use crate::memory::embedder::{DIMENSIONS, MODEL_ID};
use anyhow::{Context as _, Result};
use gents_documents::memory_chunking::ChunkCut;
use gents_protocol::document_query::{fields::session_search_chunk, Filter, Query, Selection};
use gents_protocol::output::MessageRole;
use gents_store::config_client::{
    ActorRelationship, ConfigAccess, ConfigApplyTxn, ResourceRelationship,
};
use gents_store::graphql::escape_graphql_string;
use rapidhash::RapidHashSet;
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use super::types::{DiscoveredSession, DiscoveredTurn};
use crate::session_index::CutCheck;

const CHUNK_SELECT: &str =
    "_docID chunk_key node_did session_id filed_under { node_did session_id } chunk_index turn_start turn_end text created_at";

#[derive(Debug, Clone)]
pub(crate) struct PreparedChunk {
    pub chunk_index: i64,
    pub turn_start: i64,
    pub turn_end: i64,
    pub text: String,
    pub content_hash: String,
    /// The recorded cut; an overview, which is never cut, has none.
    pub chunk_cut: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct CutChunk {
    pub doc_id: String,
    pub cut: String,
    pub hash: String,
    pub turn_end: i64,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct ActiveChunkState {
    pub active_doc_ids: Vec<String>,
    pub existing_hashes: RapidHashSet<String>,
    pub max_chunk_index: Option<i64>,
    pub max_turn_end: Option<i64>,
    pub has_overview: bool,
    /// The chunks that record a cut, which an overview does not.
    pub cut_chunks: Vec<CutChunk>,
    pub cuts: RapidHashSet<String>,
}

impl ActiveChunkState {
    pub(crate) fn check_cut(&self, cut: ChunkCut) -> CutCheck {
        let cut = cut.recorded();
        if self.cuts.iter().any(|recorded| *recorded != cut) {
            CutCheck::Stale
        } else {
            CutCheck::Current
        }
    }

    pub(crate) fn cut_doc_ids(&self) -> Vec<String> {
        self.cut_chunks
            .iter()
            .map(|chunk| chunk.doc_id.clone())
            .collect()
    }

    /// The cut chunks a recut to `expected` retires: all but those already
    /// written at `cut` that `expected` holds. Those of another cut come last,
    /// so a retirement that stops part way still reads as stale.
    pub(crate) fn replaced_doc_ids(
        &self,
        expected: &[PreparedChunk],
        cut: ChunkCut,
    ) -> Vec<String> {
        let recorded = cut.recorded();
        let expected: RapidHashSet<&str> = expected
            .iter()
            .map(|chunk| chunk.content_hash.as_str())
            .collect();
        let (at_cut, other): (Vec<&CutChunk>, Vec<&CutChunk>) = self
            .cut_chunks
            .iter()
            .partition(|chunk| chunk.cut == recorded);
        at_cut
            .into_iter()
            .filter(|chunk| !expected.contains(chunk.hash.as_str()))
            .chain(other)
            .map(|chunk| chunk.doc_id.clone())
            .collect()
    }

    /// An append indexes the turns after the highest indexed one. It reads the
    /// highest again only when that turn is longer than the cut a chunk ending
    /// at it records: such a chunk is a piece of it alone, and an attempt that
    /// failed between two chunk units stored only some pieces. A turn stored
    /// whole stays as it was cut.
    pub(crate) fn plan_append(&self, turns: &[DiscoveredTurn], cut: ChunkCut) -> AppendPlan {
        let mut plan = AppendPlan::default();
        let Some(highest) = self.max_turn_end else {
            plan.turns = turns.to_vec();
            return plan;
        };
        let recorded = cut.recorded();
        for turn in turns {
            let sequence = i64::from(turn.sequence);
            if sequence > highest {
                plan.turns.push(turn.clone());
            } else if sequence == highest {
                let chars = render_turn_entry(turn).chars().count();
                for piece in self.cut_chunks.iter().filter(|chunk| {
                    chunk.turn_end == sequence
                        && ChunkCut::recorded_chars(&chunk.cut).is_some_and(|size| chars > size)
                }) {
                    plan.reread = Some(sequence);
                    if piece.cut == recorded {
                        plan.stored.insert(piece.hash.clone());
                    } else {
                        plan.superseded.push(piece.doc_id.clone());
                    }
                }
                if plan.reread.is_some() {
                    plan.turns.push(turn.clone());
                }
            }
        }
        plan
    }

    /// The chunks of `expected` still to write, numbered from
    /// `next_chunk_index`. A chunk whose content is stored is skipped; on a
    /// recut a stored chunk of another cut is written again at `cut`, unless
    /// an earlier attempt of the same import already wrote it there.
    pub(crate) fn chunks_to_write(
        &self,
        expected: Vec<PreparedChunk>,
        recut: bool,
        cut: ChunkCut,
        next_chunk_index: &mut i64,
    ) -> Vec<PreparedChunk> {
        let recorded = cut.recorded();
        let written_at_cut: RapidHashSet<&str> = self
            .cut_chunks
            .iter()
            .filter(|chunk| chunk.cut == recorded)
            .map(|chunk| chunk.hash.as_str())
            .collect();
        let mut missing = Vec::new();
        for mut chunk in expected {
            let replaced = recut
                && chunk.chunk_cut.is_some()
                && !written_at_cut.contains(chunk.content_hash.as_str());
            if replaced || !self.existing_hashes.contains(&chunk.content_hash) {
                chunk.chunk_index = *next_chunk_index;
                *next_chunk_index += 1;
                missing.push(chunk);
            }
        }
        missing
    }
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
    #[serde(skip)]
    pub text: String,
    pub created_at: String,
    pub score: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bm25_rank: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dense_rank: Option<usize>,
}

/// The chunks one search ranks, narrowed before ranking by the session each is
/// filed under; a chunk's own copy of that identity is its writer's text. What
/// the reader may use is decided on the session rows.
#[derive(Debug, Clone, Copy)]
pub struct ChunkSearchScope<'a> {
    pub node_did: &'a str,
    pub within: Option<RequesterSessions<'a>>,
}

/// One requester's sessions with one Agent, except the session being answered.
#[derive(Debug, Clone, Copy)]
pub struct RequesterSessions<'a> {
    pub agent_did: &'a str,
    pub requester_did: &'a str,
    pub except_session_id: &'a str,
}

impl ChunkSearchScope<'_> {
    fn filter(&self) -> String {
        let mut session = format!(
            "node_did: {{_eq: \"{}\"}}",
            escape_graphql_string(self.node_did)
        );
        if let Some(within) = &self.within {
            session.push_str(&format!(
                ", agent_did: {{_eq: \"{}\"}}, requester_did: {{_eq: \"{}\"}}, session_id: {{_ne: \"{}\"}}",
                escape_graphql_string(within.agent_did),
                escape_graphql_string(within.requester_did),
                escape_graphql_string(within.except_session_id),
            ));
        }
        format!("{{superseded_at: {{_eq: null}}, {session}, filed_under: {{{session}}}}}")
    }
}

pub struct HybridChunkSearch {
    pub ranking: &'static str,
    pub hits: Vec<SessionChunkHit>,
}

fn render_turn_entry(turn: &DiscoveredTurn) -> String {
    let role_label = match turn.role {
        MessageRole::User => "User",
        MessageRole::Assistant => "Assistant",
        MessageRole::System => "System",
    };
    format!("{role_label}: {}", turn.text.trim())
}

/// What an append indexes and retires.
#[derive(Debug, Default)]
pub(crate) struct AppendPlan {
    /// The turns still to index.
    pub turns: Vec<DiscoveredTurn>,
    /// Pieces of the re-read turn cut some other way, which its new pieces
    /// replace.
    pub superseded: Vec<String>,
    reread: Option<i64>,
    /// The pieces of the re-read turn already stored at the current cut.
    stored: RapidHashSet<String>,
}

impl AppendPlan {
    /// The chunks of `built` still to write, numbered from `next_chunk_index`.
    pub(crate) fn without_stored_pieces(
        &self,
        mut built: Vec<PreparedChunk>,
        next_chunk_index: i64,
    ) -> Vec<PreparedChunk> {
        built.retain(|chunk| {
            Some(chunk.turn_end) != self.reread || !self.stored.contains(&chunk.content_hash)
        });
        for (index, chunk) in (next_chunk_index..).zip(&mut built) {
            chunk.chunk_index = index;
        }
        built
    }
}

pub(crate) fn build_session_chunks(
    session: &DiscoveredSession,
    target_session_id: &str,
    starting_chunk_index: i64,
    turns_slice: &[DiscoveredTurn],
    include_overview: bool,
    cut: ChunkCut,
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
                content_hash: chunk_hash(target_session_id, &overview),
                text: overview,
                chunk_cut: None,
            });
            next_index += 1;
        }
    }

    let mut buffer = String::new();
    let mut start_seq: Option<i64> = None;
    let mut end_seq: i64 = 0;

    for turn in turns_slice {
        let entry = render_turn_entry(turn);
        if entry.chars().count() > cut.chars() {
            flush_chunk(
                target_session_id,
                &mut chunks,
                &mut next_index,
                &mut buffer,
                &mut start_seq,
                end_seq,
                cut,
            );
            for piece in split_oversized(&entry, cut) {
                chunks.push(PreparedChunk {
                    chunk_index: next_index,
                    turn_start: i64::from(turn.sequence),
                    turn_end: i64::from(turn.sequence),
                    content_hash: chunk_hash(target_session_id, &piece),
                    text: piece,
                    chunk_cut: Some(cut.recorded()),
                });
                next_index += 1;
            }
            continue;
        }
        let projected_chars = buffer.chars().count() + entry.chars().count() + 2;
        if !buffer.is_empty() && projected_chars > cut.chars() {
            flush_chunk(
                target_session_id,
                &mut chunks,
                &mut next_index,
                &mut buffer,
                &mut start_seq,
                end_seq,
                cut,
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
        target_session_id,
        &mut chunks,
        &mut next_index,
        &mut buffer,
        &mut start_seq,
        end_seq,
        cut,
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
    cut: ChunkCut,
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
        chunk_cut: Some(cut.recorded()),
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

/// The pieces of one entry longer than a chunk, each overlapping the last.
pub(crate) fn split_oversized(entry: &str, cut: ChunkCut) -> Vec<String> {
    split_chars(entry, cut.chars(), cut.overlap())
}

pub(crate) fn split_chars(text: &str, max_chars: usize, overlap: usize) -> Vec<String> {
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

pub(crate) fn chunk_hash(session_id: &str, text: &str) -> String {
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

pub(crate) async fn load_active_chunk_state(
    access: &ConfigAccess,
    node_did: &str,
    session_id: &str,
) -> Result<ActiveChunkState> {
    access
        .transact_readonly("external_import.chunk_state", |txn| {
            Box::pin(async move { load_active_chunk_state_in_txn(txn, node_did, session_id).await })
        })
        .await
}

pub(crate) async fn load_active_chunk_state_in_txn(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    session_id: &str,
) -> Result<ActiveChunkState> {
    let rendered = Query::select(Selection::owned(
        "_docID chunk_index turn_start turn_end content_hash chunk_cut superseded_at",
    ))
    .filter(Filter::all([
        Filter::eq(session_search_chunk::NODE_DID, node_did),
        Filter::eq(session_search_chunk::SESSION_ID, session_id),
        gents_protocol::document_query::filed_under_session(node_did, session_id),
    ]))
    .render();
    let response = txn
        .execute_with_variables(&rendered.document, &rendered.variables)
        .await?;
    let mut state = ActiveChunkState::default();
    let rows = response
        .pointer("/data/SessionSearchChunk")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for row in rows {
        let idx = row.get("chunk_index").and_then(Value::as_i64).unwrap_or(0);
        state.max_chunk_index = Some(state.max_chunk_index.map_or(idx, |cur| cur.max(idx)));
        let is_active = row
            .get("superseded_at")
            .is_none_or(|val| val.is_null() || val.as_str().is_some_and(str::is_empty));
        if !is_active {
            continue;
        }
        if let Some(doc_id) = row.get("_docID").and_then(Value::as_str) {
            state.active_doc_ids.push(doc_id.to_owned());
        }
        if let Some(hash) = row.get("content_hash").and_then(Value::as_str) {
            state.existing_hashes.insert(hash.to_owned());
        }
        let turn_start = row.get("turn_start").and_then(Value::as_i64).unwrap_or(0);
        let turn_end = row.get("turn_end").and_then(Value::as_i64).unwrap_or(0);
        if let Some(cut) = row.get("chunk_cut").and_then(Value::as_str) {
            state.cuts.insert(cut.to_owned());
            if let Some(doc_id) = row.get("_docID").and_then(Value::as_str) {
                state.cut_chunks.push(CutChunk {
                    doc_id: doc_id.to_owned(),
                    cut: cut.to_owned(),
                    hash: row
                        .get("content_hash")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                    turn_end,
                });
            }
        }
        if idx == 0 && turn_start == 0 {
            state.has_overview = true;
        } else {
            state.max_turn_end = Some(state.max_turn_end.map_or(turn_end, |cur| cur.max(turn_end)));
        }
    }
    Ok(state)
}

pub(crate) async fn supersede_chunk_docs(
    access: &ConfigAccess,
    doc_ids: &[String],
    superseded_at: &str,
) -> Result<()> {
    if doc_ids.is_empty() {
        return Ok(());
    }
    for batch in doc_ids.chunks(40) {
        let batch_owned = batch.to_vec();
        let ts_owned = superseded_at.to_owned();
        access
            .transact_signed_conflict_rebuild("external_import.supersede_chunks", |txn| {
                let ids = batch_owned.clone();
                let ts = ts_owned.clone();
                Box::pin(async move { supersede_chunk_docs_in_txn(txn, &ids, &ts).await })
            })
            .await?;
    }
    Ok(())
}

pub(crate) async fn supersede_chunk_docs_in_txn(
    txn: &ConfigApplyTxn<'_>,
    doc_ids: &[String],
    superseded_at: &str,
) -> Result<()> {
    for doc_id in doc_ids {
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
    Ok(())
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
    const CREATE_CHUNK_BATCH_MUTATION: &str =
        "mutation($input: [SessionSearchChunkMutationInputArg!]!) { create_SessionSearchChunk(input: $input) { _docID } }";

    let mut inputs = Vec::with_capacity(chunks.len());
    for (chunk, vector) in chunks.iter().zip(embeddings) {
        let chunk_key = format!("{}:chunk:{}", scope.session_id, chunk.chunk_index);
        let mut input = serde_json::json!({
            "chunk_key": chunk_key,
            "session_id": scope.session_id,
            "_filed_underID": scope.session_doc_id,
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
            "chunk_cut": chunk.chunk_cut,
            "created_at": scope.created_at,
        });
        if let Some(requester) = scope.requester_did {
            input["requester_did"] = serde_json::json!(requester);
        }
        inputs.push(input);
    }

    let doc_ids = txn
        .execute_client_signed_create_batch(
            CREATE_CHUNK_BATCH_MUTATION,
            inputs,
            gents_protocol::schemas::SESSION_SEARCH_CHUNK,
        )
        .await
        .context("creating SessionSearchChunk batch")?;

    let links: Vec<ResourceRelationship<'_>> = doc_ids
        .iter()
        .map(|doc_id| ResourceRelationship {
            collection: "SessionSearchChunk",
            doc_id,
            relation: "parent",
            target_resource: "sessions",
            target_doc_id: scope.session_doc_id,
        })
        .collect();
    txn.add_resource_relationships(&links).await?;
    let agent = identity::Did::new(scope.agent_did)?;
    let working: Vec<ActorRelationship<'_>> = doc_ids
        .iter()
        .map(|doc_id| ActorRelationship {
            collection: "SessionSearchChunk",
            doc_id,
            relation: "working_agent",
            actor: &agent,
        })
        .collect();
    txn.add_actor_relationships(&working).await?;
    Ok(doc_ids.len())
}

/// Hybrid BM25 + DiskANN RRF (`k = 60`) search over `SessionSearchChunk`,
/// mirroring `AgentMemory` (`crates/gents-tools/src/memory/facts.rs`).
/// Short-circuits without loading embedder weights when no chunks exist.
pub async fn search_session_chunks_in_txn(
    txn: &ConfigApplyTxn<'_>,
    scope: &ChunkSearchScope<'_>,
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
    let filter = scope.filter();
    let probe_res = txn
        .execute(&format!(
            "{{SessionSearchChunk(filter: {filter}, limit: 1) {{ _docID }}}}"
        ))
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

    let limit = limit.clamp(1, 100_000);
    let candidate_limit = crate::hybrid_rank::candidate_pool(limit).min(100_000);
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

    let (bm25_res, dense_res) = match vector {
        Some(vector) => {
            let literal = crate::memory::vector_literal(&vector);
            let dense_query = format!(
                "{{SessionSearchChunk(filter: {filter}, limit: {candidate_limit}, order: [{{_alias: {{_score: DESC}}}}]) {{ {CHUNK_SELECT} _score: SIMILARITY(embedding: {{vector: [{literal}]}}) }}}}",
            );
            let (bm25, dense) = nuclei::join!(txn.execute(&bm25_query), txn.execute(&dense_query));
            (
                bm25.map_err(anyhow::Error::from),
                Some(dense.map_err(anyhow::Error::from)),
            )
        }
        None => (
            txn.execute(&bm25_query).await.map_err(anyhow::Error::from),
            None,
        ),
    };

    let bm25_rows = match bm25_res {
        Ok(value) => parse_chunk_rows(&value, true),
        Err(error) => {
            tracing::warn!(%error, "session search BM25 query failed");
            if matches!(&dense_res, None | Some(Err(_))) {
                return Err(error);
            }
            Vec::new()
        }
    };
    let dense_rows = match dense_res {
        Some(Ok(value)) => parse_chunk_rows(&value, false),
        Some(Err(error)) => {
            tracing::warn!(%error, "session search dense similarity query failed");
            Vec::new()
        }
        None => Vec::new(),
    };

    let ranking = match (bm25_rows.is_empty(), dense_rows.is_empty()) {
        (false, false) => "hybrid",
        (false, true) => "bm25",
        (true, false) => "dense",
        (true, true) => "none",
    };
    Ok(HybridChunkSearch {
        ranking,
        hits: fuse_chunks_per_session(bm25_rows, dense_rows, limit),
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

fn parse_chunk_rows(value: &Value, require_positive_score: bool) -> Vec<RawChunkHit> {
    value
        .pointer("/data/SessionSearchChunk")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(|row| {
                    if require_positive_score {
                        let score = row.get("_score").and_then(Value::as_f64).unwrap_or(0.0);
                        if score <= 0.0 {
                            return None;
                        }
                    }
                    if !gents_protocol::session::filed_under_named_session(row) {
                        return None;
                    }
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

fn fuse_chunks_per_session(
    bm25: Vec<RawChunkHit>,
    dense: Vec<RawChunkHit>,
    limit: usize,
) -> Vec<SessionChunkHit> {
    let mut all_hits: Vec<SessionChunkHit> =
        crate::hybrid_rank::fuse(bm25, dense, |row| row.doc_id.clone())
            .into_iter()
            .map(|hit| SessionChunkHit {
                doc_id: hit.row.doc_id,
                chunk_key: hit.row.chunk_key,
                session_id: hit.row.session_id,
                chunk_index: hit.row.chunk_index,
                turn_start: hit.row.turn_start,
                turn_end: hit.row.turn_end,
                snippet: super::adapters::truncate_chars(&hit.row.text, 320),
                text: hit.row.text,
                created_at: hit.row.created_at,
                score: hit.score,
                bm25_rank: hit.bm25_rank,
                dense_rank: hit.dense_rank,
            })
            .collect();
    all_hits.sort_by(|left, right| {
        right
            .score
            .total_cmp(&left.score)
            .then_with(|| left.chunk_key.cmp(&right.chunk_key))
    });
    let mut seen_sessions = RapidHashSet::default();
    let mut deduped = Vec::with_capacity(limit.min(all_hits.len()));
    for hit in all_hits {
        if seen_sessions.insert(hit.session_id.clone()) {
            deduped.push(hit);
            if deduped.len() == limit {
                break;
            }
        }
    }
    deduped
}
