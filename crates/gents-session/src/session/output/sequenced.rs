use anyhow::{Context, Result};
#[cfg(feature = "embedded-node")]
use defra_node::Node as EmbeddedNode;
use gents_protocol::output::{MessagePublication, MessageRole, OutputOutcome, OutputSource};
use std::collections::BTreeSet;

use super::super::SequencedMessage;
use super::access::{ReadAccess, ReadCache};
use super::reconstruct::{preload_request_output_segments, reconstruct_scoped_message_with_facts};
use super::replay_candidates::{provider_coordinate_for_candidate, recovered_provider_provenance};
use super::replay_violation;
use gents_protocol::output::rows::{decode_transcript_message_row, AGENT_MESSAGE_FIELDS};
use gents_protocol::session::filed_session_scope_filter;

/// The owned loop rebuilds context, prompt and folded messages from admission
/// input. Other publications belonging to that request (notably tool results
/// and background notifications) remain history. This binds PromptAssembly.CurrentInput;
/// request membership alone is not an input classification.
pub(in crate::session) fn is_current_admission_input(
    header: &gents_protocol::output::TranscriptMessage,
    request_doc_id: &str,
) -> bool {
    header.request_doc_id.as_deref() == Some(request_doc_id)
        && matches!(
            header.publication,
            MessagePublication::RequestExecution { .. }
        )
        && (["prompt", "context"].into_iter().any(|key| {
            header.message_key
                == gents_protocol::output::rows::authored_message_key(request_doc_id, key)
        }) || header.message_key.starts_with(
            &gents_protocol::output::rows::authored_message_key(
                request_doc_id,
                &crate::request::lifecycle::queue::folded_input_key(""),
            ),
        ))
}

/// How a history read loads the output its messages point to.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum OutputReads {
    #[default]
    WholeRequests,
    /// For a few new messages of a long request.
    ReferencedSources,
}

/// Which of a session's messages a history read returns: the sequence window,
/// the request whose own admission input is left out, and the provider whose
/// replay provenance is reattached.
#[derive(Clone, Copy, Default)]
pub struct SequencedMessageFilter<'a> {
    pub through_sequence: Option<u32>,
    pub after_sequence: Option<u32>,
    pub exclude_request_doc_id: Option<&'a str>,
    pub replay_profile: Option<gents_loop::provider_input::ProviderInputProfile>,
    pub output_reads: OutputReads,
}

#[cfg(feature = "embedded-node")]
pub(in crate::session) async fn load_sequenced_messages(
    node: &EmbeddedNode,
    session_id: &str,
    node_did: &str,
    requester_did: Option<&str>,
    filter: SequencedMessageFilter<'_>,
) -> Result<Vec<SequencedMessage>> {
    load_sequenced_messages_using(
        ReadAccess::Node(node),
        session_id,
        node_did,
        requester_did,
        filter,
    )
    .await
}

/// The session's newest canonical sequence, read without decoding any message.
pub(in crate::session) async fn newest_sequence_using(
    access: ReadAccess<'_, '_>,
    session_id: &str,
    node_did: &str,
    requester_did: Option<&str>,
) -> Result<Option<u32>> {
    let session_scope = filed_session_scope_filter(node_did, session_id, requester_did);
    let query = format!(
        "{{ AgentMessage(filter: {{ {session_scope} }}, order: {{ sequence: DESC }}, limit: 1) {{ sequence }} }}"
    );
    let response = access.query(&query, "load_newest_message_sequence").await?;
    response
        .pointer("/data/AgentMessage/0/sequence")
        .and_then(serde_json::Value::as_u64)
        .map(u32::try_from)
        .transpose()
        .context("newest canonical sequence exceeds u32")
}

pub async fn load_sequenced_messages_using(
    access: ReadAccess<'_, '_>,
    session_id: &str,
    node_did: &str,
    requester_did: Option<&str>,
    filter: SequencedMessageFilter<'_>,
) -> Result<Vec<SequencedMessage>> {
    let SequencedMessageFilter {
        through_sequence,
        after_sequence,
        exclude_request_doc_id,
        replay_profile,
        output_reads,
    } = filter;
    let session_scope = filed_session_scope_filter(node_did, session_id, requester_did);
    let mut bounds = Vec::new();
    if let Some(sequence) = after_sequence {
        bounds.push(format!("_gt: {sequence}"));
    }
    if let Some(sequence) = through_sequence {
        bounds.push(format!("_le: {sequence}"));
    }
    let bounds = if !bounds.is_empty() {
        format!(", sequence: {{ {} }}", bounds.join(", "))
    } else {
        Default::default()
    };
    let query = format!(
        r#"{{
        AgentMessage(filter: {{ {session_scope}{bounds} }}, order: {{ sequence: ASC }}) {{ {AGENT_MESSAGE_FIELDS} }}
    }}"#
    );
    let response = access.query(&query, "load_canonical_history").await?;
    let data = response
        .get("data")
        .context("canonical history query omitted data")?;
    let headers = data
        .get("AgentMessage")
        .and_then(serde_json::Value::as_array)
        .context("canonical history query omitted AgentMessage rows")?
        .iter()
        .map(|row| decode_transcript_message_row(row).map_err(anyhow::Error::from))
        .collect::<Result<Vec<_>>>()?;
    drop(response);
    let mut cache = ReadCache {
        reuse_node_scans: true,
        source_reads: output_reads == OutputReads::ReferencedSources,
        ..ReadCache::default()
    };
    let mut sequences = BTreeSet::new();
    let mut keys = BTreeSet::new();
    let mut selected = Vec::with_capacity(headers.len());
    let mut output_requests = Vec::new();
    for row in headers {
        anyhow::ensure!(
            row.message.session_id == session_id
                && row.message.node_did == node_did
                && row.message.requester_did.as_deref() == requester_did,
            "canonical header crossed requested session scope"
        );
        anyhow::ensure!(
            sequences.insert(row.message.sequence),
            "ambiguous canonical session sequence {}",
            row.message.sequence
        );
        anyhow::ensure!(
            keys.insert(row.message.message_key.clone()),
            "ambiguous canonical session message key {}",
            row.message.message_key
        );
        if exclude_request_doc_id.is_none_or(|id| !is_current_admission_input(&row.message, id)) {
            selected.push((row.doc_id.clone(), row.message.sequence));
            if !row.message.payload_references().is_empty() {
                output_requests.extend(row.message.request_doc_id.iter().cloned());
            }
        }
        cache.headers.insert(row.doc_id.clone(), row);
    }
    drop(keys);
    drop(sequences);
    if output_reads == OutputReads::WholeRequests {
        preload_request_output_segments(
            access,
            &output_requests,
            node_did,
            session_id,
            requester_did,
            &mut cache,
        )
        .await?;
    }
    drop(output_requests);
    let mut messages = Vec::with_capacity(selected.len());
    for (doc_id, sequence) in selected {
        let reconstructed = reconstruct_scoped_message_with_facts(
            access,
            &doc_id,
            node_did,
            requester_did,
            &mut cache,
        )
        .await
        .with_context(|| {
            format!("reconstructing canonical message {doc_id} at sequence {sequence}")
        })?;
        let mut block_indices = match &reconstructed.message {
            gents_protocol::message::Message::Assistant { content, .. } => {
                (0..content.len()).collect()
            }
            _ => Vec::new(),
        };
        let provider_source = if replay_profile.is_some()
            && reconstructed.origin.message.role == MessageRole::Assistant
        {
            let header = &reconstructed.origin.message;
            let provenance = if header.outcome == OutputOutcome::Complete
                && matches!(
                    header.publication,
                    MessagePublication::RequestExecution { .. }
                ) {
                provider_coordinate_for_candidate(
                    &reconstructed,
                    gents_protocol::rendered_request::CaptureScopeKind::Inference,
                )
                .map(|value| value.map(|coordinate| (coordinate, block_indices.clone())))
            } else {
                recovered_provider_provenance(
                    &reconstructed,
                    gents_protocol::rendered_request::CaptureScopeKind::Inference,
                )
            };
            match provenance {
                Ok(Some((coordinate, physical_indices))) => {
                    block_indices = physical_indices;
                    Some(gents_loop::claude_messages_body::ReplayTag {
                        request_doc_id: reconstructed
                            .origin
                            .message
                            .request_doc_id
                            .clone()
                            .ok_or_else(|| {
                                replay_violation("provider coordinate requires request document")
                            })?,
                        source: OutputSource::ProviderTurn {
                            scope: coordinate.scope,
                            turn_index: coordinate.turn_index,
                            attempt: coordinate.attempt,
                        },
                    })
                }
                Ok(None) => None,
                Err(error) => {
                    tracing::debug!(header_doc_id = %doc_id, error = %error,
                        "canonical assistant has no usable provider replay coordinate");
                    None
                }
            }
        } else {
            None
        };
        let is_runtime_context = gents_protocol::output::rows::is_runtime_context_key(
            &reconstructed.origin.message.message_key,
        );
        let user_request_doc_id = gents_protocol::output::rows::user_request_doc_id(
            &reconstructed.origin.message.message_key,
        )
        .map(str::to_owned);
        messages.push(SequencedMessage {
            completion_notice: reconstructed.origin.message.completion_notice(),
            held: None,
            document_id: reconstructed.header.doc_id,
            provider_source,
            canonical_header_doc_id: Some(reconstructed.origin.doc_id),
            request_doc_id: reconstructed.origin.message.request_doc_id,
            is_runtime_context,
            block_indices,
            sequence,
            message: reconstructed.message,
            user_request_doc_id,
        });
    }
    tracing::Span::current().record("history_message_count", messages.len() as i64);
    Ok(messages)
}
