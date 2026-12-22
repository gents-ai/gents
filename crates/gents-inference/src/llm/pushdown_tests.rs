use gents_loop::completion_retry::{failure_class, FailureClass};
use gents_loop::provider::error::classify_completion_error;

fn provider_stream_malformed(after_preview: bool) -> gents_loop::provider::error::CompletionError {
    use crate::clients::claude_messages::{parse_messages_sse, MessagesSseState};
    if !after_preview {
        let sse = "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\"}}\n\n";
        return parse_messages_sse(sse, &Default::default())
            .expect_err("provider truncation must reach the model boundary");
    }
    let mut parser = MessagesSseState::new(Default::default());
    let preview_sse = "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"partial\"}}\n\n";
    let mut saw_preview = false;
    for line in preview_sse.lines() {
        for event in parser.push_line(line).expect("provider preview") {
            saw_preview |= matches!(
                event,
                gents_loop::provider::streaming::RawStreamingChoice::ReasoningDelta { .. }
            );
        }
    }
    assert!(
        saw_preview,
        "the after-preview origin needs a real preview item"
    );
    parser
        .finish()
        .expect_err("provider truncated after preview")
}

async fn origin_error(
    origin: &str,
    after_preview: bool,
) -> gents_loop::provider::error::StreamingError {
    let completion = match origin {
        "local_request_build" => {
            gents_loop::provider::error::CompletionError::RequestError(Box::new(
                std::io::Error::new(std::io::ErrorKind::InvalidInput, "malformed local request"),
            ))
        }
        "retryable_transport" => {
            gents_loop::provider::error::CompletionError::ProviderError("connection reset".into())
        }
        "capture_store_transient" => {
            use gents_loop::provider::http::{Request, Transport};
            use gents_loop::provider_call::ProviderCall;
            use gents_loop::rendered_request::scope::{arm, CaptureScopeKind, RequestCaptureScope};
            use gents_loop::rendered_request::{
                AssemblyBuildPath, AssemblyTrace, RenderedRequestCaptureSink,
                RenderedRequestCapturingHttpClient, RenderedRequestContext, RenderedRequestError,
            };
            use gents_loop::test_support::counting_transport::CountingInner;

            let sink: RenderedRequestCaptureSink = std::sync::Arc::new(|_| {
                Box::pin(async {
                    Err(RenderedRequestError::TransientStore(Box::new(
                        std::io::Error::other("embedded transaction commit timed out after 60s"),
                    )))
                })
            });
            let context = RenderedRequestContext {
                request_doc_id: "bae-req-1".into(),
                request_commit_cid: "bafy-commit-1".into(),
                request_id: "req-1".into(),
                node_did: "did:key:node".into(),
                requester_did: "did:key:requester".into(),
                agent_did: "did:key:agent".into(),
                session_id: "session-1".into(),
                model_name: "model".into(),
                provider_family: Some("OpenAiCompatible".into()),
            };
            let client = RenderedRequestCapturingHttpClient::new(CountingInner::default());
            let call = ProviderCall {
                capture: Some(std::sync::Arc::new(RequestCaptureScope::new(context, sink))),
                ..Default::default()
            };
            arm(
                call.capture.as_ref(),
                CaptureScopeKind::Inference,
                0,
                0,
                AssemblyTrace::from_effective_messages(AssemblyBuildPath::Budgeted, Vec::new()),
            )
            .expect("armed");
            let request = Request::builder()
                .method("POST")
                .uri("https://example.test/v1/responses")
                .body(bytes::Bytes::from_static(br#"{"input":[]}"#))
                .expect("request");
            let error = match Transport::send_streaming(&client, &call, request).await {
                Err(error) => error,
                Ok(_) => panic!("transient capture store error must refuse send"),
            };
            gents_loop::provider::error::CompletionError::HttpError(error)
        }
        "provider_stream_malformed" => provider_stream_malformed(after_preview),
        "provider_account_limited" => gents_loop::provider::error::CompletionError::ProviderError(
            gents_loop::provider_limit::ProviderLimitHeaders {
                usage_exhausted: true,
                account_rotated: true,
                ..Default::default()
            }
            .annotate("Claude Messages HTTP 429 Too Many Requests (request-id -) body=usage limit"),
        ),
        "provider_reasoning_rejected" => {
            gents_loop::provider::error::CompletionError::ProviderError(
                "400 invalid_request_error: messages.5.content.0: Invalid `signature` in \
             `thinking` block. The block is bound to a different conversation."
                    .into(),
            )
        }
        other => panic!("unknown modeled failure origin {other}"),
    };
    gents_loop::provider::error::StreamingError::Completion(completion)
}

fn class_name(class: FailureClass) -> &'static str {
    match class {
        FailureClass::Transport => "transport",
        FailureClass::EmptySample => "empty_sample",
        FailureClass::EmptyWithoutFinish => "empty_without_finish",
        FailureClass::OutputLimit => "output_limit",
        FailureClass::ParseBadRequest => "parse_bad_request",
        FailureClass::ReasoningRejected => "reasoning_rejected",
        FailureClass::ContextOverflow => "context_overflow",
        FailureClass::AccountLimited => "account_limited",
        FailureClass::CaptureStoreTransient => "capture_store_transient",
        FailureClass::Permanent => "permanent",
    }
}

#[nuclei::test]
async fn provider_failure_origins_classify_as_the_lean_model() {
    gents_lean_vocab::snapshot().await;
    for case in gents_lean_vocab::families::completion_retry_contracts_origin_class::cases::<
        String,
        String,
    >() {
        let classified = classify_completion_error(
            &origin_error(&case.input.failure_origin, case.input.after_preview).await,
        );
        case.check(
            gents_lean_vocab::families::completion_retry_contracts_origin_class::OriginOutput {
                classified_failure: class_name(failure_class(&classified)).to_string(),
            },
        );
    }
}
