use super::*;

use crate::claude_messages_body::{ReplayIssuer, ReplayTag, ReplayWire, ResolvedReplayEvidence};
use crate::compaction::CompactionError;
use crate::rendered_request::RenderedRequestError;
use crate::stream_processor::StreamProcessorError;

#[derive(Clone, Debug, PartialEq)]
pub struct TaggedMessage {
    pub message: Message,
    pub message_time: Option<gents_protocol::message_time::MessageTime>,
    pub source: Option<ReplayTag>,
    pub physical_header: Option<String>,
    pub block_indices: Vec<usize>,
    /// The stubs stripping reported for this row's tool results, carried with
    /// the row and never rebuilt from its text.
    pub stub_receipts: Vec<crate::compaction::history::StubReceipt>,
    /// True when this row is a stored `<context>` message from the current
    /// resumed request (governs memory injection and resume fallback).
    pub current_request_context: bool,
    /// True when this row is a runtime `<context>` row identified by canonical
    /// publication key (`authored:<req>:context`), distinct from user-authored
    /// text that happens to start/end with `<context>`.
    pub is_runtime_context: bool,
    /// True when this row lies at or behind the active sticky pruning cursor
    /// (`sequence <= effective_prune_cursor`).
    pub covered_by_prune_cursor: bool,
    /// The request whose content the user wrote in this row. Compaction keeps such rows and never recognises them by text.
    pub user_request_doc_id: Option<String>,
}

impl TaggedMessage {
    pub fn unassociated(message: Message) -> Self {
        Self {
            message,
            message_time: None,
            source: None,
            physical_header: None,
            block_indices: Vec::new(),
            stub_receipts: Vec::new(),
            current_request_context: false,
            is_runtime_context: false,
            covered_by_prune_cursor: false,
            user_request_doc_id: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReplayEvidenceRow {
    pub tag: ReplayTag,
    pub evidence: ResolvedReplayEvidence,
}

#[derive(Clone, Debug, thiserror::Error)]
#[error("{0}")]
pub struct ReplayEvidenceViolation(pub String);

impl ReplayEvidenceViolation {
    pub fn in_chain<'a>(error: &'a (dyn std::error::Error + 'static)) -> Option<&'a Self> {
        gents_protocol::error_chain::find_map_source(error, |cause| {
            cause.downcast_ref::<Self>().or_else(|| {
                match cause.downcast_ref::<ReplayEvidenceResolveError>() {
                    Some(ReplayEvidenceResolveError::Violation(violation)) => Some(violation),
                    _ => None,
                }
            })
        })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ReplayEvidenceResolveError {
    #[error(transparent)]
    Violation(#[from] ReplayEvidenceViolation),
    #[error("loading canonical provider replay evidence failed")]
    Storage {
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
}

pub type ReplayEvidenceResolver = Arc<
    dyn Fn(
            Vec<ReplayTag>,
        ) -> Pin<
            Box<
                dyn Future<Output = Result<Vec<ReplayEvidenceRow>, ReplayEvidenceResolveError>>
                    + Send,
            >,
        > + Send
        + Sync,
>;

/// Native premise the model does not cover: the slot holds ONLY the admission
/// estimate's resolution, is consumed exactly once by the immediately
/// following dispatch whose tags it covers, and every later assembly re-reads
/// the store. A capture replicating between the estimate and that first
/// dispatch is observed no earlier than the next resolution; the estimate's
/// token count already races this way.
#[derive(Clone, Default)]
pub struct ReplayEstimateSeed {
    state: std::sync::Arc<std::sync::Mutex<ReplayEstimateSeedState>>,
}

#[derive(Default)]
struct ReplayEstimateSeedState {
    armed: bool,
    rows: Option<Vec<ReplayEvidenceRow>>,
}

impl ReplayEstimateSeed {
    pub(crate) fn arm(&self) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .armed = true;
    }

    pub(crate) fn disarm(&self) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .armed = false;
    }

    pub fn record(&self, rows: Vec<ReplayEvidenceRow>) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.armed {
            state.rows = Some(rows);
        }
    }

    pub(crate) fn take(&self) -> Option<Vec<ReplayEvidenceRow>> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .rows
            .take()
    }
}

#[derive(Clone, Default)]
pub struct LoopReplayInput {
    pub request_doc_id: Option<String>,
    #[doc(hidden)]
    pub plaintext_capture_scope: Option<gents_protocol::rendered_request::CaptureScope>,
    pub issuer: Option<ReplayIssuer>,
    pub wire: Option<ReplayWire>,
    pub required: Vec<ReplayTag>,
    pub resolve: Option<ReplayEvidenceResolver>,
    pub estimate_seed: Option<ReplayEstimateSeed>,
}

impl LoopReplayInput {
    pub fn arm_estimate_seed(&self) -> EstimateSeedGuard {
        let seed = self.estimate_seed.clone();
        if let Some(seed) = &seed {
            seed.arm();
        }
        EstimateSeedGuard { seed }
    }
}

pub struct EstimateSeedGuard {
    seed: Option<ReplayEstimateSeed>,
}

impl Drop for EstimateSeedGuard {
    fn drop(&mut self) {
        if let Some(seed) = &self.seed {
            seed.disarm();
        }
    }
}

pub type RenderedRequestSink = Arc<
    dyn Fn(
            &crate::provider_call::ProviderCall,
            usize,
            u32,
            CompletionRequest,
            AssemblyTrace,
        ) -> Pin<Box<dyn Future<Output = Result<(), RenderedRequestError>> + Send>>
        + Send
        + Sync,
>;

#[derive(Debug, thiserror::Error)]
pub enum ProviderConfigurationGuardError {
    #[error("selected provider configuration is unavailable")]
    Unavailable(#[source] Box<dyn std::error::Error + Send + Sync>),
}

impl ProviderConfigurationGuardError {
    pub fn in_chain<'a>(error: &'a (dyn std::error::Error + 'static)) -> Option<&'a Self> {
        gents_protocol::error_chain::find_map_source(error, |cause| cause.downcast_ref::<Self>())
    }
}

/// The caller binds this check to the selected actor and exact configuration
/// documents. A completed check cannot make a later provider send atomic with
/// a database revocation.
pub type ProviderConfigurationGuard = Arc<
    dyn Fn() -> Pin<Box<dyn Future<Output = Result<(), ProviderConfigurationGuardError>> + Send>>
        + Send
        + Sync,
>;

/// Compatible turn-level execution settings adopted at a turn boundary when
/// the agent's inference profile or execution configuration changes while a
/// request is in flight (Lean `RuntimeReconcile.InFlightSelection.decide`).
#[derive(Clone, Debug)]
pub struct AdoptedTurnSettings {
    pub temperature: Option<f64>,
    pub max_tokens: Option<u64>,
    pub additional_params: Option<serde_json::Value>,
    pub context_window: usize,
    pub compaction_threshold: f64,
    pub provider_idle_timeout: Option<std::time::Duration>,
    pub max_turns: usize,
}

/// Refreshes an in-flight request's configuration selection at each turn
/// boundary, returning compatible turn settings when the request moves to a
/// newer generation.
pub type TurnSelectionRefresh = Arc<
    dyn Fn() -> Pin<
            Box<
                dyn Future<
                        Output = Result<
                            Option<AdoptedTurnSettings>,
                            ProviderConfigurationGuardError,
                        >,
                    > + Send,
            >,
        > + Send
        + Sync,
>;

/// The toolset a tool call staged for the request's later turns: its tools,
/// the preamble that names them, and the check of the configuration they were
/// resolved from.
pub struct ReboundTools {
    pub tools: Arc<Vec<Box<dyn ToolDyn>>>,
    pub preamble: Option<String>,
    pub configuration_guard: Option<ProviderConfigurationGuard>,
}

/// Takes the toolset staged since the last turn boundary, if any. The loop
/// calls it at each turn boundary, never while a turn's calls run (Lean
/// `CompletionLoop.run`).
pub type ToolRebinding =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Option<ReboundTools>> + Send>> + Send + Sync>;

#[derive(Clone, Debug)]
pub struct TurnCompactionRequest {
    pub messages: Vec<TaggedMessage>,
    pub required: Vec<ReplayTag>,
    pub admission: crate::compaction::ReductionAdmission,
    pub turn_index: usize,
    pub prior_reduction_keys: Vec<String>,
    /// Reduction keys from earlier turns whose commit ended with an unknown
    /// store outcome; the compactor probes them via `load_by_key` before
    /// selecting the next `reduction_index` so an already-landed row is
    /// adopted instead of colliding.
    pub uncertain_reduction_keys: Vec<String>,
    /// What the compacting loop's provider calls carry, from which the
    /// reduction's own calls derive.
    pub provider_call: crate::provider_call::ProviderCall,
}

#[derive(Debug)]
pub enum TurnCompactionOutcome {
    ProviderViewRepaired {
        messages: Vec<TaggedMessage>,
    },
    /// A staged reduction: `messages` is its checkpoint, not yet durable.
    Reduced {
        messages: Vec<TaggedMessage>,
        reduction_key: String,
        adopted_reduction_keys: Vec<String>,
        commit: TurnReductionCommit,
    },
    CannotFit,
}

type TurnReductionCommitFuture =
    Pin<Box<dyn Future<Output = Result<(), TurnCompactionError>> + Send>>;
type TurnReductionCommitFn = Box<dyn FnMut() -> TurnReductionCommitFuture + Send>;

/// Makes a staged reduction durable. The loop runs it only once the rebuilt
/// request fits; dropping it discards the reduction, so a request that cannot
/// fit leaves no durable reduction behind
/// (`Compaction.ReductionEngine.commitRequestLocalAfterRebuild`).
///
/// The commit callback is repeatable because `ProviderContextReduction::commit`
/// is idempotent, allowing bounded retries on transient store timeouts
/// (`Compaction.DurableReduction.decideCompactionPersistFallback`).
pub struct TurnReductionCommit(TurnReductionCommitFn);

impl TurnReductionCommit {
    pub fn new<F, Fut>(mut commit: F) -> Self
    where
        F: FnMut() -> Fut + Send + 'static,
        Fut: Future<Output = Result<(), TurnCompactionError>> + Send + 'static,
    {
        Self(Box::new(move || Box::pin(commit())))
    }

    pub(crate) fn run(&mut self) -> TurnReductionCommitFuture {
        (self.0)()
    }

    pub fn on_commit<F>(mut self, callback: F) -> Self
    where
        F: FnOnce() + Send + 'static,
    {
        let callback = Arc::new(std::sync::Mutex::new(Some(callback)));
        Self(Box::new(move || {
            let future = (self.0)();
            let callback = Arc::clone(&callback);
            Box::pin(async move {
                future.await?;
                if let Some(callback) = callback
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take()
                {
                    callback();
                }
                Ok(())
            })
        }))
    }
}

impl std::fmt::Debug for TurnReductionCommit {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("TurnReductionCommit")
    }
}

#[derive(Debug, thiserror::Error)]
pub enum TurnCompactionError {
    #[error(transparent)]
    Compaction(#[from] CompactionError),
    #[error(fmt = gents_protocol::error_chain::held)]
    TransientStore(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error(fmt = gents_protocol::error_chain::held)]
    TransientStoreUnknownOutcome(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error(fmt = gents_protocol::error_chain::held)]
    Compactor(#[source] Box<dyn std::error::Error + Send + Sync>),
}

impl TurnCompactionError {
    pub fn persist_failure(
        &self,
    ) -> super::request_assembly::turn_budget::CompactionPersistFailure {
        use super::request_assembly::turn_budget::CompactionPersistFailure;
        match self {
            Self::TransientStore(_) => CompactionPersistFailure::TransientUncommitted,
            Self::TransientStoreUnknownOutcome(_) => {
                CompactionPersistFailure::TransientUnknownOutcome
            }
            Self::Compaction(_) | Self::Compactor(_) => CompactionPersistFailure::Permanent,
        }
    }

    pub fn aggregate_token_budget_exhaustion(&self) -> Option<String> {
        match self {
            Self::Compaction(error) => error
                .aggregate_token_budget_exhaustion()
                .map(ToString::to_string),
            Self::TransientStore(error)
            | Self::TransientStoreUnknownOutcome(error)
            | Self::Compactor(error) => aggregate_token_budget_exhaustion_message(error.as_ref()),
        }
    }
}

pub type TurnCompactor = Arc<
    dyn Fn(
            TurnCompactionRequest,
        ) -> Pin<
            Box<dyn Future<Output = Result<TurnCompactionOutcome, TurnCompactionError>> + Send>,
        > + Send
        + Sync,
>;

pub type StructuredOutputValidator = Arc<dyn Fn(&str) -> Result<(), String> + Send + Sync>;

#[derive(Clone)]
pub struct StructuredOutputConfig {
    pub(super) schema: serde_json::Value,
    pub(super) validate: StructuredOutputValidator,
    /// Resamples allowed after invalid output, on top of the retry policy's
    /// own ladder; `None` leaves the ladder alone.
    pub(super) max_invalid_retries: Option<u32>,
}

impl StructuredOutputConfig {
    pub fn with_schema<T>(schema: serde_json::Value) -> Self
    where
        T: DeserializeOwned + 'static,
    {
        Self {
            schema,
            validate: Arc::new(|raw| {
                serde_json::from_str::<T>(raw).map(|_| ()).map_err(|error| {
                    format!(
                        "{error}; raw_output_preview={}",
                        bounded_structured_output_preview(raw)
                    )
                })
            }),
            max_invalid_retries: None,
        }
    }

    #[cfg(feature = "schema-gen")]
    pub fn for_type<T>() -> Self
    where
        T: DeserializeOwned + schemars::JsonSchema + 'static,
    {
        Self::with_schema::<T>(schemars::schema_for!(T).to_value())
    }

    /// Allow at most `retries` resamples after invalid output. Each resample
    /// resends the whole request, so a provider that decodes against the
    /// schema natively gets one more try before the caller's fallback.
    pub fn with_max_invalid_retries(mut self, retries: u32) -> Self {
        self.max_invalid_retries = Some(retries);
        self
    }
}

fn bounded_structured_output_preview(raw: &str) -> String {
    /// Prevents an invalid provider response from inflating validation errors.
    const MAX_PREVIEW_BYTES: usize = 192;
    let mut cut = raw.len().min(MAX_PREVIEW_BYTES);
    while !raw.is_char_boundary(cut) {
        cut -= 1;
    }
    let suffix = if cut < raw.len() { "…" } else { "" };
    serde_json::to_string(&format!("{}{suffix}", &raw[..cut]))
        .unwrap_or_else(|_| "\"<unavailable>\"".to_string())
}

#[derive(Debug)]
pub enum LoopStreamItem {
    Text(String),
    Reasoning(gents_protocol::message::Reasoning),
    ReasoningDelta {
        id: Option<String>,
        reasoning: String,
    },
    ToolCall {
        tool_call: ToolCall,
        internal_call_id: String,
    },
    ToolResult {
        tool_result: ToolResult,
        internal_call_id: String,
    },
    Final {
        text: String,
        /// Why a run that produced a reply still ended: the budget's wrap-up
        /// turn, told apart from a run that finished on its own.
        stop_reason: Option<LoopStopReason>,
    },
    ProviderAudit(crate::provider_audit::ProviderAuditObservation),
    ProviderAttemptStarted {
        turn: usize,
        attempt: u32,
        capture_scope: gents_protocol::rendered_request::CaptureScope,
    },
    ProviderTurnReady {
        turn: usize,
        attempt: u32,
        message: Message,
        message_time_reply: Option<
            crate::rt::sync::oneshot::Sender<Option<gents_protocol::message_time::MessageTime>>,
        >,
    },
    TurnRetracted {
        turn: usize,
        attempt: u32,
        backoff: std::time::Duration,
    },
    AttemptFailed {
        turn: usize,
        attempt: u32,
        error: InferenceError,
        will_retry: bool,
        backoff: std::time::Duration,
    },
    /// A retry's backoff ended. The consumer authorizes the retry's dispatch
    /// against the execution lease before it polls the stream again (Lean
    /// `RequestExecutionLease.retryWakeDispatches`).
    RetryWake,
    OutputObligationPending {
        reminder: Message,
    },
    FinishOrIntake {
        text: String,
        include_time: bool,
        /// Why the run ended, for the request's end reason: the budget's
        /// wrap-up turn, or none for a run that finished on its own.
        stop_reason: Option<LoopStopReason>,
        reply: crate::rt::sync::oneshot::Sender<Result<FinishOrIntake, StreamProcessorError>>,
    },
    SteeringBoundary {
        include_time: bool,
        reply: crate::rt::sync::oneshot::Sender<
            Result<AuthoredInputPublication, StreamProcessorError>,
        >,
    },
    AuthoredInputReady {
        context: Option<Message>,
        prompt: Message,
        folded: Vec<(String, Message)>,
        include_time: bool,
        reply: crate::rt::sync::oneshot::Sender<
            Result<AuthoredInputPublication, StreamProcessorError>,
        >,
    },
}

#[derive(Debug, Default)]
pub struct AuthoredInputPublication {
    pub prompt_time: Option<gents_protocol::message_time::MessageTime>,
    pub folded: Vec<TaggedMessage>,
}

/// Why the loop's final turn was its last: Lean `CompletionLoop.StopReason`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoopStopReason {
    /// The budget's last turn was the wrap-up, whose reply is the run's text.
    TurnBudget,
}

#[derive(Clone)]
pub struct LoopConfig {
    pub provider_input_counter: Arc<crate::provider_input::ProviderInputCounter>,
    pub replay: LoopReplayInput,
    pub preamble: Option<String>,
    pub context_message: Option<Message>,
    pub temperature: Option<f64>,
    pub max_tokens: Option<u64>,
    pub aggregate_token_budget: Option<AggregateTokenBudget>,
    pub additional_params: Option<serde_json::Value>,
    pub structured_output: Option<StructuredOutputConfig>,
    pub tool_choice: Option<ToolChoice>,
    pub on_rendered_request: Option<RenderedRequestSink>,
    pub configuration_guard: Option<ProviderConfigurationGuard>,
    pub turn_selection_refresh: Option<TurnSelectionRefresh>,
    pub tool_rebinding: Option<ToolRebinding>,
    pub turn_compactor: Option<TurnCompactor>,
    pub active_reduction_keys: Vec<String>,
    pub reduction_chain_keys: Vec<String>,
    pub initial_turn_index: usize,
    pub resume_from_history: bool,
    pub context_window: usize,
    pub compaction_threshold: f64,
    /// Scale from the provider-input estimate to the provider's own count,
    /// shared with the owner that seeded it for this session and model.
    pub context_calibration: crate::provider_input::budget::ContextCalibration,
    pub retry_policy: CompletionRetryPolicy,
    pub provider_idle_timeout: Option<std::time::Duration>,
    pub deadline: Option<DateTime<Utc>>,
    pub max_turns: usize,
    /// Spend the budget's last turn on a wrap-up with no tools offered, so the
    /// run reports what it did instead of ending on a bare turn limit.
    pub summary_at_limit: bool,
    /// End the run when `turn_progress::NO_PROGRESS_LIMIT` of its provider
    /// turns in a row made no progress (Lean `Runtime.TurnProgress`).
    pub no_progress_stop: bool,
    /// Tool calls this run may make without a write: reminded at this many,
    /// ended at twice as many (Lean `Runtime.TurnProgress.Streak.outOfReads`).
    pub write_within: Option<usize>,
    /// Invalid-argument, unknown-tool and policy-denied calls this execution
    /// may make before it stops.
    pub max_invalid_tool_calls: usize,
    /// Identical failing dispatches of one call before further repeats are
    /// intercepted.
    pub repeated_tool_failure_limit: usize,
    pub output_obligation_gate: Option<Arc<dyn OutputObligationCheck>>,
    pub folded_prompts: Vec<FoldedPrompt>,
    pub authored_input: Option<AuthoredInput>,
    /// The envelope of the request this loop runs for: the context its
    /// foreground tool calls are derived from.
    pub tool_context: crate::tool::ToolCallEnvelope,
    /// What this loop's provider calls carry; each dispatch adds its routing
    /// affinity.
    pub provider_call: crate::provider_call::ProviderCall,
}

#[derive(Clone, Debug)]
pub struct AuthoredInput {
    pub context: Option<Message>,
    pub prompt: Message,
    pub folded: Vec<FoldedPrompt>,
}

#[derive(Clone, Debug)]
pub struct FoldedPrompt {
    pub key: String,
    pub message: Message,
}

impl FoldedPrompt {
    pub fn tagged_message(&self) -> TaggedMessage {
        let mut tagged = TaggedMessage::unassociated(self.message.clone());
        tagged.user_request_doc_id =
            gents_protocol::output::rows::folded_request_doc_id(&self.key).map(str::to_owned);
        tagged
    }
}

#[derive(Debug)]
pub enum FinishOrIntake {
    Finished,
    Continue(Vec<TaggedMessage>),
}

pub struct SteeringSnapshot {
    pub pending_request_doc_ids: Vec<String>,
    pub inputs: Vec<FoldedPrompt>,
}
