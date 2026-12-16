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

    pub(crate) fn token_limit_reached(&self) -> bool {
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
