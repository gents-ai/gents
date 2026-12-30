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
use crate::session_index::policy::recut_import;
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

/// One active chunk of a session's index.
#[derive(Debug, Clone)]
pub(crate) struct ActiveChunk {
    pub doc_id: String,
    pub hash: String,
    /// The recorded cut; an overview, and a chunk written before cuts were
    /// recorded, has none.
    pub cut: Option<String>,
    pub turn_end: i64,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct ActiveChunkState {
    pub chunks: Vec<ActiveChunk>,
    pub existing_hashes: RapidHashSet<String>,
    /// Over every row, superseded ones too.
    pub max_chunk_index: Option<i64>,
    pub max_turn_end: Option<i64>,
    pub has_overview: bool,
}

/// What an import writes to a session's index, and then retires from it.
#[derive(Debug)]
pub(crate) struct ChunkPlan {
    pub write: Vec<PreparedChunk>,
    pub retire: Vec<String>,
}

impl ActiveChunkState {
    pub(crate) fn add(&mut self, chunk_index: i64, turn_start: i64, chunk: ActiveChunk) {
        self.existing_hashes.insert(chunk.hash.clone());
        if chunk_index == 0 && turn_start == 0 {
            self.has_overview = true;
        } else {
            self.max_turn_end = self.max_turn_end.max(Some(chunk.turn_end));
        }
        self.chunks.push(chunk);
    }

    pub(crate) fn check_cut(&self, cut: ChunkCut) -> CutCheck {
        let cut = cut.recorded();
        let mut recorded = self.chunks.iter().filter_map(|chunk| chunk.cut.as_deref());
        if recorded.any(|recorded| recorded != cut) {
            CutCheck::Stale
        } else {
            CutCheck::Current
        }
    }

    pub(crate) fn doc_ids(&self) -> Vec<String> {
        self.chunks
            .iter()
            .map(|chunk| chunk.doc_id.clone())
            .collect()
    }

    pub(crate) fn cut_doc_ids(&self) -> Vec<String> {
        self.chunks
            .iter()
            .filter(|chunk| chunk.cut.is_some())
            .map(|chunk| chunk.doc_id.clone())
            .collect()
    }

    /// Plans an import into a session that may already be indexed.
    ///
    /// An append at the current cut indexes only what follows the highest
    /// indexed turn. Every other import, and an append that finds a changed
    /// cut, rebuilds the whole session and writes what is not stored. A changed
    /// cut then makes the rebuild replace the index, so whatever an earlier
    /// attempt left behind, each turn ends up indexed once.
    pub(crate) fn plan_import(
        &self,
        session: &DiscoveredSession,
        target_session_id: &str,
        append: bool,
        cut: ChunkCut,
    ) -> ChunkPlan {
        let source_end = session
            .turns
            .iter()
            .map(|turn| i64::from(turn.sequence))
            .max();
        let recut = recut_import(self.check_cut(cut), self.max_turn_end <= source_end);
        let next = self.max_chunk_index.map_or(0, |max| max + 1);
        if append && !recut {
            return ChunkPlan {
                write: self.appended(session, target_session_id, next, cut),
                retire: Vec::new(),
            };
        }
        let expected =
            build_session_chunks(session, target_session_id, 0, &session.turns, true, cut);
        let retire = if recut {
            self.replaced_by(&expected, cut)
        } else {
            Vec::new()
        };
        ChunkPlan {
            write: self.missing(expected, recut, cut, next),
            retire,
        }
    }

    /// The highest indexed turn is read again when it is longer than the cut
    /// and a chunk recording a cut ends at it. Such a chunk is a piece of it,
    /// and an attempt that stopped between two chunk units stored only some.
    fn appended(
        &self,
        session: &DiscoveredSession,
        target_session_id: &str,
        next: i64,
        cut: ChunkCut,
    ) -> Vec<PreparedChunk> {
        let highest = self.max_turn_end;
        let in_pieces = |turn: &DiscoveredTurn| {
            Some(i64::from(turn.sequence)) == highest
                && render_turn_entry(turn).chars().count() > cut.chars()
                && self
                    .chunks
                    .iter()
                    .any(|chunk| chunk.cut.is_some() && Some(chunk.turn_end) == highest)
        };
        let start = session.turns.partition_point(|turn| {
            highest.is_some_and(|highest| i64::from(turn.sequence) <= highest) && !in_pieces(turn)
        });
        let mut chunks = build_session_chunks(
            session,
            target_session_id,
            next,
            &session.turns[start..],
            !self.has_overview,
            cut,
        );
        chunks.retain(|chunk| {
            Some(chunk.turn_end) != highest || !self.existing_hashes.contains(&chunk.content_hash)
        });
        for (index, chunk) in (next..).zip(&mut chunks) {
            chunk.chunk_index = index;
        }
        chunks
    }

    /// The chunks a rebuild at `cut` replaces: all but those `expected` holds,
    /// a cut chunk only if it records `cut`. Those of another cut come last, so
    /// a retirement that stops part way still reads as stale.
    fn replaced_by(&self, expected: &[PreparedChunk], cut: ChunkCut) -> Vec<String> {
        let recorded = cut.recorded();
        let expected: RapidHashSet<(bool, &str)> = expected
            .iter()
            .map(|chunk| (chunk.chunk_cut.is_some(), chunk.content_hash.as_str()))
            .collect();
        let other_cut =
            |chunk: &&ActiveChunk| chunk.cut.as_ref().is_some_and(|cut| *cut != recorded);
        self.chunks
            .iter()
            .filter(|chunk| {
                !other_cut(chunk) && !expected.contains(&(chunk.cut.is_some(), chunk.hash.as_str()))
            })
            .chain(self.chunks.iter().filter(other_cut))
            .map(|chunk| chunk.doc_id.clone())
            .collect()
    }

    /// The chunks of `expected` still to write, numbered from `next`. A chunk
    /// whose content is stored is skipped; on a recut a stored chunk of another
    /// cut is written again at `cut`, unless an earlier attempt already wrote
    /// it there.
    fn missing(
        &self,
        expected: Vec<PreparedChunk>,
        recut: bool,
        cut: ChunkCut,
        next: i64,
    ) -> Vec<PreparedChunk> {
        let recorded = cut.recorded();
        let written_at_cut: RapidHashSet<&str> = self
            .chunks
            .iter()
            .filter(|chunk| chunk.cut.as_deref() == Some(recorded.as_str()))
            .map(|chunk| chunk.hash.as_str())
            .collect();
        let mut missing: Vec<PreparedChunk> = expected
            .into_iter()
            .filter(|chunk| {
                let replaced = recut
                    && chunk.chunk_cut.is_some()
                    && !written_at_cut.contains(chunk.content_hash.as_str());
                replaced || !self.existing_hashes.contains(&chunk.content_hash)
            })
            .collect();
        for (index, chunk) in (next..).zip(&mut missing) {
            chunk.chunk_index = index;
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
        .map_or(&[][..], Vec::as_slice);
    for row in rows {
        let idx = row.get("chunk_index").and_then(Value::as_i64).unwrap_or(0);
        state.max_chunk_index = state.max_chunk_index.max(Some(idx));
        let is_active = row
            .get("superseded_at")
            .is_none_or(|val| val.is_null() || val.as_str().is_some_and(str::is_empty));
        if !is_active {
            continue;
        }
        let text = |field| row.get(field).and_then(Value::as_str);
        let number = |field| row.get(field).and_then(Value::as_i64).unwrap_or(0);
        state.add(
            idx,
            number("turn_start"),
            ActiveChunk {
                doc_id: text("_docID")
                    .context("an active chunk row has no _docID")?
                    .to_owned(),
                hash: text("content_hash").unwrap_or_default().to_owned(),
                cut: text("chunk_cut").map(str::to_owned),
                turn_end: number("turn_end"),
            },
        );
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::external_import::filter::PathClass;
    use crate::external_import::types::ExternalSource;
    use gents_documents::memory_chunking::{MemoryChunking, MemoryCuts};

    fn cut(session_chars: u32) -> ChunkCut {
        let configured = MemoryChunking {
            session_chars: Some(session_chars),
            session_overlap_chars: Some(session_chars / 10),
            ..Default::default()
        };
        MemoryCuts::resolve(Some(&configured))
            .expect("a valid cut")
            .session
    }

    /// Turns of the given lengths, each made of words no other turn has.
    fn session(lengths: &[usize]) -> DiscoveredSession {
        let turns = lengths
            .iter()
            .enumerate()
            .map(|(sequence, length)| {
                let mut text = String::new();
                for word in 0.. {
                    if text.len() >= *length {
                        break;
                    }
                    text.push_str(&format!("t{sequence}w{word} "));
                }
                DiscoveredTurn {
                    sequence: sequence as u32,
                    role: MessageRole::User,
                    native_id: format!("turn-{sequence}"),
                    created_at: "2026-12-01T12:00:00Z".to_owned(),
                    text,
                }
            })
            .collect();
        DiscoveredSession {
            source: ExternalSource::Claude,
            native_id: "native".to_owned(),
            session_id: "session".to_owned(),
            cursor_key: "cursor".to_owned(),
            source_path: "session.jsonl".to_owned(),
            mtime_ms: 0,
            byte_len: 0,
            content_hash: String::new(),
            prefix_hash_at_cursor: None,
            path_class: PathClass::Normal,
            project_path: None,
            repo_name: None,
            git_branch: None,
            title: None,
            parent_native_id: None,
            models: Vec::new(),
            reasoning_effort: None,
            service_tier: None,
            approval_policy: None,
            sandbox_mode: None,
            cli_version: None,
            originator: None,
            files_touched: Vec::new(),
            started_at: "2026-12-01T12:00:00Z".to_owned(),
            ended_at: "2026-12-01T12:00:00Z".to_owned(),
            turns,
            inference_calls: Vec::new(),
        }
    }

    /// Where an import stops: its chunk writes come first, in order, then its
    /// retirements.
    #[derive(Debug, Clone, Copy)]
    enum Stop {
        BeforeWrites,
        PartWritten,
        AllWritten,
        PartRetired,
        Never,
    }

    /// A session's chunk rows and whether each is active. A row's document ID
    /// is its position.
    #[derive(Default)]
    struct Rows(Vec<(PreparedChunk, bool)>);

    impl Rows {
        fn state(&self) -> ActiveChunkState {
            let mut state = ActiveChunkState::default();
            for (doc_id, (chunk, active)) in self.0.iter().enumerate() {
                state.max_chunk_index = state.max_chunk_index.max(Some(chunk.chunk_index));
                if *active {
                    let row = ActiveChunk {
                        doc_id: doc_id.to_string(),
                        hash: chunk.content_hash.clone(),
                        cut: chunk.chunk_cut.clone(),
                        turn_end: chunk.turn_end,
                    };
                    state.add(chunk.chunk_index, chunk.turn_start, row);
                }
            }
            state
        }

        /// Imports `source`, returning how many chunks the plan retires.
        fn import(
            &mut self,
            source: &DiscoveredSession,
            append: bool,
            cut: ChunkCut,
            stop: Stop,
        ) -> usize {
            let plan = if self.0.is_empty() {
                ChunkPlan {
                    write: build_session_chunks(source, "session", 0, &source.turns, true, cut),
                    retire: Vec::new(),
                }
            } else {
                self.state().plan_import(source, "session", append, cut)
            };
            let (writes, retirements) = match stop {
                Stop::BeforeWrites => (0, 0),
                Stop::PartWritten => (plan.write.len() / 2, 0),
                Stop::AllWritten => (plan.write.len(), 0),
                Stop::PartRetired => (plan.write.len(), plan.retire.len() / 2),
                Stop::Never => (plan.write.len(), plan.retire.len()),
            };
            self.0.extend(
                plan.write
                    .into_iter()
                    .take(writes)
                    .map(|chunk| (chunk, true)),
            );
            for doc_id in &plan.retire[..retirements] {
                self.0[doc_id.parse::<usize>().expect("a row position")].1 = false;
            }
            plan.retire.len()
        }

        /// Each turn is held by one chunk, or by exactly its pieces, at `cut`.
        fn assert_each_turn_once(&self, source: &DiscoveredSession, cut: ChunkCut, case: &str) {
            let recorded = cut.recorded();
            let indexed: Vec<&PreparedChunk> = self
                .0
                .iter()
                .filter(|(chunk, active)| *active && chunk.chunk_cut.is_some())
                .map(|(chunk, _)| chunk)
                .collect();
            assert!(
                indexed
                    .iter()
                    .all(|chunk| chunk.chunk_cut.as_ref() == Some(&recorded)),
                "{case}: a chunk of another cut is left"
            );
            for turn in &source.turns {
                let sequence = i64::from(turn.sequence);
                let entry = render_turn_entry(turn);
                let mut held: Vec<&str> = indexed
                    .iter()
                    .filter(|chunk| chunk.turn_start <= sequence && sequence <= chunk.turn_end)
                    .map(|chunk| chunk.text.as_str())
                    .collect();
                if entry.chars().count() > cut.chars() {
                    let mut pieces = split_oversized(&entry, cut);
                    pieces.sort();
                    held.sort_unstable();
                    assert_eq!(held, pieces, "{case}: the pieces of turn {sequence}");
                } else {
                    assert_eq!(held.len(), 1, "{case}: chunks holding turn {sequence}");
                    assert!(held[0].contains(&entry), "{case}: turn {sequence}");
                }
            }
        }
    }

    #[derive(Debug, Clone, Copy)]
    enum Import {
        Append,
        ForcedReindex,
    }

    #[test]
    fn whatever_an_import_left_behind_the_next_one_indexes_each_turn_once() {
        // The highest turn is pieces at the small cut and packed at the large.
        const INDEXED: [usize; 6] = [100, 100, 100, 100, 100, 500];
        const APPENDED: [usize; 8] = [100, 100, 100, 100, 100, 500, 9000, 100];
        const NEXT: [usize; 9] = [100, 100, 100, 100, 100, 500, 9000, 100, 100];
        const INDEXED_NEXT: [usize; 7] = [100, 100, 100, 100, 100, 500, 100];

        let stops = [
            Stop::BeforeWrites,
            Stop::PartWritten,
            Stop::AllWritten,
            Stop::PartRetired,
        ];
        let mut cases = Vec::new();
        for (first, other) in [(200, 4000), (4000, 200)] {
            // (the import that stopped, its source, its cut, the next cut)
            for stopped in [
                // An append at an unchanged cut, the cut changed afterwards or not.
                (Import::Append, &APPENDED[..], first, first),
                (Import::Append, &APPENDED[..], first, other),
                // A recut, the cut changed back afterwards or not.
                (Import::ForcedReindex, &INDEXED[..], other, other),
                (Import::ForcedReindex, &INDEXED[..], other, first),
                (Import::Append, &APPENDED[..], other, other),
                (Import::Append, &APPENDED[..], other, first),
            ] {
                for stop in stops {
                    for next in [Import::Append, Import::ForcedReindex] {
                        cases.push((first, stopped, stop, next));
                    }
                }
            }
        }

        for (first, (stopped, stopped_source, stopped_cut, next_cut), stop, next) in cases {
            let case = format!(
                "indexed at {first}, {stopped:?} at {stopped_cut} stopped {stop:?}, \
                 then {next:?} at {next_cut}"
            );
            let mut rows = Rows::default();
            rows.import(&session(&INDEXED), false, cut(first), Stop::Never);

            let append = matches!(stopped, Import::Append);
            let retired = rows.import(&session(stopped_source), append, cut(stopped_cut), stop);
            assert_eq!(retired > 0, stopped_cut != first, "{case}: a recut");

            let source = match next {
                Import::ForcedReindex => session(stopped_source),
                Import::Append if stopped_source.len() == INDEXED.len() => session(&INDEXED_NEXT),
                Import::Append => session(&NEXT),
            };
            let append = matches!(next, Import::Append);
            rows.import(&source, append, cut(next_cut), Stop::Never);
            rows.assert_each_turn_once(&source, cut(next_cut), &case);
        }
    }

    #[test]
    fn a_recut_replaces_every_chunk_it_does_not_keep_and_other_cuts_last() {
        let cut = cut(4000);
        let built = |hash: &str, chunk_cut: Option<String>| PreparedChunk {
            chunk_index: 0,
            turn_start: 0,
            turn_end: 1,
            text: hash.to_owned(),
            content_hash: hash.to_owned(),
            chunk_cut,
        };
        let expected = [
            built("overview", None),
            built("kept", Some(cut.recorded())),
            built("missing", Some(cut.recorded())),
        ];
        let mut state = ActiveChunkState::default();
        for (chunk_index, (doc_id, hash, chunk_cut)) in (0..).zip([
            ("other-cut", "kept", Some("200/20".to_owned())),
            ("overview", "overview", None),
            ("old-overview", "old-overview", None),
            ("uncut-turn", "missing", None),
            ("appended", "appended", Some(cut.recorded())),
            ("kept", "kept", Some(cut.recorded())),
        ]) {
            let row = ActiveChunk {
                doc_id: doc_id.to_owned(),
                hash: hash.to_owned(),
                cut: chunk_cut,
                turn_end: 1,
            };
            state.add(chunk_index, 0, row);
        }

        assert_eq!(
            state.replaced_by(&expected, cut),
            ["old-overview", "uncut-turn", "appended", "other-cut"]
        );
        let written: Vec<String> = state
            .missing(expected.to_vec(), true, cut, 6)
            .into_iter()
            .map(|chunk| chunk.content_hash)
            .collect();
        assert_eq!(written, ["missing"]);
    }
}
