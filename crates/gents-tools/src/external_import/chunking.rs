use crate::memory::embedder::{DIMENSIONS, MODEL_ID};
use anyhow::{Context as _, Result};
use gents_documents::memory_chunking::ChunkCut;
use gents_protocol::document_query::{fields::session_search_chunk, Filter, Query, Selection};
use gents_protocol::output::MessageRole;
use gents_store::config_client::{
    ActorRelationship, ConfigAccess, ConfigApplyTxn, ResourceRelationship,
};
use gents_store::graphql::escape_graphql_string;
use rapidhash::{RapidHashMap, RapidHashSet};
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

/// One active chunk of a session's index.
#[derive(Debug, Clone)]
pub(crate) struct ActiveChunk {
    pub doc_id: String,
    pub hash: String,
    /// The recorded cut; an overview, and a chunk written before cuts were
    /// recorded, has none.
    pub cut: Option<String>,
    pub turn_start: i64,
    pub turn_end: i64,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct ActiveChunkState {
    pub chunks: Vec<ActiveChunk>,
    pub existing_hashes: RapidHashSet<String>,
    /// Over every row, superseded ones too.
    pub max_chunk_index: Option<i64>,
    /// Over the chunks of turns, which the overview is not.
    pub max_turn_end: Option<i64>,
    pub has_overview: bool,
}

/// What an import writes to a session's index, and then retires from it.
#[derive(Debug)]
pub(crate) struct ChunkPlan {
    pub write: Vec<PreparedChunk>,
    pub retire: Vec<String>,
}

/// A chunk's content, the turns it holds and the cut it records. Chunks alike
/// in all of these are the same chunk.
type ChunkIdentity<'a> = (&'a str, i64, i64, Option<&'a str>);

fn take<'a>(counts: &mut RapidHashMap<ChunkIdentity<'a>, usize>, chunk: ChunkIdentity<'a>) -> bool {
    match counts.get_mut(&chunk) {
        Some(count) if *count > 0 => {
            *count -= 1;
            true
        }
        _ => false,
    }
}

impl ActiveChunk {
    fn identity(&self) -> ChunkIdentity<'_> {
        (
            &self.hash,
            self.turn_start,
            self.turn_end,
            self.cut.as_deref(),
        )
    }
}

impl PreparedChunk {
    fn identity(&self) -> ChunkIdentity<'_> {
        (
            &self.content_hash,
            self.turn_start,
            self.turn_end,
            self.chunk_cut.as_deref(),
        )
    }
}

impl ActiveChunkState {
    fn from_rows(rows: &[Value]) -> Result<Self> {
        let mut state = Self::default();
        for row in rows {
            let text = |field| row.get(field).and_then(Value::as_str);
            let number = |field| row.get(field).and_then(Value::as_i64).unwrap_or(0);
            let index = number("chunk_index");
            state.max_chunk_index = state.max_chunk_index.max(Some(index));
            if text("superseded_at").is_some_and(|at| !at.is_empty()) {
                continue;
            }
            let chunk = ActiveChunk {
                doc_id: text("_docID")
                    .context("an active chunk row has no _docID")?
                    .to_owned(),
                hash: text("content_hash").unwrap_or_default().to_owned(),
                cut: text("chunk_cut").map(str::to_owned),
                turn_start: number("turn_start"),
                turn_end: number("turn_end"),
            };
            state.existing_hashes.insert(chunk.hash.clone());
            if is_overview(
                text("chunk_key").unwrap_or_default(),
                index,
                chunk.turn_start,
            ) {
                state.has_overview = true;
            } else {
                state.max_turn_end = state.max_turn_end.max(Some(chunk.turn_end));
            }
            state.chunks.push(chunk);
        }
        Ok(state)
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

    /// The plan that leaves an index the importer owns holding exactly
    /// `desired`, whatever it holds now: what is not there is written and every
    /// other chunk is retired. A changed cut, a run that stopped anywhere and
    /// chunks cut as a session grew all end the same way.
    pub(crate) fn plan_import(&self, desired: Vec<PreparedChunk>) -> ChunkPlan {
        let mut stored: RapidHashMap<ChunkIdentity<'_>, usize> = RapidHashMap::default();
        for chunk in &self.chunks {
            *stored.entry(chunk.identity()).or_default() += 1;
        }
        let held: Vec<bool> = desired
            .iter()
            .map(|chunk| take(&mut stored, chunk.identity()))
            .collect();
        // What is left of `stored` is what `desired` does not hold.
        let retire = self
            .chunks
            .iter()
            .filter(|chunk| take(&mut stored, chunk.identity()))
            .map(|chunk| chunk.doc_id.clone())
            .collect();
        let mut held = held.into_iter();
        let mut write = desired;
        write.retain(|_| held.next() == Some(false));
        self.number(&mut write);
        ChunkPlan { write, retire }
    }

    /// A session continued natively holds turns its source does not, so none
    /// of its chunks is the import's to retire: it indexes the turns after the
    /// highest indexed one.
    pub(crate) fn plan_continued(
        &self,
        session: &DiscoveredSession,
        target_session_id: &str,
        cut: ChunkCut,
    ) -> ChunkPlan {
        let start = session.turns.partition_point(|turn| {
            self.max_turn_end
                .is_some_and(|highest| i64::from(turn.sequence) <= highest)
        });
        let mut write = build_session_chunks(
            session,
            target_session_id,
            0,
            &session.turns[start..],
            !self.has_overview,
            cut,
        );
        self.number(&mut write);
        ChunkPlan {
            write,
            retire: Vec::new(),
        }
    }

    /// Numbers `chunks` after every stored row, whose indexes stay taken.
    fn number(&self, chunks: &mut [PreparedChunk]) {
        let next = self.max_chunk_index.map_or(0, |max| max + 1);
        for (index, chunk) in (next..).zip(chunks) {
            chunk.chunk_index = index;
        }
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
        "_docID chunk_key chunk_index turn_start turn_end content_hash chunk_cut superseded_at",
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
    ActiveChunkState::from_rows(
        response
            .pointer("/data/SessionSearchChunk")
            .and_then(Value::as_array)
            .map_or(&[], Vec::as_slice),
    )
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

/// A chunk's key, which says what kind of chunk it is: the overview is the one
/// chunk written with no cut.
fn chunk_key(session_id: &str, chunk: &PreparedChunk) -> String {
    let kind = if chunk.chunk_cut.is_some() {
        "chunk"
    } else {
        "overview"
    };
    format!("{session_id}:{kind}:{}", chunk.chunk_index)
}

/// Whether a stored chunk is an overview. Before the key said so, the overview
/// was the chunk at index 0.
pub(crate) fn is_overview(chunk_key: &str, chunk_index: i64, turn_start: i64) -> bool {
    chunk_key.rsplit(':').nth(1) == Some("overview") || (chunk_index == 0 && turn_start == 0)
}

fn chunk_input(scope: &ChunkIndexScope<'_>, chunk: &PreparedChunk, vector: &[f32]) -> Value {
    let mut input = serde_json::json!({
        "chunk_key": chunk_key(scope.session_id, chunk),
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
    input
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

    let inputs = chunks
        .iter()
        .zip(embeddings)
        .map(|(chunk, vector)| chunk_input(scope, chunk, vector))
        .collect();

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

    /// Turns of the given lengths, user and assistant in turn, each made of
    /// words no other turn has.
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
                    role: if sequence % 2 == 0 {
                        MessageRole::User
                    } else {
                        MessageRole::Assistant
                    },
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
            whole_file_digest: None,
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

    /// At 200 characters a chunk the long turns are pieces and the session is
    /// over 64 chunks; at 4000 most turns share a chunk.
    const INDEXED: [usize; 8] = [150, 90, 500, 60, 120, 9000, 70, 3900];
    const APPENDED: [usize; 11] = [150, 90, 500, 60, 120, 9000, 70, 3900, 80, 2500, 40];
    const LATER: [usize; 13] = [150, 90, 500, 60, 120, 9000, 70, 3900, 80, 2500, 40, 200, 60];

    fn desired(source: &DiscoveredSession, cut: ChunkCut) -> Vec<PreparedChunk> {
        build_session_chunks(source, "session", 0, &source.turns, true, cut)
    }

    /// Turns, cut, text and whether it is the overview.
    type Held = (i64, i64, Option<String>, String, bool);

    /// The chunk rows of one session, as the writer writes them. A row's
    /// document ID is its position.
    #[derive(Clone, Default)]
    struct Rows(Vec<Value>);

    impl Rows {
        fn write(&mut self, chunk: &PreparedChunk) {
            let scope = ChunkIndexScope {
                node_did: "node",
                session_id: "session",
                session_doc_id: "session-doc",
                agent_did: "agent",
                requester_did: None,
                creator_did: "creator",
                created_at: "2026-12-01T12:00:00Z",
            };
            let mut row = chunk_input(&scope, chunk, &[]);
            row["_docID"] = self.0.len().to_string().into();
            self.0.push(row);
        }

        /// Rows numbered in the order given.
        fn of(chunks: impl IntoIterator<Item = PreparedChunk>) -> Self {
            let mut rows = Self::default();
            for (chunk_index, mut chunk) in (0..).zip(chunks) {
                chunk.chunk_index = chunk_index;
                rows.write(&chunk);
            }
            rows
        }

        fn state(&self) -> ActiveChunkState {
            ActiveChunkState::from_rows(&self.0).expect("well formed rows")
        }

        fn plan(&self, source: &DiscoveredSession, cut: ChunkCut) -> ChunkPlan {
            self.state().plan_import(desired(source, cut))
        }

        fn apply(&mut self, plan: &ChunkPlan, writes: usize, retirements: usize) {
            for chunk in &plan.write[..writes] {
                self.write(chunk);
            }
            for doc_id in &plan.retire[..retirements] {
                let position: usize = doc_id.parse().expect("a row position");
                self.0[position]["superseded_at"] = "2026-12-02T12:00:00Z".into();
            }
        }

        fn held(&self) -> Vec<Held> {
            let mut held: Vec<Held> = self
                .0
                .iter()
                .filter(|row| row["superseded_at"].is_null())
                .map(|row| {
                    let number = |field: &str| row[field].as_i64().expect("number");
                    let turn_start = number("turn_start");
                    let key = row["chunk_key"].as_str().expect("key");
                    (
                        turn_start,
                        number("turn_end"),
                        row["chunk_cut"].as_str().map(str::to_owned),
                        row["text"].as_str().expect("text").to_owned(),
                        is_overview(key, number("chunk_index"), turn_start),
                    )
                })
                .collect();
            held.sort();
            held
        }

        /// Imports `source` to the end and checks the index is the one a fresh
        /// import of it writes.
        #[track_caller]
        fn import_like_fresh(&mut self, source: &DiscoveredSession, cut: ChunkCut, case: &str) {
            let plan = self.plan(source, cut);
            self.apply(&plan, plan.write.len(), plan.retire.len());
            let fresh = Rows::of(desired(source, cut));
            assert!(
                self.held() == fresh.held(),
                "{case}: {} chunks held, a fresh import holds {}",
                self.held().len(),
                fresh.held().len()
            );
            let state = self.state();
            assert!(state.has_overview, "{case}: the overview is not known");
            assert_eq!(
                state.max_turn_end,
                Some(source.turns.len() as i64 - 1),
                "{case}"
            );
        }
    }

    /// Indexes as earlier versions, or an earlier run, can have left them.
    fn starting_states(at: ChunkCut) -> Vec<(&'static str, Rows)> {
        let source = session(&INDEXED);
        let fresh = desired(&source, at);
        let prefix = desired(&session(&INDEXED[..5]), at);
        let tail = build_session_chunks(&source, "session", 0, &source.turns[5..], false, at);
        let appended: Vec<PreparedChunk> = prefix.into_iter().chain(tail).collect();
        let second_overview = fresh
            .iter()
            .filter(|chunk| chunk.chunk_cut.is_some())
            .cloned()
            .chain(desired(&session(&INDEXED[..5]), at));
        let mut uncut = Rows::of(fresh.clone());
        for row in &mut uncut.0 {
            row["chunk_key"] = format!("session:chunk:{}", row["chunk_index"]).into();
            row["chunk_cut"] = Value::Null;
        }
        vec![
            ("nothing", Rows::default()),
            ("a fresh import", Rows::of(fresh.clone())),
            ("an import appended to", Rows::of(appended.clone())),
            (
                "overlapping rebuilds",
                Rows::of(appended.into_iter().chain(second_overview)),
            ),
            ("rows written before cuts were recorded", uncut),
        ]
    }

    #[test]
    fn an_import_leaves_the_chunks_of_a_fresh_one_wherever_the_last_stopped() {
        let cuts = [cut(200), cut(4000)];
        assert!(desired(&session(&INDEXED), cuts[0]).len() > 64);
        for first in cuts {
            for (name, start) in starting_states(first) {
                for (source, at) in [INDEXED.as_slice(), APPENDED.as_slice()]
                    .into_iter()
                    .flat_map(|source| cuts.map(|at| (session(source), at)))
                {
                    let plan = start.plan(&source, at);
                    let writes = (0..=plan.write.len()).map(|writes| (writes, 0));
                    let retirements =
                        (1..=plan.retire.len()).map(|retired| (plan.write.len(), retired));
                    for (written, retired) in writes.chain(retirements) {
                        let mut stopped = start.clone();
                        stopped.apply(&plan, written, retired);
                        let case = format!(
                            "{name} at {first:?}, {} turns at {at:?} stopped after {written} \
                             writes and {retired} retirements",
                            source.turns.len()
                        );
                        // A retry, then an append, then a forced reindex.
                        let mut rows = stopped.clone();
                        rows.import_like_fresh(&source, at, &case);
                        rows.import_like_fresh(&session(&LATER), at, &case);
                        let forced = rows.plan(&session(&LATER), at);
                        assert!(
                            forced.write.is_empty() && forced.retire.is_empty(),
                            "{case}"
                        );
                        // An append straight away, the cut changed back.
                        stopped.import_like_fresh(&session(&LATER), first, &case);
                    }
                }
            }
        }
    }

    #[test]
    fn a_recut_stopped_before_its_overview_and_a_rebuild_at_an_unchanged_cut() {
        let source = session(&INDEXED);
        let mut recut = Rows::of(desired(&source, cut(4000)));
        let plan = recut.plan(&source, cut(200));
        for chunk in plan.write.iter().filter(|chunk| chunk.chunk_cut.is_some()) {
            recut.write(chunk);
        }
        recut.import_like_fresh(
            &session(&APPENDED),
            cut(200),
            "a recut stopped before its overview, then an append",
        );

        let (_, mut appended) = starting_states(cut(4000)).swap_remove(2);
        assert!(!appended.plan(&source, cut(4000)).retire.is_empty());
        appended.import_like_fresh(&source, cut(4000), "a forced rebuild at an unchanged cut");
    }

    #[test]
    fn a_continued_session_is_only_appended_to() {
        let at = cut(200);
        let indexed = Rows::of(desired(&session(&INDEXED), at));
        let plan = indexed
            .state()
            .plan_continued(&session(&APPENDED), "session", at);
        assert!(plan.retire.is_empty());
        assert!(!plan.write.is_empty());
        assert!(plan
            .write
            .iter()
            .all(|chunk| chunk.chunk_cut.is_some() && chunk.turn_start >= INDEXED.len() as i64));
    }
}
