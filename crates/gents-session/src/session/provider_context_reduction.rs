use anyhow::{Context, Result};
#[cfg(feature = "embedded-node")]
use defra_node::Node as EmbeddedNode;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use gents_loop::claude_messages_body::{prepare_replay_checkpoint, ReplayTag, TaggedAssistantRow};
use gents_loop::compaction::history::StubReceipt;
use gents_loop::loop_stream::TaggedMessage;
use gents_protocol::message::Message;
use gents_protocol::output::rows::{request_output_segments_filter, RequestOutputScope};
use gents_protocol::transcript::{SourceBoundary, TranscriptFactRef};
use gents_store::graphql::escape_graphql_string;

const REDUCTION_KEY_PREFIX: &str = "provider-context-reduction:v1";
const SOURCE_BOUNDARY_VERSION: u32 = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProducerCallRef {
    pub call_id: String,
    pub call_seq: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplayRowAssociation {
    pub source: Option<ReplayTag>,
    pub physical_header: Option<String>,
    pub block_indices: Vec<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_time: Option<gents_protocol::message_time::MessageTime>,
    /// The row's stub receipts while its reduction is staged. Never persisted,
    /// so a later replay of the reduction reports no stub it did not make.
    #[serde(skip)]
    pub stub_receipts: Vec<StubReceipt>,
    /// True when this row is the current resumed request's stored `<context>`
    /// message. Defaults to false on older checkpoints.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub current_request_context: bool,
    /// True when this row is a runtime-published `<context>` message identified
    /// by canonical key.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_runtime_context: bool,
    /// True when this row is covered by the session's active sticky prune cursor.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub covered_by_prune_cursor: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_request_doc_id: Option<String>,
}

impl ReplayRowAssociation {
    fn from_tagged(row: &TaggedMessage) -> Self {
        Self {
            source: row.source.clone(),
            physical_header: row.physical_header.clone(),
            block_indices: row.block_indices.clone(),
            message_time: row.message_time,
            stub_receipts: row.stub_receipts.clone(),
            current_request_context: row.current_request_context,
            is_runtime_context: row.is_runtime_context,
            covered_by_prune_cursor: row.covered_by_prune_cursor,
            user_request_doc_id: row.user_request_doc_id.clone(),
        }
    }

    fn attach(self, message: Message) -> TaggedMessage {
        TaggedMessage {
            message_time: self.message_time,
            message,
            source: self.source,
            physical_header: self.physical_header,
            block_indices: self.block_indices,
            stub_receipts: self.stub_receipts,
            current_request_context: self.current_request_context,
            is_runtime_context: self.is_runtime_context,
            covered_by_prune_cursor: self.covered_by_prune_cursor,
            user_request_doc_id: self.user_request_doc_id,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplayAssociations {
    pub required: Vec<ReplayTag>,
    pub prefix_rows: Vec<ReplayRowAssociation>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kept_rows: Vec<ReplayRowAssociation>,
    pub retained_rows: Vec<ReplayRowAssociation>,
}

impl ReplayAssociations {
    pub fn from_tagged_split(
        required: Vec<ReplayTag>,
        prefix: &[TaggedMessage],
        suffix: &[TaggedMessage],
        kept: &[TaggedMessage],
    ) -> Self {
        Self {
            required,
            prefix_rows: prefix
                .iter()
                .map(ReplayRowAssociation::from_tagged)
                .collect(),
            kept_rows: kept.iter().map(ReplayRowAssociation::from_tagged).collect(),
            retained_rows: suffix
                .iter()
                .map(ReplayRowAssociation::from_tagged)
                .collect(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderContextReduction {
    #[serde(default, rename = "_docID")]
    pub doc_id: String,
    pub reduction_key: String,
    pub node_did: String,
    #[serde(default)]
    pub requester_did: Option<String>,
    pub session_id: String,
    pub request_id: String,
    pub request_doc_id: String,
    pub request_commit_cid: String,
    pub reduction_index: i64,
    pub turn_index: i64,
    #[serde(default)]
    pub parent_reduction_key: Option<String>,
    #[serde(default)]
    pub producer_call_id: Option<String>,
    #[serde(default)]
    pub producer_call_seq: Option<i64>,
    pub source_boundary_json: String,
    pub compacted_prefix_json: String,
    pub retained_suffix_json: String,
    pub pair_closed: bool,
    pub checkpoint_messages_json: String,
    pub replay_associations_json: String,
    pub summary: String,
    pub messages_compacted: i64,
    pub original_tokens: i64,
    pub compacted_tokens: i64,
    pub created_at: String,
}

impl ProviderContextReduction {
    pub fn compacted_prefix_messages(&self) -> Result<Vec<Message>> {
        serde_json::from_str(&self.compacted_prefix_json)
            .context("decoding ProviderContextReduction compacted_prefix_json")
    }

    pub fn checkpoint_messages(&self) -> Result<Vec<Message>> {
        let suffix: Vec<Message> = serde_json::from_str(&self.retained_suffix_json)
            .context("decoding ProviderContextReduction retained_suffix_json")?;
        let kept = self.replay_associations()?.kept_rows.len();
        decode_checkpoint(&self.checkpoint_messages_json, &suffix, &self.summary, kept)
    }

    pub fn replay_associations(&self) -> Result<ReplayAssociations> {
        serde_json::from_str(&self.replay_associations_json)
            .context("decoding ProviderContextReduction replay_associations_json")
    }

    pub fn checkpoint_tagged_messages(&self) -> Result<Vec<TaggedMessage>> {
        tagged_checkpoint(
            &self.compacted_prefix_json,
            &self.retained_suffix_json,
            &self.replay_associations_json,
            &self.checkpoint_messages_json,
            &self.summary,
            &self.request_doc_id,
        )
    }

    pub fn source_boundary(&self) -> Result<SourceBoundary> {
        serde_json::from_str(&self.source_boundary_json)
            .context("decoding ProviderContextReduction source_boundary_json")
    }

    pub fn active_reduction_keys(&self) -> Vec<String> {
        vec![self.reduction_key.clone()]
    }
}

#[derive(Debug)]
pub struct NewProviderContextReduction<'a> {
    pub agent_did: &'a str,
    pub node_did: &'a str,
    pub requester_did: Option<&'a str>,
    pub session_id: &'a str,
    pub request_id: &'a str,
    pub request_doc_id: &'a str,
    pub request_commit_cid: &'a str,
    pub reduction_index: usize,
    pub turn_index: usize,
    pub parent_reduction_key: Option<&'a str>,
    pub producer_call: Option<&'a ProducerCallRef>,
    pub source_boundary: &'a SourceBoundary,
    pub compacted_prefix: &'a [Message],
    pub retained_suffix: &'a [Message],
    pub kept_messages: &'a [Message],
    pub checkpoint_messages: &'a [Message],
    pub replay_associations: &'a ReplayAssociations,
    pub summary: &'a str,
    pub original_tokens: usize,
    pub compacted_tokens: usize,
}

pub struct NewExactProviderContextReduction<'a> {
    pub agent_did: &'a str,
    pub node_did: &'a str,
    pub requester_did: Option<&'a str>,
    pub session_id: &'a str,
    pub request_id: &'a str,
    pub request_doc_id: &'a str,
    pub request_commit_cid: &'a str,
    pub reduction_index: usize,
    pub turn_index: usize,
    pub parent_reduction_key: Option<&'a str>,
    pub producer_call: Option<&'a ProducerCallRef>,
    pub source_boundary: &'a SourceBoundary,
    pub kept_messages: &'a [Message],
    pub replay_associations: &'a ReplayAssociations,
    pub original_tokens: usize,
    pub compacted_tokens: usize,
}

fn tagged_checkpoint(
    compacted_prefix_json: &str,
    retained_suffix_json: &str,
    replay_associations_json: &str,
    checkpoint_messages_json: &str,
    summary: &str,
    request_doc_id: &str,
) -> Result<Vec<TaggedMessage>> {
    let prefix: Vec<Message> = serde_json::from_str(compacted_prefix_json)
        .context("decoding ProviderContextReduction compacted_prefix_json")?;
    let suffix: Vec<Message> = serde_json::from_str(retained_suffix_json)
        .context("decoding ProviderContextReduction retained_suffix_json")?;
    let associations: ReplayAssociations = serde_json::from_str(replay_associations_json)
        .context("decoding ProviderContextReduction replay_associations_json")?;
    let kept_len = associations.kept_rows.len();
    let summary_len = usize::from(!summary.trim().is_empty());
    let checkpoint = decode_checkpoint(checkpoint_messages_json, &suffix, summary, kept_len)?;
    let kept = checkpoint_kept(&checkpoint, summary, kept_len).to_vec();
    validate_replay_associations(&associations, &prefix, &kept, &suffix, request_doc_id)?;
    let mut tagged = Vec::with_capacity(checkpoint.len());
    if summary_len == 1 {
        tagged.push(TaggedMessage::unassociated(checkpoint[0].clone()));
    }
    tagged.extend(
        kept.into_iter()
            .zip(associations.kept_rows)
            .map(|(message, association)| association.attach(message)),
    );
    tagged.extend(
        suffix
            .into_iter()
            .zip(associations.retained_rows)
            .map(|(message, association)| association.attach(message)),
    );
    Ok(tagged)
}

/// A validated reduction that has not been written. Its checkpoint is the
/// provider view the loop measures; `commit` writes the row, and dropping it
/// discards the reduction, so a rebuilt request that cannot fit leaves no row
/// (`Compaction.ReductionEngine.commitRequestLocalAfterRebuild`).
#[derive(Debug)]
pub struct StagedProviderContextReduction {
    intended: IntendedReduction,
    retained_receipts: Vec<Vec<StubReceipt>>,
}

impl StagedProviderContextReduction {
    pub(crate) fn reduction_key(&self) -> &str {
        &self.intended.reduction_key
    }

    pub(crate) fn checkpoint_tagged_messages(&self) -> Result<Vec<TaggedMessage>> {
        let intended = &self.intended;
        let mut messages = tagged_checkpoint(
            &intended.compacted_prefix_json,
            &intended.retained_suffix_json,
            &intended.replay_associations_json,
            &intended.checkpoint_messages_json,
            &intended.summary,
            &intended.request_doc_id,
        )?;
        let suffix = messages.len() - self.retained_receipts.len();
        for (row, receipts) in messages[suffix..].iter_mut().zip(&self.retained_receipts) {
            row.stub_receipts.clone_from(receipts);
        }
        Ok(messages)
    }

    /// The loop's turn outcome for this staged reduction: the checkpoint is
    /// measured in memory and the row is written only by the loop's commit.
    #[cfg(feature = "embedded-node")]
    pub fn into_turn_outcome(
        self,
        node: std::sync::Arc<EmbeddedNode>,
        signer: gents_store::identity::ManagedAgentSigner,
    ) -> Result<gents_loop::loop_stream::TurnCompactionOutcome> {
        let messages = self.checkpoint_tagged_messages()?;
        let reduction_key = self.reduction_key().to_string();
        let staged = std::sync::Arc::new(self);
        Ok(gents_loop::loop_stream::TurnCompactionOutcome::Reduced {
            messages,
            reduction_key,
            adopted_reduction_keys: Vec::new(),
            commit: gents_loop::loop_stream::TurnReductionCommit::new(move || {
                let staged = std::sync::Arc::clone(&staged);
                let node = std::sync::Arc::clone(&node);
                let signer = signer.clone();
                async move {
                    staged
                        .commit(&node, &signer)
                        .await
                        .map(drop)
                        .map_err(|error| {
                            match gents_store::config_client::transient_store_class_in(
                                error.as_ref(),
                            ) {
                                gents_store::config_client::StoreTransientClass::TransientUncommitted => {
                                    gents_loop::loop_stream::TurnCompactionError::TransientStore(
                                        error.into(),
                                    )
                                }
                                gents_store::config_client::StoreTransientClass::TransientUnknownOutcome => {
                                    gents_loop::loop_stream::TurnCompactionError::TransientStoreUnknownOutcome(
                                        error.into(),
                                    )
                                }
                                gents_store::config_client::StoreTransientClass::NotTransient => {
                                    gents_loop::loop_stream::TurnCompactionError::Compactor(
                                        error.into(),
                                    )
                                }
                            }
                        })
                }
            }),
        })
    }

    #[cfg(feature = "embedded-node")]
    pub(crate) async fn commit(
        &self,
        node: &std::sync::Arc<EmbeddedNode>,
        signer: &gents_store::identity::ManagedAgentSigner,
    ) -> Result<ProviderContextReduction> {
        let intended = &self.intended;
        anyhow::ensure!(
            signer.did() == intended.agent_did && signer.node_did() == intended.node_did,
            "provider context reduction differs from managed Agent signer"
        );
        let reduction_key = intended.reduction_key.clone();
        let actor = identity::Did::new(intended.agent_did.clone())?;
        let access = gents_store::config_client::ConfigAccess::local_with_agent_signer(
            node.clone(),
            actor,
            signer.clone(),
        )?;
        match load_by_key(
            &access,
            &intended.node_did,
            &intended.session_id,
            &reduction_key,
        )
        .await?
        .as_slice()
        {
            [] => {}
            [existing] => {
                intended.ensure_matches(existing)?;
                return Ok(existing.clone());
            }
            twins => anyhow::bail!(
                "provider-context reduction key {reduction_key} has {} visible logical twins",
                twins.len()
            ),
        }

        let created_at = chrono::Utc::now().to_rfc3339();
        access
            .transact_write("provider_context.create_reduction", |txn| {
                let intended = &intended;
                let created_at = &created_at;
                Box::pin(async move {
                    let (session_doc_id, agent_did) =
                        gents_store::config_client::session_children::agent_session_child_binding_in_txn(
                            txn,
                            &intended.node_did,
                            &intended.session_id,
                            intended.requester_did.as_deref(),
                        )
                        .await?;
                    anyhow::ensure!(
                        agent_did == intended.agent_did,
                        "reduction agent differs from session agent"
                    );
                    let block_scope = gents_inference::rendered_request::sink::BlockScope {
                        session_doc_id,
                        agent_did,
                    };
                    let compacted_prefix_json =
                        gents_inference::rendered_request::sink::store_shared_json_in_txn(
                            txn,
                            &block_scope,
                            &intended.compacted_prefix_json,
                        )
                        .await?;
                    let retained_suffix_json =
                        gents_inference::rendered_request::sink::store_shared_json_in_txn(
                            txn,
                            &block_scope,
                            &intended.retained_suffix_json,
                        )
                        .await?;
                    let rendered = {
                        use gents_protocol::document_query::{
                            fields::provider_context_reduction as fields, Create, Input,
                        };
                        Create::new(
                            Input::new()
                                .set(fields::FILED_UNDER_ID, &block_scope.session_doc_id)
                                .set(fields::REDUCTION_KEY, &intended.reduction_key)
                                .set(fields::NODE_DID, &intended.node_did)
                                .set_optional(fields::REQUESTER_DID, intended.requester_did.as_deref())
                                .set(fields::SESSION_ID, &intended.session_id)
                                .set(fields::SESSION_DOC_ID, &block_scope.session_doc_id)
                                .set(fields::AGENT_DID, &block_scope.agent_did)
                                .set(fields::REQUEST_ID, &intended.request_id)
                                .set(fields::REQUEST_DOC_ID, &intended.request_doc_id)
                                .set(fields::REQUEST_COMMIT_CID, &intended.request_commit_cid)
                                .set(fields::REDUCTION_INDEX, intended.reduction_index)
                                .set(fields::TURN_INDEX, intended.turn_index)
                                .set_optional(
                                    fields::PARENT_REDUCTION_KEY,
                                    intended.parent_reduction_key.as_deref(),
                                )
                                .set_optional(
                                    fields::PRODUCER_CALL_ID,
                                    intended.producer_call_id.as_deref(),
                                )
                                .set_optional(fields::PRODUCER_CALL_SEQ, intended.producer_call_seq)
                                .set(fields::SOURCE_BOUNDARY_JSON, &intended.source_boundary_json)
                                .set(fields::COMPACTED_PREFIX_JSON, &compacted_prefix_json)
                                .set(fields::RETAINED_SUFFIX_JSON, &retained_suffix_json)
                                .set(fields::PAIR_CLOSED, true)
                                .set(
                                    fields::CHECKPOINT_MESSAGES_JSON,
                                    &intended.checkpoint_messages_json,
                                )
                                .set(
                                    fields::REPLAY_ASSOCIATIONS_JSON,
                                    &intended.replay_associations_json,
                                )
                                .set(fields::SUMMARY, &intended.summary)
                                .set(fields::MESSAGES_COMPACTED, intended.messages_compacted)
                                .set(fields::ORIGINAL_TOKENS, intended.original_tokens)
                                .set(fields::COMPACTED_TOKENS, intended.compacted_tokens)
                                .set(fields::CREATED_AT, created_at),
                        )
                        .render()
                    };
                    let response = txn.run(&rendered).await?;
                    let doc_id = gents_store::graphql::created_doc_id(
                        &response,
                        "ProviderContextReduction",
                    )?;
                    txn.add_resource_relationship(
                        "ProviderContextReduction",
                        &doc_id,
                        "parent",
                        "sessions",
                        &block_scope.session_doc_id,
                    )
                    .await?;
                    Ok::<_, anyhow::Error>(())
                })
            })
            .await
            .with_context(|| format!("creating ProviderContextReduction {reduction_key}"))?;

        let rows = load_by_key(
            &access,
            &intended.node_did,
            &intended.session_id,
            &reduction_key,
        )
        .await?;
        if rows.len() != 1 {
            anyhow::bail!(
                "provider-context reduction key {reduction_key} has {} visible logical twins after create",
                rows.len()
            );
        }
        intended.ensure_matches(&rows[0])?;
        Ok(rows.into_iter().next().expect("length checked"))
    }
}

pub fn reduction_key(
    node_did: &str,
    session_id: &str,
    request_doc_id: &str,
    turn_index: usize,
    reduction_index: usize,
) -> Result<String> {
    let digest = gents_inference::rendered_request::sha256_canonical_json(&json!([
        node_did,
        session_id,
        request_doc_id,
        turn_index,
        reduction_index
    ]))?;
    Ok(format!("{REDUCTION_KEY_PREFIX}:{digest}"))
}

pub async fn capture_source_boundary(
    access: &gents_store::config_client::ConfigAccess,
    session_id: &str,
    node_did: &str,
    requester_did: Option<&str>,
    request_doc_id: &str,
    request_commit_cid: &str,
) -> Result<SourceBoundary> {
    let session_scope =
        gents_protocol::session::filed_session_scope_filter(node_did, session_id, requester_did);
    let query = format!(
        r#"{{
            AgentMessage(
                filter: {{ {session_scope} }},
                order: {{ sequence: DESC }},
                limit: 1
            ) {{
                _docID
                sequence
            }}
        }}"#,
    );
    access
        .transact_readonly("provider_context.capture_source_boundary", |txn| {
            let query = &query;
            Box::pin(async move {
                let response = txn.execute(query).await?;
                let rows = response
                    .get("data")
                    .and_then(|data| data.get("AgentMessage"))
                    .and_then(Value::as_array)
                    .context(
                        "capturing provider-context source boundary omitted AgentMessage rows",
                    )?;
                let canonical_through = match rows.as_slice() {
                    [] => None,
                    [row] => {
                        let doc_id = required_str(row, "_docID")?;
                        let sequence = row
                            .get("sequence")
                            .and_then(Value::as_i64)
                            .with_context(|| format!("AgentMessage {doc_id} has no sequence"))?;
                        let commit = gents_store::graphql::newest_document_composite_commit_in_txn(
                            txn,
                            doc_id,
                            &format!("AgentMessage {doc_id} source boundary"),
                        )
                        .await?
                        .with_context(|| {
                            format!("AgentMessage {doc_id} has no composite commit CID")
                        })?;
                        Some(TranscriptFactRef {
                            doc_id: doc_id.to_string(),
                            sequence,
                            commit_cid: commit.cid,
                        })
                    }
                    rows => anyhow::bail!(
                        "capturing provider-context source boundary returned {} high-water rows",
                        rows.len()
                    ),
                };
                Ok(SourceBoundary {
                    boundary_version: SOURCE_BOUNDARY_VERSION,
                    request_doc_id: request_doc_id.to_string(),
                    request_commit_cid: request_commit_cid.to_string(),
                    canonical_through,
                })
            })
        })
        .await
}

#[cfg(all(feature = "embedded-node", any(test, feature = "test-fixtures")))]
pub async fn persist(
    node: &std::sync::Arc<EmbeddedNode>,
    signer: &gents_store::identity::ManagedAgentSigner,
    input: NewProviderContextReduction<'_>,
) -> Result<ProviderContextReduction> {
    stage(input)?.commit(node, signer).await
}

pub fn stage(input: NewProviderContextReduction<'_>) -> Result<StagedProviderContextReduction> {
    if input.checkpoint_messages.is_empty() {
        anyhow::bail!("provider-context reduction checkpoint cannot be empty");
    }
    if input.reduction_index == 0 {
        anyhow::bail!("provider-context reduction index starts at one");
    }
    validate_source_boundary(
        input.source_boundary,
        input.request_doc_id,
        input.request_commit_cid,
    )?;
    let pair_closed = gents_inference::compaction::pair_safe_boundary(
        &[
            input.compacted_prefix.to_vec(),
            input.retained_suffix.to_vec(),
        ]
        .concat(),
        input.compacted_prefix.len(),
    ) == input.compacted_prefix.len();
    if !pair_closed {
        anyhow::bail!("provider-context reduction split crosses an open tool-call/result pair");
    }
    if !input.kept_messages.is_empty() && input.summary.trim().is_empty() {
        anyhow::bail!("provider-context reduction keeps messages without a summary");
    }
    let expected_checkpoint =
        checkpoint_from_suffix(input.kept_messages, input.retained_suffix, input.summary);
    if input.checkpoint_messages != expected_checkpoint {
        anyhow::bail!(
            "provider-context reduction checkpoint disagrees with its summary, kept messages and retained suffix"
        );
    }
    validate_replay_associations(
        input.replay_associations,
        input.compacted_prefix,
        input.kept_messages,
        input.retained_suffix,
        input.request_doc_id,
    )?;
    let reduction_key = reduction_key(
        input.node_did,
        input.session_id,
        input.request_doc_id,
        input.turn_index,
        input.reduction_index,
    )?;
    Ok(StagedProviderContextReduction {
        intended: IntendedReduction::from_input(&input, reduction_key)?,
        retained_receipts: input
            .replay_associations
            .retained_rows
            .iter()
            .map(|row| row.stub_receipts.clone())
            .collect(),
    })
}

#[cfg(test)]
mod durable_reduction_tests;

pub fn stage_exact(
    input: NewExactProviderContextReduction<'_>,
    reduction: gents_inference::compaction::ExactReduction<'_>,
) -> Result<StagedProviderContextReduction> {
    let checkpoint_messages = {
        let mut messages = reduction.checkpoint_messages();
        messages.truncate(messages.len() - reduction.retained_suffix.len());
        messages.extend_from_slice(input.kept_messages);
        messages.extend_from_slice(reduction.retained_suffix);
        messages
    };
    stage(NewProviderContextReduction {
        agent_did: input.agent_did,
        node_did: input.node_did,
        requester_did: input.requester_did,
        session_id: input.session_id,
        request_id: input.request_id,
        request_doc_id: input.request_doc_id,
        request_commit_cid: input.request_commit_cid,
        reduction_index: input.reduction_index,
        turn_index: input.turn_index,
        parent_reduction_key: input.parent_reduction_key,
        producer_call: input.producer_call,
        source_boundary: input.source_boundary,
        compacted_prefix: reduction.compacted_prefix,
        retained_suffix: reduction.retained_suffix,
        kept_messages: input.kept_messages,
        checkpoint_messages: &checkpoint_messages,
        replay_associations: input.replay_associations,
        summary: reduction.checkpoint,
        original_tokens: input.original_tokens,
        compacted_tokens: input.compacted_tokens,
    })
}

pub async fn load_for_request(
    access: &gents_store::config_client::ConfigAccess,
    scope: RequestOutputScope<'_>,
) -> Result<Vec<ProviderContextReduction>> {
    let request_doc_id = scope.request_doc_id;
    let query = format!(
        r#"{{
            ProviderContextReduction(
                filter: {{ {} }},
                order: [{{ reduction_index: ASC }}, {{ created_at: ASC }}]
            ) {{ {} }}
        }}"#,
        request_output_segments_filter(scope),
        REDUCTION_FIELDS
    );
    let response = access.execute(&query).await.with_context(|| {
        format!("loading ProviderContextReduction for request {request_doc_id}")
    })?;
    let mut rows: Vec<ProviderContextReduction> = serde_json::from_value(
        response
            .get("data")
            .and_then(|data| data.get("ProviderContextReduction"))
            .cloned()
            .context("provider-context reduction query omitted its rows")?,
    )?;
    hydrate_rows(access, &mut rows).await?;
    validate_chain(&rows)?;
    validate_recoverable_rows(&rows)?;
    Ok(rows)
}

/// Restore only the crash cut this fact closes; once captured for a provider
/// call, a restarted request deliberately derives from canonical history
/// instead of pretending the call outcome is known.
pub async fn load_unconsumed_for_request(
    access: &gents_store::config_client::ConfigAccess,
    scope: RequestOutputScope<'_>,
) -> Result<Option<(ProviderContextReduction, Vec<String>)>> {
    let request_doc_id = scope.request_doc_id;
    let reductions = load_for_request(access, scope).await?;
    let Some(latest) = reductions.last() else {
        return Ok(None);
    };
    let lineage_keys = reductions
        .iter()
        .map(|row| row.reduction_key.clone())
        .collect::<Vec<_>>();
    let rendered = format!(
        r#"{{ RenderedRequest(
            filter: {{
                {}
                capture_scope: {{ _like: "inference.%" }}
                turn_index: {{ _ge: {} }}
                provenance_json: {{ _like: "%{}%" }}
            }},
            order: [{{ turn_index: DESC }}, {{ attempt: DESC }}],
            limit: 64
        ) {{ capture_scope turn_index provenance_json }} }}"#,
        request_output_segments_filter(scope),
        latest.turn_index,
        escape_graphql_string(&latest.reduction_key)
    );
    let response = access.execute(&rendered).await.with_context(|| {
        format!("checking ProviderContextReduction consumption for request {request_doc_id}")
    })?;
    let captures = response
        .get("data")
        .and_then(|data| data.get("RenderedRequest"))
        .and_then(Value::as_array)
        .cloned()
        .context("provider-context consumption query omitted its capture rows")?;
    let mut consumed = false;
    for row in captures {
        let Some(scope) = row.get("capture_scope").and_then(Value::as_str) else {
            tracing::warn!(
                request_doc_id,
                "ignoring RenderedRequest without capture scope"
            );
            continue;
        };
        let Some(turn_index) = row.get("turn_index").and_then(Value::as_i64) else {
            tracing::warn!(
                request_doc_id,
                scope,
                "ignoring RenderedRequest without turn index"
            );
            continue;
        };
        let Some(provenance) = row.get("provenance_json").and_then(Value::as_str) else {
            tracing::warn!(
                request_doc_id,
                scope,
                "ignoring RenderedRequest without provenance"
            );
            continue;
        };
        consumed |= rendered_capture_cites_reduction(
            scope,
            turn_index,
            provenance,
            latest.turn_index,
            &latest.reduction_key,
        );
    }
    Ok((!consumed).then(|| (latest.clone(), lineage_keys)))
}

pub fn rendered_capture_cites_reduction(
    capture_scope: &str,
    capture_turn_index: i64,
    provenance_json: &str,
    reduction_turn_index: i64,
    reduction_key: &str,
) -> bool {
    use gents_protocol::rendered_request::{CaptureScope, CaptureScopeKind, ParsedProvenance};

    let Ok(scope) = capture_scope.parse::<CaptureScope>() else {
        return false;
    };
    if scope.kind != CaptureScopeKind::Inference || capture_turn_index < reduction_turn_index {
        return false;
    }
    let Ok(ParsedProvenance::Manifest(manifest)) =
        gents_protocol::rendered_request::ProvenanceManifest::parse(provenance_json)
    else {
        return false;
    };
    manifest
        .assembly_trace
        .reduction_keys
        .iter()
        .any(|key| key == reduction_key)
}

const REDUCTION_FIELDS: &str = "_docID reduction_key node_did requester_did session_id request_id request_doc_id request_commit_cid reduction_index turn_index parent_reduction_key producer_call_id producer_call_seq source_boundary_json compacted_prefix_json retained_suffix_json pair_closed checkpoint_messages_json replay_associations_json summary messages_compacted original_tokens compacted_tokens created_at";

/// Probe uncertain reduction keys from earlier unknown-outcome commits via
/// `load_by_key` before selecting the next `reduction_index`. Any key that
/// landed durably is adopted into the returned `(effective_prior, adopted)`
/// lists so the next reduction chains off it instead of colliding at the same
/// index.
pub async fn resolve_prior_reduction_keys(
    access: &gents_store::config_client::ConfigAccess,
    node_did: &str,
    session_id: &str,
    prior_keys: &[String],
    uncertain_keys: &[String],
) -> Result<(Vec<String>, Vec<String>)> {
    let mut effective_prior = prior_keys.to_vec();
    let mut adopted = Vec::new();
    for key in uncertain_keys {
        if effective_prior.contains(key) {
            continue;
        }
        match load_by_key(access, node_did, session_id, key)
            .await?
            .as_slice()
        {
            [] => {}
            [existing] => {
                effective_prior.push(existing.reduction_key.clone());
                adopted.push(existing.reduction_key.clone());
            }
            twins => anyhow::bail!(
                "provider-context reduction key {key} has {} visible logical twins",
                twins.len()
            ),
        }
    }
    Ok((effective_prior, adopted))
}

async fn load_by_key(
    access: &gents_store::config_client::ConfigAccess,
    node_did: &str,
    session_id: &str,
    reduction_key: &str,
) -> Result<Vec<ProviderContextReduction>> {
    use gents_protocol::document_query::{
        fields::provider_context_reduction as fields, filed_under_session, Filter, Query, Selection,
    };
    let query = Query::select(Selection::owned(REDUCTION_FIELDS))
        .filter(Filter::eq(fields::REDUCTION_KEY, reduction_key))
        .filter(filed_under_session(node_did, session_id))
        .render();
    let response = access
        .read(&query)
        .await
        .with_context(|| format!("loading ProviderContextReduction key {reduction_key}"))?;
    let mut rows = serde_json::from_value(
        response
            .get("data")
            .and_then(|data| data.get("ProviderContextReduction"))
            .cloned()
            .unwrap_or_else(|| json!([])),
    )
    .context("decoding ProviderContextReduction rows")?;
    hydrate_rows(access, &mut rows).await?;
    Ok(rows)
}

async fn hydrate_rows<R>(reader: &R, rows: &mut Vec<ProviderContextReduction>) -> Result<()>
where
    R: gents_inference::rendered_request::CaptureBlockReader + Sync,
{
    let mut cache = gents_inference::rendered_request::CaptureReadCache::default();
    for row in rows {
        row.compacted_prefix_json = gents_inference::rendered_request::load_shared_json(
            reader,
            &row.compacted_prefix_json,
            &mut cache,
        )
        .await?;
        row.retained_suffix_json = gents_inference::rendered_request::load_shared_json(
            reader,
            &row.retained_suffix_json,
            &mut cache,
        )
        .await?;
    }
    Ok(())
}

#[derive(Debug)]
struct IntendedReduction {
    agent_did: String,
    reduction_key: String,
    node_did: String,
    requester_did: Option<String>,
    session_id: String,
    request_id: String,
    request_doc_id: String,
    source_boundary_json: String,
    compacted_prefix_json: String,
    retained_suffix_json: String,
    checkpoint_messages_json: String,
    replay_associations_json: String,
    request_commit_cid: String,
    reduction_index: i64,
    turn_index: i64,
    parent_reduction_key: Option<String>,
    producer_call_id: Option<String>,
    producer_call_seq: Option<i64>,
    summary: String,
    messages_compacted: i64,
    original_tokens: i64,
    compacted_tokens: i64,
}

impl IntendedReduction {
    fn from_input(input: &NewProviderContextReduction<'_>, reduction_key: String) -> Result<Self> {
        Ok(Self {
            reduction_key,
            agent_did: input.agent_did.to_owned(),
            node_did: input.node_did.to_string(),
            requester_did: input.requester_did.map(ToOwned::to_owned),
            session_id: input.session_id.to_string(),
            request_id: input.request_id.to_string(),
            request_doc_id: input.request_doc_id.to_string(),
            source_boundary_json: gents_inference::rendered_request::canonical_json_string(
                &serde_json::to_value(input.source_boundary)?,
            )?,
            compacted_prefix_json: gents_inference::rendered_request::canonical_json_string(
                &serde_json::to_value(input.compacted_prefix)?,
            )?,
            retained_suffix_json: gents_inference::rendered_request::canonical_json_string(
                &serde_json::to_value(input.retained_suffix)?,
            )?,
            checkpoint_messages_json: encode_checkpoint(
                input.checkpoint_messages,
                input.summary,
                input.replay_associations.kept_rows.len(),
            )?,
            replay_associations_json: gents_inference::rendered_request::canonical_json_string(
                &serde_json::to_value(input.replay_associations)?,
            )?,
            request_commit_cid: input.request_commit_cid.to_string(),
            reduction_index: i64::try_from(input.reduction_index).unwrap_or(i64::MAX),
            turn_index: i64::try_from(input.turn_index).unwrap_or(i64::MAX),
            parent_reduction_key: input.parent_reduction_key.map(ToOwned::to_owned),
            producer_call_id: input.producer_call.map(|producer| producer.call_id.clone()),
            producer_call_seq: input.producer_call.map(|producer| producer.call_seq),
            summary: input.summary.trim().to_string(),
            messages_compacted: i64::try_from(input.compacted_prefix.len()).unwrap_or(i64::MAX),
            original_tokens: i64::try_from(input.original_tokens).unwrap_or(i64::MAX),
            compacted_tokens: i64::try_from(input.compacted_tokens).unwrap_or(i64::MAX),
        })
    }

    fn ensure_matches(&self, row: &ProviderContextReduction) -> Result<()> {
        let matches = row.reduction_key == self.reduction_key
            && row.node_did == self.node_did
            && row.requester_did == self.requester_did
            && row.session_id == self.session_id
            && row.request_id == self.request_id
            && row.request_doc_id == self.request_doc_id
            && row.request_commit_cid == self.request_commit_cid
            && row.reduction_index == self.reduction_index
            && row.turn_index == self.turn_index
            && row.parent_reduction_key == self.parent_reduction_key
            && row.producer_call_id == self.producer_call_id
            && row.producer_call_seq == self.producer_call_seq
            && row.source_boundary_json == self.source_boundary_json
            && row.compacted_prefix_json == self.compacted_prefix_json
            && row.retained_suffix_json == self.retained_suffix_json
            && row.pair_closed
            && row.checkpoint_messages()?
                == decode_checkpoint(
                    &self.checkpoint_messages_json,
                    &serde_json::from_str::<Vec<Message>>(&self.retained_suffix_json)?,
                    &self.summary,
                    row.replay_associations()?.kept_rows.len(),
                )?
            && row.replay_associations_json == self.replay_associations_json
            && row.summary == self.summary
            && row.messages_compacted == self.messages_compacted
            && row.original_tokens == self.original_tokens
            && row.compacted_tokens == self.compacted_tokens;
        if !matches {
            anyhow::bail!(
                "provider-context reduction key {} is already bound to conflicting immutable facts",
                self.reduction_key
            );
        }
        Ok(())
    }
}

fn validate_chain(rows: &[ProviderContextReduction]) -> Result<()> {
    for (index, row) in rows.iter().enumerate() {
        let expected_index = i64::try_from(index + 1).unwrap_or(i64::MAX);
        if row.reduction_index != expected_index {
            anyhow::bail!(
                "ProviderContextReduction {} has index {}, expected {}",
                row.reduction_key,
                row.reduction_index,
                expected_index
            );
        }
        let expected_parent = index
            .checked_sub(1)
            .map(|parent| rows[parent].reduction_key.as_str());
        if row.parent_reduction_key.as_deref() != expected_parent {
            anyhow::bail!(
                "ProviderContextReduction {} has parent {:?}, expected {:?}",
                row.reduction_key,
                row.parent_reduction_key,
                expected_parent
            );
        }
    }
    Ok(())
}

fn validate_recoverable_rows(rows: &[ProviderContextReduction]) -> Result<()> {
    let Some(first) = rows.first() else {
        return Ok(());
    };
    for row in rows {
        if row.node_did != first.node_did
            || row.requester_did != first.requester_did
            || row.session_id != first.session_id
            || row.request_id != first.request_id
            || row.request_doc_id != first.request_doc_id
        {
            anyhow::bail!(
                "ProviderContextReduction {} rebinds its request-local chain",
                row.reduction_key
            );
        }
        let reduction_index = usize::try_from(row.reduction_index)
            .context("ProviderContextReduction has a negative reduction index")?;
        let turn_index = usize::try_from(row.turn_index)
            .context("ProviderContextReduction has a negative turn index")?;
        let expected_key = reduction_key(
            &row.node_did,
            &row.session_id,
            &row.request_doc_id,
            turn_index,
            reduction_index,
        )?;
        if row.reduction_key != expected_key {
            anyhow::bail!(
                "ProviderContextReduction {} does not match its immutable identity tuple",
                row.reduction_key
            );
        }
        if !row.pair_closed {
            anyhow::bail!(
                "ProviderContextReduction {} has an open tool-call/result split",
                row.reduction_key
            );
        }
        if row.producer_call_id.is_some() != row.producer_call_seq.is_some() {
            anyhow::bail!(
                "ProviderContextReduction {} has incomplete producer-call provenance",
                row.reduction_key
            );
        }
        let boundary = row.source_boundary()?;
        validate_source_boundary(&boundary, &row.request_doc_id, &row.request_commit_cid)?;
        let prefix: Vec<Message> = serde_json::from_str(&row.compacted_prefix_json)
            .context("decoding ProviderContextReduction compacted_prefix_json")?;
        let suffix: Vec<Message> = serde_json::from_str(&row.retained_suffix_json)
            .context("decoding ProviderContextReduction retained_suffix_json")?;
        let split = prefix.len();
        let source = [prefix.as_slice(), suffix.as_slice()].concat();
        if gents_inference::compaction::pair_safe_boundary(&source, split) != split {
            anyhow::bail!(
                "ProviderContextReduction {} stored a split through a tool-call/result pair",
                row.reduction_key
            );
        }
        if row.messages_compacted != i64::try_from(split).unwrap_or(i64::MAX) {
            anyhow::bail!(
                "ProviderContextReduction {} messages_compacted disagrees with its exact prefix",
                row.reduction_key
            );
        }
        if row.original_tokens < 0 || row.compacted_tokens < 0 {
            anyhow::bail!(
                "ProviderContextReduction {} has a negative token estimate",
                row.reduction_key
            );
        }
        let associations = row.replay_associations()?;
        let kept_len = associations.kept_rows.len();
        let checkpoint = decode_checkpoint(
            &row.checkpoint_messages_json,
            &suffix,
            &row.summary,
            kept_len,
        )
        .with_context(|| format!("validating ProviderContextReduction {}", row.reduction_key))?;
        validate_replay_associations(
            &associations,
            &prefix,
            checkpoint_kept(&checkpoint, &row.summary, kept_len),
            &suffix,
            &row.request_doc_id,
        )?;
    }
    Ok(())
}

pub fn validate_replay_associations(
    associations: &ReplayAssociations,
    prefix: &[Message],
    kept: &[Message],
    suffix: &[Message],
    request_doc_id: &str,
) -> Result<()> {
    anyhow::ensure!(
        associations.prefix_rows.len() == prefix.len()
            && associations.kept_rows.len() == kept.len()
            && associations.retained_rows.len() == suffix.len(),
        "ProviderContextReduction replay association lengths disagree with the exact native split"
    );
    anyhow::ensure!(
        kept.iter()
            .all(|message| matches!(message, Message::User { .. })),
        "ProviderContextReduction keeps a row that is not a user message"
    );
    anyhow::ensure!(
        associations
            .kept_rows
            .iter()
            .all(|row| row.user_request_doc_id.is_some()),
        "ProviderContextReduction keeps a row without its user request"
    );
    let mut kept_request_doc_ids = Vec::new();
    for row in &associations.kept_rows {
        if let Some(request_doc_id) = &row.user_request_doc_id {
            anyhow::ensure!(
                !kept_request_doc_ids.contains(request_doc_id),
                "ProviderContextReduction associates a user request twice"
            );
            kept_request_doc_ids.push(request_doc_id);
        }
    }
    anyhow::ensure!(
        associations
            .retained_rows
            .iter()
            .all(|row| match &row.user_request_doc_id {
                Some(request_doc_id) => !kept_request_doc_ids.contains(request_doc_id),
                None => true,
            }),
        "ProviderContextReduction keeps and retains the same user request"
    );
    anyhow::ensure!(
        associations
            .required
            .iter()
            .all(|tag| tag.request_doc_id == request_doc_id),
        "ProviderContextReduction replay association crosses its physical request"
    );
    let mut assistant_rows = Vec::new();
    let mut assistant_split = 0;
    for (messages, sources, in_prefix) in [
        (prefix, associations.prefix_rows.as_slice(), true),
        (suffix, associations.retained_rows.as_slice(), false),
    ] {
        for (message, association) in messages.iter().zip(sources) {
            match message {
                Message::Assistant { id, content, .. } => {
                    assistant_rows.push(TaggedAssistantRow {
                        source: association.source.clone(),
                        physical_header: association.physical_header.clone(),
                        block_indices: association.block_indices.clone(),
                        id: id.clone(),
                        content: content.clone(),
                    });
                    if in_prefix {
                        assistant_split += 1;
                    }
                }
                _ => anyhow::ensure!(
                    association.source.is_none(),
                    "ProviderContextReduction associates a non-assistant native row"
                ),
            }
        }
    }
    prepare_replay_checkpoint(
        associations.required.clone(),
        assistant_rows,
        assistant_split,
    )
    .context("validating ProviderContextReduction canonical replay associations")?;
    Ok(())
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckpointPrefix {
    version: u32,
    prefix: Vec<Message>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum StoredCheckpoint {
    Prefix(CheckpointPrefix),
    Full(Vec<Message>),
}

fn encode_checkpoint(checkpoint: &[Message], summary: &str, kept: usize) -> Result<String> {
    let prefix_len = usize::from(!summary.trim().is_empty()) + kept;
    Ok(gents_inference::rendered_request::canonical_json_string(
        &serde_json::to_value(CheckpointPrefix {
            version: 1,
            prefix: checkpoint
                .get(..prefix_len)
                .context("checkpoint is missing its rendered summary or kept messages")?
                .to_vec(),
        })?,
    )?)
}

fn decode_checkpoint(
    encoded: &str,
    suffix: &[Message],
    summary: &str,
    kept: usize,
) -> Result<Vec<Message>> {
    anyhow::ensure!(
        kept == 0 || !summary.trim().is_empty(),
        "checkpoint keeps messages without a summary"
    );
    let stored: StoredCheckpoint = serde_json::from_str(encoded)
        .context("decoding ProviderContextReduction checkpoint_messages_json")?;
    let checkpoint = match stored {
        StoredCheckpoint::Full(messages) => messages,
        StoredCheckpoint::Prefix(mut stored) => {
            anyhow::ensure!(stored.version == 1, "unsupported checkpoint prefix version");
            anyhow::ensure!(
                stored.prefix.len() == usize::from(!summary.trim().is_empty()) + kept,
                "checkpoint prefix disagrees with its summary and kept messages"
            );
            stored.prefix.extend_from_slice(suffix);
            stored.prefix
        }
    };
    anyhow::ensure!(
        checkpoint_matches_stored_projection(&checkpoint, suffix, summary, kept),
        "ProviderContextReduction checkpoint has invalid stored projection structure"
    );
    Ok(checkpoint)
}

fn checkpoint_kept(checkpoint: &[Message], summary: &str, kept: usize) -> &[Message] {
    let start = usize::from(!summary.trim().is_empty());
    checkpoint.get(start..start + kept).unwrap_or(&[])
}

fn checkpoint_from_suffix(kept: &[Message], suffix: &[Message], summary: &str) -> Vec<Message> {
    let mut checkpoint = Vec::with_capacity(kept.len() + suffix.len() + 1);
    let summary = summary.trim();
    if !summary.is_empty() {
        checkpoint.push(gents_loop::prompt::system_reminder(
            &gents_loop::prompt::continuation_checkpoint_reminder(summary),
        ));
    }
    checkpoint.extend_from_slice(kept);
    checkpoint.extend_from_slice(suffix);
    checkpoint
}

fn checkpoint_matches_stored_projection(
    checkpoint: &[Message],
    suffix: &[Message],
    summary: &str,
    kept: usize,
) -> bool {
    if checkpoint.is_empty() {
        return false;
    }
    let summary_len = usize::from(!summary.trim().is_empty());
    checkpoint.len() == summary_len + kept + suffix.len()
        && checkpoint.get(summary_len + kept..) == Some(suffix)
}

pub(crate) fn validate_source_boundary(
    boundary: &SourceBoundary,
    request_doc_id: &str,
    request_commit_cid: &str,
) -> Result<()> {
    if boundary.boundary_version != SOURCE_BOUNDARY_VERSION
        || boundary.request_doc_id != request_doc_id
        || boundary.request_commit_cid != request_commit_cid
    {
        anyhow::bail!(
            "provider-context reduction source boundary is bound to another request version"
        );
    }
    if let Some(row) = &boundary.canonical_through {
        if row.doc_id.is_empty() || row.commit_cid.is_empty() {
            anyhow::bail!("provider-context reduction source boundary has an empty fact identity");
        }
    }
    Ok(())
}

fn required_str<'a>(row: &'a Value, field: &str) -> Result<&'a str> {
    row.get(field)
        .and_then(Value::as_str)
        .with_context(|| format!("row has no string {field}"))
}

#[cfg(test)]
fn request_scope<'a>(
    node_did: &'a str,
    session_id: &'a str,
    request_doc_id: &'a str,
) -> RequestOutputScope<'a> {
    RequestOutputScope {
        node_did,
        session_id,
        request_doc_id,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use gents_protocol::message::{Text, ToolResult, ToolResultContent, UserContent};

    #[test]
    fn reduction_key_is_componentwise_and_delimiter_safe() {
        let base = reduction_key("did:a", "s:x", "doc:y", 1, 2).unwrap();
        assert_ne!(base, reduction_key("did:a", "s", "x:doc:y", 1, 2).unwrap());
        assert_ne!(base, reduction_key("did:a", "s:x", "doc:y", 2, 2).unwrap());
        assert_ne!(base, reduction_key("did:a", "s:x", "doc:y", 1, 3).unwrap());
    }

    #[test]
    fn exact_chain_rejects_gaps_and_parent_rebinding() {
        let mut rows = Vec::new();
        let row = |index: i64, key: &str, parent: Option<&str>| ProviderContextReduction {
            doc_id: format!("doc-{index}"),
            reduction_key: key.to_string(),
            node_did: "did:a".to_string(),
            requester_did: None,
            session_id: "s".to_string(),
            request_id: "r".to_string(),
            request_doc_id: "rd".to_string(),
            request_commit_cid: "cid".to_string(),
            reduction_index: index,
            turn_index: index,
            parent_reduction_key: parent.map(ToOwned::to_owned),
            producer_call_id: None,
            producer_call_seq: None,
            source_boundary_json: "{}".to_string(),
            compacted_prefix_json: "[]".to_string(),
            retained_suffix_json: "[]".to_string(),
            pair_closed: true,
            checkpoint_messages_json: "[]".to_string(),
            replay_associations_json: serde_json::to_string(&ReplayAssociations {
                required: Vec::new(),
                prefix_rows: Vec::new(),
                kept_rows: Vec::new(),
                retained_rows: Vec::new(),
            })
            .unwrap(),
            summary: String::new(),
            messages_compacted: 0,
            original_tokens: 0,
            compacted_tokens: 0,
            created_at: String::new(),
        };
        rows.push(row(1, "k1", None));
        rows.push(row(2, "k2", Some("k1")));
        assert!(validate_chain(&rows).is_ok());
        rows[1].parent_reduction_key = Some("other".to_string());
        assert!(validate_chain(&rows).is_err());
    }

    fn boundary(request_doc_id: &str) -> SourceBoundary {
        SourceBoundary {
            boundary_version: SOURCE_BOUNDARY_VERSION,
            request_doc_id: request_doc_id.to_string(),
            request_commit_cid: "request-cid".to_string(),
            canonical_through: Some(TranscriptFactRef {
                doc_id: "message-doc".to_string(),
                sequence: 1,
                commit_cid: "message-cid".to_string(),
            }),
        }
    }

    fn unassociated_row() -> ReplayRowAssociation {
        ReplayRowAssociation {
            message_time: None,
            source: None,
            physical_header: None,
            block_indices: Vec::new(),
            stub_receipts: Vec::new(),
            current_request_context: false,
            is_runtime_context: false,
            covered_by_prune_cursor: false,
            user_request_doc_id: None,
        }
    }

    fn one_block_row(source: ReplayTag) -> ReplayRowAssociation {
        ReplayRowAssociation {
            message_time: None,
            source: Some(source),
            physical_header: Some("fixture-header".into()),
            block_indices: vec![0],
            stub_receipts: Vec::new(),
            current_request_context: false,
            is_runtime_context: false,
            covered_by_prune_cursor: false,
            user_request_doc_id: None,
        }
    }

    /// Receipts ride with a staged reduction's retained rows into the
    /// dispatch it rebuilds, and are never stored with the row.
    #[test]
    fn a_staged_checkpoint_keeps_its_stub_receipts_and_its_stored_row_drops_them() {
        let (retained, _, receipts) =
            gents_loop::compaction::history::strip_tool_results(vec![Message::User {
                content: vec![UserContent::ToolResult(ToolResult {
                    id: "call".into(),
                    call_id: Some("call".into()),
                    content: vec![ToolResultContent::Text(Text {
                        text: "x".repeat(4_000),
                    })],
                })],
            }]);
        assert_eq!(receipts.len(), 1);
        let prefix = vec![Message::user("old")];
        let checkpoint = checkpoint_from_suffix(&[], &retained, "summary");
        let mut retained_row = unassociated_row();
        retained_row.stub_receipts = receipts.clone();
        let associations = ReplayAssociations {
            required: Vec::new(),
            prefix_rows: vec![unassociated_row()],
            kept_rows: Vec::new(),
            retained_rows: vec![retained_row],
        };
        let staged = stage(NewProviderContextReduction {
            agent_did: "did:key:agent",
            node_did: "did:key:node",
            requester_did: None,
            session_id: "session",
            request_id: "request",
            request_doc_id: "request-doc",
            request_commit_cid: "request-cid",
            reduction_index: 1,
            turn_index: 1,
            parent_reduction_key: None,
            producer_call: None,
            source_boundary: &boundary("request-doc"),
            compacted_prefix: &prefix,
            retained_suffix: &retained,
            kept_messages: &[],
            checkpoint_messages: &checkpoint,
            replay_associations: &associations,
            summary: "summary",
            original_tokens: 100,
            compacted_tokens: 20,
        })
        .unwrap();
        let dispatched = staged.checkpoint_tagged_messages().unwrap();
        assert_eq!(dispatched.last().unwrap().stub_receipts, receipts);

        let intended = &staged.intended;
        let replayed = tagged_checkpoint(
            &intended.compacted_prefix_json,
            &intended.retained_suffix_json,
            &intended.replay_associations_json,
            &intended.checkpoint_messages_json,
            &intended.summary,
            &intended.request_doc_id,
        )
        .unwrap();
        assert_eq!(replayed.len(), dispatched.len());
        assert!(replayed.iter().all(|row| row.stub_receipts.is_empty()));
    }

    #[test]
    fn replay_associations_bind_exact_native_split_and_assistant_rows() {
        let tag = ReplayTag {
            request_doc_id: "request-doc".into(),
            source: gents_protocol::output::OutputSource::ProviderTurn {
                scope: "inference.1".parse().unwrap(),
                turn_index: 0,
                attempt: 0,
            },
        };
        let prefix = vec![Message::user("prior")];
        let suffix = vec![Message::assistant("current")];
        let associations = ReplayAssociations {
            required: vec![tag.clone()],
            prefix_rows: vec![unassociated_row()],
            kept_rows: Vec::new(),
            retained_rows: vec![one_block_row(tag.clone())],
        };
        assert!(
            validate_replay_associations(&associations, &prefix, &[], &suffix, "request-doc")
                .is_ok()
        );

        let mut changed = associations.clone();
        changed.retained_rows.clear();
        assert!(
            validate_replay_associations(&changed, &prefix, &[], &suffix, "request-doc").is_err()
        );
        changed = associations.clone();
        changed.prefix_rows[0].source = Some(tag.clone());
        assert!(
            validate_replay_associations(&changed, &prefix, &[], &suffix, "request-doc").is_err()
        );
        changed = associations.clone();
        changed.retained_rows[0].source = None;
        assert!(
            validate_replay_associations(&changed, &prefix, &[], &suffix, "request-doc").is_err()
        );
        changed = associations;
        changed.retained_rows[0]
            .source
            .as_mut()
            .unwrap()
            .request_doc_id = "foreign-doc".into();
        assert!(
            validate_replay_associations(&changed, &prefix, &[], &suffix, "request-doc").is_err()
        );
    }

    #[test]
    fn replay_associations_require_kept_user_rows_to_carry_their_request() {
        let kept = vec![Message::user("kept")];
        let suffix = vec![Message::user("suffix")];
        let mut kept_row = unassociated_row();
        kept_row.user_request_doc_id = Some("user-request".into());
        let associations = ReplayAssociations {
            required: Vec::new(),
            prefix_rows: Vec::new(),
            kept_rows: vec![kept_row.clone()],
            retained_rows: vec![unassociated_row()],
        };
        assert!(
            validate_replay_associations(&associations, &[], &kept, &suffix, "request-doc").is_ok()
        );
        let mut unattributed = associations.clone();
        unattributed.kept_rows[0].user_request_doc_id = None;
        assert!(
            validate_replay_associations(&unattributed, &[], &kept, &suffix, "request-doc")
                .is_err()
        );
        let mut duplicated = associations;
        duplicated.retained_rows[0].user_request_doc_id = Some("user-request".into());
        assert!(
            validate_replay_associations(&duplicated, &[], &kept, &suffix, "request-doc").is_err()
        );
        let mut repeated_retained = unassociated_row();
        repeated_retained.user_request_doc_id = Some("retained-request".into());
        let repeated_retained_twice = ReplayAssociations {
            required: Vec::new(),
            prefix_rows: Vec::new(),
            kept_rows: Vec::new(),
            retained_rows: vec![repeated_retained.clone(), repeated_retained],
        };
        let two_row_suffix = vec![Message::user("suffix-a"), Message::user("suffix-b")];
        assert!(validate_replay_associations(
            &repeated_retained_twice,
            &[],
            &[],
            &two_row_suffix,
            "request-doc"
        )
        .is_ok());
    }

    async fn reduction_fixture(
        requester: Option<&str>,
    ) -> (
        gents_store::test_support::TestStore,
        String,
        gents_store::identity::ManagedAgentSigner,
    ) {
        use gents_store::identity::NodeIdentity;
        let signed_home = gents_documents::test_support::SignedHome::start(
            "provider-context-reduction",
            crate::test_support::no_lifecycle_plugins(),
        )
        .await;
        let binding = gents_inference::test_support::default_agent(&signed_home).await;
        let (db, _user, _access) = signed_home.into_parts();
        let node = db.node.clone();
        let root = gents_store::test_support::held_runtime_identity(db.node_identity.did());
        let agent = gents_store::identity::resolve_agent_identity(&root, &binding).unwrap();
        let signer = agent.managed_agent_signer().unwrap();
        let node_did = root.did().to_owned();
        let access = gents_store::config_client::ConfigAccess::local_with_agent_signer(
            node.clone(),
            identity::Did::new(agent.did()).unwrap(),
            signer.clone(),
        )
        .unwrap();
        access
            .transact_write("test.reduction_session", |txn| {
                let node_did = &node_did;
                let agent = &agent;
                Box::pin(async move {
                    crate::session::ensure_session_in_txn(
                        txn,
                        crate::session::NewAgentSession {
                            session_id: "session",
                            node_did,
                            agent_did: agent.did(),
                            requester_did: requester,
                            title: None,
                            provenance: None,
                            created_at: "2026-01-01T00:00:00Z",
                        },
                    )
                    .await
                    .map(|_| ())
                })
            })
            .await
            .unwrap();
        (db, node_did, signer)
    }

    /// Reads of Agent-owned reduction rows must be bound to the owning Agent:
    /// native ACP denies an unauthenticated node read of these documents.
    fn agent_access(
        node: &Arc<EmbeddedNode>,
        signer: &gents_store::identity::ManagedAgentSigner,
    ) -> gents_store::config_client::ConfigAccess {
        gents_store::config_client::ConfigAccess::local_with_agent_signer(
            node.clone(),
            identity::Did::new(signer.did()).unwrap(),
            signer.clone(),
        )
        .unwrap()
    }

    #[nuclei::test]
    async fn durable_chain_is_idempotent_conflict_visible_and_restartable() {
        let (db, node_did, signer) = reduction_fixture(Some("did:key:user")).await;
        let node = db.node.clone();
        let reader = agent_access(&node, &signer);
        let agent_did = signer.did().to_owned();
        let escaped_node_did = escape_graphql_string(&node_did);
        let prefix = vec![Message::user("old")];
        let suffix = vec![Message::assistant("current")];
        let checkpoint = checkpoint_from_suffix(&[], &suffix, "summary");
        let source_tag = ReplayTag {
            request_doc_id: "request-doc".into(),
            source: gents_protocol::output::OutputSource::ProviderTurn {
                scope: "inference.1".parse().unwrap(),
                turn_index: 0,
                attempt: 0,
            },
        };
        let associations = ReplayAssociations {
            required: vec![source_tag.clone()],
            prefix_rows: vec![unassociated_row(); prefix.len()],
            kept_rows: Vec::new(),
            retained_rows: vec![one_block_row(source_tag.clone())],
        };
        let source = boundary("request-doc");
        reader
            .write(
                "test.boundary_compaction",
                &gents_store::test_support::filed_rows_as(
                    &reader,
                    &format!(
                        r#"mutation {{ create_CompactionEntry(input: {{
                    compaction_key: "session:1"
                    node_did: "{}"
                    session_id: "session"
                    request_id: "earlier-request"
                    sequence: 1
                    summary: "session prefix"
                    messages_compacted: 1
                    original_tokens: 200
                    compacted_tokens: 50
                    created_at: "2026-08-13T00:00:00Z"
                }}) {{ _docID }} }}"#,
                        gents_store::graphql::escape_graphql_string(&node_did)
                    ),
                )
                .await,
            )
            .await
            .expect("request-boundary compaction seed failed");

        let first = persist(
            &node,
            &signer,
            NewProviderContextReduction {
                agent_did: &agent_did,
                node_did: &node_did,
                requester_did: Some("did:key:user"),
                session_id: "session",
                request_id: "request",
                request_doc_id: "request-doc",
                request_commit_cid: "request-cid",
                reduction_index: 1,
                turn_index: 3,
                parent_reduction_key: None,
                producer_call: None,
                source_boundary: &source,
                compacted_prefix: &prefix,
                retained_suffix: &suffix,
                kept_messages: &[],
                checkpoint_messages: &checkpoint,
                replay_associations: &associations,
                summary: "summary",
                original_tokens: 100,
                compacted_tokens: 20,
            },
        )
        .await
        .unwrap();
        let redelivery = persist(
            &node,
            &signer,
            NewProviderContextReduction {
                agent_did: &agent_did,
                node_did: &node_did,
                requester_did: Some("did:key:user"),
                session_id: "session",
                request_id: "request",
                request_doc_id: "request-doc",
                request_commit_cid: "request-cid",
                reduction_index: 1,
                turn_index: 3,
                parent_reduction_key: None,
                producer_call: None,
                source_boundary: &source,
                compacted_prefix: &prefix,
                retained_suffix: &suffix,
                kept_messages: &[],
                checkpoint_messages: &checkpoint,
                replay_associations: &associations,
                summary: "summary",
                original_tokens: 100,
                compacted_tokens: 20,
            },
        )
        .await
        .unwrap();
        assert_eq!(first.doc_id, redelivery.doc_id);

        let conflicting_checkpoint = checkpoint_from_suffix(&[], &suffix, "different");
        let conflict = persist(
            &node,
            &signer,
            NewProviderContextReduction {
                agent_did: &agent_did,
                node_did: &node_did,
                requester_did: Some("did:key:user"),
                session_id: "session",
                request_id: "request",
                request_doc_id: "request-doc",
                request_commit_cid: "request-cid",
                reduction_index: 1,
                turn_index: 3,
                parent_reduction_key: None,
                producer_call: None,
                source_boundary: &source,
                compacted_prefix: &prefix,
                retained_suffix: &suffix,
                kept_messages: &[],
                checkpoint_messages: &conflicting_checkpoint,
                replay_associations: &associations,
                summary: "different",
                original_tokens: 100,
                compacted_tokens: 20,
            },
        )
        .await
        .unwrap_err();
        assert!(conflict.to_string().contains("conflicting immutable facts"));

        let restored = load_unconsumed_for_request(
            &reader,
            request_scope(&node_did, "session", "request-doc"),
        )
        .await
        .unwrap()
        .expect("persisted checkpoint is unconsumed");
        assert_eq!(restored.0.checkpoint_messages().unwrap(), checkpoint);
        let tagged = restored.0.checkpoint_tagged_messages().unwrap();
        assert_eq!(tagged.len(), checkpoint.len());
        assert_eq!(tagged[0].source, None);
        assert_eq!(tagged[1].source, Some(source_tag.clone()));
        assert_eq!(
            tagged
                .into_iter()
                .map(|row| row.message)
                .collect::<Vec<_>>(),
            checkpoint
        );
        assert_eq!(restored.1, vec![first.reduction_key.clone()]);

        let second_checkpoint = checkpoint_from_suffix(&[], &suffix, "summary 2");
        let mut second_source = source.clone();
        second_source.request_commit_cid = "request-cid-after-reclaim".to_string();
        let second = persist(
            &node,
            &signer,
            NewProviderContextReduction {
                agent_did: &agent_did,
                node_did: &node_did,
                requester_did: Some("did:key:user"),
                session_id: "session",
                request_id: "request",
                request_doc_id: "request-doc",
                request_commit_cid: "request-cid-after-reclaim",
                reduction_index: 2,
                turn_index: 4,
                parent_reduction_key: Some(&first.reduction_key),
                producer_call: None,
                source_boundary: &second_source,
                compacted_prefix: &prefix,
                retained_suffix: &suffix,
                kept_messages: &[],
                checkpoint_messages: &second_checkpoint,
                replay_associations: &associations,
                summary: "summary 2",
                original_tokens: 110,
                compacted_tokens: 18,
            },
        )
        .await
        .unwrap();
        let chain = load_for_request(&reader, request_scope(&node_did, "session", "request-doc"))
            .await
            .unwrap();
        assert_eq!(chain.len(), 2);
        assert_eq!(
            chain[1].parent_reduction_key.as_deref(),
            Some(first.reduction_key.as_str())
        );
        let restored = load_unconsumed_for_request(
            &reader,
            request_scope(&node_did, "session", "request-doc"),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(restored.0.reduction_key, second.reduction_key);
        assert_eq!(
            restored.0.active_reduction_keys(),
            vec![second.reduction_key.clone()]
        );
        assert_eq!(
            restored.1,
            vec![first.reduction_key.clone(), second.reduction_key]
        );

        let title_manifest = gents_protocol::rendered_request::ProvenanceManifest::captured_only(
            "title.1".to_string(),
            None,
            None,
            gents_protocol::rendered_request::AssemblyTrace::from_effective_messages(
                gents_protocol::rendered_request::AssemblyBuildPath::Budgeted,
                vec![Message::user("title")],
            ),
        );
        let title_provenance =
            escape_graphql_string(&serde_json::to_string(&title_manifest).unwrap());
        let title_capture = format!(
            r#"mutation {{ create_RenderedRequest(input: {{
                capture_key: "title-after-reduction"
                request_doc_id: "request-doc"
                request_commit_cid: "request-cid-after-reclaim"
                request_id: "request"
                session_id: "session"
                node_did: "{escaped_node_did}"
                requester_did: "did:key:user"
                agent_did: "behavior"
                capture_scope: "title.1"
                turn_index: 99
                attempt: 0
                capture_version: 1
                model_name: "model"
                source: "openai_responses"
                request_json: "{{}}"
                provenance_json: "{title_provenance}"
                created_at: "2200-08-14T00:00:00Z"
            }}) {{ _docID }} }}"#
        );
        reader
            .write(
                "test.title_capture",
                &gents_store::test_support::filed_rows_as(&reader, &title_capture).await,
            )
            .await
            .expect("title seed failed");
        assert!(load_unconsumed_for_request(
            &reader,
            request_scope(&node_did, "session", "request-doc")
        )
        .await
        .unwrap()
        .is_some());

        let unsupported_provenance = escape_graphql_string(
            &json!({
                "manifest_version": 999,
                "reduction_key": restored.0.reduction_key,
            })
            .to_string(),
        );
        let unsupported_capture = format!(
            r#"mutation {{ create_RenderedRequest(input: {{
                capture_key: "unsupported-inference-after-reduction"
                request_doc_id: "request-doc"
                request_commit_cid: "request-cid-after-reclaim"
                request_id: "request"
                session_id: "session"
                node_did: "{escaped_node_did}"
                requester_did: "did:key:user"
                agent_did: "behavior"
                capture_scope: "inference.1"
                turn_index: 4
                attempt: 0
                capture_version: 1
                model_name: "model"
                source: "openai_responses"
                request_json: "{{}}"
                provenance_json: "{unsupported_provenance}"
                created_at: "2026-08-14T00:00:00Z"
            }}) {{ _docID }} }}"#
        );
        reader
            .write(
                "test.unsupported_capture",
                &gents_store::test_support::filed_rows_as(&reader, &unsupported_capture).await,
            )
            .await
            .expect("unsupported inference seed failed");
        let missing_provenance_capture = r#"mutation { create_RenderedRequest(input: {
            capture_key: "missing-provenance-after-reduction"
            request_doc_id: "request-doc"
            request_commit_cid: "request-cid-after-reclaim"
            request_id: "request"
            session_id: "session"
            node_did: "NODE_DID_PLACEHOLDER"
            requester_did: "did:key:user"
            agent_did: "behavior"
            capture_scope: "inference.1"
            turn_index: 4
            attempt: 1
            capture_version: 1
            model_name: "model"
            source: "openai_responses"
            request_json: "{}"
            created_at: "2026-08-14T00:00:01Z"
        }) { _docID } }"#
            .replace("NODE_DID_PLACEHOLDER", &escaped_node_did);
        reader
            .write(
                "test.missing_provenance_capture",
                &gents_store::test_support::filed_rows_as(&reader, &missing_provenance_capture)
                    .await,
            )
            .await
            .expect("missing-provenance inference seed failed");
        assert!(
            load_unconsumed_for_request(
                &reader,
                request_scope(&node_did, "session", "request-doc")
            )
            .await
            .unwrap()
            .is_some(),
            "unsupported and incomplete captures are not consumption evidence"
        );

        let compactions = reader
            .execute(
                r#"{ CompactionEntry(filter: { session_id: { _eq: "session" } }) { compaction_key } }"#,
            )
            .await
            .unwrap();
        assert_eq!(
            compactions["data"]["CompactionEntry"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        let reductions = reader
            .execute(
                r#"{ ProviderContextReduction(filter: { session_id: { _eq: "session" } }) { reduction_key } }"#,
            )
            .await
            .unwrap();
        assert_eq!(
            reductions["data"]["ProviderContextReduction"]
                .as_array()
                .unwrap()
                .len(),
            2
        );

        let manifest = gents_protocol::rendered_request::ProvenanceManifest::captured_only(
            "inference.1".to_string(),
            None,
            None,
            gents_protocol::rendered_request::AssemblyTrace::from_effective_messages(
                gents_protocol::rendered_request::AssemblyBuildPath::Budgeted,
                second_checkpoint,
            )
            .with_reduction_keys(vec![restored.0.reduction_key.clone()]),
        );
        let provenance = escape_graphql_string(&serde_json::to_string(&manifest).unwrap());
        let rendered = format!(
            r#"mutation {{ create_RenderedRequest(input: {{
                capture_key: "capture-after-reduction"
                request_doc_id: "request-doc"
                request_commit_cid: "request-cid"
                request_id: "request"
                session_id: "session"
                node_did: "{escaped_node_did}"
                requester_did: "did:key:user"
                agent_did: "behavior"
                capture_scope: "inference.1"
                turn_index: 4
                attempt: 2
                capture_version: 1
                model_name: "model"
                source: "openai_responses"
                request_json: "{{}}"
                provenance_json: "{provenance}"
                created_at: "1900-08-14T00:00:00Z"
            }}) {{ _docID }} }}"#
        );
        reader
            .write(
                "test.rendered_capture",
                &gents_store::test_support::filed_rows_as(&reader, &rendered).await,
            )
            .await
            .expect("rendered seed failed");
        assert!(load_unconsumed_for_request(
            &reader,
            request_scope(&node_did, "session", "request-doc")
        )
        .await
        .unwrap()
        .is_none());
        let durable_lineage =
            load_for_request(&reader, request_scope(&node_did, "session", "request-doc"))
                .await
                .unwrap();
        assert_eq!(durable_lineage.len(), 2);

        assert!(load_for_request(
            &reader,
            request_scope(&node_did, "session", "fork-request-doc")
        )
        .await
        .unwrap()
        .is_empty());
        assert_ne!(
            reduction_key(&node_did, "session", "request-doc", 3, 1).unwrap(),
            reduction_key(&node_did, "session", "concurrent-request-doc", 3, 1).unwrap()
        );
        assert_ne!(
            reduction_key(&node_did, "session", "request-doc", 3, 1).unwrap(),
            reduction_key(&node_did, "fork-session", "fork-request-doc", 3, 1).unwrap()
        );
    }

    #[test]
    fn recovery_treats_the_stored_checkpoint_text_as_authoritative() {
        let suffix = vec![Message::user("current")];
        let checkpoint = [
            vec![gents_loop::prompt::system_reminder(
                "wording from an older runtime",
            )],
            suffix.clone(),
        ]
        .concat();
        assert!(checkpoint_matches_stored_projection(
            &checkpoint,
            &suffix,
            "durable summary",
            0
        ));
        let encoded = encode_checkpoint(&checkpoint, "durable summary", 0).unwrap();
        assert_eq!(
            decode_checkpoint(&encoded, &suffix, "durable summary", 0).unwrap(),
            checkpoint
        );
        let full = serde_json::to_string(&checkpoint).unwrap();
        assert_eq!(
            decode_checkpoint(&full, &suffix, "durable summary", 0).unwrap(),
            checkpoint
        );
    }

    #[test]
    fn checkpoint_storage_omits_the_retained_tool_payload() {
        let suffix = vec![Message::User {
            content: vec![UserContent::ToolResult(ToolResult {
                id: "tool-call".into(),
                call_id: Some("provider-call".into()),
                content: vec![ToolResultContent::Text(Text {
                    text: "large-tool-result".repeat(50_000),
                })],
            })],
        }];
        for summary in ["", "durable summary"] {
            let checkpoint = checkpoint_from_suffix(&[], &suffix, summary);
            let encoded = encode_checkpoint(&checkpoint, summary, 0).unwrap();
            assert!(!encoded.contains("large-tool-result"));
            assert!(encoded.len() < 1_000);
            assert_eq!(
                decode_checkpoint(&encoded, &suffix, summary, 0).unwrap(),
                checkpoint
            );
        }
    }

    #[test]
    fn checkpoint_storage_rejects_unknown_versions_and_invalid_splits() {
        let suffix = vec![Message::user("retained")];
        for encoded in [
            r#"{"version":2,"prefix":[]}"#,
            r#"{"version":1,"prefix":[],"extra":true}"#,
            r#"{"version":1,"prefix":[]}"#,
        ] {
            assert!(decode_checkpoint(encoded, &suffix, "summary", 0).is_err());
        }
        assert!(decode_checkpoint(r#"{"version":1,"prefix":[]}"#, &[], "", 0).is_err());
        let mismatched = serde_json::to_string(&vec![Message::user("different")]).unwrap();
        assert!(decode_checkpoint(&mismatched, &suffix, "", 0).is_err());
    }

    #[test]
    fn checkpoint_storage_keeps_user_messages_between_the_summary_and_the_suffix() {
        let kept = vec![Message::user("kept one"), Message::user("kept two")];
        let suffix = vec![Message::user("suffix")];
        let checkpoint = checkpoint_from_suffix(&kept, &suffix, "summary");
        assert_eq!(checkpoint.len(), 4);
        assert_eq!(
            checkpoint_kept(&checkpoint, "summary", kept.len()),
            kept.as_slice()
        );
        let encoded = encode_checkpoint(&checkpoint, "summary", kept.len()).unwrap();
        assert_eq!(
            decode_checkpoint(&encoded, &suffix, "summary", kept.len()).unwrap(),
            checkpoint
        );
        assert!(decode_checkpoint(&encoded, &suffix, "summary", kept.len() + 1).is_err());
        assert!(decode_checkpoint(&encoded, &suffix, "summary", kept.len() - 1).is_err());
        let full = serde_json::to_string(&checkpoint).unwrap();
        assert!(decode_checkpoint(&full, &suffix, "summary", kept.len() + 1).is_err());
        let mismatched = serde_json::to_string(&checkpoint[..3]).unwrap();
        assert!(decode_checkpoint(&mismatched, &suffix, "summary", kept.len()).is_err());
    }

    #[test]
    fn a_stored_checkpoint_follows_the_lean_model() {
        use gents_lean_vocab::families::compaction_kept_messages_kept_checkpoint as family;

        fn characters(message: &Message) -> Result<usize> {
            let Message::User { content } = message else {
                anyhow::bail!("the fixture holds user messages only");
            };
            Ok(content
                .iter()
                .map(|item| match item {
                    UserContent::Text(text) => text.text.chars().count(),
                    _ => 0,
                })
                .sum())
        }
        fn request_of(user: u64) -> String {
            format!("request-{user}")
        }
        fn tagged(row: &family::RowInput) -> TaggedMessage {
            let mut tagged =
                TaggedMessage::unassociated(Message::user("x".repeat(row.tokens as usize)));
            tagged.user_request_doc_id = row.user.map(request_of);
            tagged
        }
        fn unchanged(row: &family::RowInput) -> family::RowOutput {
            family::RowOutput {
                id: row.id,
                user: row.user,
                tokens: row.tokens,
                cut: row.cut,
            }
        }

        family::replay(|input| {
            let compacted = input.compacted.iter().map(tagged).collect::<Vec<_>>();
            let retained = input.retained.iter().map(tagged).collect::<Vec<_>>();
            let summary = input.summary.as_ref().map_or("", |_| "summary");
            let kept = if summary.is_empty() {
                Default::default()
            } else {
                gents_loop::kept_user_messages::kept_user_rows(
                    input.cap as usize,
                    &compacted,
                    characters,
                )
                .unwrap()
            };
            let messages = |rows: &[TaggedMessage]| {
                rows.iter()
                    .map(|row| row.message.clone())
                    .collect::<Vec<_>>()
            };
            let suffix = messages(&retained);
            let checkpoint = checkpoint_from_suffix(&messages(&kept.rows), &suffix, summary);
            let restored = tagged_checkpoint(
                &serde_json::to_string(&messages(&compacted)).unwrap(),
                &serde_json::to_string(&suffix).unwrap(),
                &serde_json::to_string(&ReplayAssociations::from_tagged_split(
                    Vec::new(),
                    &compacted,
                    &retained,
                    &kept.rows,
                ))
                .unwrap(),
                &encode_checkpoint(&checkpoint, summary, kept.rows.len()).unwrap(),
                summary,
                "request-doc",
            )
            .unwrap();

            let (before, after) = restored.split_at(restored.len() - retained.len());
            assert_eq!(after, retained);
            let mut output = input.summary.iter().map(unchanged).collect::<Vec<_>>();
            output.extend(before.iter().skip(output.len()).map(|row| {
                let source = input
                    .compacted
                    .iter()
                    .find(|source| source.user.map(request_of) == row.user_request_doc_id)
                    .expect("a kept row names a compacted user message");
                let user = source.user.expect("a kept row has a user");
                family::RowOutput {
                    id: user,
                    user: Some(user),
                    tokens: characters(&row.message).unwrap() as u64,
                    cut: row.message != tagged(source).message,
                }
            }));
            output.extend(input.retained.iter().map(unchanged));
            output
        });
    }

    #[nuclei::test]
    async fn source_boundary_high_water_matches_the_lean_model() {
        for case in gents_lean_vocab::families::source_boundary_high_water::cases() {
            let node_db = gents_store::test_support::TestStore::start(
                "source-boundary-high-water-matches-the-l",
                crate::test_support::no_lifecycle_plugins(),
            )
            .await;
            let node = node_db.node.clone();
            for (index, message) in case.input.messages.iter().enumerate() {
                let requester = message
                    .requester
                    .map_or("null".to_owned(), |n| format!("\"did:test:requester-{n}\""));
                let response = node
                    .execute(
                        &gents_store::test_support::filed_rows(
                            &node,
                            &format!(
                                r#"mutation {{ create_AgentMessage(input: {{
                            message_key: "boundary:{index}"
                            node_did: "did:test:node-{}"
                            requester_did: {requester}
                            session_id: "session-{}"
                            sequence: {}
                            role: "user"
                        }}) {{ _docID }} }}"#,
                                message.node, message.session, message.sequence,
                            ),
                        )
                        .await,
                    )
                    .await;
                assert!(
                    !response.has_errors(),
                    "message seed failed: {:?}",
                    response.errors
                );
            }
            let requester = case
                .input
                .requester
                .map(|n| format!("did:test:requester-{n}"));
            let boundary = capture_source_boundary(
                &gents_store::config_client::ConfigAccess::local(node.clone()),
                &format!("session-{}", case.input.session),
                &format!("did:test:node-{}", case.input.node),
                requester.as_deref(),
                "request-doc",
                "request-cid",
            )
            .await
            .unwrap();
            let sequence = boundary.canonical_through.map(|high_water| {
                assert!(!high_water.doc_id.is_empty() && !high_water.commit_cid.is_empty());
                high_water.sequence
            });
            case.check(sequence);
        }
    }

    #[nuclei::test]
    async fn managed_reduction_publication_obeys_session_readers_and_rolls_back() {
        use gents_store::config_client::ConfigApplyTxn;
        use gents_store::identity::NodeIdentity;

        let (db, node_did, signer) = reduction_fixture(None).await;
        let node = db.node.clone();
        let agent_did = signer.did().to_owned();
        let access = gents_store::config_client::ConfigAccess::local_with_agent_signer(
            node.clone(),
            agent_did.parse().unwrap(),
            signer.clone(),
        )
        .unwrap();
        let reader = gents_store::config_client::ConfigAccess::local_as(
            node.clone(),
            node_did.parse().unwrap(),
        );
        let outsider = gents_store::identity::KeyIdentity::load_or_create(
            std::env::temp_dir().join(format!("reduction-outsider-{}.key", uuid::Uuid::new_v4())),
            None,
        )
        .unwrap();
        gents_store::test_support::grant_operator_user(
            &node,
            &gents_store::test_support::held_runtime_identity(&node_did),
            &outsider,
        )
        .await;
        let outsider_access = gents_store::config_client::ConfigAccess::local_as(
            node.clone(),
            outsider.did().parse().unwrap(),
        );
        let session = access.execute("{ AgentSession { _docID } }").await.unwrap()["data"]
            ["AgentSession"][0]["_docID"]
            .as_str()
            .unwrap()
            .to_owned();
        gents_store::test_support::relationships::actor_in_txn(
            &access,
            "AgentSession",
            &session,
            "reader",
            &node_did.parse().unwrap(),
            false,
        )
        .await
        .unwrap();
        let prefix = vec![Message::user("private prefix".repeat(1000))];
        let suffix = vec![Message::user("retained")];
        let associations = ReplayAssociations {
            required: vec![],
            prefix_rows: vec![unassociated_row()],
            kept_rows: Vec::new(),
            retained_rows: vec![unassociated_row()],
        };
        let source = SourceBoundary {
            boundary_version: SOURCE_BOUNDARY_VERSION,
            request_doc_id: "request-doc".into(),
            request_commit_cid: "claim-cid".into(),
            canonical_through: None,
        };
        let input = NewProviderContextReduction {
            agent_did: &agent_did,
            node_did: &node_did,
            requester_did: None,
            session_id: "session",
            request_id: "request",
            request_doc_id: "request-doc",
            request_commit_cid: "claim-cid",
            reduction_index: 1,
            turn_index: 1,
            parent_reduction_key: None,
            producer_call: None,
            source_boundary: &source,
            compacted_prefix: &prefix,
            retained_suffix: &suffix,
            kept_messages: &[],
            checkpoint_messages: &suffix,
            replay_associations: &associations,
            summary: "",
            original_tokens: 2000,
            compacted_tokens: 1000,
        };
        let row = persist(&node, &signer, input).await.unwrap();
        let query = "{ ProviderContextReduction { _docID } RenderedRequestBlock { _docID } }";
        let before = reader.execute(query).await.unwrap();
        for collection in ["ProviderContextReduction", "RenderedRequestBlock"] {
            assert!(!before["data"][collection].as_array().unwrap().is_empty());
            assert!(
                outsider_access.execute(query).await.unwrap()["data"][collection]
                    .as_array()
                    .unwrap()
                    .is_empty()
            );
        }
        assert_eq!(
            before["data"]["ProviderContextReduction"][0]["_docID"],
            row.doc_id
        );
        gents_store::test_support::relationships::actor_in_txn(
            &access,
            "AgentSession",
            &session,
            "reader",
            &outsider.did().parse().unwrap(),
            false,
        )
        .await
        .unwrap();
        for collection in ["ProviderContextReduction", "RenderedRequestBlock"] {
            assert!(
                !outsider_access.execute(query).await.unwrap()["data"][collection]
                    .as_array()
                    .unwrap()
                    .is_empty()
            );
        }
        gents_store::test_support::relationships::actor_in_txn(
            &access,
            "AgentSession",
            &session,
            "reader",
            &outsider.did().parse().unwrap(),
            true,
        )
        .await
        .unwrap();
        for collection in ["ProviderContextReduction", "RenderedRequestBlock"] {
            assert!(
                outsider_access.execute(query).await.unwrap()["data"][collection]
                    .as_array()
                    .unwrap()
                    .is_empty()
            );
        }
        let failed_source = SourceBoundary {
            request_doc_id: "another-request".into(),
            ..source
        };
        let failed_prefix = vec![Message::user("different private prefix".repeat(1000))];
        let failed = NewProviderContextReduction {
            agent_did: &agent_did,
            node_did: &node_did,
            requester_did: None,
            session_id: "session",
            request_id: "another-request",
            request_doc_id: "another-request",
            request_commit_cid: "claim-cid",
            reduction_index: 1,
            turn_index: 1,
            parent_reduction_key: None,
            producer_call: None,
            source_boundary: &failed_source,
            compacted_prefix: &failed_prefix,
            retained_suffix: &suffix,
            kept_messages: &[],
            checkpoint_messages: &suffix,
            replay_associations: &associations,
            summary: "",
            original_tokens: 2000,
            compacted_tokens: 1000,
        };
        let (result, mutations) = ConfigApplyTxn::with_successful_mutation_failure_at(
            Some(1),
            persist(&node, &signer, failed),
        )
        .await;
        assert!(result.is_err());
        assert_eq!(mutations, 1);
        assert_eq!(reader.execute(query).await.unwrap(), before);
        node.shutdown().await.unwrap();
    }

    #[nuclei::test]
    async fn shared_reduction_snapshots_reload_exactly_and_reuse_pinned_blocks() {
        let (db, node_did, signer) = reduction_fixture(None).await;
        let node = db.node.clone();
        let agent_did = signer.did().to_owned();
        let reader = agent_access(&node, &signer);
        let prefix = vec![Message::user("prefix 🦀 ".repeat(2400))];
        let suffix = vec![Message::user("retained suffix ".repeat(2400))];
        let associations = ReplayAssociations {
            required: vec![],
            prefix_rows: vec![unassociated_row()],
            kept_rows: Vec::new(),
            retained_rows: vec![unassociated_row()],
        };
        let sources = ["request-doc", "request-doc-2"].map(|request_doc_id| SourceBoundary {
            boundary_version: SOURCE_BOUNDARY_VERSION,
            request_doc_id: request_doc_id.to_string(),
            request_commit_cid: "claim-cid-7".to_string(),
            canonical_through: None,
        });
        let make_input = |source: usize| NewProviderContextReduction {
            agent_did: &agent_did,
            node_did: &node_did,
            requester_did: None,
            session_id: "session",
            request_id: "request",
            request_doc_id: &sources[source].request_doc_id,
            request_commit_cid: "claim-cid-7",
            reduction_index: 1,
            turn_index: 1,
            parent_reduction_key: None,
            producer_call: None,
            source_boundary: &sources[source],
            compacted_prefix: &prefix,
            retained_suffix: &suffix,
            kept_messages: &[],
            checkpoint_messages: &suffix,
            replay_associations: &associations,
            summary: "",
            original_tokens: 20000,
            compacted_tokens: 10000,
        };
        let block_ids = || async {
            reader
                .execute("{ RenderedRequestBlock { _docID } }")
                .await
                .unwrap()["data"]["RenderedRequestBlock"]
                .as_array()
                .unwrap()
                .iter()
                .map(|block| block["_docID"].as_str().unwrap().to_string())
                .collect::<std::collections::BTreeSet<_>>()
        };
        let first = persist(&node, &signer, make_input(0)).await.unwrap();
        assert_eq!(
            serde_json::from_str::<Vec<Message>>(&first.compacted_prefix_json).unwrap(),
            prefix
        );
        assert_eq!(first.checkpoint_messages().unwrap(), suffix);
        let blocks = block_ids().await;
        assert!(!blocks.is_empty());
        let raw = reader
            .execute("{ ProviderContextReduction { compacted_prefix_json retained_suffix_json } }")
            .await
            .unwrap();
        for field in ["compacted_prefix_json", "retained_suffix_json"] {
            let encoded = raw["data"]["ProviderContextReduction"][0][field]
                .as_str()
                .unwrap();
            assert!(encoded.len() < 1024);
            assert!(encoded.contains("\"kind\":\"tree\""));
        }

        let second = persist(&node, &signer, make_input(1)).await.unwrap();
        assert_ne!(second.doc_id, first.doc_id);
        assert_eq!(block_ids().await, blocks);
        for request_doc_id in ["request-doc", "request-doc-2"] {
            let loaded =
                load_for_request(&reader, request_scope(&node_did, "session", request_doc_id))
                    .await
                    .unwrap();
            assert_eq!(loaded[0].compacted_prefix_json, first.compacted_prefix_json);
            assert_eq!(loaded[0].retained_suffix_json, first.retained_suffix_json);
        }

        // A lost block is a storage fault no actor can cause: the owning
        // Agent's baseline holds no delete, so the fault is injected through it.
        gents_store::config_client::ConfigAccess::local_as(node.clone(), node_did.parse().unwrap())
            .grant_node_permission(
                &agent_did.parse().unwrap(),
                gents_store::config_client::NodePermission::DocumentDelete,
            )
            .await
            .unwrap();
        reader
            .write(
                "test.delete_reduction_block",
                &format!(
                    "mutation {{ delete_RenderedRequestBlock(docID: \"{}\") {{ _docID }} }}",
                    escape_graphql_string(blocks.first().unwrap())
                ),
            )
            .await
            .unwrap();
        assert!(
            load_for_request(&reader, request_scope(&node_did, "session", "request-doc"))
                .await
                .is_err()
        );
    }
}
