use std::ops::Range;
use std::sync::Arc;

use anyhow::{Context as _, Result};
use chrono::Utc;
use gents_documents::memory_chunking::load_memory_cuts_in_txn;
use gents_protocol::document_query::{
    fields::{agent_message, agent_session, inference_call},
    Filter, Query, Selection,
};
use gents_protocol::output::rows::{
    output_segment_create_variables, transcript_message_create_variables,
};
use gents_protocol::output::{
    MessageBlock, MessagePublication, OutputOutcome, OutputSegment, OutputSource, OutputWriter,
    PayloadPresentation, PayloadRef, PresentedPayload, SegmentRun, SourceClose, StreamDeclaration,
    StreamPayload, TranscriptMessage,
};
use gents_protocol::session::{
    ExternalSessionProvenance, SessionObservation, SessionProvenance, SessionTitle,
    SessionTitleSource,
};
use gents_protocol::usage::{TokenUsage, UsageCompleteness};
use gents_session::session::{
    ensure_session_in_txn, stage_created_session_relationships_in_txn, NewAgentSession,
};
use gents_store::config_client::{
    transient_store_class_in, ConfigAccess, ConfigApplyTxn, ResourceRelationship,
    StoreTransientClass,
};
use rapidhash::{RapidHashMap, RapidHashSet};
use serde_json::{json, Value};
use sha2::{Digest as _, Sha256};

use super::chunking::{
    build_session_chunks, embed_chunks, load_active_chunk_state, supersede_chunk_docs,
    write_session_chunks_in_txn, ChunkIndexScope, PreparedChunk,
};
use super::types::{DiscoveredInferenceCall, DiscoveredSession, DiscoveredTurn, ExternalSource};
use super::watermark::{upsert_cursor_in_txn, CursorStatus, CursorWrite, StoredCursor, SyncAction};

const CREATE_AGENT_OUTPUT_SEGMENT_MUTATION: &str =
    "mutation($input: AgentOutputSegmentMutationInputArg!) { create_AgentOutputSegment(input: $input) { _docID } }";
const CREATE_AGENT_MESSAGE_BATCH_MUTATION: &str =
    "mutation($input: [AgentMessageMutationInputArg!]!) { create_AgentMessage(input: $input) { _docID } }";
const CREATE_INFERENCE_CALL_BATCH_MUTATION: &str =
    "mutation($input: [InferenceCallMutationInputArg!]!) { create_InferenceCall(input: $input) { _docID } }";

// One transaction writes at most this many records of each kind and at most
// this many bytes of each kind's request, so a session of any size is
// written as bounded transactions: each stays well inside the 60-second
// authorization its requests carry and the signing transport's message limit.
const UNIT_MAX_TURNS: usize = 256;
const UNIT_MAX_TURN_BYTES: usize = 512 * 1024;
const UNIT_MAX_NEW_CALLS: usize = 256;
const UNIT_MAX_CHUNKS: usize = 64;
const UNIT_MAX_CHUNK_BYTES: usize = 768 * 1024;
const UNIT_MAX_RECONCILED_CALLS: usize = 64;
const EMBEDDING_FLOAT_BYTES: usize = 12;

pub(crate) struct SessionApplyContext<'a> {
    pub access: &'a ConfigAccess,
    pub node_did: &'a str,
    pub agent_did: &'a str,
    pub agent_doc_id: &'a str,
    pub requester_did: Option<&'a str>,
    pub include_tool_outputs: bool,
    pub archive_imported: bool,
    pub share_with_archive_workers: bool,
}

#[derive(Default)]
pub(crate) struct SessionApplyOutcome {
    pub messages_written: usize,
    pub inference_calls_written: usize,
    pub chunks_indexed: usize,
}

impl SessionApplyOutcome {
    fn add(&mut self, other: Self) {
        self.messages_written += other.messages_written;
        self.inference_calls_written += other.inference_calls_written;
        self.chunks_indexed += other.chunks_indexed;
    }
}

struct TurnBatchTarget<'a> {
    node_did: &'a str,
    agent_did: &'a str,
    requester_did: Option<&'a str>,
    creator_did: &'a str,
    source: ExternalSource,
    native_id: &'a str,
    session_id: &'a str,
    session_doc_id: &'a str,
}

fn short_agent_tag(agent_did: &str) -> String {
    let digest = Sha256::digest(agent_did.as_bytes());
    let mut out = String::with_capacity(8);
    for byte in &digest[..4] {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn strip_generation_suffix(session_id: &str) -> &str {
    if let Some((base, suffix)) = session_id.rsplit_once(":v") {
        if !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()) {
            return base;
        }
    }
    session_id
}

async fn resolve_base_session_id_for_agent(
    ctx: &SessionApplyContext<'_>,
    base_session_id: &str,
) -> Result<String> {
    let node_did = ctx.node_did.to_owned();
    let sid = base_session_id.to_owned();
    let existing = ctx
        .access
        .transact_readonly("external_import.session_owner_check", |txn| {
            let node_did = node_did.clone();
            let sid = sid.clone();
            Box::pin(async move { find_session_in_txn(txn, &node_did, &sid).await })
        })
        .await?;
    if let Some(row) = existing {
        if row.agent_did.as_deref() != Some(ctx.agent_did) {
            return Ok(format!(
                "{base_session_id}:a:{}",
                short_agent_tag(ctx.agent_did)
            ));
        }
    }
    Ok(base_session_id.to_owned())
}

const SESSION_ATTEMPTS: u32 = 3;

// Sessions that lose a connection together rerun apart: the delay grows with
// the attempt and is spread by the session's own identity.
fn resume_backoff(session_id: &str, attempt: u32) -> std::time::Duration {
    let spread = session_id.bytes().fold(u64::from(attempt), |hash, byte| {
        hash.wrapping_mul(1_099_511_628_211)
            .wrapping_add(u64::from(byte))
    });
    std::time::Duration::from_millis(250 * u64::from(attempt) + spread % 250)
}

/// Runs [`apply_one_session`], and again from the start when it failed on a
/// loss that never reached a commit
/// ([`StoreTransientClass::TransientUncommitted`]: a signing connection that
/// reset, an authorization that expired before its transaction's turn). A
/// failure whose outcome is unknown is not rerun. Safe because every record a
/// session writes has a stable identity and is skipped when it exists, so a
/// rerun resumes where the failed attempt committed to, and an uncommitted
/// unit is written again. The counts cover every attempt.
pub(crate) async fn apply_one_session_resuming(
    ctx: &SessionApplyContext<'_>,
    session: Arc<DiscoveredSession>,
    cursor: Option<&StoredCursor>,
    action: SyncAction,
) -> Result<SessionApplyOutcome> {
    let mut written = SessionApplyOutcome::default();
    let mut attempt = 1;
    loop {
        match apply_one_session(ctx, Arc::clone(&session), cursor, action, &mut written).await {
            Ok(()) => return Ok(written),
            Err(error)
                if attempt < SESSION_ATTEMPTS
                    && transient_store_class_in(error.as_ref())
                        == StoreTransientClass::TransientUncommitted =>
            {
                tracing::warn!(
                    session = %session.session_id,
                    attempt,
                    error = %format!("{error:#}"),
                    "resuming an external session import after a loss before commit"
                );
                nuclei::time::sleep(resume_backoff(&session.session_id, attempt)).await;
                attempt += 1;
            }
            Err(error) => return Err(error),
        }
    }
}

pub(crate) async fn apply_one_session(
    ctx: &SessionApplyContext<'_>,
    session: Arc<DiscoveredSession>,
    cursor: Option<&StoredCursor>,
    action: SyncAction,
    written: &mut SessionApplyOutcome,
) -> Result<()> {
    if action == SyncAction::SkipUnchanged {
        return Ok(());
    }
    let session: &DiscoveredSession = &session;

    let now = Utc::now().to_rfc3339();
    let cursor_plan = CursorPlan {
        expected_generation: cursor.map(|c| c.generation),
        expected_offset: cursor.map(|c| c.last_byte_offset),
        target_generation: match action {
            SyncAction::ReindexNewGeneration => cursor.map_or(1, |c| c.generation + 1),
            _ => cursor.map_or(0, |c| c.generation),
        },
    };
    let (target_session_id, previous_session_id) = match action {
        SyncAction::ReindexNewGeneration => {
            let prev_id = cursor
                .and_then(|c| c.session_id.clone())
                .unwrap_or_else(|| session.session_id.clone());
            let base = strip_generation_suffix(&prev_id);
            let next_id = format!("{base}:v{}", cursor_plan.target_generation);
            (next_id, Some(prev_id))
        }
        SyncAction::AppendIncremental | SyncAction::ReindexInPlace => {
            let cur_id = match cursor.and_then(|c| c.session_id.clone()) {
                Some(id) => id,
                None => resolve_base_session_id_for_agent(ctx, &session.session_id).await?,
            };
            (cur_id, None)
        }
        SyncAction::ImportFull | SyncAction::SkipUnchanged => (
            resolve_base_session_id_for_agent(ctx, &session.session_id).await?,
            None,
        ),
    };

    let cut = ctx
        .access
        .transact_readonly("external_import.chunk_cut", |txn| {
            Box::pin(async move { load_memory_cuts_in_txn(txn, ctx.node_did).await })
        })
        .await?
        .session;
    let (mut previous_chunk_doc_ids, previous_inference_call_doc_ids) = if let Some(prev_sid) =
        previous_session_id.as_deref()
    {
        let chunks = load_active_chunk_state(ctx.access, ctx.node_did, prev_sid)
            .await?
            .active_doc_ids;
        let calls = load_active_inference_call_doc_ids(ctx.access, ctx.node_did, prev_sid).await?;
        (chunks, calls)
    } else {
        (Vec::new(), Vec::new())
    };

    if matches!(
        action,
        SyncAction::ImportFull | SyncAction::ReindexNewGeneration
    ) && previous_chunk_doc_ids.is_empty()
        && previous_inference_call_doc_ids.is_empty()
        && !session_exists(ctx, &target_session_id).await?
    {
        let chunks =
            build_session_chunks(session, &target_session_id, 0, &session.turns, true, cut);
        let embeddings = embed_chunks(&chunks).await?;
        let units = plan_units(
            &session.turns,
            &session.inference_calls,
            &chunks,
            &embeddings,
            UNIT_MAX_NEW_CALLS,
        );
        if import_new_session(
            ctx,
            session,
            &target_session_id,
            &units,
            &cursor_plan,
            &now,
            written,
        )
        .await?
        {
            return Ok(());
        }
    }

    let header = ctx
        .access
        .transact_signed_conflict_rebuild("external_import.session_header", |txn| {
            Box::pin(ensure_session_header_in_txn(
                txn,
                ctx,
                session,
                &target_session_id,
                &now,
            ))
        })
        .await?;

    let turns_to_write: Vec<DiscoveredTurn> = if header.created {
        session.turns.clone()
    } else {
        let existing_seqs =
            load_existing_sequences(ctx.access, ctx.node_did, &target_session_id).await?;
        match action {
            SyncAction::AppendIncremental => match existing_seqs.iter().copied().max() {
                Some(max) => session
                    .turns
                    .iter()
                    .filter(|turn| turn.sequence > max)
                    .cloned()
                    .collect(),
                None => session.turns.clone(),
            },
            _ => session
                .turns
                .iter()
                .filter(|turn| !existing_seqs.contains(&turn.sequence))
                .cloned()
                .collect(),
        }
    };

    let prepared_chunks: Vec<PreparedChunk> = if header.created {
        build_session_chunks(session, &target_session_id, 0, &session.turns, true, cut)
    } else {
        let chunk_state =
            load_active_chunk_state(ctx.access, ctx.node_did, &target_session_id).await?;
        let mut next_chunk_index = chunk_state.max_chunk_index.map_or(0, |max| max + 1);
        match action {
            SyncAction::AppendIncremental => {
                let plan = chunk_state.plan_append(&session.turns, cut);
                // Retired before the turn is written again: a loss between
                // the two leaves the turn unindexed, which a rerun reads.
                supersede_chunk_docs(ctx.access, &plan.superseded, &now).await?;
                let built = build_session_chunks(
                    session,
                    &target_session_id,
                    next_chunk_index,
                    &plan.turns,
                    !chunk_state.has_overview,
                    cut,
                );
                plan.without_stored_pieces(built, next_chunk_index)
            }
            _ => {
                let expected =
                    build_session_chunks(session, &target_session_id, 0, &session.turns, true, cut);
                let source_end = session
                    .turns
                    .iter()
                    .map(|turn| i64::from(turn.sequence))
                    .max();
                let recut = crate::session_index::policy::recut_import(
                    chunk_state.check_cut(cut),
                    chunk_state.max_turn_end <= source_end,
                );
                if recut {
                    previous_chunk_doc_ids.extend(chunk_state.replaced_doc_ids(&expected, cut));
                }
                chunk_state.chunks_to_write(expected, recut, cut, &mut next_chunk_index)
            }
        }
    };
    let embeddings = embed_chunks(&prepared_chunks).await?;

    let target = TurnBatchTarget {
        node_did: ctx.node_did,
        agent_did: ctx.agent_did,
        requester_did: header.requester_did.as_deref(),
        creator_did: &header.creator_did,
        source: session.source,
        native_id: &session.native_id,
        session_id: &target_session_id,
        session_doc_id: &header.doc_id,
    };
    for unit in plan_units(
        &turns_to_write,
        &session.inference_calls,
        &prepared_chunks,
        &embeddings,
        UNIT_MAX_RECONCILED_CALLS,
    )
    .iter()
    .filter(|unit| !unit.is_empty())
    {
        let target = &target;
        let now = &now;
        let unit_written = ctx
            .access
            .transact_signed_conflict_rebuild("external_import.session_unit", |txn| {
                Box::pin(write_unit_in_txn(
                    txn,
                    target,
                    &session.started_at,
                    unit,
                    CallWrite::Reconcile,
                    now,
                ))
            })
            .await?;
        written.add(unit_written);
    }

    let supersede_grok_summaries = session.source == ExternalSource::Grok
        && session
            .inference_calls
            .iter()
            .any(|call| !is_grok_summary_native_id(&call.native_call_id));
    if supersede_grok_summaries {
        let summary_doc_ids =
            load_active_grok_summary_call_doc_ids(ctx.access, ctx.node_did, &target_session_id)
                .await?;
        if !summary_doc_ids.is_empty() {
            supersede_inference_call_docs(ctx.access, &summary_doc_ids).await?;
        }
    }
    if !previous_chunk_doc_ids.is_empty() {
        supersede_chunk_docs(ctx.access, &previous_chunk_doc_ids, &now).await?;
    }
    if !previous_inference_call_doc_ids.is_empty() {
        supersede_inference_call_docs(ctx.access, &previous_inference_call_doc_ids).await?;
    }

    ctx.access
        .transact_signed_conflict_rebuild("external_import.session_cursor", |txn| {
            Box::pin(upsert_imported_cursor_in_txn(
                txn,
                ctx,
                session,
                &target_session_id,
                &cursor_plan,
                &now,
            ))
        })
        .await?;

    Ok(())
}

struct CursorPlan {
    expected_generation: Option<i64>,
    expected_offset: Option<i64>,
    target_generation: i64,
}

async fn upsert_imported_cursor_in_txn(
    txn: &ConfigApplyTxn<'_>,
    ctx: &SessionApplyContext<'_>,
    session: &DiscoveredSession,
    target_session_id: &str,
    plan: &CursorPlan,
    now: &str,
) -> Result<()> {
    let last_step = session
        .turns
        .last()
        .map(|turn| i64::from(turn.sequence))
        .unwrap_or(0);
    upsert_cursor_in_txn(
        txn,
        plan.expected_generation,
        plan.expected_offset,
        CursorWrite {
            cursor_key: &session.cursor_key,
            node_did: ctx.node_did,
            agent_did: ctx.agent_did,
            agent_doc_id: ctx.agent_doc_id,
            source: session.source.as_str(),
            source_path: &session.source_path,
            session_id: Some(target_session_id),
            last_mtime_ms: session.mtime_ms,
            last_byte_offset: session.byte_len,
            last_step_index: last_step,
            content_hash: &session.content_hash,
            include_tool_outputs: ctx.include_tool_outputs,
            generation: plan.target_generation,
            status: CursorStatus::Imported,
            skip_reason: None,
            imported_at: now,
        },
    )
    .await?;
    Ok(())
}

async fn session_exists(ctx: &SessionApplyContext<'_>, session_id: &str) -> Result<bool> {
    let node_did = ctx.node_did;
    Ok(ctx
        .access
        .transact_readonly("external_import.session_exists", |txn| {
            Box::pin(async move { find_session_in_txn(txn, node_did, session_id).await })
        })
        .await?
        .is_some())
}

/// The records of one transaction. Each list is bounded by count and by the
/// bytes it sends, so a session of any size is written as a sequence of
/// bounded transactions.
struct WriteUnit<'a> {
    turns: &'a [DiscoveredTurn],
    calls: &'a [DiscoveredInferenceCall],
    chunks: &'a [PreparedChunk],
    embeddings: &'a [Vec<f32>],
}

impl WriteUnit<'_> {
    fn is_empty(&self) -> bool {
        self.turns.is_empty() && self.calls.is_empty() && self.chunks.is_empty()
    }
}

#[derive(Clone, Copy)]
enum CallWrite {
    /// The session is new in this transaction, so no call exists yet.
    Create,
    /// Calls may exist already: create the missing and upgrade the improved.
    Reconcile,
}

fn bounded_ranges(
    sizes: impl Iterator<Item = usize>,
    max_len: usize,
    max_bytes: usize,
) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    let (mut start, mut len, mut bytes) = (0usize, 0usize, 0usize);
    for size in sizes {
        if len > 0 && (len == max_len || bytes + size > max_bytes) {
            ranges.push(start..start + len);
            start += len;
            len = 0;
            bytes = 0;
        }
        len += 1;
        bytes += size;
    }
    if len > 0 {
        ranges.push(start..start + len);
    }
    ranges
}

fn plan_units<'a>(
    turns: &'a [DiscoveredTurn],
    calls: &'a [DiscoveredInferenceCall],
    chunks: &'a [PreparedChunk],
    embeddings: &'a [Vec<f32>],
    calls_per_unit: usize,
) -> Vec<WriteUnit<'a>> {
    let turn_ranges = bounded_ranges(
        turns.iter().map(|turn| turn.text.len()),
        UNIT_MAX_TURNS,
        UNIT_MAX_TURN_BYTES,
    );
    let call_ranges = bounded_ranges(calls.iter().map(|_| 0), calls_per_unit, usize::MAX);
    let chunk_ranges = bounded_ranges(
        chunks
            .iter()
            .zip(embeddings)
            .map(|(chunk, vector)| chunk.text.len() + vector.len() * EMBEDDING_FLOAT_BYTES),
        UNIT_MAX_CHUNKS,
        UNIT_MAX_CHUNK_BYTES,
    );
    let count = turn_ranges
        .len()
        .max(call_ranges.len())
        .max(chunk_ranges.len())
        .max(1);
    (0..count)
        .map(|index| WriteUnit {
            turns: turn_ranges
                .get(index)
                .map_or(&[], |range| &turns[range.clone()]),
            calls: call_ranges
                .get(index)
                .map_or(&[], |range| &calls[range.clone()]),
            chunks: chunk_ranges
                .get(index)
                .map_or(&[], |range| &chunks[range.clone()]),
            embeddings: chunk_ranges
                .get(index)
                .map_or(&[], |range| &embeddings[range.clone()]),
        })
        .collect()
}

async fn write_unit_in_txn(
    txn: &ConfigApplyTxn<'_>,
    target: &TurnBatchTarget<'_>,
    started_at: &str,
    unit: &WriteUnit<'_>,
    calls: CallWrite,
    now: &str,
) -> Result<SessionApplyOutcome> {
    let messages_written = write_imported_turn_batch_in_txn(txn, target, unit.turns).await?;
    let inference_calls_written = match calls {
        CallWrite::Create => {
            write_imported_inference_call_batch_in_txn(txn, target, unit.calls, now).await?
        }
        CallWrite::Reconcile => {
            sync_imported_inference_call_batch_in_txn(txn, target, unit.calls, now).await?
        }
    };
    let chunk_scope = ChunkIndexScope {
        node_did: target.node_did,
        session_id: target.session_id,
        session_doc_id: target.session_doc_id,
        agent_did: target.agent_did,
        requester_did: target.requester_did,
        creator_did: target.creator_did,
        created_at: started_at,
    };
    let chunks_indexed =
        write_session_chunks_in_txn(txn, &chunk_scope, unit.chunks, unit.embeddings).await?;
    Ok(SessionApplyOutcome {
        messages_written,
        inference_calls_written,
        chunks_indexed,
    })
}

struct CreatedSession {
    doc_id: String,
    creator_did: String,
}

enum UnitStep {
    SessionExists,
    Written {
        created: Option<CreatedSession>,
        outcome: SessionApplyOutcome,
    },
}

/// Writes a session that does not exist yet as one transaction per unit. The
/// first creates the session and its access links, the last records the
/// cursor, so the cursor never claims a session that is not fully written.
/// Each committed unit is counted in `written` at once, so a failure later in
/// the session keeps the count of what is already stored; `false` when the
/// session turns out to exist already.
async fn import_new_session(
    ctx: &SessionApplyContext<'_>,
    session: &DiscoveredSession,
    target_session_id: &str,
    units: &[WriteUnit<'_>],
    cursor: &CursorPlan,
    now: &str,
    written: &mut SessionApplyOutcome,
) -> Result<bool> {
    let mut created: Option<CreatedSession> = None;
    for (index, unit) in units.iter().enumerate() {
        let last = index + 1 == units.len();
        let known = created.as_ref();
        let step = ctx
            .access
            .transact_signed_conflict_rebuild("external_import.session_unit", |txn| {
                Box::pin(async move {
                    let mut opened = None;
                    let header = match known {
                        Some(header) => header,
                        None => match create_session_header_in_txn(
                            txn,
                            ctx,
                            session,
                            target_session_id,
                            now,
                        )
                        .await?
                        {
                            Some(header) => &*opened.insert(header),
                            None => return Ok::<UnitStep, anyhow::Error>(UnitStep::SessionExists),
                        },
                    };
                    let target = TurnBatchTarget {
                        node_did: ctx.node_did,
                        agent_did: ctx.agent_did,
                        requester_did: ctx.requester_did,
                        creator_did: &header.creator_did,
                        source: session.source,
                        native_id: &session.native_id,
                        session_id: target_session_id,
                        session_doc_id: &header.doc_id,
                    };
                    let written = write_unit_in_txn(
                        txn,
                        &target,
                        &session.started_at,
                        unit,
                        CallWrite::Create,
                        now,
                    )
                    .await?;
                    if last {
                        upsert_imported_cursor_in_txn(
                            txn,
                            ctx,
                            session,
                            target_session_id,
                            cursor,
                            now,
                        )
                        .await?;
                    }
                    Ok(UnitStep::Written {
                        created: opened,
                        outcome: written,
                    })
                })
            })
            .await?;
        match step {
            UnitStep::SessionExists => return Ok(false),
            UnitStep::Written {
                created: opened,
                outcome: unit_written,
            } => {
                created = created.or(opened);
                written.add(unit_written);
            }
        }
    }
    Ok(true)
}

async fn create_session_header_in_txn(
    txn: &ConfigApplyTxn<'_>,
    ctx: &SessionApplyContext<'_>,
    session: &DiscoveredSession,
    target_session_id: &str,
    now: &str,
) -> Result<Option<CreatedSession>> {
    let creator_did = txn
        .actor_did()
        .context("external session import requires an explicit actor")?
        .to_owned();
    let provenance = build_session_provenance(session);
    let title = session.title.as_ref().map(|text| SessionTitle {
        text: text.clone(),
        source: SessionTitleSource::Generated,
    });
    let created = ensure_session_in_txn(
        txn,
        NewAgentSession {
            session_id: target_session_id,
            node_did: ctx.node_did,
            agent_did: ctx.agent_did,
            requester_did: ctx.requester_did,
            title,
            provenance: Some(provenance.clone()),
            created_at: &session.started_at,
        },
    )
    .await?;
    if !created {
        return Ok(None);
    }
    let doc_id = load_session_doc_id_in_txn(txn, ctx.node_did, target_session_id).await?;
    link_session_acp_in_txn(
        txn,
        ctx.agent_did,
        ctx.agent_doc_id,
        ctx.requester_did,
        &creator_did,
        &doc_id,
        link_archive(
            created,
            ctx.archive_imported,
            ctx.share_with_archive_workers,
        ),
    )
    .await?;
    update_session_metadata_in_txn(
        txn,
        &doc_id,
        session,
        &provenance,
        SessionHeaderMode::Created {
            archive_imported: ctx.archive_imported,
        },
        now,
    )
    .await?;
    Ok(Some(CreatedSession {
        doc_id,
        creator_did,
    }))
}

struct SessionHeader {
    doc_id: String,
    requester_did: Option<String>,
    creator_did: String,
    created: bool,
}

async fn ensure_session_header_in_txn(
    txn: &ConfigApplyTxn<'_>,
    ctx: &SessionApplyContext<'_>,
    session: &DiscoveredSession,
    target_session_id: &str,
    now: &str,
) -> Result<SessionHeader> {
    let creator_did = txn
        .actor_did()
        .context("external session import requires an explicit actor")?
        .to_owned();
    let provenance = build_session_provenance(session);
    let (doc_id, requester_did, created, header_mode) =
        if let Some(existing) = find_session_in_txn(txn, ctx.node_did, target_session_id).await? {
            let mode = if existing.preserve_live_state {
                SessionHeaderMode::ExistingLive {
                    existing_provenance: existing.provenance,
                }
            } else {
                SessionHeaderMode::ExistingHistorical
            };
            (existing.doc_id, existing.requester_did, false, mode)
        } else {
            let title = session.title.as_ref().map(|text| SessionTitle {
                text: text.clone(),
                source: SessionTitleSource::Generated,
            });
            let created = ensure_session_in_txn(
                txn,
                NewAgentSession {
                    session_id: target_session_id,
                    node_did: ctx.node_did,
                    agent_did: ctx.agent_did,
                    requester_did: ctx.requester_did,
                    title,
                    provenance: Some(provenance.clone()),
                    created_at: &session.started_at,
                },
            )
            .await?;
            let doc_id = load_session_doc_id_in_txn(txn, ctx.node_did, target_session_id).await?;
            if created {
                link_session_acp_in_txn(
                    txn,
                    ctx.agent_did,
                    ctx.agent_doc_id,
                    ctx.requester_did,
                    &creator_did,
                    &doc_id,
                    link_archive(
                        created,
                        ctx.archive_imported,
                        ctx.share_with_archive_workers,
                    ),
                )
                .await?;
            }
            let mode = if created {
                SessionHeaderMode::Created {
                    archive_imported: ctx.archive_imported,
                }
            } else {
                SessionHeaderMode::ExistingHistorical
            };
            (doc_id, ctx.requester_did.map(str::to_owned), created, mode)
        };

    update_session_metadata_in_txn(txn, &doc_id, session, &provenance, header_mode, now).await?;

    Ok(SessionHeader {
        doc_id,
        requester_did,
        creator_did,
        created,
    })
}

pub(crate) async fn record_errored_cursor(
    ctx: &SessionApplyContext<'_>,
    session: &DiscoveredSession,
    cursor: Option<&StoredCursor>,
    error_detail: &str,
) {
    let now = Utc::now().to_rfc3339();
    let cursor_key = session.cursor_key.clone();
    let node_did = ctx.node_did.to_owned();
    let agent_did = ctx.agent_did.to_owned();
    let agent_doc_id = ctx.agent_doc_id.to_owned();
    let source = session.source.as_str();
    let source_path = session.source_path.clone();
    let session_id = cursor
        .and_then(|c| c.session_id.clone())
        .unwrap_or_else(|| session.session_id.clone());
    let generation = cursor.map_or(0, |c| c.generation);
    let last_offset = cursor.map_or(0, |c| c.last_byte_offset);
    let last_step = cursor.map_or(0, |c| c.last_step_index);
    let content_hash = cursor
        .and_then(|c| c.content_hash.clone())
        .unwrap_or_default();
    let include_tool_outputs = ctx.include_tool_outputs;
    let reason = super::adapters::truncate_chars(error_detail, 240);

    if let Err(err) = ctx
        .access
        .transact_signed_conflict_rebuild("external_import.session_cursor_error", |txn| {
            let cursor_key = cursor_key.clone();
            let node_did = node_did.clone();
            let agent_did = agent_did.clone();
            let agent_doc_id = agent_doc_id.clone();
            let source_path = source_path.clone();
            let session_id = session_id.clone();
            let content_hash = content_hash.clone();
            let reason = reason.clone();
            let now = now.clone();
            Box::pin(async move {
                upsert_cursor_in_txn(
                    txn,
                    None,
                    None,
                    CursorWrite {
                        cursor_key: &cursor_key,
                        node_did: &node_did,
                        agent_did: &agent_did,
                        agent_doc_id: &agent_doc_id,
                        source,
                        source_path: &source_path,
                        session_id: Some(&session_id),
                        last_mtime_ms: 0,
                        last_byte_offset: last_offset,
                        last_step_index: last_step,
                        content_hash: &content_hash,
                        include_tool_outputs,
                        generation,
                        status: CursorStatus::Errored,
                        skip_reason: Some(&reason),
                        imported_at: &now,
                    },
                )
                .await
            })
        })
        .await
    {
        tracing::warn!(%err, cursor_key, "failed to record errored external import cursor");
    }
}

fn build_session_provenance(session: &DiscoveredSession) -> SessionProvenance {
    SessionProvenance {
        external_import: Some(ExternalSessionProvenance {
            source: session.source.as_str().to_owned(),
            native_id: session.native_id.clone(),
            project_path: session.project_path.clone(),
            repo_name: session.repo_name.clone(),
            git_branch: session.git_branch.clone(),
            parent_native_id: session.parent_native_id.clone(),
            models: session.models.clone(),
            reasoning_effort: session.reasoning_effort.clone(),
            service_tier: session.service_tier.clone(),
            approval_policy: session.approval_policy.clone(),
            sandbox_mode: session.sandbox_mode.clone(),
            cli_version: session.cli_version.clone(),
            originator: session.originator.clone(),
            files_touched: session.files_touched.clone(),
            source_path: Some(session.source_path.clone()),
            content_hash: Some(session.content_hash.clone()),
        }),
        ..Default::default()
    }
}

struct ExistingSessionRow {
    doc_id: String,
    requester_did: Option<String>,
    agent_did: Option<String>,
    preserve_live_state: bool,
    provenance: Option<Value>,
}

enum SessionHeaderMode {
    Created { archive_imported: bool },
    ExistingHistorical,
    ExistingLive { existing_provenance: Option<Value> },
}

async fn find_session_in_txn(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    session_id: &str,
) -> Result<Option<ExistingSessionRow>> {
    let rendered = Query::select(Selection::owned(
        "_docID requester_did agent_did closed_at observation provenance",
    ))
    .filter(
        Filter::eq(agent_session::NODE_DID, node_did)
            .and(Filter::eq(agent_session::SESSION_ID, session_id)),
    )
    .limit(1)
    .render();
    let response = txn
        .execute_with_variables(&rendered.document, &rendered.variables)
        .await?;
    let Some(row) = response.pointer("/data/AgentSession/0") else {
        return Ok(None);
    };
    let Some(doc_id) = row.get("_docID").and_then(Value::as_str) else {
        return Ok(None);
    };
    let requester_did = row
        .get("requester_did")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    let agent_did = row
        .get("agent_did")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    let is_open = row
        .get("closed_at")
        .is_none_or(|v| v.is_null() || v.as_str().is_some_and(str::is_empty));
    let has_native_request = row
        .pointer("/observation/latest_request/request_id")
        .and_then(Value::as_str)
        .is_some_and(|id| !id.is_empty());
    let provenance = row.get("provenance").filter(|v| v.is_object()).cloned();
    Ok(Some(ExistingSessionRow {
        doc_id: doc_id.to_owned(),
        requester_did,
        agent_did,
        preserve_live_state: is_open || has_native_request,
        provenance,
    }))
}

async fn load_session_doc_id_in_txn(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    session_id: &str,
) -> Result<String> {
    let rendered = Query::select(Selection::owned("_docID"))
        .filter(
            Filter::eq(agent_session::NODE_DID, node_did)
                .and(Filter::eq(agent_session::SESSION_ID, session_id)),
        )
        .limit(1)
        .render();
    let response = txn
        .execute_with_variables(&rendered.document, &rendered.variables)
        .await?;
    response
        .pointer("/data/AgentSession/0/_docID")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .with_context(|| format!("AgentSession {session_id} missing after ensure"))
}

fn link_archive(created: bool, archive_imported: bool, share_with_archive_workers: bool) -> bool {
    created && archive_imported && share_with_archive_workers
}

async fn link_session_acp_in_txn(
    txn: &ConfigApplyTxn<'_>,
    agent_did: &str,
    agent_doc_id: &str,
    requester_did: Option<&str>,
    creator_did: &str,
    session_doc_id: &str,
    archive: bool,
) -> Result<()> {
    let agent_did_parsed = identity::Did::new(agent_did)?;
    if archive {
        txn.add_entity_set_relationship(
            "AgentSession",
            session_doc_id,
            "archive",
            "agents",
            agent_doc_id,
            "archive_worker",
        )
        .await?;
    }
    stage_created_session_relationships_in_txn(
        txn,
        session_doc_id,
        agent_doc_id,
        &agent_did_parsed,
    )
    .await?;
    if let Some(requester) = requester_did {
        if requester != creator_did && requester != agent_did {
            let requester_parsed = identity::Did::new(requester)?;
            txn.add_actor_relationship("AgentSession", session_doc_id, "reader", &requester_parsed)
                .await?;
        }
    }
    Ok(())
}

async fn update_session_metadata_in_txn(
    txn: &ConfigApplyTxn<'_>,
    session_doc_id: &str,
    session: &DiscoveredSession,
    provenance: &SessionProvenance,
    mode: SessionHeaderMode,
    now: &str,
) -> Result<()> {
    let merged_provenance = match &mode {
        SessionHeaderMode::ExistingLive {
            existing_provenance: Some(Value::Object(existing)),
        } => {
            let mut merged = existing.clone();
            if let Some(ext) = json!(provenance).get("external_import").cloned() {
                merged.insert("external_import".to_owned(), ext);
            }
            Value::Object(merged)
        }
        _ => json!(provenance),
    };
    let mut input = json!({ "provenance": merged_provenance });
    if !matches!(mode, SessionHeaderMode::ExistingLive { .. }) {
        let preview = session
            .turns
            .iter()
            .find(|turn| turn.role == gents_protocol::output::MessageRole::User)
            .map(|turn| super::adapters::truncate_chars(&turn.text, 200));
        let reply_preview = session
            .turns
            .iter()
            .rev()
            .find(|turn| turn.role == gents_protocol::output::MessageRole::Assistant)
            .map(|turn| super::adapters::truncate_chars(&turn.text, 200));
        let observation = SessionObservation {
            last_activity_at: session.ended_at.clone(),
            preview,
            reply_preview,
            latest_request: None,
        };
        input["closed_at"] = json!(session.ended_at);
        input["observation"] = json!(observation);
    }
    if let SessionHeaderMode::Created { archive_imported } = mode {
        let mut tags = vec![
            "imported".to_owned(),
            format!("source:{}", session.source.as_str()),
        ];
        if let Some(repo) = session.repo_name.as_deref() {
            tags.push(format!("project:{repo}"));
        }
        for model in session.models.iter().take(3) {
            tags.push(format!("model:{model}"));
        }
        input["tags"] = json!(tags);
        if archive_imported {
            input["archived_at"] = json!(now);
            input["archive_revision"] = json!(1);
        }
    }
    let mutation = format!(
        "mutation($input: AgentSessionMutationInputArg!) {{ update_AgentSession(docID: \"{}\", input: $input) {{ _docID }} }}",
        gents_store::graphql::escape_graphql_string(session_doc_id)
    );
    txn.execute_client_signed_update(
        &mutation,
        &json!({ "input": input }),
        gents_protocol::schemas::AGENT_SESSION,
    )
    .await?;
    Ok(())
}

async fn write_imported_turn_batch_in_txn(
    txn: &ConfigApplyTxn<'_>,
    target: &TurnBatchTarget<'_>,
    batch: &[DiscoveredTurn],
) -> Result<usize> {
    if batch.is_empty() {
        return Ok(0);
    }
    let first_seq = batch[0].sequence;
    let last_seq = batch[batch.len() - 1].sequence;
    let batch_source_key = format!(
        "ext:{}:{}:batch-{first_seq}-{last_seq}",
        target.source.as_str(),
        target.native_id,
    );
    let request_coord = format!("import:{}", target.session_id);
    let total_bytes: usize = batch.iter().map(|turn| turn.text.len()).sum();
    let mut payload = String::with_capacity(total_bytes);
    let mut runs = Vec::with_capacity(batch.len());
    let mut stream_bytes = Vec::with_capacity(batch.len());

    for (idx, turn) in batch.iter().enumerate() {
        let stream = u32::try_from(idx).context("turn batch stream overflow")?;
        let byte_len = u32::try_from(turn.text.len()).unwrap_or(u32::MAX);
        payload.push_str(&turn.text);
        runs.push(SegmentRun {
            stream,
            bytes: byte_len,
            declaration: Some(StreamDeclaration {
                block_index: stream,
                part_index: 0,
                payload: StreamPayload::Text,
            }),
        });
        stream_bytes.push(u64::from(byte_len));
    }

    let segment = OutputSegment {
        node_did: target.node_did.to_owned(),
        requester_did: target.requester_did.map(str::to_owned),
        session_id: target.session_id.to_owned(),
        request_doc_id: request_coord.clone(),
        source: OutputSource::Authored {
            key: batch_source_key,
        },
        writer: OutputWriter::RequestExecution {
            execution_generation: request_coord,
        },
        ordinal: Some(0),
        runs,
        stream_bytes_after: None,
        payload,
        close: Some(SourceClose::Closed {
            outcome: OutputOutcome::Complete,
            segments: 1,
            stream_bytes,
        }),
        created_at: batch[0].created_at.clone(),
    };
    let mut segment_vars = output_segment_create_variables(&segment)?;
    if let Some(input) = segment_vars.get_mut("input").and_then(Value::as_object_mut) {
        input.insert("_filed_underID".to_owned(), json!(target.session_doc_id));
        input.insert("session_doc_id".to_owned(), json!(target.session_doc_id));
        input.insert("agent_did".to_owned(), json!(target.agent_did));
        input.insert("creator_did".to_owned(), json!(target.creator_did));
        input.insert("parent_linked".to_owned(), json!(true));
    }
    let seg_resp = txn
        .execute_client_signed_create(
            CREATE_AGENT_OUTPUT_SEGMENT_MUTATION,
            &segment_vars,
            gents_protocol::schemas::AGENT_OUTPUT_SEGMENT,
        )
        .await
        .context("creating imported AgentOutputSegment batch")?;
    let segment_doc_id = gents_store::graphql::created_doc_id(&seg_resp, "AgentOutputSegment")?;

    let mut msg_inputs = Vec::with_capacity(batch.len());
    for (idx, turn) in batch.iter().enumerate() {
        let stream = u32::try_from(idx).context("turn batch stream overflow")?;
        let message_key = format!(
            "ext:{}:{}:{}",
            target.source.as_str(),
            target.session_id,
            turn.sequence
        );
        let reference = PayloadRef {
            close_doc_id: segment_doc_id.clone(),
            stream,
        };
        let message = TranscriptMessage {
            node_did: target.node_did.to_owned(),
            requester_did: target.requester_did.map(str::to_owned),
            session_id: target.session_id.to_owned(),
            request_doc_id: None,
            message_key,
            sequence: turn.sequence,
            role: turn.role,
            publication: MessagePublication::ExternalImport {
                source: target.source.as_str().to_owned(),
                native_id: target.native_id.to_owned(),
            },
            outcome: OutputOutcome::Complete,
            native_id: match turn.role {
                gents_protocol::output::MessageRole::Assistant => Some(turn.native_id.clone()),
                _ => None,
            },
            native_request_id: None,
            blocks: vec![MessageBlock::Text {
                text: PresentedPayload {
                    output: reference,
                    presentation: PayloadPresentation::Full,
                },
            }],
            created_at: turn.created_at.clone(),
        };
        let mut vars = transcript_message_create_variables(&message)?;
        if let Some(input) = vars.get_mut("input").and_then(Value::as_object_mut) {
            input.insert("_filed_underID".to_owned(), json!(target.session_doc_id));
            input.insert("session_doc_id".to_owned(), json!(target.session_doc_id));
            input.insert("agent_did".to_owned(), json!(target.agent_did));
            input.insert("creator_did".to_owned(), json!(target.creator_did));
            input.insert("parent_linked".to_owned(), json!(true));
        }
        msg_inputs.push(
            vars.get("input")
                .cloned()
                .context("transcript message input missing")?,
        );
    }

    let msg_doc_ids = txn
        .execute_client_signed_create_batch(
            CREATE_AGENT_MESSAGE_BATCH_MUTATION,
            msg_inputs,
            gents_protocol::schemas::AGENT_MESSAGE,
        )
        .await
        .context("creating imported AgentMessage batch")?;

    let mut links = Vec::with_capacity(1 + msg_doc_ids.len());
    links.push(ResourceRelationship {
        collection: "AgentOutputSegment",
        doc_id: &segment_doc_id,
        relation: "parent",
        target_resource: "sessions",
        target_doc_id: target.session_doc_id,
    });
    for doc_id in &msg_doc_ids {
        links.push(ResourceRelationship {
            collection: "AgentMessage",
            doc_id,
            relation: "parent",
            target_resource: "sessions",
            target_doc_id: target.session_doc_id,
        });
    }
    txn.add_resource_relationships(&links).await?;
    Ok(msg_doc_ids.len())
}

fn is_grok_summary_native_id(native_call_id: &str) -> bool {
    native_call_id == "summary" || native_call_id.starts_with("summary-")
}

fn is_grok_summary_call_id(session_id: &str, call_id: &str) -> bool {
    let exact = format!("ext:grok:{session_id}:summary");
    let prefix = format!("ext:grok:{session_id}:summary-");
    call_id == exact || call_id.starts_with(&prefix)
}

fn imported_inference_call_id(
    source: ExternalSource,
    session_id: &str,
    native_call_id: &str,
) -> String {
    format!("ext:{}:{session_id}:{native_call_id}", source.as_str())
}

fn completeness_rank(c: UsageCompleteness) -> u8 {
    match c {
        UsageCompleteness::Missing => 0,
        UsageCompleteness::Partial => 1,
        UsageCompleteness::Complete => 2,
    }
}

fn max_u64_opt(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.max(y)),
        (Some(x), None) => Some(x),
        (None, Some(y)) => Some(y),
        (None, None) => None,
    }
}

fn insert_usage_fields(obj: &mut serde_json::Map<String, Value>, stored: TokenUsage) {
    if let Some(v) = stored.input_tokens.and_then(|v| i64::try_from(v).ok()) {
        obj.insert("prompt_tokens".to_owned(), json!(v));
    }
    if let Some(v) = stored.output_tokens.and_then(|v| i64::try_from(v).ok()) {
        obj.insert("completion_tokens".to_owned(), json!(v));
    }
    if let Some(v) = stored
        .cached_input_tokens
        .and_then(|v| i64::try_from(v).ok())
    {
        obj.insert("cached_input_tokens".to_owned(), json!(v));
    }
    if let Some(v) = stored
        .cache_creation_input_tokens
        .and_then(|v| i64::try_from(v).ok())
    {
        obj.insert("cache_creation_input_tokens".to_owned(), json!(v));
    }
    if let Some(v) = stored
        .reasoning_output_tokens
        .and_then(|v| i64::try_from(v).ok())
    {
        obj.insert("reasoning_output_tokens".to_owned(), json!(v));
    }
    if let Some(v) = stored
        .provider_total_tokens
        .and_then(|v| i64::try_from(v).ok())
    {
        obj.insert("provider_total_tokens".to_owned(), json!(v));
    }
    obj.insert(
        "usage_completeness".to_owned(),
        json!(stored.completeness()),
    );
}

async fn write_imported_inference_call_batch_in_txn(
    txn: &ConfigApplyTxn<'_>,
    target: &TurnBatchTarget<'_>,
    batch: &[DiscoveredInferenceCall],
    fallback_ts: &str,
) -> Result<usize> {
    if batch.is_empty() {
        return Ok(0);
    }
    let request_coord = format!("import:{}", target.session_id);
    let backend_id = format!("external:{}", target.source.as_str());
    let mut call_inputs = Vec::with_capacity(batch.len());
    for call in batch {
        let stored = call.usage.for_storage();
        let ts = if call.timestamp.is_empty() {
            fallback_ts
        } else {
            &call.timestamp
        };
        let mut obj = serde_json::Map::new();
        obj.insert("_filed_underID".to_owned(), json!(target.session_doc_id));
        obj.insert(
            "call_id".to_owned(),
            json!(imported_inference_call_id(
                target.source,
                target.session_id,
                &call.native_call_id,
            )),
        );
        obj.insert("request_id".to_owned(), json!(&request_coord));
        obj.insert("request_doc_id".to_owned(), json!(&request_coord));
        obj.insert("session_id".to_owned(), json!(target.session_id));
        if let Some(model) = call.model_name.as_deref() {
            obj.insert("model_name".to_owned(), json!(model));
        }
        obj.insert("call_seq".to_owned(), json!(i64::from(call.call_seq)));
        obj.insert("backend_id".to_owned(), json!(&backend_id));
        obj.insert("agent_did".to_owned(), json!(target.agent_did));
        obj.insert("node_did".to_owned(), json!(target.node_did));
        obj.insert("call_kind".to_owned(), json!("inference"));
        obj.insert("attempt".to_owned(), json!(1));
        obj.insert("call_state".to_owned(), json!("completed"));
        obj.insert("queued_at".to_owned(), json!(ts));
        obj.insert("started_at".to_owned(), json!(ts));
        obj.insert("ended_at".to_owned(), json!(ts));
        insert_usage_fields(&mut obj, stored);
        call_inputs.push(Value::Object(obj));
    }

    let doc_ids = txn
        .execute_client_signed_create_batch(
            CREATE_INFERENCE_CALL_BATCH_MUTATION,
            call_inputs,
            gents_protocol::schemas::INFERENCE_CALL,
        )
        .await
        .context("creating imported InferenceCall batch")?;

    let links: Vec<ResourceRelationship<'_>> = doc_ids
        .iter()
        .map(|doc_id| ResourceRelationship {
            collection: "InferenceCall",
            doc_id,
            relation: "parent",
            target_resource: "sessions",
            target_doc_id: target.session_doc_id,
        })
        .collect();
    txn.add_resource_relationships(&links).await?;
    Ok(doc_ids.len())
}

struct ExistingInferenceCallRow {
    doc_id: String,
    call_state: String,
    usage: TokenUsage,
}

async fn load_existing_inference_calls_by_ids_in_txn(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    call_ids: &[String],
) -> Result<RapidHashMap<String, ExistingInferenceCallRow>> {
    if call_ids.is_empty() {
        return Ok(RapidHashMap::default());
    }
    let rendered = Query::select(Selection::owned(
        "_docID call_id call_state prompt_tokens completion_tokens \
         cached_input_tokens cache_creation_input_tokens reasoning_output_tokens \
         provider_total_tokens usage_completeness",
    ))
    .filter(Filter::all([
        Filter::eq(inference_call::NODE_DID, node_did),
        Filter::any_of(inference_call::CALL_ID, call_ids.iter().map(String::as_str)),
    ]))
    .render();
    let response = txn
        .execute_with_variables(&rendered.document, &rendered.variables)
        .await?;
    let mut map = RapidHashMap::default();
    let rows = response
        .pointer("/data/InferenceCall")
        .and_then(Value::as_array)
        .into_iter()
        .flatten();
    for row in rows {
        let Some(doc_id) = row.get("_docID").and_then(Value::as_str) else {
            continue;
        };
        let Some(call_id) = row.get("call_id").and_then(Value::as_str) else {
            continue;
        };
        let call_state = row
            .get("call_state")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let u64_col = |k: &str| row.get(k).and_then(Value::as_u64);
        let completeness = row
            .get("usage_completeness")
            .and_then(|v| serde_json::from_value::<UsageCompleteness>(v.clone()).ok())
            .unwrap_or(UsageCompleteness::Missing);
        let usage = TokenUsage {
            input_tokens: u64_col("prompt_tokens"),
            output_tokens: u64_col("completion_tokens"),
            cached_input_tokens: u64_col("cached_input_tokens"),
            cache_creation_input_tokens: u64_col("cache_creation_input_tokens"),
            reasoning_output_tokens: u64_col("reasoning_output_tokens"),
            provider_total_tokens: u64_col("provider_total_tokens"),
            final_response: completeness == UsageCompleteness::Complete,
        };
        map.insert(
            call_id.to_owned(),
            ExistingInferenceCallRow {
                doc_id: doc_id.to_owned(),
                call_state,
                usage,
            },
        );
    }
    Ok(map)
}

fn build_upgraded_call_input(
    existing: &ExistingInferenceCallRow,
    incoming: &DiscoveredInferenceCall,
) -> Option<Value> {
    if existing.call_state == "superseded" {
        return None;
    }
    let inc = incoming.usage.for_storage();
    let merged = TokenUsage {
        input_tokens: max_u64_opt(existing.usage.input_tokens, inc.input_tokens),
        output_tokens: max_u64_opt(existing.usage.output_tokens, inc.output_tokens),
        cached_input_tokens: max_u64_opt(
            existing.usage.cached_input_tokens,
            inc.cached_input_tokens,
        ),
        cache_creation_input_tokens: max_u64_opt(
            existing.usage.cache_creation_input_tokens,
            inc.cache_creation_input_tokens,
        ),
        reasoning_output_tokens: max_u64_opt(
            existing.usage.reasoning_output_tokens,
            inc.reasoning_output_tokens,
        ),
        provider_total_tokens: max_u64_opt(
            existing.usage.provider_total_tokens,
            inc.provider_total_tokens,
        ),
        final_response: existing.usage.final_response || inc.final_response,
    }
    .for_storage();
    let usage_improved = merged.input_tokens != existing.usage.input_tokens
        || merged.output_tokens != existing.usage.output_tokens
        || merged.cached_input_tokens != existing.usage.cached_input_tokens
        || merged.cache_creation_input_tokens != existing.usage.cache_creation_input_tokens
        || merged.reasoning_output_tokens != existing.usage.reasoning_output_tokens
        || merged.provider_total_tokens != existing.usage.provider_total_tokens
        || completeness_rank(merged.completeness())
            > completeness_rank(existing.usage.completeness());
    if !usage_improved {
        return None;
    }
    let mut obj = serde_json::Map::new();
    insert_usage_fields(&mut obj, merged);
    if existing.usage.cached_input_tokens.is_some() && merged.cached_input_tokens.is_none() {
        obj.insert("cached_input_tokens".to_owned(), Value::Null);
    }
    if existing.usage.cache_creation_input_tokens.is_some()
        && merged.cache_creation_input_tokens.is_none()
    {
        obj.insert("cache_creation_input_tokens".to_owned(), Value::Null);
    }
    if existing.usage.reasoning_output_tokens.is_some() && merged.reasoning_output_tokens.is_none()
    {
        obj.insert("reasoning_output_tokens".to_owned(), Value::Null);
    }
    if !incoming.timestamp.is_empty() {
        obj.insert("ended_at".to_owned(), json!(&incoming.timestamp));
    }
    Some(Value::Object(obj))
}

async fn sync_imported_inference_call_batch_in_txn(
    txn: &ConfigApplyTxn<'_>,
    target: &TurnBatchTarget<'_>,
    batch: &[DiscoveredInferenceCall],
    fallback_ts: &str,
) -> Result<usize> {
    if batch.is_empty() {
        return Ok(0);
    }
    let batch_call_ids: Vec<String> = batch
        .iter()
        .map(|call| {
            imported_inference_call_id(target.source, target.session_id, &call.native_call_id)
        })
        .collect();
    let existing =
        load_existing_inference_calls_by_ids_in_txn(txn, target.node_did, &batch_call_ids).await?;
    let mut to_create = Vec::new();
    let mut updated = 0usize;
    for (call, call_id) in batch.iter().zip(&batch_call_ids) {
        match existing.get(call_id) {
            None => to_create.push(call.clone()),
            Some(row) => {
                if let Some(input) = build_upgraded_call_input(row, call) {
                    let mutation = format!(
                        "mutation($input: InferenceCallMutationInputArg!) {{ update_InferenceCall(docID: \"{}\", input: $input) {{ _docID }} }}",
                        gents_store::graphql::escape_graphql_string(&row.doc_id)
                    );
                    txn.execute_client_signed_update(
                        &mutation,
                        &json!({ "input": input }),
                        gents_protocol::schemas::INFERENCE_CALL,
                    )
                    .await?;
                    updated += 1;
                }
            }
        }
    }
    let created =
        write_imported_inference_call_batch_in_txn(txn, target, &to_create, fallback_ts).await?;
    Ok(created + updated)
}

async fn load_active_grok_summary_call_doc_ids(
    access: &ConfigAccess,
    node_did: &str,
    session_id: &str,
) -> Result<Vec<String>> {
    let import_coord = format!("import:{session_id}");
    let rendered = Query::select(Selection::owned("_docID call_id call_state"))
        .filter(Filter::all([
            Filter::eq(inference_call::NODE_DID, node_did),
            Filter::eq(inference_call::REQUEST_DOC_ID, import_coord.as_str()),
            gents_protocol::document_query::filed_under_session(node_did, session_id),
        ]))
        .render();
    let response = access
        .transact_readonly("external_import.active_grok_summary_calls", |txn| {
            let rendered = rendered.clone();
            Box::pin(async move {
                txn.execute_with_variables(&rendered.document, &rendered.variables)
                    .await
            })
        })
        .await?;
    Ok(response
        .pointer("/data/InferenceCall")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|row| row.get("call_state").and_then(Value::as_str) != Some("superseded"))
        .filter(|row| {
            row.get("call_id")
                .and_then(Value::as_str)
                .is_some_and(|cid| is_grok_summary_call_id(session_id, cid))
        })
        .filter_map(|row| row.get("_docID").and_then(Value::as_str))
        .map(str::to_owned)
        .collect())
}

async fn load_active_inference_call_doc_ids(
    access: &ConfigAccess,
    node_did: &str,
    session_id: &str,
) -> Result<Vec<String>> {
    let import_coord = format!("import:{session_id}");
    let rendered = Query::select(Selection::owned("_docID call_state"))
        .filter(Filter::all([
            Filter::eq(inference_call::NODE_DID, node_did),
            Filter::eq(inference_call::REQUEST_DOC_ID, import_coord.as_str()),
            gents_protocol::document_query::filed_under_session(node_did, session_id),
        ]))
        .render();
    let response = access
        .transact_readonly("external_import.active_inference_calls", |txn| {
            let rendered = rendered.clone();
            Box::pin(async move {
                txn.execute_with_variables(&rendered.document, &rendered.variables)
                    .await
            })
        })
        .await?;
    Ok(response
        .pointer("/data/InferenceCall")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|row| row.get("call_state").and_then(Value::as_str) != Some("superseded"))
        .filter_map(|row| row.get("_docID").and_then(Value::as_str))
        .map(str::to_owned)
        .collect())
}

async fn supersede_inference_call_docs(access: &ConfigAccess, doc_ids: &[String]) -> Result<()> {
    if doc_ids.is_empty() {
        return Ok(());
    }
    for batch in doc_ids.chunks(40) {
        let batch_owned = batch.to_vec();
        access
            .transact_signed_conflict_rebuild("external_import.supersede_inference_calls", |txn| {
                let ids = batch_owned.clone();
                Box::pin(async move {
                    for doc_id in &ids {
                        let mutation = format!(
                            "mutation($input: InferenceCallMutationInputArg!) {{ update_InferenceCall(docID: \"{}\", input: $input) {{ _docID }} }}",
                            gents_store::graphql::escape_graphql_string(doc_id)
                        );
                        txn.execute_client_signed_update(
                            &mutation,
                            &json!({ "input": { "call_state": "superseded" } }),
                            gents_protocol::schemas::INFERENCE_CALL,
                        )
                        .await?;
                    }
                    Ok::<(), anyhow::Error>(())
                })
            })
            .await?;
    }
    Ok(())
}

async fn load_existing_sequences(
    access: &ConfigAccess,
    node_did: &str,
    session_id: &str,
) -> Result<RapidHashSet<u32>> {
    let rendered = Query::select(Selection::owned("sequence"))
        .filter(Filter::all([
            Filter::eq(agent_message::NODE_DID, node_did),
            Filter::eq(agent_message::SESSION_ID, session_id),
            gents_protocol::document_query::filed_under_session(node_did, session_id),
        ]))
        .render();
    let response = access
        .transact_readonly("external_import.existing_sequences", |txn| {
            let rendered = rendered.clone();
            Box::pin(async move {
                txn.execute_with_variables(&rendered.document, &rendered.variables)
                    .await
            })
        })
        .await?;
    Ok(decode_sequences(&response))
}

fn decode_sequences(response: &Value) -> RapidHashSet<u32> {
    response
        .pointer("/data/AgentMessage")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|row| row.get("sequence").and_then(Value::as_u64))
        .filter_map(|seq| u32::try_from(seq).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::external_import::chunking::{ActiveChunkState, CutChunk};
    use gents_protocol::output::reconstruction::{reconstruct_message, ObservedSegment};
    use gents_protocol::output::MessageRole;

    #[test]
    fn imported_archive_scope_matches_lean() {
        use gents_lean_vocab::families::tools_external_import_link_archive as fam;
        fam::replay(|input: &fam::Input| {
            link_archive(
                input.created,
                input.archive_imported,
                input.share_with_archive_workers,
            )
        });
    }

    #[test]
    fn external_import_reference_scope_matches_lean_model() {
        use gents_lean_vocab::families::tools_external_import_external_import_reference_allowed as fam;
        fam::replay(|input: &fam::Input| {
            let message = TranscriptMessage {
                node_did: "did:key:node-a".to_owned(),
                requester_did: Some("did:key:user-a".to_owned()),
                session_id: "ext:claude:sess-1".to_owned(),
                request_doc_id: None,
                message_key: "ext:claude:ext:claude:sess-1:0".to_owned(),
                sequence: 0,
                role: MessageRole::User,
                publication: MessagePublication::ExternalImport {
                    source: "claude".to_owned(),
                    native_id: "sess-1".to_owned(),
                },
                outcome: OutputOutcome::Complete,
                native_id: None,
                native_request_id: None,
                blocks: vec![MessageBlock::Text {
                    text: PresentedPayload {
                        output: PayloadRef {
                            close_doc_id: "seg-1".to_owned(),
                            stream: 0,
                        },
                        presentation: PayloadPresentation::Full,
                    },
                }],
                created_at: "2026-11-01T10:00:00Z".to_owned(),
            };
            let source = if !input.not_auxiliary {
                OutputSource::ToolEffectArguments {
                    tool_call_doc_id: "tc-1".to_owned(),
                }
            } else if input.authored_source_matches {
                OutputSource::Authored {
                    key: "ext:claude:sess-1:batch-0-0".to_owned(),
                }
            } else {
                OutputSource::Authored {
                    key: "ext:codex:other:batch-0-0".to_owned(),
                }
            };
            let writer = if input.writer_matches {
                OutputWriter::RequestExecution {
                    execution_generation: "import:ext:claude:sess-1".to_owned(),
                }
            } else {
                OutputWriter::RequestExecution {
                    execution_generation: "import:ext:claude:other".to_owned(),
                }
            };
            let segment = OutputSegment {
                node_did: if input.same_node {
                    "did:key:node-a".to_owned()
                } else {
                    "did:key:node-b".to_owned()
                },
                requester_did: if input.same_requester {
                    Some("did:key:user-a".to_owned())
                } else {
                    Some("did:key:user-b".to_owned())
                },
                session_id: if input.same_session {
                    "ext:claude:sess-1".to_owned()
                } else {
                    "ext:claude:sess-2".to_owned()
                },
                request_doc_id: if input.request_coord_matches {
                    "import:ext:claude:sess-1".to_owned()
                } else {
                    "import:ext:claude:other".to_owned()
                },
                source,
                writer,
                ordinal: Some(0),
                runs: vec![SegmentRun {
                    stream: 0,
                    bytes: 5,
                    declaration: Some(StreamDeclaration {
                        block_index: 0,
                        part_index: 0,
                        payload: StreamPayload::Text,
                    }),
                }],
                stream_bytes_after: None,
                payload: "hello".to_owned(),
                close: Some(SourceClose::Closed {
                    outcome: OutputOutcome::Complete,
                    segments: 1,
                    stream_bytes: vec![5],
                }),
                created_at: "2026-11-01T10:00:00Z".to_owned(),
            };
            let observed = [ObservedSegment {
                doc_id: "seg-1",
                segment: &segment,
            }];
            reconstruct_message(&observed, &[], &[], &message).is_ok()
        });
    }

    fn turn(sequence: u32, bytes: usize) -> DiscoveredTurn {
        DiscoveredTurn {
            sequence,
            role: MessageRole::User,
            native_id: format!("turn-{sequence}"),
            created_at: "2026-12-01T12:00:00Z".to_owned(),
            text: "x".repeat(bytes),
        }
    }

    #[test]
    fn units_cover_every_turn_once_within_count_and_byte_bounds() {
        let mut turns: Vec<DiscoveredTurn> = (0..1000).map(|seq| turn(seq, 1000)).collect();
        turns[300] = turn(300, UNIT_MAX_TURN_BYTES * 4);
        let units = plan_units(&turns, &[], &[], &[], UNIT_MAX_NEW_CALLS);
        let covered: Vec<u32> = units
            .iter()
            .flat_map(|unit| unit.turns.iter().map(|t| t.sequence))
            .collect();
        assert_eq!(covered, (0..1000).collect::<Vec<u32>>());
        for unit in &units {
            let bytes: usize = unit.turns.iter().map(|t| t.text.len()).sum();
            assert!(unit.turns.len() <= UNIT_MAX_TURNS);
            assert!(
                bytes <= UNIT_MAX_TURN_BYTES || unit.turns.len() == 1,
                "{bytes} bytes in {} turns",
                unit.turns.len()
            );
        }
        assert!(units
            .iter()
            .any(|unit| unit.turns.len() == 1 && unit.turns[0].sequence == 300));
    }

    #[test]
    fn an_empty_session_is_one_empty_unit() {
        let units = plan_units(&[], &[], &[], &[], UNIT_MAX_NEW_CALLS);
        assert_eq!(units.len(), 1);
        assert!(units[0].is_empty());
    }

    #[test]
    fn the_chunks_of_an_oversized_turn_stay_within_each_statements_bounds() {
        let chunks: Vec<PreparedChunk> = (0..500)
            .map(|index| PreparedChunk {
                chunk_index: index,
                turn_start: 7,
                turn_end: 7,
                text: "x".repeat(40_000),
                content_hash: format!("hash-{index}"),
                chunk_cut: None,
            })
            .collect();
        let embeddings = vec![vec![0.0; 384]; chunks.len()];
        let units = plan_units(&[], &[], &chunks, &embeddings, UNIT_MAX_NEW_CALLS);
        let covered: Vec<i64> = units
            .iter()
            .flat_map(|unit| unit.chunks.iter().map(|chunk| chunk.chunk_index))
            .collect();
        assert_eq!(covered, (0..500).collect::<Vec<i64>>());
        for unit in &units {
            let bytes: usize = unit
                .chunks
                .iter()
                .zip(unit.embeddings)
                .map(|(chunk, vector)| chunk.text.len() + vector.len() * EMBEDDING_FLOAT_BYTES)
                .sum();
            assert!(unit.chunks.len() <= UNIT_MAX_CHUNKS);
            assert!(
                bytes <= UNIT_MAX_CHUNK_BYTES,
                "{bytes} bytes in {} chunks",
                unit.chunks.len()
            );
        }
    }

    #[test]
    fn an_append_reads_the_highest_turn_again_only_when_its_chunks_are_pieces_of_it() {
        let cut = gents_documents::memory_chunking::MemoryCuts::resolve(None)
            .expect("default cuts")
            .session;
        let mut turns: Vec<DiscoveredTurn> = (0..8).map(|seq| turn(seq, 100)).collect();
        turns[5] = turn(5, cut.chars() * 3);
        let plan = |highest: i64, chunk_cut: &str| {
            let state = ActiveChunkState {
                max_turn_end: Some(highest),
                cut_chunks: vec![CutChunk {
                    doc_id: "doc".to_owned(),
                    cut: chunk_cut.to_owned(),
                    hash: "piece".to_owned(),
                    turn_end: highest,
                }],
                ..Default::default()
            };
            let plan = state.plan_append(&turns, cut);
            let sequences: Vec<u32> = plan.turns.iter().map(|turn| turn.sequence).collect();
            (sequences, plan.superseded)
        };
        assert_eq!(plan(5, &cut.recorded()), (vec![5, 6, 7], vec![]));
        assert_eq!(plan(5, "1000/100"), (vec![5, 6, 7], vec!["doc".to_owned()]));
        assert_eq!(
            plan(5, "16000/300"),
            (vec![6, 7], vec![]),
            "the turn is stored whole at a larger cut"
        );
        assert_eq!(plan(4, &cut.recorded()), (vec![5, 6, 7], vec![]));
        assert_eq!(
            plan(6, "200/100"),
            (vec![7], vec![]),
            "a turn within its cut"
        );
    }

    #[test]
    fn a_retried_recut_keeps_what_an_earlier_attempt_wrote_at_the_new_cut() {
        let cut = gents_documents::memory_chunking::MemoryCuts::resolve(None)
            .expect("default cuts")
            .session;
        let chunk = |hash: &str| PreparedChunk {
            chunk_index: 0,
            turn_start: 1,
            turn_end: 1,
            text: hash.to_owned(),
            content_hash: hash.to_owned(),
            chunk_cut: Some(cut.recorded()),
        };
        let stored = |doc_id: &str, cut: String, hash: &str| CutChunk {
            doc_id: doc_id.to_owned(),
            cut,
            hash: hash.to_owned(),
            turn_end: 1,
        };
        let state = ActiveChunkState {
            existing_hashes: ["old", "kept", "appended"]
                .map(str::to_owned)
                .into_iter()
                .collect(),
            cut_chunks: vec![
                stored("old-doc", "1000/100".to_owned(), "old"),
                stored("kept-doc", cut.recorded(), "kept"),
                stored("appended-doc", cut.recorded(), "appended"),
            ],
            cuts: ["1000/100".to_owned(), cut.recorded()]
                .into_iter()
                .collect(),
            ..Default::default()
        };
        let expected = vec![chunk("old"), chunk("kept"), chunk("new")];
        assert_eq!(
            state.replaced_doc_ids(&expected, cut),
            vec!["appended-doc".to_owned(), "old-doc".to_owned()]
        );
        let mut next = 10;
        let written = state.chunks_to_write(expected, true, cut, &mut next);
        assert_eq!(
            written
                .iter()
                .map(|chunk| (chunk.content_hash.as_str(), chunk.chunk_index))
                .collect::<Vec<_>>(),
            vec![("old", 10), ("new", 11)]
        );
        assert_eq!(next, 12);
    }
}
