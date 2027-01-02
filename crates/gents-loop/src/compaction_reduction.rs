use gents_protocol::message::Message;
use serde::{Deserialize, Serialize};

use super::{
    history, CompactionError, ReductionError, DEFAULT_COMPACTION_SUMMARY_FILE_LIST_MAX,
    DEFAULT_COMPACTION_SUMMARY_MAX_OUTPUT_TOKENS,
};
use crate::provider_input::budget::{threshold_decision, ThresholdDecision};
use crate::provider_input::ProviderInputProfile;

pub fn rolling_plan_is_valid(
    target_messages: usize,
    chunk_messages: &[usize],
    chunk_pair_closed: &[bool],
    chunk_can_dispatch: &[bool],
    checkpoint_covered: usize,
) -> bool {
    !chunk_messages.is_empty()
        && chunk_messages.len() == chunk_pair_closed.len()
        && chunk_messages.len() == chunk_can_dispatch.len()
        && chunk_messages.iter().all(|messages| *messages > 0)
        && chunk_pair_closed.iter().all(|pair_closed| *pair_closed)
        && chunk_can_dispatch.iter().all(|can_dispatch| *can_dispatch)
        && chunk_messages
            .iter()
            .try_fold(0usize, |total, messages| total.checked_add(*messages))
            == Some(target_messages)
        && checkpoint_covered == target_messages
}

pub fn rolling_step_input<T>(prior_checkpoint: Option<T>, chunk: Vec<T>) -> Vec<T> {
    prior_checkpoint.into_iter().chain(chunk).collect()
}

#[derive(Clone)]
pub struct ReductionOptions {
    pub tool_result_max_chars: usize,
    pub keep_recent_tokens: usize,
    /// Tokens of the user messages the checkpoint keeps beside its summary.
    pub kept_reserve_tokens: usize,
    pub mode: ReductionMode,
    /// Prefix lengths of the history a summary must not split after, because no
    /// session cursor expresses them.
    pub unsplittable: Vec<usize>,
    /// The request has signed thinking to replay, so the reduction compacts its
    /// open tool loop whole (Lean `Compaction.ReplayShape.closeLoop`).
    pub close_loop: bool,
    /// The running request's authored inputs, oldest first: its prompt, then
    /// what was folded or steered into it. A reduction that interrupts the
    /// request states the ones it replaces again.
    pub instructions: Vec<Message>,
    /// The running request's runtime `<context>` message, which a reduction
    /// that replaces it states again.
    pub request_context: Option<Message>,
    /// A summary of this request's history failed or did not fit a moment ago,
    /// so this reduction is made without a summary call.
    pub skip_summary: bool,
    /// A later reduction fits the request before it is sent, so a summary over
    /// the budget is kept rather than replaced by a digest.
    pub keep_oversized_summary: bool,
    pub summary_max_output_tokens: usize,
    pub summary_file_list_max: usize,
    /// Session state outside the canonical partition. Request-local reductions
    /// already carry the checkpoint in their provider history.
    pub prior_checkpoint: Option<String>,
    /// Structured file inventory carried forward from prior committed
    /// compactions, independent of rendered checkpoint list limits.
    pub prior_file_activity: FileActivity,
    pub deadline: Option<chrono::DateTime<chrono::Utc>>,
    pub aggregate_token_budget: Option<crate::loop_stream::AggregateTokenBudget>,
    pub sampling_seed: Option<i64>,
    /// The requesting session's provider-input calibration for its own model.
    /// An engine whose summary requests go to that same model sizes its
    /// summary chunks with it; an engine summarizing with another model keeps
    /// its own calibration.
    pub context_calibration: Option<crate::provider_input::budget::ContextCalibration>,
    /// Provider parameters of the requesting call that its summary calls carry too.
    pub provider_params: Option<serde_json::Value>,
    /// What the summary calls carry: the requesting execution's admission.
    pub provider_call: crate::provider_call::ProviderCall,
    /// Optional request-scoped configuration guard that overrides the engine's
    /// static snapshot guard so summary calls stay aligned with refreshed
    /// in-flight configuration while continuing to check retained summary docs.
    pub configuration_guard: Option<crate::loop_stream::ProviderConfigurationGuard>,
}

impl std::fmt::Debug for ReductionOptions {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ReductionOptions")
            .field("tool_result_max_chars", &self.tool_result_max_chars)
            .field("keep_recent_tokens", &self.keep_recent_tokens)
            .field("kept_reserve_tokens", &self.kept_reserve_tokens)
            .field("mode", &self.mode)
            .field("unsplittable", &self.unsplittable)
            .field("close_loop", &self.close_loop)
            .field("instructions", &self.instructions.len())
            .field("request_context", &self.request_context.is_some())
            .field("skip_summary", &self.skip_summary)
            .field("keep_oversized_summary", &self.keep_oversized_summary)
            .field("summary_max_output_tokens", &self.summary_max_output_tokens)
            .field("summary_file_list_max", &self.summary_file_list_max)
            .field("prior_checkpoint", &self.prior_checkpoint.is_some())
            .field("prior_file_activity", &self.prior_file_activity)
            .field("deadline", &self.deadline)
            .field("aggregate_token_budget", &self.aggregate_token_budget)
            .field("sampling_seed", &self.sampling_seed)
            .field("context_calibration", &self.context_calibration)
            .field("provider_params", &self.provider_params)
            .field("provider_call", &self.provider_call)
            .field(
                "configuration_guard",
                &self.configuration_guard.as_ref().map(|_| ".."),
            )
            .finish()
    }
}

impl Default for ReductionOptions {
    fn default() -> Self {
        Self {
            tool_result_max_chars: 2000,
            keep_recent_tokens: 20000,
            kept_reserve_tokens: 0,
            mode: ReductionMode::Summarize,
            unsplittable: Vec::new(),
            close_loop: false,
            instructions: Vec::new(),
            request_context: None,
            skip_summary: false,
            keep_oversized_summary: false,
            summary_max_output_tokens: DEFAULT_COMPACTION_SUMMARY_MAX_OUTPUT_TOKENS,
            summary_file_list_max: DEFAULT_COMPACTION_SUMMARY_FILE_LIST_MAX,
            prior_checkpoint: None,
            prior_file_activity: FileActivity::default(),
            deadline: None,
            aggregate_token_budget: None,
            sampling_seed: None,
            context_calibration: None,
            provider_params: None,
            provider_call: Default::default(),
            configuration_guard: None,
        }
    }
}

/// Why a reduction may run, in estimator units (the provider-input
/// estimator's raw count, before calibration). Both fields are in the same
/// units as `ProviderInputCounter::estimate_message_request`, so the
/// compactor can subtract and compare them with its own estimates; callers
/// convert provider-token budgets with `ContextCalibration::estimator_budget`
/// and anchored counts with `ContextCalibration::estimator_units`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReductionAdmission {
    input_tokens: usize,
    effective_input_budget: usize,
    threshold_decision: ThresholdDecision,
}

impl ReductionAdmission {
    /// The compaction trigger: admission when `context` exceeds
    /// `provider_budget` (provider tokens). The admission is in estimator
    /// units: the raw count, unless the anchor is what put the request over
    /// budget. Modelled by `PromptAssembly.ContextCalibration.State.admission`.
    pub fn for_context(
        context: crate::provider_input::budget::ContextEstimate,
        provider_budget: usize,
    ) -> Option<Self> {
        use crate::provider_input::budget;
        matches!(
            threshold_decision(context.tokens, provider_budget),
            ThresholdDecision::ReduceEligible
        )
        .then(|| {
            Self::required(
                if context.tokens > context.calibrated {
                    budget::estimator_input_units(context.tokens, context.ratio_basis_points)
                        .max(context.raw)
                } else {
                    context.raw
                },
                budget::estimator_input_budget(provider_budget, context.ratio_basis_points),
            )
        })
    }

    pub fn without_input(self, tokens: usize) -> Self {
        Self {
            input_tokens: self.input_tokens.saturating_sub(tokens),
            ..self
        }
    }

    /// Admission when the caller has already decided reduction is required:
    /// the provider rejected the input as over its limit, or the anchored
    /// provider count is over budget where the raw estimate is not.
    pub fn required(input_tokens: usize, effective_input_budget: usize) -> Self {
        Self {
            input_tokens,
            effective_input_budget,
            threshold_decision: ThresholdDecision::ReduceEligible,
        }
    }

    pub(super) fn decision<C>(
        self,
        can_fit: bool,
        prefix_len: usize,
        checkpoint: C,
    ) -> ReductionDecision<C> {
        reduction_decision(self.threshold_decision, can_fit, prefix_len, checkpoint)
    }

    pub fn input_tokens(self) -> usize {
        self.input_tokens
    }

    pub fn effective_input_budget(self) -> usize {
        self.effective_input_budget
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReductionDecision<C> {
    NotNeeded,
    CannotFit,
    Reduce { prefix_len: usize, checkpoint: C },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReductionOutcome<T, C> {
    NotNeeded {
        messages: Vec<T>,
    },
    CannotFit,
    Reduced {
        compacted_prefix: Vec<T>,
        retained_suffix: Vec<T>,
        checkpoint: C,
    },
}

pub fn reduction_decision<C>(
    threshold: ThresholdDecision,
    can_fit: bool,
    prefix_len: usize,
    checkpoint: C,
) -> ReductionDecision<C> {
    match threshold {
        ThresholdDecision::NotNeeded => ReductionDecision::NotNeeded,
        ThresholdDecision::ReduceEligible if can_fit => ReductionDecision::Reduce {
            prefix_len,
            checkpoint,
        },
        ThresholdDecision::ReduceEligible => ReductionDecision::CannotFit,
    }
}

pub fn apply_reduction_decision<T, C>(
    mut source: Vec<T>,
    decision: ReductionDecision<C>,
) -> ReductionOutcome<T, C> {
    match decision {
        ReductionDecision::NotNeeded => ReductionOutcome::NotNeeded { messages: source },
        ReductionDecision::CannotFit => ReductionOutcome::CannotFit,
        ReductionDecision::Reduce {
            prefix_len,
            checkpoint,
        } if prefix_len > 0 && prefix_len <= source.len() => {
            let retained_suffix = source.split_off(prefix_len);
            ReductionOutcome::Reduced {
                compacted_prefix: source,
                retained_suffix,
                checkpoint,
            }
        }
        ReductionDecision::Reduce { .. } => ReductionOutcome::CannotFit,
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub enum CompactionStrategy {
    StripToolResults,
    #[default]
    StripThenSummarize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReductionMode {
    StripOnly,
    Summarize,
}

/// Lean `Compaction.ReductionEngine.PreSplitAction`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreSplitAction {
    StripAll,
    KeepToolResults,
}

/// Lean `Compaction.ReductionEngine.preSplitAction`.
pub const fn pre_split_action(mode: ReductionMode) -> PreSplitAction {
    match mode {
        ReductionMode::StripOnly => PreSplitAction::StripAll,
        ReductionMode::Summarize => PreSplitAction::KeepToolResults,
    }
}

/// Lean `Compaction.ReductionEngine.EmptyPrefixFallback`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EmptyPrefixFallback {
    RepairedByStripping,
    CannotFit,
}

/// Lean `Compaction.ReductionEngine.emptyPrefixFallback`.
pub const fn empty_prefix_fallback(
    stripped_tokens: usize,
    original_tokens: usize,
) -> EmptyPrefixFallback {
    if stripped_tokens < original_tokens {
        EmptyPrefixFallback::RepairedByStripping
    } else {
        EmptyPrefixFallback::CannotFit
    }
}

/// Lean `Compaction.ReductionEngine.fixedInputTokens`.
pub const fn fixed_input_tokens(
    total_input_tokens: usize,
    compactable_input_tokens: usize,
) -> usize {
    total_input_tokens.saturating_sub(compactable_input_tokens)
}

impl CompactionStrategy {
    pub const ALL: [Self; 2] = [Self::StripToolResults, Self::StripThenSummarize];

    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::StripToolResults => "StripToolResults",
            Self::StripThenSummarize => "StripThenSummarize",
        }
    }

    pub const fn reduction_mode(&self) -> ReductionMode {
        match self {
            Self::StripToolResults => ReductionMode::StripOnly,
            Self::StripThenSummarize => ReductionMode::Summarize,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileActivity {
    pub files_read: Vec<String>,
    pub files_modified: Vec<String>,
    #[serde(default)]
    pub commands_run: Vec<String>,
}

/// Lean `Compaction.WorkingState.commandLimit`.
pub const COMMAND_LIMIT: usize = 40;

/// Lean `Compaction.WorkingState.boundCommands`: each command once, at its
/// newest position, and only the newest `COMMAND_LIMIT`.
pub fn bound_commands(commands: Vec<String>) -> Vec<String> {
    let mut seen = rapidhash::RapidHashSet::default();
    let mut newest: Vec<String> = commands
        .into_iter()
        .rev()
        .filter(|command| seen.insert(command.clone()))
        .collect();
    newest.truncate(COMMAND_LIMIT);
    newest.reverse();
    newest
}

impl FileActivity {
    pub fn is_empty(&self) -> bool {
        self.files_read.is_empty() && self.files_modified.is_empty() && self.commands_run.is_empty()
    }

    /// Lean `Compaction.WorkingState.mergeFileActivity`.
    pub fn merge(prior: Self, current: Self) -> Self {
        let mut files_read = prior.files_read;
        files_read.extend(current.files_read);
        super::summary::dedupe_paths(&mut files_read);
        let mut files_modified = prior.files_modified;
        files_modified.extend(current.files_modified);
        super::summary::dedupe_paths(&mut files_modified);
        let mut commands_run = prior.commands_run;
        commands_run.extend(current.commands_run);
        Self {
            files_read,
            files_modified,
            commands_run: bound_commands(commands_run),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ReductionResult {
    pub(super) state: ReductionResultState,
    pub original_token_estimate: usize,
    pub compacted_token_estimate: usize,
    pub files_read: Vec<String>,
    pub files_modified: Vec<String>,
    pub commands_run: Vec<String>,
    /// The checkpoint is the ladder's digest, not a model summary.
    pub digest: bool,
}

#[derive(Debug, Clone)]
pub(super) enum ReductionResultState {
    ProviderViewRepaired { messages: Vec<Message> },
    Decided(ReductionOutcome<Message, String>),
}

impl ReductionResult {
    pub fn provider_messages(&self) -> Result<&[Message], ReductionError> {
        match &self.state {
            ReductionResultState::ProviderViewRepaired { messages } => Ok(messages),
            ReductionResultState::Decided(outcome) => match outcome {
                ReductionOutcome::NotNeeded { messages } => Ok(messages),
                ReductionOutcome::Reduced {
                    retained_suffix, ..
                } => Ok(retained_suffix),
                ReductionOutcome::CannotFit => Err(ReductionError::CannotFit),
            },
        }
    }

    pub fn exact_reduction(&self) -> Option<ExactReduction<'_>> {
        match &self.state {
            ReductionResultState::Decided(ReductionOutcome::Reduced {
                compacted_prefix,
                retained_suffix,
                checkpoint,
            }) => Some(ExactReduction {
                compacted_prefix,
                retained_suffix,
                checkpoint,
            }),
            ReductionResultState::ProviderViewRepaired { .. }
            | ReductionResultState::Decided(
                ReductionOutcome::NotNeeded { .. } | ReductionOutcome::CannotFit,
            ) => None,
        }
    }

    pub fn cannot_fit(&self) -> bool {
        matches!(
            self.state,
            ReductionResultState::Decided(ReductionOutcome::CannotFit)
        )
    }
}

impl ReductionResultState {
    pub(super) fn decided(outcome: ReductionOutcome<Message, String>) -> Self {
        Self::Decided(outcome)
    }

    pub(super) fn provider_view_repaired(messages: Vec<Message>) -> Self {
        Self::ProviderViewRepaired { messages }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ExactReduction<'a> {
    pub compacted_prefix: &'a [Message],
    pub retained_suffix: &'a [Message],
    pub checkpoint: &'a str,
}

impl ExactReduction<'_> {
    pub fn messages_compacted(&self) -> Result<u32, ReductionError> {
        u32::try_from(self.compacted_prefix.len()).map_err(|_| ReductionError::ExactCountOverflow {
            field: "messages_compacted",
            value: self.compacted_prefix.len(),
        })
    }

    pub fn checkpoint_messages(&self) -> Vec<Message> {
        let mut messages = crate::prompt::compaction_summary_message(std::slice::from_ref(
            &self.checkpoint.trim().to_string(),
        ))
        .into_iter()
        .collect::<Vec<_>>();
        messages.extend_from_slice(self.retained_suffix);
        messages
    }
}

#[derive(Debug, Clone)]
pub struct AssociationReduction {
    compacted_prefix: Vec<Message>,
    retained_suffix: Vec<Message>,
    checkpoint: String,
}

impl AssociationReduction {
    pub fn exact(&self) -> ExactReduction<'_> {
        ExactReduction {
            compacted_prefix: &self.compacted_prefix,
            retained_suffix: &self.retained_suffix,
            checkpoint: &self.checkpoint,
        }
    }
}

impl ExactReduction<'_> {
    pub fn over_association_view(
        &self,
        profile: ProviderInputProfile,
        compacted_prefix: Vec<Message>,
        retained_suffix: Vec<Message>,
    ) -> Result<AssociationReduction, CompactionError> {
        self.over_projected_association_view(
            profile,
            compacted_prefix.clone(),
            retained_suffix.clone(),
            compacted_prefix,
            retained_suffix,
        )
    }

    pub fn over_projected_association_view(
        &self,
        profile: ProviderInputProfile,
        projected_prefix: Vec<Message>,
        projected_suffix: Vec<Message>,
        compacted_prefix: Vec<Message>,
        retained_suffix: Vec<Message>,
    ) -> Result<AssociationReduction, CompactionError> {
        if history::normalize_assistant_content_order(profile, projected_prefix)
            != self.compacted_prefix
            || history::normalize_assistant_content_order(profile, projected_suffix)
                != self.retained_suffix
        {
            return Err(CompactionError::AssociationOrder);
        }
        Ok(AssociationReduction {
            compacted_prefix,
            retained_suffix,
            checkpoint: self.checkpoint.to_string(),
        })
    }
}

#[cfg(test)]
mod conformance {
    use super::*;

    #[test]
    fn reduction_engine_outcome_matches_lean() {
        use gents_lean_vocab::families::contract_cases_reduction_engine_outcome as family;

        family::replay(|i| {
            let threshold =
                threshold_decision(i.input_tokens as usize, i.effective_input_budget as usize);
            let threshold_name = match threshold {
                ThresholdDecision::NotNeeded => "not_needed",
                ThresholdDecision::ReduceEligible => "reduce_eligible",
            };
            let decision =
                reduction_decision(threshold, i.can_fit, i.prefix_length as usize, i.checkpoint);
            let decision_name = match &decision {
                ReductionDecision::NotNeeded => "not_needed",
                ReductionDecision::CannotFit => "cannot_fit",
                ReductionDecision::Reduce { .. } => "reduce",
            };
            let mut output = family::ReductionOutput {
                threshold_decision: threshold_name.into(),
                decision: decision_name.into(),
                outcome: String::new(),
                not_needed_messages: Vec::new(),
                compacted_prefix: Vec::new(),
                retained_suffix: Vec::new(),
                outcome_checkpoint: None,
                exact: true,
            };
            match apply_reduction_decision(i.source.clone(), decision) {
                ReductionOutcome::NotNeeded { messages } => {
                    output.outcome = "not_needed".into();
                    output.exact = messages == i.source;
                    output.not_needed_messages = messages;
                }
                ReductionOutcome::CannotFit => {
                    output.outcome = "cannot_fit".into();
                }
                ReductionOutcome::Reduced {
                    compacted_prefix,
                    retained_suffix,
                    checkpoint,
                } => {
                    output.outcome = "reduced".into();
                    output.exact = compacted_prefix
                        .iter()
                        .chain(retained_suffix.iter())
                        .eq(i.source.iter());
                    output.compacted_prefix = compacted_prefix;
                    output.retained_suffix = retained_suffix;
                    output.outcome_checkpoint = Some(checkpoint);
                }
            }
            output
        });
    }

    #[test]
    fn rolling_compaction_commit_matches_lean() {
        use gents_lean_vocab::families::contract_cases_rolling_compaction_commit as family;

        family::replay(|i| {
            let messages: Vec<usize> = i.chunks.iter().map(|c| c.messages as usize).collect();
            let pair_closed: Vec<bool> = i.chunks.iter().map(|c| c.pair_closed).collect();
            let can_dispatch: Vec<bool> = i.chunks.iter().map(|c| c.can_dispatch).collect();
            family::RollingOutput {
                plan_valid: rolling_plan_is_valid(
                    i.target_messages as usize,
                    &messages,
                    &pair_closed,
                    &can_dispatch,
                    i.checkpoint_covered as usize,
                ),
                step_input: rolling_step_input(i.prior_payload, i.next_chunk.clone()),
            }
        });
    }

    #[test]
    fn pre_split_action_matches_lean() {
        gents_lean_vocab::families::compaction_reduction_engine_pre_split_action::replay::<
            PreSplitAction,
            ReductionMode,
        >(|i| pre_split_action(i.reduction_mode));
    }

    #[test]
    fn empty_prefix_fallback_matches_lean() {
        gents_lean_vocab::families::contract_cases_empty_prefix_fallback_cases::replay::<
            EmptyPrefixFallback,
        >(|i| {
            empty_prefix_fallback(i.stripped_tokens as usize, i.original_tokens as usize)
        });
    }

    #[test]
    fn working_state_merge_matches_lean() {
        use gents_lean_vocab::families::contract_cases_working_state_merge_cases as family;

        family::replay(|i| {
            let merged = FileActivity::merge(
                FileActivity {
                    files_read: i.prior.files_read.clone(),
                    files_modified: i.prior.files_modified.clone(),
                    commands_run: i.prior.commands_run.clone(),
                },
                FileActivity {
                    files_read: i.current.files_read.clone(),
                    files_modified: i.current.files_modified.clone(),
                    commands_run: i.current.commands_run.clone(),
                },
            );
            family::FileActivity {
                files_read: merged.files_read,
                files_modified: merged.files_modified,
                commands_run: merged.commands_run,
            }
        });
    }

    #[test]
    fn fixed_input_tokens_matches_lean() {
        gents_lean_vocab::families::contract_cases_fixed_input_tokens_cases::replay(|i| {
            fixed_input_tokens(
                i.total_input_tokens as usize,
                i.compactable_input_tokens as usize,
            ) as u64
        });
    }
}
