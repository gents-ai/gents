use std::time::Duration;

use chrono::{DateTime, Utc};
use rand::RngExt;

use crate::error::{ClassifiedFailure, ContextOverflow, InferenceError};
use crate::provider_limit::{ProviderLimit, UsageLimit, LONG_RATE_LIMIT_WAIT};

pub const EMPTY_OUTPUT_LIMIT_REASON: &str =
    "completion reached its output limit before producing visible output";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CompletionRetryProfileFields {
    pub retry_max_transport: Option<i64>,
    pub retry_backoff_ms: Option<Vec<i64>>,
    pub retry_max_resample: Option<i64>,
    pub retry_allow_repair: Option<bool>,
    pub retry_interactive_max: Option<i64>,
    pub retry_max_rate_limit_wait_ms: Option<i64>,
}

impl CompletionRetryProfileFields {
    /// The agent's rate-limit wait cap, whatever the execution origin
    /// (Lean: `Runtime.CompletionConfig.maxWaitMs`). The owned loop holds a
    /// provider throttle up to it, and every admitted model built for the
    /// agent carries it to the call's permit.
    pub fn max_rate_limit_wait(&self) -> Duration {
        self.retry_max_rate_limit_wait_ms
            .and_then(|value| u64::try_from(value).ok())
            .filter(|value| *value > 0)
            .map(Duration::from_millis)
            .unwrap_or(LONG_RATE_LIMIT_WAIT)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureClass {
    Transport,
    EmptySample,
    EmptyWithoutFinish,
    /// The provider ended at its output limit before producing visible output.
    OutputLimit,
    ParseBadRequest,
    ReasoningRejected,
    ContextOverflow,
    /// The provider refused this account's quota while another account of the
    /// pool can serve the request (Lean: `FailureClass.accountLimited`).
    AccountLimited,
    /// Pre-send rendered-request capture failed on a transient store error
    /// (Lean: `FailureClass.captureStoreTransient`).
    CaptureStoreTransient,
    Permanent,
}

/// Lean `CompletionRetry.FailureOrigin`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureOrigin {
    LocalRequestBuild,
    RetryableTransport,
    CaptureStoreTransient,
    ProviderStreamMalformed,
    ProviderReasoningRejected,
    ProviderAccountLimited,
}

/// Lean `CompletionRetry.captureFailureOrigin`.
pub fn capture_failure_origin(
    kind: crate::rendered_request::scope::CaptureFailureKind,
) -> FailureOrigin {
    use crate::rendered_request::scope::CaptureFailureKind;
    match kind {
        CaptureFailureKind::DecodeBody
        | CaptureFailureKind::BuildFact
        | CaptureFailureKind::PersistIntegrity => FailureOrigin::LocalRequestBuild,
        CaptureFailureKind::PersistTransientStore => FailureOrigin::CaptureStoreTransient,
    }
}

/// Lean `CompletionRetry.ExhaustedVerdict`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExhaustedVerdict {
    BackendUnavailable,
    TerminalFailure,
}

/// Lean `CompletionRetry.exhaustedVerdict`: how a run that spent its retry
/// budget on a failure of this class ends. Only an unanswered provider parks
/// the request as backend unavailability; a capture refusal never issued the
/// provider call, so the request fails on the capture's own account.
pub fn exhausted_verdict(class: FailureClass, is_capture: bool) -> ExhaustedVerdict {
    if is_capture {
        ExhaustedVerdict::TerminalFailure
    } else {
        match class {
            FailureClass::Transport => ExhaustedVerdict::BackendUnavailable,
            _ => ExhaustedVerdict::TerminalFailure,
        }
    }
}

/// Lean `CompletionRetry.captureRefusalParks`: a capture refusal that failed on
/// the store parks the request on the store instead of failing the turn.
pub fn capture_refusal_parks(kind: crate::rendered_request::scope::CaptureFailureKind) -> bool {
    matches!(
        kind,
        crate::rendered_request::scope::CaptureFailureKind::PersistTransientStore
    )
}

/// Lean `CompletionRetry.EmptyCompletionKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmptyCompletionKind {
    WithoutFinishMetadata,
    WithStopFinish,
    AtOutputLimit,
}

/// Lean `CompletionRetry.EmptyTerminalDisposition`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmptyTerminalDisposition {
    BackendUnavailable,
    NoVisibleOutput,
    OutputLimit,
}

impl EmptyCompletionKind {
    /// Lean `CompletionRetry.EmptyCompletionKind.failureClass`.
    pub fn failure_class(self) -> FailureClass {
        match self {
            Self::WithoutFinishMetadata => FailureClass::EmptyWithoutFinish,
            Self::WithStopFinish => FailureClass::EmptySample,
            Self::AtOutputLimit => FailureClass::OutputLimit,
        }
    }

    /// Lean `CompletionRetry.EmptyCompletionKind.terminalDisposition`.
    pub fn terminal_disposition(self) -> EmptyTerminalDisposition {
        match self {
            Self::WithoutFinishMetadata => EmptyTerminalDisposition::BackendUnavailable,
            Self::WithStopFinish => EmptyTerminalDisposition::NoVisibleOutput,
            Self::AtOutputLimit => EmptyTerminalDisposition::OutputLimit,
        }
    }
}

pub fn failure_class(failure: &ClassifiedFailure) -> FailureClass {
    let ClassifiedFailure {
        error,
        report,
        capture,
        ..
    } = failure;
    if capture
        .is_some_and(|kind| capture_failure_origin(kind) == FailureOrigin::CaptureStoreTransient)
    {
        return FailureClass::CaptureStoreTransient;
    }
    if report.malformed_tool_call || report.fail_closed_tool_use {
        return FailureClass::ParseBadRequest;
    }
    if report.reasoning_rejected && !matches!(error, InferenceError::UsageLimited(_)) {
        return FailureClass::ReasoningRejected;
    }

    if report.account_limited {
        return FailureClass::AccountLimited;
    }

    match error {
        InferenceError::ModelUnreachable { .. }
        | InferenceError::TransientFailure { .. }
        | InferenceError::Timeout { .. }
        | InferenceError::RateLimited { .. } => FailureClass::Transport,
        InferenceError::ContextLengthExceeded { .. } => FailureClass::ContextOverflow,
        InferenceError::PermanentFailure { .. }
        | InferenceError::UsageLimited(_)
        | InferenceError::RetriesExhausted { .. } => FailureClass::Permanent,
    }
}

/// Lean `CompletionRetry.defaultStoreTransientBackoff`.
pub const DEFAULT_STORE_TRANSIENT_BACKOFF: &[Duration] = &[
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(10),
    Duration::from_secs(20),
    Duration::from_secs(30),
    Duration::from_secs(30),
    Duration::from_secs(30),
    Duration::from_secs(30),
];

/// Lean `CompletionRetry.defaultStoreTransientBackoffCeilingSecs`.
pub const DEFAULT_STORE_TRANSIENT_BACKOFF_CEILING: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionRetryPolicy {
    pub transport_backoff: Vec<Duration>,
    pub store_transient_backoff: Vec<Duration>,
    pub max_resample: u32,
    pub max_empty_resample: u32,
    pub allow_repair: bool,
    /// Other eligible accounts of the pool: one immediate reissue each.
    pub account_hops: u32,
    /// Longest transport wait held before a retry
    /// (Lean: `CompletionRetry.Budget.maxWait`); a provider rate-limit wait
    /// beyond it fails the completion as the provider's usage limit, and the
    /// policy's own backoff steps are clamped to it.
    pub max_rate_limit_wait: Duration,
}

impl CompletionRetryPolicy {
    pub fn resolve(
        fields: &CompletionRetryProfileFields,
        origin: crate::execution_origin::ExecutionOrigin,
    ) -> Self {
        let default = Self::default_for_origin(origin);
        let mut transport_backoff = fields
            .retry_backoff_ms
            .as_deref()
            .and_then(backoff_from_profile)
            .unwrap_or(default.transport_backoff);

        let max_transport = match origin {
            crate::execution_origin::ExecutionOrigin::Interactive => fields
                .retry_interactive_max
                .or(fields.retry_max_transport)
                .and_then(nonnegative_usize),
            crate::execution_origin::ExecutionOrigin::Scheduled => {
                fields.retry_max_transport.and_then(nonnegative_usize)
            }
        };
        if let Some(max_transport) = max_transport {
            transport_backoff = resize_backoff(transport_backoff, max_transport);
        }

        Self {
            transport_backoff,
            store_transient_backoff: default.store_transient_backoff,
            max_resample: fields
                .retry_max_resample
                .and_then(nonnegative_u32)
                .unwrap_or(default.max_resample),
            max_empty_resample: fields
                .retry_max_resample
                .and_then(nonnegative_u32)
                .unwrap_or(default.max_empty_resample),
            allow_repair: fields.retry_allow_repair.unwrap_or(default.allow_repair),
            account_hops: 0,
            max_rate_limit_wait: fields.max_rate_limit_wait(),
        }
    }

    pub fn default_for_origin(origin: crate::execution_origin::ExecutionOrigin) -> Self {
        match origin {
            crate::execution_origin::ExecutionOrigin::Interactive => Self::interactive_default(),
            crate::execution_origin::ExecutionOrigin::Scheduled => Self::scheduled_default(),
        }
    }

    pub fn scheduled_default() -> Self {
        Self {
            transport_backoff: vec![
                Duration::from_secs(5),
                Duration::from_secs(30),
                Duration::from_secs(120),
            ],
            store_transient_backoff: DEFAULT_STORE_TRANSIENT_BACKOFF.to_vec(),
            max_resample: 1,
            max_empty_resample: 1,
            allow_repair: true,
            account_hops: 0,
            max_rate_limit_wait: LONG_RATE_LIMIT_WAIT,
        }
    }

    pub fn interactive_default() -> Self {
        Self {
            transport_backoff: vec![Duration::from_secs(2), Duration::from_secs(5)],
            store_transient_backoff: DEFAULT_STORE_TRANSIENT_BACKOFF.to_vec(),
            max_resample: 0,
            max_empty_resample: 1,
            allow_repair: true,
            account_hops: 0,
            max_rate_limit_wait: LONG_RATE_LIMIT_WAIT,
        }
    }

    pub fn no_retry() -> Self {
        Self {
            transport_backoff: Vec::new(),
            store_transient_backoff: Vec::new(),
            max_resample: 0,
            max_empty_resample: 0,
            allow_repair: false,
            account_hops: 0,
            max_rate_limit_wait: LONG_RATE_LIMIT_WAIT,
        }
    }

    pub fn internal_immediate() -> Self {
        Self {
            transport_backoff: vec![
                Duration::ZERO,
                Duration::from_secs(1),
                Duration::from_secs(2),
            ],
            store_transient_backoff: DEFAULT_STORE_TRANSIENT_BACKOFF.to_vec(),
            max_resample: 0,
            max_empty_resample: 3,
            allow_repair: false,
            account_hops: 0,
            max_rate_limit_wait: LONG_RATE_LIMIT_WAIT,
        }
    }
}

fn backoff_from_profile(values: &[i64]) -> Option<Vec<Duration>> {
    if values.is_empty() {
        return None;
    }
    let backoff = values
        .iter()
        .filter_map(|value| u64::try_from(*value).ok())
        .filter(|value| *value > 0)
        .map(Duration::from_millis)
        .collect::<Vec<_>>();
    (!backoff.is_empty()).then_some(backoff)
}

fn resize_backoff(mut backoff: Vec<Duration>, target_len: usize) -> Vec<Duration> {
    if target_len == 0 {
        return Vec::new();
    }
    if backoff.is_empty() {
        backoff.push(Duration::from_secs(1));
    }
    if backoff.len() > target_len {
        backoff.truncate(target_len);
    } else {
        let last = *backoff.last().expect("backoff is non-empty");
        backoff.resize(target_len, last);
    }
    backoff
}

fn nonnegative_usize(value: i64) -> Option<usize> {
    (value >= 0).then(|| usize::try_from(value).ok()).flatten()
}

fn nonnegative_u32(value: i64) -> Option<u32> {
    (value >= 0).then(|| u32::try_from(value).ok()).flatten()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryKind {
    Transport,
    Resample,
    /// An immediate reissue on the pool's next account.
    Account,
    /// Pre-send capture hit a transient store timeout or contention error.
    StoreTransient,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreStreamDirective {
    RetryAfter {
        delay: Duration,
        kind: RetryKind,
    },
    Repair,
    /// Reduce the provider input under the provider's stated limit and issue
    /// the completion once more.
    CompactAndRetry {
        overflow: ContextOverflow,
    },
    Fail {
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MidStreamDirective {
    RetractAndResample { delay: Duration },
    CloseAndContinue { delay: Duration },
    GuideAndContinue { reason: String },
    Fail { reason: String },
}

#[derive(Debug, Clone)]
pub struct CompletionRetryState {
    policy: CompletionRetryPolicy,
    transport_used: u32,
    store_transient_used: u32,
    store_transient_total: u32,
    resample_used: u32,
    empty_used: u32,
    empty_total: u32,
    empty_without_finish_used: u32,
    empty_without_finish_total: u32,
    repair_used: bool,
    compaction_used: bool,
    account_used: u32,
    last_parse_error: Option<String>,
}

impl CompletionRetryState {
    pub fn new(policy: CompletionRetryPolicy) -> Self {
        Self {
            policy,
            transport_used: 0,
            store_transient_used: 0,
            store_transient_total: 0,
            resample_used: 0,
            empty_used: 0,
            empty_total: 0,
            empty_without_finish_used: 0,
            empty_without_finish_total: 0,
            repair_used: false,
            compaction_used: false,
            account_used: 0,
            last_parse_error: None,
        }
    }

    pub fn retry_count(&self) -> u32 {
        self.transport_used
            + self.store_transient_total
            + self.resample_used
            + self.empty_total
            + self.empty_without_finish_total
    }

    pub fn mark_repair_used(&mut self) {
        self.repair_used = true;
    }

    pub fn mark_compaction_used(&mut self) {
        self.compaction_used = true;
    }

    /// The forced overflow reduction is one-shot per completion
    /// (`CompletionRetry.State.compactUsed`): an accepted turn ends that
    /// completion, so the next turn of the same request may compact again.
    pub fn on_turn_accepted(&mut self) {
        self.compaction_used = false;
        self.empty_used = 0;
        self.empty_without_finish_used = 0;
        self.store_transient_used = 0;
    }

    /// The failure as this policy reads it: a provider rate-limit wait beyond
    /// `max_rate_limit_wait` is the provider's usage limit, resetting when
    /// that wait ends (Lean: `CompletionRetry.step?` fails a transport wake
    /// beyond `Budget.maxWait` permanently). The loop reads every attempt
    /// failure through it before choosing a lane.
    pub fn read_failure(
        &self,
        failure: ClassifiedFailure,
        now: DateTime<Utc>,
    ) -> ClassifiedFailure {
        match provider_limit_verdict(&failure, now, self.policy.max_rate_limit_wait) {
            Some(ProviderLimit::UsageExhausted(limit)) => ClassifiedFailure {
                error: InferenceError::UsageLimited(limit),
                ..failure
            },
            _ => failure,
        }
    }

    pub fn on_pre_stream_failure(
        &mut self,
        failure: &ClassifiedFailure,
        now: DateTime<Utc>,
        deadline: Option<DateTime<Utc>>,
    ) -> PreStreamDirective {
        let (error, error_text) = (&failure.error, failure.text.as_str());
        match failure_class(failure) {
            FailureClass::Permanent => PreStreamDirective::Fail {
                reason: match error {
                    InferenceError::UsageLimited(limit) => limit.to_string(),
                    InferenceError::PermanentFailure { .. } => error.to_string(),
                    _ => format!("permanent inference failure: {error}"),
                },
            },
            FailureClass::Transport => {
                if let Some(ProviderLimit::UsageExhausted(limit)) =
                    provider_limit_verdict(failure, now, self.policy.max_rate_limit_wait)
                {
                    return PreStreamDirective::Fail {
                        reason: limit.to_string(),
                    };
                }
                match ladder_delay(&self.policy.transport_backoff, self.transport_used) {
                    None => PreStreamDirective::Fail {
                        reason: format!(
                            "transport retry budget exhausted after {} attempt(s)",
                            self.transport_used
                        ),
                    },
                    Some(base_delay) => {
                        let base_delay = match error {
                            InferenceError::RateLimited {
                                retry_after: Some(retry_after),
                            } => base_delay.max(*retry_after),
                            _ => base_delay,
                        };
                        let delay = self.held_wait(base_delay);
                        if exceeds_deadline(now, delay, deadline) {
                            return PreStreamDirective::Fail {
                                reason: deadline_reason(delay, deadline),
                            };
                        }
                        self.transport_used += 1;
                        PreStreamDirective::RetryAfter {
                            delay,
                            kind: RetryKind::Transport,
                        }
                    }
                }
            }
            FailureClass::CaptureStoreTransient => {
                match ladder_delay(
                    &self.policy.store_transient_backoff,
                    self.store_transient_used,
                ) {
                    None => PreStreamDirective::Fail {
                        reason: format!(
                            "capture store-transient retry budget exhausted after {} attempt(s)",
                            self.store_transient_used
                        ),
                    },
                    Some(base_delay) => {
                        let cap = base_delay.max(DEFAULT_STORE_TRANSIENT_BACKOFF_CEILING);
                        let delay = jitter(base_delay, &mut rand::rng()).min(cap);
                        if exceeds_deadline(now, delay, deadline) {
                            return PreStreamDirective::Fail {
                                reason: deadline_reason(delay, deadline),
                            };
                        }
                        self.store_transient_used += 1;
                        self.store_transient_total = self.store_transient_total.saturating_add(1);
                        PreStreamDirective::RetryAfter {
                            delay,
                            kind: RetryKind::StoreTransient,
                        }
                    }
                }
            }
            FailureClass::AccountLimited if self.account_used < self.policy.account_hops => {
                self.account_used += 1;
                PreStreamDirective::RetryAfter {
                    delay: Duration::ZERO,
                    kind: RetryKind::Account,
                }
            }
            FailureClass::AccountLimited => PreStreamDirective::Fail {
                reason: match error {
                    InferenceError::UsageLimited(limit) => limit.to_string(),
                    _ => format!(
                        "every account of the pool reached its limit after {} account hop(s): {error}",
                        self.account_used
                    ),
                },
            },
            FailureClass::ReasoningRejected => {
                if self.policy.allow_repair && !self.repair_used {
                    self.last_parse_error = Some(error_text.to_string());
                    PreStreamDirective::Repair
                } else {
                    PreStreamDirective::Fail {
                        reason: format!(
                            "provider rejected replayed reasoning after the one repair: {error}"
                        ),
                    }
                }
            }
            FailureClass::ContextOverflow if self.compaction_used => PreStreamDirective::Fail {
                reason: format!(
                    "provider context overflow persisted after the one forced compaction: {error}"
                ),
            },
            FailureClass::ContextOverflow => PreStreamDirective::CompactAndRetry {
                overflow: match error {
                    InferenceError::ContextLengthExceeded {
                        input_tokens,
                        limit,
                        ..
                    } => ContextOverflow {
                        input_tokens: *input_tokens,
                        limit: *limit,
                    },
                    _ => failure.report.context_overflow.unwrap_or_default(),
                },
            },
            FailureClass::EmptySample | FailureClass::EmptyWithoutFinish => {
                PreStreamDirective::Fail {
                    reason: "empty completion retry budget exhausted".to_string(),
                }
            }
            FailureClass::OutputLimit => PreStreamDirective::Fail {
                reason: EMPTY_OUTPUT_LIMIT_REASON.to_string(),
            },
            FailureClass::ParseBadRequest => {
                let is_fresh = self.last_parse_error.as_deref() != Some(error_text);
                let resample_budget_spent = self.resample_used >= self.policy.max_resample;

                if is_fresh && !resample_budget_spent {
                    let base_delay =
                        resample_delay(&self.policy.transport_backoff, self.resample_used)
                            .unwrap_or(Duration::ZERO);
                    let delay = jitter(base_delay, &mut rand::rng());
                    if exceeds_deadline(now, delay, deadline) {
                        return PreStreamDirective::Fail {
                            reason: deadline_reason(delay, deadline),
                        };
                    }
                    self.resample_used += 1;
                    self.last_parse_error = Some(error_text.to_string());
                    PreStreamDirective::RetryAfter {
                        delay,
                        kind: RetryKind::Resample,
                    }
                } else if self.policy.allow_repair && !self.repair_used {
                    self.last_parse_error = Some(error_text.to_string());
                    PreStreamDirective::Repair
                } else {
                    PreStreamDirective::Fail {
                        reason: "parse-400 could not be resolved: resample and repair are both \
                                 exhausted or unavailable"
                            .to_string(),
                    }
                }
            }
        }
    }

    pub fn on_no_visible_output(
        &mut self,
        kind: EmptyCompletionKind,
        now: DateTime<Utc>,
        deadline: Option<DateTime<Utc>>,
    ) -> MidStreamDirective {
        match kind.failure_class() {
            FailureClass::EmptyWithoutFinish => {
                if deadline.is_none()
                    && (self.empty_without_finish_used as usize)
                        >= self.policy.transport_backoff.len()
                {
                    return MidStreamDirective::Fail {
                        reason: format!(
                            "empty completion without finish metadata retry budget exhausted after {} attempt(s)",
                            self.empty_without_finish_used
                        ),
                    };
                }
                let base_delay = empty_without_finish_delay(
                    &self.policy.transport_backoff,
                    self.empty_without_finish_used,
                );
                let delay = self.held_wait(base_delay);
                if exceeds_deadline(now, delay, deadline) {
                    return MidStreamDirective::Fail {
                        reason: deadline_reason(delay, deadline),
                    };
                }
                self.empty_without_finish_used += 1;
                self.empty_without_finish_total = self.empty_without_finish_total.saturating_add(1);
                MidStreamDirective::RetractAndResample { delay }
            }
            FailureClass::EmptySample => {
                if self.empty_used >= self.policy.max_empty_resample {
                    return MidStreamDirective::Fail {
                        reason: "empty completion retry budget exhausted".to_string(),
                    };
                }
                let base_delay = resample_delay(&self.policy.transport_backoff, self.empty_used)
                    .unwrap_or(Duration::ZERO);
                let delay = jitter(base_delay, &mut rand::rng());
                if exceeds_deadline(now, delay, deadline) {
                    return MidStreamDirective::Fail {
                        reason: deadline_reason(delay, deadline),
                    };
                }
                self.empty_used += 1;
                self.empty_total = self.empty_total.saturating_add(1);
                MidStreamDirective::RetractAndResample { delay }
            }
            FailureClass::OutputLimit => {
                if self.empty_used >= self.policy.max_empty_resample {
                    return MidStreamDirective::Fail {
                        reason: format!(
                            "{EMPTY_OUTPUT_LIMIT_REASON}; write large files in parts or shorten reasoning"
                        ),
                    };
                }
                if exceeds_deadline(now, Duration::ZERO, deadline) {
                    return MidStreamDirective::Fail {
                        reason: deadline_reason(Duration::ZERO, deadline),
                    };
                }
                self.empty_used += 1;
                self.empty_total = self.empty_total.saturating_add(1);
                MidStreamDirective::GuideAndContinue {
                    reason: EMPTY_OUTPUT_LIMIT_REASON.to_string(),
                }
            }
            FailureClass::Transport
            | FailureClass::ParseBadRequest
            | FailureClass::ReasoningRejected
            | FailureClass::ContextOverflow
            | FailureClass::AccountLimited
            | FailureClass::CaptureStoreTransient
            | FailureClass::Permanent => {
                unreachable!("EmptyCompletionKind::failure_class only produces empty classes")
            }
        }
    }

    pub fn on_mid_stream_failure(
        &mut self,
        effects_this_turn: bool,
        now: DateTime<Utc>,
        deadline: Option<DateTime<Utc>>,
    ) -> MidStreamDirective {
        match ladder_delay(&self.policy.transport_backoff, self.transport_used) {
            None => MidStreamDirective::Fail {
                reason: format!(
                    "transport retry budget exhausted after {} attempt(s)",
                    self.transport_used
                ),
            },
            Some(base_delay) => {
                let delay = self.held_wait(base_delay);
                if exceeds_deadline(now, delay, deadline) {
                    return MidStreamDirective::Fail {
                        reason: deadline_reason(delay, deadline),
                    };
                }
                self.transport_used += 1;
                if effects_this_turn {
                    MidStreamDirective::CloseAndContinue { delay }
                } else {
                    MidStreamDirective::RetractAndResample { delay }
                }
            }
        }
    }

    /// The jittered transport wait, never beyond the policy's cap.
    fn held_wait(&self, base_delay: Duration) -> Duration {
        let cap = self.policy.max_rate_limit_wait;
        jitter(base_delay.min(cap), &mut rand::rng()).min(cap)
    }
}

/// A failed attempt's provider limit under a policy that holds a provider
/// throttle for at most `max_rate_limit_wait`: a transport throttle whose wait
/// lies beyond it is the provider's usage limit, resetting when that wait ends
/// (Lean: `InferenceCall.ProviderLimit.verdict`). The owned loop reads every
/// attempt failure through it, and the admission permit records it on the
/// call's terminal row under the same cap, so the recorded verdict is the
/// loop's.
pub fn provider_limit_verdict(
    failure: &ClassifiedFailure,
    now: DateTime<Utc>,
    max_rate_limit_wait: Duration,
) -> Option<ProviderLimit> {
    match &failure.error {
        InferenceError::UsageLimited(limit) => Some(ProviderLimit::UsageExhausted(limit.clone())),
        InferenceError::RateLimited {
            retry_after: Some(wait),
        } if failure_class(failure) == FailureClass::Transport && *wait > max_rate_limit_wait => {
            Some(ProviderLimit::UsageExhausted(UsageLimit::unheld_throttle(
                &failure.text,
                now.checked_add_signed(chrono_duration_from_std(*wait)),
            )))
        }
        InferenceError::RateLimited { retry_after } => Some(ProviderLimit::Throttled {
            retry_after: *retry_after,
        }),
        _ => None,
    }
}

/// Lean `CompletionRetry.Directive.defaultEmptyBackoffCeilingSecs`.
pub const DEFAULT_EMPTY_BACKOFF_CEILING: Duration = Duration::from_secs(30);

/// Lean `CompletionRetry.Directive.emptyWithoutFinishDelay`: follows the
/// configured backoff ladder, then doubles from the last ladder step up to
/// `max(last, DEFAULT_EMPTY_BACKOFF_CEILING)`.
pub(crate) fn empty_without_finish_delay(backoff: &[Duration], used: u32) -> Duration {
    if let Some(&delay) = backoff.get(used as usize) {
        return delay;
    }
    let Some(&last) = backoff.last() else {
        return Duration::ZERO;
    };
    let ceiling = last.max(DEFAULT_EMPTY_BACKOFF_CEILING);
    let extra = (used as usize).saturating_sub(backoff.len() - 1).min(16) as u32;
    let factor = 1u32 << extra;
    last.saturating_mul(factor).min(ceiling)
}

fn ladder_delay(backoff: &[Duration], used: u32) -> Option<Duration> {
    backoff.get(used as usize).copied()
}

fn resample_delay(backoff: &[Duration], used: u32) -> Option<Duration> {
    backoff
        .get(used as usize)
        .or_else(|| backoff.last())
        .copied()
}

fn exceeds_deadline(now: DateTime<Utc>, delay: Duration, deadline: Option<DateTime<Utc>>) -> bool {
    match deadline {
        None => false,
        Some(deadline) => now + chrono_duration_from_std(delay) > deadline,
    }
}

pub fn retry_wake_fits_deadline(
    observed_at: DateTime<Utc>,
    deadline: Option<DateTime<Utc>>,
) -> bool {
    deadline.is_none_or(|deadline| observed_at <= deadline)
}

fn deadline_reason(delay: Duration, deadline: Option<DateTime<Utc>>) -> String {
    match deadline {
        Some(deadline) => format!(
            "retry delay of {delay:?} would exceed the request deadline ({deadline}); \
             failing fast rather than sleeping into certain death"
        ),
        None => "retry delay would exceed the request deadline".to_string(),
    }
}

fn chrono_duration_from_std(delay: Duration) -> chrono::Duration {
    chrono::Duration::milliseconds(delay.as_millis().min(i64::MAX as u128) as i64)
}

fn jitter(base_delay: Duration, rng: &mut impl RngExt) -> Duration {
    let base_ms = base_delay.as_millis().min(u64::MAX as u128) as u64;
    let jitter_range = base_ms / 4;
    let delta: i64 = if jitter_range > 0 {
        rng.random_range(0..=jitter_range * 2) as i64 - jitter_range as i64
    } else {
        0
    };
    let final_ms = (base_ms as i64 + delta).max(100) as u64;
    Duration::from_millis(final_ms)
}

#[cfg(test)]
#[path = "completion_retry_tests.rs"]
mod tests;
