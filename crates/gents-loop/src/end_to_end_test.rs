use std::sync::{Arc, Mutex};

use crate::provider::streaming::{RawStreamingChoice, RawStreamingToolCall};
use gents_protocol::message::Message;

use crate::loop_stream::{run_loop_to_text, LoopConfig, TaggedMessage};
use crate::test_support::doubles::{GatedModel, PendingTool, ReadEchoTool};
use crate::test_support::owned_loop::{
    test_loop_config, AdmissionGate, EchoTool, RecordedCall, RecordingHook, SettlementGate,
};
use crate::test_support::scripted_provider::{Reply, ScriptedProvider, Step};
use crate::tool::ToolDyn;

mod provider_finish_tests;

/// The scripted provider as these tests drive it: each call claims its
/// armed capture as a real send would.
fn scripted(
    turns: Vec<Vec<RawStreamingChoice<crate::provider::completion::StreamEnd>>>,
) -> ScriptedProvider {
    ScriptedProvider::turns(turns).claiming_capture()
}

/// Each call's chat history as it was sent.
fn sent_histories(model: &ScriptedProvider) -> Vec<String> {
    model
        .requests()
        .iter()
        .map(|request| serde_json::to_string(&request.chat_history).unwrap())
        .collect()
}

#[cfg(test)]
nuclei::task_local! {
    /// A task-local the caller of the loop stream sets, standing in for the
    /// ones that remain (the workspace-approval context, the rendered-request
    /// capture scope): settlement the stream drives must observe the caller's.
    static CALLER_SCOPE: &'static str;
}

fn scripted_tool_call() -> RawStreamingChoice<crate::provider::completion::StreamEnd> {
    RawStreamingChoice::ToolCall(RawStreamingToolCall {
        id: "call_1".to_string(),
        internal_call_id: "call_1".to_string(),
        call_id: Some("call_1".to_string()),
        name: "echo".to_string(),
        arguments: serde_json::json!({"text": "hi"}),
        signature: None,
        additional_params: None,
        raw_arguments: None,
    })
}

#[nuclei::test]
async fn cancelling_a_pending_provider_stream_drops_it() {
    let model = ScriptedProvider::new([Reply::Stream(vec![Step::Pending])]);
    let mut completion = Box::pin(run_loop_to_text(
        model.clone(),
        Message::user("hello"),
        Vec::new(),
        Arc::new(Vec::new()),
        test_loop_config(),
    ));
    assert!(futures::poll!(&mut completion).is_pending());
    drop(completion);
    let records = model.records();
    assert_eq!(records.len(), 1);
    assert!(records[0].closed);
}

/// TLA+ `InterruptPartialOutput`: a chunk the provider has handed to the
/// loop reaches the consumer in the same poll, so an interrupt that wins the
/// consumer's next select cannot drop it with the stream. A spent cooperative
/// budget makes every tokio resource poll return `Pending`; the handoff must
/// not be one of them.
#[nuclei::test]
async fn a_received_provider_chunk_is_yielded_when_the_task_budget_is_spent() {
    use std::sync::atomic::{AtomicBool, Ordering};

    use futures::StreamExt;

    use crate::loop_stream::LoopStreamItem;
    use crate::session_hook::NoopSessionHook;

    let model = GatedModel {
        open: Arc::new(AtomicBool::new(false)),
        emitted: Arc::new(AtomicBool::new(false)),
    };
    let stream = crate::loop_stream::run_loop_stream::<_, NoopSessionHook>(
        model.clone(),
        None,
        TaggedMessage::unassociated(Message::user("hello")),
        Vec::new(),
        Arc::new(Vec::new()),
        test_loop_config(),
    );
    futures::pin_mut!(stream);
    assert!(futures::poll!(stream.next()).is_pending());
    assert!(!model.emitted.load(Ordering::SeqCst));

    model.open.store(true, Ordering::SeqCst);
    while nuclei::task::coop::has_budget_remaining() {
        nuclei::task::coop::consume_budget().await;
    }
    let polled = futures::poll!(stream.next());
    assert!(
        model.emitted.load(Ordering::SeqCst),
        "the provider was polled"
    );
    let std::task::Poll::Ready(Some(Ok(LoopStreamItem::Text(text)))) = polled else {
        panic!("a received provider chunk stayed inside the loop stream");
    };
    assert_eq!(text, "received partial");
}

#[nuclei::test]
async fn cancelling_a_foreground_tool_keeps_its_request_and_drops_execution() {
    use std::sync::atomic::{AtomicBool, Ordering};

    use crate::tool_call_lifecycle::runtime::ToolRequestIdentity;

    let dropped = Arc::new(AtomicBool::new(false));
    let observed = Arc::new(Mutex::new(None));
    let model = scripted(vec![vec![
        scripted_tool_call(),
        RawStreamingChoice::FinalResponse(Default::default()),
    ]]);
    let tools: Arc<Vec<Box<dyn ToolDyn>>> = Arc::new(vec![Box::new(PendingTool {
        name: "echo",
        description: "pending",
        dropped: Some(dropped.clone()),
        observed: Some(observed.clone()),
    })]);
    let scope_call = crate::tool_call_lifecycle::runtime::ToolScopeEntry {
        identity: Some(ToolRequestIdentity::new(
            Some("requester".into()),
            Some("node".into()),
            Some("agent".into()),
            Some("request".into()),
        )),
        ..crate::tool_call_lifecycle::runtime::ToolScopeEntry::new(None, Default::default())
    }
    .call();
    let mut config = test_loop_config();
    config.tool_context = scope_call;
    let mut completion = Box::pin(run_loop_to_text(
        model,
        Message::user("echo"),
        Vec::new(),
        tools,
        config,
    ));
    assert!(futures::poll!(&mut completion).is_pending());
    drop(completion);
    assert_eq!(*observed.lock().unwrap(), Some("request".into()));
    assert!(dropped.load(Ordering::SeqCst));
}

#[nuclei::test]
async fn modeled_dispatch_permissions_gate_real_tool_invocation() {
    use futures::StreamExt;
    for case in gents_lean_vocab::families::dispatch_observation_contracts_loop_election::cases() {
        let input = &case.input;
        let model = scripted(vec![
            vec![
                scripted_tool_call(),
                RawStreamingChoice::FinalResponse(Default::default()),
            ],
            vec![
                RawStreamingChoice::Message("done".into()),
                RawStreamingChoice::FinalResponse(Default::default()),
            ],
        ]);
        let calls = Arc::new(Mutex::new(Vec::new()));
        let tools: Arc<Vec<Box<dyn ToolDyn>>> = Arc::new(vec![Box::new(EchoTool {
            calls: calls.clone(),
            policy_allows: input.policy_allows,
        })]);
        let hook = RecordingHook {
            deny_dispatch: !input.hook_elects,
            ..Default::default()
        };
        let observed_hook = hook.clone();
        let stream = crate::loop_stream::run_loop_stream(
            model,
            Some(hook),
            TaggedMessage::unassociated(Message::user("echo hi")),
            Vec::new(),
            tools,
            steering_loop_config(),
        );
        futures::pin_mut!(stream);
        let mut failure = None;
        while let Some(item) = stream.next().await {
            match item {
                Ok(crate::loop_stream::LoopStreamItem::AuthoredInputReady { reply, .. })
                | Ok(crate::loop_stream::LoopStreamItem::SteeringBoundary { reply, .. }) => {
                    reply.send(Ok(Default::default())).unwrap();
                }
                Ok(crate::loop_stream::LoopStreamItem::FinishOrIntake { reply, .. }) => {
                    reply
                        .send(Ok(crate::loop_stream::FinishOrIntake::Finished))
                        .ok();
                }
                Err(error) => {
                    failure = Some(error);
                    break;
                }
                _ => {}
            }
        }
        let recorded = observed_hook.calls();
        let elections = recorded
            .iter()
            .filter(|call| matches!(call, RecordedCall::ToolCall { .. }))
            .count();
        let rejections = recorded
            .iter()
            .filter(|call| matches!(call, RecordedCall::AdmissionRejected { .. }))
            .count();
        let invocations = calls.lock().unwrap().len();
        case.check(Some(gents_lean_vocab::families::dispatch_observation_contracts_loop_election::LoopElectionOutput {
            invocations: invocations as u64,
            loop_failed: failure.is_some(),
            elections: elections as u64,
            rejections: rejections as u64,
        }));
    }
}

fn steering_loop_config() -> LoopConfig {
    use crate::rendered_request::scope::{arming_sink, CaptureScopeKind};
    let mut config = test_loop_config();
    config.on_rendered_request = Some(arming_sink(CaptureScopeKind::Inference));
    config.provider_call.capture = Some(crate::test_support::doubles::test_capture_scope());
    config
}

#[nuclei::test]
async fn cancelling_pending_settlement_drops_hook_in_the_callers_scope() {
    use futures::StreamExt;

    let gate = Arc::new(SettlementGate {
        read_scope: Some(|| CALLER_SCOPE.try_with(|scope| *scope).ok()),
        ..Default::default()
    });
    let hook = RecordingHook {
        settlement_gate: Some(gate.clone()),
        ..Default::default()
    };
    let model = scripted(vec![vec![
        scripted_tool_call(),
        RawStreamingChoice::FinalResponse(Default::default()),
    ]]);
    let tools: Arc<Vec<Box<dyn ToolDyn>>> = Arc::new(vec![Box::new(EchoTool {
        calls: Arc::default(),
        policy_allows: true,
    })]);
    CALLER_SCOPE
        .scope("request", async {
            let mut stream = Box::pin(crate::loop_stream::run_loop_stream(
                model,
                Some(hook),
                TaggedMessage::unassociated(Message::user("echo")),
                Vec::new(),
                tools,
                steering_loop_config(),
            ));
            loop {
                match stream.next().await.unwrap().unwrap() {
                    crate::loop_stream::LoopStreamItem::AuthoredInputReady { reply, .. }
                    | crate::loop_stream::LoopStreamItem::SteeringBoundary { reply, .. } => {
                        reply.send(Ok(Default::default())).unwrap();
                    }
                    crate::loop_stream::LoopStreamItem::ProviderTurnReady { .. } => break,
                    _ => {}
                }
            }
            let mut next = Box::pin(stream.next());
            nuclei::select! {
                () = gate.entered.notified() => {},
                item = &mut next => panic!("settlement did not remain pending: {item:?}"),
            }
            drop(next);
            drop(stream);
        })
        .await;
    assert_eq!(*gate.caller.lock().unwrap(), Some("request"));
    assert!(gate.dropped.load(std::sync::atomic::Ordering::SeqCst));
}

#[nuclei::test]
async fn failed_input_publication_prevents_provider_dispatch() {
    use crate::loop_stream::{run_loop_stream, LoopStreamItem};
    use futures::StreamExt;
    let model = scripted(Vec::new());
    let stream = run_loop_stream(
        model.clone(),
        Some(RecordingHook::default()),
        TaggedMessage::unassociated(Message::user("must not dispatch")),
        Vec::new(),
        Arc::new(Vec::new()),
        test_loop_config(),
    );
    futures::pin_mut!(stream);
    let first = stream.next().await.unwrap().unwrap();
    let LoopStreamItem::AuthoredInputReady { reply, .. } = first else {
        panic!("input publication must precede provider dispatch");
    };
    reply
        .send(Err(crate::stream_processor::StreamProcessorError::Writer(
            "publication rejected".into(),
        )))
        .unwrap();
    let error = stream.next().await.unwrap().unwrap_err();
    assert!(error.to_string().contains("publication rejected"));
    assert_eq!(model.calls(), 0);
}

#[nuclei::test]
async fn modeled_unsafe_stream_boundaries_never_intake_or_finish_before_provider_publication() {
    modeled_unsafe_stream_boundaries_never_intake_or_finish_before_provider_publication_scoped()
        .await;
}

async fn modeled_unsafe_stream_boundaries_never_intake_or_finish_before_provider_publication_scoped(
) {
    use crate::loop_stream::{run_loop_stream, LoopStreamItem};
    use futures::StreamExt;
    for case in gents_lean_vocab::families::fold_queue_contracts_publication_unsafe_boundary::cases::<
        String,
    >() {
        let name = case.input.name.as_str();
        let model = scripted(vec![
            vec![
                RawStreamingChoice::Message("first ".into()),
                RawStreamingChoice::Message("answer".into()),
                RawStreamingChoice::FinalResponse(Default::default()),
            ],
            vec![
                RawStreamingChoice::Message("corrected answer".into()),
                RawStreamingChoice::FinalResponse(Default::default()),
            ],
        ]);
        let stream = run_loop_stream(
            model.clone(),
            Some(RecordingHook::default()),
            TaggedMessage::unassociated(Message::user("original request")),
            Vec::new(),
            Arc::new(Vec::new()),
            steering_loop_config(),
        );
        futures::pin_mut!(stream);
        let mut streaming = false;
        let mut pending = false;
        let mut publications = 0;
        let mut chunks = 0;
        let mut delivered = false;
        let mut final_text = None;
        let mut intake_while_streaming = false;
        while let Some(item) = stream.next().await {
            match item.unwrap() {
                LoopStreamItem::AuthoredInputReady { reply, .. } => {
                    reply.send(Ok(Default::default())).unwrap();
                }
                LoopStreamItem::Text(_) => {
                    streaming = true;
                    if publications == 0 {
                        chunks += 1;
                        pending = true;
                        assert!(!delivered, "{name}: unsafe stream boundary consumed input");
                        assert_eq!(model.calls(), 1);
                    }
                }
                LoopStreamItem::ProviderTurnReady { .. } => {
                    streaming = false;
                    publications += 1;
                }
                LoopStreamItem::SteeringBoundary { reply, .. } => {
                    intake_while_streaming |= streaming;
                    let inputs = if pending {
                        assert_eq!(publications, 1);
                        pending = false;
                        delivered = true;
                        vec![crate::loop_stream::TaggedMessage::unassociated(
                            Message::user("late correction"),
                        )]
                    } else {
                        Vec::new()
                    };
                    reply
                        .send(Ok(crate::loop_stream::AuthoredInputPublication {
                            prompt_time: None,
                            folded: inputs,
                        }))
                        .unwrap();
                }
                LoopStreamItem::FinishOrIntake { reply, .. } => {
                    intake_while_streaming |= streaming;
                    assert_eq!(publications, 2);
                    reply
                        .send(Ok(crate::loop_stream::FinishOrIntake::Finished))
                        .unwrap();
                }
                LoopStreamItem::Final { text, .. } => final_text = Some(text),
                _ => {}
            }
        }
        assert_eq!(chunks, 2);
        assert!(delivered);
        assert!(!pending);
        assert_eq!(final_text.as_deref(), Some("corrected answer"));
        let requests = sent_histories(&model);
        assert_eq!(requests.len(), 2);
        assert!(!requests[0].contains("late correction"));
        assert!(requests[1].contains("first answer"));
        assert!(requests[1].contains("late correction"));
        case.check(
            gents_lean_vocab::families::fold_queue_contracts_publication_unsafe_boundary::UnsafeBoundaryObservation {
                accepted: intake_while_streaming,
            },
        );
    }
}

/// Answers with text and a final response reporting `request_id` as the
/// provider's response request id.
fn request_id_model(request_id: Option<&str>) -> ScriptedProvider {
    ScriptedProvider::new([Reply::Stream(vec![
        Step::Chunk(RawStreamingChoice::Message("answer".into())),
        Step::Chunk(RawStreamingChoice::MessageId("msg_1".into())),
        Step::Chunk(RawStreamingChoice::FinalResponse(
            crate::provider::completion::StreamEnd {
                request_id: request_id.map(str::to_owned),
                ..Default::default()
            },
        )),
    ])])
    .claiming_capture()
}

#[nuclei::test]
async fn the_accepted_assistant_message_records_the_final_responses_request_id() {
    async {
        for reported in [Some("req_abc"), None] {
            let stream = crate::loop_stream::run_loop_stream(
                request_id_model(reported),
                Some(RecordingHook::default()),
                TaggedMessage::unassociated(Message::user("hello")),
                Vec::new(),
                Arc::new(Vec::new()),
                steering_loop_config(),
            );
            futures::pin_mut!(stream);
            let mut accepted = Vec::new();
            while let Some(item) = futures::StreamExt::next(&mut stream).await {
                match item.expect("scripted loop completes") {
                    crate::loop_stream::LoopStreamItem::AuthoredInputReady { reply, .. } => {
                        reply.send(Ok(Default::default())).unwrap();
                    }
                    crate::loop_stream::LoopStreamItem::ProviderTurnReady { message, .. } => {
                        accepted.push(message);
                    }
                    crate::loop_stream::LoopStreamItem::SteeringBoundary { reply, .. } => {
                        reply.send(Ok(Default::default())).unwrap();
                    }
                    crate::loop_stream::LoopStreamItem::FinishOrIntake { reply, .. } => {
                        reply
                            .send(Ok(crate::loop_stream::FinishOrIntake::Finished))
                            .ok();
                    }
                    _ => {}
                }
            }
            let [Message::Assistant { id, request_id, .. }] = accepted.as_slice() else {
                panic!("one assistant turn expected: {accepted:?}");
            };
            assert_eq!(id.as_deref(), Some("msg_1"));
            assert_eq!(request_id.as_deref(), reported);
        }
    }
    .await;
}

#[nuclei::test]
async fn serial_and_parallel_admission_follow_the_accepted_turn_and_stop_without_invoking() {
    use futures::StreamExt;

    for case in gents_lean_vocab::families::admission_handoff_owned_loop::cases() {
        let mut invocations = Vec::new();
        for count in [1, 2] {
            let mut choices = Vec::new();
            for index in 0..count {
                let RawStreamingChoice::ToolCall(mut call) = scripted_tool_call() else {
                    unreachable!()
                };
                call.id = format!("call-{index}");
                call.internal_call_id = format!("call-{index}");
                call.call_id = Some(format!("call-{index}"));
                call.arguments = serde_json::json!({"text": format!("input-{index}")});
                choices.push(RawStreamingChoice::ToolCall(call));
            }
            choices.push(RawStreamingChoice::FinalResponse(Default::default()));
            let model = scripted(vec![choices]);
            let invoked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let tools: Arc<Vec<Box<dyn ToolDyn>>> =
                Arc::new(vec![Box::new(ReadEchoTool(invoked.clone()))]);
            let gate = Arc::new(AdmissionGate::default());
            let hook = RecordingHook {
                admission_gate: Some(gate.clone()),
                ..Default::default()
            };
            let observed = hook.clone();
            let mut stream = Box::pin(crate::loop_stream::run_loop_stream(
                model,
                Some(hook),
                TaggedMessage::unassociated(Message::user("work")),
                Vec::new(),
                tools,
                steering_loop_config(),
            ));
            loop {
                match stream
                    .next()
                    .await
                    .expect("stream item")
                    .expect("stream succeeds")
                {
                    crate::loop_stream::LoopStreamItem::AuthoredInputReady { reply, .. }
                    | crate::loop_stream::LoopStreamItem::SteeringBoundary { reply, .. } => {
                        reply.send(Ok(Default::default())).unwrap();
                    }
                    crate::loop_stream::LoopStreamItem::ProviderTurnReady { .. } => break,
                    _ => {}
                }
            }
            assert!(
                !observed
                    .calls()
                    .iter()
                    .any(|call| matches!(call, RecordedCall::ToolCall { .. })),
                "turn publication precedes admission"
            );
            let mut next = Box::pin(stream.next());
            nuclei::select! {
                () = gate.entered.notified() => {},
                result = &mut next => panic!("hook did not hold admission: {result:?}"),
            }
            drop(next);
            drop(stream);
            gate.release.notify_one();
            invocations.push(invoked.load(std::sync::atomic::Ordering::SeqCst) != 0);
        }
        assert!(
            invocations.windows(2).all(|pair| pair[0] == pair[1]),
            "{invocations:?}"
        );
        case.check(invocations[0]);
    }
}

#[nuclei::test]
async fn empty_output_is_retried_through_the_owned_loop() {
    let model = scripted(vec![
        vec![RawStreamingChoice::FinalResponse(Default::default())],
        vec![
            RawStreamingChoice::Message("recovered".into()),
            RawStreamingChoice::FinalResponse(Default::default()),
        ],
    ]);
    let mut config = test_loop_config();
    config.retry_policy.transport_backoff = vec![std::time::Duration::ZERO];
    let answer = run_loop_to_text(
        model.clone(),
        Message::user("hello"),
        Vec::new(),
        Arc::new(Vec::new()),
        config,
    )
    .await
    .expect("an empty provider response should be resampled");
    assert_eq!(answer, "recovered");
    assert_eq!(model.calls(), 2);
}

#[nuclei::test]
async fn exhausted_backend_failure_retains_its_typed_availability_verdict() {
    use futures::StreamExt;
    let mut config = test_loop_config();
    config.retry_policy = crate::completion_retry::CompletionRetryPolicy::no_retry();
    let mut stream = Box::pin(crate::loop_stream::run_loop_stream::<
        _,
        crate::session_hook::NoopSessionHook,
    >(
        ScriptedProvider::responding(|_| Reply::provider_error("HTTP status 503: unavailable"))
            .claiming_capture(),
        None,
        TaggedMessage::unassociated(Message::user("hello")),
        Vec::new(),
        Arc::new(Vec::new()),
        config,
    ));
    while let Some(item) = stream.next().await {
        if let Err(error) = item {
            assert!(matches!(
                error.loop_verdict(),
                Some((crate::error::LoopVerdict::BackendUnavailable, _))
            ));
            return;
        }
    }
    panic!("unavailable provider must produce a typed failure");
}

#[nuclei::test]
async fn exhausted_capture_refusal_is_not_a_backend_availability_verdict() {
    use futures::StreamExt;
    let mut config = test_loop_config();
    config.retry_policy = crate::completion_retry::CompletionRetryPolicy::no_retry();
    // A transient store timeout under the capture routes through the dedicated
    // store-transient lane (`CaptureStoreTransient`), and the provider call was
    // never issued: when exhausted the run must end as a failure of the
    // request, not park as backend unavailability.
    let refusal = || {
        crate::provider::http::Error::Instance(Box::new(
            crate::rendered_request::transport::TransportError::CaptureFailed {
                capture_scope: "inference.1".to_string(),
                turn_index: 0,
                attempt: 0,
                source: crate::rendered_request::scope::CaptureBodyError::Persist(
                    crate::rendered_request::RenderedRequestError::TransientStore(Box::new(
                        std::io::Error::other("query execution timed out after 30 seconds"),
                    )),
                ),
            },
        ))
    };
    let mut stream = Box::pin(crate::loop_stream::run_loop_stream::<
        _,
        crate::session_hook::NoopSessionHook,
    >(
        ScriptedProvider::responding(move |_| {
            Reply::Fail(crate::provider::error::CompletionError::HttpError(refusal()))
        })
        .claiming_capture(),
        None,
        TaggedMessage::unassociated(Message::user("hello")),
        Vec::new(),
        Arc::new(Vec::new()),
        config,
    ));
    while let Some(item) = stream.next().await {
        if let Err(error) = item {
            assert!(
                error.loop_verdict().is_none(),
                "a capture refusal must not carry a loop verdict: {error}"
            );
            assert!(
                error
                    .to_string()
                    .contains("rendered-request capture failed"),
                "the failure must name the capture refusal: {error}"
            );
            return;
        }
    }
    panic!("a capture refusal must end the stream with a failure");
}

#[nuclei::test]
async fn transient_capture_store_timeout_retries_independently_of_transport_budget() {
    let mut config = test_loop_config();
    config.retry_policy.transport_backoff = Vec::new();
    config.retry_policy.store_transient_backoff = vec![
        std::time::Duration::ZERO,
        std::time::Duration::ZERO,
        std::time::Duration::ZERO,
    ];
    let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let attempts_for_provider = Arc::clone(&attempts);
    let model = ScriptedProvider::responding(move |_| {
        let attempt = attempts_for_provider.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if attempt < 2 {
            Reply::Fail(crate::provider::error::CompletionError::HttpError(
                crate::provider::http::Error::Instance(Box::new(
                    crate::rendered_request::transport::TransportError::CaptureFailed {
                        capture_scope: "inference.1".to_string(),
                        turn_index: 0,
                        attempt: u32::try_from(attempt).expect("attempt"),
                        source: crate::rendered_request::scope::CaptureBodyError::Persist(
                            crate::rendered_request::RenderedRequestError::TransientStore(
                                Box::new(std::io::Error::other(
                                    "embedded transaction commit timed out after 60s",
                                )),
                            ),
                        ),
                    },
                )),
            ))
        } else {
            Reply::Stream(vec![
                crate::test_support::scripted_provider::Step::Chunk(RawStreamingChoice::Message(
                    "recovered after store spike".into(),
                )),
                crate::test_support::scripted_provider::Step::Chunk(
                    RawStreamingChoice::FinalResponse(Default::default()),
                ),
            ])
        }
    })
    .claiming_capture();
    let answer = run_loop_to_text(
        model,
        Message::user("hello"),
        Vec::new(),
        Arc::new(Vec::new()),
        config,
    )
    .await
    .expect("capture store-transient timeouts must retry independently of transport_backoff");
    assert_eq!(answer, "recovered after store spike");
    assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 3);
}

#[nuclei::test]
async fn foreground_tool_turn_carries_published_assistant_time_into_next_turn() {
    use futures::StreamExt;
    use gents_protocol::message_time::{MessageTime, MessageTimeKind, MessageTimeMode};

    let model = scripted(vec![
        vec![
            RawStreamingChoice::Message("checking".into()),
            scripted_tool_call(),
            RawStreamingChoice::FinalResponse(Default::default()),
        ],
        vec![
            RawStreamingChoice::Message("done".into()),
            RawStreamingChoice::FinalResponse(Default::default()),
        ],
    ]);
    let mut config = steering_loop_config();
    config.provider_input_counter = Arc::new(
        (*config.provider_input_counter)
            .clone()
            .with_message_time_mode(MessageTimeMode::All),
    );
    let invoked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let tools: Arc<Vec<Box<dyn ToolDyn>>> = Arc::new(vec![Box::new(ReadEchoTool(invoked.clone()))]);
    let mut stream = Box::pin(crate::loop_stream::run_loop_stream(
        model.clone(),
        Some(RecordingHook::default()),
        TaggedMessage::unassociated(Message::user("work")),
        Vec::new(),
        tools,
        config,
    ));
    let published_time = MessageTime {
        kind: MessageTimeKind::Assistant,
        created: 1_775_000_123,
        predecessor: None,
    };
    while let Some(item) = stream.next().await {
        match item.expect("stream succeeds") {
            crate::loop_stream::LoopStreamItem::AuthoredInputReady { reply, .. }
            | crate::loop_stream::LoopStreamItem::SteeringBoundary { reply, .. } => {
                reply.send(Ok(Default::default())).unwrap();
            }
            crate::loop_stream::LoopStreamItem::FinishOrIntake { reply, .. } => {
                reply
                    .send(Ok(crate::loop_stream::FinishOrIntake::Finished))
                    .unwrap();
            }
            crate::loop_stream::LoopStreamItem::ProviderTurnReady {
                turn: 0,
                message_time_reply: Some(reply),
                ..
            } => {
                reply.send(Some(published_time)).unwrap();
            }
            crate::loop_stream::LoopStreamItem::ProviderTurnReady {
                message_time_reply: Some(reply),
                ..
            } => {
                reply.send(None).unwrap();
            }
            _ => {}
        }
    }
    let histories = sent_histories(&model);
    assert_eq!(histories.len(), 2);
    assert!(
        histories[1].contains("[at: 2026-03-31T23:35:23Z]\\nchecking"),
        "second turn should carry persisted assistant timestamp: {}",
        histories[1]
    );
}

#[test]
fn compaction_projection_retains_recorded_message_times_and_matches_exact_split() {
    use gents_protocol::message_time::{MessageTime, MessageTimeKind, MessageTimeMode};

    let profile = crate::provider_input::ProviderInputProfile::OpenAiResponsesNormalized;
    let mut user_row = TaggedMessage::unassociated(Message::user("first question"));
    user_row.message_time = Some(MessageTime {
        kind: MessageTimeKind::Operator,
        created: 1_775_000_000,
        predecessor: None,
    });
    let mut assistant_row = TaggedMessage::unassociated(Message::assistant("first reply"));
    assistant_row.message_time = Some(MessageTime {
        kind: MessageTimeKind::Assistant,
        created: 1_775_000_060,
        predecessor: None,
    });
    let mut second_user = TaggedMessage::unassociated(Message::user("follow-up"));
    second_user.message_time = Some(MessageTime {
        kind: MessageTimeKind::Operator,
        created: 1_775_000_120,
        predecessor: Some(1_775_000_000),
    });
    let rows = vec![user_row, assistant_row, second_user];

    let projected =
        crate::loop_stream::provider_messages_with_time(profile, MessageTimeMode::All, &rows);
    assert_eq!(projected.len(), 3);
    assert!(format!("{:?}", projected[0]).contains("[at: 2026-03-31T23:33:20Z]"));
    assert!(format!("{:?}", projected[1]).contains("[at: 2026-03-31T23:34:20Z]"));
    assert!(format!("{:?}", projected[2]).contains("+2m00s since previous turn"));

    let exact = crate::compaction::ExactReduction {
        compacted_prefix: &projected[..2],
        retained_suffix: &projected[2..],
        checkpoint: "summary",
    };
    let reduced = crate::loop_stream::association_reduction_with_time(
        profile,
        MessageTimeMode::All,
        &rows,
        exact,
    )
    .expect("exact reduction must match time-projected association view");
    // The stored reduction carries unrendered messages so attaching MessageTime
    // on rebuild or restore never double-stamps the retained suffix.
    assert_eq!(
        reduced.exact().compacted_prefix,
        &[rows[0].message.clone(), rows[1].message.clone()]
    );
    assert_eq!(reduced.exact().retained_suffix, &[rows[2].message.clone()]);
    let rebuilt_suffix = vec![TaggedMessage {
        message_time: rows[2].message_time,
        message: reduced.exact().retained_suffix[0].clone(),
        ..TaggedMessage::unassociated(Message::user(""))
    }];
    let reprojected = crate::loop_stream::provider_messages_with_time(
        profile,
        MessageTimeMode::All,
        &rebuilt_suffix,
    );
    let rendered = format!("{:?}", reprojected[0]);
    assert_eq!(
        rendered.matches("[at: 2026-03-31T23:35:20Z").count(),
        1,
        "retained suffix must be stamped exactly once on rebuild: {rendered}"
    );
}

fn scripted_echo_call(
    id: &str,
    text: &str,
) -> RawStreamingChoice<crate::provider::completion::StreamEnd> {
    RawStreamingChoice::ToolCall(RawStreamingToolCall {
        id: id.to_string(),
        internal_call_id: id.to_string(),
        call_id: Some(id.to_string()),
        name: "echo".to_string(),
        arguments: serde_json::json!({"text": text}),
        signature: None,
        additional_params: None,
        raw_arguments: None,
    })
}

#[nuclei::test]
async fn codex_input_extends_verbatim_until_compaction_and_from_the_new_checkpoint() {
    use crate::backend_provider::BackendProviderKind;
    use crate::loop_stream::{TurnCompactionOutcome, TurnReductionCommit};
    use crate::openai_wire::OpenAiWireApi;
    use crate::provider_input::ProviderInputCounter;

    let model = scripted(vec![
        vec![
            scripted_echo_call("call_1", "first"),
            RawStreamingChoice::FinalResponse(Default::default()),
        ],
        vec![
            scripted_echo_call("call_2", &"large result ".repeat(1_000)),
            RawStreamingChoice::FinalResponse(Default::default()),
        ],
        vec![
            scripted_echo_call("call_3", "after reduction"),
            RawStreamingChoice::FinalResponse(Default::default()),
        ],
        vec![
            RawStreamingChoice::Message("done".into()),
            RawStreamingChoice::FinalResponse(Default::default()),
        ],
    ]);
    let mut config = test_loop_config();
    let counter = Arc::new(ProviderInputCounter::new(
        BackendProviderKind::ChatGptCodex,
        OpenAiWireApi::Responses,
        "test-model",
    ));
    config.provider_input_counter = counter.clone();
    config.context_message = Some(Message::user("<context>initial instructions</context>"));
    config.additional_params = Some(serde_json::json!({"prompt_cache_key": "session"}));
    config.context_window = 2_048;
    config.max_tokens = Some(128);
    config.turn_compactor = Some(Arc::new(|_| {
        Box::pin(async {
            Ok(TurnCompactionOutcome::Reduced {
                messages: vec![TaggedMessage::unassociated(Message::user("checkpoint"))],
                reduction_key: "reduction".into(),
                adopted_reduction_keys: Vec::new(),
                commit: TurnReductionCommit::new(|| async { Ok(()) }),
            })
        })
    }));
    let tools: Vec<Box<dyn ToolDyn>> = vec![Box::new(EchoTool {
        calls: Arc::new(Mutex::new(Vec::new())),
        policy_allows: true,
    })];
    let window = config.context_window;
    run_loop_to_text(
        model.clone(),
        Message::user("work"),
        Vec::new(),
        Arc::new(tools),
        config,
    )
    .await
    .unwrap();

    let requests = model.requests();
    let bodies = requests
        .iter()
        .map(|request| {
            let input = counter.estimate_request(request).unwrap();
            assert!(input + request.max_tokens.unwrap() as usize <= window);
            counter.project_body(request).unwrap()
        })
        .collect::<Vec<_>>();
    let [first, second, compacted, follow_up] = bodies.as_slice() else {
        panic!("expected four dispatches");
    };
    for body in &bodies {
        assert_eq!(body["instructions"], first["instructions"]);
        assert_eq!(body["tools"], first["tools"]);
        assert_eq!(body["prompt_cache_key"], "session");
    }
    let assert_extension = |previous: &serde_json::Value, next: &serde_json::Value| {
        let prefix = previous["input"].as_array().unwrap();
        let extended = next["input"].as_array().unwrap();
        assert!(extended.len() > prefix.len());
        assert_eq!(
            serde_json::to_vec(prefix).unwrap(),
            serde_json::to_vec(&extended[..prefix.len()]).unwrap()
        );
    };
    assert!(first["input"]
        .to_string()
        .contains("<context>initial instructions</context>"));
    assert_extension(first, second);
    assert!(second["input"].to_string().contains("FIRST"));
    assert!(compacted["input"].to_string().contains("checkpoint"));
    assert!(!compacted["input"].to_string().contains("FIRST"));
    assert_extension(compacted, follow_up);
}

/// Lean `Runtime.TurnProgress.Streak.reduce`: a run that repeats its calls after
/// a context reduction took their results is not stopped for no progress.
#[nuclei::test]
async fn calls_repeated_after_a_context_reduction_are_progress() {
    use crate::backend_provider::BackendProviderKind;
    use crate::loop_stream::{TurnCompactionOutcome, TurnReductionCommit};
    use crate::openai_wire::OpenAiWireApi;
    use crate::provider_input::ProviderInputCounter;

    let small = ["a", "b", "c", "d", "e", "f"].map(str::to_owned);
    let large = "large result ".repeat(1_000);
    let calls = small.iter().chain([&large]).chain(&small);
    let mut turns = calls
        .enumerate()
        .map(|(index, text)| {
            vec![
                scripted_echo_call(&format!("call_{index}"), text),
                RawStreamingChoice::FinalResponse(Default::default()),
            ]
        })
        .collect::<Vec<_>>();
    turns.push(vec![
        RawStreamingChoice::Message("done".into()),
        RawStreamingChoice::FinalResponse(Default::default()),
    ]);
    let reductions = Arc::new(Mutex::new(0));
    let mut config = test_loop_config();
    config.no_progress_stop = true;
    config.max_turns = 20;
    config.provider_input_counter = Arc::new(ProviderInputCounter::new(
        BackendProviderKind::ChatGptCodex,
        OpenAiWireApi::Responses,
        "test-model",
    ));
    config.context_window = 2_048;
    config.max_tokens = Some(128);
    let counted = reductions.clone();
    config.turn_compactor = Some(Arc::new(move |_| {
        *counted.lock().unwrap() += 1;
        Box::pin(async {
            Ok(TurnCompactionOutcome::Reduced {
                messages: vec![TaggedMessage::unassociated(Message::user("checkpoint"))],
                reduction_key: "reduction".into(),
                adopted_reduction_keys: Vec::new(),
                commit: TurnReductionCommit::new(|| async { Ok(()) }),
            })
        })
    }));
    let tools: Vec<Box<dyn ToolDyn>> = vec![Box::new(EchoTool {
        calls: Arc::new(Mutex::new(Vec::new())),
        policy_allows: true,
    })];
    let text = run_loop_to_text(
        scripted(turns),
        Message::user("work"),
        Vec::new(),
        Arc::new(tools),
        config,
    )
    .await
    .expect("calls whose results a reduction took may be made again");
    assert_eq!(text, "done");
    assert_eq!(*reductions.lock().unwrap(), 1);
}

/// Lean `Runtime.TurnProgress`: a call `admit_tool` refuses still records its
/// print so distinct refused calls count as progress while identical refused
/// turns trip `no_progress`.
#[nuclei::test]
async fn admission_refused_tool_calls_record_turn_progress_prints() {
    let distinct = scripted(vec![
        vec![
            scripted_echo_call("call_1", "one"),
            RawStreamingChoice::FinalResponse(Default::default()),
        ],
        vec![
            scripted_echo_call("call_2", "two"),
            RawStreamingChoice::FinalResponse(Default::default()),
        ],
        vec![
            scripted_echo_call("call_3", "three"),
            RawStreamingChoice::FinalResponse(Default::default()),
        ],
        vec![
            scripted_echo_call("call_4", "four"),
            RawStreamingChoice::FinalResponse(Default::default()),
        ],
        vec![
            RawStreamingChoice::Message("recovered".into()),
            RawStreamingChoice::FinalResponse(Default::default()),
        ],
    ]);
    let mut config = test_loop_config();
    config.no_progress_stop = true;
    config.max_turns = 10;
    config.max_invalid_tool_calls = 10;
    config.repeated_tool_failure_limit = 10;
    let tools: Vec<Box<dyn ToolDyn>> = vec![Box::new(EchoTool {
        calls: Arc::new(Mutex::new(Vec::new())),
        policy_allows: false,
    })];
    let text = run_loop_to_text(
        distinct.clone(),
        Message::user("try distinct args"),
        Vec::new(),
        Arc::new(tools),
        config.clone(),
    )
    .await
    .expect("distinct refused calls count as progress and let the model recover");
    assert_eq!(text, "recovered");
    assert_eq!(distinct.requests().len(), 5);

    let repeated = scripted(vec![
        vec![
            scripted_echo_call("call_1", "same"),
            RawStreamingChoice::FinalResponse(Default::default()),
        ],
        vec![
            scripted_echo_call("call_2", "same"),
            RawStreamingChoice::FinalResponse(Default::default()),
        ],
        vec![
            scripted_echo_call("call_3", "same"),
            RawStreamingChoice::FinalResponse(Default::default()),
        ],
        vec![
            scripted_echo_call("call_4", "same"),
            RawStreamingChoice::FinalResponse(Default::default()),
        ],
        vec![
            scripted_echo_call("call_5", "same"),
            RawStreamingChoice::FinalResponse(Default::default()),
        ],
        vec![
            scripted_echo_call("call_6", "same"),
            RawStreamingChoice::FinalResponse(Default::default()),
        ],
        vec![
            scripted_echo_call("call_7", "same"),
            RawStreamingChoice::FinalResponse(Default::default()),
        ],
        vec![
            RawStreamingChoice::Message("unreachable".into()),
            RawStreamingChoice::FinalResponse(Default::default()),
        ],
    ]);
    let tools: Vec<Box<dyn ToolDyn>> = vec![Box::new(EchoTool {
        calls: Arc::new(Mutex::new(Vec::new())),
        policy_allows: false,
    })];
    let error = run_loop_to_text(
        repeated.clone(),
        Message::user("repeat refused call"),
        Vec::new(),
        Arc::new(tools),
        config,
    )
    .await
    .expect_err("identical refused calls must hit the no-progress stop");
    assert!(
        matches!(
            error,
            crate::loop_stream::OneShotError::LoopStream(ref stream_error)
                if matches!(
                    stream_error.loop_verdict(),
                    Some((crate::error::LoopVerdict::NoProgress, _))
                )
        ),
        "unexpected error: {error}"
    );
    assert_eq!(repeated.requests().len(), 7);
}

/// Lean `Runtime.TurnProgress.Streak.outOfReads`: a run whose reads never
/// repeat is reminded at the write-within limit, ended at twice the limit, and
/// without a limit runs on.
#[nuclei::test]
async fn write_within_reminds_at_the_limit_and_ends_with_no_write() {
    let turns =
        |count: usize| -> Vec<Vec<RawStreamingChoice<crate::provider::completion::StreamEnd>>> {
            (0..count)
                .map(|index| {
                    let id = format!("call_{index}");
                    let text = format!("read {index}");
                    vec![
                        scripted_echo_call(&id, &text),
                        RawStreamingChoice::FinalResponse(Default::default()),
                    ]
                })
                .collect()
        };
    let mut config = test_loop_config();
    config.no_progress_stop = true;
    config.max_turns = 10;
    config.write_within = Some(3);
    let limited = scripted(turns(8));
    let tools: Vec<Box<dyn ToolDyn>> = vec![Box::new(EchoTool {
        calls: Arc::new(Mutex::new(Vec::new())),
        policy_allows: true,
    })];
    let error = run_loop_to_text(
        limited.clone(),
        Message::user("read without end"),
        Vec::new(),
        Arc::new(tools),
        config.clone(),
    )
    .await
    .expect_err("six calls without a write must end the request");
    assert!(
        matches!(
            error,
            crate::loop_stream::OneShotError::LoopStream(ref stream_error)
                if matches!(
                    stream_error.loop_verdict(),
                    Some((crate::error::LoopVerdict::NoWrite, _))
                )
        ),
        "unexpected error: {error}"
    );
    assert_eq!(limited.requests().len(), 6);
    let histories = sent_histories(&limited);
    assert!(!histories[2].contains("without writing anything"));
    assert!(histories[3].contains("without writing anything"));
    assert!(histories[3].contains("ends after 6 tool calls"));

    let mut unlimited_config = config;
    unlimited_config.write_within = None;
    let mut unlimited_turns = turns(8);
    unlimited_turns.push(vec![
        RawStreamingChoice::Message("finished".into()),
        RawStreamingChoice::FinalResponse(Default::default()),
    ]);
    let unlimited = scripted(unlimited_turns);
    let tools: Vec<Box<dyn ToolDyn>> = vec![Box::new(EchoTool {
        calls: Arc::new(Mutex::new(Vec::new())),
        policy_allows: true,
    })];
    let text = run_loop_to_text(
        unlimited.clone(),
        Message::user("read without limit"),
        Vec::new(),
        Arc::new(tools),
        unlimited_config,
    )
    .await
    .expect("without a limit the reads do not end the request");
    assert_eq!(text, "finished");
    assert_eq!(unlimited.requests().len(), 9);
}
