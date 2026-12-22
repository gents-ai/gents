use std::sync::Mutex;

use crate::rt::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ActivityPhase {
    #[default]
    AwaitingSend,
    Active(Instant),
    Settled,
}

/// Wire-level HTTP/SSE diagnostics observed for one provider attempt
/// (Lean `InferenceCall.Persistence.WireDiagnostics`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WireDiagnostics {
    pub http_status: Option<u16>,
    pub bytes_received: u64,
    pub last_sse_event: Option<String>,
    pub finish_reason: Option<String>,
}

impl WireDiagnostics {
    /// Only SSE-parsed responses (`last_sse_event.is_some()`) that carried no
    /// finish reason classify as `WithoutFinishMetadata`; non-SSE protocols
    /// such as Bedrock binary event streams record `http_status` without SSE
    /// parsing and fall through to `WithStopFinish`.
    pub fn empty_completion_kind(
        &self,
        token_limit_reached: bool,
    ) -> crate::completion_retry::EmptyCompletionKind {
        if token_limit_reached {
            crate::completion_retry::EmptyCompletionKind::AtOutputLimit
        } else if self.http_status.is_some()
            && self.last_sse_event.is_some()
            && self.finish_reason.is_none()
        {
            crate::completion_retry::EmptyCompletionKind::WithoutFinishMetadata
        } else {
            crate::completion_retry::EmptyCompletionKind::WithStopFinish
        }
    }

    pub fn format_finish_metadata(&self) -> String {
        if self.http_status.is_none()
            && self.bytes_received == 0
            && self.last_sse_event.is_none()
            && self.finish_reason.is_none()
        {
            return "none_observed".to_string();
        }
        let finish = self.finish_reason.as_deref().unwrap_or("none");
        let status = self
            .http_status
            .map_or_else(|| "none".to_string(), |status| status.to_string());
        let last_event = self.last_sse_event.as_deref().unwrap_or("none");
        format!(
            "finish_reason={finish},http_status={status},bytes_received={},last_sse_event={last_event}",
            self.bytes_received
        )
    }
}

#[derive(Debug, Default)]
struct ActivityState {
    phase: ActivityPhase,
    accepted: bool,
    stall_reason: Option<String>,
    token_limit_reached: bool,
    unterminated_eof: bool,
    wire: WireDiagnostics,
}

#[derive(Debug, Default)]
pub struct ProviderActivity {
    state: Mutex<ActivityState>,
    received_text_chunks: crate::rt::sync::watch::Sender<usize>,
}

impl ProviderActivity {
    fn lock(&self) -> std::sync::MutexGuard<'_, ActivityState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(crate) fn received_text(&self) {
        self.received_text_chunks.send_modify(|count| *count += 1);
    }

    pub fn received_text_chunks(&self) -> crate::rt::sync::watch::Receiver<usize> {
        self.received_text_chunks.subscribe()
    }

    pub fn touch(&self) {
        self.lock().phase = ActivityPhase::Active(Instant::now());
    }

    /// The provider answered the attempt with a success status: it serves the
    /// request. Sending the attempt and a refusal's body are activity only.
    pub fn accept(&self) {
        let mut state = self.lock();
        state.phase = ActivityPhase::Active(Instant::now());
        state.accepted = true;
    }

    pub fn accepted(&self) -> bool {
        self.lock().accepted
    }

    pub fn settle(&self) {
        self.lock().phase = ActivityPhase::Settled;
    }

    pub(crate) fn observe_unterminated_eof(&self) {
        let mut state = self.lock();
        state.phase = ActivityPhase::Settled;
        state.unterminated_eof = true;
    }

    pub(crate) fn unterminated_eof(&self) -> bool {
        self.lock().unterminated_eof
    }

    pub fn phase(&self) -> ActivityPhase {
        self.lock().phase
    }

    pub(crate) fn observe_token_limit(&self) {
        self.lock().token_limit_reached = true;
    }

    pub fn token_limit_reached(&self) -> bool {
        self.lock().token_limit_reached
    }

    pub fn mark_stalled(&self, reason: String) {
        // The permit drop path reads this after the stalled stream is dropped.
        self.lock().stall_reason = Some(reason);
    }

    pub fn stall_reason(&self) -> Option<String> {
        self.lock().stall_reason.clone()
    }

    pub(crate) fn observe_http_status(&self, status: u16) {
        self.lock().wire.http_status = Some(status);
    }

    pub(crate) fn observe_bytes_received(&self, bytes: u64) {
        let mut state = self.lock();
        state.wire.bytes_received = state.wire.bytes_received.saturating_add(bytes);
    }

    pub(crate) fn observe_wire_event(
        &self,
        last_sse_event: Option<&str>,
        finish_reason: Option<&str>,
    ) {
        let mut state = self.lock();
        if let Some(event) = last_sse_event {
            state.wire.last_sse_event = Some(event.to_owned());
        }
        if let Some(reason) = finish_reason {
            state.wire.finish_reason = Some(reason.to_owned());
        }
    }

    pub fn wire_diagnostics(&self) -> WireDiagnostics {
        self.lock().wire.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::WireDiagnostics;
    use crate::completion_retry::EmptyCompletionKind;

    #[test]
    fn empty_completion_kind_requires_sse_parsing_and_missing_finish_reason() {
        let sse_without_finish = WireDiagnostics {
            http_status: Some(200),
            bytes_received: 14,
            last_sse_event: Some("[DONE]".to_owned()),
            finish_reason: None,
        };
        assert_eq!(
            sse_without_finish.empty_completion_kind(false),
            EmptyCompletionKind::WithoutFinishMetadata
        );

        let sse_with_stop = WireDiagnostics {
            http_status: Some(200),
            bytes_received: 92,
            last_sse_event: Some("[DONE]".to_owned()),
            finish_reason: Some("stop".to_owned()),
        };
        assert_eq!(
            sse_with_stop.empty_completion_kind(false),
            EmptyCompletionKind::WithStopFinish
        );

        let bedrock_binary_stream = WireDiagnostics {
            http_status: Some(200),
            bytes_received: 64,
            last_sse_event: None,
            finish_reason: None,
        };
        assert_eq!(
            bedrock_binary_stream.empty_completion_kind(false),
            EmptyCompletionKind::WithStopFinish
        );

        assert_eq!(
            WireDiagnostics::default().empty_completion_kind(false),
            EmptyCompletionKind::WithStopFinish
        );
        assert_eq!(
            sse_with_stop.empty_completion_kind(true),
            EmptyCompletionKind::AtOutputLimit
        );
        assert_eq!(
            WireDiagnostics::default().format_finish_metadata(),
            "none_observed"
        );
    }
}
