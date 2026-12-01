use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use defra_node::Node as EmbeddedNode;
use gents_protocol::output::reconstruction::ObservedSegment;
use gents_protocol::output::{
    MessageBlock, MessagePublication, MessageRole, OutputOutcome, OutputSegment, OutputSource,
    OutputWriter, PayloadPresentation, ReasoningPart, ReconstructionError, SourceClose,
    TranscriptMessage,
};

use crate::request::lifecycle::execution_policy::{authorize_output_append, LeaseObservation};
use gents_protocol::output::rows::{
    OutputSegmentRow, CREATE_AGENT_MESSAGE_MUTATION, CREATE_AGENT_OUTPUT_SEGMENT_MUTATION,
};
use gents_store::config_client::session_children::{
    stage_inline_session_child_in_txn, transcript_message_inline_bound_variables,
    SessionChildCollection, SessionChildTarget,
};
use gents_store::config_client::{ConfigAccess, ConfigApplyTxn, IdempotentTransactionRetry};
use gents_store::graphql::created_doc_id;

use super::{
    partial_message_key,
    source::{
        load_request_in_txn, load_source_in_txn, retained_partial_blocks,
        validate_closed_source_extent, validate_source_physical_identities,
    },
    MessageKeyConflict, PartialHeaderFactory, ProviderAttemptClose, ProviderCloseRejection,
    ProviderPartialCandidate,
};

pub async fn close_provider_attempt_with_signer(
    node: &std::sync::Arc<EmbeddedNode>,
    actor: identity::Did,
    signer: Option<gents_store::identity::ManagedAgentSigner>,
    generation: &str,
    prepared: &OutputSegment,
    close: ProviderAttemptClose,
) -> Result<Option<String>> {
    close_provider_attempt_with_time(
        node,
        (actor, signer),
        generation,
        prepared,
        close,
        None,
        Utc::now(),
    )
    .await
}

#[cfg(any(test, feature = "test-fixtures"))]
pub async fn close_provider_attempt_at_with_access(
    access: &ConfigAccess,
    generation: &str,
    prepared: &OutputSegment,
    close: ProviderAttemptClose,
    candidate: Option<ProviderPartialCandidate>,
    now: DateTime<Utc>,
) -> Result<Option<String>> {
    let node = access
        .local_node()
        .context("fixture requires local access")?;
    let actor = identity::Did::new(access.actor_did().context("missing fixture actor")?)?;
    close_provider_attempt_with_time(
        node,
        (actor, access.managed_agent_signer()),
        generation,
        prepared,
        close,
        candidate,
        now,
    )
    .await
}

/// Fenced to the writer generation, except a changed generation may acknowledge
/// an already committed, exact auxiliary closure without authorizing another write.
async fn close_provider_attempt_with_time(
    node: &std::sync::Arc<EmbeddedNode>,
    (actor, signer): (
        identity::Did,
        Option<gents_store::identity::ManagedAgentSigner>,
    ),
    generation: &str,
    prepared: &OutputSegment,
    close: ProviderAttemptClose,
    candidate: Option<ProviderPartialCandidate>,
    now: DateTime<Utc>,
) -> Result<Option<String>> {
    let writer_matches_generation = matches!(
        &prepared.writer,
        OutputWriter::RequestExecution { execution_generation }
            if execution_generation == generation
    );
    if !matches!(&prepared.source, OutputSource::ProviderTurn { .. })
        || !matches!(&prepared.writer, OutputWriter::RequestExecution { .. })
        || (!writer_matches_generation && !prepared.source.is_auxiliary_audit())
    {
        return Err(ProviderCloseRejection::WriterMismatch.into());
    }
    anyhow::ensure!(
        !matches!(close, ProviderAttemptClose::AuxiliaryComplete)
            || prepared.source.is_auxiliary_audit(),
        "headerless Complete closure requires an auxiliary audit source"
    );
    anyhow::ensure!(
        !prepared.source.is_auxiliary_audit()
            || candidate
                .as_ref()
                .is_none_or(|value| value.header.is_none()),
        "auxiliary audit closure cannot publish a transcript header"
    );
    let access =
        ConfigAccess::local_with_optional_agent_signer(node.clone(), actor.clone(), signer)?;
    let (result, targets) = access
        .transact_idempotent(
            IdempotentTransactionRetry::Standard,
            "streaming.close_provider_attempt",
            move |txn| {
                let candidate = candidate.clone();
                Box::pin(async move {
                    let request = load_request_in_txn(txn, prepared).await?;
                    let records = load_source_in_txn(txn, prepared).await?;
                    let closures = records
                        .iter()
                        .filter(|row| row.segment.close.is_some())
                        .collect::<Vec<_>>();
                    if let [existing] = closures.as_slice() {
                        if existing.segment.writer != prepared.writer {
                            return Err(ProviderCloseRejection::WriterMismatch.into());
                        }
                        validate_closing_shape(prepared, &existing.segment)?;
                        if !writer_matches_generation {
                            let proposed =
                                candidate.as_ref().map_or(prepared, |value| &value.closing);
                            if proposed != &existing.segment {
                                return Err(ProviderCloseRejection::InvalidExtent.into());
                            }
                            validate_closed_source_extent(
                                &records,
                                &prepared.request_doc_id,
                                &prepared.source,
                                existing,
                            )?;
                        }
                        let matches = matches!(
                            (&existing.segment.close, close),
                            (
                                Some(SourceClose::Retracted),
                                ProviderAttemptClose::Retracted
                            ) | (
                                Some(SourceClose::Closed {
                                    outcome: OutputOutcome::Partial,
                                    ..
                                }),
                                ProviderAttemptClose::Partial,
                            ) | (
                                Some(SourceClose::Closed {
                                    outcome: OutputOutcome::Complete,
                                    ..
                                }),
                                ProviderAttemptClose::AuxiliaryComplete,
                            )
                        );
                        anyhow::ensure!(matches, "provider close replay changed outcome");
                        if let Some(candidate) = candidate.as_ref() {
                            validate_closing_shape(prepared, &candidate.closing)?;
                            anyhow::ensure!(
                                candidate.closing == existing.segment,
                                "partial close replay changed its closure candidate"
                            );
                        }
                        if request.purpose.is_some_and(
                            gents_protocol::request_admission::RequestPurpose::is_auxiliary,
                        ) {
                            match existing.segment.close.as_ref() {
                                Some(SourceClose::Closed { .. }) => validate_closed_source_extent(
                                    &records,
                                    &prepared.request_doc_id,
                                    &prepared.source,
                                    existing,
                                )?,
                                Some(SourceClose::Retracted) => {
                                    validate_source_physical_identities(
                                        &records,
                                        &prepared.request_doc_id,
                                        &prepared.source,
                                    )?
                                }
                                None => unreachable!("closure row selected"),
                            }
                        }
                        let (header, header_target) = partial_header_in_txn(
                            txn,
                            PartialHeaderInputs {
                                prepared,
                                generation,
                                closing: existing,
                                records: &records,
                                close,
                                header_factory: candidate
                                    .as_ref()
                                    .and_then(|value| value.header.as_ref()),
                                now,
                                replay: true,
                            },
                        )
                        .await?;
                        let mut targets = vec![SessionChildTarget::output_segment(&existing.doc_id)];
                        if let Some(target) = header_target {
                            targets.push(target);
                        }
                        return Ok((header, targets));
                    }
                    if request.purpose.is_some_and(
                        gents_protocol::request_admission::RequestPurpose::is_auxiliary,
                    ) && closures.len() > 1
                    {
                        return Err(ReconstructionError::ConflictingClosures {
                            request_doc_id: prepared.request_doc_id.clone(),
                            source: prepared.source.clone(),
                        }
                        .into());
                    }
                    anyhow::ensure!(
                        closures.is_empty(),
                        "provider source has multiple closing records"
                    );
                    if !writer_matches_generation {
                        return Err(ProviderCloseRejection::WriterMismatch.into());
                    }
                    let observations = records
                        .iter()
                        .map(|row| ObservedSegment {
                            doc_id: &row.doc_id,
                            segment: &row.segment,
                        })
                        .collect::<Vec<_>>();
                    let extent = gents_protocol::output::extent::inspect_open_source(
                        &observations,
                        &prepared.request_doc_id,
                        &prepared.source,
                        &prepared.writer,
                    )?;
                    if !matches!(close, ProviderAttemptClose::Retracted) {
                        if let Some(last_created_at) = extent.last_created_at.as_deref() {
                            let closing =
                                candidate.as_ref().map_or(prepared, |value| &value.closing);
                            let last_created_at = DateTime::parse_from_rfc3339(last_created_at)
                                .context("provider source has an invalid committed timestamp")?;
                            let closing_created_at =
                                DateTime::parse_from_rfc3339(&closing.created_at)
                                    .context("provider closure has an invalid created_at")?;
                            if closing_created_at < last_created_at {
                                return Err(ProviderCloseRejection::RegressedTimestamp.into());
                            }
                        }
                    }
                    let derived_close = match close {
                        ProviderAttemptClose::Retracted => SourceClose::Retracted,
                        ProviderAttemptClose::Partial | ProviderAttemptClose::AuxiliaryComplete => {
                            SourceClose::Closed {
                                outcome: if matches!(close, ProviderAttemptClose::AuxiliaryComplete)
                                {
                                    OutputOutcome::Complete
                                } else {
                                    OutputOutcome::Partial
                                },
                                segments: extent.segments,
                                stream_bytes: extent.stream_bytes,
                            }
                        }
                    };
                    let closure = candidate
                        .as_ref()
                        .map(|value| value.closing.clone())
                        .unwrap_or_else(|| {
                            let mut closure = prepared.clone();
                            closure.ordinal = None;
                            closure.runs.clear();
                            closure.stream_bytes_after = None;
                            closure.payload.clear();
                            closure.close = Some(derived_close.clone());
                            closure
                        });
                    if closure.close.as_ref() != Some(&derived_close) {
                        return Err(ProviderCloseRejection::InvalidExtent.into());
                    }
                    validate_closing_shape(prepared, &closure)?;
                    let owner = request
                        .execution_generation
                        .as_deref()
                        .context("request generation missing")?;
                    let state = request
                        .lifecycle_state
                        .context("request lifecycle missing")?;
                    let expiry = request
                        .execution_lease_expires_at
                        .as_deref()
                        .context("request expiry missing")?;
                    let deadline = DateTime::parse_from_rfc3339(expiry)?.timestamp_millis();
                    if !authorize_output_append(
                        LeaseObservation {
                            request: state,
                            generation: owner,
                            deadline_ms: deadline,
                        },
                        generation,
                        now.timestamp_millis(),
                    ) {
                        return Err(ProviderCloseRejection::LostLease.into());
                    }
                    let (variables, session_doc_id, inline_linked) =
                        gents_store::config_client::session_children::output_segment_inline_bound_variables(
                            txn, &closure,
                        )
                        .await?;
                    let response = txn
                        .execute_with_variables(CREATE_AGENT_OUTPUT_SEGMENT_MUTATION, &variables)
                        .await?;
                    let close_doc_id = created_doc_id(&response, "AgentOutputSegment")?;
                    let mut targets = Vec::new();
                    if let Some(target) =
                        gents_store::config_client::session_children::stage_inline_session_child_in_txn(
                            txn,
                            gents_store::config_client::session_children::SessionChildCollection::AgentOutputSegment,
                            &close_doc_id,
                            &session_doc_id,
                            inline_linked,
                        )
                        .await?
                    {
                        targets.push(target);
                    }
                    let closing = OutputSegmentRow {
                        doc_id: close_doc_id,
                        segment: closure,
                    };
                    let (header, header_target) = partial_header_in_txn(
                        txn,
                        PartialHeaderInputs {
                            prepared,
                            generation,
                            closing: &closing,
                            records: &records,
                            close,
                            header_factory: candidate
                                .as_ref()
                                .and_then(|value| value.header.as_ref()),
                            now,
                            replay: false,
                        },
                    )
                    .await?;
                    if let Some(target) = header_target {
                        targets.push(target);
                    }
                    Ok((header, targets))
                })
            },
        )
        .await?;
    gents_store::config_client::session_children::publish_session_children_with_access(
        &access,
        &prepared.node_did,
        &actor,
        &prepared.session_id,
        &targets,
    )
    .await?;
    Ok(result)
}

fn validate_closing_shape(prepared: &OutputSegment, closing: &OutputSegment) -> Result<()> {
    anyhow::ensure!(
        closing.node_did == prepared.node_did
            && closing.requester_did == prepared.requester_did
            && closing.session_id == prepared.session_id
            && closing.request_doc_id == prepared.request_doc_id
            && closing.source == prepared.source
            && closing.writer == prepared.writer,
        "provider close candidate changed immutable source identity"
    );
    anyhow::ensure!(
        closing.ordinal.is_none() && closing.runs.is_empty() && closing.payload.is_empty(),
        "provider close candidate must be terminal-only"
    );
    Ok(())
}

struct PartialHeaderInputs<'a> {
    prepared: &'a OutputSegment,
    generation: &'a str,
    closing: &'a OutputSegmentRow,
    records: &'a [OutputSegmentRow],
    close: ProviderAttemptClose,
    header_factory: Option<&'a PartialHeaderFactory>,
    now: DateTime<Utc>,
    replay: bool,
}

/// Published transcript headers of one request, read in the caller's
/// transaction.
pub(crate) async fn request_headers_in_txn(
    txn: &ConfigApplyTxn<'_>,
    session_id: &str,
    node_did: &str,
    requester_did: Option<&str>,
    request_doc_id: &str,
) -> Result<Vec<gents_protocol::output::rows::TranscriptMessageRow>> {
    crate::session::load_request_headers_in_txn(
        txn,
        session_id,
        node_did,
        requester_did,
        request_doc_id,
    )
    .await
}

fn partial_recovery_block_matches_close(block: &MessageBlock, close_doc_id: &str) -> bool {
    match block {
        MessageBlock::Text { text } => {
            text.presentation == PayloadPresentation::Full
                && text.output.close_doc_id == close_doc_id
        }
        MessageBlock::Reasoning { id: None, parts } => match parts.as_slice() {
            [ReasoningPart::Text { text, .. }] => text.close_doc_id == close_doc_id,
            [ReasoningPart::Redacted { data }] => data.close_doc_id == close_doc_id,
            _ => false,
        },
        _ => false,
    }
}

async fn partial_header_in_txn(
    txn: &ConfigApplyTxn<'_>,
    inputs: PartialHeaderInputs<'_>,
) -> Result<(Option<String>, Option<SessionChildTarget>)> {
    let PartialHeaderInputs {
        prepared,
        generation,
        closing,
        records,
        close,
        header_factory,
        now,
        replay,
    } = inputs;
    if !matches!(close, ProviderAttemptClose::Partial) || prepared.source.is_auxiliary_audit() {
        return Ok((None, None));
    }
    let message_key = partial_message_key(&prepared.request_doc_id, &prepared.source)?;
    let headers = request_headers_in_txn(
        txn,
        &prepared.session_id,
        &prepared.node_did,
        prepared.requester_did.as_deref(),
        &prepared.request_doc_id,
    )
    .await?;
    let matching = headers
        .iter()
        .filter(|row| row.message.message_key == message_key)
        .collect::<Vec<_>>();
    if let [existing] = matching.as_slice() {
        let header_matches = existing.message.request_doc_id.as_deref()
            == Some(prepared.request_doc_id.as_str())
            && existing.message.publication
                == (MessagePublication::RequestRecovery {
                    execution_generation: generation.to_owned(),
                })
            && existing.message.outcome == OutputOutcome::Partial
            && existing.message.role == MessageRole::Assistant
            && existing.message.native_id.is_none()
            && existing.message.native_request_id.is_none()
            && existing
                .message
                .blocks
                .iter()
                .all(|block| partial_recovery_block_matches_close(block, &closing.doc_id));
        if !header_matches {
            return Err(MessageKeyConflict::new(
                &message_key,
                "partial publication replay changed its exact header",
            )
            .into());
        }
        if let Some(factory) = header_factory {
            let proposed = factory(&closing.doc_id)?;
            if proposed != existing.message {
                return Err(MessageKeyConflict::new(
                    &message_key,
                    "partial publication replay changed its header candidate",
                )
                .into());
            }
        }
        crate::session::load_canonical_message_in_txn(
            txn,
            &existing.doc_id,
            &prepared.node_did,
            prepared.requester_did.as_deref(),
        )
        .await?;
        return Ok((
            Some(existing.doc_id.clone()),
            Some(SessionChildTarget::message(&existing.doc_id)),
        ));
    }
    if !matching.is_empty() {
        return Err(MessageKeyConflict::new(
            &message_key,
            "partial publication identity is ambiguous",
        )
        .into());
    }
    if replay {
        let Some(SourceClose::Closed { segments, .. }) = closing.segment.close.as_ref() else {
            anyhow::bail!("partial replay has no Partial closure")
        };
        let bounded = records
            .iter()
            .filter(|row| {
                row.doc_id == closing.doc_id
                    || row
                        .segment
                        .ordinal
                        .is_some_and(|ordinal| ordinal < *segments)
            })
            .map(|row| ObservedSegment {
                doc_id: &row.doc_id,
                segment: &row.segment,
            })
            .collect::<Vec<_>>();
        let retained = retained_partial_blocks(
            &bounded,
            &prepared.request_doc_id,
            &prepared.source,
            &prepared.writer,
            closing,
        )?;
        anyhow::ensure!(
            retained.is_empty(),
            "partial close replay is missing its committed publication header"
        );
        return Ok((None, None));
    }
    let observations = records
        .iter()
        .chain((!records.iter().any(|row| row.doc_id == closing.doc_id)).then_some(closing))
        .map(|row| ObservedSegment {
            doc_id: &row.doc_id,
            segment: &row.segment,
        })
        .collect::<Vec<_>>();
    let blocks = retained_partial_blocks(
        &observations,
        &prepared.request_doc_id,
        &prepared.source,
        &prepared.writer,
        closing,
    )?;
    if blocks.is_empty() {
        return Ok((None, None));
    }
    let sequence = crate::request::lifecycle::queue::next_append_sequence_in_transaction(
        txn,
        &prepared.node_did,
        &prepared.session_id,
    )
    .await?;
    let derived = TranscriptMessage {
        native_request_id: None,
        message_key,
        session_id: prepared.session_id.clone(),
        node_did: prepared.node_did.clone(),
        requester_did: prepared.requester_did.clone(),
        request_doc_id: Some(prepared.request_doc_id.clone()),
        publication: MessagePublication::RequestRecovery {
            execution_generation: generation.to_owned(),
        },
        outcome: OutputOutcome::Partial,
        sequence,
        role: MessageRole::Assistant,
        native_id: None,
        blocks,
        created_at: now.to_rfc3339(),
    };
    let message = if let Some(factory) = header_factory {
        let proposed = factory(&closing.doc_id)?;
        anyhow::ensure!(
            proposed == derived,
            "partial publication header candidate disagrees with canonical presentation"
        );
        proposed
    } else {
        derived
    };
    let (variables, session_doc_id, inline_linked) =
        transcript_message_inline_bound_variables(txn, &message).await?;
    let response = txn
        .execute_with_variables(CREATE_AGENT_MESSAGE_MUTATION, &variables)
        .await?;
    let message_doc_id = created_doc_id(&response, "AgentMessage")?;
    let deferred = stage_inline_session_child_in_txn(
        txn,
        SessionChildCollection::AgentMessage,
        &message_doc_id,
        &session_doc_id,
        inline_linked,
    )
    .await?;
    crate::session::load_canonical_message_in_txn(
        txn,
        &message_doc_id,
        &prepared.node_did,
        prepared.requester_did.as_deref(),
    )
    .await?;
    Ok((Some(message_doc_id), deferred))
}
