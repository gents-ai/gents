use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use gents_protocol::output::reconstruction::ObservedSegment;
use gents_protocol::output::recovery::plan_recovery_prefix;
use gents_protocol::output::{
    MessagePublication, MessageRole, OutputOutcome, OutputSegment, OutputSource, OutputWriter,
    SourceClose, TerminalOutput, TranscriptMessage,
};
use gents_protocol::rendered_request::CaptureOrderKey;
use gents_protocol::request_admission::RequestPurpose;
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_protocol::row::AgentRequestRow;

use crate::session;
use gents_protocol::output::rows::{
    OutputSegmentRow, TranscriptMessageRow, CREATE_AGENT_MESSAGE_MUTATION,
    CREATE_AGENT_OUTPUT_SEGMENT_MUTATION,
};
use gents_store::config_client::session_children::{
    output_segment_bound_variables, transcript_message_bound_variables,
};
use gents_store::config_client::{ConfigAccess, ConfigApplyTxn, IdempotentTransactionRetry};
use gents_store::graphql::response_has_documents;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryResult {
    Won { published: usize },
    Lost,
}

#[cfg(any(test, feature = "test-fixtures"))]
#[derive(Debug, Clone)]
pub enum RecoverySelectionChoice {
    NoMessage,
    MessageKey(String),
}

#[derive(Debug, thiserror::Error)]
#[error("recovery terminal selection is not an exact reconstructable owned assistant header")]
pub struct RecoverySelectionRejected;

use gents_store::graphql::created_doc_id;

pub(in crate::request::lifecycle) async fn request_segments(
    txn: &ConfigApplyTxn<'_>,
    request_doc_id: &str,
    agent: &str,
    session_id: &str,
    requester: Option<&str>,
) -> Result<Vec<OutputSegmentRow>> {
    let value = txn
        .execute_local_response(
            &gents_protocol::output::rows::filed_request_output_segments_query(
                gents_protocol::output::rows::RequestOutputScope {
                    node_did: agent,
                    session_id,
                    request_doc_id,
                },
            ),
        )
        .await?;
    let rows = value
        .data
        .as_ref()
        .and_then(|data| data.get("AgentOutputSegment"))
        .and_then(serde_json::Value::as_array)
        .context("AgentOutputSegment query omitted rows")?;
    gents_protocol::output::rows::decode_scoped_request_output_segments(
        rows,
        agent,
        Some(session_id),
        requester,
    )
    .map_err(anyhow::Error::from)
}

async fn validate_selection(
    reader: &mut session::TxnCanonicalReader<'_, '_>,
    headers: &[TranscriptMessageRow],
    row: &AgentRequestRow,
    selection: &TerminalOutput,
) -> Result<Option<String>> {
    if row
        .purpose
        .context("recovery request purpose missing")?
        .is_auxiliary()
    {
        anyhow::ensure!(
            matches!(selection, TerminalOutput::NoMessage) && headers.is_empty(),
            "auxiliary recovery requires NoMessage and no transcript headers"
        );
        return Ok(None);
    }
    let eligible = |header: &&TranscriptMessageRow| {
        header.message.role == MessageRole::Assistant
            && matches!(
                header.message.publication,
                MessagePublication::RequestExecution { .. }
                    | MessagePublication::RequestRecovery { .. }
            )
    };
    match selection {
        TerminalOutput::NoMessage => {
            for header in headers.iter().filter(eligible) {
                match reader.load_message(&header.doc_id).await {
                    Ok(_) => return Err(RecoverySelectionRejected.into()),
                    Err(error)
                        if gents_protocol::output::ReconstructionError::in_chain(
                            error.as_ref(),
                        )
                        .is_some() => {}
                    Err(error) => return Err(error),
                }
            }
        }
        TerminalOutput::Message { message_doc_id } => {
            let matching = headers
                .iter()
                .filter(eligible)
                .filter(|header| &header.doc_id == message_doc_id)
                .collect::<Vec<_>>();
            let [header] = matching.as_slice() else {
                return Err(RecoverySelectionRejected.into());
            };
            let (_, message) = reader.load_message(&header.doc_id).await?;
            return Ok(session::visible_reply_preview(&message));
        }
    }
    Ok(None)
}

async fn ensure_auxiliary_has_no_tools(
    txn: &ConfigApplyTxn<'_>,
    request: &AgentRequestRow,
    request_doc_id: &str,
) -> Result<()> {
    use gents_protocol::document_query::{
        fields::agent_tool_call as fields, filed_under_session, Filter, Query, Selection,
    };
    let node_did = request.node_did.as_deref();
    let session_id = request.session_id.as_deref();
    let rendered = Query::select(Selection::doc_id())
        .filter(Filter::eq(fields::REQUEST_DOC_ID, request_doc_id))
        .filter(filed_under_session(
            node_did.context("missing request agent")?,
            session_id.context("missing request session")?,
        ))
        .limit(1)
        .render();
    let response = txn.run_local_response(&rendered).await?;
    let rows = response
        .data
        .as_ref()
        .and_then(|data| data.get("AgentToolCall"))
        .and_then(serde_json::Value::as_array)
        .context("auxiliary recovery tool query omitted rows")?;
    anyhow::ensure!(
        rows.is_empty(),
        "auxiliary recovery found a tool lifecycle row"
    );
    Ok(())
}

#[cfg(any(test, feature = "test-fixtures"))]
fn selection_from_choice(
    headers: &[TranscriptMessageRow],
    choice: &RecoverySelectionChoice,
) -> Result<TerminalOutput> {
    match choice {
        RecoverySelectionChoice::NoMessage => Ok(TerminalOutput::NoMessage),
        RecoverySelectionChoice::MessageKey(key) => {
            let matching = headers
                .iter()
                .filter(|header| {
                    header.message.message_key == *key
                        && header.message.role == MessageRole::Assistant
                        && matches!(
                            header.message.publication,
                            MessagePublication::RequestExecution { .. }
                                | MessagePublication::RequestRecovery { .. }
                        )
                })
                .collect::<Vec<_>>();
            let [header] = matching.as_slice() else {
                return Err(RecoverySelectionRejected.into());
            };
            Ok(TerminalOutput::Message {
                message_doc_id: header.doc_id.clone(),
            })
        }
    }
}

/// The facts a recovery attempt commits under: the generation it installs,
/// the time it observes, and, from the conformance adapter, the terminal
/// selection and outcome it must reproduce.
pub struct RecoveryFacts {
    pub fresh_generation: String,
    pub observed_now: DateTime<Utc>,
    #[cfg(any(test, feature = "test-fixtures"))]
    pub selection_choice: Option<RecoverySelectionChoice>,
    pub expected_outcome: Option<RequestLifecycleState>,
}

pub(super) async fn recover_expired_generation_at(
    access: &ConfigAccess,
    observed: &AgentRequestRow,
    expected_generation: &str,
    expected_expiry: &str,
    observed_now: DateTime<Utc>,
) -> Result<RecoveryResult> {
    recover_expired_generation_with_access_and_facts(
        access,
        observed,
        expected_generation,
        expected_expiry,
        RecoveryFacts {
            fresh_generation: uuid::Uuid::new_v4().to_string(),
            observed_now,
            #[cfg(any(test, feature = "test-fixtures"))]
            selection_choice: None,
            expected_outcome: None,
        },
    )
    .await
}

#[cfg(any(test, feature = "test-fixtures"))]
pub async fn recover_expired_generation_with_access_for_test(
    access: &ConfigAccess,
    observed: &AgentRequestRow,
    expected_generation: &str,
    expected_expiry: &str,
    facts: RecoveryFacts,
) -> Result<RecoveryResult> {
    recover_expired_generation_with_access_and_facts(
        access,
        observed,
        expected_generation,
        expected_expiry,
        facts,
    )
    .await
}

async fn recover_expired_generation_with_access_and_facts(
    access: &ConfigAccess,
    observed: &AgentRequestRow,
    expected_generation: &str,
    expected_expiry: &str,
    facts: RecoveryFacts,
) -> Result<RecoveryResult> {
    let RecoveryFacts {
        fresh_generation,
        observed_now,
        #[cfg(any(test, feature = "test-fixtures"))]
        selection_choice,
        expected_outcome,
    } = facts;
    let request_doc_id = observed
        .doc_id
        .as_deref()
        .context("missing request document")?
        .to_owned();
    let actor = identity::Did::new(
        observed
            .agent_did
            .clone()
            .context("request is missing agent DID")?,
    )?;
    let node_did = observed
        .node_did
        .as_deref()
        .context("request is missing node DID")?
        .to_owned();
    let session_id = observed
        .session_id
        .as_deref()
        .context("request is missing session ID")?
        .to_owned();
    anyhow::ensure!(
        access.actor_did().as_deref() == Some(actor.as_str()),
        "recovery access actor mismatch"
    );
    let (result, targets) = access
        .transact_idempotent(
            IdempotentTransactionRetry::Standard,
            "lifecycle.recover_expired_generation",
            move |txn| {
                let request_doc_id = request_doc_id.clone();
                let fresh_generation = fresh_generation.clone();
                #[cfg(any(test, feature = "test-fixtures"))]
                let selection_choice = selection_choice.clone();
                Box::pin(async move {
                    let rendered = {
                        use gents_protocol::document_query::{
                            fields::agent_request as fields, Filter, Query, Selection,
                        };
                        Query::select(
                            Selection::doc_id()
                                .field(fields::REQUEST_ID)
                                .field(fields::PURPOSE)
                                .field(fields::NODE_DID)
                                .field(fields::REQUESTER_DID)
                                .field(fields::SESSION_ID)
                                .field(fields::WORKSPACE_ID)
                                .field(fields::WORKSPACE_OWNER_NODE_DID)
                                .field(fields::LIFECYCLE_STATE)
                                .field(fields::INTERRUPT_GENERATION)
                                .field(fields::EXECUTION_GENERATION)
                                .field(fields::EXECUTION_LEASE_EXPIRES_AT)
                                .field(fields::TERMINAL_OUTPUT),
                        )
                        .filter(Filter::eq(fields::DOC_ID, request_doc_id.as_str()))
                        .limit(1)
                        .render()
                    };
                    let value = txn.run_local_response(&rendered).await?;
                    let row =
                        gents_store::graphql::first_row::<AgentRequestRow>(&value, "AgentRequest")?
                            .context("execution request disappeared")?;
                    let purpose = row.purpose.context("recovery request purpose missing")?;
                    let is_auxiliary = purpose.is_auxiliary();
                    let state = row.lifecycle_state.context("missing request lifecycle")?;
                    if let Some(terminal_output) = row.terminal_output.as_ref().filter(|_| {
                        state.is_terminal()
                            && row.execution_generation.as_deref()
                                == Some(fresh_generation.as_str())
                    }) {
                        if expected_outcome.is_some_and(|expected| state != expected) {
                            return Err(RecoverySelectionRejected.into());
                        }
                        let headers = session::load_request_headers_in_txn(
                            txn,
                            row.session_id
                                .as_deref()
                                .context("missing request session")?,
                            row.node_did.as_deref().context("missing request agent")?,
                            row.requester_did.as_deref(),
                            &request_doc_id,
                        )
                        .await?;
                        if is_auxiliary {
                            ensure_auxiliary_has_no_tools(txn, &row, &request_doc_id).await?;
                            let writer = OutputWriter::RequestExecution {
                                execution_generation: expected_generation.to_owned(),
                            };
                            let segments = request_segments(
                                txn,
                                &request_doc_id,
                                row.node_did.as_deref().context("missing request agent")?,
                                row.session_id
                                    .as_deref()
                                    .context("missing request session")?,
                                row.requester_did.as_deref(),
                            )
                            .await?;
                            for record in segments
                                .iter()
                                .filter(|record| record.segment.writer == writer)
                            {
                                crate::request::streaming::canonical::validate_source_purpose(
                                    purpose,
                                    &record.segment.source,
                                )?;
                            }
                            super::execution_lease::validate_auxiliary_sources_decided(
                                &request_doc_id,
                                &segments,
                                purpose,
                            )?;
                        }
                        let mut replay_targets = Vec::new();
                        let mut published = 0usize;
                        for header in &headers {
                            if matches!(
                                &header.message.publication,
                                MessagePublication::RequestRecovery { execution_generation }
                                    if execution_generation == &fresh_generation
                            ) {
                                published += 1;
                                replay_targets.push(
                                    gents_store::config_client::session_children::SessionChildTarget::message(
                                        &header.doc_id,
                                    ),
                                );
                                for reference in header.message.payload_references() {
                                    replay_targets.push(
                                        gents_store::config_client::session_children::SessionChildTarget::output_segment(
                                            &reference.close_doc_id,
                                        ),
                                    );
                                }
                            }
                        }
                        let agent = row.node_did.as_deref().context("missing request agent")?;
                        let mut reader = session::TxnCanonicalReader::new(
                            txn,
                            agent,
                            row.requester_did.as_deref(),
                        );
                        reader.observe_headers(&headers);
                        let _ = validate_selection(&mut reader, &headers, &row, terminal_output)
                            .await?;
                        #[cfg(any(test, feature = "test-fixtures"))]
                        if let Some(choice) = &selection_choice {
                            let expected = selection_from_choice(&headers, choice)?;
                            if row.terminal_output.as_ref() != Some(&expected) {
                                return Err(RecoverySelectionRejected.into());
                            }
                        }
                        return Ok((RecoveryResult::Won { published }, replay_targets));
                    }
                    if !matches!(
                        state,
                        RequestLifecycleState::Claimed | RequestLifecycleState::Processing
                    ) || row.execution_generation.as_deref() != Some(expected_generation)
                        || row.execution_lease_expires_at.as_deref() != Some(expected_expiry)
                        || row.terminal_output.is_some()
                    {
                        return Ok((RecoveryResult::Lost, Vec::new()));
                    }
                    let deadline = DateTime::parse_from_rfc3339(expected_expiry)?;
                    if deadline > observed_now {
                        return Ok((RecoveryResult::Lost, Vec::new()));
                    }
                    let agent = row.node_did.as_deref().context("missing request agent")?;
                    let session_id = row
                        .session_id
                        .as_deref()
                        .context("missing request session")?;
                    let writer = OutputWriter::RequestExecution {
                        execution_generation: expected_generation.to_owned(),
                    };
                    let mut segments = request_segments(
                        txn,
                        &request_doc_id,
                        agent,
                        session_id,
                        row.requester_did.as_deref(),
                    )
                    .await?;
                    let existing_headers = session::load_request_headers_in_txn(
                        txn,
                        session_id,
                        agent,
                        row.requester_did.as_deref(),
                        &request_doc_id,
                    )
                    .await?;
                    if is_auxiliary {
                        anyhow::ensure!(
                            existing_headers.is_empty(),
                            "auxiliary recovery found a transcript header"
                        );
                        ensure_auxiliary_has_no_tools(txn, &row, &request_doc_id).await?;
                    }
                    let referenced = existing_headers
                        .iter()
                        .flat_map(|header| header.message.payload_references())
                        .map(|reference| reference.close_doc_id.as_str())
                        .collect::<BTreeSet<_>>();
                    let mut sources = BTreeMap::<CaptureOrderKey, OutputSource>::new();
                    for record in &segments {
                        if record.segment.writer == writer {
                            if let OutputSource::ProviderTurn {
                                scope,
                                turn_index,
                                attempt,
                            } = &record.segment.source
                            {
                                sources.insert(
                                    CaptureOrderKey {
                                        scope: *scope,
                                        turn_index: i64::from(*turn_index),
                                        attempt: i64::from(*attempt),
                                    },
                                    record.segment.source.clone(),
                                );
                            }
                        }
                    }
                    let mut sequence = if is_auxiliary {
                        None
                    } else {
                        Some(
                            super::queue::next_append_sequence_in_transaction(
                                txn, agent, session_id,
                            )
                            .await?,
                        )
                    };
                    let timestamp = observed_now.to_rfc3339();
                    let mut published = Vec::<TranscriptMessageRow>::new();
                    let mut created_targets = Vec::new();
                    for source in sources.into_values() {
                        if is_auxiliary {
                            crate::request::streaming::canonical::validate_source_purpose(
                                purpose, &source,
                            )?;
                        } else if crate::request::streaming::canonical::validate_source_purpose(
                            RequestPurpose::Normal,
                            &source,
                        )
                        .is_err()
                        {
                            continue;
                        }
                        let closures = segments
                            .iter()
                            .filter(|record| {
                                record.segment.source == source && record.segment.close.is_some()
                            })
                            .collect::<Vec<_>>();
                        let observations = segments
                            .iter()
                            .map(|record| ObservedSegment {
                                doc_id: &record.doc_id,
                                segment: &record.segment,
                            })
                            .collect::<Vec<_>>();
                        let blocks = match closures.as_slice() {
                            [] => {
                                let plan = plan_recovery_prefix(
                                    &observations,
                                    &request_doc_id,
                                    &source,
                                    &writer,
                                )?;
                                let exemplar = segments
                                    .iter()
                                    .find(|record| record.segment.source == source)
                                    .context("source disappeared")?;
                                let closing = OutputSegment {
                                    node_did: exemplar.segment.node_did.clone(),
                                    requester_did: exemplar.segment.requester_did.clone(),
                                    session_id: exemplar.segment.session_id.clone(),
                                    request_doc_id: request_doc_id.clone(),
                                    source: source.clone(),
                                    writer: writer.clone(),
                                    ordinal: None,
                                    runs: Vec::new(),
                                    stream_bytes_after: None,
                                    payload: String::new(),
                                    close: Some(plan.close.clone()),
                                    created_at: timestamp.clone(),
                                };
                                let response = txn
                                    .execute_with_variables(
                                        CREATE_AGENT_OUTPUT_SEGMENT_MUTATION,
                                        &output_segment_bound_variables(txn, &closing).await?,
                                    )
                                    .await?;
                                let id = created_doc_id(&response, "AgentOutputSegment")?;
                                created_targets.push(
                                    gents_store::config_client::session_children::SessionChildTarget::output_segment(
                                        &id,
                                    ),
                                );
                                let blocks = plan.retained_blocks(&id)?;
                                segments.push(OutputSegmentRow {
                                    doc_id: id.clone(),
                                    segment: closing,
                                });
                                blocks
                            }
                            [closing] if is_auxiliary => {
                                anyhow::ensure!(
                                    closing.segment.writer == writer,
                                    "auxiliary recovery closure belongs to another generation"
                                );
                                Vec::new()
                            }
                            [closing]
                                if closing.segment.writer == writer
                                    && matches!(
                                        closing.segment.close,
                                        Some(SourceClose::Closed {
                                            outcome: OutputOutcome::Partial,
                                            ..
                                        })
                                    )
                                    && !referenced.contains(closing.doc_id.as_str()) =>
                            {
                                crate::request::streaming::canonical::retained_partial_blocks(
                                    &observations,
                                    &request_doc_id,
                                    &source,
                                    &writer,
                                    closing,
                                )?
                            }
                            [_] => continue,
                            _ => continue,
                        };
                        if is_auxiliary {
                            anyhow::ensure!(
                                blocks.is_empty(),
                                "auxiliary recovery planned a public header"
                            );
                            continue;
                        }
                        if blocks.is_empty() {
                            continue;
                        }
                        let next_sequence = sequence
                            .as_mut()
                            .context("normal recovery has no sequence")?;
                        let message = TranscriptMessage {
                            message_key: crate::request::streaming::canonical::partial_message_key(
                                &request_doc_id,
                                &source,
                            )?,
                            session_id: session_id.to_owned(),
                            node_did: agent.to_owned(),
                            requester_did: row.requester_did.clone(),
                            request_doc_id: Some(request_doc_id.clone()),
                            publication: MessagePublication::RequestRecovery {
                                execution_generation: fresh_generation.clone(),
                            },
                            outcome: OutputOutcome::Partial,
                            sequence: *next_sequence,
                            role: MessageRole::Assistant,
                            native_id: None,
                            native_request_id: None,
                            blocks,
                            created_at: timestamp.clone(),
                        };
                        *next_sequence = next_sequence
                            .checked_add(1)
                            .context("recovery transcript sequence overflow")?;
                        let response = txn
                            .execute_with_variables(
                                CREATE_AGENT_MESSAGE_MUTATION,
                                &transcript_message_bound_variables(txn, &message).await?,
                            )
                            .await?;
                        let doc_id = created_doc_id(&response, "AgentMessage")?;
                        created_targets.push(
                            gents_store::config_client::session_children::SessionChildTarget::message(
                                &doc_id,
                            ),
                        );
                        published.push(TranscriptMessageRow { doc_id, message });
                    }
                    if is_auxiliary {
                        for record in segments
                            .iter()
                            .filter(|record| record.segment.writer == writer)
                        {
                            crate::request::streaming::canonical::validate_source_purpose(
                                purpose,
                                &record.segment.source,
                            )?;
                        }
                        super::execution_lease::validate_auxiliary_sources_decided(
                            &request_doc_id,
                            &segments,
                            purpose,
                        )?;
                    }
                    let read = existing_headers.len();
                    let mut headers = existing_headers;
                    headers.extend(published.iter().cloned());
                    let mut reader =
                        session::TxnCanonicalReader::new(txn, agent, row.requester_did.as_deref());
                    reader.observe_headers(&headers[..read]);
                    for header in &published {
                        reader.load_message(&header.doc_id).await?;
                    }
                    if !is_auxiliary {
                        super::terminal_tools::account_tools_in_txn(
                            txn,
                            &mut reader,
                            &row,
                            &headers,
                            expected_generation,
                            false,
                            &timestamp,
                        )
                        .await?;
                    }
                    let mut selected = published.last().map(|header| header.doc_id.clone());
                    if selected.is_none() {
                        match super::execution_lease::latest_reconstructable_owned_assistant_in_txn(
                            &mut reader,
                            &headers,
                        )
                        .await?
                        {
                            super::execution_lease::LatestReconstructableOwnedAssistant::Found(
                                doc_id,
                            ) => {
                                selected = Some(doc_id);
                            }
                            super::execution_lease::LatestReconstructableOwnedAssistant::None => {}
                            super::execution_lease::LatestReconstructableOwnedAssistant::AmbiguousSequence => {
                                return Err(RecoverySelectionRejected.into());
                            }
                        }
                    }
                    let selection = if let Some(message_doc_id) = selected {
                        TerminalOutput::Message { message_doc_id }
                    } else {
                        TerminalOutput::NoMessage
                    };
                    let selection = if is_auxiliary {
                        #[cfg(any(test, feature = "test-fixtures"))]
                        anyhow::ensure!(
                            selection_choice.as_ref().is_none_or(|choice| matches!(
                                choice,
                                RecoverySelectionChoice::NoMessage
                            )),
                            "auxiliary recovery cannot select a transcript header"
                        );
                        anyhow::ensure!(
                            matches!(selection, TerminalOutput::NoMessage),
                            "auxiliary recovery selected a transcript header"
                        );
                        TerminalOutput::NoMessage
                    } else {
                        #[cfg(any(test, feature = "test-fixtures"))]
                        let selection = match &selection_choice {
                            None => selection,
                            Some(choice) => selection_from_choice(&headers, choice)?,
                        };
                        selection
                    };
                    let reply_preview =
                        validate_selection(&mut reader, &headers, &row, &selection).await?;
                    let target_state = recovered_request_state(
                        crate::request::interrupt::row_interrupted_in_txn(txn, &row).await?,
                    );
                    if expected_outcome.is_some_and(|expected| target_state != expected) {
                        return Err(RecoverySelectionRejected.into());
                    }
                    let transition = state.transition_to(target_state)?;
                    let response = {
                        use gents_protocol::document_query::{
                            fields::agent_request as fields, Filter, Input, Selection, Update,
                        };
                        let filter = Filter::eq(fields::DOC_ID, request_doc_id.as_str())
                            .and(Filter::eq(
                                fields::LIFECYCLE_STATE,
                                transition.from().as_str(),
                            ))
                            .and(Filter::eq(
                                fields::EXECUTION_GENERATION,
                                expected_generation,
                            ))
                            .and(Filter::eq(
                                fields::EXECUTION_LEASE_EXPIRES_AT,
                                expected_expiry,
                            ));
                        let input = Input::new()
                            .set(fields::LIFECYCLE_STATE, transition.to().as_str())
                            .set(fields::EXECUTION_GENERATION, fresh_generation.as_str())
                            .set(fields::EXECUTION_LEASE_EXPIRES_AT, timestamp.as_str())
                            .set(fields::FAILURE_REASON, "execution lease expired")
                            .set(fields::TERMINALIZED_AT, timestamp.as_str())
                            .set(fields::TERMINAL_REDRIVE_ATTEMPTS, 0_i64)
                            .set(fields::TERMINAL_OUTPUT, serde_json::to_value(&selection)?);
                        let rendered = Update::matching(filter, input)
                            .returning(Selection::doc_id())
                            .render();
                        txn.run(&rendered).await?
                    };
                    if !response
                        .get("data")
                        .and_then(|data| data.get("update_AgentRequest"))
                        .is_some_and(response_has_documents)
                    {
                        anyhow::bail!("expired-generation recovery lost request CAS");
                    }
                    crate::request::workspace_binding::release_optional_writer_binding_in_txn(
                        txn,
                        &request_doc_id,
                        &row.request_id,
                        row.workspace_id.as_deref(),
                        row.workspace_owner_node_did.as_deref(),
                    )
                    .await?;
                    crate::request::hooks::points::request_terminal(
                        txn,
                        agent, &request_doc_id,
                        &row.request_id,
                        target_state,
                        "execution lease expired",
                        &timestamp,
                    )
                    .await?;
                    if !is_auxiliary {
                        session::refresh_session_request_observation_in_txn(
                            txn,
                            agent,
                            row.requester_did.as_deref(),
                            session_id,
                            session::SessionRequestRefresh {
                                request_doc_id: &request_doc_id,
                                request_id: &row.request_id,
                                reply_preview: Some(reply_preview.as_deref()),
                            },
                            &timestamp,
                        )
                        .await?;
                    }
                    Ok((
                        RecoveryResult::Won {
                            published: published.len(),
                        },
                        created_targets,
                    ))
                })
            },
        )
        .await?;
    gents_store::config_client::session_children::publish_session_children_with_access(
        access,
        &node_did,
        &actor,
        &session_id,
        &targets,
    )
    .await?;
    Ok(result)
}

/// Lean `Recovery.recoveredRequestState`.
fn recovered_request_state(interrupt_requested: bool) -> RequestLifecycleState {
    if interrupt_requested {
        RequestLifecycleState::Interrupted
    } else {
        RequestLifecycleState::Failed
    }
}

#[cfg(test)]
mod tests {
    use super::recovered_request_state;

    #[test]
    fn recovered_request_state_replays_the_lean_owner() {
        gents_lean_vocab::families::recovery_recovered_request_state::replay::<String>(|input| {
            recovered_request_state(input.interrupt_requested)
                .as_str()
                .to_owned()
        });
    }
}
