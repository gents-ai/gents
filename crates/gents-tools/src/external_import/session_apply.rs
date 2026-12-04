use anyhow::{Context as _, Result};
use chrono::Utc;
use gents_protocol::document_query::{
    fields::{agent, agent_message, agent_session},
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
use gents_session::session::{ensure_session_in_txn, NewAgentSession};
use gents_store::config_client::{ConfigAccess, ConfigApplyTxn};
use serde_json::{json, Value};

use super::chunking::{
    build_session_chunks, embed_chunks, max_existing_chunk_index_in_txn,
    supersede_existing_chunks_in_txn, write_session_chunks_in_txn, ChunkIndexScope,
};
use super::types::{DiscoveredSession, DiscoveredTurn};
use super::watermark::{upsert_cursor_in_txn, CursorStatus, CursorWrite, StoredCursor, SyncAction};

const CREATE_AGENT_OUTPUT_SEGMENT_MUTATION: &str =
    "mutation($input: AgentOutputSegmentMutationInputArg!) { create_AgentOutputSegment(input: $input) { _docID } }";
const CREATE_AGENT_MESSAGE_MUTATION: &str =
    "mutation($input: AgentMessageMutationInputArg!) { create_AgentMessage(input: $input) { _docID } }";
const CREATE_AGENT_MESSAGE_BATCH_MUTATION: &str =
    "mutation($input: [AgentMessageMutationInputArg!]!) { create_AgentMessage(input: $input) { _docID } }";
const TURN_TXN_BATCH: usize = 40;
const CHUNK_TXN_BATCH: usize = 40;

pub(crate) struct SessionApplyOutcome {
    pub messages_written: usize,
    pub chunks_indexed: usize,
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn apply_one_session(
    access: &ConfigAccess,
    node_did: &str,
    agent_did: &str,
    requester_did: Option<&str>,
    session: &DiscoveredSession,
    cursor: Option<&StoredCursor>,
    action: SyncAction,
    archive_imported: bool,
) -> Result<SessionApplyOutcome> {
    if action == SyncAction::SkipUnchanged {
        return Ok(SessionApplyOutcome {
            messages_written: 0,
            chunks_indexed: 0,
        });
    }

    let now = Utc::now().to_rfc3339();
    let session_cloned = session.clone();
    let node_did_owned = node_did.to_owned();
    let agent_did_owned = agent_did.to_owned();
    let requester_owned = requester_did.map(str::to_owned);

    // Fast path: small/medium fresh sessions commit header + turns + chunks + cursor
    // in a single transaction, eliminating 3 transaction roundtrips/fsyncs per session.
    if action == SyncAction::ImportFull && session.turns.len() <= TURN_TXN_BATCH {
        let prepared_chunks = build_session_chunks(session, 0, &session.turns, true);
        if prepared_chunks.len() <= CHUNK_TXN_BATCH {
            let embeddings = embed_chunks(&prepared_chunks).await?;
            let cursor_cloned = cursor.cloned();
            return access
                .transact_signed_conflict_rebuild("external_import.session_single", |txn| {
                    let session = session_cloned.clone();
                    let cursor = cursor_cloned.clone();
                    let chunks = prepared_chunks.clone();
                    let embeds = embeddings.clone();
                    let now = now.clone();
                    let node_did = node_did_owned.clone();
                    let agent_did = agent_did_owned.clone();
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
                                session_id: &session.session_id,
                                node_did: &node_did,
                                agent_did: &agent_did,
                                requester_did: requester.as_deref(),
                                title,
                                provenance: Some(provenance.clone()),
                                created_at: &session.started_at,
                            },
                        )
                        .await?;
                        let session_doc_id =
                            load_session_doc_id_in_txn(txn, &node_did, &session.session_id).await?;
                        if created {
                            link_session_acp_in_txn(
                                txn,
                                &node_did,
                                &agent_did,
                                requester.as_deref(),
                                &creator_did,
                                &session_doc_id,
                            )
                            .await?;
                        }
                        update_session_metadata_in_txn(
                            txn,
                            &session_doc_id,
                            &session,
                            &provenance,
                            archive_imported,
                            &now,
                        )
                        .await?;
                        let pending_turns: Vec<DiscoveredTurn> = if created {
                            session.turns.clone()
                        } else {
                            let existing =
                                load_existing_sequences_in_txn(txn, &node_did, &session.session_id)
                                    .await?;
                            session
                                .turns
                                .iter()
                                .filter(|turn| !existing.contains(&turn.sequence))
                                .cloned()
                                .collect()
                        };
                        let messages_written = write_imported_turn_batch_in_txn(
                            txn,
                            &node_did,
                            &agent_did,
                            requester.as_deref(),
                            &creator_did,
                            &session,
                            &session_doc_id,
                            &pending_turns,
                        )
                        .await?;
                        let chunk_scope = ChunkIndexScope {
                            node_did: &node_did,
                            session_id: &session.session_id,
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
                            cursor.as_ref(),
                            CursorWrite {
                                cursor_key: &session.cursor_key,
                                node_did: &node_did,
                                source: session.source.as_str(),
                                source_path: &session.source_path,
                                session_id: Some(&session.session_id),
                                last_mtime_ms: session.mtime_ms,
                                last_byte_offset: session.byte_len,
                                last_step_index: last_step,
                                content_hash: &session.content_hash,
                                status: CursorStatus::Imported,
                                skip_reason: None,
                                imported_at: &now,
                            },
                        )
                        .await?;
                        Ok::<_, anyhow::Error>(SessionApplyOutcome {
                            messages_written,
                            chunks_indexed,
                        })
                    })
                })
                .await;
        }
    }

    // 1. Ensure session header, ACP links, metadata, and inspect existing progress.
    let (session_doc_id, creator_did, existing_seqs, existing_max_chunk_idx) = access
        .transact_signed_conflict_rebuild("external_import.session_header", |txn| {
            let session = session_cloned.clone();
            let now = now.clone();
            let node_did = node_did_owned.clone();
            let agent_did = agent_did_owned.clone();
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
                        session_id: &session.session_id,
                        node_did: &node_did,
                        agent_did: &agent_did,
                        requester_did: requester.as_deref(),
                        title,
                        provenance: Some(provenance.clone()),
                        created_at: &session.started_at,
                    },
                )
                .await?;

                let session_doc_id =
                    load_session_doc_id_in_txn(txn, &node_did, &session.session_id).await?;
                if created {
                    link_session_acp_in_txn(
                        txn,
                        &node_did,
                        &agent_did,
                        requester.as_deref(),
                        &creator_did,
                        &session_doc_id,
                    )
                    .await?;
                }

                update_session_metadata_in_txn(
                    txn,
                    &session_doc_id,
                    &session,
                    &provenance,
                    archive_imported,
                    &now,
                )
                .await?;

                let existing_seqs =
                    load_existing_sequences_in_txn(txn, &node_did, &session.session_id).await?;
                if action == SyncAction::ReindexFull {
                    supersede_existing_chunks_in_txn(txn, &node_did, &session.session_id, &now)
                        .await?;
                }
                let existing_max_chunk =
                    max_existing_chunk_index_in_txn(txn, &node_did, &session.session_id).await?;

                Ok::<_, anyhow::Error>((
                    session_doc_id,
                    creator_did,
                    existing_seqs,
                    existing_max_chunk,
                ))
            })
        })
        .await?;

    let turns_to_write: Vec<DiscoveredTurn> = match action {
        SyncAction::AppendIncremental => {
            let max_seq = existing_seqs.iter().copied().max();
            match max_seq {
                Some(max) => session
                    .turns
                    .iter()
                    .filter(|turn| turn.sequence > max)
                    .cloned()
                    .collect(),
                None => session.turns.clone(),
            }
        }
        _ => session
            .turns
            .iter()
            .filter(|turn| !existing_seqs.contains(&turn.sequence))
            .cloned()
            .collect(),
    };

    // 2. Write turns in small bounded transactions, packing each batch into one OutputSegment.
    let mut messages_written = 0usize;
    for batch in turns_to_write.chunks(TURN_TXN_BATCH) {
        let batch_vec = batch.to_vec();
        let session_for_batch = session_cloned.clone();
        let session_doc_for_batch = session_doc_id.clone();
        let creator_for_batch = creator_did.clone();
        let node_for_batch = node_did_owned.clone();
        let agent_for_batch = agent_did_owned.clone();
        let requester_for_batch = requester_owned.clone();
        let written = access
            .transact_signed_conflict_rebuild("external_import.session_turns", |txn| {
                let batch = batch_vec.clone();
                let session = session_for_batch.clone();
                let session_doc_id = session_doc_for_batch.clone();
                let creator_did = creator_for_batch.clone();
                let node_did = node_for_batch.clone();
                let agent_did = agent_for_batch.clone();
                let requester = requester_for_batch.clone();
                Box::pin(async move {
                    write_imported_turn_batch_in_txn(
                        txn,
                        &node_did,
                        &agent_did,
                        requester.as_deref(),
                        &creator_did,
                        &session,
                        &session_doc_id,
                        &batch,
                    )
                    .await
                })
            })
            .await?;
        messages_written += written;
    }

    // 3. Build and embed search chunks, then write in small bounded transactions.
    let starting_chunk_index = existing_max_chunk_idx.map(|max| max + 1).unwrap_or(0);
    let turns_for_chunks: &[DiscoveredTurn] = if action == SyncAction::ReindexFull {
        &session.turns
    } else {
        &turns_to_write
    };
    let include_overview = action == SyncAction::ReindexFull || starting_chunk_index == 0;
    let prepared_chunks = build_session_chunks(
        session,
        starting_chunk_index,
        turns_for_chunks,
        include_overview,
    );
    let embeddings = embed_chunks(&prepared_chunks).await?;

    let mut chunks_indexed = 0usize;
    for (chunk_batch, embed_batch) in prepared_chunks
        .chunks(CHUNK_TXN_BATCH)
        .zip(embeddings.chunks(CHUNK_TXN_BATCH))
    {
        let chunks_vec = chunk_batch.to_vec();
        let embeds_vec = embed_batch.to_vec();
        let session_id_owned = session.session_id.clone();
        let started_at_owned = session.started_at.clone();
        let session_doc_for_batch = session_doc_id.clone();
        let creator_for_batch = creator_did.clone();
        let node_for_batch = node_did_owned.clone();
        let agent_for_batch = agent_did_owned.clone();
        let requester_for_batch = requester_owned.clone();
        let indexed = access
            .transact_signed_conflict_rebuild("external_import.session_chunks", |txn| {
                let chunks = chunks_vec.clone();
                let embeds = embeds_vec.clone();
                let session_id = session_id_owned.clone();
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

    // 4. Commit the watermark cursor once all turns and chunks are persisted.
    let cursor_cloned = cursor.cloned();
    access
        .transact_signed_conflict_rebuild("external_import.session_cursor", |txn| {
            let session = session_cloned.clone();
            let cursor = cursor_cloned.clone();
            let node_did = node_did_owned.clone();
            let now = now.clone();
            Box::pin(async move {
                let last_step = session
                    .turns
                    .last()
                    .map(|turn| i64::from(turn.sequence))
                    .unwrap_or(0);
                upsert_cursor_in_txn(
                    txn,
                    cursor.as_ref(),
                    CursorWrite {
                        cursor_key: &session.cursor_key,
                        node_did: &node_did,
                        source: session.source.as_str(),
                        source_path: &session.source_path,
                        session_id: Some(&session.session_id),
                        last_mtime_ms: session.mtime_ms,
                        last_byte_offset: session.byte_len,
                        last_step_index: last_step,
                        content_hash: &session.content_hash,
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
        chunks_indexed,
    })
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

async fn load_session_doc_id_in_txn(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    session_id: &str,
) -> Result<String> {
    let rendered = Query::select(Selection::owned("_docID"))
        .filter(Filter::all([
            Filter::eq(agent_session::NODE_DID, node_did),
            Filter::eq(agent_session::SESSION_ID, session_id),
        ]))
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

async fn link_session_acp_in_txn(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    agent_did: &str,
    requester_did: Option<&str>,
    creator_did: &str,
    session_doc_id: &str,
) -> Result<()> {
    let agent_query = Query::select(Selection::owned("_docID"))
        .filter(Filter::all([
            Filter::eq(agent::NODE_DID, node_did),
            Filter::eq(agent::AGENT_DID, agent_did),
        ]))
        .limit(1)
        .render();
    let response = txn
        .execute_with_variables(&agent_query.document, &agent_query.variables)
        .await?;
    if let Some(agent_doc_id) = response
        .pointer("/data/Agent/0/_docID")
        .and_then(Value::as_str)
    {
        txn.add_resource_relationship(
            "AgentSession",
            session_doc_id,
            "parent",
            "agents",
            agent_doc_id,
        )
        .await?;
    }
    let agent_did_parsed = identity::Did::new(agent_did)?;
    txn.add_actor_relationship(
        "AgentSession",
        session_doc_id,
        "working_agent",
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
    let mutation = format!(
        "mutation($input: AgentSessionMutationInputArg!) {{ update_AgentSession(docID: \"{}\", input: $input) {{ _docID }} }}",
        gents_store::graphql::escape_graphql_string(session_doc_id)
    );
    txn.execute_client_signed_update(
        &mutation,
        &json!({ "input": { "relationships_pending": false } }),
        gents_protocol::schemas::AGENT_SESSION,
    )
    .await?;
    Ok(())
}

async fn update_session_metadata_in_txn(
    txn: &ConfigApplyTxn<'_>,
    session_doc_id: &str,
    session: &DiscoveredSession,
    provenance: &SessionProvenance,
    archive_imported: bool,
    now: &str,
) -> Result<()> {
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
    let mut input = json!({
        "closed_at": session.ended_at,
        "tags": tags,
        "provenance": provenance,
        "observation": observation,
    });
    if archive_imported {
        input["archived_at"] = json!(now);
        input["archive_revision"] = json!(1);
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

#[allow(clippy::too_many_arguments)]
async fn write_imported_turn_batch_in_txn(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    agent_did: &str,
    requester_did: Option<&str>,
    creator_did: &str,
    session: &DiscoveredSession,
    session_doc_id: &str,
    batch: &[DiscoveredTurn],
) -> Result<usize> {
    if batch.is_empty() {
        return Ok(0);
    }
    let first_seq = batch[0].sequence;
    let last_seq = batch[batch.len() - 1].sequence;
    let batch_source_key = format!(
        "ext:{}:{}:batch-{first_seq}-{last_seq}",
        session.source.as_str(),
        session.native_id,
    );
    let request_coord = format!("import:{}", session.session_id);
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
        node_did: node_did.to_owned(),
        requester_did: requester_did.map(str::to_owned),
        session_id: session.session_id.clone(),
        request_doc_id: request_coord,
        source: OutputSource::Authored {
            key: batch_source_key,
        },
        writer: OutputWriter::RequestExecution {
            execution_generation: format!("import:{}", session.session_id),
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
    let mut seg_vars = output_segment_create_variables(&segment)?;
    if let Some(input) = seg_vars.get_mut("input").and_then(Value::as_object_mut) {
        input.insert("session_doc_id".to_owned(), json!(session_doc_id));
        input.insert("agent_did".to_owned(), json!(agent_did));
        input.insert("creator_did".to_owned(), json!(creator_did));
        input.insert("parent_linked".to_owned(), json!(true));
    }
    let seg_res = txn
        .execute_client_signed_create(
            CREATE_AGENT_OUTPUT_SEGMENT_MUTATION,
            &seg_vars,
            gents_protocol::schemas::AGENT_OUTPUT_SEGMENT,
        )
        .await?;
    let seg_doc_id = gents_store::graphql::created_doc_id(&seg_res, "AgentOutputSegment")?;
    // `children` inherits `read` via `parent->read` from `AgentSession`; imported turns are immutable.
    txn.add_resource_relationship(
        "AgentOutputSegment",
        &seg_doc_id,
        "parent",
        "sessions",
        session_doc_id,
    )
    .await?;

    let mut msg_inputs = Vec::with_capacity(batch.len());
    for (idx, turn) in batch.iter().enumerate() {
        let stream = u32::try_from(idx).context("turn batch stream overflow")?;
        let message_key = format!(
            "ext:{}:{}:{}",
            session.source.as_str(),
            session.native_id,
            turn.sequence
        );
        let header = TranscriptMessage {
            message_key,
            session_id: session.session_id.clone(),
            node_did: node_did.to_owned(),
            requester_did: requester_did.map(str::to_owned),
            request_doc_id: None,
            publication: MessagePublication::ExternalImport {
                source: session.source.as_str().to_owned(),
                native_id: turn.native_id.clone(),
            },
            outcome: OutputOutcome::Complete,
            sequence: turn.sequence,
            role: turn.role,
            native_id: match turn.role {
                gents_protocol::output::MessageRole::Assistant => Some(turn.native_id.clone()),
                _ => None,
            },
            native_request_id: None,
            blocks: vec![MessageBlock::Text {
                text: PresentedPayload {
                    output: PayloadRef {
                        close_doc_id: seg_doc_id.clone(),
                        stream,
                    },
                    presentation: PayloadPresentation::Full,
                },
            }],
            created_at: turn.created_at.clone(),
        };
        let mut msg_vars = transcript_message_create_variables(&header)?;
        if let Some(input) = msg_vars.get_mut("input").and_then(Value::as_object_mut) {
            input.insert("session_doc_id".to_owned(), json!(session_doc_id));
            input.insert("agent_did".to_owned(), json!(agent_did));
            input.insert("creator_did".to_owned(), json!(creator_did));
            input.insert("parent_linked".to_owned(), json!(true));
        }
        msg_inputs.push(
            msg_vars
                .get("input")
                .cloned()
                .context("transcript message input missing")?,
        );
    }

    let doc_ids: Vec<String> = if txn.supports_batch_create() {
        let res = txn
            .execute_with_variables(
                CREATE_AGENT_MESSAGE_BATCH_MUTATION,
                &json!({ "input": msg_inputs }),
            )
            .await?;
        res.pointer("/data/create_AgentMessage")
            .and_then(Value::as_array)
            .context("batch create_AgentMessage missing array result")?
            .iter()
            .map(|row| {
                row.get("_docID")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .context("batch create_AgentMessage row missing _docID")
            })
            .collect::<Result<Vec<_>>>()?
    } else {
        let mut ids = Vec::with_capacity(msg_inputs.len());
        for input in msg_inputs {
            let msg_res = txn
                .execute_client_signed_create(
                    CREATE_AGENT_MESSAGE_MUTATION,
                    &json!({ "input": input }),
                    gents_protocol::schemas::AGENT_MESSAGE,
                )
                .await?;
            ids.push(gents_store::graphql::created_doc_id(
                &msg_res,
                "AgentMessage",
            )?);
        }
        ids
    };

    for msg_doc_id in &doc_ids {
        txn.add_resource_relationship(
            "AgentMessage",
            msg_doc_id,
            "parent",
            "sessions",
            session_doc_id,
        )
        .await?;
    }
    Ok(doc_ids.len())
}

async fn load_existing_sequences_in_txn(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    session_id: &str,
) -> Result<std::collections::BTreeSet<u32>> {
    let rendered = Query::select(Selection::owned("sequence"))
        .filter(Filter::all([
            Filter::eq(agent_message::NODE_DID, node_did),
            Filter::eq(agent_message::SESSION_ID, session_id),
        ]))
        .render();
    let response = txn
        .execute_with_variables(&rendered.document, &rendered.variables)
        .await?;
    let seqs = response
        .pointer("/data/AgentMessage")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|row| row.get("sequence").and_then(Value::as_u64))
        .filter_map(|seq| u32::try_from(seq).ok())
        .collect();
    Ok(seqs)
}
