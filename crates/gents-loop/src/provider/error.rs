use super::http;
use crate::error::{
    classify_loop_failure, ClassifiedFailure, CompletionFailure, LoopFailureCause, LoopStreamError,
    LoopVerdict,
};

/// Why one provider call failed.
#[derive(Debug, thiserror::Error)]
pub enum CompletionError {
    #[error("HttpError: {0}")]
    HttpError(#[from] http::Error),
    #[error("JsonError: {0}")]
    JsonError(#[from] serde_json::Error),
    /// The request could not be built for the provider.
    #[error("RequestError: {0}")]
    RequestError(#[from] Box<dyn std::error::Error + Send + Sync + 'static>),
    /// The provider's response could not be read.
    #[error("ResponseError: {0}")]
    ResponseError(String),
    /// The provider refused or failed the call.
    #[error("ProviderError: {0}")]
    ProviderError(String),
    /// Pre-send rendered-request capture refused the send.
    #[error("{message}")]
    CaptureRefusal {
        kind: crate::rendered_request::scope::CaptureFailureKind,
        message: String,
    },
    /// Persisting steering input, turn finish, or output obligations failed.
    /// Keeps its typed source so callers can classify transient store failures
    /// on the error chain instead of failing the request.
    #[error("ProviderError: {context}: {detail}")]
    PublicationFailed {
        context: &'static str,
        detail: String,
        #[source]
        source: gents_protocol::error_chain::PassedThrough,
    },
}

impl CompletionError {
    pub fn publication_failed<E>(context: &'static str, error: E) -> Self
    where
        E: std::error::Error + Send + Sync + 'static,
    {
        let detail = gents_protocol::error_chain::ErrorChain(&error).to_string();
        Self::PublicationFailed {
            context,
            detail,
            source: gents_protocol::error_chain::PassedThrough::error(error),
        }
    }
}

/// The terminal error of a failed provider call: the refusal keeps its typed
/// capture kind, every other failure keeps the provider error text.
pub fn terminal_completion_error(
    capture: Option<crate::rendered_request::scope::CaptureFailureKind>,
    message: String,
) -> StreamingError {
    StreamingError::Completion(match capture {
        Some(kind) => CompletionError::CaptureRefusal { kind, message },
        None => CompletionError::ProviderError(message),
    })
}

/// Why the loop stopped prompting.
#[derive(Debug, thiserror::Error)]
pub enum PromptError {
    #[error("MaxTurnError: (reached max turn limit: {max_turns})")]
    MaxTurnsError { max_turns: usize },
    #[error("PromptCancelled: {reason}")]
    PromptCancelled { reason: String },
}

/// Why a loop over provider calls failed.
#[derive(Debug, thiserror::Error)]
pub enum StreamingError {
    #[error("CompletionError: {0}")]
    Completion(#[from] CompletionError),
    #[error("PromptError: {0}")]
    Prompt(#[from] Box<PromptError>),
}

pub fn loop_failure_cause(error: &StreamingError) -> LoopFailureCause {
    match error {
        StreamingError::Completion(completion) => LoopFailureCause::Completion {
            failure: match completion {
                CompletionError::HttpError(error) => {
                    if let Some(kind) =
                        crate::rendered_request::transport::TransportError::capture_failure_kind_in(
                            error,
                        )
                    {
                        CompletionFailure::Capture(kind)
                    } else {
                        CompletionFailure::Http {
                            status: error.status().map(|status| status.as_u16()),
                        }
                    }
                }
                CompletionError::ProviderError(message) => {
                    CompletionFailure::Provider(message.clone())
                }
                CompletionError::RequestError(source)
                    if crate::loop_stream::ProviderConfigurationGuardError::in_chain(
                        source.as_ref(),
                    )
                    .is_some() =>
                {
                    CompletionFailure::Loop {
                        verdict: LoopVerdict::ConfigurationUnavailable,
                        message: completion.to_string(),
                    }
                }
                CompletionError::JsonError(_)
                | CompletionError::RequestError(_)
                | CompletionError::PublicationFailed { .. } => CompletionFailure::Request,
                CompletionError::ResponseError(_) => CompletionFailure::Response,
                CompletionError::CaptureRefusal { kind, .. } => CompletionFailure::Capture(*kind),
            },
            reason: completion.to_string(),
        },
        StreamingError::Prompt(prompt) => match **prompt {
            PromptError::MaxTurnsError { .. } => LoopFailureCause::MaxTurns,
            PromptError::PromptCancelled { .. } => LoopFailureCause::Prompt,
        },
    }
}

pub fn loop_stream_error(error: StreamingError) -> LoopStreamError {
    LoopStreamError::new(loop_failure_cause(&error), error)
}

pub fn classify_completion_error(error: &StreamingError) -> ClassifiedFailure {
    classify_loop_failure(&loop_failure_cause(error), &error.to_string())
}

impl From<StreamingError> for LoopStreamError {
    fn from(error: StreamingError) -> Self {
        loop_stream_error(error)
    }
}

/// The owned loop's verdict, rendered as the provider error text it has always
/// carried so its display and diagnostics are unchanged.
pub fn loop_verdict_error(verdict: LoopVerdict, message: String) -> LoopStreamError {
    let completion = CompletionError::ProviderError(message.clone());
    LoopStreamError::new(
        LoopFailureCause::Completion {
            failure: CompletionFailure::Loop { verdict, message },
            reason: completion.to_string(),
        },
        StreamingError::Completion(completion),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn max_turns_classification_uses_typed_variant_only() {
        let max_turns =
            StreamingError::Prompt(Box::new(PromptError::MaxTurnsError { max_turns: 1_000 }));
        assert_eq!(loop_failure_cause(&max_turns), LoopFailureCause::MaxTurns);
        for text in [
            "boom",
            "upstream mentioned MaxTurnError: (reached max turn limit: 1000)",
        ] {
            let error = StreamingError::Completion(CompletionError::ProviderError(text.into()));
            assert_ne!(loop_failure_cause(&error), LoopFailureCause::MaxTurns);
        }
    }

    #[test]
    fn loop_stream_error_keeps_the_provider_rendering_and_chain() {
        let error = || StreamingError::Completion(CompletionError::ProviderError("boom".into()));
        let expected = gents_protocol::error_chain::ErrorChain(&error()).to_string();
        let native = loop_stream_error(error());
        assert_eq!(native.to_string(), "CompletionError: ProviderError: boom");
        assert_eq!(
            gents_protocol::error_chain::ErrorChain(&native).to_string(),
            expected
        );
    }

    #[test]
    fn configuration_guard_unavailable_classifies_as_configuration_unavailable_verdict() {
        let guard_error =
            crate::loop_stream::ProviderConfigurationGuardError::Unavailable(Box::new(
                std::io::Error::other("selected configuration is unavailable"),
            ));
        let native = loop_stream_error(StreamingError::Completion(CompletionError::RequestError(
            Box::new(guard_error),
        )));
        assert!(matches!(
            native.loop_verdict(),
            Some((LoopVerdict::ConfigurationUnavailable, _))
        ));
    }

    #[test]
    fn publication_failed_preserves_typed_source_on_loop_stream_error() {
        #[derive(Debug, thiserror::Error)]
        #[error("embedded transaction commit timed out after 60s")]
        struct FakeTransientStoreError;

        let completion = CompletionError::publication_failed(
            "steering publication failed",
            FakeTransientStoreError,
        );
        let native = loop_stream_error(StreamingError::Completion(completion));
        assert_eq!(
            native.to_string(),
            "CompletionError: ProviderError: steering publication failed: embedded transaction commit timed out after 60s"
        );
        assert!(
            gents_protocol::error_chain::find_source::<FakeTransientStoreError>(&native).is_some(),
            "typed publication source must survive LoopStreamError"
        );
    }
}
