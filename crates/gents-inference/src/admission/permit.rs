use std::sync::{Arc, Mutex};

use defra_node::Node as EmbeddedNode;
use futures::future::BoxFuture;
use gents_loop::provider::completion::CachedInputTokensObservation;
use gents_loop::provider_limit::ProviderLimit;
use gents_protocol::provider_limit::RecordedProviderLimit;
use nuclei::sync::CancellationToken;

use super::client::AdmissionError;
use super::controller::{InferenceCallRecord, PoolPermit};
use super::persistence::{persist_existing_call_terminal, ProviderCallUsage};
use super::stream_guard::StreamGuardLifecycle;
use gents_store::drop_cleanup::DropCleanup;

pub struct AdmissionPermit {
    node: Arc<EmbeddedNode>,
    permit: Option<PoolPermit>,
    call: InferenceCallRecord,
    doc_id: String,
    terminal: Option<PermitTerminal>,
    finished: bool,
    cancel_observer: Option<CancellationToken>,
    terminal_failure_observer: Option<Arc<Mutex<Option<String>>>>,
    provider_activity: Option<Arc<gents_loop::provider_activity::ProviderActivity>>,
    first_token_at: Option<String>,
    runtime: DropCleanup,
}

#[derive(Clone, Debug)]
struct PermitTerminal {
    call_state: &'static str,
    failure_reason: Option<String>,
    provider_limit: Option<RecordedProviderLimit>,
    usage: Option<ProviderCallUsage>,
    cached_input_tokens: CachedInputTokensObservation,
}

impl PermitTerminal {
    fn completed(
        usage: Option<ProviderCallUsage>,
        cached_input_tokens: CachedInputTokensObservation,
    ) -> Self {
        Self {
            call_state: "completed",
            failure_reason: None,
            provider_limit: None,
            usage,
            cached_input_tokens,
        }
    }

    fn failed(reason: &str, max_rate_limit_wait: std::time::Duration) -> Self {
        Self::failed_with_usage(
            reason,
            max_rate_limit_wait,
            None,
            CachedInputTokensObservation::NotAvailable,
        )
    }

    fn failed_with_usage(
        reason: &str,
        max_rate_limit_wait: std::time::Duration,
        usage: Option<ProviderCallUsage>,
        cached_input_tokens: CachedInputTokensObservation,
    ) -> Self {
        let (failure_reason, provider_limit) =
            recorded_failure(reason, chrono::Utc::now(), max_rate_limit_wait);
        Self {
            call_state: "failed",
            failure_reason: Some(failure_reason),
            provider_limit,
            usage,
            cached_input_tokens,
        }
    }

    fn cancelled() -> Self {
        Self {
            call_state: "cancelled",
            failure_reason: Some("Cancelled".to_string()),
            provider_limit: None,
            usage: None,
            cached_input_tokens: CachedInputTokensObservation::NotAvailable,
        }
    }
}

impl AdmissionPermit {
    pub(super) fn new(
        node: Arc<EmbeddedNode>,
        permit: PoolPermit,
        call: InferenceCallRecord,
        doc_id: String,
        cancel_observer: Option<CancellationToken>,
        terminal_failure_observer: Option<Arc<Mutex<Option<String>>>>,
        runtime: DropCleanup,
    ) -> Self {
        Self {
            node,
            permit: Some(permit),
            call,
            doc_id,
            terminal: None,
            finished: false,
            cancel_observer,
            terminal_failure_observer,
            provider_activity: None,
            first_token_at: None,
            runtime,
        }
    }

    #[cfg(test)]
    pub(super) fn attribution_for_test(&self) -> &str {
        &self.call.backend_config_fingerprint
    }

    pub(crate) fn observe_provider_activity(
        &mut self,
        activity: Option<Arc<gents_loop::provider_activity::ProviderActivity>>,
    ) {
        self.provider_activity = activity;
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    pub async fn finish_success(
        &mut self,
        usage: Option<ProviderCallUsage>,
    ) -> Result<(), AdmissionError> {
        self.terminal = Some(PermitTerminal::completed(
            usage,
            CachedInputTokensObservation::NotAvailable,
        ));
        self.finish().await
    }

    pub(crate) async fn finish_failure(&mut self, reason: &str) -> Result<(), AdmissionError> {
        self.terminal = Some(PermitTerminal::failed(
            reason,
            self.call.max_rate_limit_wait,
        ));
        self.finish().await
    }

    pub(crate) fn mark_interrupted(&mut self) {
        if self.finished {
            return;
        }
        self.terminal = Some(PermitTerminal::cancelled());
    }

    async fn finish(&mut self) -> Result<(), AdmissionError> {
        if self.finished {
            return Ok(());
        }
        let terminal = self.terminal.clone().unwrap_or(PermitTerminal::completed(
            None,
            CachedInputTokensObservation::NotAvailable,
        ));
        let wire = self
            .provider_activity
            .as_ref()
            .map(|activity| activity.wire_diagnostics());
        if let Err(error) = persist_existing_call_terminal(
            self.node.clone(),
            &self.call,
            &self.doc_id,
            terminal.call_state,
            terminal.failure_reason.as_deref(),
            terminal.provider_limit,
            terminal.usage,
            terminal.cached_input_tokens,
            self.first_token_at.as_deref(),
            wire.as_ref(),
        )
        .await
        {
            // Charged usage must land durably before the request continues;
            // rehydrate reads only InferenceCall rows.
            if terminal.usage.is_some() {
                return Err(AdmissionError(format!(
                    "persisting terminal InferenceCall usage failed for call {}: {error:#}",
                    self.call.call_id
                )));
            }
            tracing::warn!(call_id = %self.call.call_id, error = %error, "failed to persist terminal inference call state");
        }
        self.finished = true;
        Ok(())
    }
}

impl StreamGuardLifecycle for AdmissionPermit {
    fn observe_progress(&self) {
        if let Some(permit) = &self.permit {
            permit.record_progress();
        }
    }

    fn stream_output_limit(&self) -> bool {
        self.provider_activity
            .as_ref()
            .is_some_and(|activity| activity.token_limit_reached())
    }

    fn mark_stream_success(
        &mut self,
        usage: Option<ProviderCallUsage>,
        cached_input_tokens: CachedInputTokensObservation,
    ) {
        if self.terminal.is_none() {
            self.terminal = Some(PermitTerminal::completed(usage, cached_input_tokens));
        }
    }

    fn mark_stream_error(&mut self, error: &str) {
        if self.terminal.is_none() {
            self.terminal = Some(PermitTerminal::failed(error, self.call.max_rate_limit_wait));
        }
    }

    fn mark_stream_error_with_usage(
        &mut self,
        error: &str,
        usage: Option<ProviderCallUsage>,
        cached_input_tokens: CachedInputTokensObservation,
    ) {
        if self.terminal.is_none() {
            self.terminal = Some(PermitTerminal::failed_with_usage(
                error,
                self.call.max_rate_limit_wait,
                usage,
                cached_input_tokens,
            ));
        }
    }

    fn mark_first_token(&mut self) {
        if self.first_token_at.is_none() {
            self.first_token_at = Some(chrono::Utc::now().to_rfc3339());
        }
    }

    fn finish_stream(self) -> BoxFuture<'static, Result<(), AdmissionError>> {
        let finalizing = Finalizing {
            _in_flight: self.runtime.hold(),
            permit: self,
        };
        Box::pin(finalizing.run())
    }
}

/// A stream's finalizer owns the permit on a task that a dropped stream
/// aborts without joining, so a stop cannot join it either. It is counted in
/// the cleanup tracker from the caller's task, and the count ends only after
/// the permit's `Drop` has counted its own cleanup: fields drop in order.
struct Finalizing {
    permit: AdmissionPermit,
    _in_flight: Option<gents_store::drop_cleanup::CleanupInFlight>,
}

impl Finalizing {
    /// Takes the whole value: an `async move` block that names only
    /// `finalizing.permit` captures that field alone and drops the count when
    /// the block is built.
    async fn run(mut self) -> Result<(), AdmissionError> {
        self.permit.finish().await
    }
}

impl Drop for AdmissionPermit {
    fn drop(&mut self) {
        // Return capacity before field drop, which can block on the observer lock.
        drop(self.permit.take());
        if self.finished {
            return;
        }
        self.finished = true;
        let terminal_failure_reason = self
            .provider_activity
            .as_ref()
            .and_then(|activity| activity.stall_reason())
            .or_else(|| {
                self.terminal_failure_observer
                    .as_ref()
                    .and_then(|observer| match observer.lock() {
                        Ok(reason) => reason.clone(),
                        Err(poisoned) => poisoned.into_inner().clone(),
                    })
            });
        let terminal = self.terminal.clone().unwrap_or_else(|| {
            let cancelled = self
                .cancel_observer
                .as_ref()
                .is_some_and(|t| t.is_cancelled());
            match dropped_terminal(cancelled, terminal_failure_reason) {
                DroppedTerminal::Cancelled => PermitTerminal::cancelled(),
                DroppedTerminal::Observed(reason) => {
                    PermitTerminal::failed(&reason, self.call.max_rate_limit_wait)
                }
                DroppedTerminal::StreamDropped => PermitTerminal {
                    call_state: "failed",
                    failure_reason: Some("StreamDroppedBeforeTerminalResponse".to_string()),
                    provider_limit: None,
                    usage: None,
                    cached_input_tokens: CachedInputTokensObservation::NotAvailable,
                },
            }
        });
        let node = self.node.clone();
        let call_id = self.call.call_id.clone();
        let call = self.call.clone();
        let doc_id = self.doc_id.clone();
        let first_token_at = self.first_token_at.take();
        let wire = self
            .provider_activity
            .as_ref()
            .map(|activity| activity.wire_diagnostics());
        let charged_usage = terminal.usage;
        // Drop must never block a Tokio runtime thread.
        self.runtime.spawn(async move {
            if let Err(error) = persist_existing_call_terminal(
                node,
                &call,
                &doc_id,
                terminal.call_state,
                terminal.failure_reason.as_deref(),
                terminal.provider_limit,
                terminal.usage,
                terminal.cached_input_tokens,
                first_token_at.as_deref(),
                wire.as_ref(),
            )
            .await
            {
                if charged_usage.is_some() {
                    tracing::error!(
                        call_id = %call_id,
                        error = %error,
                        "failed to persist terminal InferenceCall usage on stream drop"
                    );
                } else {
                    tracing::warn!(
                        call_id = %call_id,
                        error = %error,
                        "failed to persist dropped inference call state"
                    );
                }
            }
        });
    }
}

pub(super) enum DroppedTerminal {
    Cancelled,
    Observed(String),
    StreamDropped,
}

pub(super) fn dropped_terminal(cancelled: bool, observed: Option<String>) -> DroppedTerminal {
    if cancelled {
        DroppedTerminal::Cancelled
    } else if let Some(reason) = observed {
        DroppedTerminal::Observed(reason)
    } else {
        DroppedTerminal::StreamDropped
    }
}

/// A failed call's recorded reason and provider-limit verdict (Lean:
/// `InferenceCall.ProviderLimit.verdict`). The verdict is the owned loop's
/// `provider_limit_verdict` under the admitted model's cap, which the loop
/// driving the model holds, so readers of the row never reclassify its text.
/// InferenceCall rows replicate like the request's own reason, so their text
/// goes through the same redaction and bound.
pub fn recorded_failure(
    reason: &str,
    now: chrono::DateTime<chrono::Utc>,
    max_rate_limit_wait: std::time::Duration,
) -> (String, Option<RecordedProviderLimit>) {
    let limit = gents_loop::completion_retry::provider_limit_verdict(
        &gents_loop::error::classify_provider_failure(reason, now),
        now,
        max_rate_limit_wait,
    );
    (
        gents_protocol::failure_text::bounded_text(
            &gents_loop::provider_limit::recorded_failure_reason(reason, limit.as_ref()),
        ),
        limit.as_ref().map(ProviderLimit::recorded),
    )
}
