use gents_protocol::message::Message;
use gents_protocol::rendered_request::CaptureScope;

use crate::request_lifecycle::RequestLifecycleControl;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderAttemptClose {
    Retracted,
    Partial,
}

/// What a pending-output mark grew. Reasoning batches more coarsely than
/// visible output, so a writer needs to know which one it is holding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingOutput {
    Reasoning,
    Visible,
}

impl PendingOutput {
    pub fn of_audit(event: &crate::provider_audit::ClaudeAuditEvent) -> Self {
        use crate::provider_audit::{ClaudeAuditEvent, ClaudeBlockKind};
        match event {
            ClaudeAuditEvent::BlockStart {
                kind: ClaudeBlockKind::Text | ClaudeBlockKind::ToolUse { .. },
                ..
            }
            | ClaudeAuditEvent::BlockStop { .. } => Self::Visible,
            ClaudeAuditEvent::BlockStart { .. }
            | ClaudeAuditEvent::ThinkingText { .. }
            | ClaudeAuditEvent::Signature { .. }
            | ClaudeAuditEvent::RedactedData { .. } => Self::Reasoning,
        }
    }
}

pub struct CanonicalPublishedTurn<Accepted> {
    pub message_doc_id: String,
    pub accepted_tools: Vec<Accepted>,
    pub message_time: Option<gents_protocol::message_time::MessageTime>,
}

pub trait CanonicalStreamWriter<L>: StreamWriter
where
    L: RequestLifecycleControl,
{
    type AcceptedToolCall: Send;

    fn publish_authored_message(
        &self,
        lifecycle: &L,
        key: &str,
        message: &Message,
    ) -> impl std::future::Future<Output = Result<String, Self::Error>> + Send;

    fn authored_message_time(
        &self,
        _lifecycle: &L,
        _message_doc_id: &str,
    ) -> impl std::future::Future<
        Output = Result<Option<gents_protocol::message_time::MessageTime>, Self::Error>,
    > + Send {
        async { Ok(None) }
    }

    /// Atomically validates and publishes one candidate; `None` fences a stale
    /// candidate and its remaining ordered batch out of provider input.
    fn try_publish_steering_message(
        &self,
        lifecycle: &L,
        key: &str,
        message: &Message,
    ) -> impl std::future::Future<Output = Result<Option<String>, Self::Error>> + Send {
        async move {
            self.publish_authored_message(lifecycle, key, message)
                .await
                .map(Some)
        }
    }

    fn finish_natural_turn(
        &self,
        _lifecycle: &mut L,
        _message_doc_id: &str,
        _pending_request_doc_ids: &[String],
        _stop_reason: Option<crate::loop_stream::LoopStopReason>,
    ) -> impl std::future::Future<Output = Result<bool, Self::Error>> + Send {
        async { Ok(true) }
    }

    fn start_provider_attempt(
        &self,
        request_doc_id: &str,
        turn: usize,
        attempt: u32,
        capture_scope: CaptureScope,
    ) -> impl std::future::Future<Output = ()> + Send;

    fn flush_native_partial(
        &self,
        lifecycle: &L,
        message: &Message,
    ) -> impl std::future::Future<Output = Result<bool, Self::Error>> + Send;

    fn flush_reasoning_stop(
        &self,
        lifecycle: &L,
        message: &Message,
        block_index: u32,
    ) -> impl std::future::Future<Output = Result<bool, Self::Error>> + Send;

    fn close_provider_attempt(
        &self,
        lifecycle: &L,
        turn: usize,
        attempt: u32,
        close: ProviderAttemptClose,
    ) -> impl std::future::Future<Output = Result<(), Self::Error>> + Send;

    fn publish_native_turn(
        &self,
        lifecycle: &L,
        turn: usize,
        attempt: u32,
        message: &Message,
    ) -> impl std::future::Future<
        Output = Result<CanonicalPublishedTurn<Self::AcceptedToolCall>, Self::Error>,
    > + Send;
}

pub trait StreamWriter: Send + Sync {
    type Error: Into<Box<dyn std::error::Error + Send + Sync>> + Send + Sync + 'static;

    fn mark_pending_output(
        &self,
        _doc_id: &str,
        _output: PendingOutput,
    ) -> impl std::future::Future<Output = Result<bool, Self::Error>> + Send {
        std::future::ready(Ok(true))
    }

    fn write_tokens(
        &self,
        doc_id: &str,
        tokens: &str,
    ) -> impl std::future::Future<Output = Result<bool, Self::Error>> + Send;

    fn write_reasoning(
        &self,
        doc_id: &str,
        reasoning: &str,
    ) -> impl std::future::Future<Output = Result<bool, Self::Error>> + Send;

    fn flush_pending(
        &self,
        doc_id: &str,
    ) -> impl std::future::Future<Output = Result<bool, Self::Error>> + Send;

    /// When the next batch of buffered tokens is due, if any; a driver waits
    /// on this instead of polling so a quiet stream still lands its tokens.
    /// After a successful `flush_pending`, this must return `None` until new
    /// provider output arrives. The owned loop publishes and flushes a turn
    /// before tool admission, so this keeps admission under the driver's
    /// interrupt, shutdown, deadline and lease selection.
    fn next_flush_deadline(
        &self,
        doc_id: &str,
    ) -> impl std::future::Future<Output = Option<crate::rt::time::Instant>> + Send {
        let _ = doc_id;
        std::future::ready(None)
    }

    /// Reset the live tail after a durable commit (a full turn, or a retract),
    /// so a resumed session's live view starts clean from the durable text.
    fn reset_tail(
        &self,
        doc_id: &str,
    ) -> impl std::future::Future<Output = Result<(), Self::Error>> + Send;
}
