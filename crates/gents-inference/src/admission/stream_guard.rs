use futures::future::BoxFuture;
use gents_loop::provider::completion::CachedInputTokensObservation;
use tracing::Instrument;

use super::{AdmissionError, ProviderCallUsage};

pub(crate) trait StreamGuardLifecycle {
    /// The guarded stream delivered a response item.
    fn observe_progress(&self) {}

    /// The provider ended at its output limit.
    fn stream_output_limit(&self) -> bool {
        false
    }

    fn mark_stream_success(
        &mut self,
        _usage: Option<ProviderCallUsage>,
        _cached_input_tokens: CachedInputTokensObservation,
    ) {
    }

    fn mark_stream_error(&mut self, _error: &str) {}

    fn mark_stream_error_with_usage(
        &mut self,
        error: &str,
        _usage: Option<ProviderCallUsage>,
        _cached_input_tokens: CachedInputTokensObservation,
    ) {
        self.mark_stream_error(error);
    }

    fn mark_first_token(&mut self) {}

    fn finish_stream(self) -> BoxFuture<'static, Result<(), AdmissionError>>
    where
        Self: Sized + Send + 'static,
    {
        Box::pin(async { Ok(()) })
    }
}

/// The stream consumer may stop polling `next()` while finalization owns the
/// same write gate, so the owner runs independently; dropping the stream still
/// aborts it and lets the guard's Drop path perform terminal repair.
pub(crate) async fn finish_guard<G>(guard: G) -> Result<(), AdmissionError>
where
    G: StreamGuardLifecycle + Send + 'static,
{
    nuclei::spawn(guard.finish_stream().instrument(tracing::Span::current()))
        .join()
        .await
        .map_err(|error| {
            AdmissionError(format!(
                "inference-call finalization worker failed: {error}"
            ))
        })?
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod conformance;
