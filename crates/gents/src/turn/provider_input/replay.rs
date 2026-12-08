use std::sync::Arc;

use defra_node::Node as EmbeddedNode;
use gents_loop::loop_stream::{
    LoopReplayInput, ReplayEvidenceResolveError, ReplayEvidenceViolation, TaggedMessage,
};
use gents_protocol::message_time::MessageTime;
use rapidhash::RapidHashMap;

pub(crate) fn owned_replay_input(
    node: Arc<EmbeddedNode>,
    request: gents_protocol::row::AgentRequest,
    request_commit_cid: String,
    expected_scope_kind: gents_protocol::rendered_request::CaptureScopeKind,
    issuer: Option<gents_loop::claude_messages_body::ReplayIssuer>,
    profile: super::ProviderInputProfile,
) -> LoopReplayInput {
    let estimate_seed = gents_loop::loop_stream::ReplayEstimateSeed::default();
    let recording_seed = estimate_seed.clone();
    LoopReplayInput {
        request_doc_id: Some(request.doc_id.clone()),
        issuer,
        wire: profile.replay_wire(),
        estimate_seed: Some(estimate_seed),
        resolve: Some(Arc::new(move |tags| {
            let node = node.clone();
            let request = request.clone();
            let request_commit_cid = request_commit_cid.clone();
            let recording_seed = recording_seed.clone();
            Box::pin(async move {
                let actor = identity::Did::new(request.agent_did.clone()).map_err(|error| {
                    ReplayEvidenceResolveError::Storage {
                        source: error.into(),
                    }
                })?;
                let access =
                    gents_store::config_client::ConfigAccess::local_as(node.clone(), actor);
                let started = std::time::Instant::now();
                let boundary =
                    gents_session::session::provider_context_reduction::capture_source_boundary(
                        &access,
                        &request.session_id,
                        &request.node_did,
                        request.requester_did.as_deref(),
                        &request.doc_id,
                        &request_commit_cid,
                    )
                    .await
                    .map_err(|error| ReplayEvidenceResolveError::Storage {
                        source: error.into(),
                    })?;
                let boundary_elapsed_ms = started.elapsed().as_millis() as u64;
                let resolved = gents_session::session::resolve_canonical_replay_tags_on(
                    &access,
                    gents_session::session::CanonicalReplayScope {
                        node_did: &request.node_did,
                        requester_did: request.requester_did.as_deref(),
                        session_id: &request.session_id,
                        request_id: &request.request_id,
                        request_doc_id: &request.doc_id,
                        request_commit_cid: &request_commit_cid,
                        expected_scope_kind,
                    },
                    &boundary,
                    &tags,
                )
                .await
                .map_err(replay_resolution_error)?;
                tracing::info!(
                    target: "crate::turn::provider_input",
                    request_id = %request.request_id,
                    request_doc_id = %request.doc_id,
                    session_id = %request.session_id,
                    tag_count = tags.len(),
                    boundary_elapsed_ms,
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "resolved canonical provider replay evidence"
                );
                let rows = resolved
                    .into_iter()
                    .flat_map(|(tag, evidence)| {
                        evidence.into_iter().map(move |evidence| {
                            gents_loop::loop_stream::ReplayEvidenceRow {
                                tag: tag.clone(),
                                evidence,
                            }
                        })
                    })
                    .collect::<Vec<_>>();
                recording_seed.record(rows.clone());
                Ok(rows)
            })
        })),
        ..LoopReplayInput::default()
    }
}

/// Lean `PromptAssembly.CurrentInput.preservesToolOutputOnResume`.
pub(crate) fn preserves_tool_output_on_resume(resume: bool, same_request: bool) -> bool {
    resume && same_request
}

fn tag_canonical_history_with_scope(
    rows: &[gents_session::session::SequencedMessage],
    resumed_request_doc_id: Option<&str>,
    message_times: &RapidHashMap<String, MessageTime>,
) -> Vec<TaggedMessage> {
    rows.iter()
        .map(|row| {
            let current_request_context = resumed_request_doc_id.is_some_and(|doc_id| {
                row.request_doc_id.as_deref() == Some(doc_id)
                    && gents_loop::loop_stream::is_request_context_message(&row.message)
            });
            TaggedMessage {
                message_time: message_times.get(&row.document_id).copied(),
                message: row.message.clone(),
                source: row.provider_source.clone(),
                physical_header: row.canonical_header_doc_id.clone(),
                block_indices: row.block_indices.clone(),
                stub_receipts: Vec::new(),
                current_request_context,
            }
        })
        .collect()
}

pub(crate) fn project_canonical_history_for_request(
    rows: &[gents_session::session::SequencedMessage],
    resume_same_request: bool,
    current_request_doc_id: &str,
    message_times: &RapidHashMap<String, MessageTime>,
) -> anyhow::Result<Vec<TaggedMessage>> {
    let tagged = tag_canonical_history_with_scope(
        rows,
        resume_same_request.then_some(current_request_doc_id),
        message_times,
    );
    let same_request = rows
        .iter()
        .map(|row| row.request_doc_id.as_deref() == Some(current_request_doc_id))
        .collect::<Vec<_>>();
    Ok(gents_loop::loop_stream::provider_view_tagged_preserving(
        tagged,
        |index| {
            preserves_tool_output_on_resume(
                resume_same_request,
                same_request.get(index).copied().unwrap_or(false),
            )
        },
    )?)
}

/// A violation anywhere under the resolver's context is a request error the
/// loop refuses; every other failure is storage the loop reports.
fn replay_resolution_error(error: anyhow::Error) -> ReplayEvidenceResolveError {
    match ReplayEvidenceViolation::in_chain(error.as_ref()).cloned() {
        Some(violation) => ReplayEvidenceResolveError::Violation(violation),
        None => ReplayEvidenceResolveError::Storage {
            source: error.into(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_inference::llm::message::{
        AssistantContent, Message, Text, ToolCall, ToolFunction, ToolResult, ToolResultContent,
        UserContent,
    };
    use gents_loop::loop_stream::{stored_history, HistoryReader};
    use gents_session::session::SequencedMessage;

    fn sequenced(sequence: u32, request_doc_id: &str, message: Message) -> SequencedMessage {
        let block_indices = match &message {
            Message::Assistant { content, .. } => (0..content.len()).collect(),
            _ => Vec::new(),
        };
        SequencedMessage {
            document_id: format!("hdr-{sequence}"),
            provider_source: None,
            canonical_header_doc_id: Some(format!("hdr-{sequence}")),
            request_doc_id: Some(request_doc_id.to_owned()),
            block_indices,
            sequence,
            message,
        }
    }

    fn tool_call_msg(call_id: &str, path: &str) -> Message {
        Message::Assistant {
            request_id: None,
            id: None,
            content: vec![AssistantContent::ToolCall(ToolCall {
                raw_arguments: None,
                id: call_id.to_owned(),
                call_id: Some(call_id.to_owned()),
                function: ToolFunction {
                    name: "read".to_owned(),
                    arguments: serde_json::json!({ "path": path }),
                },
                signature: None,
                additional_params: None,
            })],
        }
    }

    fn tool_result_msg(call_id: &str, body: &str) -> Message {
        Message::User {
            content: vec![UserContent::ToolResult(ToolResult {
                id: call_id.to_owned(),
                call_id: Some(call_id.to_owned()),
                content: vec![ToolResultContent::Text(Text {
                    text: body.to_owned(),
                })],
            })],
        }
    }

    #[test]
    fn preserves_tool_output_on_resume_matches_lean() {
        gents_lean_vocab::families::prompt_assembly_current_input_preserves_tool_output_on_resume::replay(
            |case| preserves_tool_output_on_resume(case.resume, case.same_request),
        );
    }

    #[test]
    fn resume_preserves_current_request_tool_output_and_turn_zero_context_only() {
        let large_prior = "prior-output-".repeat(40);
        let large_current = "current-output-with-content_hash-".repeat(40);
        let prior_context = Message::user("<context>\nprior request context\n</context>");
        let current_context = Message::user("<context>\ncurrent request context\n</context>");

        let rows = vec![
            sequenced(1, "req-1", prior_context),
            sequenced(2, "req-1", Message::user("first user turn")),
            sequenced(3, "req-1", tool_call_msg("call-1", "a.rs")),
            sequenced(4, "req-1", tool_result_msg("call-1", &large_prior)),
            sequenced(5, "req-1", Message::assistant("first done")),
            sequenced(6, "req-2", current_context.clone()),
            sequenced(7, "req-2", Message::user("second user turn")),
            sequenced(8, "req-2", tool_call_msg("call-2", "b.rs")),
            sequenced(9, "req-2", tool_result_msg("call-2", &large_current)),
        ];

        let message_times = RapidHashMap::default();
        let projected = project_canonical_history_for_request(&rows, true, "req-2", &message_times)
            .expect("resume projection succeeds");
        let dispatch_history = stored_history(
            HistoryReader::Dispatch,
            projected.clone(),
            |row| &row.message,
            |row| row.current_request_context,
        );

        let messages = dispatch_history
            .iter()
            .map(|row| &row.message)
            .collect::<Vec<_>>();
        assert_eq!(
            messages.len(),
            8,
            "prior <context> dropped, current <context> kept"
        );
        assert_eq!(
            messages[4], &current_context,
            "turn-0 <context> kept in place"
        );
        // Prior request tool result was stubbed.
        assert_ne!(messages[2], &tool_result_msg("call-1", &large_prior));
        assert!(
            !dispatch_history[2].stub_receipts.is_empty(),
            "prior request tool result records stub receipt"
        );
        // Current resumed request tool result is preserved verbatim with no stub receipt.
        assert_eq!(
            messages[7],
            &tool_result_msg("call-2", &large_current),
            "current resumed request tool output must stay verbatim"
        );
        assert!(
            dispatch_history[7].stub_receipts.is_empty(),
            "preserved current request tool output has no stub receipt"
        );

        // Next user message (req-3, resume=false) strips req-2 tool outputs and <context>.
        let next_projected =
            project_canonical_history_for_request(&rows, false, "req-3", &message_times)
                .expect("fresh request projection succeeds");
        let next_dispatch = stored_history(
            HistoryReader::Dispatch,
            next_projected,
            |row| &row.message,
            |row| row.current_request_context,
        );
        assert_eq!(
            next_dispatch.len(),
            7,
            "both prior <context> rows dropped on new request"
        );
        assert_ne!(
            next_dispatch[6].message,
            tool_result_msg("call-2", &large_current),
            "completed request tool output is stubbed once user sends next message"
        );
    }

    /// A dispatch receipt in the resumed request stays whole; once a later
    /// request starts it is stubbed with both of its IDs.
    #[test]
    fn resume_keeps_a_dispatch_receipt_whole_and_a_later_request_stubs_it_with_its_ids() {
        let session_id = "86a46b8e-01f1-45da-93a0-ce4ffcbd8f74";
        let request_id = "24589644-a586-4ce7-9a5e-89a96d0004b1";
        let receipt = serde_json::json!({
            "ok": true,
            "session_id": session_id,
            "request_id": request_id,
            "tool_call_id": "call-2",
            "status": "running",
            "pad": "x".repeat(600),
        })
        .to_string();
        let rows = vec![
            sequenced(1, "req-1", Message::user("first user turn")),
            sequenced(2, "req-1", Message::assistant("first done")),
            sequenced(3, "req-2", Message::user("second user turn")),
            sequenced(4, "req-2", tool_call_msg("call-2", "b.rs")),
            sequenced(5, "req-2", tool_result_msg("call-2", &receipt)),
        ];
        let message_times = RapidHashMap::default();
        let dispatch = |resume: bool, request: &str| {
            stored_history(
                HistoryReader::Dispatch,
                project_canonical_history_for_request(&rows, resume, request, &message_times)
                    .expect("projection succeeds"),
                |row| &row.message,
                |row| row.current_request_context,
            )
            .into_iter()
            .map(|row| row.message)
            .collect::<Vec<_>>()
        };

        let resumed = dispatch(true, "req-2");
        assert_eq!(
            resumed.last(),
            Some(&tool_result_msg("call-2", &receipt)),
            "the resumed request keeps the receipt text as it was"
        );

        let later = dispatch(false, "req-3");
        let Some(Message::User { content }) = later.last() else {
            panic!("the receipt row is last: {later:?}");
        };
        let [UserContent::ToolResult(result)] = content.as_slice() else {
            panic!("one tool result: {content:?}");
        };
        let [ToolResultContent::Text(stub)] = result.content.as_slice() else {
            panic!("one text block: {result:?}");
        };
        assert!(
            stub.text
                .starts_with("[tool: read(b.rs), call_id: call-2, "),
            "{}",
            stub.text
        );
        assert!(
            stub.text.contains(&format!("session_id: {session_id}")),
            "{}",
            stub.text
        );
        assert!(
            stub.text.contains(&format!("request_id: {request_id}")),
            "{}",
            stub.text
        );
    }
}
