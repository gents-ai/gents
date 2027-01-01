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

fn tag_canonical_history_with_scope(
    rows: &[gents_session::session::SequencedMessage],
    resumed_request_doc_id: Option<&str>,
    effective_prune_cursor: Option<u32>,
    message_times: &RapidHashMap<String, MessageTime>,
) -> Vec<TaggedMessage> {
    rows.iter()
        .map(|row| {
            let is_runtime_context = row.is_runtime_context;
            let covered_by_prune_cursor =
                effective_prune_cursor.is_some_and(|cursor| row.sequence <= cursor);
            let current_request_context = resumed_request_doc_id.is_some_and(|doc_id| {
                row.request_doc_id.as_deref() == Some(doc_id) && is_runtime_context
            });
            TaggedMessage {
                message_time: message_times.get(&row.document_id).copied(),
                message: row.message.clone(),
                source: row.provider_source.clone(),
                physical_header: row.canonical_header_doc_id.clone(),
                block_indices: row.block_indices.clone(),
                stub_receipts: Vec::new(),
                current_request_context,
                is_runtime_context,
                covered_by_prune_cursor,
                user_request_doc_id: row.user_request_doc_id.clone(),
            }
        })
        .collect()
}

pub(crate) fn project_canonical_history_for_request(
    rows: &[gents_session::session::SequencedMessage],
    resume_same_request: bool,
    current_request_doc_id: &str,
    effective_prune_cursor: Option<u32>,
    protected_call_ids: &rapidhash::RapidHashSet<String>,
    message_times: &RapidHashMap<String, MessageTime>,
) -> anyhow::Result<Vec<TaggedMessage>> {
    use gents_loop::compaction::prune_cursor::{preserve_result_gate, MIN_RESULT_BYTES};

    let tagged = tag_canonical_history_with_scope(
        rows,
        resume_same_request.then_some(current_request_doc_id),
        effective_prune_cursor,
        message_times,
    );
    let sequences = rows.iter().map(|row| row.sequence).collect::<Vec<_>>();
    Ok(gents_loop::loop_stream::provider_view_tagged_preserving(
        tagged,
        |target| {
            let covered = effective_prune_cursor.is_some_and(|cursor| {
                sequences
                    .get(target.source_index)
                    .is_some_and(|seq| *seq <= cursor)
            });
            let protected_tool = protected_call_ids.contains(target.call_id)
                || target
                    .tool_name
                    .is_some_and(gents_tools::surface::is_prune_protected_tool);
            let below_min_bytes = target.original_bytes < MIN_RESULT_BYTES;
            preserve_result_gate(covered, protected_tool, below_min_bytes)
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

    fn sequenced(
        sequence: u32,
        request_doc_id: &str,
        is_runtime_context: bool,
        message: Message,
    ) -> SequencedMessage {
        let block_indices = match &message {
            Message::Assistant { content, .. } => (0..content.len()).collect(),
            _ => Vec::new(),
        };
        SequencedMessage {
            completion_notice: None,
            held: None,
            document_id: format!("hdr-{sequence}"),
            provider_source: None,
            canonical_header_doc_id: Some(format!("hdr-{sequence}")),
            request_doc_id: Some(request_doc_id.to_owned()),
            is_runtime_context,
            block_indices,
            sequence,
            message,
            user_request_doc_id: None,
        }
    }

    fn tool_call_msg(call_id: &str, tool_name: &str, path: &str) -> Message {
        Message::Assistant {
            request_id: None,
            id: None,
            content: vec![AssistantContent::ToolCall(ToolCall {
                raw_arguments: None,
                id: call_id.to_owned(),
                call_id: Some(call_id.to_owned()),
                function: ToolFunction {
                    name: tool_name.to_owned(),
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
    fn sticky_prune_cursor_preserves_warm_prefix_and_stubs_only_covered_eligible_results() {
        let large_prior = "prior-output-".repeat(200); // > 2048 bytes
        let small_prior = "small-output".to_owned(); // < 2048 bytes
        let large_skill = "skill-instructions-".repeat(200); // > 2048 bytes, protected
        let large_tail = "tail-output-with-content-".repeat(200); // > 2048 bytes, uncovered
        let prior_context = Message::user("<context>\nprior request context\n</context>");
        let current_context = Message::user("<context>\ncurrent request context\n</context>");

        let rows = vec![
            sequenced(1, "req-1", true, prior_context.clone()),
            sequenced(2, "req-1", false, Message::user("first user turn")),
            sequenced(3, "req-1", false, tool_call_msg("call-1", "read", "a.rs")),
            sequenced(4, "req-1", false, tool_result_msg("call-1", &large_prior)),
            sequenced(5, "req-1", false, tool_call_msg("call-2", "read", "b.rs")),
            sequenced(6, "req-1", false, tool_result_msg("call-2", &small_prior)),
            sequenced(
                7,
                "req-1",
                false,
                tool_call_msg("call-skill", "load_skill", "s1"),
            ),
            sequenced(
                8,
                "req-1",
                false,
                tool_result_msg("call-skill", &large_skill),
            ),
            sequenced(9, "req-1", false, Message::assistant("first done")),
            sequenced(10, "req-2", true, current_context.clone()),
            sequenced(11, "req-2", false, Message::user("second user turn")),
            sequenced(12, "req-2", false, tool_call_msg("call-3", "read", "c.rs")),
            sequenced(13, "req-2", false, tool_result_msg("call-3", &large_tail)),
        ];

        let message_times = RapidHashMap::default();
        let protected = rapidhash::RapidHashSet::default();

        // Warm follow-up (effective_prune_cursor = None): prior <context> and all tool results stay verbatim.
        let warm = project_canonical_history_for_request(
            &rows,
            false,
            "req-3",
            None,
            &protected,
            &message_times,
        )
        .expect("warm projection succeeds");
        let warm_dispatch = stored_history(
            HistoryReader::Dispatch,
            warm,
            |row| row.is_runtime_context,
            |row| row.current_request_context,
            |row| row.covered_by_prune_cursor,
        );
        assert_eq!(warm_dispatch.len(), rows.len());
        assert_eq!(warm_dispatch[0].message, prior_context);
        assert_eq!(
            warm_dispatch[3].message,
            tool_result_msg("call-1", &large_prior)
        );
        assert_eq!(
            warm_dispatch[12].message,
            tool_result_msg("call-3", &large_tail)
        );

        // Cold advance to sequence 9: prior <context> dropped, large unprotected call-1 stubbed,
        // small call-2 (<2 KiB) kept, protected load_skill kept, uncovered req-2 kept verbatim.
        let pruned = project_canonical_history_for_request(
            &rows,
            true,
            "req-2",
            Some(9),
            &protected,
            &message_times,
        )
        .expect("pruned projection succeeds");
        let pruned_dispatch = stored_history(
            HistoryReader::Dispatch,
            pruned,
            |row| row.is_runtime_context,
            |row| row.current_request_context,
            |row| row.covered_by_prune_cursor,
        );
        assert_eq!(
            pruned_dispatch.len(),
            rows.len() - 1,
            "only covered prior <context> at seq 1 is dropped"
        );
        // Index 2 is seq 4 (call-1 large output): stubbed with receipt.
        assert_ne!(
            pruned_dispatch[2].message,
            tool_result_msg("call-1", &large_prior)
        );
        assert!(!pruned_dispatch[2].stub_receipts.is_empty());
        // Index 4 is seq 6 (call-2 small output < 2 KiB): preserved verbatim.
        assert_eq!(
            pruned_dispatch[4].message,
            tool_result_msg("call-2", &small_prior)
        );
        assert!(pruned_dispatch[4].stub_receipts.is_empty());
        // Index 6 is seq 8 (load_skill protected tool): preserved verbatim.
        assert_eq!(
            pruned_dispatch[6].message,
            tool_result_msg("call-skill", &large_skill)
        );
        assert!(pruned_dispatch[6].stub_receipts.is_empty());
        // Index 8 is seq 10 (current_context): preserved in place.
        assert_eq!(pruned_dispatch[8].message, current_context);
        // Index 11 is seq 13 (uncovered tail tool result): preserved verbatim.
        assert_eq!(
            pruned_dispatch[11].message,
            tool_result_msg("call-3", &large_tail)
        );
    }

    /// A dispatch receipt (> 2 KiB) stays whole while uncovered; once the sticky
    /// prune cursor covers it, it is stubbed with both of its IDs preserved.
    #[test]
    fn covered_large_dispatch_receipt_stubs_with_its_ids() {
        let session_id = "86a46b8e-01f1-45da-93a0-ce4ffcbd8f74";
        let request_id = "24589644-a586-4ce7-9a5e-89a96d0004b1";
        let receipt = serde_json::json!({
            "ok": true,
            "session_id": session_id,
            "request_id": request_id,
            "tool_call_id": "call-2",
            "status": "running",
            "pad": "x".repeat(2400),
        })
        .to_string();
        let rows = vec![
            sequenced(1, "req-1", false, Message::user("first user turn")),
            sequenced(2, "req-1", false, Message::assistant("first done")),
            sequenced(3, "req-2", false, Message::user("second user turn")),
            sequenced(4, "req-2", false, tool_call_msg("call-2", "read", "b.rs")),
            sequenced(5, "req-2", false, tool_result_msg("call-2", &receipt)),
        ];
        let message_times = RapidHashMap::default();
        let protected = rapidhash::RapidHashSet::default();
        let dispatch = |cursor: Option<u32>, resume: bool, request: &str| {
            stored_history(
                HistoryReader::Dispatch,
                project_canonical_history_for_request(
                    &rows,
                    resume,
                    request,
                    cursor,
                    &protected,
                    &message_times,
                )
                .expect("projection succeeds"),
                |row| row.is_runtime_context,
                |row| row.current_request_context,
                |row| row.covered_by_prune_cursor,
            )
            .into_iter()
            .map(|row| row.message)
            .collect::<Vec<_>>()
        };

        let uncovered = dispatch(None, true, "req-2");
        assert_eq!(
            uncovered.last(),
            Some(&tool_result_msg("call-2", &receipt)),
            "uncovered receipt stays verbatim"
        );

        let covered = dispatch(Some(5), false, "req-3");
        let Some(Message::User { content }) = covered.last() else {
            panic!("the receipt row is last: {covered:?}");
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
