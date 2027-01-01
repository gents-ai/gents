use super::tagged_history::{tagged_from_sourced, SourceTagError};
use super::*;
use crate::claude_messages_body::{ReasoningWitness, ReplayIssuer, ReplayOrigin};
use gents_protocol::message::Text;

fn provider_tag(turn_index: u32) -> ReplayTag {
    ReplayTag {
        request_doc_id: "request".into(),
        source: OutputSource::ProviderTurn {
            scope: "inference.1".parse().unwrap(),
            turn_index,
            attempt: 0,
        },
    }
}

#[nuclei::test]
async fn repeated_sources_are_resolved_once_per_selection() {
    let tag = ReplayTag {
        request_doc_id: "request".into(),
        source: OutputSource::ProviderTurn {
            scope: "inference.1".parse().unwrap(),
            turn_index: 0,
            attempt: 0,
        },
    };
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let observed = calls.clone();
    let expected = vec![tag.clone()];
    let replay = LoopReplayInput {
        resolve: Some(Arc::new(move |requested| {
            assert_eq!(requested, expected);
            observed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async { Ok(Vec::new()) })
        })),
        ..LoopReplayInput::default()
    };
    assert!(resolve_replay_evidence(&replay, &[tag.clone(), tag])
        .await
        .unwrap()
        .is_empty());
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
}

fn evidence_row(tag: &ReplayTag, header: &str, reasoning: ReasoningWitness) -> ReplayEvidenceRow {
    ReplayEvidenceRow {
        tag: tag.clone(),
        evidence: ResolvedReplayEvidence {
            origin: ReplayOrigin::AcceptedProvider,
            reasoning,
            issuer: ReplayIssuer {
                family: "claude".into(),
                endpoint: "https://provider.test".into(),
            },
            wire: crate::claude_messages_body::ReplayWire::ClaudeMessages,
            physical_header: header.to_owned(),
            complete: true,
            captured: None,
        },
    }
}

fn counting_resolver(
    rows: Vec<ReplayEvidenceRow>,
    expected: Vec<ReplayTag>,
    calls: Arc<std::sync::atomic::AtomicUsize>,
) -> crate::loop_stream::ReplayEvidenceResolver {
    Arc::new(move |requested| {
        assert_eq!(
            requested, expected,
            "the resolver sees only unresolved tags"
        );
        calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let rows = rows.clone();
        Box::pin(async move { Ok(rows) })
    })
}

fn armed_seed(rows: Vec<ReplayEvidenceRow>) -> ReplayEstimateSeed {
    let seed = ReplayEstimateSeed::default();
    seed.arm();
    seed.record(rows);
    seed
}

fn headers_of(rows: &[ReplayEvidenceRow]) -> Vec<&str> {
    rows.iter()
        .map(|row| row.evidence.physical_header.as_str())
        .collect()
}

#[nuclei::test]
async fn seeded_lookup_resolves_only_uncovered_tags_once_and_filters_subsets() {
    let tag0 = provider_tag(0);
    let tag1 = provider_tag(1);
    let row0 = evidence_row(&tag0, "header-0", Vec::new());
    let row1 = evidence_row(&tag1, "header-1", Vec::new());

    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let partial = LoopReplayInput {
        resolve: Some(counting_resolver(
            vec![row1.clone()],
            vec![tag1.clone()],
            calls.clone(),
        )),
        estimate_seed: Some(armed_seed(vec![row0.clone()])),
        ..LoopReplayInput::default()
    };
    let served = resolve_replay_evidence(&partial, &[tag0.clone(), tag1.clone()])
        .await
        .unwrap();
    assert_eq!(headers_of(&served), ["header-0", "header-1"]);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);

    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let once = LoopReplayInput {
        resolve: Some(counting_resolver(
            vec![row0.clone()],
            vec![tag0.clone()],
            calls.clone(),
        )),
        estimate_seed: Some(armed_seed(vec![row0.clone()])),
        ..LoopReplayInput::default()
    };
    resolve_replay_evidence(&once, std::slice::from_ref(&tag0))
        .await
        .unwrap();
    let re_resolved = resolve_replay_evidence(&once, std::slice::from_ref(&tag0))
        .await
        .unwrap();
    assert_eq!(headers_of(&re_resolved), ["header-0"]);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);

    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let subset = LoopReplayInput {
        resolve: Some(counting_resolver(Vec::new(), vec![], calls.clone())),
        estimate_seed: Some(armed_seed(vec![row0, row1])),
        ..LoopReplayInput::default()
    };
    let served = resolve_replay_evidence(&subset, &[tag0]).await.unwrap();
    assert_eq!(headers_of(&served), ["header-0"]);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
}

fn replay_assembly_config() -> LoopConfig {
    let mut config = crate::test_support::owned_loop::test_loop_config();
    config.provider_input_counter = Arc::new(crate::provider_input::ProviderInputCounter::new(
        crate::backend_provider::BackendProviderKind::ClaudeCliSubscription,
        crate::openai_wire::OpenAiWireApi::ChatCompletions,
        "test-model",
    ));
    config.preamble = None;
    config.max_turns = 4;
    config
}

fn assistant_with(request_id: Option<&str>, call: Option<(&str, &str)>) -> Message {
    Message::Assistant {
        id: Some("msg_x".into()),
        request_id: request_id.map(str::to_owned),
        content: vec![match call {
            Some((id, raw)) => {
                let mut call = gents_protocol::message::ToolCall::new(
                    id.into(),
                    gents_protocol::message::ToolFunction::new("t".into(), serde_json::json!({})),
                );
                call.raw_arguments = Some(raw.to_owned());
                AssistantContent::ToolCall(call)
            }
            None => AssistantContent::text("answer"),
        }],
    }
}

fn request_ids_and_raw_tool_text(
    request: &crate::provider::completion::CompletionRequest,
) -> (Vec<&str>, Vec<(&str, &str)>) {
    let mut request_ids = Vec::new();
    let mut raw = Vec::new();
    for message in &request.chat_history {
        let Message::Assistant {
            request_id,
            content,
            ..
        } = message
        else {
            continue;
        };
        request_ids.extend(request_id.as_deref());
        raw.extend(content.iter().filter_map(|block| match block {
            AssistantContent::ToolCall(call) => {
                Some((call.id.as_str(), call.raw_arguments.as_deref()?))
            }
            _ => None,
        }));
    }
    (request_ids, raw)
}

#[nuclei::test]
async fn assembled_history_keeps_the_request_ids_and_raw_tool_text() {
    let config = replay_assembly_config();
    let history = vec![
        Message::user("one"),
        assistant_with(Some("req_1"), Some(("c1", "{ }"))),
        Message::User {
            content: vec![gents_protocol::message::UserContent::tool_result(
                "c1",
                vec![gents_protocol::message::ToolResultContent::text("ok")],
            )],
        },
        assistant_with(Some("req_2"), None),
        Message::user("two"),
    ];
    let request = super::build_request(Message::user("three"), &history, &[], &[], &config)
        .await
        .unwrap();
    assert_eq!(
        request_ids_and_raw_tool_text(&request),
        (vec!["req_1", "req_2"], vec![("c1", "{ }")])
    );

    // A prior in-loop assistant row is the latest in the history being sent.
    let prior = vec![assistant_with(Some("req_3"), None)];
    let request = super::build_request(Message::user("three"), &history, &prior, &[], &config)
        .await
        .unwrap();
    assert_eq!(
        request_ids_and_raw_tool_text(&request).0,
        ["req_1", "req_2", "req_3"]
    );

    // The rebuilt request after compaction carries only what the new history holds.
    let mut rebuilt = super::build_request(Message::user("three"), &history, &[], &[], &config)
        .await
        .unwrap();
    super::replace_core_chat_history(
        &mut rebuilt,
        &config,
        &[TaggedMessage::unassociated(Message::user("summary"))],
        &[TaggedMessage::unassociated(Message::user("three"))],
        &[],
    )
    .await
    .unwrap();
    assert_eq!(
        request_ids_and_raw_tool_text(&rebuilt),
        (Vec::new(), Vec::new())
    );
}

#[nuclei::test]
async fn cross_provider_tool_identity_reaches_dispatch_and_rebuilt_history() {
    use crate::backend_provider::BackendProviderKind;
    use crate::provider_input::tool_call_identity_tests::{
        body_identities, counter, messages, observed_identities,
    };
    use gents_lean_vocab::families::provider_tool_identity_assembled::IdentityWire;
    let cases = gents_lean_vocab::families::provider_tool_identity_assembled::cases();
    for case in &cases {
        let identities = case
            .input
            .input
            .iter()
            .map(|wire| {
                (
                    wire.id.clone(),
                    wire.call_id.clone(),
                    wire.message_id.clone(),
                )
            })
            .collect::<Vec<_>>();
        let original = messages(&identities, case.input.has_reasoning);
        let prompt = original.last().unwrap().clone();
        let history = &original[..original.len() - 1];
        let mut bodies = Vec::new();
        for provider in [
            BackendProviderKind::OpenAiCompatible,
            BackendProviderKind::ChatGptCodex,
            BackendProviderKind::XaiGrokOAuth,
        ] {
            let mut config = replay_assembly_config();
            config.provider_input_counter = Arc::new(counter(provider));
            config.preamble = Some("System instructions".into());
            let mut request = super::build_request(prompt.clone(), history, &[], &[], &config)
                .await
                .unwrap();
            let dispatch_body = |request: &crate::provider::completion::CompletionRequest| {
                use crate::openai_responses_wire::{request_body, ResponsesDialect};
                let dialect = match provider {
                    BackendProviderKind::OpenAiCompatible => ResponsesDialect::OpenAi,
                    BackendProviderKind::ChatGptCodex => ResponsesDialect::ChatGptCodex,
                    _ => ResponsesDialect::Xai,
                };
                let mut body = request_body("test-model", request, dialect).unwrap();
                if provider == BackendProviderKind::ChatGptCodex {
                    if let Some(patched) = crate::provider_patches::patch_instructions_body(
                        &serde_json::to_vec(&body).unwrap(),
                    ) {
                        body = serde_json::from_slice(&patched).unwrap();
                    }
                }
                body
            };
            let dispatched = dispatch_body(&request);
            assert_eq!(
                body_identities(
                    &config
                        .provider_input_counter
                        .project_body(&request)
                        .unwrap()
                ),
                body_identities(&dispatched),
                "{provider:?}"
            );
            super::replace_core_chat_history(
                &mut request,
                &config,
                &history
                    .iter()
                    .cloned()
                    .map(TaggedMessage::unassociated)
                    .collect::<Vec<_>>(),
                &[TaggedMessage::unassociated(prompt.clone())],
                &[],
            )
            .await
            .unwrap();
            assert_eq!(
                body_identities(&dispatch_body(&request)),
                body_identities(&dispatched),
                "{provider:?}"
            );
            assert_eq!(original, messages(&identities, case.input.has_reasoning));
            bodies.push(dispatched);
        }
        case.check(
            observed_identities(&bodies[0], &bodies[1], &bodies[2])
                .into_iter()
                .zip(&identities)
                .map(|(observed, (_, _, message_id))| IdentityWire {
                    id: observed.id,
                    call_id: observed.call_id,
                    openai_item_id: observed.openai_item_id,
                    message_id: message_id.clone(),
                    openai_message_id: observed.openai_message_id,
                })
                .collect(),
        );
    }
}

async fn producing_capture(
    config: &LoopConfig,
    content: &[AssistantContent],
) -> ResolvedReplayEvidence {
    use crate::claude_messages_body::ReplayWire;
    let producing = super::build_request(Message::user("prompt"), &[], &[], &[], config)
        .await
        .expect("producing request builds");
    let body = config
        .provider_input_counter
        .project_body(&producing)
        .expect("producing body projects");
    ResolvedReplayEvidence {
        reasoning: crate::claude_messages_body::reasoning_witness(content),
        captured: Some(
            crate::provider_input::replay_frontier::flatten(&body, ReplayWire::ClaudeMessages)
                .expect("producing body flattens"),
        ),
        ..evidence_row(&provider_tag(0), "header", Vec::new()).evidence
    }
}

fn replay_assembly_content() -> Vec<AssistantContent> {
    use gents_protocol::message::{Reasoning, Text};
    vec![
        AssistantContent::Reasoning(Reasoning::new_with_signature(
            "thinking",
            Some("sig".into()),
        )),
        AssistantContent::Text(Text {
            text: "visible".into(),
        }),
    ]
}

fn replay_assembly_history(tag: &ReplayTag) -> Vec<TaggedMessage> {
    vec![
        TaggedMessage::unassociated(Message::user("prompt")),
        TaggedMessage {
            message_time: None,
            message: Message::Assistant {
                request_id: None,
                id: None,
                content: replay_assembly_content(),
            },
            source: Some(tag.clone()),
            physical_header: Some("header".into()),
            block_indices: vec![0, 1],
            stub_receipts: Vec::new(),
            current_request_context: false,
            is_runtime_context: false,
            covered_by_prune_cursor: false,
            user_request_doc_id: None,
        },
    ]
}

#[nuclei::test]
async fn a_seeded_dispatch_assembles_the_same_request_as_a_fresh_resolution() {
    let tag = provider_tag(0);
    let config = replay_assembly_config();
    let issuer = ReplayIssuer {
        family: "claude".into(),
        endpoint: "https://provider.test".into(),
    };
    let evidence = producing_capture(&config, &replay_assembly_content()).await;
    let rows = vec![ReplayEvidenceRow {
        tag: tag.clone(),
        evidence,
    }];
    let fresh_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let fresh = LoopReplayInput {
        issuer: Some(issuer.clone()),
        wire: Some(crate::claude_messages_body::ReplayWire::ClaudeMessages),
        resolve: Some(counting_resolver(
            rows.clone(),
            vec![tag.clone()],
            fresh_calls.clone(),
        )),
        ..LoopReplayInput::default()
    };
    let seeded_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seeded = LoopReplayInput {
        issuer: Some(issuer),
        wire: Some(crate::claude_messages_body::ReplayWire::ClaudeMessages),
        resolve: Some(counting_resolver(
            rows.clone(),
            vec![tag.clone()],
            seeded_calls.clone(),
        )),
        estimate_seed: Some(armed_seed(rows)),
        ..LoopReplayInput::default()
    };

    let mut fresh_history = replay_assembly_history(&tag);
    let mut fresh_new = vec![TaggedMessage::unassociated(Message::user("next"))];
    let fresh_request =
        assemble_provider_request(&mut fresh_history, &mut fresh_new, &[], &config, &fresh)
            .await
            .unwrap();
    let mut seeded_history = replay_assembly_history(&tag);
    let mut seeded_new = vec![TaggedMessage::unassociated(Message::user("next"))];
    let seeded_request =
        assemble_provider_request(&mut seeded_history, &mut seeded_new, &[], &config, &seeded)
            .await
            .unwrap();

    assert_eq!(
        fresh_calls.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the fresh pass crosses the resolver once"
    );
    assert_eq!(
        seeded_calls.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "the seeded dispatch crosses the resolver zero times"
    );
    assert_eq!(
        format!("{fresh_request:?}"),
        format!("{seeded_request:?}"),
        "seeding changes no byte of the assembled provider request"
    );
    let body = config
        .provider_input_counter
        .project_body(&fresh_request)
        .unwrap();
    let flat = crate::provider_input::replay_frontier::flatten(
        &body,
        crate::claude_messages_body::ReplayWire::ClaudeMessages,
    )
    .unwrap();
    assert!(
        flat.iter().any(|item| matches!(
            item,
            crate::provider_input::replay_frontier::FlatItem::Reasoning(_)
        )),
        "the fixture keeps the replayed reasoning so the comparison is not vacuous"
    );
}

/// Whether Claude still receives the reasoning of the turn that answered
/// `earlier`, once `next` is asked. Each turn is a request of its own.
async fn reasoning_survives(
    file: &gents_protocol::request_input::RequestAttachment,
    earlier: &[Message],
    next: Message,
) -> bool {
    use crate::claude_messages_body::ReplayWire;
    use crate::request_files::RequestFiles;
    use crate::test_support::doubles::StoredFiles;
    let turn = || {
        let mut config = replay_assembly_config();
        let stored = StoredFiles::new(vec![file.clone().freeze().unwrap()]);
        config.provider_call.files = Some(Arc::new(RequestFiles::new(stored)));
        config
    };
    let (prompt, history) = earlier.split_last().unwrap();
    let answered = turn();
    let request = super::build_request(prompt.clone(), history, &[], &[], &answered)
        .await
        .unwrap();
    let counter = &answered.provider_input_counter;
    let mut record = counter.project_body(&request).unwrap();
    answered
        .provider_call
        .files
        .unwrap()
        .name_known(&mut record);
    let captured =
        crate::provider_input::replay_frontier::flatten(&record, ReplayWire::ClaudeMessages);

    let tag = provider_tag(0);
    let config = turn();
    let evidence = ResolvedReplayEvidence {
        captured: Some(captured.unwrap()),
        ..producing_capture(&config, &replay_assembly_content()).await
    };
    let replay = LoopReplayInput {
        issuer: Some(evidence.issuer.clone()),
        wire: Some(ReplayWire::ClaudeMessages),
        resolve: Some(counting_resolver(
            vec![ReplayEvidenceRow {
                tag: tag.clone(),
                evidence,
            }],
            vec![tag.clone()],
            Arc::default(),
        )),
        ..LoopReplayInput::default()
    };
    let mut history = earlier
        .iter()
        .cloned()
        .map(TaggedMessage::unassociated)
        .chain(replay_assembly_history(&tag).pop())
        .collect();
    let mut new_messages = vec![TaggedMessage::unassociated(next)];
    let request = assemble_provider_request(&mut history, &mut new_messages, &[], &config, &replay)
        .await
        .unwrap();
    let body = config
        .provider_input_counter
        .project_body(&request)
        .unwrap()
        .to_string();
    assert!(body.contains(&file.data) && !body.contains("gents-attachment:"));
    body.contains("\"signature\":\"sig\"")
}

#[nuclei::test]
async fn a_tool_image_equal_to_a_later_attachment_stays_in_full() {
    use base64::Engine;
    use gents_protocol::message::{
        DocumentSourceKind, Image, ImageMediaType, ToolResultContent, UserContent,
    };
    let file = gents_protocol::request_input::RequestAttachment {
        name: "shot.png".into(),
        media_type: "image/png".into(),
        data: base64::engine::general_purpose::STANDARD.encode(b"\x89PNG\r\n\x1a\nthe pixels"),
    };
    let attached = Message::User {
        content: vec![file.clone().freeze().unwrap().reference().to_content()],
    };
    let shown = ToolResultContent::Image(Image {
        data: DocumentSourceKind::Base64(file.data.clone()),
        media_type: Some(ImageMediaType::Png),
        detail: None,
        additional_params: None,
    });
    let by_tool = [
        Message::user("show it"),
        assistant_with(None, Some(("c1", "{}"))),
        Message::User {
            content: vec![UserContent::tool_result("c1", vec![shown])],
        },
    ];
    assert!(reasoning_survives(&file, &by_tool, attached.clone()).await);
    assert!(reasoning_survives(&file, &[attached], Message::user("next")).await);
}

#[nuclei::test]
async fn reasoning_identity_matches_the_lean_model() {
    for case in
        gents_lean_vocab::families::request_assembly_reasoning_identity::cases::<String, String>()
    {
        let tag = provider_tag(0);
        let config = replay_assembly_config();
        let mut evidence = producing_capture(&config, &replay_assembly_content()).await;
        evidence.origin = match case.input.origin.as_str() {
            "accepted_provider" => ReplayOrigin::AcceptedProvider,
            "recovered_provider" => ReplayOrigin::RecoveredProvider,
            other => panic!("unknown origin {other}"),
        };
        evidence.complete = case.input.complete;
        let replay = LoopReplayInput {
            issuer: Some(evidence.issuer.clone()),
            wire: Some(crate::claude_messages_body::ReplayWire::ClaudeMessages),
            resolve: Some(counting_resolver(
                vec![ReplayEvidenceRow {
                    tag: tag.clone(),
                    evidence,
                }],
                vec![tag.clone()],
                Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            )),
            ..LoopReplayInput::default()
        };
        let mut history = replay_assembly_history(&tag);
        let Message::Assistant { content, .. } = &mut history[1].message else {
            panic!("assistant row")
        };
        *content = case
            .input
            .content
            .iter()
            .map(|block| match block.as_str() {
                "reasoning" => replay_assembly_content()[0].clone(),
                "text" => replay_assembly_content()[1].clone(),
                other => panic!("unknown block {other}"),
            })
            .collect();
        history[1].block_indices = (0..content.len()).collect();
        if !case.input.has_identity {
            history[1].physical_header = None;
            history[1].block_indices.clear();
        }
        let mut next = vec![TaggedMessage::unassociated(Message::user("next"))];
        let request = assemble_provider_request(&mut history, &mut next, &[], &config, &replay)
            .await
            .unwrap();
        let body = config
            .provider_input_counter
            .project_body(&request)
            .unwrap();
        let flat = crate::provider_input::replay_frontier::flatten(
            &body,
            crate::claude_messages_body::ReplayWire::ClaudeMessages,
        )
        .unwrap();
        let Message::Assistant { content, .. } = &history[1].message else {
            panic!("assistant row")
        };
        case.check(
            gents_lean_vocab::families::request_assembly_reasoning_identity::IdentityObservation {
                reasoning_replayed: flat.iter().any(|item| {
                    matches!(
                        item,
                        crate::provider_input::replay_frontier::FlatItem::Reasoning(_)
                    )
                }),
                retained: content
                    .iter()
                    .map(|block| match block {
                        AssistantContent::Reasoning(_) => "reasoning".to_string(),
                        AssistantContent::Text(_) => "text".to_string(),
                        other => panic!("unexpected block {other:?}"),
                    })
                    .collect(),
            },
        );
    }
}

#[test]
fn stripping_all_reasoning_keeps_ordinary_blocks_and_their_indices() {
    let reasoning = |text: &str| {
        AssistantContent::Reasoning(gents_protocol::message::Reasoning::new_with_signature(
            text,
            Some(format!("sig-{text}")),
        ))
    };
    let mut rows = vec![
        TaggedMessage {
            message_time: None,
            message: Message::Assistant {
                request_id: None,
                id: None,
                content: vec![reasoning("only")],
            },
            source: Some(provider_tag(0)),
            physical_header: Some("header-0".into()),
            block_indices: vec![0],
            stub_receipts: Vec::new(),
            current_request_context: false,
            is_runtime_context: false,
            covered_by_prune_cursor: false,
            user_request_doc_id: None,
        },
        TaggedMessage {
            message_time: None,
            message: Message::Assistant {
                request_id: None,
                id: None,
                content: vec![
                    reasoning("a"),
                    AssistantContent::Text(Text {
                        text: "visible".into(),
                    }),
                    reasoning("b"),
                ],
            },
            source: Some(provider_tag(1)),
            physical_header: Some("header-1".into()),
            block_indices: vec![0, 1, 2],
            stub_receipts: Vec::new(),
            current_request_context: false,
            is_runtime_context: false,
            covered_by_prune_cursor: false,
            user_request_doc_id: None,
        },
        TaggedMessage::unassociated(Message::user("next")),
    ];
    strip_all_reasoning(&mut rows);
    assert_eq!(
        rows.len(),
        2,
        "reasoning-only assistant row must be dropped"
    );
    let Message::Assistant { content, .. } = &rows[0].message else {
        panic!("assistant row")
    };
    assert!(matches!(content.as_slice(), [AssistantContent::Text(text)] if text.text == "visible"));
    assert_eq!(rows[0].block_indices, [1]);
    assert_eq!(rows[1].message, Message::user("next"));
}

#[nuclei::test]
async fn unpaired_tool_call_with_reasoning_leaves_no_ghost_assistant_on_openai_wire() {
    use crate::backend_provider::BackendProviderKind;
    use crate::openai_wire::OpenAiWireApi;
    use gents_protocol::message::{Reasoning, ToolCall, ToolFunction};

    let mut config = replay_assembly_config();
    config.provider_input_counter = Arc::new(crate::provider_input::ProviderInputCounter::new(
        BackendProviderKind::OpenAiCompatible,
        OpenAiWireApi::ChatCompletions,
        "test-model",
    ));

    let raw_history = vec![
        TaggedMessage::unassociated(Message::user("start")),
        TaggedMessage {
            message_time: None,
            message: Message::Assistant {
                request_id: None,
                id: None,
                content: vec![
                    AssistantContent::Reasoning(Reasoning::new("planning background tool")),
                    AssistantContent::ToolCall(ToolCall::new(
                        "call_unpaired".into(),
                        ToolFunction::new("shell".into(), serde_json::json!({"cmd": "ls"})),
                    )),
                ],
            },
            source: Some(provider_tag(0)),
            physical_header: Some("hdr-0".into()),
            block_indices: vec![0, 1],
            stub_receipts: Vec::new(),
            current_request_context: false,
            is_runtime_context: false,
            covered_by_prune_cursor: false,
            user_request_doc_id: None,
        },
        TaggedMessage {
            message_time: None,
            message: Message::Assistant {
                request_id: None,
                id: None,
                content: vec![
                    AssistantContent::Reasoning(Reasoning::new("reasoning before text")),
                    AssistantContent::Text(Text {
                        text: "visible reply".into(),
                    }),
                ],
            },
            source: Some(provider_tag(1)),
            physical_header: Some("hdr-1".into()),
            block_indices: vec![0, 1],
            stub_receipts: Vec::new(),
            current_request_context: false,
            is_runtime_context: false,
            covered_by_prune_cursor: false,
            user_request_doc_id: None,
        },
        TaggedMessage::unassociated(Message::user("status?")),
    ];

    let mut history = tagged_history::sanitize_tagged_history(raw_history).unwrap();
    assert!(
        matches!(
            &history[1].message,
            Message::Assistant { content, .. }
                if matches!(content.as_slice(), [AssistantContent::Reasoning(_)])
        ),
        "sanitization drops the unpaired tool call, leaving a reasoning-only assistant row"
    );

    let context_row = TaggedMessage::unassociated(Message::user("<context>\nseat: a\n</context>"));
    let prompt_row = TaggedMessage::unassociated(Message::user("what happened?"));
    let mut new_messages = vec![context_row.clone(), prompt_row.clone()];

    let request = assemble_provider_request(
        &mut history,
        &mut new_messages,
        &[],
        &config,
        &LoopReplayInput::default(),
    )
    .await
    .unwrap();

    assert_eq!(
        history.len(),
        3,
        "emptied reasoning-only assistant row is dropped from history"
    );
    assert_eq!(
        new_messages,
        vec![context_row, prompt_row],
        "dropping from history must preserve the history/new_messages split"
    );
    assert!(
        matches!(
            &history[1].message,
            Message::Assistant { content, .. }
                if matches!(content.as_slice(), [AssistantContent::Text(text)] if text.text == "visible reply")
        ),
        "reasoning-plus-text assistant turn keeps its text block"
    );

    let assistant_messages: Vec<_> = request
        .chat_history
        .iter()
        .filter(|&msg| matches!(msg, Message::Assistant { .. }))
        .cloned()
        .collect();
    assert_eq!(
        assistant_messages.len(),
        1,
        "no empty ghost assistant message in chat_history: {assistant_messages:?}"
    );

    {
        let body = config
            .provider_input_counter
            .project_body(&request)
            .unwrap();
        let assistant_wire: Vec<_> = body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|msg| msg["role"] == "assistant")
            .collect();
        assert_eq!(
            assistant_wire.len(),
            1,
            "projected OpenAI ChatCompletions body must contain zero ghost assistant turns: {body}"
        );
        assert_eq!(
            assistant_wire[0]["content"],
            serde_json::json!([{"type": "text", "text": "visible reply"}]),
            "visible assistant text is preserved: {body}"
        );
    }
}

#[nuclei::test]
async fn stripped_reasoning_only_assistant_leaves_no_ghost_on_responses_wire() {
    use crate::backend_provider::BackendProviderKind;
    use crate::claude_messages_body::ReplayWire;
    use crate::openai_wire::OpenAiWireApi;
    use gents_protocol::message::Reasoning;

    let issuer = ReplayIssuer {
        family: "OpenAiCompatible".into(),
        endpoint: "https://api.openai.test".into(),
    };
    let mut config = replay_assembly_config();
    config.provider_input_counter = Arc::new(crate::provider_input::ProviderInputCounter::new(
        BackendProviderKind::OpenAiCompatible,
        OpenAiWireApi::Responses,
        "test-model",
    ));
    let replay = LoopReplayInput {
        issuer: Some(issuer),
        wire: Some(ReplayWire::Responses),
        resolve: Some(Arc::new(|_| Box::pin(async { Ok(Vec::new()) }))),
        ..LoopReplayInput::default()
    };

    let mut history = vec![
        TaggedMessage::unassociated(Message::user("start")),
        TaggedMessage {
            message_time: None,
            message: Message::Assistant {
                request_id: None,
                id: Some("msg_ghost".into()),
                content: vec![AssistantContent::Reasoning(Reasoning::new(
                    "unreplayable foreign reasoning",
                ))],
            },
            source: Some(provider_tag(0)),
            physical_header: Some("hdr-0".into()),
            block_indices: vec![0],
            stub_receipts: Vec::new(),
            current_request_context: false,
            is_runtime_context: false,
            covered_by_prune_cursor: false,
            user_request_doc_id: None,
        },
        TaggedMessage::unassociated(Message::user("continue")),
    ];
    let mut new_messages = vec![TaggedMessage::unassociated(Message::user("next"))];

    let request = assemble_provider_request(&mut history, &mut new_messages, &[], &config, &replay)
        .await
        .unwrap();

    assert_eq!(
        history,
        vec![
            TaggedMessage::unassociated(Message::user("start")),
            TaggedMessage::unassociated(Message::user("continue")),
        ]
    );
    assert_eq!(
        new_messages,
        vec![TaggedMessage::unassociated(Message::user("next"))]
    );

    let body = config
        .provider_input_counter
        .project_body(&request)
        .unwrap();
    let assistant_items: Vec<_> = body["input"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item.get("role").and_then(serde_json::Value::as_str) == Some("assistant"))
        .collect();
    assert!(
        assistant_items.is_empty(),
        "Responses wire body must contain zero empty ghost assistant messages: {body}"
    );
}

#[nuclei::test]
async fn repair_and_rebuild_drops_reasoning_only_assistants_and_keeps_prompt() {
    use crate::backend_provider::BackendProviderKind;
    use crate::openai_wire::OpenAiWireApi;
    use gents_protocol::message::{Reasoning, ToolCall, ToolFunction};

    let mut config = replay_assembly_config();
    config.provider_input_counter = Arc::new(crate::provider_input::ProviderInputCounter::new(
        BackendProviderKind::OpenAiCompatible,
        OpenAiWireApi::ChatCompletions,
        "test-model",
    ));

    let mut history = vec![
        TaggedMessage::unassociated(Message::user("start")),
        TaggedMessage::unassociated(Message::Assistant {
            request_id: None,
            id: None,
            content: vec![
                AssistantContent::Reasoning(Reasoning::new("unpaired reasoning")),
                AssistantContent::ToolCall(ToolCall::new(
                    "call_unpaired".into(),
                    ToolFunction::new("shell".into(), serde_json::json!({})),
                )),
            ],
        }),
        TaggedMessage::unassociated(Message::Assistant {
            request_id: None,
            id: None,
            content: vec![
                AssistantContent::Reasoning(Reasoning::new("kept turn reasoning")),
                AssistantContent::Text(Text {
                    text: "kept reply".into(),
                }),
            ],
        }),
    ];
    let mut new_messages = vec![TaggedMessage::unassociated(Message::user("retry"))];

    let request = repair::repair_and_rebuild_request(&mut history, &mut new_messages, &[], &config)
        .await
        .unwrap();

    assert_eq!(history.len(), 2);
    assert_eq!(
        new_messages,
        vec![TaggedMessage::unassociated(Message::user("retry"))]
    );
    let assistant_messages: Vec<_> = request
        .chat_history
        .iter()
        .filter(|&msg| matches!(msg, Message::Assistant { .. }))
        .cloned()
        .collect();
    assert_eq!(assistant_messages.len(), 1);

    let mut fallback_history = vec![TaggedMessage::unassociated(Message::user("fallback"))];
    let mut reasoning_only_prompt = vec![TaggedMessage::unassociated(Message::Assistant {
        request_id: None,
        id: None,
        content: vec![AssistantContent::Reasoning(Reasoning::new("only"))],
    })];
    let rebuilt = repair::repair_and_rebuild_request(
        &mut fallback_history,
        &mut reasoning_only_prompt,
        &[],
        &config,
    )
    .await
    .unwrap();
    assert!(fallback_history.is_empty());
    assert_eq!(
        reasoning_only_prompt,
        vec![TaggedMessage::unassociated(Message::user("fallback"))]
    );
    assert!(rebuilt
        .chat_history
        .iter()
        .all(|msg| !matches!(msg, Message::Assistant { .. })));
}

#[test]
fn canonical_violation_retains_its_type() {
    let error = ReplayEvidenceResolveError::Violation(ReplayEvidenceViolation(
        "invalid canonical join".into(),
    ));
    let StreamingError::Completion(CompletionError::RequestError(error)) =
        replay_resolution_error(error)
    else {
        panic!("canonical violation must remain a typed local input failure");
    };
    assert!(error.downcast_ref::<ReplayEvidenceViolation>().is_some());
}

#[test]
fn storage_error_is_not_reclassified_by_message_text() {
    let error = ReplayEvidenceResolveError::Storage {
        source: "canonical replay tag belongs to another physical request".into(),
    };
    assert!(matches!(
        replay_resolution_error(error),
        StreamingError::Completion(CompletionError::ProviderError(_))
    ));
}

async fn sized_user_text(config: &LoopConfig, raw: usize, fill: char, prompt: &str) -> String {
    let estimate = |text: String| async move {
        let mut history = vec![TaggedMessage::unassociated(Message::user(text))];
        let mut new_messages = vec![TaggedMessage::unassociated(Message::user(prompt))];
        let request = assemble_provider_request(
            &mut history,
            &mut new_messages,
            &[],
            config,
            &LoopReplayInput::default(),
        )
        .await
        .expect("assembles");
        config
            .provider_input_counter
            .estimate_request(&request)
            .expect("estimate")
    };
    let base = estimate(fill.to_string()).await;
    let text = fill.to_string().repeat(1 + (raw - base) * 4);
    assert_eq!(estimate(text.clone()).await, raw);
    text
}

#[nuclei::test]
async fn turn_rebuild_matches_the_lean_model() {
    for case in gents_lean_vocab::families::request_assembly_turn_rebuild::cases::<String>() {
        let i = &case.input;
        let mut config = replay_assembly_config();
        config.context_window = i.context_window as usize;
        config.compaction_threshold = i.threshold_basis_points as f64 / 10_000.0;
        config.max_tokens = Some(i.max_output_tokens);
        config.context_calibration =
            crate::provider_input::budget::ContextCalibration::with_ratio(i.ratio);
        let reduced = sized_user_text(&config, i.after_raw as usize, 's', "compacted prompt").await;
        let original_text = sized_user_text(&config, i.before_raw as usize, 'h', "next").await;
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let commits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let compactor_calls = calls.clone();
        let compactor_commits = commits.clone();
        config.turn_compactor = Some(Arc::new(move |_request: TurnCompactionRequest| {
            compactor_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let commits = compactor_commits.clone();
            let reduced = reduced.clone();
            Box::pin(async move {
                Ok(TurnCompactionOutcome::Reduced {
                    messages: vec![
                        TaggedMessage::unassociated(Message::user(reduced)),
                        TaggedMessage::unassociated(Message::user("compacted prompt")),
                    ],
                    reduction_key: "reduced".to_string(),
                    adopted_reduction_keys: Vec::new(),
                    commit: crate::loop_stream::TurnReductionCommit::new(move || {
                        let commits = commits.clone();
                        async move {
                            commits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                            Ok(())
                        }
                    }),
                })
            })
        }));
        let original_history = vec![TaggedMessage::unassociated(Message::user(original_text))];
        let original_prompt = vec![TaggedMessage::unassociated(Message::user("next"))];
        let mut history = original_history.clone();
        let mut new_messages = original_prompt.clone();
        let mut replay = LoopReplayInput::default();
        let mut chain_keys = vec!["earlier-reduction".to_string()];
        let mut active_keys = vec!["earlier-reduction".to_string()];
        let mut uncertain_keys = Vec::new();
        config
            .context_calibration
            .anchor_accepted(crate::provider_input::budget::ContextAnchor {
                input_tokens: 1,
                output_tokens: 0,
                estimated_input_tokens: 1,
            });
        let result = build_budgeted_request(
            &TurnInputs {
                tools: &[],
                config: &config,
                turn_index: 3,
            },
            &mut TurnState {
                history: &mut history,
                new_messages: &mut new_messages,
                replay: &mut replay,
                reduction_chain_keys: &mut chain_keys,
                active_reduction_keys: &mut active_keys,
                uncertain_reduction_keys: &mut uncertain_keys,
            },
        )
        .await;
        let rebuild = match result {
            Ok((_, decision)) => match decision.reason {
                gents_protocol::rendered_request::ContextCompactionReason::BelowThreshold => {
                    "below_threshold"
                }
                gents_protocol::rendered_request::ContextCompactionReason::Compacted => "committed",
                other => panic!("{i:?}: unexpected decision {other:?}"),
            },
            Err(error) => {
                if gents_protocol::error_chain::find_source::<crate::compaction::ReductionError>(
                    &error,
                )
                .is_some_and(|reason| {
                    matches!(
                        reason,
                        crate::compaction::ReductionError::FixedInputExceedsBudget { .. }
                    )
                }) {
                    "cannot_fit"
                } else if gents_protocol::error_chain::find_source::<
                    crate::provider_input::budget::ContextBudgetError,
                >(&error)
                .is_some()
                {
                    "no_output_capacity"
                } else {
                    panic!("{i:?}: unexpected error {error:?}")
                }
            }
        };
        let unchanged = history == original_history
            && new_messages == original_prompt
            && chain_keys == ["earlier-reduction"]
            && active_keys == ["earlier-reduction"];
        let replaced = history.len() == 1
            && new_messages
                == [TaggedMessage::unassociated(Message::user(
                    "compacted prompt",
                ))]
            && chain_keys == ["earlier-reduction", "reduced"]
            && active_keys == ["reduced"];
        assert!(
            unchanged || replaced,
            "{i:?}: the session is partly replaced"
        );
        case.check(
            gents_lean_vocab::families::request_assembly_turn_rebuild::RebuildObservation {
                rebuild: rebuild.to_string(),
                compactor_calls: calls.load(std::sync::atomic::Ordering::SeqCst) as u64,
                commits: commits.load(std::sync::atomic::Ordering::SeqCst) as u64,
                replaces_session: replaced,
                keeps_anchor: config.context_calibration.anchor().is_some(),
            },
        );
    }
}

#[nuclei::test]
async fn every_provider_assembly_rechecks_configuration_before_reading_input() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let calls = Arc::new(AtomicUsize::new(0));
    let mut config = replay_assembly_config();
    config.configuration_guard = Some(Arc::new({
        let calls = Arc::clone(&calls);
        move || {
            let calls = Arc::clone(&calls);
            Box::pin(async move {
                if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    Ok(())
                } else {
                    Err(ProviderConfigurationGuardError::Unavailable(Box::new(
                        std::io::Error::other("revoked"),
                    )))
                }
            })
        }
    }));
    let replay = LoopReplayInput::default();
    let mut history = Vec::new();
    let mut new_messages = vec![TaggedMessage::unassociated(Message::user("first"))];
    assemble_provider_request(&mut history, &mut new_messages, &[], &config, &replay)
        .await
        .unwrap();
    let before = new_messages.clone();
    let result =
        assemble_provider_request(&mut history, &mut new_messages, &[], &config, &replay).await;
    assert!(result.is_err());
    assert_eq!(
        new_messages, before,
        "denied assembly must not consume pending inputs"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

/// A dispatch reports the stubs of the rows it sends: once a turn reduction
/// drops the stubbed row, the rebuilt request reports none.
#[nuclei::test]
async fn a_reduction_that_drops_a_stubbed_row_drops_its_stub_from_the_dispatch() {
    use gents_protocol::message::{ToolResult, ToolResultContent};
    let mut config = replay_assembly_config();
    config.context_window = 4_000;
    config.compaction_threshold = 0.1;
    config.max_tokens = Some(10);
    config.turn_compactor = Some(Arc::new(|request: TurnCompactionRequest| {
        Box::pin(async move {
            Ok(TurnCompactionOutcome::Reduced {
                messages: vec![request.messages.last().unwrap().clone()],
                reduction_key: "drop-stub".into(),
                adopted_reduction_keys: Vec::new(),
                commit: crate::loop_stream::TurnReductionCommit::new(|| async { Ok(()) }),
            })
        })
    }));
    let mut history = provider_view_tagged(vec![
        TaggedMessage::unassociated(Message::user("budget pressure ".repeat(4_000))),
        TaggedMessage::unassociated(assistant_with(None, Some(("stubbed-call", "{}")))),
        TaggedMessage::unassociated(Message::User {
            content: vec![UserContent::ToolResult(ToolResult {
                id: "stubbed-call".into(),
                call_id: Some("stubbed-call".into()),
                content: vec![ToolResultContent::text("x".repeat(4_000))],
            })],
        }),
    ])
    .unwrap();
    let mut new_messages = vec![TaggedMessage::unassociated(Message::user("only this"))];
    assert_eq!(
        super::tagged_history::dispatched_stubbing(history.iter().chain(new_messages.iter()))
            .stubbed_results,
        1
    );

    let (_, decision) = build_budgeted_request(
        &TurnInputs {
            tools: &[],
            config: &config,
            turn_index: 1,
        },
        &mut TurnState {
            history: &mut history,
            new_messages: &mut new_messages,
            replay: &mut LoopReplayInput::default(),
            reduction_chain_keys: &mut Vec::new(),
            active_reduction_keys: &mut Vec::new(),
            uncertain_reduction_keys: &mut Vec::new(),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        decision.reason,
        gents_protocol::rendered_request::ContextCompactionReason::Compacted
    );
    assert_eq!(
        super::tagged_history::dispatched_stubbing(history.iter().chain(new_messages.iter())),
        Default::default()
    );
}

#[nuclei::test]
async fn hidden_tools_stay_out_of_the_provider_request_through_request_binding() {
    use crate::test_support::fixed_tool::FixedTool;

    let tools: Vec<Box<dyn ToolDyn>> = vec![
        Box::new(FixedTool::new("script", "").with_description("")),
        Box::new(FixedTool::new("query", "").with_description("")),
    ];
    let tools = crate::tool::bind_request_tools(
        Arc::new(crate::tool_policy::presentation::present_tools(
            tools,
            &["query".into()],
        )),
        crate::tool::ToolRequestContext {
            request_id: "request".into(),
            request_doc_id: "request".into(),
            node_did: "did:key:node".into(),
            agent_did: "did:key:agent".into(),
            session_id: "session".into(),
            caused_by_source_doc_id: None,
            admitted_client: None,
            withhold_ask: false,
        },
    );
    let request = super::build_request(
        Message::user("prompt"),
        &[],
        &[],
        &tools,
        &replay_assembly_config(),
    )
    .await
    .unwrap();
    let names: Vec<_> = request
        .tools
        .iter()
        .map(|tool| tool.name.as_str())
        .collect();
    assert_eq!(names, ["script"]);
    assert!(tools[1].hidden());
}

#[nuclei::test]
async fn responses_reasoning_returns_only_to_its_issuer_whatever_the_prefix_became() {
    use crate::backend_provider::BackendProviderKind;
    use crate::claude_messages_body::ReplayWire;
    use crate::openai_wire::OpenAiWireApi;
    use crate::provider_input::replay_frontier::FlatItem;
    use gents_protocol::message::{Reasoning, ReasoningContent};

    let tag = provider_tag(0);
    let issuer = ReplayIssuer {
        family: "OpenAiCompatible".into(),
        endpoint: "https://api.openai.test".into(),
    };
    let content = vec![
        AssistantContent::Reasoning(Reasoning {
            id: Some("rs_1".into()),
            content: vec![ReasoningContent::Encrypted("sealed-1".into())],
        }),
        AssistantContent::Text(Text {
            text: "visible".into(),
        }),
    ];
    let rows = vec![ReplayEvidenceRow {
        tag: tag.clone(),
        evidence: ResolvedReplayEvidence {
            reasoning: crate::claude_messages_body::reasoning_witness(&content),
            issuer: issuer.clone(),
            wire: ReplayWire::Responses,
            captured: Some(vec![FlatItem::Ordinary(
                b"a prefix this request lacks".to_vec(),
            )]),
            ..evidence_row(&tag, "header", Vec::new()).evidence
        },
    }];
    let body_for = |kind: BackendProviderKind,
                    wire: OpenAiWireApi,
                    replay_issuer: Option<ReplayIssuer>| {
        let rows = rows.clone();
        let tag = tag.clone();
        let content = content.clone();
        async move {
            let mut config = replay_assembly_config();
            config.provider_input_counter = Arc::new(
                crate::provider_input::ProviderInputCounter::new(kind, wire, "test-model"),
            );
            let replay = LoopReplayInput {
                issuer: replay_issuer,
                wire: config.provider_input_counter.profile().replay_wire(),
                resolve: Some(Arc::new(move |_| {
                    let rows = rows.clone();
                    Box::pin(async move { Ok(rows) })
                })),
                ..LoopReplayInput::default()
            };
            let mut history = vec![
                TaggedMessage::unassociated(Message::user("prompt")),
                TaggedMessage {
                    message_time: None,
                    message: Message::Assistant {
                        request_id: None,
                        id: Some("msg_1".into()),
                        content,
                    },
                    source: Some(tag),
                    physical_header: Some("header".into()),
                    block_indices: vec![0, 1],
                    stub_receipts: Vec::new(),
                    current_request_context: false,
                    is_runtime_context: false,
                    covered_by_prune_cursor: false,
                    user_request_doc_id: None,
                },
            ];
            let mut new = vec![TaggedMessage::unassociated(Message::user("next"))];
            let request = assemble_provider_request(&mut history, &mut new, &[], &config, &replay)
                .await
                .unwrap();
            config
                .provider_input_counter
                .project_body(&request)
                .unwrap()
        }
    };

    let same = body_for(
        BackendProviderKind::OpenAiCompatible,
        OpenAiWireApi::Responses,
        Some(issuer.clone()),
    )
    .await;
    assert_eq!(
        same["input"].as_array().unwrap()[1..3],
        [
            serde_json::json!({"type": "reasoning", "id": "rs_1", "summary": [],
                "encrypted_content": "sealed-1"}),
            serde_json::json!({"type": "message", "id": "msg_1", "role": "assistant",
                "status": "completed",
                "content": [{"type": "output_text", "text": "visible", "annotations": []}]}),
        ],
        "{same}"
    );

    let other_backend = body_for(
        BackendProviderKind::OpenAiCompatible,
        OpenAiWireApi::Responses,
        Some(ReplayIssuer {
            endpoint: "https://other.test".into(),
            ..issuer.clone()
        }),
    )
    .await;
    let chat = body_for(
        BackendProviderKind::OpenAiCompatible,
        OpenAiWireApi::ChatCompletions,
        Some(issuer),
    )
    .await;
    for body in [&other_backend, &chat] {
        let text = body.to_string();
        assert!(
            !text.contains("sealed-1") && !text.contains("rs_1") && text.contains("visible"),
            "{text}"
        );
    }
    assert_eq!(
        other_backend["input"][1]["id"],
        serde_json::json!("msg_gents_1"),
        "stripped reasoning must not leave an orphaned provider msg_ id: {other_backend}"
    );

    let mut compaction_config = replay_assembly_config();
    compaction_config.provider_input_counter =
        Arc::new(crate::provider_input::ProviderInputCounter::new(
            BackendProviderKind::OpenAiCompatible,
            OpenAiWireApi::Responses,
            "gpt-6.3-astra",
        ));
    let mut compaction_history = vec![
        TaggedMessage::unassociated(Message::user("prompt")),
        TaggedMessage::unassociated(Message::Assistant {
            request_id: None,
            id: Some("msg_0801".into()),
            content: vec![
                AssistantContent::Reasoning(Reasoning {
                    id: Some("rs_0801".into()),
                    content: vec![ReasoningContent::Encrypted("sealed-compaction".into())],
                }),
                AssistantContent::Text(Text {
                    text: "running tool".into(),
                }),
                AssistantContent::ToolCall(gents_protocol::message::ToolCall {
                    id: "fc_011d".into(),
                    call_id: Some("call_011d".into()),
                    raw_arguments: None,
                    function: gents_protocol::message::ToolFunction::new(
                        "echo".into(),
                        serde_json::json!({}),
                    ),
                    signature: None,
                    additional_params: None,
                }),
            ],
        }),
        TaggedMessage::unassociated(Message::User {
            content: vec![gents_protocol::message::UserContent::ToolResult(
                gents_protocol::message::ToolResult {
                    id: "fc_011d".into(),
                    call_id: Some("call_011d".into()),
                    content: vec![gents_protocol::message::ToolResultContent::text("ok")],
                },
            )],
        }),
    ];
    let mut compaction_prompt = vec![TaggedMessage::unassociated(Message::user("summarize"))];
    let compaction_request = assemble_provider_request(
        &mut compaction_history,
        &mut compaction_prompt,
        &[],
        &compaction_config,
        &LoopReplayInput::default(),
    )
    .await
    .unwrap();
    let compaction_body = compaction_config
        .provider_input_counter
        .project_body(&compaction_request)
        .unwrap();
    let compaction_text = compaction_body.to_string();
    assert!(
        !compaction_text.contains("rs_0801")
            && !compaction_text.contains("msg_0801")
            && !compaction_text.contains("fc_011d"),
        "compaction replay without reasoning must omit rs_/msg_/fc_ handles: {compaction_body}"
    );
    assert_eq!(
        compaction_body["input"][1]["id"],
        serde_json::json!("msg_gents_1")
    );
    assert!(compaction_body["input"][2].get("id").is_none());
    assert_eq!(
        compaction_body["input"][2]["call_id"],
        serde_json::json!("call_011d")
    );
}

#[test]
fn source_tagging_matches_the_lean_model() {
    use crate::compaction::history::{SourcedMessage, StubReceipt, StubSizes};
    use gents_lean_vocab::families::request_assembly_source_tagging::{
        self as family, SourceTagWire, SourceTaggingOutput, TaggedRowWire,
    };
    use gents_protocol::message::{ToolResult, ToolResultContent};
    use gents_protocol::rendered_request::{CaptureScope, CaptureScopeKind};

    let to_native_tag = |tag: &SourceTagWire| ReplayTag {
        request_doc_id: format!("req-{}", tag.request),
        source: OutputSource::ProviderTurn {
            scope: CaptureScope {
                kind: CaptureScopeKind::Inference,
                seq: tag.scope,
            },
            turn_index: u32::try_from(tag.turn).expect("turn fits"),
            attempt: u32::try_from(tag.attempt).expect("attempt fits"),
        },
    };
    let to_wire_tag = |tag: &ReplayTag| match &tag.source {
        OutputSource::ProviderTurn {
            scope,
            turn_index,
            attempt,
        } => SourceTagWire {
            request: tag
                .request_doc_id
                .strip_prefix("req-")
                .expect("synthetic request prefix")
                .parse()
                .expect("request id"),
            scope: scope.seq,
            turn: u64::from(*turn_index),
            attempt: u64::from(*attempt),
        },
        other => panic!("unexpected replay source {other:?}"),
    };
    let to_wire_role = |message: &Message| match message {
        Message::User { .. } => "user".to_string(),
        Message::Assistant { .. } => "assistant".to_string(),
        Message::System { .. } => "system".to_string(),
    };
    let to_wire_error = |error: SourceTagError| match error {
        SourceTagError::NonAssistantSource => "non_assistant_source",
        SourceTagError::ReorderedOrDuplicatedSourceRow => "reordered_or_duplicated_source_row",
        SourceTagError::OutOfRangeSourceIndex => "out_of_range_source_index",
        SourceTagError::RoleMismatch => "role_mismatch",
        SourceTagError::MisalignedAssistantBlockIndices => "misaligned_assistant_block_indices",
        SourceTagError::ReorderedAssistantBlocks => "reordered_assistant_blocks",
        SourceTagError::OutOfRangeAssistantBlockIndex => "out_of_range_assistant_block_index",
        SourceTagError::InvalidOriginalAssociation => "invalid_original_association",
    };

    family::replay::<String, String>(|case| {
        let originals = case
            .originals
            .iter()
            .enumerate()
            .map(|(index, row)| {
                let message = match row.role.as_str() {
                    "user" => Message::user(format!("u-{index}")),
                    "system" => Message::System {
                        content: format!("s-{index}"),
                    },
                    "assistant" => Message::Assistant {
                        request_id: None,
                        id: None,
                        content: (0..row.block_count)
                            .map(|block| {
                                AssistantContent::Text(Text {
                                    text: format!("a-{index}-{block}"),
                                })
                            })
                            .collect(),
                    },
                    other => panic!("unknown role {other}"),
                };
                TaggedMessage {
                    message_time: None,
                    message,
                    source: row.source.as_ref().map(to_native_tag),
                    physical_header: row.physical_header.clone(),
                    block_indices: row
                        .block_indices
                        .iter()
                        .map(|position| usize::try_from(*position).expect("block index fits"))
                        .collect(),
                    stub_receipts: row
                        .stub_receipt_keys
                        .iter()
                        .map(|key| StubReceipt {
                            source_index: index,
                            result_key: key.clone(),
                            sizes: StubSizes {
                                original_bytes: 128,
                                stub_bytes: 16,
                                stub_shaped: false,
                            },
                        })
                        .collect(),
                    current_request_context: false,
                    is_runtime_context: false,
                    covered_by_prune_cursor: false,
                    user_request_doc_id: None,
                }
            })
            .collect::<Vec<_>>();
        let sourced = case
            .sourced
            .iter()
            .map(|item| {
                let message = match item.role.as_str() {
                    "user" => {
                        if item.kept_tool_result_keys.is_empty() {
                            Message::user("projected-user")
                        } else {
                            Message::User {
                                content: item
                                    .kept_tool_result_keys
                                    .iter()
                                    .map(|key| {
                                        UserContent::ToolResult(ToolResult {
                                            id: key.clone(),
                                            call_id: Some(key.clone()),
                                            content: vec![ToolResultContent::text("ok")],
                                        })
                                    })
                                    .collect(),
                            }
                        }
                    }
                    "system" => Message::System {
                        content: "projected-system".to_string(),
                    },
                    "assistant" => Message::Assistant {
                        request_id: None,
                        id: None,
                        content: (0..item.block_count)
                            .map(|block| {
                                AssistantContent::Text(Text {
                                    text: format!("projected-{block}"),
                                })
                            })
                            .collect(),
                    },
                    other => panic!("unknown role {other}"),
                };
                SourcedMessage {
                    source_index: usize::try_from(item.source_index).expect("source index fits"),
                    block_indices: item
                        .block_indices
                        .iter()
                        .map(|position| usize::try_from(*position).expect("block index fits"))
                        .collect(),
                    message,
                }
            })
            .collect::<Vec<_>>();

        match tagged_from_sourced(&originals, sourced) {
            Err(error) => {
                let tag_error = *SourceTagError::in_chain(&error).unwrap_or_else(|| {
                    panic!("{}: unexpected non-SourceTagError {error:?}", case.name)
                });
                SourceTaggingOutput {
                    error: Some(to_wire_error(tag_error).to_string()),
                    rows: Vec::new(),
                }
            }
            Ok(rows) => SourceTaggingOutput {
                error: None,
                rows: rows
                    .into_iter()
                    .map(|row| TaggedRowWire {
                        role: to_wire_role(&row.message),
                        source: row.source.as_ref().map(to_wire_tag),
                        physical_header: row.physical_header,
                        block_indices: row
                            .block_indices
                            .into_iter()
                            .map(|position| u64::try_from(position).expect("block index fits"))
                            .collect(),
                        stub_receipt_keys: row
                            .stub_receipts
                            .into_iter()
                            .map(|receipt| receipt.result_key)
                            .collect(),
                    })
                    .collect(),
            },
        }
    });
}

#[nuclei::test]
async fn responses_wire_skips_canonical_resolver_when_reasoning_is_not_replayable() {
    use crate::backend_provider::BackendProviderKind;
    use crate::claude_messages_body::ReplayWire;
    use crate::openai_wire::OpenAiWireApi;
    use gents_protocol::message::{AssistantContent, Reasoning, ReasoningContent, Text};

    let mut config = replay_assembly_config();
    config.provider_input_counter = Arc::new(crate::provider_input::ProviderInputCounter::new(
        BackendProviderKind::OpenAiCompatible,
        OpenAiWireApi::Responses,
        "gpt-6.3-astra",
    ));
    let resolve_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls_ref = resolve_calls.clone();
    let replay = LoopReplayInput {
        wire: Some(ReplayWire::Responses),
        issuer: Some(ReplayIssuer {
            family: "OpenAiCompatible".into(),
            endpoint: "https://api.openai.test".into(),
        }),
        resolve: Some(Arc::new(move |_| {
            calls_ref.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async {
                Err(ReplayEvidenceResolveError::Storage {
                    source: "resolver must not be called for non-replayable reasoning".into(),
                })
            })
        })),
        ..LoopReplayInput::default()
    };
    let mut history = vec![
        TaggedMessage::unassociated(Message::user("first")),
        TaggedMessage {
            message: Message::Assistant {
                request_id: None,
                id: None,
                content: vec![
                    AssistantContent::Reasoning(Reasoning {
                        id: None,
                        content: vec![ReasoningContent::Summary("summary only".into())],
                    }),
                    AssistantContent::Text(Text {
                        text: "answer".into(),
                    }),
                ],
            },
            source: Some(provider_tag(0)),
            physical_header: Some("hdr-1".into()),
            block_indices: vec![0, 1],
            stub_receipts: Vec::new(),
            message_time: None,
            current_request_context: false,
            is_runtime_context: false,
            covered_by_prune_cursor: false,
            user_request_doc_id: None,
        },
    ];
    let mut new_messages = vec![TaggedMessage::unassociated(Message::user("follow-up"))];
    assemble_provider_request(&mut history, &mut new_messages, &[], &config, &replay)
        .await
        .expect("non-replayable summary-only reasoning must strip without calling resolver");
    assert_eq!(
        resolve_calls.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "canonical resolver must not be invoked when no reasoning is replayable on Responses"
    );
}
