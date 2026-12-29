use std::collections::BTreeSet;

use anyhow::{Context, Result};
use gents_protocol::output::{
    MediaBlock, MediaData, MessageBlock, MessagePublication, MessageRole, SourceClose,
    TranscriptMessage,
};
use gents_protocol::request_input::{AttachmentKey, MAX_ATTACHMENT_ENCODED_BYTES};
use gents_protocol::request_lifecycle::RequestLifecycleState;
use serde_json::{json, Value};

use super::attachments::copy_attachment_in_txn;
use super::compaction_entries::{
    compaction_key, validate_compaction_chain, CompactionGenerationRow,
};
use super::history::sequence_message_key;
use super::output::reader::TxnCanonicalReader;
use super::sessions::ensure_session_in_txn;
use gents_protocol::output::rows::{
    decode_transcript_message_row, OutputSegmentRow, AGENT_MESSAGE_FIELDS_WITH_VERSION,
    CREATE_AGENT_MESSAGE_MUTATION, CREATE_AGENT_OUTPUT_SEGMENT_MUTATION,
};
use gents_protocol::session::SessionScope;
use gents_store::config_client::agent_session::{
    load_agent_session_owner_in_txn, load_agent_session_row_in_txn,
};
use gents_store::config_client::{
    ConfigAccess, ConfigApplyTxn, ConfigClientError, RerunNote, TransactionFailure,
};

/// The files one fork copies: 80 of the largest a message can carry.
///
/// External premise: DefraDB commits a transaction as one record of at most
/// 1 GiB, and a stored file takes about 2.7 times its size there. The rest of
/// the record is left for the messages.
pub(super) const MAX_FORK_ATTACHMENT_BYTES: usize = 80 * (MAX_ATTACHMENT_ENCODED_BYTES / 4 * 3);

#[derive(Debug, Clone, PartialEq, Eq)]
struct EditForkBinding {
    client_did: String,
    parent: SessionScope,
    child: SessionScope,
    message_key: String,
}

enum ExistingEditFork {
    Missing,
    Unbound,
    Bound(EditForkBinding),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditForkDecision {
    Create,
    Reuse,
    Refuse,
}

fn decide_edit_fork(requested: &EditForkBinding, retained: &ExistingEditFork) -> EditForkDecision {
    if requested.parent.node_did != requested.child.node_did
        || requested.parent.requester_did != requested.child.requester_did
        || requested.parent.session_id == requested.child.session_id
        || requested.message_key.is_empty()
    {
        return EditForkDecision::Refuse;
    }
    match retained {
        ExistingEditFork::Missing => EditForkDecision::Create,
        ExistingEditFork::Bound(committed) if committed == requested => EditForkDecision::Reuse,
        ExistingEditFork::Unbound | ExistingEditFork::Bound(_) => EditForkDecision::Refuse,
    }
}

#[derive(Debug, Clone)]
pub enum ForkBoundary<'a> {
    UserTurn(u32),
    BeforeMessageKey(&'a str),
}

#[derive(Debug, Clone)]
pub struct ForkParams<'a> {
    pub source_session_id: &'a str,
    pub boundary: ForkBoundary<'a>,
    pub caller_node_did: &'a str,
    pub caller_requester_did: Option<&'a str>,
    pub target_agent_did: Option<&'a str>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ForkOutcome {
    pub session_id: String,
    pub copied_messages: u32,
    pub copied_tool_calls: u32,
    pub copied_tool_results: u32,
    pub copied_compaction_entries: u32,
}

#[derive(Debug)]
pub struct ForkRelationshipIntent {
    session_id: String,
    creator_did: String,
    session_doc_id: String,
    agent_doc_id: String,
    agent_did: String,
    session_pending: bool,
    pub(super) segment_doc_ids: Vec<String>,
    message_doc_ids: Vec<String>,
}

pub(super) struct ForkPublication {
    pub(super) outcome: ForkOutcome,
    pub(super) intent: ForkRelationshipIntent,
}

#[derive(Debug, thiserror::Error)]
pub enum ForkError {
    #[error("fork source not found in caller scope: session_id={0}")]
    ForkSourceNotFound(String),
    #[error("fork source's node or requester does not match caller")]
    ForkNotSameAgent,
    #[error("fork source has an active runtime AgentRequest and is busy")]
    ForkSourceBusy,
    #[error("fork_at_user_turn={0} is out of range (parent has only {1} user messages)")]
    ForkAtUserTurnOutOfRange(u32, u32),
    #[error("the selected user message is missing, ambiguous, or not editable: {0}")]
    ForkMessageNotEditable(String),
    #[error(
        "This session holds {} MiB of files, and a fork can copy at most {} MiB. Start a new session and attach the files it needs.",
        .0.div_ceil(1 << 20),
        MAX_FORK_ATTACHMENT_BYTES >> 20
    )]
    ForkFilesTooLarge(usize),
    #[error("target agent not found: {0}")]
    ForkAgentNotFound(String),
    #[error(
        "forking to a different agent is unavailable until source fragments can be copied safely"
    )]
    CrossAgentForkUnavailable,
    #[error("fork {session_id} committed but relationship publication is incomplete: {source}")]
    ForkRelationshipIncomplete {
        session_id: String,
        intent: Box<ForkRelationshipIntent>,
        #[source]
        source: anyhow::Error,
    },
    #[error("fork {0} has incomplete relationships; retry its retained creation intent")]
    ForkRecoveryIntentRequired(String),
    #[error("fork copy step failed: {0}")]
    ForkCopyFailed(#[from] anyhow::Error),
}

impl From<ConfigClientError> for ForkError {
    fn from(error: ConfigClientError) -> Self {
        Self::ForkCopyFailed(error.into())
    }
}

impl TransactionFailure for ForkError {
    fn config_client_error(&self) -> Option<&ConfigClientError> {
        match self {
            Self::ForkCopyFailed(error) => error.config_client_error(),
            Self::ForkRelationshipIncomplete { source, .. } => source.config_client_error(),
            Self::ForkSourceNotFound(_)
            | Self::ForkNotSameAgent
            | Self::ForkSourceBusy
            | Self::ForkAtUserTurnOutOfRange(..)
            | Self::ForkMessageNotEditable(_)
            | Self::ForkFilesTooLarge(_)
            | Self::ForkAgentNotFound(_)
            | Self::CrossAgentForkUnavailable
            | Self::ForkRecoveryIntentRequired(_) => None,
        }
    }

    fn rerun_requested(&self) -> Option<&RerunNote> {
        match self {
            Self::ForkCopyFailed(error) => error.rerun_requested(),
            Self::ForkRelationshipIncomplete { source, .. } => source.rerun_requested(),
            Self::ForkSourceNotFound(_)
            | Self::ForkNotSameAgent
            | Self::ForkSourceBusy
            | Self::ForkAtUserTurnOutOfRange(..)
            | Self::ForkMessageNotEditable(_)
            | Self::ForkFilesTooLarge(_)
            | Self::ForkAgentNotFound(_)
            | Self::CrossAgentForkUnavailable
            | Self::ForkRecoveryIntentRequired(_) => None,
        }
    }
}

fn may_reuse_source_fragments(source_agent: &str, target_agent: &str) -> bool {
    source_agent == target_agent
}

pub async fn fork_on(
    access: &ConfigAccess,
    params: ForkParams<'_>,
) -> Result<ForkOutcome, ForkError> {
    let publication = commit_fork(access, params).await?;
    publish_fork_relationships(access, publication.intent).await?;
    Ok(publication.outcome)
}

/// The fork and all of its destination-owned content commit in one
/// transaction; relationship publication follows from the returned intent.
pub(super) async fn commit_fork(
    access: &ConfigAccess,
    params: ForkParams<'_>,
) -> Result<ForkPublication, ForkError> {
    let child = uuid::Uuid::new_v4().to_string();
    // The child identity is fixed before the first attempt and fork_in_txn
    // re-reads its source and stays inside the transaction, so a confirmed
    // conflict is rebuilt and creates the child once.
    access
        .transact_signed_conflict_rebuild("session.fork", |txn| {
            let child = child.clone();
            let params = params.clone();
            Box::pin(async move { fork_in_txn(txn, &params, &child, None).await })
        })
        .await
}

/// Retry only an intent returned by the committed fork creation or an earlier
/// failed retry. Its exact physical IDs and creator are retained in memory.
pub async fn publish_fork_relationships(
    access: &ConfigAccess,
    mut intent: ForkRelationshipIntent,
) -> Result<(), ForkError> {
    let result: Result<()> = async {
        anyhow::ensure!(
            access.actor_did().as_deref() == Some(intent.creator_did.as_str()),
            "fork relationship retry requires its creating actor"
        );
        if intent.session_pending {
            super::sessions::grant_created_session_relationships(
                access,
                &intent.session_doc_id,
                &intent.agent_doc_id,
                &intent.agent_did,
            )
            .await?;
            intent.session_pending = false;
        }
        for (collection, schema, doc_ids) in [
            (
                "AgentOutputSegment",
                gents_protocol::schemas::AGENT_OUTPUT_SEGMENT,
                &mut intent.segment_doc_ids,
            ),
            (
                "AgentMessage",
                gents_protocol::schemas::AGENT_MESSAGE,
                &mut intent.message_doc_ids,
            ),
        ] {
            link_fork_children(
                access,
                collection,
                schema,
                &intent.creator_did,
                &intent.session_doc_id,
                &intent.agent_did,
                doc_ids,
            )
            .await?;
        }
        Ok(())
    }
    .await;
    result.map_err(|source| ForkError::ForkRelationshipIncomplete {
        session_id: intent.session_id.clone(),
        intent: Box::new(intent),
        source,
    })
}

/// Each forked child stages 2 relationships (`parent` + `working_agent`), so
/// batching 8 children fits 16 staged relationships into a single Vera
/// `batchCalls` transaction (`defradb.rs` `MAX_CHANGES_PER_REQUEST = 16`).
const FORK_CHILD_LINK_BATCH: usize = 8;

/// Links each created child to the fork session and marks it, last first in
/// batches of up to [`FORK_CHILD_LINK_BATCH`], so a retry resumes after the
/// last batch whose markers committed.
async fn link_fork_children(
    access: &ConfigAccess,
    collection: &str,
    schema: &str,
    creator_did: &str,
    session_doc_id: &str,
    agent_did: &str,
    doc_ids: &mut Vec<String>,
) -> Result<()> {
    let creator = gents_store::graphql::escape_graphql_string(creator_did);
    let agent = identity::Did::new(agent_did)?;
    let update = format!("update_{collection}");
    while !doc_ids.is_empty() {
        let split = doc_ids.len().saturating_sub(FORK_CHILD_LINK_BATCH);
        let batch: Vec<String> = doc_ids[split..].iter().rev().cloned().collect();
        let escaped_ids = batch
            .iter()
            .map(|id| format!(r#""{}""#, gents_store::graphql::escape_graphql_string(id)))
            .collect::<Vec<_>>()
            .join(", ");
        let response = access
            .execute(&format!(
                r#"{{ {collection}(docIDs: [{escaped_ids}], filter: {{ creator_did: {{ _eq: "{creator}" }} }}) {{ _docID parent_linked }} }}"#
            ))
            .await?;
        let rows = response["data"][collection]
            .as_array()
            .context("fork relationship status omitted rows")?;
        use rapidhash::{HashMapExt as _, RapidHashMap};
        let mut status_by_id = RapidHashMap::with_capacity(rows.len());
        for row in rows {
            if let Some(id) = row["_docID"].as_str() {
                status_by_id.insert(id, &row["parent_linked"]);
            }
        }
        let mut pending = Vec::new();
        for doc_id in &batch {
            let status = status_by_id
                .get(doc_id.as_str())
                .context("fork relationship status lost its creation binding")?;
            if **status == true {
                continue;
            }
            anyhow::ensure!(**status == false, "fork relationship marker is missing");
            pending.push(doc_id.clone());
        }
        if !pending.is_empty() {
            access
                .transact_signed_conflict_rebuild("session.mark_fork_parent_linked", |txn| {
                    let (agent, update, creator, pending) = (&agent, &update, &creator, &pending);
                    Box::pin(async move {
                        let pending_ids = pending
                            .iter()
                            .map(|id| {
                                format!(r#""{}""#, gents_store::graphql::escape_graphql_string(id))
                            })
                            .collect::<Vec<_>>()
                            .join(", ");
                        // A rebuilt attempt may find children another linker marked.
                        let current = txn
                            .execute(&format!(
                                r#"{{ {collection}(docIDs: [{pending_ids}], filter: {{ creator_did: {{ _eq: "{creator}" }} }}) {{ _docID parent_linked }} }}"#
                            ))
                            .await?;
                        let current = current["data"][collection]
                            .as_array()
                            .context("fork relationship marker read omitted rows")?;
                        let mut current_by_id = RapidHashMap::with_capacity(current.len());
                        for row in current {
                            if let Some(id) = row["_docID"].as_str() {
                                current_by_id.insert(id, &row["parent_linked"]);
                            }
                        }
                        for doc_id in pending {
                            let status = current_by_id
                                .get(doc_id.as_str())
                                .context("fork relationship marker lost its creation binding")?;
                            if **status == true {
                                continue;
                            }
                            anyhow::ensure!(
                                **status == false,
                                "fork relationship marker is missing"
                            );
                            txn.add_resource_relationship(
                                collection,
                                doc_id,
                                "parent",
                                "sessions",
                                session_doc_id,
                            )
                            .await?;
                            txn.add_actor_relationship(collection, doc_id, "working_agent", agent)
                                .await?;
                            let doc = gents_store::graphql::escape_graphql_string(doc_id);
                            let mutation = format!(
                                r#"mutation($input: {collection}MutationInputArg!) {{ {update}(filter: {{ _docID: {{ _eq: "{doc}" }}, creator_did: {{ _eq: "{creator}" }}, parent_linked: {{ _eq: false }} }}, input: $input) {{ _docID }} }}"#
                            );
                            let response = txn
                                .execute_client_signed_update(
                                    &mutation,
                                    &json!({"input": {"parent_linked": true}}),
                                    schema,
                                )
                                .await?;
                            let rows = gents_store::graphql::mutation_documents(&response, update)?
                                .context("fork relationship marker omitted mutation result")?;
                            anyhow::ensure!(
                                rows.len() == 1
                                    && rows[0]["_docID"].as_str() == Some(doc_id.as_str()),
                                "fork relationship marker lost its creation binding"
                            );
                        }
                        Ok::<_, anyhow::Error>(())
                    })
                })
                .await?;
        }
        doc_ids.truncate(split);
    }
    Ok(())
}

/// The caller retains `child` before this call. Prefix publication and its exact
/// source binding commit together; a lost reply can therefore be recovered
/// without copying the prefix again or requiring the source to remain idle.
pub async fn fork_edit_on(
    access: &ConfigAccess,
    params: ForkParams<'_>,
    child: &str,
    client_did: &str,
) -> Result<String, ForkError> {
    let ForkBoundary::BeforeMessageKey(message_key) = params.boundary else {
        return Err(ForkError::ForkCopyFailed(anyhow::anyhow!(
            "an edit fork requires a canonical message key"
        )));
    };
    if child.trim().is_empty() || client_did.trim().is_empty() || params.target_agent_did.is_some()
    {
        return Err(ForkError::ForkCopyFailed(anyhow::anyhow!(
            "an edit fork requires a retained destination and the source agent"
        )));
    }
    let child = child.to_owned();
    let parent = SessionScope {
        node_did: params.caller_node_did.to_owned(),
        requester_did: params.caller_requester_did.map(str::to_owned),
        session_id: params.source_session_id.to_owned(),
    };
    let requested = EditForkBinding {
        client_did: client_did.to_owned(),
        child: SessionScope {
            session_id: child.clone(),
            ..parent.clone()
        },
        parent,
        message_key: message_key.to_owned(),
    };
    // Each attempt re-reads the retained child and decides on that read
    // (decide_edit_fork), so a confirmed conflict is rebuilt and a child a
    // concurrent attempt created is reused.
    let publication = access
        .transact_signed_conflict_rebuild::<_, ForkError, _>("session.edit_fork", |txn| {
            let requested = requested.clone();
            let params = params.clone();
            let child = child.clone();
            Box::pin(async move {
                let retained =
                    match load_agent_session_owner_in_txn(txn, params.caller_node_did, &child)
                        .await?
                    {
                        None => ExistingEditFork::Missing,
                        Some(row) => {
                            let session = row.session;
                            match session
                                .provenance
                                .and_then(|provenance| provenance.fork)
                                .and_then(|fork| {
                                    fork.before_message_key
                                        .zip(fork.edit_client_did)
                                        .map(|(key, client)| (fork.source_session_id, key, client))
                                }) {
                                None => ExistingEditFork::Unbound,
                                Some((source, key, client)) => {
                                    let scope = SessionScope {
                                        node_did: session.node_did,
                                        session_id: session.session_id,
                                        requester_did: session.requester_did,
                                    };
                                    ExistingEditFork::Bound(EditForkBinding {
                                        client_did: client,
                                        parent: SessionScope {
                                            session_id: source,
                                            ..scope.clone()
                                        },
                                        child: scope,
                                        message_key: key,
                                    })
                                }
                            }
                        }
                    };
                match decide_edit_fork(&requested, &retained) {
                    EditForkDecision::Create => Ok(Some(
                        fork_in_txn(txn, &params, &child, Some(&requested.client_did)).await?,
                    )),
                    EditForkDecision::Reuse => {
                        use gents_protocol::document_query::{
                            fields::{agent_message, agent_output_segment, agent_session},
                            filed_under_session, Filter, Query, QuerySet, Selection,
                        };
                        let rows = txn
                            .run(
                                &QuerySet::new()
                                    .plain(
                                        &Query::select(Selection::doc_id())
                                            .filter(Filter::eq(
                                                agent_message::NODE_DID,
                                                params.caller_node_did,
                                            ))
                                            .filter(Filter::eq(agent_message::SESSION_ID, &child))
                                            .filter(filed_under_session(
                                                params.caller_node_did,
                                                &child,
                                            ))
                                            .filter(Filter::eq(agent_message::PARENT_LINKED, false))
                                            .limit(1),
                                    )
                                    .plain(
                                        &Query::select(Selection::doc_id())
                                            .filter(Filter::eq(
                                                agent_output_segment::NODE_DID,
                                                params.caller_node_did,
                                            ))
                                            .filter(Filter::eq(
                                                agent_output_segment::SESSION_ID,
                                                &child,
                                            ))
                                            .filter(filed_under_session(
                                                params.caller_node_did,
                                                &child,
                                            ))
                                            .filter(Filter::eq(
                                                agent_output_segment::PARENT_LINKED,
                                                false,
                                            ))
                                            .limit(1),
                                    )
                                    .plain(
                                        &Query::select(Selection::doc_id())
                                            .filter(Filter::eq(
                                                agent_session::NODE_DID,
                                                params.caller_node_did,
                                            ))
                                            .filter(Filter::eq(agent_session::SESSION_ID, &child))
                                            .filter(Filter::eq(
                                                agent_session::RELATIONSHIPS_PENDING,
                                                true,
                                            ))
                                            .limit(1),
                                    )
                                    .render(),
                            )
                            .await?;
                        if !rows["data"]["AgentMessage"]
                            .as_array()
                            .is_some_and(Vec::is_empty)
                        {
                            return Err(ForkError::ForkRecoveryIntentRequired(child));
                        }
                        if !rows["data"]["AgentOutputSegment"]
                            .as_array()
                            .is_some_and(Vec::is_empty)
                        {
                            return Err(ForkError::ForkRecoveryIntentRequired(child));
                        }
                        if !rows["data"]["AgentSession"]
                            .as_array()
                            .is_some_and(Vec::is_empty)
                        {
                            return Err(ForkError::ForkRecoveryIntentRequired(child));
                        }
                        Ok(None)
                    }
                    EditForkDecision::Refuse => Err(anyhow::anyhow!(
                        "the retained fork destination has another source binding"
                    )
                    .into()),
                }
            })
        })
        .await?;
    if let Some(publication) = publication {
        let child = publication.outcome.session_id;
        publish_fork_relationships(access, publication.intent).await?;
        Ok(child)
    } else {
        Ok(child)
    }
}

fn rows(response: &Value, collection: &str) -> Result<Vec<Value>> {
    response
        .get("data")
        .and_then(|data| data.get(collection))
        .and_then(Value::as_array)
        .cloned()
        .with_context(|| format!("fork snapshot omitted {collection} rows"))
}

fn text<'a>(row: &'a Value, field: &str) -> Result<&'a str> {
    row.get(field)
        .and_then(Value::as_str)
        .with_context(|| format!("fork row has no string {field}"))
}

fn optional_text<'a>(row: &'a Value, field: &str) -> Result<Option<&'a str>> {
    match row.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value)),
        Some(_) => anyhow::bail!("fork row has malformed optional string {field}"),
    }
}

fn ordinal(row: &Value, field: &str) -> Result<u32> {
    u32::try_from(
        row.get(field)
            .and_then(Value::as_u64)
            .with_context(|| format!("fork row has no nonnegative {field}"))?,
    )
    .with_context(|| format!("fork {field} exceeds supported sequence range"))
}

pub fn is_user_turn(row: &Value) -> Result<bool> {
    let message = decode_transcript_message_row(row)?.message;
    Ok(is_user_message(&message))
}

fn is_user_message(message: &TranscriptMessage) -> bool {
    message.role == MessageRole::User
        && !gents_protocol::output::rows::is_runtime_context_key(&message.message_key)
        && message
            .blocks
            .iter()
            .any(|block| !matches!(block, MessageBlock::ToolResult { .. }))
}

fn edit_cut<'a>(
    messages: impl Iterator<Item = &'a TranscriptMessage>,
    message_key: &str,
) -> Option<u32> {
    let mut matching = messages.filter(|message| message.message_key == message_key);
    let message = matching.next()?;
    (matching.next().is_none() && is_user_message(message)).then_some(message.sequence)
}

struct ForkCut<'h, H> {
    at_user_turn: u32,
    cut: u64,
    retained: Vec<&'h H>,
}

/// The user turn a boundary names, the exclusive sequence cut, and the source
/// headers a fork copies: those before the cut, less the runtime context rows
/// no copied compaction cursor names. Lean `SessionFork.retainedMessages`.
fn fork_cut<'h, H>(
    headers: &'h [H],
    message: impl Fn(&H) -> &TranscriptMessage,
    boundary: &ForkBoundary<'_>,
    compacted_through: &[u32],
) -> Result<ForkCut<'h, H>, ForkError> {
    let turns = headers
        .iter()
        .map(&message)
        .filter(|header| is_user_message(header))
        .map(|header| header.sequence)
        .collect::<Vec<_>>();
    let total = u32::try_from(turns.len()).map_err(anyhow::Error::from)?;
    let at_user_turn = match boundary {
        ForkBoundary::UserTurn(turn) => *turn,
        ForkBoundary::BeforeMessageKey(key) => {
            let cut = edit_cut(headers.iter().map(&message), key)
                .ok_or_else(|| ForkError::ForkMessageNotEditable((*key).to_owned()))?;
            u32::try_from(
                turns
                    .iter()
                    .position(|sequence| *sequence == cut)
                    .context("the edit anchor is not a source user turn")?,
            )
            .map_err(anyhow::Error::from)?
        }
    };
    if at_user_turn > total {
        return Err(ForkError::ForkAtUserTurnOutOfRange(at_user_turn, total));
    }
    let cut = turns
        .get(at_user_turn as usize)
        .copied()
        .map(u64::from)
        .unwrap_or_else(|| {
            headers
                .iter()
                .map(|header| message(header).sequence)
                .max()
                .map(|sequence| u64::from(sequence) + 1)
                .unwrap_or(0)
        });
    let copied_cursors = compacted_through
        .iter()
        .copied()
        .filter(|through| u64::from(*through) < cut)
        .collect::<BTreeSet<_>>();
    let retained = headers
        .iter()
        .filter(|header| {
            let header = message(*header);
            u64::from(header.sequence) < cut
                && (!gents_protocol::output::rows::is_runtime_context_key(&header.message_key)
                    || copied_cursors.contains(&header.sequence))
        })
        .collect();
    Ok(ForkCut {
        at_user_turn,
        cut,
        retained,
    })
}

/// Each file the messages name, once, and what the first of them calls it.
/// Lean `SessionFork.namedDigests`.
fn named_files<'a>(
    messages: impl Iterator<Item = &'a TranscriptMessage>,
) -> Vec<(AttachmentKey, &'a str)> {
    let mut seen = rapidhash::RapidHashSet::default();
    messages
        .flat_map(|message| &message.blocks)
        .filter_map(|block| match block {
            MessageBlock::Media(MediaBlock {
                data: MediaData::Url { url },
                additional_params,
                ..
            }) => {
                let name = additional_params
                    .as_ref()
                    .and_then(|params| params["gents_attachment"].as_str());
                Some((AttachmentKey::from_url(url)?, name.unwrap_or(url)))
            }
            _ => None,
        })
        .filter(|(key, _)| seen.insert(key.clone()))
        .collect()
}

fn fork_header(
    origin_doc_id: String,
    child: &str,
    key: String,
    origin: &TranscriptMessage,
) -> TranscriptMessage {
    TranscriptMessage {
        message_key: key,
        session_id: child.to_owned(),
        node_did: origin.node_did.clone(),
        requester_did: origin.requester_did.clone(),
        request_doc_id: None,
        publication: MessagePublication::Fork {
            origin_message_doc_id: origin_doc_id,
        },
        outcome: origin.outcome,
        sequence: origin.sequence,
        role: origin.role,
        native_id: origin.native_id.clone(),
        native_request_id: origin.native_request_id.clone(),
        blocks: origin.blocks.clone(),
        created_at: origin.created_at.clone(),
    }
}

/// The closing record a logical reference names and the flushes within its
/// exact extent, as the source reconstruction observed them.
fn fork_closure_records<'a>(
    segments: &'a [OutputSegmentRow],
    logical: &str,
) -> Result<Vec<&'a OutputSegmentRow>> {
    let closings = segments
        .iter()
        .filter(|row| row.doc_id == logical && row.segment.close.is_some())
        .collect::<Vec<_>>();
    let [closing] = closings.as_slice() else {
        anyhow::bail!("fork reference {logical} has no unique closing record");
    };
    let Some(SourceClose::Closed {
        segments: extent, ..
    }) = &closing.segment.close
    else {
        anyhow::bail!("fork reference {logical} names a retraction");
    };
    let mut seen = BTreeSet::new();
    Ok(segments
        .iter()
        .filter(|row| {
            row.segment.request_doc_id == closing.segment.request_doc_id
                && row.segment.source == closing.segment.source
                && row.segment.session_id == closing.segment.session_id
                && (row.doc_id == closing.doc_id
                    || row.segment.ordinal.is_some_and(|ordinal| ordinal < *extent))
                && seen.insert(row.doc_id.as_str())
        })
        .collect())
}

/// The physical tools a header names, as hydration selects them, refining
/// `FileInventory.messageTools`.
pub fn message_tool_references(message: &TranscriptMessage) -> impl Iterator<Item = String> + '_ {
    let delivery = match &message.publication {
        MessagePublication::ToolDelivery { tool_call_doc_id } => Some(tool_call_doc_id.clone()),
        _ => None,
    };
    delivery
        .into_iter()
        .chain(message.blocks.iter().filter_map(|block| match block {
            MessageBlock::ToolCall {
                tool_call_doc_id, ..
            }
            | MessageBlock::ToolResult {
                tool_call_doc_id, ..
            } => Some(tool_call_doc_id.clone()),
            _ => None,
        }))
}

struct ForkInventorySource<'a> {
    params: &'a ForkParams<'a>,
    session_doc_id: &'a str,
    agent_did: &'a str,
    tools: &'a BTreeSet<String>,
}

const FORK_INVENTORY_FIELDS: &str = "_docID tool_call_doc_id observation_doc_id request_doc_id node_did session_id requester_did changes verified_unchanged";

/// A fork is self-contained: the copied transcript's inventory projections are
/// copied into the fork session in its creating transaction, owned by that
/// creator and readable by the fork's Agent, and never resolved through the
/// source afterwards. Only projections the forking actor can read are copied;
/// a hidden or missing one leaves that tool's coverage unknown in the fork.
/// [`retain_source_projections`] decides which of them the source holds.
async fn copy_fork_inventory(
    txn: &ConfigApplyTxn<'_>,
    source: ForkInventorySource<'_>,
    child: &str,
    agent_did: &str,
) -> Result<()> {
    let params = source.params;
    let Some(requester) = params.caller_requester_did else {
        return Ok(());
    };
    if source.tools.is_empty() {
        return Ok(());
    }
    use gents_protocol::document_query::{
        fields::tool_file_inventory as inventory, Filter, Query, Selection,
    };
    let mut response = txn
        .run(
            &Query::select(Selection::owned(FORK_INVENTORY_FIELDS))
                .filter(Filter::eq(inventory::NODE_DID, params.caller_node_did))
                .filter(Filter::eq(inventory::SESSION_ID, params.source_session_id))
                .filter(Filter::eq(inventory::REQUESTER_DID, requester))
                .render(),
        )
        .await?;
    if let Some(rows) = response["data"]["ToolFileInventory"].as_array_mut() {
        rows.retain(|row| {
            row["tool_call_doc_id"]
                .as_str()
                .is_some_and(|tool| source.tools.contains(tool))
        });
    }
    retain_source_projections(txn, &source, &mut response).await?;
    let selected = rows(&response, "ToolFileInventory")?;
    let mut seen = BTreeSet::new();
    for row in &selected {
        anyhow::ensure!(
            seen.insert(text(row, "tool_call_doc_id")?.to_owned()),
            "fork source has ambiguous file inventory projections"
        );
    }
    let reader = identity::Did::new(agent_did)?;
    for mut row in selected {
        let object = row
            .as_object_mut()
            .context("fork inventory projection is not an object")?;
        object.remove("_docID");
        anyhow::ensure!(
            object
                .get("changes")
                .is_none_or(|changes| changes.as_array().is_none_or(|rows| !rows.is_empty())),
            "fork inventory projection has an empty capture"
        );
        object.insert("session_id".into(), json!(child));
        let response = txn
            .execute_client_signed_create(
                "mutation($input: ToolFileInventoryMutationInputArg!) { create_ToolFileInventory(input: $input) { _docID } }",
                &json!({ "input": row }),
                gents_protocol::schemas::TOOL_FILE_INVENTORY,
            )
            .await?;
        let doc_id = gents_store::graphql::created_doc_id(&response, "ToolFileInventory")?;
        txn.add_actor_relationship("ToolFileInventory", &doc_id, "reader", &reader)
            .await?;
    }
    Ok(())
}

/// Keeps each projection its one owner created (Lean
/// `Projection.expectedOwner`): the source's Agent for a tool of the source
/// session, and the session's creator for a tool it inherited.
async fn retain_source_projections(
    txn: &ConfigApplyTxn<'_>,
    source: &ForkInventorySource<'_>,
    projections: &mut Value,
) -> Result<()> {
    use gents_protocol::document_query::{
        fields::agent_tool_call as call, session_scope, Filter, Query, Selection,
    };
    let params = source.params;
    let own = txn
        .run(
            &Query::select(Selection::doc_id())
                .filter(
                    session_scope::<call::Doc>(
                        params.caller_node_did,
                        params.source_session_id,
                        params.caller_requester_did,
                    )
                    .and(Filter::any_of(
                        call::DOC_ID,
                        source.tools.iter().map(String::as_str),
                    )),
                )
                .render(),
        )
        .await?;
    let own = rows(&own, "AgentToolCall")?
        .iter()
        .map(|row| Ok(text(row, "_docID")?.to_owned()))
        .collect::<Result<BTreeSet<_>>>()?;
    let session = txn
        .document_creators("AgentSession", &[source.session_doc_id.to_owned()])
        .await?;
    let owners: [&[&str]; 2] = [
        &[source.agent_did],
        &session
            .get(source.session_doc_id)
            .map(String::as_str)
            .into_iter()
            .collect::<Vec<_>>(),
    ];
    let (native, inherited): (Vec<Value>, Vec<Value>) = rows(projections, "ToolFileInventory")?
        .into_iter()
        .partition(|row| {
            row["tool_call_doc_id"]
                .as_str()
                .is_some_and(|tool| own.contains(tool))
        });
    let mut kept = Vec::new();
    for (group, owner) in [native, inherited].into_iter().zip(owners) {
        let mut group = json!({ "data": { "ToolFileInventory": group } });
        txn.retain_rows_created_by(&mut group, "ToolFileInventory", owner)
            .await?;
        kept.extend(rows(&group, "ToolFileInventory")?);
    }
    projections["data"]["ToolFileInventory"] = Value::Array(kept);
    Ok(())
}

fn fork_compaction(
    origin: &Value,
    child: &str,
    params: &ForkParams<'_>,
    source_versions: &[gents_protocol::transcript::TranscriptFactRef],
) -> Result<Value> {
    anyhow::ensure!(
        text(origin, "session_id")? == params.source_session_id
            && text(origin, "node_did")? == params.caller_node_did
            && optional_text(origin, "requester_did")? == params.caller_requester_did,
        "fork compaction crossed exact source scope"
    );
    let sequence = ordinal(origin, "sequence")?;
    let mut row = origin
        .as_object()
        .context("fork compaction row is not an object")?
        .clone();
    row.remove("_docID");
    row.insert("session_id".into(), json!(child));
    row.insert("node_did".into(), json!(params.caller_node_did));
    row.insert("requester_did".into(), json!(params.caller_requester_did));
    row.insert("request_id".into(), Value::Null);
    row.insert("request_doc_id".into(), Value::Null);
    row.insert(
        "source_message_versions".into(),
        serde_json::to_value(source_versions)?,
    );
    row.insert(
        "compaction_key".into(),
        json!(compaction_key(
            params.caller_node_did,
            child,
            params.caller_requester_did,
            sequence
        )),
    );
    Ok(Value::Object(row))
}

async fn create_compaction(
    txn: &ConfigApplyTxn<'_>,
    mut row: Value,
    session_doc_id: &str,
) -> Result<()> {
    row["_filed_underID"] = json!(session_doc_id);
    let response = txn
        .execute_client_signed_create(
            "mutation($input: CompactionEntryMutationInputArg!) { create_CompactionEntry(input: $input) { _docID } }",
            &json!({ "input": row }),
            gents_protocol::schemas::COMPACTION_ENTRY,
        )
        .await?;
    let doc_id = gents_store::graphql::created_doc_id(&response, "CompactionEntry")?;
    txn.add_resource_relationship(
        "CompactionEntry",
        &doc_id,
        "parent",
        "sessions",
        session_doc_id,
    )
    .await?;
    Ok(())
}

async fn fork_in_txn(
    txn: &ConfigApplyTxn<'_>,
    params: &ForkParams<'_>,
    child: &str,
    edit_client_did: Option<&str>,
) -> Result<ForkPublication, ForkError> {
    let parent_row = load_agent_session_row_in_txn(
        txn,
        params.caller_node_did,
        params.source_session_id,
        params.caller_requester_did,
    )
    .await?
    .ok_or_else(|| ForkError::ForkSourceNotFound(params.source_session_id.to_owned()))?;
    let parent_session_doc_id = parent_row.doc_id;
    let parent = parent_row.session;
    if parent.node_did != params.caller_node_did
        || parent.requester_did.as_deref() != params.caller_requester_did
    {
        return Err(ForkError::ForkNotSameAgent);
    }
    let agent = params.target_agent_did.unwrap_or(&parent.agent_did);
    let (agent_doc_id, agent_document) = gents_documents::read_desired_state_record_in_txn(
        txn,
        gents_store::collection::Collection::Agent,
        params.caller_node_did,
        agent,
    )
    .await?
    .ok_or_else(|| ForkError::ForkAgentNotFound(agent.to_owned()))?;
    if agent_document["enabled"] != true {
        return Err(anyhow::anyhow!("fork target agent is disabled").into());
    }
    if !may_reuse_source_fragments(&parent.agent_did, agent) {
        return Err(ForkError::CrossAgentForkUnavailable);
    }

    use gents_protocol::document_query::{
        fields::{agent_message, agent_request, compaction_entry},
        session_scope, Direction, Query, QuerySet, Selection,
    };
    let snapshot = txn
        .run(
            &QuerySet::new()
                .plain(
                    &Query::select(
                        Selection::new()
                            .field(agent_request::PURPOSE)
                            .field(agent_request::LIFECYCLE_STATE),
                    )
                    .filter(session_scope(
                        params.caller_node_did,
                        params.source_session_id,
                        params.caller_requester_did,
                    )),
                )
                .plain(
                    &Query::select(Selection::owned(AGENT_MESSAGE_FIELDS_WITH_VERSION))
                        .filter(session_scope(
                            params.caller_node_did,
                            params.source_session_id,
                            params.caller_requester_did,
                        ))
                        .order_by(agent_message::SEQUENCE, Direction::Asc),
                )
                .plain(
                    &Query::select(
                        Selection::doc_id()
                            .field(compaction_entry::COMPACTION_KEY)
                            .field(compaction_entry::SESSION_ID)
                            .field(compaction_entry::NODE_DID)
                            .field(compaction_entry::REQUESTER_DID)
                            .field(compaction_entry::REQUEST_ID)
                            .field(compaction_entry::REQUEST_DOC_ID)
                            .field(compaction_entry::SEQUENCE)
                            .field(compaction_entry::SUMMARY)
                            .field(compaction_entry::FILES_READ)
                            .field(compaction_entry::FILES_MODIFIED)
                            .field(compaction_entry::MESSAGES_COMPACTED)
                            .field(compaction_entry::COMPACTED_THROUGH_SEQUENCE)
                            .field(compaction_entry::SOURCE_MESSAGE_VERSIONS)
                            .field(compaction_entry::ORIGINAL_TOKENS)
                            .field(compaction_entry::COMPACTED_TOKENS)
                            .field(compaction_entry::CREATED_AT),
                    )
                    .filter(session_scope(
                        params.caller_node_did,
                        params.source_session_id,
                        params.caller_requester_did,
                    ))
                    .order_by(compaction_entry::SEQUENCE, Direction::Asc),
                )
                .render(),
        )
        .await?;
    for request in rows(&snapshot, "AgentRequest")? {
        let purpose =
            gents_protocol::request_admission::RequestPurpose::try_from(text(&request, "purpose")?)
                .map_err(anyhow::Error::msg)?;
        if purpose.is_auxiliary() {
            continue;
        }
        if RequestLifecycleState::parse(text(&request, "lifecycle_state")?)
            .map_err(anyhow::Error::from)?
            .is_active_runtime()
        {
            return Err(ForkError::ForkSourceBusy);
        }
    }
    let raw_headers = rows(&snapshot, "AgentMessage")?;
    let mut source_versions = std::collections::BTreeMap::new();
    let mut headers = Vec::with_capacity(raw_headers.len());
    for row in &raw_headers {
        let mut header_row = row.clone();
        if let Some(object) = header_row.as_object_mut() {
            object.remove("_version");
        }
        let header = decode_transcript_message_row(&header_row).map_err(anyhow::Error::from)?;
        let commit = gents_store::graphql::document_composite_version(
            row,
            &format!("fork source AgentMessage {}", header.doc_id),
        )
        .map_err(anyhow::Error::from)?
        .with_context(|| {
            format!(
                "fork source AgentMessage {} has no composite commit",
                header.doc_id
            )
        })?;
        source_versions.insert(
            header.message.sequence,
            gents_protocol::transcript::TranscriptFactRef {
                doc_id: header.doc_id.clone(),
                sequence: i64::from(header.message.sequence),
                commit_cid: commit.cid,
            },
        );
        headers.push(header);
    }
    let mut sequences = BTreeSet::new();
    for header in &headers {
        if header.message.session_id != params.source_session_id
            || header.message.node_did != params.caller_node_did
            || header.message.requester_did.as_deref() != params.caller_requester_did
        {
            return Err(anyhow::anyhow!("fork header crossed exact source scope").into());
        }
        if !sequences.insert(header.message.sequence) {
            return Err(anyhow::anyhow!("fork source has duplicate sequence").into());
        }
    }
    let compactions = rows(&snapshot, "CompactionEntry")?;
    let cursors = compactions
        .iter()
        .map(|row| ordinal(row, "compacted_through_sequence"))
        .collect::<Result<Vec<_>>>()?;
    let ForkCut {
        at_user_turn,
        cut,
        retained,
    } = fork_cut(
        &headers,
        |header| &header.message,
        &params.boundary,
        &cursors,
    )?;
    let files = named_files(retained.iter().map(|header| &header.message));
    let file_bytes = files
        .iter()
        .map(|(key, _)| key.size)
        .fold(0, usize::saturating_add);
    if file_bytes > MAX_FORK_ATTACHMENT_BYTES {
        return Err(ForkError::ForkFilesTooLarge(file_bytes));
    }
    let retained_sequences = retained
        .iter()
        .map(|header| header.message.sequence)
        .collect::<BTreeSet<_>>();
    let source_compactions = compactions
        .iter()
        .cloned()
        .map(serde_json::from_value::<CompactionGenerationRow>)
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(anyhow::Error::from)?;
    validate_compaction_chain(
        params.caller_node_did,
        params.source_session_id,
        params.caller_requester_did,
        &source_compactions,
    )?;

    let mut retained_segments = Vec::with_capacity(retained.len());
    {
        let mut reader =
            TxnCanonicalReader::new(txn, params.caller_node_did, params.caller_requester_did);
        reader.observe_headers(&headers);
        for origin in &retained {
            let (resolved, segments) = reader.load_message_segments(&origin.doc_id).await?;
            if resolved != origin.message {
                return Err(anyhow::anyhow!(
                    "fork origin header changed or conflicts during dependency validation"
                )
                .into());
            }
            retained_segments.push(segments);
        }
    }

    let created = ensure_session_in_txn(
        txn,
        crate::session::NewAgentSession {
            session_id: child,
            node_did: params.caller_node_did,
            agent_did: agent,
            requester_did: params.caller_requester_did,
            title: None,
            provenance: Some(gents_protocol::session::SessionProvenance {
                fork: Some(gents_protocol::session::SessionFork {
                    source_session_id: params.source_session_id.to_owned(),
                    at_user_turn,
                    before_message_key: match params.boundary {
                        ForkBoundary::BeforeMessageKey(key) => Some(key.to_owned()),
                        ForkBoundary::UserTurn(_) => None,
                    },
                    edit_client_did: edit_client_did.map(str::to_owned),
                }),
                ..Default::default()
            }),
            created_at: &chrono::Utc::now().to_rfc3339(),
        },
    )
    .await?;
    if !created {
        return Err(anyhow::anyhow!("fork child session already exists").into());
    }

    let session_doc_id = load_agent_session_owner_in_txn(txn, params.caller_node_did, child)
        .await?
        .context("created fork session is unavailable")?
        .doc_id;
    let creator_did = txn
        .actor_did()
        .context("fork requires an explicit creating actor")?
        .to_owned();
    let mut message_doc_ids = Vec::with_capacity(retained.len());
    let mut segment_doc_ids = Vec::new();
    let mut copied_closures = BTreeSet::new();
    let mut copied_tools = BTreeSet::new();

    for (origin, segments) in retained.iter().zip(&retained_segments) {
        copied_tools.extend(message_tool_references(&origin.message));
        let child_header = fork_header(
            origin.doc_id.clone(),
            child,
            sequence_message_key(
                params.caller_node_did,
                child,
                params.caller_requester_did,
                origin.message.sequence,
            ),
            &origin.message,
        );
        let response = txn
            .execute_client_signed_create(
                CREATE_AGENT_MESSAGE_MUTATION,
                &gents_store::config_client::session_children::fork_message_bound_variables_for_session(
                    txn,
                    &child_header,
                    session_doc_id.clone(),
                    agent.to_owned(),
                )?,
                gents_protocol::schemas::AGENT_MESSAGE,
            )
            .await?;
        message_doc_ids.push(
            gents_store::graphql::created_doc_id(&response, "AgentMessage")
                .map_err(anyhow::Error::from)?,
        );
        for reference in origin.message.payload_references() {
            let logical = &reference.close_doc_id;
            if !copied_closures.insert(logical.clone()) {
                continue;
            }
            for record in fork_closure_records(segments, logical)? {
                if let gents_protocol::output::OutputSource::ToolCall { tool_call_doc_id } =
                    &record.segment.source
                {
                    copied_tools.insert(tool_call_doc_id.clone());
                }
                let mut copy = record.segment.clone();
                copy.session_id = child.to_owned();
                copy.request_doc_id.clone_from(logical);
                let response = txn
                    .execute_client_signed_create(
                        CREATE_AGENT_OUTPUT_SEGMENT_MUTATION,
                        &gents_store::config_client::session_children::fork_output_segment_bound_variables_for_session(
                            txn,
                            &copy,
                            session_doc_id.clone(),
                            agent.to_owned(),
                        )?,
                        gents_protocol::schemas::AGENT_OUTPUT_SEGMENT,
                    )
                    .await?;
                segment_doc_ids.push(
                    gents_store::graphql::created_doc_id(&response, "AgentOutputSegment")
                        .map_err(anyhow::Error::from)?,
                );
            }
        }
    }

    for (key, name) in &files {
        copy_attachment_in_txn(txn, &parent_session_doc_id, &session_doc_id, key, name)
            .await
            .map_err(anyhow::Error::from)?;
    }

    copy_fork_inventory(
        txn,
        ForkInventorySource {
            params,
            session_doc_id: &parent_session_doc_id,
            agent_did: &parent.agent_did,
            tools: &copied_tools,
        },
        child,
        agent,
    )
    .await?;

    let mut copied_compactions = 0u32;
    let mut child_compactions = Vec::new();
    let mut prior_cursor = None::<u32>;
    for origin in compactions {
        let through = ordinal(&origin, "compacted_through_sequence")?;
        if u64::from(through) < cut {
            if !retained_sequences.contains(&through) {
                return Err(anyhow::anyhow!(
                    "fork compaction cursor does not name a retained child header"
                )
                .into());
            }
            let expected_versions = source_versions
                .iter()
                .filter(|(&sequence, _)| {
                    prior_cursor.is_none_or(|prior| sequence > prior) && sequence <= through
                })
                .map(|(_, fact)| fact.clone())
                .collect::<Vec<_>>();
            if let Some(existing_versions) = origin
                .get("source_message_versions")
                .filter(|value| !value.is_null())
            {
                let pinned: Vec<gents_protocol::transcript::TranscriptFactRef> =
                    serde_json::from_value(existing_versions.clone())
                        .map_err(anyhow::Error::from)?;
                if !pinned.is_empty() && pinned != expected_versions {
                    return Err(anyhow::anyhow!(
                        "fork compaction pinned source_message_versions disagree with source headers"
                    )
                    .into());
                }
            }
            child_compactions.push(fork_compaction(&origin, child, params, &expected_versions)?);
            prior_cursor = Some(through);
        }
    }
    let child_chain = child_compactions
        .iter()
        .cloned()
        .map(serde_json::from_value::<CompactionGenerationRow>)
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(anyhow::Error::from)?;
    validate_compaction_chain(
        params.caller_node_did,
        child,
        params.caller_requester_did,
        &child_chain,
    )?;
    for compaction in child_compactions {
        create_compaction(txn, compaction, &session_doc_id).await?;
        copied_compactions += 1;
    }
    let outcome = ForkOutcome {
        session_id: child.to_owned(),
        copied_messages: u32::try_from(retained.len()).map_err(anyhow::Error::from)?,
        copied_tool_calls: 0,
        copied_tool_results: 0,
        copied_compaction_entries: copied_compactions,
    };
    Ok(ForkPublication {
        outcome,
        intent: ForkRelationshipIntent {
            session_id: child.to_owned(),
            creator_did,
            session_doc_id,
            agent_doc_id,
            agent_did: agent.to_owned(),
            session_pending: true,
            segment_doc_ids,
            message_doc_ids,
        },
    })
}

#[cfg(test)]
mod inventory_tests;
#[cfg(test)]
mod tests {
    use super::*;
    use gents_protocol::output::{
        OutputOutcome, PayloadPresentation, PayloadRef, PresentedPayload,
    };

    #[test]
    fn runtime_context_keys_match_lean() {
        gents_lean_vocab::families::request_context_runtime_context_key::replay(|i| {
            gents_protocol::output::rows::is_runtime_context_key(&i.key)
        });
    }

    #[test]
    fn generated_fork_reference_authority_matches_native_decision() {
        gents_lean_vocab::families::contracts_fork_reference_authority::replay(|i| {
            gents_lean_vocab::families::contracts_fork_reference_authority::ForkAuthorityOutput {
                allowed: may_reuse_source_fragments(&i.source_agent, &i.target_agent),
            }
        });
    }

    fn modeled_message(row: &Value) -> TranscriptMessage {
        TranscriptMessage {
            native_request_id: None,
            message_key: row["key"].as_str().unwrap().to_owned(),
            sequence: u32::try_from(row["sequence"].as_u64().unwrap()).unwrap(),
            role: serde_json::from_value(row["role"].clone()).unwrap(),
            session_id: "source".into(),
            node_did: "node".into(),
            requester_did: Some("requester".into()),
            request_doc_id: Some("request".into()),
            publication: MessagePublication::RequestExecution {
                execution_generation: "generation".into(),
            },
            outcome: OutputOutcome::Complete,
            native_id: None,
            created_at: "2026-10-18T00:00:00Z".into(),
            blocks: row["blocks"]
                .as_array()
                .unwrap()
                .iter()
                .map(|block| match block.as_str().unwrap() {
                    "text" => MessageBlock::Text {
                        text: PresentedPayload {
                            output: PayloadRef {
                                close_doc_id: "close".into(),
                                stream: 0,
                            },
                            presentation: PayloadPresentation::Full,
                        },
                    },
                    "toolResult" => MessageBlock::ToolResult {
                        tool_call_doc_id: "tool".into(),
                        id: "call".into(),
                        call_id: None,
                        parts: Vec::new(),
                    },
                    other => panic!("untranslated modeled block {other}"),
                })
                .collect(),
        }
    }

    #[test]
    fn generated_edit_anchors_select_exact_canonical_user_messages() {
        gents_lean_vocab::families::contracts_edit_anchor_cut::replay(|i| {
            let messages = i
                .messages
                .iter()
                .map(|message| modeled_message(&serde_json::to_value(message).unwrap()))
                .collect::<Vec<_>>();
            let retained = match fork_cut(
                &messages,
                |message| message,
                &ForkBoundary::BeforeMessageKey(&i.key),
                &[],
            ) {
                Ok(fork) => Some(fork.retained.len() as u64),
                Err(ForkError::ForkMessageNotEditable(key)) if key == i.key => None,
                Err(error) => panic!("{}: {error}", i.name),
            };
            gents_lean_vocab::families::contracts_edit_anchor_cut::EditAnchorCut {
                cut: edit_cut(messages.iter(), &i.key).map(u64::from),
                retained_count: retained,
            }
        });
    }

    #[test]
    fn generated_edit_fork_bindings_control_destination_reuse() {
        fn scope(
            value: &gents_lean_vocab::families::contracts_edit_fork_decision::Scope,
        ) -> SessionScope {
            SessionScope {
                node_did: value.node.to_string(),
                session_id: value.session.to_string(),
                requester_did: value.requester.map(|id| id.to_string()),
            }
        }
        fn binding(
            value: &gents_lean_vocab::families::contracts_edit_fork_decision::EditForkBinding,
        ) -> EditForkBinding {
            EditForkBinding {
                client_did: value.client.to_string(),
                parent: scope(&value.parent),
                child: scope(&value.child),
                message_key: value.message_key.clone(),
            }
        }
        gents_lean_vocab::families::contracts_edit_fork_decision::replay::<String>(|i| {
            let retained = match (i.retained_kind.as_str(), &i.retained) {
                ("missing", None) => ExistingEditFork::Missing,
                ("unbound", None) => ExistingEditFork::Unbound,
                ("bound", Some(retained)) => ExistingEditFork::Bound(binding(retained)),
                other => panic!("untranslated retained fork {other:?}"),
            };
            match decide_edit_fork(&binding(&i.requested), &retained) {
                EditForkDecision::Create => "create",
                EditForkDecision::Reuse => "reuse",
                EditForkDecision::Refuse => "refuse",
            }
            .to_owned()
        });
    }

    #[nuclei::test]
    async fn retained_edit_fork_survives_reopen_without_copying_or_rechecking_current_agent() {
        use crate::session::publish_signed_history;
        use crate::test_support::{fork_reader_node, history_on, session_rewrite_rows};
        use gents_store::graphql::escape_graphql_string;
        use gents_store::identity::NodeIdentity as _;
        const SOURCE: &str = "retained-source";
        const CHILD: &str = "retained-child";
        let (mut db, user, client, binding) = fork_reader_node("retained-edit-fork").await;
        let node_did = db.node_identity.did().to_owned();
        let messages = (1..=3)
            .map(|sequence| format!("retained-{sequence}"))
            .collect::<Vec<_>>();
        let keys = publish_signed_history(&db, &user, &client, &binding, SOURCE, &messages).await;
        let params = ForkParams {
            source_session_id: SOURCE,
            boundary: ForkBoundary::BeforeMessageKey(&keys[2]),
            caller_node_did: &node_did,
            caller_requester_did: Some(user.did()),
            target_agent_did: None,
        };
        assert_eq!(
            fork_edit_on(&client, params.clone(), CHILD, user.did())
                .await
                .unwrap(),
            CHILD
        );
        let agent = escape_graphql_string(&binding.agent_did);
        let response = client
            .execute(&format!(
                r#"{{ Agent(filter: {{agent_did: {{_eq: "{agent}"}}}}, limit: 2) {{ _docID }} }}"#
            ))
            .await
            .unwrap();
        let [row] = response["data"]["Agent"].as_array().unwrap().as_slice() else {
            panic!("fixture Agent must be unique")
        };
        let doc = escape_graphql_string(row["_docID"].as_str().unwrap());
        let mutation = format!(
            r#"mutation($input: AgentMutationInputArg!) {{ update_Agent(docID: "{doc}", input: $input) {{ _docID }} }}"#
        );
        client
            .transact_write("test.disable_fork_agent", |txn| {
                let mutation = &mutation;
                Box::pin(async move {
                    txn.execute_client_signed_update(
                        mutation,
                        &serde_json::json!({"input":{"enabled":false}}),
                        gents_protocol::schemas::AGENT,
                    )
                    .await?;
                    Ok::<_, anyhow::Error>(())
                })
            })
            .await
            .unwrap();
        let before = session_rewrite_rows(&client).await;
        let history = history_on(&client, CHILD, &node_did, Some(user.did()), None)
            .await
            .unwrap();
        assert_eq!(history.len(), 2);
        drop(client);
        db.simulate_process_crash().await.unwrap();
        let client = db.client_access(&user);
        assert_eq!(
            fork_edit_on(&client, params.clone(), CHILD, user.did())
                .await
                .unwrap(),
            CHILD
        );
        assert_eq!(session_rewrite_rows(&client).await, before);
        assert_eq!(
            history_on(&client, CHILD, &node_did, Some(user.did()), None)
                .await
                .unwrap(),
            history
        );
        let foreign = nuclei::task::spawn_blocking(|| {
            gents_store::test_support::test_identity("retained-foreign")
        })
        .await;
        for changed in [
            ForkParams {
                boundary: ForkBoundary::BeforeMessageKey(&keys[1]),
                ..params.clone()
            },
            ForkParams {
                source_session_id: "another-source",
                ..params.clone()
            },
            ForkParams {
                caller_requester_did: Some(foreign.did()),
                ..params.clone()
            },
        ] {
            assert!(fork_edit_on(&client, changed, CHILD, user.did())
                .await
                .is_err());
            assert_eq!(session_rewrite_rows(&client).await, before);
        }
        assert!(fork_edit_on(&client, params.clone(), CHILD, foreign.did())
            .await
            .is_err());
        assert_eq!(session_rewrite_rows(&client).await, before);
        client
            .transact_write("test.unbound_fork_session", |txn| {
                let binding = &binding;
                let node_did = &node_did;
                let user = &user;
                Box::pin(async move {
                    ensure_session_in_txn(
                        txn,
                        crate::session::NewAgentSession {
                            session_id: "unbound-child",
                            node_did,
                            agent_did: &binding.agent_did,
                            requester_did: Some(user.did()),
                            title: None,
                            provenance: None,
                            created_at: "2026-09-22T00:00:00Z",
                        },
                    )
                    .await?;
                    Ok::<_, anyhow::Error>(())
                })
            })
            .await
            .unwrap();
        let unbound_before = session_rewrite_rows(&client).await;
        assert!(fork_edit_on(&client, params, "unbound-child", user.did())
            .await
            .is_err());
        assert_eq!(session_rewrite_rows(&client).await, unbound_before);
        db.node.shutdown().await.expect("shut down test node");
    }
}
