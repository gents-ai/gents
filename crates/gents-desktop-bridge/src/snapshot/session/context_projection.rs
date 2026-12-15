use super::*;

pub(super) fn usize_to_i64(value: usize) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

/// Desktop context meter estimate only; provider admission never consumes it.
fn display_json_token_estimate<T>(value: &T) -> usize
where
    T: serde::Serialize,
{
    serde_json::to_vec(value)
        .map(|encoded| encoded.len() / 4)
        .unwrap_or_default()
}

fn configured_context_window(
    store: &gents_observe::client_projection::store::ClientStore,
    profile: Option<&gents_documents::InferenceProfile>,
) -> Result<usize, String> {
    let Some(profile) = profile else {
        return Ok(gents_inference::resolved::DEFAULT_CONTEXT_WINDOW);
    };
    let Some(backend) = store
        .inference_backends
        .iter()
        .find(|row| row.backend_id == profile.backend_id && row.node_did == profile.node_did)
    else {
        return Ok(profile
            .context_window
            .and_then(|value| usize::try_from(value).ok())
            .unwrap_or(gents_inference::resolved::DEFAULT_CONTEXT_WINDOW));
    };
    let observation = store
        .backend_observations
        .iter()
        .find(|observation| observation.backend_id == backend.backend_id);
    let advertised_model =
        gents_inference::resolved::advertised_model_for_profile(backend, profile, observation)
            .map_err(|error| error.to_string())?;
    gents_inference::resolved::ResolvedInference {
        backend: backend.clone(),
        profile: profile.clone(),
        sampling: None,
        execution: None,
        retry_policy: None,
        advertised_model,
    }
    .context_window()
    .map_err(|error| error.to_string())
}

pub(super) fn build_session_context_view(
    store: &gents_observe::client_projection::store::ClientStore,
    context_store: &gents_observe::client_projection::store::ClientStore,
    node_did: Option<&str>,
    agent_did: Option<&str>,
    session_id: &str,
    durable_messages: Vec<(Option<i64>, Message)>,
    transcript_totals_exact: bool,
) -> SessionContextView {
    let agent = agent_did.and_then(|agent_did| {
        let mut matching = store.agents.iter().filter(|row| {
            row.agent_did == agent_did && node_did.is_none_or(|node_did| row.node_did == node_did)
        });
        let agent = matching.next();
        matching.next().is_none().then_some(agent).flatten()
    });
    let inference_profile = agent.and_then(|agent| {
        store.inference_profiles.iter().find(|row| {
            row.profile_id == agent.inference_profile_id && row.node_did == agent.node_did
        })
    });
    let selected_provider_profile = inference_profile
        .and_then(|profile| {
            store.inference_backends.iter().find(|backend| {
                backend.backend_id == profile.backend_id && backend.node_did == profile.node_did
            })
        })
        .map(|backend| {
            gents_loop::provider_input::ProviderInputProfile::resolve(
                backend.provider_kind,
                gents_loop::openai_wire::OpenAiWireApi::effective_for_provider(
                    backend.provider_kind,
                    backend.openai_wire_api,
                ),
            )
        });
    let context = agent
        .and_then(|agent| agent.context_id.as_deref().map(|id| (agent, id)))
        .and_then(|(agent, context_id)| {
            store
                .contexts
                .iter()
                .find(|row| row.context_id == context_id && row.node_did == agent.node_did)
        });
    let compaction = context
        .and_then(|context| context.compaction_id.as_deref().map(|id| (context, id)))
        .and_then(|(context, compaction_id)| {
            store
                .compactions
                .iter()
                .find(|row| row.compaction_id == compaction_id && row.node_did == context.node_did)
        });
    let (context_window, context_window_error) =
        match configured_context_window(store, inference_profile) {
            Ok(window) => (window, None),
            Err(error) => (
                gents_inference::resolved::DEFAULT_CONTEXT_WINDOW,
                Some(error),
            ),
        };
    let compaction_threshold = compaction
        .and_then(|compaction| compaction.threshold)
        .unwrap_or(gents_inference::resolved::DEFAULT_COMPACTION_THRESHOLD);
    let compaction_strategy = compaction
        .map(|compaction| compaction.strategy.as_str().to_string())
        .unwrap_or_else(|| {
            gents_inference::compaction::CompactionStrategy::default()
                .as_str()
                .to_string()
        });

    let mut compaction_rows = context_store
        .compaction_entries
        .iter()
        .filter(|row| row.session_id.as_deref() == Some(session_id))
        .collect::<Vec<_>>();
    compaction_rows.sort_by(|left, right| {
        left.sequence
            .unwrap_or_default()
            .cmp(&right.sequence.unwrap_or_default())
            .then_with(|| left.created_at.cmp(&right.created_at))
            .then_with(|| left.compaction_key.cmp(&right.compaction_key))
    });

    let durable_messages = durable_messages
        .into_iter()
        .map(|(sequence, message)| {
            let sized = match gents_loop::provider_input::stand_in(&message) {
                std::borrow::Cow::Owned(sized) => Some(sized),
                std::borrow::Cow::Borrowed(_) => None,
            };
            (sequence, sized.unwrap_or(message))
        })
        .collect::<Vec<_>>();
    let durable_message_count = durable_messages.len();
    let durable_message_refs = durable_messages
        .iter()
        .map(|(_, message)| message)
        .collect::<Vec<_>>();
    let estimated_durable_tokens = display_json_token_estimate(&durable_message_refs);
    let total_compacted_messages = compaction_rows.iter().fold(0_usize, |total, row| {
        total.saturating_add(
            row.messages_compacted
                .and_then(|value| usize::try_from(value).ok())
                .unwrap_or_default(),
        )
    });
    let compacted_through_sequence = compaction_rows
        .last()
        .and_then(|row| row.compacted_through_sequence);
    let usable_cursor = compacted_through_sequence.filter(|cursor| {
        *cursor >= 0
            && durable_messages
                .iter()
                .all(|(sequence, _)| sequence.is_some_and(|sequence| sequence >= 0))
    });
    let provider_input = durable_messages
        .into_iter()
        .filter(|(sequence, _)| {
            usable_cursor.is_none_or(|cursor| sequence.is_some_and(|sequence| sequence > cursor))
        })
        .map(|(_, message)| message)
        .collect::<Vec<_>>();
    let display_profile = selected_provider_profile
        .unwrap_or(gents_loop::provider_input::ProviderInputProfile::OpenAiChatCompletions);
    let (active_provider_messages, _, _) =
        gents_inference::compaction::provider_view(display_profile, provider_input);
    let summaries = compaction_rows
        .iter()
        .filter_map(|row| row.summary.clone())
        .map(gents_inference::compaction::bounded_summary)
        .collect::<Vec<_>>();
    let displayed_provider_messages = gents_loop::prompt::compaction_summary_message(&summaries)
        .into_iter()
        .chain(active_provider_messages.iter().cloned())
        .collect::<Vec<_>>();
    let estimated_conversation_tokens = display_json_token_estimate(&displayed_provider_messages);
    let compactions = compaction_rows
        .into_iter()
        .map(|row| SessionCompactionView {
            created_at: normalize_optional(row.created_at.as_deref()),
            ..super::session_compaction_view(row)
        })
        .collect();

    SessionContextView {
        transcript_totals_exact: Some(transcript_totals_exact),
        estimated_durable_tokens: usize_to_i64(estimated_durable_tokens),
        estimated_conversation_tokens: usize_to_i64(estimated_conversation_tokens),
        context_window: usize_to_i64(context_window),
        context_window_error,
        compaction_threshold,
        compaction_threshold_tokens: usize_to_i64(
            gents_loop::provider_input::budget::threshold_budget(
                context_window,
                compaction_threshold,
            ),
        ),
        compaction_strategy,
        durable_message_count: usize_to_i64(durable_message_count),
        provider_message_count: usize_to_i64(active_provider_messages.len()),
        total_compacted_messages: usize_to_i64(total_compacted_messages),
        session_compaction_count: None,
        request_reduction_history_loaded: false,
        compactions,
        last_request: None,
    }
}

pub(super) fn build_session_context_from_stores(
    store: &ClientStore,
    context_store: &ClientStore,
    node_did: Option<&str>,
    agent_did: Option<&str>,
    session_id: &str,
    transcript_totals_exact: bool,
) -> SessionContextView {
    let transcript = node_did.map_or_else(
        || context_store.transcript(session_id),
        |node_did| context_store.transcript_for_node(session_id, node_did),
    );
    let observed_segments = transcript
        .output_segments
        .iter()
        .map(
            |row| gents_protocol::output::reconstruction::ObservedSegment {
                doc_id: &row.doc_id,
                segment: &row.segment,
            },
        )
        .collect::<Vec<_>>();
    let observed_header_count = transcript.messages.len();
    let durable_messages = transcript
        .messages
        .into_iter()
        .filter_map(|row| {
            gents_protocol::output::reconstruction::reconstruct_message(
                &observed_segments,
                &[],
                &[],
                &row.message,
            )
            .ok()
            .map(|message| (Some(i64::from(row.message.sequence)), message))
        })
        .collect::<Vec<_>>();
    let durable_message_count = durable_messages.len();
    build_session_context_view(
        store,
        context_store,
        node_did,
        agent_did,
        session_id,
        durable_messages,
        transcript_totals_exact && durable_message_count == observed_header_count,
    )
}

pub fn attach_last_request_context(
    snapshot: &mut DesktopSessionSnapshot,
    request_id: String,
    call_id: String,
    call_sequence: i64,
    accounting: gents_protocol::rendered_request::ContextAccounting,
) {
    use crate::types::{SessionContextComponentsView, SessionRequestContextView};

    let reason = serde_json::to_value(accounting.compaction_reason)
        .ok()
        .and_then(|value| value.as_str().map(ToOwned::to_owned))
        .unwrap_or_else(|| "unknown".to_string());
    let components = accounting.calibrated_components();
    snapshot.context.last_request = Some(SessionRequestContextView {
        request_id,
        call_id,
        call_sequence,
        turn_index: usize_to_i64(accounting.turn_index),
        attempt: i64::from(accounting.attempt),
        estimator: accounting.estimator,
        estimated_input_tokens: usize_to_i64(accounting.estimated_input_tokens),
        context_window: usize_to_i64(accounting.context_window),
        compaction_threshold_tokens: usize_to_i64(accounting.compaction_threshold_tokens),
        configured_max_output_tokens: accounting
            .configured_max_output_tokens
            .and_then(|value| i64::try_from(value).ok()),
        effective_max_output_tokens: accounting
            .effective_max_output_tokens
            .and_then(|value| i64::try_from(value).ok()),
        compaction_reason: reason,
        pre_compaction_input_tokens: accounting.pre_compaction_input_tokens.map(usize_to_i64),
        components: SessionContextComponentsView {
            messages: usize_to_i64(components.messages),
            documents: usize_to_i64(components.documents),
            tool_schemas: usize_to_i64(components.tool_schemas),
            additional_parameters: usize_to_i64(components.additional_parameters),
            output_schema: usize_to_i64(components.output_schema),
        },
    });
}

#[cfg(test)]
mod order_profile_tests {
    use super::*;

    #[test]
    fn the_meter_counts_a_stored_file_by_its_own_length() {
        use base64::Engine;
        let file = gents_protocol::request_input::RequestAttachment {
            name: "file.png".into(),
            media_type: "image/png".into(),
            data: base64::engine::general_purpose::STANDARD.encode([b'y'; 60_000]),
        };
        let meter = |part| {
            let store = ClientStore::default();
            let message = Message::User {
                content: vec![gents_protocol::message::UserContent::text("look"), part],
            };
            let messages = vec![(Some(1), message)];
            let view =
                build_session_context_view(&store, &store, None, None, "session", messages, true);
            (
                view.estimated_durable_tokens,
                view.estimated_conversation_tokens,
            )
        };
        let inline = meter(file.to_content());
        assert!(inline.0 > 20_000);
        assert_eq!(
            meter(file.freeze().unwrap().reference().to_content()),
            inline
        );
    }

    use gents_observe::client_projection::store::ClientStoreRows;
    use gents_protocol::message::{AssistantContent, Reasoning, ReasoningContent};

    #[test]
    fn partial_store_display_meter_matches_configured_grouped_and_native_order() {
        let agent = serde_json::from_value(serde_json::json!({
            "agent_did": "agent", "node_did": "did:test:meter", "creation_nonce": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "inference_profile_id": "profile"
        }))
        .expect("agent");
        let profile = serde_json::from_value(serde_json::json!({
            "profile_id": "profile", "node_did": "did:test:meter",
            "backend_id": "backend", "model_name": "model"
        }))
        .expect("profile");
        let base = ClientStoreRows {
            agents: vec![agent],
            inference_profiles: vec![profile],
            ..ClientStoreRows::default()
        };
        let messages = vec![
            (
                Some(1),
                Message::Assistant {
                    request_id: None,
                    id: Some("assistant".into()),
                    content: vec![
                        AssistantContent::Reasoning(Reasoning {
                            id: Some("thinking".into()),
                            content: vec![ReasoningContent::Text {
                                text: "native first".into(),
                                signature: Some("signed".into()),
                            }],
                        }),
                        AssistantContent::text("text after thinking"),
                    ],
                },
            ),
            (Some(2), Message::user("follow up")),
        ];
        let context = |rows: ClientStoreRows| {
            let store = ClientStore::from_rows(rows);
            build_session_context_view(
                &store,
                &store,
                Some("did:test:meter"),
                Some("agent"),
                "session",
                messages.clone(),
                true,
            )
        };
        let partial = context(base.clone());
        let backend = |provider_kind: &str| {
            serde_json::from_value(serde_json::json!({
                "backend_id": "backend", "node_did": "did:test:meter",
                "name": "Backend", "provider_kind": provider_kind,
                "endpoint": "http://localhost:8000/v1",
                "auth": {"kind": "unauthenticated"}
            }))
            .expect("backend")
        };
        let mut grouped_rows = base.clone();
        grouped_rows
            .inference_backends
            .push(backend("OpenAiCompatible"));
        let grouped = context(grouped_rows);
        let mut native_rows = base;
        native_rows
            .inference_backends
            .push(backend("ClaudeCliSubscription"));
        let native = context(native_rows);

        assert_eq!(
            partial.provider_message_count,
            grouped.provider_message_count
        );
        assert_eq!(
            partial.provider_message_count,
            native.provider_message_count
        );
        assert_eq!(
            partial.estimated_conversation_tokens,
            grouped.estimated_conversation_tokens
        );
        assert_eq!(
            partial.estimated_conversation_tokens,
            native.estimated_conversation_tokens
        );
    }
}
