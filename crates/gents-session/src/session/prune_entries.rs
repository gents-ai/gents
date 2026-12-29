use anyhow::{Context, Result};
use gents_loop::compaction::prune_cursor::{
    decide_write, effective_prune_cursor, PinnedSourceMessage, PruneFact, PruneWriteOutcome,
};
use gents_protocol::transcript::TranscriptFactRef;
use serde::{Deserialize, Serialize};

/// Another writer appended a prune or compaction generation since this one was
/// read; the caller rebuilds from the winner.
#[derive(Debug, thiserror::Error)]
#[error("stale prune generation for session {session_id}")]
pub struct StalePruneGeneration {
    session_id: String,
}

impl StalePruneGeneration {
    pub fn occurs_in(error: &(dyn std::error::Error + 'static)) -> bool {
        gents_protocol::error_chain::find_source::<Self>(error).is_some()
    }
}

/// The same request retried a prune write at a predecessor generation with a
/// different payload or pinned source-message version set than the immutable
/// `PruneEntry` already committed there (Lean `Compaction.PruneCursor.decideWrite`).
#[derive(Debug, thiserror::Error)]
#[error(
    "prune integrity conflict for session {session_id} key {prune_key} (request {request_doc_id})"
)]
pub struct PruneIntegrityConflict {
    session_id: String,
    prune_key: String,
    request_doc_id: String,
}

impl PruneIntegrityConflict {
    pub fn occurs_in(error: &(dyn std::error::Error + 'static)) -> bool {
        gents_protocol::error_chain::find_source::<Self>(error).is_some()
    }
}

/// The prune cursor does not strictly advance past prior prune/compaction
/// cursors, crosses into the active request, splits a tool call/result pair, or
/// names no stored message of its session.
#[derive(Debug, thiserror::Error)]
#[error("invalid prune cursor {cursor} for session {session_id}")]
pub struct InvalidPruneCursor {
    session_id: String,
    cursor: u32,
}

impl InvalidPruneCursor {
    pub fn occurs_in(error: &(dyn std::error::Error + 'static)) -> bool {
        gents_protocol::error_chain::find_source::<Self>(error).is_some()
    }
}

/// The pinned source-message versions disagree with the stored transcript range.
#[derive(Debug, thiserror::Error)]
#[error("invalid prune source message versions for session {session_id} at cursor {cursor}")]
pub struct InvalidPruneSourceVersions {
    session_id: String,
    cursor: u32,
}

impl InvalidPruneSourceVersions {
    pub fn occurs_in(error: &(dyn std::error::Error + 'static)) -> bool {
        gents_protocol::error_chain::find_source::<Self>(error).is_some()
    }
}

/// The candidate prune does not reclaim at least `COLD_MIN_RECLAIM_BYTES`.
#[derive(Debug, thiserror::Error)]
#[error(
    "prune bytes_reclaimed {bytes_reclaimed} below cold reclaim floor for session {session_id}"
)]
pub struct PruneBelowReclaimFloor {
    session_id: String,
    bytes_reclaimed: usize,
}

impl PruneBelowReclaimFloor {
    pub fn occurs_in(error: &(dyn std::error::Error + 'static)) -> bool {
        gents_protocol::error_chain::find_source::<Self>(error).is_some()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PruneEntry {
    pub prune_key: String,
    pub session_id: String,
    pub request_id: String,
    pub request_doc_id: String,
    pub sequence: u32,
    pub pruned_through_sequence: u32,
    pub compaction_generation_len: usize,
    pub messages_pruned: u32,
    pub bytes_reclaimed: usize,
    #[serde(default)]
    pub source_message_versions: Vec<TranscriptFactRef>,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PromptPruneState {
    pub entries: Vec<PruneEntry>,
    pub latest_prune_cursor: Option<u32>,
    /// Effective sticky pruning cursor after compaction subsumption
    /// (`Lean Compaction.PruneCursor.effectivePruneCursor`).
    pub effective_prune_cursor: Option<u32>,
    pub generation_len: usize,
    /// False when a background transcript cutoff selected an older compatible
    /// prune generation.
    pub is_latest_generation: bool,
}

#[derive(Clone, Deserialize)]
struct StoredPruneRow {
    prune_key: String,
    session_id: String,
    #[serde(default)]
    request_id: String,
    #[serde(default)]
    request_doc_id: String,
    sequence: u32,
    pruned_through_sequence: u32,
    compaction_generation_len: i64,
    messages_pruned: u32,
    bytes_reclaimed: i64,
    #[serde(
        default,
        deserialize_with = "gents_documents::deserialize_default_on_null"
    )]
    source_message_versions: Vec<TranscriptFactRef>,
    #[serde(default)]
    created_at: String,
}

impl StoredPruneRow {
    fn into_entry(self) -> Result<PruneEntry> {
        let compaction_generation_len = usize::try_from(self.compaction_generation_len)
            .context("PruneEntry compaction_generation_len must be non-negative")?;
        let bytes_reclaimed = usize::try_from(self.bytes_reclaimed)
            .context("PruneEntry bytes_reclaimed must be non-negative")?;
        Ok(PruneEntry {
            prune_key: self.prune_key,
            session_id: self.session_id,
            request_id: self.request_id,
            request_doc_id: self.request_doc_id,
            sequence: self.sequence,
            pruned_through_sequence: self.pruned_through_sequence,
            compaction_generation_len,
            messages_pruned: self.messages_pruned,
            bytes_reclaimed,
            source_message_versions: self.source_message_versions,
            created_at: self.created_at,
        })
    }
}

#[derive(Deserialize)]
struct CompactionTipRow {
    compaction_key: String,
    sequence: u32,
    #[serde(default)]
    compacted_through_sequence: Option<u32>,
}

pub fn prune_key(
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
    sequence: u32,
) -> String {
    format!(
        "prune:{}",
        serde_json::to_string(&(node_did, session_id, requester_did, sequence))
            .expect("session scope serializes")
    )
}

fn validate_prune_chain(
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
    entries: &[PruneEntry],
) -> Result<()> {
    let mut prior_cursor = None::<u32>;
    for (index, entry) in entries.iter().enumerate() {
        let expected_sequence = u32::try_from(index + 1).context("prune sequence overflow")?;
        let expected_key = prune_key(node_did, session_id, requester_did, expected_sequence);
        anyhow::ensure!(
            entry.sequence == expected_sequence && entry.prune_key == expected_key,
            "ambiguous prune chain for session {session_id}: expected {expected_key}, found {} at sequence {}",
            entry.prune_key,
            entry.sequence
        );
        anyhow::ensure!(
            prior_cursor.is_none_or(|prior| entry.pruned_through_sequence > prior),
            "prune cursor regression for session {session_id} at sequence {}",
            entry.sequence
        );
        validate_pinned_versions(
            session_id,
            entry.sequence,
            prior_cursor,
            entry.pruned_through_sequence,
            &entry.source_message_versions,
        )?;
        prior_cursor = Some(entry.pruned_through_sequence);
    }
    Ok(())
}

fn validate_pinned_versions(
    session_id: &str,
    entry_sequence: u32,
    prior_cursor: Option<u32>,
    cursor: u32,
    versions: &[TranscriptFactRef],
) -> Result<()> {
    anyhow::ensure!(
        !versions.is_empty(),
        "prune entry for session {session_id} at sequence {entry_sequence} has empty source_message_versions"
    );
    let mut previous_sequence = None::<i64>;
    for fact in versions {
        anyhow::ensure!(
            !fact.doc_id.trim().is_empty() && !fact.commit_cid.trim().is_empty(),
            "prune entry for session {session_id} at sequence {entry_sequence} has blank pinned source version"
        );
        anyhow::ensure!(
            prior_cursor.is_none_or(|prior| fact.sequence > i64::from(prior))
                && fact.sequence <= i64::from(cursor),
            "prune entry for session {session_id} at sequence {entry_sequence} pins out-of-range source message sequence {}",
            fact.sequence
        );
        anyhow::ensure!(
            previous_sequence.is_none_or(|prev| fact.sequence > prev),
            "prune entry for session {session_id} at sequence {entry_sequence} has non-increasing source message versions"
        );
        previous_sequence = Some(fact.sequence);
    }
    anyhow::ensure!(
        previous_sequence == Some(i64::from(cursor)),
        "prune entry for session {session_id} at sequence {entry_sequence} pinned versions do not end at cursor {cursor}"
    );
    Ok(())
}

fn to_pinned(fact: &TranscriptFactRef) -> Result<PinnedSourceMessage> {
    Ok(PinnedSourceMessage {
        doc_id: fact.doc_id.clone(),
        sequence: u64::try_from(fact.sequence)
            .context("pinned source message sequence must be non-negative")?,
        commit_cid: fact.commit_cid.clone(),
    })
}

fn entry_to_fact(entry: &PruneEntry) -> Result<PruneFact> {
    Ok(PruneFact {
        request_doc_id: entry.request_doc_id.clone(),
        pruned_through_sequence: u64::from(entry.pruned_through_sequence),
        compaction_generation_len: entry.compaction_generation_len as u64,
        messages_pruned: u64::from(entry.messages_pruned),
        bytes_reclaimed: entry.bytes_reclaimed as u64,
        source_messages: entry
            .source_message_versions
            .iter()
            .map(to_pinned)
            .collect::<Result<Vec<_>>>()?,
    })
}

fn prune_select_query(
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
) -> gents_protocol::document_query::Rendered {
    use gents_protocol::document_query::{
        fields::prune_entry as fields, session_scope, Direction, Query, Selection,
    };
    Query::select(
        Selection::new()
            .field(fields::PRUNE_KEY)
            .field(fields::SESSION_ID)
            .field(fields::REQUEST_ID)
            .field(fields::REQUEST_DOC_ID)
            .field(fields::SEQUENCE)
            .field(fields::PRUNED_THROUGH_SEQUENCE)
            .field(fields::COMPACTION_GENERATION_LEN)
            .field(fields::MESSAGES_PRUNED)
            .field(fields::BYTES_RECLAIMED)
            .field(fields::SOURCE_MESSAGE_VERSIONS)
            .field(fields::CREATED_AT),
    )
    .filter(session_scope(node_did, session_id, requester_did))
    .order_by(fields::SEQUENCE, Direction::Asc)
    .render()
}

pub async fn load_prompt_prune_state_with_access(
    access: &gents_store::config_client::ConfigAccess,
    session_id: &str,
    node_did: &str,
    requester_did: Option<&str>,
    through_sequence: Option<u32>,
    compaction_cursor: Option<u32>,
) -> Result<PromptPruneState> {
    let query = prune_select_query(node_did, session_id, requester_did);
    let resp = access
        .transact_readonly("session.load_prompt_prune_state", |txn| {
            Box::pin(txn.run(&query))
        })
        .await?;
    let rows: Vec<StoredPruneRow> = match resp.pointer("/data/PruneEntry") {
        Some(value) => serde_json::from_value(value.clone())?,
        None => anyhow::bail!("prune state query omitted rows"),
    };
    let entries = rows
        .into_iter()
        .map(StoredPruneRow::into_entry)
        .collect::<Result<Vec<_>>>()?;
    validate_prune_chain(node_did, session_id, requester_did, &entries)?;
    let active_len = through_sequence.map_or(entries.len(), |cutoff| {
        entries
            .iter()
            .rposition(|row| row.pruned_through_sequence <= cutoff)
            .map_or(0, |index| index + 1)
    });
    let active_entries = entries[..active_len].to_vec();
    let facts = active_entries
        .iter()
        .map(entry_to_fact)
        .collect::<Result<Vec<_>>>()?;
    let latest_prune_cursor = active_entries.last().map(|e| e.pruned_through_sequence);
    let effective = effective_prune_cursor(compaction_cursor.map(u64::from), &facts)
        .map(|seq| u32::try_from(seq).context("effective prune cursor overflowed u32"))
        .transpose()?;
    Ok(PromptPruneState {
        generation_len: active_entries.len(),
        is_latest_generation: active_len == entries.len(),
        entries: active_entries,
        latest_prune_cursor,
        effective_prune_cursor: effective,
    })
}

/// Host-observed child tool names invoked by plugin calls (such as `script`)
/// within the session, keyed by the parent `AgentToolCall.tool_call_id`.
/// Lets the runtime inherit tool-protection for plugin gateway calls without
/// parsing guest scripts.
pub async fn load_plugin_child_tool_names(
    access: &gents_store::config_client::ConfigAccess,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
    parent_tool_call_ids: &[String],
) -> Result<rapidhash::RapidHashMap<String, Vec<String>>> {
    use gents_protocol::document_query::{
        fields::agent_tool_call as fields, session_scope, Filter, Query, Selection,
    };
    let mut by_parent_call_id = rapidhash::RapidHashMap::default();
    if parent_tool_call_ids.is_empty() {
        return Ok(by_parent_call_id);
    }
    let parent_query = Query::select(
        Selection::new()
            .field(fields::DOC_ID)
            .field(fields::TOOL_CALL_ID),
    )
    .filter(session_scope(node_did, session_id, requester_did))
    .filter(Filter::any_of(fields::TOOL_CALL_ID, parent_tool_call_ids))
    .render();
    let parent_resp = access
        .transact_readonly("session.load_plugin_parent_tool_calls", |txn| {
            Box::pin(txn.run(&parent_query))
        })
        .await?;
    let parent_rows = parent_resp
        .pointer("/data/AgentToolCall")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut doc_to_call_id = rapidhash::RapidHashMap::default();
    let mut parent_doc_ids = Vec::with_capacity(parent_rows.len());
    for row in parent_rows {
        let Some(doc_id) = row.get("_docID").and_then(serde_json::Value::as_str) else {
            continue;
        };
        let Some(call_id) = row.get("tool_call_id").and_then(serde_json::Value::as_str) else {
            continue;
        };
        doc_to_call_id.insert(doc_id.to_owned(), call_id.to_owned());
        parent_doc_ids.push(doc_id.to_owned());
    }
    if parent_doc_ids.is_empty() {
        return Ok(by_parent_call_id);
    }
    let mut visited = rapidhash::RapidHashSet::default();
    let mut frontier = Vec::with_capacity(parent_doc_ids.len());
    for doc_id in parent_doc_ids {
        if visited.insert(doc_id.clone()) {
            frontier.push(doc_id);
        }
    }
    for _ in 0..gents_protocol::plugin_tool_call_limits::MAX_COMPOSITION_DEPTH {
        if frontier.is_empty() {
            break;
        }
        let child_query = Query::select(
            Selection::new()
                .field(fields::DOC_ID)
                .field(fields::PLUGIN_PARENT_TOOL_CALL_DOC_ID)
                .field(fields::TOOL_NAME),
        )
        .filter(session_scope(node_did, session_id, requester_did))
        .filter(Filter::any_of(
            fields::PLUGIN_PARENT_TOOL_CALL_DOC_ID,
            &frontier,
        ))
        .render();
        let child_resp = access
            .transact_readonly("session.load_plugin_child_tool_names", |txn| {
                Box::pin(txn.run(&child_query))
            })
            .await?;
        let child_rows = child_resp
            .pointer("/data/AgentToolCall")
            .and_then(serde_json::Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut next_frontier = Vec::new();
        for row in child_rows {
            let Some(parent_doc_id) = row
                .get("plugin_parent_tool_call_doc_id")
                .and_then(serde_json::Value::as_str)
            else {
                continue;
            };
            let Some(tool_name) = row.get("tool_name").and_then(serde_json::Value::as_str) else {
                continue;
            };
            let Some(root_call_id) = doc_to_call_id.get(parent_doc_id).cloned() else {
                continue;
            };
            by_parent_call_id
                .entry(root_call_id.clone())
                .or_insert_with(Vec::new)
                .push(tool_name.to_owned());
            if let Some(child_doc_id) = row.get("_docID").and_then(serde_json::Value::as_str) {
                if visited.insert(child_doc_id.to_owned()) {
                    doc_to_call_id.insert(child_doc_id.to_owned(), root_call_id);
                    next_frontier.push(child_doc_id.to_owned());
                }
            }
        }
        frontier = next_frontier;
    }
    Ok(by_parent_call_id)
}

#[derive(Clone, Copy)]
pub struct NewSessionPrune<'a> {
    pub agent_did: &'a str,
    pub session_id: &'a str,
    pub node_did: &'a str,
    pub requester_did: Option<&'a str>,
    pub request_id: &'a str,
    pub request_doc_id: &'a str,
    pub pruned_through_sequence: u32,
    pub compaction_generation_len: usize,
    pub expected_prune_generation_len: usize,
    pub active_request_min_seq: Option<u32>,
    pub pair_safe: bool,
    pub messages_pruned: u32,
    pub bytes_reclaimed: usize,
}

async fn load_stored_message_versions_through_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
    through_sequence: u32,
) -> Result<Vec<TranscriptFactRef>> {
    use gents_protocol::document_query::{
        fields::agent_message, session_scope, Direction, Filter, Query, Selection,
    };
    let query = Query::select(Selection::owned(
        "_docID sequence _version { cid height fieldName }",
    ))
    .filter(session_scope(node_did, session_id, requester_did))
    .filter(Filter::le(agent_message::SEQUENCE, through_sequence))
    .order_by(agent_message::SEQUENCE, Direction::Asc)
    .render();
    let response = txn.run(&query).await?;
    let rows = response
        .pointer("/data/AgentMessage")
        .and_then(serde_json::Value::as_array)
        .context("prune source message query omitted rows")?;
    let mut stored = Vec::with_capacity(rows.len());
    let mut previous_sequence = None::<i64>;
    for row in rows {
        let doc_id = row
            .get("_docID")
            .and_then(serde_json::Value::as_str)
            .filter(|id| !id.trim().is_empty())
            .context("prune source AgentMessage omitted _docID")?;
        let sequence = row
            .get("sequence")
            .and_then(serde_json::Value::as_i64)
            .with_context(|| format!("prune source AgentMessage {doc_id} omitted sequence"))?;
        anyhow::ensure!(
            previous_sequence.is_none_or(|prev| sequence > prev),
            "prune source AgentMessage {doc_id} has non-increasing sequence {sequence}"
        );
        let commit = gents_store::graphql::document_composite_version(
            row,
            &format!("prune source AgentMessage {doc_id}"),
        )?
        .with_context(|| format!("prune source AgentMessage {doc_id} has no composite commit"))?;
        anyhow::ensure!(
            !commit.cid.trim().is_empty(),
            "prune source AgentMessage {doc_id} has blank composite commit CID"
        );
        stored.push(TranscriptFactRef {
            doc_id: doc_id.to_owned(),
            sequence,
            commit_cid: commit.cid,
        });
        previous_sequence = Some(sequence);
    }
    Ok(stored)
}

pub async fn save_prune_entry_with_access(
    access: &gents_store::config_client::ConfigAccess,
    input: NewSessionPrune<'_>,
) -> Result<PruneEntry> {
    let NewSessionPrune {
        agent_did,
        session_id,
        node_did,
        requester_did,
        request_id,
        request_doc_id,
        pruned_through_sequence,
        compaction_generation_len,
        expected_prune_generation_len,
        active_request_min_seq,
        pair_safe,
        messages_pruned,
        bytes_reclaimed,
    } = input;
    access
        .transact_idempotent(
            gents_store::config_client::IdempotentTransactionRetry::Standard,
            "session.save_prune_entry",
            move |txn| {
                Box::pin(async move {
                    let (session_doc_id, selected_agent) =
                        gents_store::config_client::session_children::agent_session_child_binding_in_txn(
                            txn,
                            node_did,
                            session_id,
                            requester_did,
                        )
                        .await?;
                    anyhow::ensure!(
                        selected_agent == agent_did,
                        "prune agent differs from session agent"
                    );

                    let prune_query = prune_select_query(node_did, session_id, requester_did);
                    let prune_value = txn.run(&prune_query).await?;
                    let stored_prune_rows: Vec<StoredPruneRow> = serde_json::from_value(
                        prune_value
                            .get("data")
                            .and_then(|data| data.get("PruneEntry"))
                            .cloned()
                            .unwrap_or_else(|| serde_json::json!([])),
                    )?;
                    let entries = stored_prune_rows
                        .into_iter()
                        .map(StoredPruneRow::into_entry)
                        .collect::<Result<Vec<_>>>()?;
                    validate_prune_chain(node_did, session_id, requester_did, &entries)?;

                    let compaction_query = {
                        use gents_protocol::document_query::{
                            fields::compaction_entry as fields, session_scope, Direction, Query,
                            Selection,
                        };
                        Query::select(
                            Selection::new()
                                .field(fields::COMPACTION_KEY)
                                .field(fields::SEQUENCE)
                                .field(fields::COMPACTED_THROUGH_SEQUENCE),
                        )
                        .filter(session_scope(node_did, session_id, requester_did))
                        .order_by(fields::SEQUENCE, Direction::Asc)
                        .render()
                    };
                    let compaction_value = txn.run(&compaction_query).await?;
                    let compaction_rows: Vec<CompactionTipRow> = serde_json::from_value(
                        compaction_value
                            .get("data")
                            .and_then(|data| data.get("CompactionEntry"))
                            .cloned()
                            .unwrap_or_else(|| serde_json::json!([])),
                    )?;
                    for (index, row) in compaction_rows.iter().enumerate() {
                        let expected_seq = u32::try_from(index + 1)
                            .context("compaction sequence overflow")?;
                        let expected_key = super::compaction_entries::compaction_key(
                            node_did,
                            session_id,
                            requester_did,
                            expected_seq,
                        );
                        anyhow::ensure!(
                            row.sequence == expected_seq && row.compaction_key == expected_key,
                            "ambiguous compaction chain for session {session_id}"
                        );
                    }
                    let actual_compaction_gen_len = compaction_rows.len() as u64;
                    let compaction_cursor = compaction_rows
                        .last()
                        .and_then(|row| row.compacted_through_sequence);

                    let stored_refs = load_stored_message_versions_through_in_txn(
                        txn,
                        node_did,
                        session_id,
                        requester_did,
                        pruned_through_sequence,
                    )
                    .await?;
                    let stored_pinned = stored_refs
                        .iter()
                        .map(to_pinned)
                        .collect::<Result<Vec<_>>>()?;

                    let predecessor_prune_cursor = if expected_prune_generation_len > 0 {
                        entries
                            .get(expected_prune_generation_len - 1)
                            .map(|row| row.pruned_through_sequence)
                    } else {
                        None
                    };
                    let effective_prior_for_candidate =
                        match (compaction_cursor, predecessor_prune_cursor) {
                            (Some(cc), Some(pp)) => Some(cc.max(pp)),
                            (Some(cc), None) => Some(cc),
                            (None, Some(pp)) => Some(pp),
                            (None, None) => None,
                        };
                    let source_message_versions: Vec<TranscriptFactRef> = stored_refs
                        .iter()
                        .filter(|m| {
                            effective_prior_for_candidate
                                .is_none_or(|prior| m.sequence > i64::from(prior))
                                && m.sequence <= i64::from(pruned_through_sequence)
                        })
                        .cloned()
                        .collect();

                    let chain_facts = entries
                        .iter()
                        .map(entry_to_fact)
                        .collect::<Result<Vec<_>>>()?;
                    let candidate_fact = PruneFact {
                        request_doc_id: request_doc_id.to_owned(),
                        pruned_through_sequence: u64::from(pruned_through_sequence),
                        compaction_generation_len: compaction_generation_len as u64,
                        messages_pruned: u64::from(messages_pruned),
                        bytes_reclaimed: bytes_reclaimed as u64,
                        source_messages: source_message_versions
                            .iter()
                            .map(to_pinned)
                            .collect::<Result<Vec<_>>>()?,
                    };

                    match decide_write(
                        &chain_facts,
                        expected_prune_generation_len,
                        actual_compaction_gen_len,
                        compaction_cursor.map(u64::from),
                        active_request_min_seq.map(u64::from),
                        pair_safe,
                        &candidate_fact,
                        &stored_pinned,
                    ) {
                        PruneWriteOutcome::Create => {
                            let sequence = u32::try_from(entries.len() + 1)
                                .context("prune sequence overflow")?;
                            let key = prune_key(node_did, session_id, requester_did, sequence);
                            let created_at = chrono::Utc::now()
                                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
                            let source_versions_json =
                                serde_json::to_value(&source_message_versions)?;
                            use gents_protocol::document_query::{
                                fields::prune_entry as fields, Create, Input,
                            };
                            let mutation_input = Input::new()
                                .set(fields::FILED_UNDER_ID, &session_doc_id)
.set(fields::PRUNE_KEY, &key)
                                .set(fields::SESSION_ID, session_id)
                                .set(fields::NODE_DID, node_did)
                                .set(fields::REQUEST_ID, request_id)
                                .set(fields::REQUEST_DOC_ID, request_doc_id)
                                .set(fields::SEQUENCE, sequence)
                                .set(fields::PRUNED_THROUGH_SEQUENCE, pruned_through_sequence)
                                .set(
                                    fields::COMPACTION_GENERATION_LEN,
                                    compaction_generation_len,
                                )
                                .set(fields::MESSAGES_PRUNED, messages_pruned)
                                .set(fields::BYTES_RECLAIMED, bytes_reclaimed)
                                .set(fields::SOURCE_MESSAGE_VERSIONS, source_versions_json)
                                .set(fields::CREATED_AT, &created_at);
                            let mutation_input =
                                match requester_did.map(str::trim).filter(|did| !did.is_empty()) {
                                    Some(did) => mutation_input.set(fields::REQUESTER_DID, did),
                                    None => mutation_input,
                                };
                            let mutation = Create::new(mutation_input).render();
                            let response = txn.run(&mutation).await?;
                            let doc_id =
                                gents_store::graphql::created_doc_id(&response, "PruneEntry")?;
                            txn.add_resource_relationship(
                                "PruneEntry",
                                &doc_id,
                                "parent",
                                "sessions",
                                &session_doc_id,
                            )
                            .await?;
                            Ok::<_, anyhow::Error>(PruneEntry {
                                prune_key: key,
                                session_id: session_id.to_owned(),
                                request_id: request_id.to_owned(),
                                request_doc_id: request_doc_id.to_owned(),
                                sequence,
                                pruned_through_sequence,
                                compaction_generation_len,
                                messages_pruned,
                                bytes_reclaimed,
                                source_message_versions,
                                created_at,
                            })
                        }
                        PruneWriteOutcome::IdempotentReplay => Ok(entries
                            .get(expected_prune_generation_len)
                            .cloned()
                            .context("idempotent prune replay missing persisted entry")?),
                        PruneWriteOutcome::StaleGeneration => Err(StalePruneGeneration {
                            session_id: session_id.to_owned(),
                        }
                        .into()),
                        PruneWriteOutcome::IntegrityConflict => {
                            let existing_key = entries
                                .get(expected_prune_generation_len)
                                .map(|entry| entry.prune_key.clone())
                                .unwrap_or_default();
                            Err(PruneIntegrityConflict {
                                session_id: session_id.to_owned(),
                                prune_key: existing_key,
                                request_doc_id: request_doc_id.to_owned(),
                            }
                            .into())
                        }
                        PruneWriteOutcome::InvalidCursor => Err(InvalidPruneCursor {
                            session_id: session_id.to_owned(),
                            cursor: pruned_through_sequence,
                        }
                        .into()),
                        PruneWriteOutcome::InvalidSourceVersions => {
                            Err(InvalidPruneSourceVersions {
                                session_id: session_id.to_owned(),
                                cursor: pruned_through_sequence,
                            }
                            .into())
                        }
                        PruneWriteOutcome::BelowReclaimFloor => Err(PruneBelowReclaimFloor {
                            session_id: session_id.to_owned(),
                            bytes_reclaimed,
                        }
                        .into()),
                    }
                })
            },
        )
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::AgentHome;
    use gents_loop::compaction::prune_cursor::COLD_MIN_RECLAIM_BYTES;
    use gents_store::identity::NodeIdentity as _;

    #[nuclei::test]
    async fn prune_entry_commit_idempotent_replay_conflict_stale_and_subsumption() {
        let home = AgentHome::start("prune-entry").await;
        let session_id = "sess-prune-1";
        let access = &home.agent_access;
        let requester_did = Some(home.user.did());

        crate::session::publish_signed_history(
            &home.home,
            &home.user,
            &home.user_access,
            &home.binding,
            session_id,
            &[
                "hello".to_owned(),
                "second turn".to_owned(),
                "third turn".to_owned(),
                "fourth turn".to_owned(),
            ],
        )
        .await;

        let empty = load_prompt_prune_state_with_access(
            access,
            session_id,
            home.node_did(),
            requester_did,
            None,
            None,
        )
        .await
        .expect("load empty prune state");
        assert_eq!(empty.effective_prune_cursor, None);
        assert_eq!(empty.generation_len, 0);

        let below_floor = save_prune_entry_with_access(
            access,
            NewSessionPrune {
                agent_did: home.agent_did(),
                session_id,
                node_did: home.node_did(),
                requester_did,
                request_id: "req-1",
                request_doc_id: "req-doc-1",
                pruned_through_sequence: 2,
                compaction_generation_len: 0,
                expected_prune_generation_len: 0,
                active_request_min_seq: Some(3),
                pair_safe: true,
                messages_pruned: 1,
                bytes_reclaimed: COLD_MIN_RECLAIM_BYTES - 1,
            },
        )
        .await
        .expect_err("below reclaim floor must be refused");
        assert!(PruneBelowReclaimFloor::occurs_in(below_floor.as_ref()));

        let created = save_prune_entry_with_access(
            access,
            NewSessionPrune {
                agent_did: home.agent_did(),
                session_id,
                node_did: home.node_did(),
                requester_did,
                request_id: "req-1",
                request_doc_id: "req-doc-1",
                pruned_through_sequence: 2,
                compaction_generation_len: 0,
                expected_prune_generation_len: 0,
                active_request_min_seq: Some(3),
                pair_safe: true,
                messages_pruned: 1,
                bytes_reclaimed: COLD_MIN_RECLAIM_BYTES,
            },
        )
        .await
        .expect("commit first PruneEntry");
        assert_eq!(created.sequence, 1);
        assert_eq!(created.pruned_through_sequence, 2);
        assert_eq!(created.source_message_versions.len(), 2);

        // Idempotent replay with identical inputs returns the existing entry.
        let replayed = save_prune_entry_with_access(
            access,
            NewSessionPrune {
                agent_did: home.agent_did(),
                session_id,
                node_did: home.node_did(),
                requester_did,
                request_id: "req-1",
                request_doc_id: "req-doc-1",
                pruned_through_sequence: 2,
                compaction_generation_len: 0,
                expected_prune_generation_len: 0,
                active_request_min_seq: Some(3),
                pair_safe: true,
                messages_pruned: 1,
                bytes_reclaimed: COLD_MIN_RECLAIM_BYTES,
            },
        )
        .await
        .expect("idempotent replay must succeed");
        assert_eq!(replayed, created);

        // Same request retrying with different payload is an integrity conflict.
        let conflict = save_prune_entry_with_access(
            access,
            NewSessionPrune {
                agent_did: home.agent_did(),
                session_id,
                node_did: home.node_did(),
                requester_did,
                request_id: "req-1",
                request_doc_id: "req-doc-1",
                pruned_through_sequence: 2,
                compaction_generation_len: 0,
                expected_prune_generation_len: 0,
                active_request_min_seq: Some(3),
                pair_safe: true,
                messages_pruned: 2,
                bytes_reclaimed: COLD_MIN_RECLAIM_BYTES + 100,
            },
        )
        .await
        .expect_err("different payload for same request must conflict");
        assert!(PruneIntegrityConflict::occurs_in(conflict.as_ref()));

        // Different request with stale generation returns StalePruneGeneration.
        let stale = save_prune_entry_with_access(
            access,
            NewSessionPrune {
                agent_did: home.agent_did(),
                session_id,
                node_did: home.node_did(),
                requester_did,
                request_id: "req-2",
                request_doc_id: "req-doc-2",
                pruned_through_sequence: 3,
                compaction_generation_len: 0,
                expected_prune_generation_len: 0,
                active_request_min_seq: Some(4),
                pair_safe: true,
                messages_pruned: 1,
                bytes_reclaimed: COLD_MIN_RECLAIM_BYTES,
            },
        )
        .await
        .expect_err("stale generation must be refused");
        assert!(StalePruneGeneration::occurs_in(stale.as_ref()));

        // Loaded state reflects cursor 2 while compaction_cursor is None or < 2,
        // and becomes None once compaction subsumes cursor 2.
        let loaded = load_prompt_prune_state_with_access(
            access,
            session_id,
            home.node_did(),
            requester_did,
            None,
            None,
        )
        .await
        .expect("load active prune state");
        assert_eq!(loaded.effective_prune_cursor, Some(2));
        assert_eq!(loaded.generation_len, 1);

        let subsumed = load_prompt_prune_state_with_access(
            access,
            session_id,
            home.node_did(),
            requester_did,
            None,
            Some(2),
        )
        .await
        .expect("load subsumed prune state");
        assert_eq!(subsumed.effective_prune_cursor, None);
        assert_eq!(subsumed.latest_prune_cursor, Some(2));
    }
}
