use super::*;
use gents_observe::client_projection::canonical_output::{
    project_canonical_live, CanonicalMessageProjection, LiveEvidence, LiveReadScope, LiveStream,
};

#[cfg(test)]
#[path = "request_handoff_tests.rs"]
mod request_handoff_tests;

fn executed_inference(request: &AgentRequestRow) -> Option<crate::types::ExecutedInferenceView> {
    request.doc_id.as_deref().filter(|id| !id.is_empty())?;
    let model = request
        .executed_model_name
        .as_ref()
        .filter(|name| !name.trim().is_empty())?;
    Some(crate::types::ExecutedInferenceView {
        model_name: model.clone(),
        reasoning_effort: request.executed_reasoning_effort.clone(),
        service_tier: request.executed_service_tier.clone(),
    })
}

fn request_turn(request: &AgentRequestRow) -> Option<crate::types::RequestTurnView> {
    Some(crate::types::RequestTurnView {
        request_doc_id: request.doc_id.clone()?,
        executed_inference: executed_inference(request),
        request_id: request.request_id.clone(),
        settled: request
            .lifecycle_state
            .map(gents_protocol::request_lifecycle::RequestLifecycleState::is_terminal),
    })
}

fn project_message_with_dependencies(
    row: &gents_protocol::output::rows::TranscriptMessageRow,
    observed_messages: &[gents_protocol::output::origin::ObservedMessage<'_>],
    output_segments: &[gents_protocol::output::rows::OutputSegmentRow],
    denied_headers: &[String],
    denied_segments: &[String],
    dependency_denials: &[gents_protocol::output::reconstruction::DependencyDenial],
) -> gents_observe::client_projection::canonical_output::CanonicalMessageProjection {
    use gents_observe::client_projection::canonical_output::{
        project_canonical_message, resolves_from_fork_copies, CanonicalMessageProjection,
    };
    let origin = gents_protocol::output::origin::resolve_origin(
        observed_messages,
        denied_headers,
        &row.doc_id,
        &row.message.node_did,
        row.message.requester_did.as_deref(),
    );
    if resolves_from_fork_copies(row, output_segments) {
        // The copies are the content; a visible origin is provenance and must
        // still agree with the fork, while an unseen one is not consulted.
        return match origin {
            Ok(_)
            | Err(
                gents_protocol::output::origin::OriginError::Denied { .. }
                | gents_protocol::output::origin::OriginError::Unavailable { .. },
            ) => {
                project_canonical_message(row, output_segments, denied_segments, dependency_denials)
            }
            Err(error) => CanonicalMessageProjection::Invalid(
                gents_protocol::output::ReconstructionError::InvalidStructure {
                    detail: error.to_string(),
                },
            ),
        };
    }
    match origin {
        Ok(origin) => match project_canonical_message(
            &gents_protocol::output::rows::TranscriptMessageRow {
                doc_id: origin.doc_id.to_string(),
                message: origin.message.clone(),
            },
            output_segments,
            denied_segments,
            dependency_denials,
        ) {
            CanonicalMessageProjection::Ready(_) => {
                project_canonical_message(row, output_segments, denied_segments, dependency_denials)
            }
            other => other,
        },
        Err(gents_protocol::output::origin::OriginError::Denied { doc_id }) => {
            CanonicalMessageProjection::Denied { doc_id }
        }
        Err(error) if error.is_incomplete() => CanonicalMessageProjection::Loading(
            gents_protocol::output::ReconstructionError::UnresolvedClose {
                close_doc_id: row.doc_id.clone(),
            },
        ),
        Err(error) => CanonicalMessageProjection::Invalid(
            gents_protocol::output::ReconstructionError::InvalidStructure {
                detail: error.to_string(),
            },
        ),
    }
}

/// Tool payloads are native message blocks reconstructed from canonical output
/// segments, joined by AgentToolCall's physical `_docID`, never a logical tool
/// key or provider-native id.
fn canonical_tool_payload(
    tool: &AgentToolCallRow,
    messages: &[&gents_protocol::output::rows::TranscriptMessageRow],
    observed_messages: &[gents_protocol::output::origin::ObservedMessage<'_>],
    output_segments: &[gents_protocol::output::rows::OutputSegmentRow],
    denied_headers: &[String],
    denied_segments: &[String],
    dependency_denials: &[gents_protocol::output::reconstruction::DependencyDenial],
) -> (Option<String>, Option<String>, MessageReconstructionView) {
    use gents_protocol::output::reconstruction::{
        reconstruct_presented_payload, reconstruct_stream, ObservedSegment,
    };
    use gents_protocol::output::{MessageBlock, ReconstructionError, ToolResultPart};

    let ready = || MessageReconstructionView {
        state: ReconstructionState::Ready,
        error: None,
        denied_dependency_doc_id: None,
    };
    let failed = |error: ReconstructionError| match error {
        ReconstructionError::AccessDenied { doc_id } => MessageReconstructionView {
            state: ReconstructionState::Denied,
            error: None,
            denied_dependency_doc_id: Some(doc_id),
        },
        error if error.is_incomplete() => MessageReconstructionView {
            state: ReconstructionState::Loading,
            error: Some(error.to_string()),
            denied_dependency_doc_id: None,
        },
        error => MessageReconstructionView {
            state: ReconstructionState::Invalid,
            error: Some(error.to_string()),
            denied_dependency_doc_id: None,
        },
    };
    let (Some(tool_doc_id), Some(node_did), Some(request_doc_id)) = (
        tool.doc_id.as_deref(),
        tool.node_did.as_deref(),
        tool.request_doc_id.as_deref(),
    ) else {
        return (
            None,
            None,
            failed(ReconstructionError::InvalidStructure {
                detail: "tool payload has no exact physical owner".to_string(),
            }),
        );
    };
    let observed = output_segments
        .iter()
        .map(|row| ObservedSegment {
            doc_id: &row.doc_id,
            segment: &row.segment,
        })
        .collect::<Vec<_>>();
    let mut arguments = None;
    let mut result = None;
    let mut found_call = false;
    for header in messages {
        if header.message.node_did != node_did
            || header.message.requester_did != tool.requester_did
            || tool.session_id.as_deref() != Some(header.message.session_id.as_str())
            || header.message.request_doc_id.as_deref() != Some(request_doc_id)
        {
            continue;
        }
        let matches_tool = header.message.blocks.iter().any(|block| match block {
            MessageBlock::ToolCall {
                tool_call_doc_id, ..
            }
            | MessageBlock::ToolResult {
                tool_call_doc_id, ..
            } => tool_call_doc_id == tool_doc_id,
            _ => false,
        });
        if !matches_tool {
            continue;
        }
        match project_message_with_dependencies(
            header,
            observed_messages,
            output_segments,
            denied_headers,
            denied_segments,
            dependency_denials,
        ) {
            CanonicalMessageProjection::Ready(_) => {}
            CanonicalMessageProjection::Loading(error)
            | CanonicalMessageProjection::Invalid(error) => return (None, None, failed(error)),
            CanonicalMessageProjection::Denied { doc_id } => {
                return (
                    None,
                    None,
                    failed(ReconstructionError::AccessDenied { doc_id }),
                );
            }
        }
        for block in &header.message.blocks {
            match block {
                MessageBlock::ToolCall {
                    tool_call_doc_id,
                    arguments: reference,
                    ..
                } if tool_call_doc_id == tool_doc_id => {
                    found_call = true;
                    let stream = match reconstruct_stream(
                        &observed,
                        denied_segments,
                        dependency_denials,
                        reference,
                    ) {
                        Ok(stream) => stream,
                        Err(error) => return (None, None, failed(error)),
                    };
                    arguments = Some(stream.text);
                }
                MessageBlock::ToolResult {
                    tool_call_doc_id,
                    parts,
                    ..
                } if tool_call_doc_id == tool_doc_id => {
                    let text = parts
                        .iter()
                        .filter_map(|part| match part {
                            ToolResultPart::Text { text } => Some(reconstruct_presented_payload(
                                &observed,
                                denied_segments,
                                dependency_denials,
                                text,
                            )),
                            ToolResultPart::Media(_) => None,
                        })
                        .collect::<Result<Vec<_>, _>>();
                    let text = match text {
                        Ok(text) => text,
                        Err(error) => return (None, None, failed(error)),
                    };
                    result = Some(text.join("\n"));
                }
                _ => {}
            }
        }
    }
    if tool.spawned_by_tool_call_doc_id.is_some() || tool.plugin_parent_tool_call_doc_id.is_some() {
        return match gents_observe::client_projection::canonical_output::terminal_tool_output(
            tool,
            output_segments,
            denied_segments,
            dependency_denials,
        ) {
            Ok(output) => (arguments, output, ready()),
            Err(error) => (None, None, failed(error)),
        };
    }
    if !found_call {
        return (
            None,
            None,
            MessageReconstructionView {
                state: ReconstructionState::Loading,
                error: Some("waiting for canonical tool-call header".to_string()),
                denied_dependency_doc_id: None,
            },
        );
    }
    (arguments, result, ready())
}

/// Live inspection uses the native tool-display limit; canonical segments retain
/// the complete output for terminal inspection and retrieval.
fn canonical_live_tool_output(
    tool: &AgentToolCallRow,
    request: Option<&AgentRequestRow>,
    messages: &[&gents_protocol::output::rows::TranscriptMessageRow],
    output_segments: &[gents_protocol::output::rows::OutputSegmentRow],
    denied_headers: &[String],
    denied_segments: &[String],
    dependency_denials: &[gents_protocol::output::reconstruction::DependencyDenial],
) -> Option<String> {
    use gents_protocol::output::live::{LiveView, OwnerLiveness};
    use gents_protocol::output::{OutputSource, OutputWriter, StreamPayload};

    let (Some(tool_doc_id), Some(request_doc_id), Some(node_did), Some(session_id)) = (
        tool.doc_id.as_deref(),
        tool.request_doc_id.as_deref(),
        tool.node_did.as_deref(),
        tool.session_id.as_deref(),
    ) else {
        return None;
    };
    let source = OutputSource::ToolCall {
        tool_call_doc_id: tool_doc_id.to_string(),
    };
    let writer = OutputWriter::ToolExecution {
        tool_call_doc_id: tool_doc_id.to_string(),
    };
    let headers = messages
        .iter()
        .map(|row| (*row).clone())
        .collect::<Vec<_>>();
    let request_terminal = request
        .and_then(|row| row.lifecycle_state)
        .is_some_and(RequestLifecycleState::is_terminal);
    let view = project_canonical_live(
        LiveReadScope {
            request_doc_id,
            session_id,
            node_did,
            requester_did: tool.requester_did.as_deref(),
        },
        LiveStream {
            source: &source,
            writer: &writer,
            message_id: None,
        },
        LiveEvidence {
            headers: &headers,
            segments: output_segments,
            denied_headers,
            denied_segments,
            dependency_denials,
        },
        OwnerLiveness {
            current_request: None,
            live_tools: if tool.lifecycle_state.as_deref() == Some("running") {
                vec![tool_doc_id]
            } else {
                Vec::new()
            },
        },
        request_terminal,
        request.and_then(|row| row.observed_terminal_output().cloned()),
    );
    let streams = match view {
        LiveView::Live { streams } | LiveView::Settling { streams } => streams,
        _ => return None,
    };
    let text = streams
        .into_iter()
        .filter(|stream| stream.declaration.payload == StreamPayload::ToolOutput)
        .map(|stream| stream.text)
        .collect::<Vec<_>>()
        .join("");
    (!text.is_empty()).then(|| {
        gents_loop::truncation::truncate(
            &text,
            gents_loop::truncation::TruncationMode::Tail,
            &gents_loop::truncation::TruncationLimits::default(),
        )
        .text
    })
}

pub(super) struct SessionProjection<'a> {
    pub store: &'a ClientStore,
    pub transcript_store: &'a ClientStore,
    pub context_store: &'a ClientStore,
    pub canonical_dependencies:
        Option<&'a gents_observe::client_projection::query::CanonicalTranscriptDependencies>,
    pub prompt_ownership:
        Option<&'a gents_observe::client_projection::query::RequestPromptOwnership>,
    pub request_projection: Option<&'a [AgentRequestRow]>,
    pub transcript_is_bounded: bool,
    pub context_totals_exact: bool,
    pub pending_owner_known: bool,
    pub include_live_tail: bool,
    pub turn_targets: &'a [gents_protocol::served_target::ServedTurn],
}

pub(super) fn build_session_snapshot_from_store_for_node_with_transcript(
    projection: SessionProjection<'_>,
    node_did: Option<&str>,
    session_id: &str,
    preferred_request_id: Option<&str>,
) -> Option<DesktopSessionSnapshot> {
    let SessionProjection {
        store,
        transcript_store,
        context_store,
        canonical_dependencies,
        prompt_ownership,
        request_projection,
        transcript_is_bounded,
        context_totals_exact,
        pending_owner_known,
        include_live_tail,
        turn_targets,
    } = projection;
    let session_row = store.sessions.iter().find(|row| {
        row.session_id == session_id && node_did.is_none_or(|node_did| row.node_did == node_did)
    });
    let requests = request_projection.map_or_else(
        || {
            node_did.map_or_else(
                || store.requests_for_session(session_id),
                |node_did| store.requests_for_session_for_node(session_id, node_did),
            )
        },
        |rows| {
            rows.iter()
                .filter(|row| {
                    row.session_id.as_deref() == Some(session_id)
                        && node_did.is_none_or(|node_did| row.node_did.as_deref() == Some(node_did))
                })
                .collect()
        },
    );
    if session_row.is_none() && requests.is_empty() {
        return None;
    }

    let mut transcript = if transcript_is_bounded {
        transcript_store.transcript(session_id)
    } else {
        node_did.map_or_else(
            || transcript_store.transcript(session_id),
            |node_did| transcript_store.transcript_for_node(session_id, node_did),
        )
    };
    if let Some(session) = session_row {
        transcript
            .messages
            .retain(|row| row.message.requester_did == session.requester_did);
        transcript
            .output_segments
            .retain(|row| row.segment.requester_did == session.requester_did);
        transcript
            .tool_calls
            .retain(|row| row.requester_did == session.requester_did);
    }
    let indexed = session_row
        .and_then(|session| session.observation.as_ref())
        .and_then(|observation| observation.latest_request.as_ref());
    let selected_id = preferred_request_id
        .filter(|id| {
            requests
                .iter()
                .any(|row| row.request_id == *id && !request_is_background_completion(row))
        })
        .map(str::to_owned)
        .or_else(|| {
            node_did.map_or_else(
                || store.latest_request_id_for_session(session_id),
                |node_did| store.latest_request_id_for_session_for_node(session_id, node_did),
            )
        });
    // Logical request IDs can have physical twins. Keep the exact displayed
    // row for the outcome, turn state and queue after following ownership.
    let latest_request = match selected_id.as_deref() {
        Some(id) => {
            let indexed = indexed.filter(|obs| obs.request_id == id);
            requests
                .iter()
                .copied()
                .find(|row| {
                    row.request_id == id
                        && indexed.is_none_or(|obs| {
                            row.doc_id.as_deref() == Some(obs.request_doc_id.as_str())
                        })
                })
                .map(|row| {
                    gents_observe::client_projection::store::session_display_request(&requests, row)
                })
        }
        None => requests
            .iter()
            .rev()
            .copied()
            .find(|row| !request_is_background_completion(row)),
    };
    let latest_request_id =
        selected_id.map(|id| latest_request.map_or(id, |row| row.request_id.clone()));
    let retry_eligibility = project_retry_eligibility(latest_request);
    let latest_request_outcome = latest_request.and_then(|request| {
        let failure_reason = normalize_optional(request.failure_reason.as_deref());
        let cancel_cause = crate::cause_derivation::derive_request_cause(
            request.lifecycle_state,
            normalize_optional(request.terminalized_at.as_deref()),
        );
        (failure_reason.is_some() || cancel_cause.is_some()).then_some(RequestOutcomeView {
            stopped_before_running: (request.lifecycle_state
                == Some(gents_protocol::request_lifecycle::RequestLifecycleState::Interrupted))
            .then_some(request.stopped_before_running)
            .flatten(),
            failure_reason,
            cancel_cause,
        })
    });
    let request_turn_state = latest_request
        .filter(|_| latest_request_id.is_some())
        .and_then(|row| {
            gents_protocol::client_protocol::derive_persisted_attempt(
                row.lifecycle_state?.as_str(),
                normalize_optional(row.superseded_by_request.as_deref()).is_some(),
            )
        })
        .or_else(|| {
            // A request from a different physical row cannot supply a
            // missing indexed owner's state. Use the observation below.
            if indexed
                .is_some_and(|obs| Some(obs.request_id.as_str()) == latest_request_id.as_deref())
                && latest_request.is_none()
            {
                return None;
            }
            if let Some(id) = latest_request_id.as_deref() {
                node_did.map_or_else(
                    || store.derive_turn_for_request(id),
                    |node| store.derive_turn_for_request_for_node(id, node),
                )
            } else if node_did.is_none() {
                store.derive_turn(session_id)
            } else {
                None
            }
        });
    let observed_turn_state = indexed
        .filter(|obs| {
            latest_request_id.as_deref() == Some(obs.request_id.as_str())
                && latest_request
                    .is_none_or(|row| row.doc_id.as_deref() == Some(obs.request_doc_id.as_str()))
        })
        .and_then(|observation| {
            gents_protocol::client_protocol::derive_persisted_attempt(
                observation.lifecycle_state.as_str(),
                false,
            )
        });
    let turn_state = match (request_turn_state, observed_turn_state) {
        (Some(request), Some(observed)) if observed.rank() > request.rank() => Some(observed),
        (Some(request), _) => Some(request),
        (None, observed) => observed,
    };
    let turn_state_label = turn_state.map(turn_state_label).map(str::to_owned);
    let owner_fact = |request: &AgentRequestRow| {
        request
            .doc_id
            .as_ref()
            .and_then(|doc| prompt_ownership?.by_request_doc_id.get(doc))
            .filter(|fact| {
                request.node_did.as_deref() == Some(fact.node_did.as_str())
                    && request.session_id.as_deref() == Some(fact.session_id.as_str())
                    && request.requester_did == fact.requester_did
            })
    };
    let owner_absent = |request: &AgentRequestRow| {
        owner_fact(request).map_or(pending_owner_known, |fact| !fact.materialized)
    };
    let pending_turn = latest_request
        .filter(|request| include_live_tail && owner_absent(request))
        .and_then(|request| {
            project_pending_turn(store, context_store, node_did, session_id, request)
        });
    let resolved_node_did = session_row
        .map(|row| row.node_did.clone())
        .or_else(|| latest_request.and_then(|row| normalize_optional(row.node_did.as_deref())));
    let resolved_agent_did = session_row
        .and_then(|row| normalize_optional(Some(row.agent_did.as_str())))
        .or_else(|| latest_request.and_then(|row| normalize_optional(row.agent_did.as_deref())));
    let context = build_session_context_from_stores(
        store,
        context_store,
        resolved_node_did.as_deref(),
        resolved_agent_did.as_deref(),
        session_id,
        context_totals_exact,
    );

    let requests_by_doc_id: RapidHashMap<&str, &AgentRequestRow> = requests
        .iter()
        .filter_map(|request| request.doc_id.as_deref().map(|doc_id| (doc_id, *request)))
        .collect();
    let input_owners: RapidHashMap<(String, String), &AgentRequestRow> = requests
        .iter()
        .filter_map(|request| {
            gents_session::request::lifecycle::input_message_owner(request)
                .map(|owner| (owner, *request))
        })
        .collect();
    let input_request_for_message = |row: &TranscriptMessageRow| {
        row.message.request_doc_id.as_ref().and_then(|doc| {
            input_owners
                .get(&(doc.clone(), row.message.message_key.clone()))
                .copied()
                .filter(|request| {
                    request.doc_id.as_ref() == Some(doc)
                        || (request.node_did.as_deref() == Some(row.message.node_did.as_str())
                            && request.session_id.as_deref()
                                == Some(row.message.session_id.as_str())
                            && request.requester_did == row.message.requester_did)
                })
        })
    };
    let execution_request_for_message = |row: &TranscriptMessageRow| {
        row.message
            .request_doc_id
            .as_deref()
            .and_then(|doc| requests_by_doc_id.get(doc).copied())
    };
    let (messages, tool_calls) = project_transcript_rows(
        &transcript,
        canonical_dependencies,
        &requests,
        &requests_by_doc_id,
        &[],
    );

    let full_transcript = node_did.map_or_else(
        || context_store.transcript(session_id),
        |did| context_store.transcript_for_node(session_id, did),
    );
    let same_requester = |request: &AgentRequestRow| {
        session_row.is_none_or(|session| request.requester_did == session.requester_did)
    };
    let queued_requests = latest_request
        .map(|turn| gents_observe::client_projection::store::queued_behind_turn(&requests, turn))
        .unwrap_or_default();
    let queued_turns = queued_requests
        .iter()
        .filter(|request| include_live_tail && same_requester(request))
        .filter_map(|request| {
            project_pending_turn(store, context_store, node_did, session_id, request)
        })
        .collect::<Vec<_>>();
    let folded_inputs = gents_observe::client_projection::store::folded_requests(
        &requests,
        session_row
            .map(|session| session.requester_did.as_deref())
            .unwrap_or_else(|| latest_request.and_then(|row| row.requester_did.as_deref())),
    )
    .into_iter()
    .filter_map(|request| {
        Some(crate::types::FoldedInputView {
            request_id: request.request_id.clone(),
            folded_into_request_id: gents_session::request::lifecycle::folded_into(request)?
                .to_owned(),
        })
    })
    .collect::<Vec<_>>();
    let pending_turns = requests
        .iter()
        .enumerate()
        .filter_map(|(index, request)| {
            if !owner_absent(request)
                || !same_requester(request)
                || (queued_requests
                    .iter()
                    .any(|queued| queued.request_id == request.request_id)
                    && !request
                        .input
                        .as_ref()
                        .and_then(|input| input.queue.as_ref())
                        .is_some_and(|queue| {
                            queue.delivery == gents_protocol::request_input::QueueDelivery::Steer
                        }))
            {
                return None;
            }
            let turn = project_pending_turn(store, context_store, node_did, session_id, request)?;
            let observed_anchor = full_transcript
                .messages
                .iter()
                .filter(|row| {
                    row.message.requester_did
                        == session_row.and_then(|session| session.requester_did.clone())
                        && requests[index..].iter().any(|later| {
                            later.doc_id.is_some() && later.doc_id == row.message.request_doc_id
                        })
                        && !message_is_runtime_control(
                            &row.message,
                            input_request_for_message(row)
                                .or_else(|| execution_request_for_message(row)),
                        )
                })
                .map(|row| i64::from(row.message.sequence))
                .min();
            let exact_anchor = requests[index..]
                .iter()
                .filter(|later| {
                    later.requester_did == request.requester_did
                        && !gents_session::request::lifecycle::is_runtime_control_message(
                            &later.input.clone().unwrap_or_default(),
                            "",
                        )
                        && gents_protocol::request_admission::RequestPurpose::is_public(
                            later.purpose,
                        )
                })
                .filter_map(|later| owner_fact(later).and_then(|fact| fact.first_sequence))
                .min();
            let anchor = observed_anchor.into_iter().chain(exact_anchor).min();
            if transcript_is_bounded {
                match anchor {
                    Some(sequence)
                        if !messages
                            .iter()
                            .any(|message| message.sequence == Some(sequence)) =>
                    {
                        return None
                    }
                    None if !include_live_tail => return None,
                    _ => {}
                }
            }
            Some((turn, anchor))
        })
        .collect::<Vec<_>>();
    let mut timeline_items = build_rendered_timeline(&messages, &tool_calls, &pending_turns);
    insert_turn_targets(&mut timeline_items, &messages, turn_targets);

    let mut live_cursor = None;
    if include_live_tail {
        if let Some(request_id) = latest_request_id.as_deref() {
            if let Some(live) =
                gents_observe::client_projection::canonical_output::canonical_live_text(
                    store,
                    context_store,
                    session_id,
                    node_did,
                    request_id,
                )
            {
                let content = normalize_optional(Some(&live.content));
                let reasoning = normalize_optional(Some(&live.reasoning));
                if content.is_some() || reasoning.is_some() {
                    live_cursor = Some(live.cursor);
                    timeline_items.push(crate::types::RenderedTimelineItem::LiveAssistant {
                        item_key: format!("live-assistant-{request_id}"),
                        content,
                        reasoning,
                    });
                }
            }
        }
    }

    Some(DesktopSessionSnapshot {
        live_cursor,
        session_id: session_id.to_string(),
        node_did: resolved_node_did,
        agent_did: resolved_agent_did,
        title: session_row.and_then(|row| {
            row.title.as_ref().and_then(|title| {
                normalize_optional(Some(&gents_session::session::display_session_title(title)))
            })
        }),
        preview_text: session_row.and_then(|row| {
            row.observation
                .as_ref()
                .and_then(|observation| normalize_optional(observation.preview.as_deref()))
        }),
        status: session_row.map(|row| {
            if row.closed_at.is_some() {
                "closed".to_string()
            } else {
                "active".to_string()
            }
        }),
        goal: None,
        turn_state: turn_state_label,
        inference_activity: None,
        inference_refused_model: None,
        latest_executed_inference: latest_request.and_then(executed_inference),
        latest_request_doc_id: latest_request
            .and_then(|row| row.doc_id.clone())
            .or_else(|| {
                indexed
                    .filter(|obs| Some(obs.request_id.as_str()) == latest_request_id.as_deref())
                    .map(|obs| obs.request_doc_id.clone())
            }),
        latest_request_id,
        retry_eligibility,
        latest_request_outcome,
        pending_turn,
        queued_turns,
        pending_queue: None,
        folded_inputs,
        context,
        timeline_items,
        timeline_page: None,
        projection_revision: None,
        messages,
        tool_calls,
    })
}

#[cfg(test)]
mod canonical_projection_tests {
    use super::*;
    use gents_protocol::output::rows::{OutputSegmentRow, TranscriptMessageRow};
    use gents_protocol::output::{
        MessagePublication, MessageRole, OutputOutcome, OutputSegment, OutputSource, OutputWriter,
        SegmentRun, StreamDeclaration, StreamPayload, TerminalOutput, TranscriptMessage,
    };
    use serde_json::json;

    #[test]
    fn running_tool_keeps_canonical_live_output_after_parent_terminal() {
        let tool: AgentToolCallRow = serde_json::from_value(json!({
            "_docID": "tool-physical", "tool_call_key": "tool-key",
            "node_did": "did:test:node", "request_doc_id": "request",
            "session_id": "session", "lifecycle_state": "running"
        }))
        .expect("tool row");
        let request: AgentRequestRow = serde_json::from_value(json!({
            "_docID": "request", "request_id": "request-id",
            "node_did": "did:test:node", "session_id": "session",
            "lifecycle_state": "completed",
            "terminal_output": TerminalOutput::NoMessage,
        }))
        .expect("parent row");
        let row = OutputSegmentRow {
            doc_id: "flush-0".to_string(),
            segment: OutputSegment {
                node_did: "did:test:node".to_string(),
                requester_did: None,
                session_id: "session".to_string(),
                request_doc_id: "request".to_string(),
                source: OutputSource::ToolCall {
                    tool_call_doc_id: "tool-physical".to_string(),
                },
                writer: OutputWriter::ToolExecution {
                    tool_call_doc_id: "tool-physical".to_string(),
                },
                ordinal: Some(0),
                runs: vec![SegmentRun {
                    stream: 0,
                    bytes: 9,
                    declaration: Some(StreamDeclaration {
                        block_index: 0,
                        part_index: 0,
                        payload: StreamPayload::ToolOutput,
                    }),
                }],
                stream_bytes_after: None,
                payload: "live text".to_string(),
                close: None,
                created_at: "2026-09-01T00:00:00Z".to_string(),
            },
        };
        assert_eq!(
            canonical_live_tool_output(
                &tool,
                Some(&request),
                &[],
                std::slice::from_ref(&row),
                &[],
                &[],
                &[]
            ),
            Some("live text".to_string())
        );
        let mut large = row;
        large.segment.payload =
            "λ🙂".repeat(gents_loop::truncation::LIVE_STREAM_CAPACITY_BYTES) + " newest output";
        large.segment.runs[0].bytes =
            u32::try_from(large.segment.payload.len()).expect("payload byte length");
        let tail = canonical_live_tool_output(&tool, Some(&request), &[], &[large], &[], &[], &[])
            .expect("live tail");
        assert!(tail.len() <= gents_loop::truncation::LIVE_STREAM_CAPACITY_BYTES);
        assert!(tail.ends_with(" newest output"));
    }

    #[test]
    fn spawned_background_row_has_no_direct_call_header() {
        let tool: AgentToolCallRow = serde_json::from_value(json!({
            "_docID": "child-physical", "tool_call_key": "child-key",
            "node_did": "did:test:node", "request_doc_id": "request",
            "session_id": "session", "lifecycle_state": "running",
            "spawned_by_tool_call_doc_id": "spawn-physical"
        }))
        .expect("spawned tool row");
        let (args, result, reconstruction) =
            canonical_tool_payload(&tool, &[], &[], &[], &[], &[], &[]);
        assert!(args.is_none());
        assert!(result.is_none());
        assert_eq!(reconstruction.state, ReconstructionState::Ready);
    }

    #[test]
    fn tool_result_dependency_is_never_presented_partially() {
        use gents_protocol::output::{
            MessageBlock, PayloadPresentation, PayloadRef, PresentedPayload, SourceClose,
            ToolResultPart,
        };
        use gents_protocol::rendered_request::{CaptureScope, CaptureScopeKind};

        let tool: AgentToolCallRow = serde_json::from_value(json!({
            "_docID": "tool-physical", "tool_call_key": "tool-key",
            "node_did": "did:test:node", "request_doc_id": "request",
            "session_id": "session", "lifecycle_state": "completed"
        }))
        .expect("direct tool row");
        let mut call_header = header("call", "session");
        call_header.message.message_key = "session:call".to_string();
        call_header.message.requester_did = None;
        call_header.message.blocks = vec![MessageBlock::ToolCall {
            tool_call_doc_id: "tool-physical".to_string(),
            id: "tool-id".to_string(),
            call_id: None,
            name: "example".to_string(),
            arguments: PayloadRef {
                close_doc_id: "args-close".to_string(),
                stream: 0,
            },
            signature: None,
            additional_params: None,
        }];
        let args = OutputSegmentRow {
            doc_id: "args-close".to_string(),
            segment: OutputSegment {
                node_did: "did:test:node".to_string(),
                requester_did: None,
                session_id: "session".to_string(),
                request_doc_id: "request".to_string(),
                source: OutputSource::ProviderTurn {
                    scope: CaptureScope {
                        kind: CaptureScopeKind::Inference,
                        seq: 1,
                    },
                    turn_index: 0,
                    attempt: 0,
                },
                writer: OutputWriter::RequestExecution {
                    execution_generation: "generation".to_string(),
                },
                ordinal: Some(0),
                runs: vec![SegmentRun {
                    stream: 0,
                    bytes: 2,
                    declaration: Some(StreamDeclaration {
                        block_index: 0,
                        part_index: 0,
                        payload: StreamPayload::ToolArguments {
                            id: "tool-id".to_string(),
                            call_id: None,
                            name: "example".to_string(),
                        },
                    }),
                }],
                stream_bytes_after: None,
                payload: "{}".to_string(),
                close: Some(SourceClose::Closed {
                    outcome: OutputOutcome::Complete,
                    segments: 1,
                    stream_bytes: vec![2],
                }),
                created_at: "2026-09-01T00:00:00Z".to_string(),
            },
        };
        let mut result_header = header("result", "session");
        result_header.message.message_key = "session:result".to_string();
        result_header.message.sequence = 8;
        result_header.message.requester_did = None;
        result_header.message.role = MessageRole::User;
        result_header.message.publication = MessagePublication::ToolDelivery {
            tool_call_doc_id: "tool-physical".to_string(),
        };
        result_header.message.blocks = vec![MessageBlock::ToolResult {
            tool_call_doc_id: "tool-physical".to_string(),
            id: "tool-id".to_string(),
            call_id: None,
            parts: vec![ToolResultPart::Text {
                text: PresentedPayload {
                    output: PayloadRef {
                        close_doc_id: "missing-close".to_string(),
                        stream: 0,
                    },
                    presentation: PayloadPresentation::Full,
                },
            }],
        }];
        let rows = vec![call_header, result_header];
        let messages = rows.iter().collect::<Vec<_>>();
        let observed_rows = observed(&rows);
        let (_, result, loading) = canonical_tool_payload(
            &tool,
            &messages,
            &observed_rows,
            std::slice::from_ref(&args),
            &[],
            &[],
            &[],
        );
        assert!(result.is_none());
        assert_eq!(loading.state, ReconstructionState::Loading);
        let (_, result, denied) = canonical_tool_payload(
            &tool,
            &messages,
            &observed_rows,
            std::slice::from_ref(&args),
            &[],
            &["missing-close".to_string()],
            &[],
        );
        assert!(result.is_none());
        assert_eq!(denied.state, ReconstructionState::Denied);

        let result_segment = OutputSegmentRow {
            doc_id: "result-close".to_string(),
            segment: OutputSegment {
                node_did: "did:test:node".to_string(),
                requester_did: None,
                session_id: "session".to_string(),
                request_doc_id: "request".to_string(),
                source: OutputSource::ToolCall {
                    tool_call_doc_id: "tool-physical".to_string(),
                },
                writer: OutputWriter::ToolExecution {
                    tool_call_doc_id: "tool-physical".to_string(),
                },
                ordinal: Some(0),
                runs: vec![SegmentRun {
                    stream: 0,
                    bytes: 5,
                    declaration: Some(StreamDeclaration {
                        block_index: 0,
                        part_index: 0,
                        payload: StreamPayload::ToolOutput,
                    }),
                }],
                stream_bytes_after: None,
                payload: "first".to_string(),
                close: Some(SourceClose::Closed {
                    outcome: OutputOutcome::Complete,
                    segments: 1,
                    stream_bytes: vec![5],
                }),
                created_at: "2026-09-01T00:01:00Z".to_string(),
            },
        };
        let mut missing_media = rows[1].clone();
        if let MessageBlock::ToolResult { parts, .. } = &mut missing_media.message.blocks[0] {
            if let ToolResultPart::Text { text } = &mut parts[0] {
                text.output.close_doc_id = "result-close".to_string();
            }
            parts.push(ToolResultPart::Media(gents_protocol::output::MediaBlock {
                kind: gents_protocol::output::MediaKind::Image,
                data: gents_protocol::output::MediaData::Base64 {
                    data: PayloadRef {
                        close_doc_id: "missing-media".to_string(),
                        stream: 1,
                    },
                },
                media_type: None,
                detail: None,
                additional_params: None,
            }));
        }
        let media_rows = vec![rows[0].clone(), missing_media];
        let media_messages = media_rows.iter().collect::<Vec<_>>();
        let (_, result, missing_media_state) = canonical_tool_payload(
            &tool,
            &media_messages,
            &observed(&media_rows),
            &[args.clone(), result_segment],
            &[],
            &[],
            &[],
        );
        assert!(
            result.is_none(),
            "a valid text part cannot mask missing media"
        );
        assert_eq!(missing_media_state.state, ReconstructionState::Loading);

        let mut valid_empty = rows[1].clone();
        if let MessageBlock::ToolResult { parts, .. } = &mut valid_empty.message.blocks[0] {
            parts.clear();
        }
        let empty_rows = vec![rows[0].clone(), valid_empty];
        let empty_messages = empty_rows.iter().collect::<Vec<_>>();
        let (_, result, ready) = canonical_tool_payload(
            &tool,
            &empty_messages,
            &observed(&empty_rows),
            &[args],
            &[],
            &[],
            &[],
        );
        assert_eq!(result.as_deref(), Some(""));
        assert_eq!(ready.state, ReconstructionState::Ready);
    }

    fn header(doc_id: &str, session_id: &str) -> TranscriptMessageRow {
        TranscriptMessageRow {
            doc_id: doc_id.to_string(),
            message: TranscriptMessage {
                native_request_id: None,
                message_key: format!("{session_id}:message"),
                session_id: session_id.to_string(),
                node_did: "did:test:node".to_string(),
                requester_did: Some("did:test:requester".to_string()),
                request_doc_id: Some("request".to_string()),
                publication: MessagePublication::RequestExecution {
                    execution_generation: "generation".to_string(),
                },
                outcome: OutputOutcome::Complete,
                sequence: 7,
                role: MessageRole::Assistant,
                native_id: None,
                blocks: Vec::new(),
                created_at: "2026-09-01T00:00:00Z".to_string(),
            },
        }
    }

    fn observed<'a>(
        rows: &'a [TranscriptMessageRow],
    ) -> Vec<gents_protocol::output::origin::ObservedMessage<'a>> {
        rows.iter()
            .map(|row| gents_protocol::output::origin::ObservedMessage {
                doc_id: &row.doc_id,
                message: &row.message,
            })
            .collect()
    }

    fn fork_child(origin: &str, close_doc_id: Option<&str>) -> TranscriptMessageRow {
        let mut child = header("child", "child-session");
        child.message.request_doc_id = None;
        child.message.publication = MessagePublication::Fork {
            origin_message_doc_id: origin.to_string(),
        };
        if let Some(close_doc_id) = close_doc_id {
            child.message.blocks = vec![gents_protocol::output::MessageBlock::Text {
                text: gents_protocol::output::PresentedPayload {
                    output: gents_protocol::output::PayloadRef {
                        close_doc_id: close_doc_id.to_string(),
                        stream: 0,
                    },
                    presentation: gents_protocol::output::PayloadPresentation::Full,
                },
            }];
        }
        child
    }

    fn fork_copy(doc_id: &str, logical: &str, text: &str) -> OutputSegmentRow {
        use gents_protocol::output::{
            OutputSegment, OutputSource, OutputWriter, SegmentRun, SourceClose, StreamDeclaration,
            StreamPayload,
        };
        OutputSegmentRow {
            doc_id: doc_id.to_string(),
            segment: OutputSegment {
                node_did: "did:test:node".to_string(),
                requester_did: Some("did:test:requester".to_string()),
                session_id: "child-session".to_string(),
                request_doc_id: logical.to_string(),
                source: OutputSource::Authored {
                    key: "prompt".to_string(),
                },
                writer: OutputWriter::RequestExecution {
                    execution_generation: "generation".to_string(),
                },
                ordinal: Some(0),
                runs: vec![SegmentRun {
                    stream: 0,
                    bytes: text.len() as u32,
                    declaration: Some(StreamDeclaration {
                        block_index: 0,
                        part_index: 0,
                        payload: StreamPayload::Text,
                    }),
                }],
                stream_bytes_after: None,
                payload: text.to_string(),
                close: Some(SourceClose::Closed {
                    outcome: OutputOutcome::Complete,
                    segments: 1,
                    stream_bytes: vec![text.len() as u64],
                }),
                created_at: "2026-09-01T00:00:00Z".to_string(),
            },
        }
    }

    #[test]
    fn a_fork_reads_its_own_copies_without_its_origin() {
        use gents_observe::client_projection::canonical_output::CanonicalMessageProjection;

        let child = fork_child("origin", Some("source-close"));
        let child_only = vec![child.clone()];
        let copies = vec![fork_copy("copy-close", "source-close", "hello")];
        for denied_headers in [vec![], vec!["origin".to_string()]] {
            assert!(matches!(
                project_message_with_dependencies(
                    &child,
                    &observed(&child_only),
                    &copies,
                    &denied_headers,
                    &[],
                    &[],
                ),
                CanonicalMessageProjection::Ready(_)
            ));
        }
        assert!(
            matches!(
                project_message_with_dependencies(
                    &child,
                    &observed(&child_only),
                    &[],
                    &[],
                    &[],
                    &[]
                ),
                CanonicalMessageProjection::Loading(_)
            ),
            "a fork without copies still waits for its origin"
        );
        let mut foreign = copies.clone();
        foreign[0].segment.session_id = "parent".to_string();
        assert!(matches!(
            project_message_with_dependencies(
                &child,
                &observed(&child_only),
                &foreign,
                &[],
                &[],
                &[]
            ),
            CanonicalMessageProjection::Loading(_)
        ));
    }

    #[test]
    fn a_visible_fork_origin_must_still_agree_with_its_copies() {
        use gents_observe::client_projection::canonical_output::CanonicalMessageProjection;

        let child = fork_child("origin", None);
        let child_only = vec![child.clone()];
        assert!(matches!(
            project_message_with_dependencies(&child, &observed(&child_only), &[], &[], &[], &[],),
            CanonicalMessageProjection::Ready(_)
        ));
        let mut invalid_origin = header("origin", "parent");
        invalid_origin.message.sequence = 8;
        let invalid_rows = vec![child.clone(), invalid_origin];
        assert!(matches!(
            project_message_with_dependencies(&child, &observed(&invalid_rows), &[], &[], &[], &[],),
            CanonicalMessageProjection::Invalid(_)
        ));
    }

    #[test]
    fn exact_origin_header_enables_fork_without_rendering_parent_membership() {
        use gents_observe::client_projection::canonical_output::CanonicalMessageProjection;

        let origin = header("origin", "parent");
        let mut child = header("child", "child-session");
        child.message.request_doc_id = None;
        child.message.publication = MessagePublication::Fork {
            origin_message_doc_id: "origin".to_string(),
        };
        let rows = vec![child.clone(), origin];
        assert!(matches!(
            project_message_with_dependencies(&child, &observed(&rows), &[], &[], &[], &[],),
            CanonicalMessageProjection::Ready(_)
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snapshot::tests::push_canonical_text_message;
    use crate::types::RenderedTimelineItem;
    use gents_observe::client_projection::store::ClientStoreRows;
    use gents_protocol::output::MessageRole;

    #[test]
    fn turn_targets_follow_their_turns_messages() {
        let mut request = AgentRequestRow {
            doc_id: Some("request-doc".into()),
            request_id: "request-1".into(),
            session_id: Some("session".into()),
            node_did: Some("did:test:amy".into()),
            ..Default::default()
        };
        let mut rows = ClientStoreRows::default();
        push_canonical_text_message(
            &mut rows,
            "asked",
            "session",
            Some("request-doc"),
            1,
            MessageRole::User,
            "question",
        );
        rows.transcript_messages[0].message.message_key =
            authored_prompt_message_key("request-doc");
        push_canonical_text_message(
            &mut rows,
            "reply",
            "session",
            Some("request-doc"),
            2,
            MessageRole::Assistant,
            "answer",
        );
        let project = |rows, request: &AgentRequestRow| {
            let store = ClientStore::from_rows(rows);
            let mut by_doc = RapidHashMap::default();
            by_doc.insert("request-doc", request);
            project_transcript_rows(&store.transcript("session"), None, &[request], &by_doc, &[]).0
        };
        let pending = project(rows.clone(), &request);
        assert!(pending[0].anchors_turn_target);
        assert!(!pending[1].anchors_turn_target);
        request.terminal_output = Some(gents_protocol::output::TerminalOutput::Message {
            message_doc_id: "reply".into(),
        });
        let targets = [gents_protocol::served_target::ServedTurn {
            request_id: "request-1".into(),
            backend_id: "opencode-go".into(),
            model_name: "kimi-k3.1-pro".into(),
            switched_from: Some(gents_protocol::served_target::ServedTarget {
                backend_id: "zai-glm".into(),
                model_name: "glm-5.3".into(),
            }),
            switch_reason: Some(gents_protocol::served_target::SwitchReason {
                kind: gents_protocol::served_target::SwitchReasonKind::UsageLimit,
                backend_id: "zai-glm".into(),
                resets_at: Some("2026-12-18T18:00:00Z".into()),
            }),
            notice: Some(
                "Switched to opencode-go / kimi-k3.1-pro: zai-glm usage limit, resets 18:00."
                    .into(),
            ),
        }];
        let mut split = Vec::new();
        for row in &rows.transcript_messages {
            let page = project(
                ClientStoreRows {
                    transcript_messages: vec![row.clone()],
                    output_segments: rows.output_segments.clone(),
                    ..Default::default()
                },
                &request,
            );
            let mut items = build_rendered_timeline(&page, &[], &[]);
            insert_turn_targets(&mut items, &page, &targets);
            split.extend(items);
        }
        let messages = project(rows, &request);
        assert_eq!(split.len(), 3);
        assert!(matches!(
            &split[2],
            RenderedTimelineItem::TurnTarget { sequence: 2, .. }
        ));
        let mut timeline = build_rendered_timeline(&messages, &[], &[]);
        insert_turn_targets(&mut timeline, &messages, &targets);
        assert_eq!(timeline.len(), 3);
        assert!(matches!(
            &timeline[2],
            RenderedTimelineItem::TurnTarget {
                request_id,
                sequence,
                backend_id,
                model_name,
                notice: Some(notice),
                ..
            } if request_id == "request-1"
                && *sequence == 2
                && backend_id == "opencode-go"
                && model_name == "kimi-k3.1-pro"
                && notice.contains("zai-glm usage limit")
        ));
        assert_eq!(
            timeline
                .iter()
                .filter(|item| matches!(item, RenderedTimelineItem::TurnTarget { .. }))
                .count(),
            1
        );
    }

    #[test]
    fn fresh_folded_projection_does_not_need_a_replica_copy_to_show_content() {
        let capture = serde_json::from_value::<gents_protocol::request_input::CapturedContext>(
            serde_json::json!({
                "kind": "file", "source": "editor", "capturedAt": "2026-10-26T08:00:00Z",
                "uri": "file:///workspace/context.rs", "unsaved": true,
                "content": "exact captured text"
            }),
        )
        .unwrap();
        let requests = vec![
            AgentRequestRow {
                doc_id: Some("doc-head".into()),
                request_id: "head".into(),
                node_did: Some("did:test:amy".into()),
                session_id: Some("session-1".into()),
                content: Some("head text".into()),
                superseded_by_request: Some("  ".into()),
                lifecycle_state: Some(RequestLifecycleState::Processing),
                purpose: Some(gents_protocol::request_admission::RequestPurpose::Normal),
                ..Default::default()
            },
            AgentRequestRow {
                doc_id: Some("doc-folded".into()),
                request_id: "folded".into(),
                node_did: Some("did:test:amy".into()),
                session_id: Some("session-1".into()),
                content: Some("exact steered text".into()),
                input: Some(gents_protocol::request_input::RequestInput {
                    captured_context: vec![capture.clone()],
                    ..Default::default()
                }),
                lifecycle_state: Some(RequestLifecycleState::Superseded),
                purpose: Some(gents_protocol::request_admission::RequestPurpose::Normal),
                superseded_by_request: Some("head".into()),
                superseded_by_request_doc_id: Some("doc-head".into()),
                failure_reason: Some(gents_session::request::lifecycle::FOLDED_REASON.into()),
                ..Default::default()
            },
        ];
        let store = ClientStore::default();
        let mut ownership =
            gents_observe::client_projection::query::RequestPromptOwnership::default();
        for request in &requests {
            ownership.by_request_doc_id.insert(
                request.doc_id.clone().unwrap(),
                gents_observe::client_projection::query::RequestPromptFact {
                    node_did: "did:test:amy".into(),
                    session_id: "session-1".into(),
                    requester_did: None,
                    materialized: false,
                    first_sequence: None,
                },
            );
        }
        let mut stale_store = ClientStore::from_rows(ClientStoreRows {
            requests: requests.clone(),
            ..Default::default()
        });
        stale_store.requests[1].content = Some("obsolete replica text".into());
        stale_store.requests[1].input = None;
        for store in [&store, &stale_store] {
            let snapshot = build_session_snapshot_from_store_for_node_with_transcript(
                SessionProjection {
                    store,
                    transcript_store: store,
                    context_store: store,
                    canonical_dependencies: None,
                    prompt_ownership: Some(&ownership),
                    request_projection: Some(&requests),
                    transcript_is_bounded: true,
                    context_totals_exact: false,
                    pending_owner_known: false,
                    include_live_tail: true,
                    turn_targets: &[],
                },
                Some("did:test:amy"),
                "session-1",
                Some("head"),
            )
            .expect("fresh request projection establishes the session");
            assert_eq!(snapshot.turn_state.as_deref(), Some("running"));
            let inputs = snapshot
                .timeline_items
                .iter()
                .filter_map(|item| match item {
                    RenderedTimelineItem::PendingUserTurn {
                        request_id,
                        content,
                        ..
                    } => Some((request_id.as_str(), content.as_str())),
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(
                inputs,
                [("head", "head text"), ("folded", "exact steered text")]
            );
            assert_eq!(
                snapshot
                    .pending_turn
                    .as_ref()
                    .map(|turn| turn.content.as_str()),
                Some("head text")
            );
            let folded_capture = snapshot.timeline_items.iter().find_map(|item| match item {
                RenderedTimelineItem::PendingUserTurn {
                    request_id,
                    captured_context,
                    ..
                } if request_id == "folded" => captured_context.as_ref(),
                _ => None,
            });
            assert_eq!(folded_capture, Some(&vec![capture.clone()]));
        }
    }

    #[test]
    fn a_published_folded_message_stays_owned_outside_and_on_its_original_page() {
        let request = |id: &str, state, second: u32| AgentRequestRow {
            purpose: Some(gents_protocol::request_admission::RequestPurpose::Normal),
            doc_id: Some(format!("doc-{id}")),
            request_id: id.into(),
            session_id: Some("session-1".into()),
            node_did: Some("did:test:amy".into()),
            content: Some(format!("{id} text")),
            lifecycle_state: Some(state),
            created_at: Some(format!("2026-04-21T12:00:{second:02}Z")),
            ..Default::default()
        };
        let folded = AgentRequestRow {
            superseded_by_request: Some("head".into()),
            superseded_by_request_doc_id: Some("doc-head".into()),
            failure_reason: Some(gents_session::request::lifecycle::FOLDED_REASON.into()),
            ..request("folded", RequestLifecycleState::Superseded, 1)
        };
        let mut rows = ClientStoreRows {
            requests: vec![
                request("head", RequestLifecycleState::Completed, 0),
                folded,
                request("later", RequestLifecycleState::Completed, 2),
            ],
            ..Default::default()
        };
        for (key, doc, sequence, role, text) in [
            (
                "authored:doc-head:prompt",
                "doc-head",
                1,
                MessageRole::User,
                "head text",
            ),
            (
                "authored:doc-head:folded:doc-folded",
                "doc-head",
                2,
                MessageRole::User,
                "folded text",
            ),
            (
                "answer-head",
                "doc-head",
                3,
                MessageRole::Assistant,
                "answer",
            ),
            (
                "authored:doc-later:prompt",
                "doc-later",
                4,
                MessageRole::User,
                "later text",
            ),
        ] {
            push_canonical_text_message(
                &mut rows,
                key,
                "session-1",
                Some(doc),
                sequence,
                role,
                text,
            );
        }
        let full = ClientStore::from_rows(rows.clone());
        let mut ownership =
            gents_observe::client_projection::query::RequestPromptOwnership::default();
        for (doc, first_sequence) in [("doc-head", 1), ("doc-folded", 2), ("doc-later", 4)] {
            ownership.by_request_doc_id.insert(
                doc.into(),
                gents_observe::client_projection::query::RequestPromptFact {
                    node_did: "did:test:amy".into(),
                    session_id: "session-1".into(),
                    requester_did: None,
                    materialized: true,
                    first_sequence: Some(first_sequence),
                },
            );
        }
        let page = |sequences: &[u32]| {
            let mut page_rows = rows.clone();
            page_rows
                .transcript_messages
                .retain(|row| sequences.contains(&row.message.sequence));
            ClientStore::from_rows(page_rows)
        };
        let snapshot_of = |page: &ClientStore, tip: bool| {
            build_session_snapshot_from_store_for_node_with_transcript(
                SessionProjection {
                    store: &full,
                    transcript_store: page,
                    context_store: page,
                    canonical_dependencies: None,
                    prompt_ownership: Some(&ownership),
                    request_projection: None,
                    transcript_is_bounded: true,
                    context_totals_exact: false,
                    pending_owner_known: false,
                    include_live_tail: tip,
                    turn_targets: &[],
                },
                Some("did:test:amy"),
                "session-1",
                None,
            )
            .unwrap()
        };
        let tip = snapshot_of(&page(&[4]), true);
        assert!(!tip
            .timeline_items
            .iter()
            .any(|item| matches!(item, RenderedTimelineItem::PendingUserTurn { .. })));
        let original = snapshot_of(&page(&[1, 2, 3]), false);
        let inputs = original
            .timeline_items
            .iter()
            .filter_map(|item| match item {
                RenderedTimelineItem::UserMessage {
                    input_request_id,
                    content,
                    ..
                } => Some((input_request_id.clone(), content.clone())),
                RenderedTimelineItem::PendingUserTurn { request_id, .. } => {
                    panic!("{request_id} resurrected as pending")
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(
            inputs,
            [
                (Some("head".to_owned()), Some("head text".to_owned())),
                (Some("folded".to_owned()), Some("folded text".to_owned())),
            ]
        );
    }

    #[test]
    fn a_published_message_names_the_skills_its_request_selected_even_when_folded() {
        let request = |id: &str, skills: &[&str], second: u32| AgentRequestRow {
            purpose: Some(gents_protocol::request_admission::RequestPurpose::Normal),
            doc_id: Some(format!("doc-{id}")),
            request_id: id.into(),
            session_id: Some("session-1".into()),
            node_did: Some("did:test:amy".into()),
            content: Some(format!("{id} text")),
            input: Some(gents_protocol::request_input::RequestInput {
                selected_skill_ids: skills.iter().map(|skill| skill.to_string()).collect(),
                ..Default::default()
            }),
            lifecycle_state: Some(RequestLifecycleState::Completed),
            created_at: Some(format!("2026-04-21T12:00:{second:02}Z")),
            ..Default::default()
        };
        let mut rows = ClientStoreRows {
            requests: vec![
                request("skilled", &["review"], 0),
                AgentRequestRow {
                    lifecycle_state: Some(RequestLifecycleState::Superseded),
                    superseded_by_request: Some("skilled".into()),
                    superseded_by_request_doc_id: Some("doc-skilled".into()),
                    failure_reason: Some(gents_session::request::lifecycle::FOLDED_REASON.into()),
                    ..request("steered", &["review"], 1)
                },
                request("plain", &[], 2),
            ],
            ..Default::default()
        };
        for (key, doc, sequence, role, text) in [
            (
                "authored:doc-skilled:prompt",
                "doc-skilled",
                1,
                MessageRole::User,
                "fix it",
            ),
            (
                "authored:doc-skilled:folded:doc-steered",
                "doc-skilled",
                2,
                MessageRole::User,
                "and plan it",
            ),
            (
                "answer-skilled",
                "doc-skilled",
                3,
                MessageRole::Assistant,
                "done",
            ),
            (
                "authored:doc-plain:prompt",
                "doc-plain",
                4,
                MessageRole::User,
                "thanks",
            ),
        ] {
            push_canonical_text_message(
                &mut rows,
                key,
                "session-1",
                Some(doc),
                sequence,
                role,
                text,
            );
        }
        let store = ClientStore::from_rows(rows);
        let mut ownership =
            gents_observe::client_projection::query::RequestPromptOwnership::default();
        for (doc, first_sequence) in [("doc-skilled", 1), ("doc-steered", 2), ("doc-plain", 4)] {
            ownership.by_request_doc_id.insert(
                doc.into(),
                gents_observe::client_projection::query::RequestPromptFact {
                    node_did: "did:test:amy".into(),
                    session_id: "session-1".into(),
                    requester_did: None,
                    materialized: true,
                    first_sequence: Some(first_sequence),
                },
            );
        }
        let snapshot = build_session_snapshot_from_store_for_node_with_transcript(
            SessionProjection {
                store: &store,
                transcript_store: &store,
                context_store: &store,
                canonical_dependencies: None,
                prompt_ownership: Some(&ownership),
                request_projection: None,
                transcript_is_bounded: true,
                context_totals_exact: false,
                pending_owner_known: false,
                include_live_tail: true,
                turn_targets: &[],
            },
            Some("did:test:amy"),
            "session-1",
            None,
        )
        .unwrap();
        let sent = snapshot
            .timeline_items
            .iter()
            .filter_map(|item| match item {
                RenderedTimelineItem::UserMessage {
                    content,
                    selected_skill_ids,
                    ..
                } => Some((content.clone(), selected_skill_ids.clone())),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(
            sent,
            [
                (Some("fix it".to_owned()), Some(vec!["review".to_owned()])),
                /* gents folds a message only into a turn with the same skills */
                (
                    Some("and plan it".to_owned()),
                    Some(vec!["review".to_owned()])
                ),
                (Some("thanks".to_owned()), None),
            ]
        );
    }

    #[test]
    fn historical_pending_input_is_not_repeated_outside_its_visible_anchor() {
        let request = |id: &str, session: &str, state| AgentRequestRow {
            purpose: Some(gents_protocol::request_admission::RequestPurpose::Normal),
            doc_id: Some(id.into()),
            request_id: id.into(),
            session_id: Some(session.into()),
            node_did: Some("did:test:amy".into()),
            content: Some("input".into()),
            lifecycle_state: Some(state),
            created_at: Some("2026-04-21T12:00:00Z".into()),
            ..Default::default()
        };
        let first = request("req-1", "session-1", RequestLifecycleState::Interrupted);
        let mut second = request("req-2", "session-1", RequestLifecycleState::Completed);
        second.created_at = Some("2026-04-21T12:01:00Z".into());
        let mut rows = ClientStoreRows {
            requests: vec![first, second],
            ..Default::default()
        };
        push_canonical_text_message(
            &mut rows,
            "authored:req-2:prompt",
            "session-1",
            Some("req-2"),
            1,
            MessageRole::User,
            "later question",
        );
        push_canonical_text_message(
            &mut rows,
            "answer",
            "session-1",
            Some("req-2"),
            2,
            MessageRole::Assistant,
            "answer",
        );
        let full = ClientStore::from_rows(rows.clone());
        let bounded = ClientStore::from_rows(ClientStoreRows {
            requests: vec![full.requests[0].clone()],
            ..ClientStoreRows::default()
        });
        let mut tip_rows = ClientStoreRows::default();
        push_canonical_text_message(
            &mut tip_rows,
            "authored:req-2:prompt",
            "session-1",
            Some("req-2"),
            1,
            MessageRole::User,
            "later question",
        );
        let tip = ClientStore::from_rows(tip_rows);
        let mut ownership =
            gents_observe::client_projection::query::RequestPromptOwnership::default();
        for (id, materialized, first_sequence) in [("req-1", false, None), ("req-2", true, Some(1))]
        {
            ownership.by_request_doc_id.insert(
                id.into(),
                gents_observe::client_projection::query::RequestPromptFact {
                    node_did: "did:test:amy".into(),
                    session_id: "session-1".into(),
                    requester_did: None,
                    materialized,
                    first_sequence,
                },
            );
        }
        for (sequence, expected_pending) in [(1, true), (2, false)] {
            let mut page_rows = rows.clone();
            page_rows
                .transcript_messages
                .retain(|row| row.message.sequence == sequence);
            let page = ClientStore::from_rows(page_rows);
            let context = page.merge_snapshot(tip.clone());
            let snapshot = build_session_snapshot_from_store_for_node_with_transcript(
                SessionProjection {
                    store: &bounded,
                    transcript_store: &page,
                    context_store: &context,
                    canonical_dependencies: None,
                    prompt_ownership: Some(&ownership),
                    request_projection: Some(&full.requests),
                    transcript_is_bounded: true,
                    context_totals_exact: false,
                    pending_owner_known: false,
                    include_live_tail: sequence == 2,
                    turn_targets: &[],
                },
                Some("did:test:amy"),
                "session-1",
                None,
            )
            .unwrap();
            assert!(
                !snapshot.timeline_items.iter().any(|item| matches!(item,
                RenderedTimelineItem::PendingUserTurn { request_id, .. } if request_id == "req-2"))
            );
            assert_eq!(
                snapshot.timeline_items.iter().any(|item| matches!(item,
            RenderedTimelineItem::PendingUserTurn { request_id, .. } if request_id == "req-1")),
                expected_pending
            );
        }
        let mut control_rows = rows.clone();
        let mut control = request("control", "session-1", RequestLifecycleState::Completed);
        control.created_at = Some("2026-04-21T12:00:30Z".into());
        control.input = Some(gents_protocol::request_input::RequestInput {
            queue: Some(gents_protocol::request_input::RequestQueue {
                delivery: Default::default(),
                position: None,
                source: gents_protocol::request_input::QueueSource::Goal,
                policy: gents_protocol::request_input::QueuePolicy::Append,
                key: None,
                queued_after_request_id: None,
                interrupted_request_id: None,
                background_completion_wake_version: None,
            }),
            ..Default::default()
        });
        control_rows.requests.push(control);
        let control_store = ClientStore::from_rows(control_rows.clone());
        ownership.by_request_doc_id.insert(
            "control".into(),
            gents_observe::client_projection::query::RequestPromptFact {
                node_did: "did:test:amy".into(),
                session_id: "session-1".into(),
                requester_did: None,
                materialized: true,
                first_sequence: Some(0),
            },
        );
        control_rows
            .transcript_messages
            .retain(|row| row.message.sequence == 1);
        let control_page = ClientStore::from_rows(control_rows);
        let control_context = control_page.merge_snapshot(tip.clone());
        let snapshot = build_session_snapshot_from_store_for_node_with_transcript(
            SessionProjection {
                store: &control_store,
                transcript_store: &control_page,
                context_store: &control_context,
                canonical_dependencies: None,
                prompt_ownership: Some(&ownership),
                request_projection: None,
                transcript_is_bounded: true,
                context_totals_exact: false,
                pending_owner_known: false,
                include_live_tail: false,
                turn_targets: &[],
            },
            Some("did:test:amy"),
            "session-1",
            None,
        )
        .unwrap();
        assert!(snapshot.timeline_items.iter().any(|item| matches!(item,
            RenderedTimelineItem::PendingUserTurn { request_id, .. } if request_id == "req-1")));
        push_canonical_text_message(
            &mut rows,
            "authored:req-1:prompt",
            "session-1",
            Some("req-1"),
            0,
            MessageRole::User,
            "now owned",
        );
        let full = ClientStore::from_rows(rows.clone());
        rows.transcript_messages
            .retain(|row| row.message.sequence == 2);
        let page = ClientStore::from_rows(rows);
        let snapshot = build_session_snapshot_from_store_for_node_with_transcript(
            SessionProjection {
                store: &full,
                transcript_store: &page,
                context_store: &full,
                canonical_dependencies: None,
                prompt_ownership: None,
                request_projection: None,
                transcript_is_bounded: true,
                context_totals_exact: true,
                pending_owner_known: true,
                include_live_tail: true,
                turn_targets: &[],
            },
            Some("did:test:amy"),
            "session-1",
            None,
        )
        .unwrap();
        assert!(!snapshot.timeline_items.iter().any(|item| matches!(item, RenderedTimelineItem::PendingUserTurn { request_id, .. } if request_id == "req-1")));
    }
}

/// The display rows of a stretch of transcript: each message as it reads, and
/// each tool call with its arguments, result and live output. Requests name a
/// row's turn and tell runtime controls and delegated input apart.
pub(super) fn project_transcript_rows(
    transcript: &gents_observe::client_projection::store::TranscriptView<'_>,
    canonical_dependencies: Option<
        &gents_observe::client_projection::query::CanonicalTranscriptDependencies,
    >,
    requests: &[&AgentRequestRow],
    requests_by_doc_id: &RapidHashMap<&str, &AgentRequestRow>,
    result_messages: &[&gents_protocol::output::rows::TranscriptMessageRow],
) -> (Vec<MessageView>, Vec<ToolCallView>) {
    /* messages a tool's arguments or result are read from: the rows and any
    deliveries outside them */
    let tool_sources = transcript
        .messages
        .iter()
        .chain(result_messages.iter())
        .copied()
        .collect::<Vec<_>>();
    let input_owners: RapidHashMap<(String, String), &AgentRequestRow> = requests
        .iter()
        .filter_map(|request| {
            gents_session::request::lifecycle::input_message_owner(request)
                .map(|owner| (owner, *request))
        })
        .collect();
    let input_request_for_message = |row: &TranscriptMessageRow| {
        row.message.request_doc_id.as_ref().and_then(|doc| {
            input_owners
                .get(&(doc.clone(), row.message.message_key.clone()))
                .copied()
                .filter(|request| {
                    request.doc_id.as_ref() == Some(doc)
                        || (request.node_did.as_deref() == Some(row.message.node_did.as_str())
                            && request.session_id.as_deref()
                                == Some(row.message.session_id.as_str())
                            && request.requester_did == row.message.requester_did)
                })
        })
    };
    let execution_request_for_message = |row: &TranscriptMessageRow| {
        row.message
            .request_doc_id
            .as_deref()
            .and_then(|doc| requests_by_doc_id.get(doc).copied())
    };
    let mut observed_messages = tool_sources
        .iter()
        .map(|row| gents_protocol::output::origin::ObservedMessage {
            doc_id: &row.doc_id,
            message: &row.message,
        })
        .collect::<Vec<_>>();
    if let Some(dependencies) = canonical_dependencies {
        observed_messages.extend(dependencies.origin_headers.iter().map(|row| {
            gents_protocol::output::origin::ObservedMessage {
                doc_id: &row.doc_id,
                message: &row.message,
            }
        }));
    }
    let mut output_segment_rows = transcript
        .output_segments
        .iter()
        .map(|row| (*row).clone())
        .collect::<Vec<_>>();
    if let Some(dependencies) = canonical_dependencies {
        output_segment_rows.extend(dependencies.output_segments.iter().cloned());
    }
    let denied_headers = canonical_dependencies
        .map(|dependencies| dependencies.denied_header_doc_ids.as_slice())
        .unwrap_or_default();
    let denied_segments = canonical_dependencies
        .map(|dependencies| dependencies.denied_segment_doc_ids.as_slice())
        .unwrap_or_default();
    let dependency_denials = canonical_dependencies
        .map(|dependencies| dependencies.dependency_denials.as_slice())
        .unwrap_or_default();
    let messages = transcript
        .messages
        .iter()
        .copied()
        .map(|row| {
            let resolved_origin = gents_protocol::output::origin::resolve_origin(
                &observed_messages,
                denied_headers,
                &row.doc_id,
                &row.message.node_did,
                row.message.requester_did.as_deref(),
            )
            .ok();
            let origin_message = resolved_origin
                .map(|origin| origin.message)
                .unwrap_or(&row.message);
            let input_request = input_request_for_message(row);
            let source_request = input_request
                .or_else(|| execution_request_for_message(row))
                .or_else(|| {
                    let origin = resolved_origin.filter(|origin| origin.doc_id != row.doc_id)?;
                    let request_doc_id = origin.message.request_doc_id.as_deref()?;
                    canonical_dependencies?
                        .origin_requests
                        .iter()
                        .find(|request| {
                            request.doc_id.as_deref() == Some(request_doc_id)
                                && request.node_did.as_deref()
                                    == Some(origin.message.node_did.as_str())
                                && request.session_id.as_deref()
                                    == Some(origin.message.session_id.as_str())
                                && request.requester_did == origin.message.requester_did
                        })
                });
            let authored_source = input_request.or_else(|| {
                let origin = resolved_origin?;
                let doc_id = origin.message.request_doc_id.as_deref()?;
                let request = canonical_dependencies?
                    .origin_requests
                    .iter()
                    .find(|request| {
                        request.doc_id.as_deref() == Some(doc_id)
                            && request.node_did.as_deref() == Some(origin.message.node_did.as_str())
                            && request.session_id.as_deref()
                                == Some(origin.message.session_id.as_str())
                            && request.requester_did == origin.message.requester_did
                    })?;
                let (owner_doc, owner_key) =
                    gents_session::request::lifecycle::input_message_owner(request)?;
                (origin.message.request_doc_id.as_deref() == Some(owner_doc.as_str())
                    && origin.message.message_key == owner_key)
                    .then_some(request)
            });
            let projection = project_message_with_dependencies(
                row,
                &observed_messages,
                &output_segment_rows,
                denied_headers,
                denied_segments,
                dependency_denials,
            );
            let (
                mut reconstructed,
                mut reconstruction_state,
                mut reconstruction_error,
                denied_dependency_doc_id,
            ) = match projection {
                CanonicalMessageProjection::Ready(message) => {
                    (Some(message), ReconstructionState::Ready, None, None)
                }
                CanonicalMessageProjection::Loading(error) => (
                    None,
                    ReconstructionState::Loading,
                    Some(error.to_string()),
                    None,
                ),
                CanonicalMessageProjection::Denied { doc_id } => {
                    (None, ReconstructionState::Denied, None, Some(doc_id))
                }
                CanonicalMessageProjection::Invalid(error) => (
                    None,
                    ReconstructionState::Invalid,
                    Some(error.to_string()),
                    None,
                ),
            };
            if resolved_origin.is_some_and(|origin| origin.doc_id != row.doc_id)
                && origin_message.role == gents_protocol::output::MessageRole::User
                && origin_message.request_doc_id.is_some()
                && source_request.is_none()
                && reconstruction_state == ReconstructionState::Ready
            {
                reconstructed = None;
                reconstruction_state = ReconstructionState::Loading;
                reconstruction_error = Some("fork input attribution is not yet available".into());
            }
            let captured_context = match reconstructed
                .as_ref()
                .map(gents_protocol::request_input::CapturedContext::from_message)
                .transpose()
            {
                Ok(context) => context.unwrap_or_default(),
                Err(error) => {
                    reconstructed = None;
                    reconstruction_state = ReconstructionState::Invalid;
                    reconstruction_error = Some(error.to_string());
                    Vec::new()
                }
            };
            let runtime_context = resolved_origin.is_some_and(|origin| {
                origin.message.role == gents_protocol::output::MessageRole::User
                    && gents_protocol::output::rows::is_runtime_context_key(
                        &origin.message.message_key,
                    )
            });
            let presentation = reconstructed.as_ref().map(present_message);
            let input_text = match reconstructed.as_ref() {
                Some(gents_protocol::message::Message::User { content }) => {
                    let texts = content
                        .iter()
                        .filter_map(|item| match item {
                            gents_protocol::message::UserContent::Text(text) => {
                                Some(text.text.as_str())
                            }
                            _ => None,
                        })
                        .collect::<Vec<_>>();
                    (!texts.is_empty()).then(|| texts.join("\n"))
                }
                _ => None,
            };

            let request = row
                .message
                .request_doc_id
                .as_deref()
                .and_then(|id| requests_by_doc_id.get(id).copied());
            let owns_turn = row.message.role == gents_protocol::output::MessageRole::User
                && row.message.request_doc_id.as_deref().is_some_and(|doc_id| {
                    row.message.message_key == authored_prompt_message_key(doc_id)
                });
            // A turn can span several pages. Only one physical message owns its model label.
            let anchors_turn_target =
                match request.and_then(|request| request.terminal_output.as_ref()) {
                    Some(gents_protocol::output::TerminalOutput::Message { message_doc_id }) => {
                        message_doc_id == &row.doc_id
                    }
                    _ => owns_turn,
                };
            MessageView {
                question_reply: (origin_message.role == gents_protocol::output::MessageRole::User)
                    .then(|| authored_source.and_then(super::question_reply_view))
                    .flatten(),
                anchors_turn_target,
                started_goal_id: None,
                request_turn: request.and_then(request_turn),
                message_key: row.message.message_key.clone(),
                request_id: request.map(|request| request.request_id.clone()),
                owns_turn,
                sequence: Some(i64::from(row.message.sequence)),
                role: Some(
                    match row.message.role {
                        gents_protocol::output::MessageRole::System => "system",
                        gents_protocol::output::MessageRole::User => "user",
                        gents_protocol::output::MessageRole::Assistant => "assistant",
                    }
                    .to_string(),
                ),
                display_role: presentation
                    .as_ref()
                    .map(|presentation| presentation.role.label().to_ascii_lowercase()),
                display_content: presentation.as_ref().and_then(|presentation| {
                    normalize_optional(Some(presentation.body_markdown.as_str()))
                }),
                captured_context: (!captured_context.is_empty()).then_some(captured_context),
                attachments: reconstructed
                    .as_ref()
                    .map(gents_protocol::request_input::AttachmentReference::from_message)
                    .filter(|v| !v.is_empty()),
                /* the skills of the request that wrote this message: its own
                prompt, or a message folded into another request's turn */
                selected_skill_ids: input_request_for_message(row)
                    .and_then(|request| request.input.as_ref())
                    .map(|input| input.selected_skill_ids.clone())
                    .filter(|ids| !ids.is_empty()),
                reasoning: presentation.as_ref().and_then(|presentation| {
                    presentation
                        .reasoning_markdown
                        .as_deref()
                        .and_then(|reasoning| normalize_optional(Some(reasoning)))
                }),
                has_tool_calls: presentation
                    .as_ref()
                    .is_some_and(|presentation| presentation.has_tool_calls),
                has_tool_results: presentation
                    .as_ref()
                    .is_some_and(|presentation| presentation.has_tool_results),
                reconstruction_state,
                reconstruction_error,
                denied_dependency_doc_id,
                runtime_control: runtime_context
                    || message_is_runtime_control(origin_message, source_request),
                input_request_id: input_request.map(|request| request.request_id.clone()),
                origin: if runtime_context {
                    None
                } else {
                    message_origin(origin_message, source_request)
                },
                input_text,
                timestamp: Some(row.message.created_at.clone()),
            }
        })
        .collect::<Vec<_>>();

    let tool_calls = transcript
        .tool_calls
        .iter()
        .copied()
        .map(|row| {
            let (args, result, reconstruction) = canonical_tool_payload(
                row,
                &tool_sources,
                &observed_messages,
                &output_segment_rows,
                denied_headers,
                denied_segments,
                dependency_denials,
            );
            let partial_output_tail = canonical_live_tool_output(
                row,
                row.request_doc_id
                    .as_deref()
                    .and_then(|id| requests_by_doc_id.get(id).copied()),
                &tool_sources,
                &output_segment_rows,
                denied_headers,
                denied_segments,
                dependency_denials,
            );
            let cancel_cause =
                if let Some(persisted) = row.cancel_cause.as_deref().filter(|s| !s.is_empty()) {
                    Some(DerivedCancelCauseView {
                        cause: persisted.to_string(),
                        source: "toolLifecycle".into(),
                        confidence: "direct".into(),
                        at: normalize_optional(row.completed_at.as_deref()),
                        evidence: vec![format!(
                            "AgentToolCall.cancel_cause = {persisted:?} (persisted)"
                        )],
                    })
                } else {
                    let req_for_tool = row
                        .request_doc_id
                        .as_deref()
                        .and_then(|id| requests_by_doc_id.get(id).copied());
                    let req_evidence = req_for_tool
                        .map(|r| RequestEvidence {
                            interrupted_at: (r.lifecycle_state
                                == Some(RequestLifecycleState::Interrupted))
                            .then(|| r.terminalized_at.clone())
                            .flatten(),
                        })
                        .unwrap_or_default();
                    let tool_evidence = ToolCallEvidence {
                        lifecycle_state: row.lifecycle_state.clone(),
                        deadline_at: row.deadline_at.clone(),
                        completed_at: row.completed_at.clone(),
                        timed_out: row.lifecycle_state.as_deref() == Some("timedOut"),
                    };
                    derive_tool_call_cause(&req_evidence, &tool_evidence)
                };
            let (job_progress, job_handle, job_state) = match row.job_pin.as_ref() {
                Some(pin) => (
                    row.job_progress.clone(),
                    Some(pin.handle.clone()),
                    row.lifecycle_state
                        .as_deref()
                        .and_then(gents_protocol::tool_call::ToolCallState::from_persisted)
                        .map(|lifecycle| {
                            gents_protocol::job::job_state(
                                lifecycle,
                                row.job_progress.as_ref(),
                            )
                        }),
                ),
                None => (None, None, None),
            };
            ToolCallView {
                node_did: row.node_did.clone(),
                request_turn: row
                    .request_doc_id
                    .as_deref()
                    .and_then(|id| requests_by_doc_id.get(id))
                    .and_then(|request| request_turn(request)),
                background_available: Some(
                    row.lifecycle_state.as_deref() == Some("running")
                        && row.await_mode.as_deref() == Some("foreground")
                        && row.plugin_parent_tool_call_doc_id.is_none()
                        && row.spawned_by_tool_call_doc_id.is_none()
                        && row.tool_name.as_deref().is_some_and(
                            gents_session::tool_control::background_status::supports_foreground_backgrounding,
                        ),
                ),
                tool_call_key: row.tool_call_key.clone(),
                tool_call_doc_id: row.doc_id.clone(),
                request_id: normalize_optional(row.request_id.as_deref()),
                message_sequence: row.message_sequence,
                tool_name: normalize_optional(row.tool_name.as_deref()),
                tool_call_id: normalize_optional(row.tool_call_id.as_deref()),
                args,
                partial_output_tail,
                result,
                reconstruction,
                status: normalize_optional(row.status.as_deref()),
                lifecycle_state: normalize_optional(row.lifecycle_state.as_deref()),
                await_mode: normalize_optional(row.await_mode.as_deref()),
                started_at: normalize_optional(row.started_at.as_deref()),
                deadline_at: normalize_optional(row.deadline_at.as_deref()),
                completed_at: normalize_optional(row.completed_at.as_deref()),
                denial: command_denial_from_row(row),
                cancel_cause,
                job_progress,
                job_handle,
                job_state,
                job_origin: row.job_pin.as_ref().map(|pin| pin.origin),
                job_outcome: None,
                job_next_calls: Vec::new(),
            }
        })
        .collect::<Vec<_>>();
    (messages, tool_calls)
}

/// The display rows of one transcript read, without the session's request
/// state: no pending or queued turns and no live reply, which belong to the
/// session's own read.
fn transcript_row_parts(
    page: &gents_observe::client_projection::query::SessionTranscriptQueryPage,
    session_id: &str,
) -> (Vec<MessageView>, Vec<ToolCallView>) {
    let transcript = page.store.transcript(session_id);
    let requests = page.requests.iter().collect::<Vec<_>>();
    let requests_by_doc_id: RapidHashMap<&str, &AgentRequestRow> = requests
        .iter()
        .filter_map(|request| request.doc_id.as_deref().map(|doc_id| (doc_id, *request)))
        .collect();
    let (messages, tool_calls) = project_transcript_rows(
        &transcript,
        Some(&page.canonical_dependencies),
        &requests,
        &requests_by_doc_id,
        &page.result_messages.iter().collect::<Vec<_>>(),
    );
    (messages, tool_calls)
}

#[cfg(test)]
pub(crate) fn render_transcript_rows(
    page: &gents_observe::client_projection::query::SessionTranscriptQueryPage,
    session_id: &str,
) -> Vec<RenderedTimelineItem> {
    let (messages, tools) = transcript_row_parts(page, session_id);
    let mut items = super::super::timeline::build_rendered_timeline(&messages, &tools, &[]);
    super::super::timeline::insert_turn_targets(&mut items, &messages, &page.turn_targets);
    items
}

pub(crate) async fn render_transcript_rows_with_provenance(
    access: &dyn gents_store::config_client::ConfigRead,
    page: &gents_observe::client_projection::query::SessionTranscriptQueryPage,
    node_did: &str,
    session_id: &str,
) -> anyhow::Result<Vec<RenderedTimelineItem>> {
    let (mut messages, tools) = transcript_row_parts(page, session_id);
    super::goal_provenance::attach_messages(
        access,
        &page.requests,
        &page.store.transcript_messages,
        Some(&page.canonical_dependencies),
        (node_did, session_id),
        &mut messages,
    )
    .await?;
    let mut items = super::super::timeline::build_rendered_timeline(&messages, &tools, &[]);
    super::super::timeline::insert_turn_targets(&mut items, &messages, &page.turn_targets);
    Ok(items)
}

#[cfg(test)]
#[path = "fork_input_tests.rs"]
mod fork_input_tests;

#[cfg(test)]
#[path = "background_origin_tests.rs"]
mod background_origin_tests;

#[cfg(test)]
#[path = "background_completion_live_tests.rs"]
mod background_completion_live_tests;
