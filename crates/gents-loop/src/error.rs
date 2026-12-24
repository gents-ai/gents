use thiserror::Error;

use crate::provider_limit::{
    classify_attempt_provider_limit, strip_provider_limit_marker, ProviderLimit,
    ProviderLimitHeaders,
};

#[derive(Debug, Error)]
pub enum DaemonError {
    #[error(transparent)]
    Config(#[from] ConfigError),

    #[error(transparent)]
    Watcher(#[from] WatcherError),

    #[error(transparent)]
    Inference(#[from] InferenceError),

    #[error(transparent)]
    Stream(#[from] StreamError),

    #[error(transparent)]
    Hook(#[from] HookError),

    #[error("compaction failed for session {session_id}: {reason}")]
    Compaction { session_id: String, reason: String },

    #[error("session error: {0}")]
    Session(String),

    #[error("shutdown requested")]
    Shutdown,
}

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("missing required configuration: {key}")]
    Missing { key: String },

    #[error("invalid value for {key}: {reason}")]
    Invalid { key: String, reason: String },

    #[error("config file I/O: {0}")]
    Io(#[from] std::io::Error),

    #[error("config parse: {0}")]
    Parse(#[from] toml::de::Error),
}

#[derive(Debug, Error)]
pub enum WatcherError {
    #[error("event bus closed")]
    EventBusClosed,

    #[error("query failed: {reason}")]
    QueryFailed { reason: String },

    #[error("claim failed for {doc_id}: {reason}")]
    ClaimFailed { doc_id: String, reason: String },
}

#[derive(Clone, Debug, Error)]
pub enum InferenceError {
    #[error("model unreachable at {endpoint}")]
    ModelUnreachable { endpoint: String },

    #[error("transient inference failure: {reason}")]
    TransientFailure { reason: String },

    #[error("permanent inference failure: {reason}")]
    PermanentFailure { reason: String },

    #[error("inference timed out after {timeout:?}")]
    Timeout { timeout: std::time::Duration },

    #[error(
        "rate limited{}",
        retry_after.map(|wait| format!(", retry after {wait:?}")).unwrap_or_default()
    )]
    RateLimited {
        retry_after: Option<std::time::Duration>,
    },

    #[error("{0}")]
    UsageLimited(crate::provider_limit::UsageLimit),

    /// The provider rejected the request because its input exceeds the
    /// model's context window. `input_tokens` and `limit` are the provider's
    /// own counts when its message states them.
    #[error("context length exceeded: {reason}")]
    ContextLengthExceeded {
        reason: String,
        input_tokens: Option<u32>,
        limit: Option<u32>,
    },

    #[error("retries exhausted ({max_retries} attempts): {last_error}")]
    RetriesExhausted {
        max_retries: u32,
        last_error: String,
    },
}

impl InferenceError {
    pub fn is_retryable(&self) -> bool {
        matches!(
            self,
            InferenceError::ModelUnreachable { .. }
                | InferenceError::TransientFailure { .. }
                | InferenceError::Timeout { .. }
                | InferenceError::RateLimited { .. }
        )
    }
}

#[derive(Debug, Error)]
pub enum StreamError {
    #[error("stream write failed for doc {doc_id}: {reason}")]
    WriteFailed { doc_id: String, reason: String },

    #[error("no active buffer for doc {doc_id}")]
    NoBuffer { doc_id: String },

    #[error("stream finalize failed: {reason}")]
    FinalizeFailed { reason: String },
}

#[derive(Debug, Error)]
pub enum HookError {
    #[error("persistence failed: {reason}")]
    PersistenceFailed { reason: String },

    #[error("session not initialized")]
    SessionNotInitialized,
}

const PERMANENT_HTTP_STATUSES: &[u16] = &[400, 401, 403, 404, 422, 426];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoopFailureCause {
    Completion {
        failure: CompletionFailure,
        reason: String,
    },
    MaxTurns,
    Prompt,
    Tool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CompletionFailure {
    /// A transport failure; `status` is the HTTP status when the transport's
    /// `provider::http::Error` carries one.
    Http {
        status: Option<u16>,
    },
    /// Pre-send rendered-request capture refused the send before any network
    /// request left the transport (Lean `CompletionRetry.captureFailureOrigin`).
    Capture(crate::rendered_request::scope::CaptureFailureKind),
    Provider(String),
    Request,
    Response,
    /// The owned loop ended the completion itself; `message` is the provider
    /// error text the loop renders for it.
    Loop {
        verdict: LoopVerdict,
        message: String,
    },
}

/// Why the owned loop ended a completion on its own authority.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoopVerdict {
    /// Retryable provider availability failed after the local retry budget.
    BackendUnavailable,
    /// Selected provider configuration is genuinely unavailable; the request
    /// pauses in a resumable state rather than failing as if work went wrong.
    ConfigurationUnavailable,
    /// Retries ran out on turns that produced no text and no tool call.
    NoVisibleOutput,
    /// Retries ran out on turns whose output broke the structured contract.
    StructuredOutputInvalid,
    /// The request-wide aggregate token budget is spent.
    AggregateTokenBudgetExhausted,
    /// Consecutive provider turns made no progress (`Runtime.TurnProgress`).
    NoProgress,
    /// Too many tool calls without a write (`Runtime.TurnProgress.Streak.outOfReads`).
    NoWrite,
}

#[derive(Debug)]
pub struct LoopStreamError {
    cause: LoopFailureCause,
    error: Box<dyn std::error::Error + Send + Sync>,
}

impl LoopStreamError {
    pub fn new(
        cause: LoopFailureCause,
        error: impl std::error::Error + Send + Sync + 'static,
    ) -> Self {
        Self {
            cause,
            error: Box::new(error),
        }
    }

    pub fn cause(&self) -> &LoopFailureCause {
        &self.cause
    }

    pub fn provider_message(&self) -> Option<&str> {
        match &self.cause {
            LoopFailureCause::Completion {
                failure: CompletionFailure::Provider(message),
                ..
            } => Some(message),
            _ => None,
        }
    }

    /// The owned loop's own verdict and the message it rendered, when the loop
    /// rather than the provider ended the completion.
    pub fn loop_verdict(&self) -> Option<(LoopVerdict, &str)> {
        match &self.cause {
            LoopFailureCause::Completion {
                failure: CompletionFailure::Loop { verdict, message },
                ..
            } => Some((*verdict, message)),
            _ => None,
        }
    }

    pub fn classify(&self) -> InferenceError {
        classify_loop_failure(&self.cause, &self.error.to_string()).error
    }

    /// The rendered-request capture refusal that ended the run, when the
    /// provider call was never issued.
    pub fn capture_refusal(&self) -> Option<crate::rendered_request::scope::CaptureFailureKind> {
        match &self.cause {
            LoopFailureCause::Completion {
                failure: CompletionFailure::Capture(kind),
                ..
            } => Some(*kind),
            _ => None,
        }
    }
}

impl std::fmt::Display for LoopStreamError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.error.fmt(formatter)
    }
}

impl std::error::Error for LoopStreamError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.error.source()
    }
}

/// A loop failure classified for the retry policy: the inference error it
/// maps to, what the provider's text reported, and that text.
#[derive(Debug)]
pub struct ClassifiedFailure {
    pub error: InferenceError,
    pub report: ProviderReport,
    pub text: String,
    /// The rendered-request capture refusal that ended the attempt, when the
    /// provider call was never issued (`CompletionRetry.exhaustedVerdict`'s
    /// `isCapture`).
    pub capture: Option<crate::rendered_request::scope::CaptureFailureKind>,
}

pub fn classify_loop_failure(cause: &LoopFailureCause, message: &str) -> ClassifiedFailure {
    classify_loop_failure_at(cause, message, chrono::Utc::now())
}

fn classify_loop_failure_at(
    cause: &LoopFailureCause,
    message: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> ClassifiedFailure {
    let text = strip_provider_limit_marker(message).to_string();
    let report = match cause {
        LoopFailureCause::Completion {
            failure: CompletionFailure::Loop { .. } | CompletionFailure::Capture(_),
            ..
        } => ProviderReport::default(),
        _ => ProviderReport {
            account_limited: ProviderLimitHeaders::from_text(message).account_rotated,
            ..ProviderReport::classify_failure_text(&text)
        },
    };
    let error = if let Some(overflow) = report.context_overflow {
        InferenceError::ContextLengthExceeded {
            reason: text.clone(),
            input_tokens: overflow.input_tokens,
            limit: overflow.limit,
        }
    } else {
        classify_cause(cause, &report, &text, now)
    };
    let capture = match cause {
        LoopFailureCause::Completion {
            failure: CompletionFailure::Capture(kind),
            ..
        } => Some(*kind),
        _ => None,
    };
    ClassifiedFailure {
        error,
        report,
        text,
        capture,
    }
}

/// A provider call's failure as the owned loop classifies it, from the text
/// the call's error rendered: the admission permit sees only that text.
pub fn classify_provider_failure(
    text: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> ClassifiedFailure {
    classify_loop_failure_at(
        &LoopFailureCause::Completion {
            failure: CompletionFailure::Provider(text.to_owned()),
            reason: text.to_owned(),
        },
        text,
        now,
    )
}

fn classify_cause(
    cause: &LoopFailureCause,
    report: &ProviderReport,
    text: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> InferenceError {
    let LoopFailureCause::Completion { failure, reason } = cause else {
        return InferenceError::PermanentFailure {
            reason: text.to_string(),
        };
    };
    if matches!(
        failure,
        CompletionFailure::Http { .. } | CompletionFailure::Provider(_)
    ) {
        match classify_attempt_provider_limit(reason, now) {
            Some(ProviderLimit::UsageExhausted(limit)) => {
                return InferenceError::UsageLimited(limit);
            }
            Some(ProviderLimit::Throttled { retry_after }) => {
                return InferenceError::RateLimited { retry_after };
            }
            None => {}
        }
    }
    let reason = strip_provider_limit_marker(reason).to_string();
    let permanent = match failure {
        CompletionFailure::Http { status } => {
            !report.malformed_tool_call
                && status.map_or(report.permanent_status, |status| {
                    PERMANENT_HTTP_STATUSES.contains(&status)
                })
        }
        CompletionFailure::Capture(kind) => {
            crate::completion_retry::capture_failure_origin(*kind)
                != crate::completion_retry::FailureOrigin::CaptureStoreTransient
        }
        CompletionFailure::Provider(_) => {
            !report.malformed_tool_call
                && (report.permanent_status
                    || report.rejected_credentials_or_request
                    || report.refusal)
        }
        CompletionFailure::Request => true,
        CompletionFailure::Response | CompletionFailure::Loop { .. } => false,
    };
    if permanent {
        InferenceError::PermanentFailure { reason }
    } else {
        InferenceError::TransientFailure { reason }
    }
}

/// What a provider failure's rendered text reports.
///
/// External premise: a provider's failure is its own wording. A `Model`
/// carries it as `CompletionError::ProviderError(String)` and a transport
/// failure as `provider::http::Error`, so a provider's verdict reaches the
/// loop only as text. The transports render these facts into that text: HTTP
/// statuses in the `InvalidStatusCode*` display or a proxy body, vLLM/LiteLLM tool-call JSON
/// parse 400s as `BadRequestError` with a `line/column/(char` position, the
/// Claude Messages parser's `MessagesParseError` fail-closed `tool_use` causes
/// and `ProviderRefusal` (`stop_reason: refusal`), and the Anthropic/OpenAI
/// rejections of replayed thinking or encrypted reasoning, and the context
/// overflow rejections: Anthropic's 400 `prompt is too long: N tokens > M
/// maximum`, OpenAI's `context_length_exceeded` / `maximum context length is
/// M tokens ... resulted in N tokens`, xAI's `maximum prompt length is M ...
/// contains N tokens`, and the generic `input is too long` / `exceeds the
/// context window`. A 413 is a body-size limit, not a token overflow, so the
/// status alone never reports one. Anthropic refuses a model the account must
/// buy usage credits for with a 429 `rate_limit_error` whose
/// `error.details.error_code` is `credits_required`, within the body prefix
/// the Claude Messages transport keeps. OpenAI-compatible and Anthropic
/// endpoints refuse an unsupported `reasoning_effort` or thinking-effort
/// setting with HTTP 400 `invalid_request_error` whose body names
/// `reasoning_effort`/`reasoning.effort`/`output_config.effort` or a
/// thinking-support refusal with accepted effort levels (such as
/// `Model does not support disabling thinking. Please use low, high, or max.`).
/// This is the one reader of that text; the loop decides on the report.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProviderReport {
    pub context_overflow: Option<ContextOverflow>,
    /// A 400 for a tool call whose JSON the provider could not parse.
    pub malformed_tool_call: bool,
    /// The Claude Messages parser refused an unsafe `tool_use` stream.
    pub fail_closed_tool_use: bool,
    /// The model declined; resending the identical body earns the identical
    /// refusal, so it is permanent and never resampled.
    pub refusal: bool,
    pub reasoning_rejected: bool,
    /// A 400 refusal of the request's `reasoning_effort` / thinking effort,
    /// carrying any accepted effort values the provider named.
    pub reasoning_effort_rejected: Option<RejectedReasoningEffort>,
    pub permanent_status: bool,
    pub rejected_credentials_or_request: bool,
    /// The provider serves this model only once the account buys usage
    /// credits. Its status is a throttle's, so the retry policy is unchanged;
    /// the report names why the retries cannot succeed on their own.
    pub credits_required: bool,
    /// The failure text carries the `account-rotated` provider-limit marker:
    /// another account of the pool can serve the request now. Read from the
    /// marker, which `classify_failure_text` never sees.
    pub account_limited: bool,
}

impl ProviderReport {
    /// External premise: a provider failure reaches the loop as text through
    /// `CompletionError::ProviderError(String)`; its status and kind exist only
    /// in the provider's wording, including HTTP 400 refusals of
    /// `reasoning_effort` or thinking levels.
    pub fn classify_failure_text(text: &str) -> Self {
        let lower = text.to_ascii_lowercase();
        let has_status = |status: u16| {
            [
                format!("InvalidStatusCodeWithMessage({status}"),
                format!("Invalid status code {status}"),
                format!("Invalid status code: {status}"),
                format!("status code {status}"),
                format!("HTTP status {status}"),
            ]
            .iter()
            .any(|pattern| text.contains(pattern.as_str()))
        };
        let reasoning_rejected = lower.contains("expected `thinking`")
            || lower.contains("must start with a thinking block")
            || (lower.contains("signature")
                && (lower.contains("thinking") || lower.contains("thought"))
                && lower.contains("invalid"))
            || lower.contains("thought_signature")
            || lower.contains("thought signature")
            || (lower.contains("redacted_thinking") && lower.contains("invalid"))
            || lower.contains("invalid_encrypted_content")
            || (lower.contains("encrypted")
                && (lower.contains("could not be decrypted")
                    || lower.contains("could not be verified")));
        let has_bad_request = has_status(400)
            || lower.contains("400 ")
            || lower.contains("invalid_request")
            || lower.contains("invalid request")
            || lower.contains("badrequesterror")
            || lower.contains("bad request");
        Self {
            context_overflow: CONTEXT_OVERFLOW_MARKERS
                .iter()
                .any(|marker| lower.contains(marker))
                .then(|| ContextOverflow::from_lowercase_text(&lower)),
            malformed_tool_call: text.contains("BadRequestError")
                && text.contains(" line ")
                && text.contains(" column ")
                && text.contains("(char "),
            fail_closed_tool_use: text.contains("fail-closed: ") && text.contains("tool_use"),
            refusal: text.contains("stop_reason: refusal"),
            reasoning_rejected,
            reasoning_effort_rejected: (!reasoning_rejected && has_bad_request)
                .then(|| RejectedReasoningEffort::from_lowercase_text(&lower))
                .flatten(),
            permanent_status: PERMANENT_HTTP_STATUSES
                .iter()
                .any(|status| has_status(*status)),
            rejected_credentials_or_request: [
                "invalid_api_key",
                "invalid api key",
                "authentication",
                "unauthorized",
                "invalid_request",
                "invalid request",
            ]
            .iter()
            .any(|marker| lower.contains(marker)),
            credits_required: lower.contains("credits_required"),
            account_limited: false,
        }
    }
}

const EFFORT_TOKENS: [&str; 8] = [
    "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra",
];

/// A provider 400 refusal of the request's `reasoning_effort` value and the
/// accepted effort levels the provider named, if any.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RejectedReasoningEffort {
    accepted_mask: u8,
}

impl RejectedReasoningEffort {
    pub fn accepted(&self) -> Vec<&'static str> {
        EFFORT_TOKENS
            .iter()
            .enumerate()
            .filter_map(|(index, token)| {
                ((self.accepted_mask & (1u8 << index)) != 0).then_some(*token)
            })
            .collect()
    }

    fn from_lowercase_text(lower: &str) -> Option<Self> {
        let accepted_mask = accepted_efforts_mask(lower);
        let names_effort_field = [
            "reasoning_effort",
            "reasoning.effort",
            "output_config.effort",
        ]
        .iter()
        .any(|marker| lower.contains(marker));
        let names_effort_refusal = [
            "does not support",
            "doesn't support",
            "not support",
            "unsupported",
            "invalid",
            "must be",
            "please use",
            "allowed",
            "accepted",
            "valid values",
            "expected one of",
            "not allowed",
            "unknown",
        ]
        .iter()
        .any(|marker| lower.contains(marker));
        let names_thinking_effort_refusal = lower.contains("thinking")
            && [
                "does not support",
                "doesn't support",
                "not support",
                "cannot disable",
                "can't disable",
                "unsupported",
                "disabling thinking",
            ]
            .iter()
            .any(|marker| lower.contains(marker))
            && (accepted_mask != 0 || lower.contains("effort"));
        if (names_effort_field && names_effort_refusal) || names_thinking_effort_refusal {
            Some(Self { accepted_mask })
        } else {
            None
        }
    }
}

fn accepted_efforts_mask(lower: &str) -> u8 {
    let clause_markers = [
        "please use",
        "supported values are",
        "supported values:",
        "supported values",
        "valid values are",
        "valid values:",
        "valid values",
        "allowed values are",
        "allowed values:",
        "allowed values",
        "must be one of",
        "expected one of",
        "use one of",
        "accepts",
    ];
    let mut mask = 0u8;
    for marker in clause_markers {
        if let Some((_, rest)) = lower.split_once(marker) {
            let clause = rest
                .split(['.', ';', '\n', '}', ')'])
                .next()
                .unwrap_or(rest);
            for raw in clause.split(|c: char| !c.is_ascii_alphanumeric()) {
                if let Some(index) = EFFORT_TOKENS.iter().position(|token| *token == raw) {
                    mask |= 1u8 << index;
                }
            }
            if mask != 0 {
                return mask;
            }
        }
    }
    mask
}

const CONTEXT_OVERFLOW_MARKERS: &[&str] = &[
    "prompt is too long",
    "input is too long",
    "context_length_exceeded",
    "maximum context length",
    "maximum prompt length",
    "exceeds the context window",
    "exceed context limit",
];

/// The token counts a provider's context overflow rejection states, when it
/// states them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ContextOverflow {
    /// The provider's count of the rejected request's input.
    pub input_tokens: Option<u32>,
    /// The provider's maximum input for the model.
    pub limit: Option<u32>,
}

impl ContextOverflow {
    fn from_lowercase_text(lower: &str) -> Self {
        let first = |markers: &[&str]| {
            markers
                .iter()
                .find_map(|marker| leading_count_after(lower, marker))
        };
        // Claude reports `input + max_tokens > limit` when the input fits but
        // the requested output does not.
        let summed_limit = lower
            .split_once("exceed context limit:")
            .and_then(|(_, rest)| leading_count_after(rest, ">"));
        Self {
            input_tokens: requested_message_tokens(lower).or_else(|| {
                first(&[
                    "prompt is too long:",
                    "exceed context limit:",
                    "resulted in",
                    "request contains",
                    "you requested",
                ])
            }),
            limit: summed_limit.or_else(|| {
                first(&[
                    "tokens >",
                    "maximum context length is",
                    "maximum prompt length is",
                ])
            }),
        }
    }
}

/// OpenAI's `you requested N tokens (X in the messages, Y in the completion)`
/// counts the requested completion too; the input is the messages share.
fn requested_message_tokens(lower: &str) -> Option<u32> {
    let (_, rest) = lower.split_once("you requested")?;
    let (_, breakdown) = rest.split_once("tokens (")?;
    let messages = leading_count_after(breakdown, "")?;
    let (counted, _) = breakdown.split_once(',')?;
    counted
        .trim_end()
        .ends_with("in the messages")
        .then_some(messages)
}

fn leading_count_after(text: &str, marker: &str) -> Option<u32> {
    let (_, rest) = text.split_once(marker)?;
    let rest = rest.trim_start();
    let digits = rest
        .char_indices()
        .take_while(|(_, character)| character.is_ascii_digit() || *character == ',')
        .map(|(index, character)| index + character.len_utf8())
        .last()?;
    rest[..digits].replace(',', "").parse().ok()
}

#[cfg(test)]
#[path = "error_tests.rs"]
pub(crate) mod tests;
