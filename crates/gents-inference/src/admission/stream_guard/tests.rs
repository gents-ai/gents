use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use futures::StreamExt;
use gents_loop::provider::completion::StreamEnd;
use gents_loop::provider::streaming::{CompletionStream, ModelStream, RawStreamingChoice};

use crate::admission::stream_guard::StreamGuardLifecycle;
use crate::admission::ProviderCallUsage;
use crate::llm::admitted::hold_stream_guard;
use crate::test_support::doubles::{AsyncFinalizeProbe, DropProbe};

struct OutputLimitProbe {
    output_limit: bool,
    recorded: Arc<Mutex<Option<(String, bool)>>>,
}

impl StreamGuardLifecycle for OutputLimitProbe {
    fn stream_output_limit(&self) -> bool {
        self.output_limit
    }

    fn mark_stream_error_with_usage(
        &mut self,
        error: &str,
        usage: Option<ProviderCallUsage>,
        _cached_input_tokens: gents_loop::provider::completion::CachedInputTokensObservation,
    ) {
        *self.recorded.lock().unwrap() = Some((error.to_owned(), usage.is_some()));
    }
}

#[nuclei::test]
async fn an_empty_output_limit_response_records_a_failure_before_finalizing() {
    let recorded = Arc::new(Mutex::new(None));
    let inner: ModelStream = futures::stream::iter(vec![
        Ok(RawStreamingChoice::ReasoningDelta {
            id: None,
            reasoning: "thinking".to_string(),
        }),
        Ok(RawStreamingChoice::FinalResponse(StreamEnd::default())),
    ])
    .boxed();
    let mut guarded = CompletionStream::new(hold_stream_guard(
        inner,
        OutputLimitProbe {
            output_limit: true,
            recorded: recorded.clone(),
        },
        false,
    ));
    while guarded.next().await.is_some() {}
    assert_eq!(
        recorded
            .lock()
            .unwrap()
            .as_ref()
            .map(|(reason, usage)| (reason.as_str(), *usage)),
        Some((
            gents_loop::completion_retry::EMPTY_OUTPUT_LIMIT_REASON,
            true
        ))
    );
}

#[nuclei::test]
async fn holds_guard_until_stream_eof_and_preserves_final_response_metadata() {
    let drops = Arc::new(AtomicUsize::new(0));
    let inner: ModelStream = futures::stream::iter(vec![
        Ok(RawStreamingChoice::Message("hello".to_string())),
        Ok(RawStreamingChoice::MessageId("msg_123".to_string())),
        Ok(RawStreamingChoice::FinalResponse(StreamEnd::default())),
    ])
    .boxed();
    let mut guarded = CompletionStream::new(hold_stream_guard(
        inner,
        DropProbe {
            drops: drops.clone(),
        },
        false,
    ));

    assert_eq!(drops.load(Ordering::SeqCst), 0);
    assert!(guarded.next().await.is_some());
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    while guarded.next().await.is_some() {}

    assert_eq!(drops.load(Ordering::SeqCst), 1);
    assert_eq!(guarded.message_id.as_deref(), Some("msg_123"));
}

#[nuclei::test]
async fn finalization_failure_replaces_terminal_response_with_error() {
    let (release_tx, release_rx) = nuclei::sync::oneshot::channel();
    let inner: ModelStream = futures::stream::iter(vec![Ok(RawStreamingChoice::FinalResponse(
        StreamEnd::default(),
    ))])
    .boxed();
    let mut guarded = hold_stream_guard(
        inner,
        AsyncFinalizeProbe {
            started: Arc::new(AtomicBool::new(false)),
            finished: Arc::new(AtomicBool::new(false)),
            release: release_rx,
            error: Some("persist failed"),
        },
        false,
    );
    release_tx.send(()).unwrap();

    let error = guarded
        .next()
        .await
        .expect("error item")
        .expect_err("terminal response must not escape after persistence failure");
    assert!(error.to_string().contains("persist failed"));
    assert!(guarded.next().await.is_none());
}

#[nuclei::test]
async fn drops_guard_when_caller_drops_stream_before_eof() {
    let drops = Arc::new(AtomicUsize::new(0));
    let inner: ModelStream = futures::stream::pending().boxed();
    let guarded = hold_stream_guard(
        inner,
        DropProbe {
            drops: drops.clone(),
        },
        false,
    );

    assert_eq!(drops.load(Ordering::SeqCst), 0);
    drop(guarded);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[nuclei::test]
async fn drops_guard_when_inner_stream_errors() {
    let drops = Arc::new(AtomicUsize::new(0));
    let inner: ModelStream = futures::stream::iter(vec![Err(
        gents_loop::provider::error::CompletionError::ProviderError("boom".to_string()),
    )])
    .boxed();
    let mut guarded = hold_stream_guard(
        inner,
        DropProbe {
            drops: drops.clone(),
        },
        false,
    );

    let item = guarded.next().await.expect("error item");
    assert!(item.is_err());
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}
