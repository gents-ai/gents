use chrono::Utc;
use gents_documents::memory_chunking::load_memory_cuts_in_txn;
use gents_protocol::document_query::{
    fields::{agent_message, agent_request, agent_session, session_search_chunk},
    Filter, Query, Selection,
};
use gents_protocol::output::MessagePublication;
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_session::session::output::{
    access::ReadAccess,
    sequenced::{load_sequenced_messages_using, OutputReads, SequencedMessageFilter},
};
use gents_store::config_client::{ConfigAccess, ConfigApplyTxn};
use rapidhash::RapidHashSet;
use serde::Serialize;
use serde_json::Value;

use crate::external_import::chunking::{
    embed_chunks, load_active_chunk_state_in_txn, supersede_chunk_docs_in_txn,
    write_session_chunks_in_txn, ChunkIndexScope, PreparedChunk,
};

use super::chunk_text::{build_native_chunks, render_native_messages};
use super::policy::{
    classify_backlog, classify_watermark, decide_commit, decide_index, decide_rebuild, Backlog,
    CommitDecision, CutCheck, IndexDecision, RebuildDecision, RequestActivity, SessionContents,
    TailOwnership, TriggerKind, WatermarkCheck,
};

const MAX_COMMIT_RETRIES: usize = 3;
const SESSION_LIST_PAGE_LIMIT: u64 = 500;

#[derive(Debug, thiserror::Error)]
pub enum SessionIndexError {
    #[error("session search index store error: {0}")]
    Store(String),
    #[error("session search index embedding error: {0}")]
    Embed(String),
    #[error("session search index decode error: {0}")]
    Decode(String),
}

impl SessionIndexError {
    fn store(error: impl std::fmt::Display) -> Self {
        Self::Store(format!("{error:#}"))
    }
}

#[derive(Debug, Clone)]
pub struct SessionIndexTarget {
    pub session_doc_id: String,
    pub session_id: String,
    pub agent_did: String,
    pub requester_did: Option<String>,
    pub title: Option<String>,
}

#[derive(Debug, Clone)]
pub struct SessionIndexOptions {
    pub session_id: Option<String>,
    pub include_archived: bool,
    pub include_imported: bool,
    pub trigger: TriggerKind,
}

impl Default for SessionIndexOptions {
    fn default() -> Self {
        Self {
            session_id: None,
            include_archived: false,
            include_imported: false,
            trigger: TriggerKind::ExplicitReindex,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum SessionIndexOutcome {
    Skipped,
    Deferred,
    Indexed {
        chunks_written: usize,
        messages_indexed: usize,
        indexed_through_seq: i64,
    },
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct SessionIndexSummary {
    pub sessions_scanned: usize,
    pub sessions_indexed: usize,
    pub sessions_deferred: usize,
    pub sessions_skipped: usize,
    pub chunks_written: usize,
    pub messages_indexed: usize,
    pub failed_sessions: Vec<String>,
    pub errors: Vec<String>,
}

struct PreparedSessionBatch {
    cut: gents_documents::memory_chunking::ChunkCut,
    snapshot_watermark: u64,
    target_end_seq: i64,
    starting_chunk_index: i64,
    messages_count: usize,
    chunks: Vec<PreparedChunk>,
    /// The chunks a rebuild replaces, superseded in the transaction that
    /// writes `chunks`.
    superseded: Vec<String>,
}

enum PrepareResult {
    Skipped,
    Deferred,
    Ready(PreparedSessionBatch),
}

enum CommitAttempt {
    Committed(usize),
    AlreadyCovered,
    RetryFreshWatermark,
}

/// Index any unindexed tail of one session into `SessionSearchChunk` rows.
///
/// Reads committed `AgentMessage` rows after the active `SessionSearchChunk`
/// watermark in a read-only transaction, embeds chunks off-transaction, then
/// commits with a point-read watermark fence (`decide_commit`) so concurrent
/// daemon and explicit `reindex` passes never produce overlapping ranges.
pub async fn index_session(
    access: &ConfigAccess,
    node_did: &str,
    target: &SessionIndexTarget,
    trigger: TriggerKind,
) -> Result<SessionIndexOutcome, SessionIndexError> {
    for _attempt in 0..MAX_COMMIT_RETRIES {
        let prepared = match prepare_session_batch(access, node_did, target, trigger).await? {
            PrepareResult::Skipped => return Ok(SessionIndexOutcome::Skipped),
            PrepareResult::Deferred => return Ok(SessionIndexOutcome::Deferred),
            PrepareResult::Ready(batch) => batch,
        };

        let embeddings = embed_chunks(&prepared.chunks)
            .await
            .map_err(|error| SessionIndexError::Embed(format!("{error:#}")))?;

        let now = Utc::now().to_rfc3339();
        let commit =
            commit_session_batch(access, node_did, target, &prepared, &embeddings, &now).await?;

        match commit {
            CommitAttempt::Committed(chunks_written) => {
                return Ok(SessionIndexOutcome::Indexed {
                    chunks_written,
                    messages_indexed: prepared.messages_count,
                    indexed_through_seq: prepared.target_end_seq,
                });
            }
            CommitAttempt::AlreadyCovered => return Ok(SessionIndexOutcome::Skipped),
            CommitAttempt::RetryFreshWatermark => continue,
        }
    }
    Ok(SessionIndexOutcome::Skipped)
}

/// Index a specific list of `session_id`s visible to `access`.
pub async fn index_sessions_by_ids(
    access: &ConfigAccess,
    node_did: &str,
    session_ids: &[String],
    trigger: TriggerKind,
) -> Result<SessionIndexSummary, SessionIndexError> {
    if session_ids.is_empty() {
        return Ok(SessionIndexSummary::default());
    }
    let targets = load_targets_by_ids(access, node_did, session_ids).await?;
    run_targets(access, node_did, &targets, trigger).await
}

/// Sweep and index all authorized sessions matching `options`.
pub async fn reindex_sessions(
    access: &ConfigAccess,
    node_did: &str,
    options: &SessionIndexOptions,
) -> Result<SessionIndexSummary, SessionIndexError> {
    let targets = load_visible_targets(access, node_did, options).await?;
    run_targets(access, node_did, &targets, options.trigger).await
}

async fn run_targets(
    access: &ConfigAccess,
    node_did: &str,
    targets: &[SessionIndexTarget],
    trigger: TriggerKind,
) -> Result<SessionIndexSummary, SessionIndexError> {
    let mut summary = SessionIndexSummary::default();
    for target in targets {
        summary.sessions_scanned += 1;
        match index_session(access, node_did, target, trigger).await {
            Ok(SessionIndexOutcome::Indexed {
                chunks_written,
                messages_indexed,
                ..
            }) => {
                summary.sessions_indexed += 1;
                summary.chunks_written += chunks_written;
                summary.messages_indexed += messages_indexed;
            }
            Ok(SessionIndexOutcome::Deferred) => {
                summary.sessions_deferred += 1;
            }
            Ok(SessionIndexOutcome::Skipped) => {
                summary.sessions_skipped += 1;
            }
            Err(error) => {
                summary.failed_sessions.push(target.session_id.clone());
                summary
                    .errors
                    .push(format!("{}: {error}", target.session_id));
            }
        }
    }
    Ok(summary)
}

async fn prepare_session_batch(
    access: &ConfigAccess,
    node_did: &str,
    target: &SessionIndexTarget,
    trigger: TriggerKind,
) -> Result<PrepareResult, SessionIndexError> {
    let node_did_owned = node_did.to_owned();
    let target_owned = target.clone();
    access
        .transact_readonly("session_index.prepare", |txn| {
            let node_did = node_did_owned.clone();
            let target = target_owned.clone();
            Box::pin(async move {
                let chunk_state =
                    load_active_chunk_state_in_txn(txn, &node_did, &target.session_id).await?;
                let cut = load_memory_cuts_in_txn(txn, &node_did).await?.session;
                let check = chunk_state.check_cut(cut);
                let watermark = chunk_state.max_turn_end.unwrap_or(0).max(0) as u64;
                let start = if check == CutCheck::Stale {
                    0
                } else {
                    watermark
                };
                let mut tail_headers = load_tail_message_headers_in_txn(
                    txn,
                    &node_did,
                    &target.session_id,
                    start as i64,
                )
                .await?;
                if tail_headers.is_empty() {
                    return Ok::<_, anyhow::Error>(PrepareResult::Skipped);
                }
                let activity =
                    load_request_activity_in_txn(txn, &node_did, &target.session_id).await?;
                let contents = if tail_headers.iter().any(|header| header.is_external_import) {
                    SessionContents::HoldsImport
                } else {
                    SessionContents::Native
                };
                let rebuild =
                    decide_rebuild(check, activity, trigger, contents) == RebuildDecision::Rebuild;
                let snapshot_watermark = if rebuild { 0 } else { watermark };
                tail_headers.retain(|header| header.sequence > snapshot_watermark as i64);
                if tail_headers.is_empty() {
                    return Ok(PrepareResult::Skipped);
                }
                let after_sequence = u32::try_from(snapshot_watermark)
                    .ok()
                    .filter(|seq| *seq > 0);

                let ownership = if tail_headers.iter().all(|header| header.is_external_import) {
                    TailOwnership::ExternalImportOnly
                } else {
                    TailOwnership::Native
                };

                // Fast exit when policy skips regardless of backlog size (e.g.
                // background daemon observing an external-import-only tail).
                if !rebuild
                    && decide_index(Backlog::BatchReady, activity, trigger, ownership)
                        == IndexDecision::Skip
                {
                    return Ok(PrepareResult::Skipped);
                }

                let target_end_seq = tail_headers
                    .iter()
                    .map(|header| header.sequence)
                    .max()
                    .unwrap_or(snapshot_watermark as i64);

                let sequenced = load_sequenced_messages_using(
                    ReadAccess::Txn(txn),
                    &target.session_id,
                    &node_did,
                    target.requester_did.as_deref(),
                    SequencedMessageFilter {
                        after_sequence,
                        through_sequence: u32::try_from(target_end_seq).ok(),
                        exclude_request_doc_id: None,
                        replay_profile: None,
                        output_reads: if after_sequence.is_some() {
                            OutputReads::ReferencedSources
                        } else {
                            OutputReads::WholeRequests
                        },
                    },
                )
                .await?;

                let rendered = render_native_messages(&sequenced);
                let pending_chars: usize =
                    rendered.iter().map(|item| item.entry.chars().count()).sum();
                let backlog = classify_backlog(sequenced.len(), pending_chars, cut.chars());

                if !rebuild {
                    match decide_index(backlog, activity, trigger, ownership) {
                        IndexDecision::Skip => return Ok(PrepareResult::Skipped),
                        IndexDecision::Defer => return Ok(PrepareResult::Deferred),
                        IndexDecision::Flush => {}
                    }
                }

                if rendered.is_empty() {
                    return Ok(PrepareResult::Skipped);
                }

                let starting_chunk_index =
                    chunk_state.max_chunk_index.map_or(1, |max_idx| max_idx + 1);
                let mut chunks = build_native_chunks(
                    &target.session_id,
                    target.title.as_deref().filter(|_| {
                        starting_chunk_index == 1 || (rebuild && !chunk_state.has_overview)
                    }),
                    starting_chunk_index,
                    &rendered,
                    target_end_seq,
                    cut,
                );
                if !rebuild {
                    chunks
                        .retain(|chunk| !chunk_state.existing_hashes.contains(&chunk.content_hash));
                }
                if chunks.is_empty() {
                    return Ok(PrepareResult::Skipped);
                }
                for (offset, chunk) in chunks.iter_mut().enumerate() {
                    chunk.chunk_index = starting_chunk_index + offset as i64;
                }

                Ok(PrepareResult::Ready(PreparedSessionBatch {
                    cut,
                    snapshot_watermark,
                    target_end_seq,
                    starting_chunk_index,
                    messages_count: sequenced.len(),
                    chunks,
                    superseded: if rebuild {
                        chunk_state.cut_doc_ids()
                    } else {
                        Vec::new()
                    },
                }))
            })
        })
        .await
        .map_err(SessionIndexError::store)
}

async fn commit_session_batch(
    access: &ConfigAccess,
    node_did: &str,
    target: &SessionIndexTarget,
    batch: &PreparedSessionBatch,
    embeddings: &[Vec<f32>],
    created_at: &str,
) -> Result<CommitAttempt, SessionIndexError> {
    let node_did_owned = node_did.to_owned();
    let target_owned = target.clone();
    let chunks_owned = batch.chunks.clone();
    let superseded_owned = batch.superseded.clone();
    let embeddings_owned = embeddings.to_vec();
    let created_at_owned = created_at.to_owned();
    let creator_did_owned = access
        .actor_did()
        .ok_or_else(|| {
            SessionIndexError::Store(
                "authenticated actor DID required to write search chunks".into(),
            )
        })?
        .to_owned();
    let snapshot_watermark = batch.snapshot_watermark;
    let cut = batch.cut;
    let target_end_seq = batch.target_end_seq.max(0) as u64;
    let starting_chunk_index = batch.starting_chunk_index;

    access
        .transact_signed_conflict_rebuild("session_index.commit_chunks", |txn| {
            let node_did = node_did_owned.clone();
            let target = target_owned.clone();
            let chunks = chunks_owned.clone();
            let superseded = superseded_owned.clone();
            let embeddings = embeddings_owned.clone();
            let created_at = created_at_owned.clone();
            let creator_did = creator_did_owned.clone();
            Box::pin(async move {
                let probe = Query::select(Selection::owned("_docID turn_end superseded_at"))
                    .filter(
                        Filter::eq(session_search_chunk::NODE_DID, node_did.as_str())
                            .and(Filter::eq(
                                session_search_chunk::SESSION_ID,
                                target.session_id.as_str(),
                            ))
                            .and(Filter::eq(
                                session_search_chunk::CHUNK_INDEX,
                                starting_chunk_index,
                            ))
                            .and(gents_protocol::document_query::filed_under_session(
                                node_did.as_str(),
                                target.session_id.as_str(),
                            )),
                    )
                    .limit(1)
                    .render();
                let response = txn
                    .execute_with_variables(&probe.document, &probe.variables)
                    .await?;
                let existing_row = response.pointer("/data/SessionSearchChunk/0");
                let existing_turn_end = existing_row.map(|row| {
                    let active = row
                        .get("superseded_at")
                        .is_none_or(|val| val.is_null() || val.as_str().is_some_and(str::is_empty));
                    if !active {
                        return snapshot_watermark + 1;
                    }
                    row.get("turn_end")
                        .and_then(Value::as_i64)
                        .map_or(snapshot_watermark + 1, |seq| seq.max(0) as u64)
                });

                let current_watermark = match existing_turn_end {
                    None => snapshot_watermark,
                    Some(turn_end) => turn_end.max(snapshot_watermark + 1),
                };
                let check =
                    classify_watermark(snapshot_watermark, current_watermark, target_end_seq);
                let coverage = if check == WatermarkCheck::AlreadyCovered {
                    load_active_chunk_state_in_txn(txn, &node_did, &target.session_id)
                        .await?
                        .check_cut(cut)
                } else {
                    CutCheck::Current
                };
                match decide_commit(check, coverage) {
                    CommitDecision::DropCovered => {
                        return Ok::<_, anyhow::Error>(CommitAttempt::AlreadyCovered);
                    }
                    CommitDecision::RetryFromFreshWatermark => {
                        return Ok(CommitAttempt::RetryFreshWatermark);
                    }
                    CommitDecision::CommitChunks => {}
                }

                let scope = ChunkIndexScope {
                    node_did: &node_did,
                    session_id: &target.session_id,
                    session_doc_id: &target.session_doc_id,
                    agent_did: &target.agent_did,
                    requester_did: target.requester_did.as_deref(),
                    creator_did: &creator_did,
                    created_at: &created_at,
                };
                supersede_chunk_docs_in_txn(txn, &superseded, &created_at).await?;
                let written =
                    write_session_chunks_in_txn(txn, &scope, &chunks, &embeddings).await?;
                Ok(CommitAttempt::Committed(written))
            })
        })
        .await
        .map_err(SessionIndexError::store)
}

struct TailHeader {
    sequence: i64,
    is_external_import: bool,
}

async fn load_tail_message_headers_in_txn(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    session_id: &str,
    after_seq: i64,
) -> anyhow::Result<Vec<TailHeader>> {
    let filter = if after_seq > 0 {
        Filter::all([
            Filter::eq(agent_message::NODE_DID, node_did),
            Filter::eq(agent_message::SESSION_ID, session_id),
            gents_protocol::document_query::filed_under_session(node_did, session_id),
            Filter::gt(agent_message::SEQUENCE, after_seq),
        ])
    } else {
        Filter::all([
            Filter::eq(agent_message::NODE_DID, node_did),
            Filter::eq(agent_message::SESSION_ID, session_id),
            gents_protocol::document_query::filed_under_session(node_did, session_id),
        ])
    };
    let rendered = Query::select(Selection::owned("sequence publication"))
        .filter(filter)
        .render();
    let response = txn
        .execute_with_variables(&rendered.document, &rendered.variables)
        .await?;
    let rows = response
        .pointer("/data/AgentMessage")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut headers = Vec::with_capacity(rows.len());
    for row in rows {
        let Some(sequence) = row.get("sequence").and_then(Value::as_i64) else {
            continue;
        };
        let is_external_import = row
            .get("publication")
            .cloned()
            .and_then(|val| serde_json::from_value::<MessagePublication>(val).ok())
            .is_some_and(|pub_kind| matches!(pub_kind, MessagePublication::ExternalImport { .. }));
        headers.push(TailHeader {
            sequence,
            is_external_import,
        });
    }
    headers.sort_by_key(|header| header.sequence);
    Ok(headers)
}

async fn load_request_activity_in_txn(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    session_id: &str,
) -> anyhow::Result<RequestActivity> {
    let active_states = RequestLifecycleState::ALL
        .iter()
        .copied()
        .filter(|state| !state.is_terminal())
        .map(RequestLifecycleState::as_str);
    let rendered = Query::select(Selection::owned("lifecycle_state"))
        .filter(Filter::all([
            Filter::eq(agent_request::NODE_DID, node_did),
            Filter::eq(agent_request::SESSION_ID, session_id),
            gents_protocol::document_query::filed_under_session(node_did, session_id),
            Filter::any_of(agent_request::LIFECYCLE_STATE, active_states),
        ]))
        .limit(1)
        .render();
    let response = txn
        .execute_with_variables(&rendered.document, &rendered.variables)
        .await?;
    let has_active = response
        .pointer("/data/AgentRequest")
        .and_then(Value::as_array)
        .is_some_and(|rows| !rows.is_empty());
    Ok(if has_active {
        RequestActivity::Active
    } else {
        RequestActivity::Quiet
    })
}

async fn load_targets_by_ids(
    access: &ConfigAccess,
    node_did: &str,
    session_ids: &[String],
) -> Result<Vec<SessionIndexTarget>, SessionIndexError> {
    let mut unique_ids = RapidHashSet::default();
    let deduped: Vec<String> = session_ids
        .iter()
        .filter(|id| !id.is_empty() && unique_ids.insert((*id).clone()))
        .cloned()
        .collect();
    if deduped.is_empty() {
        return Ok(Vec::new());
    }
    let rendered = Query::select(Selection::owned(
        "_docID session_id agent_did requester_did title archived_at",
    ))
    .filter(Filter::all([
        Filter::eq(agent_session::NODE_DID, node_did),
        Filter::any_of(agent_session::SESSION_ID, &deduped),
    ]))
    .render();
    let response = access
        .read(&rendered)
        .await
        .map_err(SessionIndexError::store)?;
    Ok(parse_session_targets(&response, true, true))
}

async fn load_visible_targets(
    access: &ConfigAccess,
    node_did: &str,
    options: &SessionIndexOptions,
) -> Result<Vec<SessionIndexTarget>, SessionIndexError> {
    if let Some(session_id) = options.session_id.as_deref() {
        let rendered = Query::select(Selection::owned(
            "_docID session_id agent_did requester_did title archived_at provenance",
        ))
        .filter(
            Filter::eq(agent_session::NODE_DID, node_did)
                .and(Filter::eq(agent_session::SESSION_ID, session_id)),
        )
        .limit(1)
        .render();
        let response = access
            .read(&rendered)
            .await
            .map_err(SessionIndexError::store)?;
        return Ok(parse_session_targets(&response, true, true));
    }

    let mut targets = Vec::new();
    let mut offset: u64 = 0;
    loop {
        let filter = if options.include_archived {
            Filter::eq(agent_session::NODE_DID, node_did)
        } else {
            Filter::all([
                Filter::eq(agent_session::NODE_DID, node_did),
                Filter::is_null(agent_session::ARCHIVED_AT),
            ])
        };
        let rendered = Query::select(Selection::owned(
            "_docID session_id agent_did requester_did title archived_at provenance",
        ))
        .filter(filter)
        .limit(SESSION_LIST_PAGE_LIMIT)
        .offset(offset)
        .render();
        let response = access
            .read(&rendered)
            .await
            .map_err(SessionIndexError::store)?;
        let raw_count = response
            .pointer("/data/AgentSession")
            .and_then(Value::as_array)
            .map_or(0, Vec::len) as u64;
        targets.extend(parse_session_targets(
            &response,
            options.include_archived,
            options.include_imported,
        ));
        if raw_count < SESSION_LIST_PAGE_LIMIT {
            break;
        }
        offset += raw_count;
    }
    Ok(targets)
}

fn parse_session_targets(
    response: &Value,
    include_archived: bool,
    include_imported: bool,
) -> Vec<SessionIndexTarget> {
    let Some(rows) = response
        .pointer("/data/AgentSession")
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    rows.iter()
        .filter_map(|row| {
            if !include_archived
                && row
                    .get("archived_at")
                    .and_then(Value::as_str)
                    .is_some_and(|val| !val.is_empty())
            {
                return None;
            }
            if !include_imported
                && row
                    .pointer("/provenance/external_import")
                    .is_some_and(|val| !val.is_null())
            {
                return None;
            }
            let session_doc_id = row.get("_docID")?.as_str()?.to_owned();
            let session_id = row.get("session_id")?.as_str()?.to_owned();
            let agent_did = row.get("agent_did")?.as_str()?.to_owned();
            let requester_did = row
                .get("requester_did")
                .and_then(Value::as_str)
                .filter(|val| !val.is_empty())
                .map(str::to_owned);
            let title = row
                .pointer("/title/text")
                .and_then(Value::as_str)
                .or_else(|| row.get("title").and_then(Value::as_str))
                .map(str::to_owned);
            Some(SessionIndexTarget {
                session_doc_id,
                session_id,
                agent_did,
                requester_did,
                title,
            })
        })
        .collect()
}
