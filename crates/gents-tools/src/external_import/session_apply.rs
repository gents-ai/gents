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
use gents_store::config_client::{ConfigAccess, ConfigApplyTxn, ResourceRelationship};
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
const CREATE_AGENT_MESSAGE_MUTATION: &str =
    "mutation($input: AgentMessageMutationInputArg!) { create_AgentMessage(input: $input) { _docID } }";
const CREATE_AGENT_MESSAGE_BATCH_MUTATION: &str =
    "mutation($input: [AgentMessageMutationInputArg!]!) { create_AgentMessage(input: $input) { _docID } }";
const CREATE_INFERENCE_CALL_MUTATION: &str =
    "mutation($input: InferenceCallMutationInputArg!) { create_InferenceCall(input: $input) { _docID } }";
const CREATE_INFERENCE_CALL_BATCH_MUTATION: &str =
    "mutation($input: [InferenceCallMutationInputArg!]!) { create_InferenceCall(input: $input) { _docID } }";
const TURN_TXN_BATCH: usize = 32;
const CHUNK_TXN_BATCH: usize = 32;
const INFERENCE_CALL_TXN_BATCH: usize = 64;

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

pub(crate) struct SessionApplyOutcome {
    pub messages_written: usize,
    pub inference_calls_written: usize,
    pub chunks_indexed: usize,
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

pub(crate) async fn apply_one_session(
    ctx: &SessionApplyContext<'_>,
    session: Arc<DiscoveredSession>,
    cursor: Option<&StoredCursor>,
    action: SyncAction,
) -> Result<SessionApplyOutcome> {
    if action == SyncAction::SkipUnchanged {
        return Ok(SessionApplyOutcome {
            messages_written: 0,
            inference_calls_written: 0,
            chunks_indexed: 0,
        });
    }

    let now = Utc::now().to_rfc3339();
    let expected_generation = cursor.map(|c| c.generation);
    let expected_offset = cursor.map(|c| c.last_byte_offset);
    let (target_generation, target_session_id, previous_session_id) = match action {
        SyncAction::ReindexNewGeneration => {
            let next_gen = cursor.map_or(1, |c| c.generation + 1);
            let prev_id = cursor
                .and_then(|c| c.session_id.clone())
                .unwrap_or_else(|| session.session_id.clone());
            let base = strip_generation_suffix(&prev_id);
            let next_id = format!("{base}:v{next_gen}");
            (next_gen, next_id, Some(prev_id))
        }
        SyncAction::AppendIncremental | SyncAction::ReindexInPlace => {
            let cur_gen = cursor.map_or(0, |c| c.generation);
            let cur_id = match cursor.and_then(|c| c.session_id.clone()) {
                Some(id) => id,
                None => resolve_base_session_id_for_agent(ctx, &session.session_id).await?,
            };
            (cur_gen, cur_id, None)
        }
        SyncAction::ImportFull | SyncAction::SkipUnchanged => {
            let sid = resolve_base_session_id_for_agent(ctx, &session.session_id).await?;
            (0, sid, None)
        }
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

    let node_did_owned = ctx.node_did.to_owned();
    let agent_did_owned = ctx.agent_did.to_owned();
    let agent_doc_id_owned = ctx.agent_doc_id.to_owned();
    let requester_owned = ctx.requester_did.map(str::to_owned);
    let include_tool_outputs = ctx.include_tool_outputs;
    let archive_imported = ctx.archive_imported;
    let share_with_archive_workers = ctx.share_with_archive_workers;

    if matches!(
        action,
        SyncAction::ImportFull | SyncAction::ReindexNewGeneration
    ) && previous_chunk_doc_ids.is_empty()
        && previous_inference_call_doc_ids.is_empty()
        && session.turns.len() <= TURN_TXN_BATCH
        && session.inference_calls.len() <= INFERENCE_CALL_TXN_BATCH
    {
        let prepared_chunks =
            build_session_chunks(&session, &target_session_id, 0, &session.turns, true, cut);
        if prepared_chunks.len() <= CHUNK_TXN_BATCH {
            let embeddings = embed_chunks(&prepared_chunks).await?;
            let outcome = ctx
                .access
                .transact_signed_conflict_rebuild("external_import.session_single", |txn| {
                    let session = Arc::clone(&session);
                    let target_sid = target_session_id.clone();
                    let chunks = prepared_chunks.clone();
                    let embeds = embeddings.clone();
                    let now = now.clone();
                    let node_did = node_did_owned.clone();
                    let agent_did = agent_did_owned.clone();
                    let agent_doc_id = agent_doc_id_owned.clone();
                    let requester = requester_owned.clone();
                    Box::pin(async move {
                        let creator_did = txn
                            .actor_did()
                            .context("external session import requires an explicit actor")?
                            .to_owned();
                        let provenance = build_session_provenance(&session);
                        let title = session.title.as_ref().map(|text| SessionTitle {
                            text: text.clone(),
                            source: SessionTitleSource::Generated,
                        });
                        let created = ensure_session_in_txn(
                            txn,
                            NewAgentSession {
                                session_id: &target_sid,
                                node_did: &node_did,
                                agent_did: &agent_did,
                                requester_did: requester.as_deref(),
                                title,
                                provenance: Some(provenance.clone()),
                                created_at: &session.started_at,
                            },
                        )
                        .await?;
                        if !created {
                            return Ok::<Option<SessionApplyOutcome>, anyhow::Error>(None);
                        }
                        let session_doc_id =
                            load_session_doc_id_in_txn(txn, &node_did, &target_sid).await?;
                        link_session_acp_in_txn(
                            txn,
                            &agent_did,
                            &agent_doc_id,
                            requester.as_deref(),
                            &creator_did,
                            &session_doc_id,
                            link_archive(created, archive_imported, share_with_archive_workers),
                        )
                        .await?;
                        update_session_metadata_in_txn(
                            txn,
                            &session_doc_id,
                            &session,
                            &provenance,
                            SessionHeaderMode::Created { archive_imported },
                            &now,
                        )
                        .await?;
                        let target = TurnBatchTarget {
                            node_did: &node_did,
                            agent_did: &agent_did,
                            requester_did: requester.as_deref(),
                            creator_did: &creator_did,
                            source: session.source,
                            native_id: &session.native_id,
                            session_id: &target_sid,
                            session_doc_id: &session_doc_id,
                        };
                        let messages_written =
                            write_imported_turn_batch_in_txn(txn, &target, &session.turns).await?;
                        let inference_calls_written = write_imported_inference_call_batch_in_txn(
                            txn,
                            &target,
                            &session.inference_calls,
                            &now,
                        )
                        .await?;
                        let chunk_scope = ChunkIndexScope {
                            node_did: &node_did,
                            session_id: &target_sid,
                            session_doc_id: &session_doc_id,
                            agent_did: &agent_did,
                            requester_did: requester.as_deref(),
                            creator_did: &creator_did,
                            created_at: &session.started_at,
                        };
                        let chunks_indexed =
                            write_session_chunks_in_txn(txn, &chunk_scope, &chunks, &embeds)
                                .await?;
                        let last_step = session
                            .turns
                            .last()
                            .map(|turn| i64::from(turn.sequence))
                            .unwrap_or(0);
                        upsert_cursor_in_txn(
                            txn,
                            expected_generation,
                            expected_offset,
                            CursorWrite {
                                cursor_key: &session.cursor_key,
                                node_did: &node_did,
                                agent_did: &agent_did,
                                agent_doc_id: &agent_doc_id,
                                source: session.source.as_str(),
                                source_path: &session.source_path,
                                session_id: Some(&target_sid),
                                last_mtime_ms: session.mtime_ms,
                                last_byte_offset: session.byte_len,
                                last_step_index: last_step,
                                content_hash: &session.content_hash,
                                include_tool_outputs,
                                generation: target_generation,
                                status: CursorStatus::Imported,
                                skip_reason: None,
                                imported_at: &now,
                            },
                        )
                        .await?;
                        Ok::<Option<SessionApplyOutcome>, anyhow::Error>(Some(
                            SessionApplyOutcome {
                                messages_written,
                                inference_calls_written,
                                chunks_indexed,
                            },
                        ))
                    })
                })
                .await?;
            if let Some(outcome) = outcome {
                return Ok(outcome);
            }
        }
    }

    let (session_doc_id, effective_requester, creator_did, created) = ctx
        .access
        .transact_signed_conflict_rebuild("external_import.session_header", |txn| {
            let session = Arc::clone(&session);
            let target_sid = target_session_id.clone();
            let now = now.clone();
            let node_did = node_did_owned.clone();
            let agent_did = agent_did_owned.clone();
            let agent_doc_id = agent_doc_id_owned.clone();
            let requester = requester_owned.clone();
            Box::pin(async move {
                let creator_did = txn
                    .actor_did()
                    .context("external session import requires an explicit actor")?
                    .to_owned();
                let provenance = build_session_provenance(&session);
                let existing_session = find_session_in_txn(txn, &node_did, &target_sid).await?;
                let (session_doc_id, effective_requester, created, header_mode) =
                    if let Some(existing) = existing_session {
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
                                session_id: &target_sid,
                                node_did: &node_did,
                                agent_did: &agent_did,
                                requester_did: requester.as_deref(),
                                title,
                                provenance: Some(provenance.clone()),
                                created_at: &session.started_at,
                            },
                        )
                        .await?;
                        let doc_id =
                            load_session_doc_id_in_txn(txn, &node_did, &target_sid).await?;
                        if created {
                            link_session_acp_in_txn(
                                txn,
                                &agent_did,
                                &agent_doc_id,
                                requester.as_deref(),
                                &creator_did,
                                &doc_id,
                                link_archive(created, archive_imported, share_with_archive_workers),
                            )
                            .await?;
                        }
                        let mode = if created {
                            SessionHeaderMode::Created { archive_imported }
                        } else {
                            SessionHeaderMode::ExistingHistorical
                        };
                        (doc_id, requester.clone(), created, mode)
                    };

                update_session_metadata_in_txn(
                    txn,
                    &session_doc_id,
                    &session,
                    &provenance,
                    header_mode,
                    &now,
                )
                .await?;

                Ok::<_, anyhow::Error>((session_doc_id, effective_requester, creator_did, created))
            })
        })
        .await?;

    let turns_to_write: Vec<DiscoveredTurn> = if created {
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

    let prepared_chunks: Vec<PreparedChunk> = if created {
        build_session_chunks(&session, &target_session_id, 0, &session.turns, true, cut)
    } else {
        let chunk_state =
            load_active_chunk_state(ctx.access, ctx.node_did, &target_session_id).await?;
        let mut next_chunk_index = chunk_state.max_chunk_index.map_or(0, |max| max + 1);
        match action {
            SyncAction::AppendIncremental => {
                let unindexed_turns: Vec<DiscoveredTurn> = match chunk_state.max_turn_end {
                    Some(max_end) => session
                        .turns
                        .iter()
                        .filter(|turn| i64::from(turn.sequence) > max_end)
                        .cloned()
                        .collect(),
                    None => session.turns.clone(),
                };
                build_session_chunks(
                    &session,
                    &target_session_id,
                    next_chunk_index,
                    &unindexed_turns,
                    !chunk_state.has_overview,
                    cut,
                )
            }
            _ => {
                let expected = build_session_chunks(
                    &session,
                    &target_session_id,
                    0,
                    &session.turns,
                    true,
                    cut,
                );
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
                    previous_chunk_doc_ids.extend(chunk_state.cut_doc_ids);
                }
                let mut missing = Vec::new();
                for mut chunk in expected {
                    let replaced = recut && chunk.chunk_cut.is_some();
                    if replaced || !chunk_state.existing_hashes.contains(&chunk.content_hash) {
                        chunk.chunk_index = next_chunk_index;
                        next_chunk_index += 1;
                        missing.push(chunk);
                    }
                }
                missing
            }
        }
    };

    // Overlap CPU-bound chunk embedding with turn batch writes to DefraDB.
    let write_turns_fut = async {
        let mut written_total = 0usize;
        for batch in turns_to_write.chunks(TURN_TXN_BATCH) {
            let batch_vec = batch.to_vec();
            let source = session.source;
            let native_id = session.native_id.clone();
            let target_sid = target_session_id.clone();
            let session_doc_for_batch = session_doc_id.clone();
            let creator_for_batch = creator_did.clone();
            let node_for_batch = node_did_owned.clone();
            let agent_for_batch = agent_did_owned.clone();
            let requester_for_batch = effective_requester.clone();
            let written = ctx
                .access
                .transact_signed_conflict_rebuild("external_import.session_turns", |txn| {
                    let batch = batch_vec.clone();
                    let native_id = native_id.clone();
                    let target_sid = target_sid.clone();
                    let session_doc_id = session_doc_for_batch.clone();
                    let creator_did = creator_for_batch.clone();
                    let node_did = node_for_batch.clone();
                    let agent_did = agent_for_batch.clone();
                    let requester = requester_for_batch.clone();
                    Box::pin(async move {
                        let target = TurnBatchTarget {
                            node_did: &node_did,
                            agent_did: &agent_did,
                            requester_did: requester.as_deref(),
                            creator_did: &creator_did,
                            source,
                            native_id: &native_id,
                            session_id: &target_sid,
                            session_doc_id: &session_doc_id,
                        };
                        write_imported_turn_batch_in_txn(txn, &target, &batch).await
                    })
                })
                .await?;
            written_total += written;
        }
        Ok::<usize, anyhow::Error>(written_total)
    };
    let (messages_written, embeddings) =
        nuclei::try_join!(write_turns_fut, embed_chunks(&prepared_chunks))?;

    let mut inference_calls_written = 0usize;
    let supersede_grok_summaries = session.source == ExternalSource::Grok
        && session
            .inference_calls
            .iter()
            .any(|call| !is_grok_summary_native_id(&call.native_call_id));
    for batch in session.inference_calls.chunks(INFERENCE_CALL_TXN_BATCH) {
        let batch_vec = batch.to_vec();
        let source = session.source;
        let native_id = session.native_id.clone();
        let target_sid = target_session_id.clone();
        let session_doc_for_batch = session_doc_id.clone();
        let creator_for_batch = creator_did.clone();
        let node_for_batch = node_did_owned.clone();
        let agent_for_batch = agent_did_owned.clone();
        let requester_for_batch = effective_requester.clone();
        let now_for_batch = now.clone();
        let written = ctx
            .access
            .transact_signed_conflict_rebuild("external_import.session_inference_calls", |txn| {
                let batch = batch_vec.clone();
                let native_id = native_id.clone();
                let target_sid = target_sid.clone();
                let session_doc_id = session_doc_for_batch.clone();
                let creator_did = creator_for_batch.clone();
                let node_did = node_for_batch.clone();
                let agent_did = agent_for_batch.clone();
                let requester = requester_for_batch.clone();
                let fallback_ts = now_for_batch.clone();
                Box::pin(async move {
                    let target = TurnBatchTarget {
                        node_did: &node_did,
                        agent_did: &agent_did,
                        requester_did: requester.as_deref(),
                        creator_did: &creator_did,
                        source,
                        native_id: &native_id,
                        session_id: &target_sid,
                        session_doc_id: &session_doc_id,
                    };
                    sync_imported_inference_call_batch_in_txn(txn, &target, &batch, &fallback_ts)
                        .await
                })
            })
            .await?;
        inference_calls_written += written;
    }
    if supersede_grok_summaries {
        let summary_doc_ids =
            load_active_grok_summary_call_doc_ids(ctx.access, ctx.node_did, &target_session_id)
                .await?;
        if !summary_doc_ids.is_empty() {
            supersede_inference_call_docs(ctx.access, &summary_doc_ids).await?;
        }
    }

    let mut chunks_indexed = 0usize;
    for (chunk_batch, embed_batch) in prepared_chunks
        .chunks(CHUNK_TXN_BATCH)
        .zip(embeddings.chunks(CHUNK_TXN_BATCH))
    {
        let chunks_vec = chunk_batch.to_vec();
        let embeds_vec = embed_batch.to_vec();
        let target_sid = target_session_id.clone();
        let started_at_owned = session.started_at.clone();
        let session_doc_for_batch = session_doc_id.clone();
        let creator_for_batch = creator_did.clone();
        let node_for_batch = node_did_owned.clone();
        let agent_for_batch = agent_did_owned.clone();
        let requester_for_batch = effective_requester.clone();
        let indexed = ctx
            .access
            .transact_signed_conflict_rebuild("external_import.session_chunks", |txn| {
                let chunks = chunks_vec.clone();
                let embeds = embeds_vec.clone();
                let session_id = target_sid.clone();
                let started_at = started_at_owned.clone();
                let session_doc_id = session_doc_for_batch.clone();
                let creator_did = creator_for_batch.clone();
                let node_did = node_for_batch.clone();
                let agent_did = agent_for_batch.clone();
                let requester = requester_for_batch.clone();
                Box::pin(async move {
                    let chunk_scope = ChunkIndexScope {
                        node_did: &node_did,
                        session_id: &session_id,
                        session_doc_id: &session_doc_id,
                        agent_did: &agent_did,
                        requester_did: requester.as_deref(),
                        creator_did: &creator_did,
                        created_at: &started_at,
                    };
                    write_session_chunks_in_txn(txn, &chunk_scope, &chunks, &embeds).await
                })
            })
            .await?;
        chunks_indexed += indexed;
    }

    if !previous_chunk_doc_ids.is_empty() {
        supersede_chunk_docs(ctx.access, &previous_chunk_doc_ids, &now).await?;
    }
    if !previous_inference_call_doc_ids.is_empty() {
        supersede_inference_call_docs(ctx.access, &previous_inference_call_doc_ids).await?;
    }

    ctx.access
        .transact_signed_conflict_rebuild("external_import.session_cursor", |txn| {
            let session = Arc::clone(&session);
            let target_sid = target_session_id.clone();
            let node_did = node_did_owned.clone();
            let agent_did = agent_did_owned.clone();
            let agent_doc_id = agent_doc_id_owned.clone();
            let now = now.clone();
            Box::pin(async move {
                let last_step = session
                    .turns
                    .last()
                    .map(|turn| i64::from(turn.sequence))
                    .unwrap_or(0);
                upsert_cursor_in_txn(
                    txn,
                    expected_generation,
                    expected_offset,
                    CursorWrite {
                        cursor_key: &session.cursor_key,
                        node_did: &node_did,
                        agent_did: &agent_did,
                        agent_doc_id: &agent_doc_id,
                        source: session.source.as_str(),
                        source_path: &session.source_path,
                        session_id: Some(&target_sid),
                        last_mtime_ms: session.mtime_ms,
                        last_byte_offset: session.byte_len,
                        last_step_index: last_step,
                        content_hash: &session.content_hash,
                        include_tool_outputs,
                        generation: target_generation,
                        status: CursorStatus::Imported,
                        skip_reason: None,
                        imported_at: &now,
                    },
                )
                .await
            })
        })
        .await?;

    Ok(SessionApplyOutcome {
        messages_written,
        inference_calls_written,
        chunks_indexed,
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
            recap: None,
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
            CREATE_AGENT_MESSAGE_MUTATION,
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
            CREATE_INFERENCE_CALL_MUTATION,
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
}
