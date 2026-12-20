use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use futures::StreamExt;
use gents_protocol::message::Message;

use crate::completion_retry::CompletionRetryPolicy;
use crate::loop_stream::{
    run_loop_stream, LoopConfig, LoopStreamItem, TaggedMessage, OUTPUT_LIMIT_REMINDER,
};
use crate::rendered_request::scope::{arming_sink, CaptureScopeKind};
use crate::session_hook::NoopSessionHook;
use crate::test_support::doubles::{test_capture_scope, OutputLimitModel};

fn config() -> LoopConfig {
    let mut config = crate::test_support::owned_loop::test_loop_config();
    config.preamble = None;
    config.on_rendered_request = Some(arming_sink(CaptureScopeKind::Inference));
    config.retry_policy = CompletionRetryPolicy::interactive_default();
    config.max_turns = 1;
    config.provider_call.capture = Some(test_capture_scope());
    config
}

#[nuclei::test]
async fn output_limit_guidance_reaches_the_next_provider_turn() {
    let calls = Arc::new(AtomicUsize::new(0));
    let requests = Arc::new(Mutex::new(Vec::new()));
    let model = OutputLimitModel {
        calls: calls.clone(),
        requests: requests.clone(),
    };
    let stream = run_loop_stream::<_, NoopSessionHook>(
        model,
        None,
        TaggedMessage::unassociated(Message::user("hello")),
        Vec::new(),
        Arc::new(Vec::new()),
        config(),
    );
    futures::pin_mut!(stream);
    let mut retracted = false;
    let mut retry_wakes = 0;
    let mut final_text = None;
    while let Some(item) = stream.next().await {
        match item.unwrap() {
            LoopStreamItem::TurnRetracted { .. } => retracted = true,
            LoopStreamItem::RetryWake => retry_wakes += 1,
            LoopStreamItem::Final { text, .. } => final_text = Some(text),
            _ => {}
        }
    }
    assert!(retracted);
    assert_eq!(retry_wakes, 1);
    assert_eq!(final_text.as_deref(), Some("guided"));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(requests[1]
        .chat_history
        .iter()
        .any(|message| serde_json::to_string(message)
            .unwrap()
            .contains(OUTPUT_LIMIT_REMINDER)));
}
