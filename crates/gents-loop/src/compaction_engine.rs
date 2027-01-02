use std::sync::Arc;

use futures::future::BoxFuture;
use gents_protocol::error_chain::ErrorChain;
use gents_protocol::message::Message;

use super::history::{self, extract_file_activity, split_messages_for_summary_with_counter};
use super::ladder::{
    choose_reduction, cut_instruction_ladder, detail_ladder, Detail, Digest, LadderChoice,
    Restated, LATEST_RESULT_CAPS,
};
use super::reduction::ReductionResultState;
use super::rolling::{
    deadline_elapsed, largest_fitting_summary_chunk, summarize_checkpoint, summary_chunk,
    RollingSummaryWindow, SummaryChunkPrep,
};
use super::summary::{compaction_prompt, format_summary, ContinuationCheckpoint};
use super::{
    apply_reduction_decision, bounded_summary, empty_prefix_fallback, fixed_input_tokens,
    merge_optional_params, pre_split_action, provider_view, rolling_plan_is_valid,
    rolling_step_input, sanitize_history_for_provider, CompactionError, EmptyPrefixFallback,
    FileActivity, PreSplitAction, ReductionAdmission, ReductionError, ReductionOptions,
    ReductionOutcome, ReductionResult, Result, MAX_CLAUDE_GUIDED_SUMMARY_RETRIES,
    MAX_COMPACTION_SUMMARY_FILE_LIST_MAX, MAX_COMPACTION_SUMMARY_MAX_OUTPUT_TOKENS,
};
use crate::provider::model::DynProviderModel;
use crate::provider_input::budget::{
    checkpoint_reserve, compaction_retention_target, configured_output_ceiling,
    kept_messages_room as kept_messages_room_budget, summary_output_ceiling,
};

pub trait ReductionEngine: Send + Sync {
    /// The retained tail's budget for reducing `messages` under `admission`
    /// with `options` against `context_window`, the same arguments `reduce`
    /// gets: the recovery band less the fixed layers and the checkpoint's
    /// reserve.
    fn retention_target(
        &self,
        configured_keep_recent: usize,
        messages: &[Message],
        admission: ReductionAdmission,
        options: &ReductionOptions,
        context_window: usize,
    ) -> Result<usize>;
    fn message_tokens(&self, message: &Message) -> Result<usize>;
    fn kept_messages_room(
        &self,
        compactable: &[Message],
        retained: &[Message],
        admission: ReductionAdmission,
        options: &ReductionOptions,
        context_window: usize,
    ) -> Result<usize>;
    /// `admission` counted `measured`; this is the admission of the same
    /// request with `view` in its place, as `reduce` will get it.
    fn admission_for_view(
        &self,
        admission: ReductionAdmission,
        measured: &[Message],
        view: &[Message],
    ) -> Result<ReductionAdmission>;
    fn reduce<'a>(
        &'a self,
        messages: Vec<Message>,
        context_window: usize,
        options: &'a ReductionOptions,
        admission: ReductionAdmission,
    ) -> BoxFuture<'a, Result<ReductionResult>>;
}

#[derive(Clone)]
pub struct ProviderReductionEngine {
    model: Arc<dyn DynProviderModel>,
    config: crate::loop_stream::LoopConfig,
    source_input_counter: Option<Arc<crate::provider_input::ProviderInputCounter>>,
    summary_output_limit: Option<usize>,
    now: Arc<dyn Fn() -> chrono::DateTime<chrono::Utc> + Send + Sync>,
}

impl ProviderReductionEngine {
    pub fn new(
        model: Arc<dyn DynProviderModel>,
        mut config: crate::loop_stream::LoopConfig,
    ) -> Self {
        config.retry_policy = crate::completion_retry::CompletionRetryPolicy {
            max_rate_limit_wait: config.retry_policy.max_rate_limit_wait,
            ..crate::completion_retry::CompletionRetryPolicy::internal_immediate()
        };
        Self {
            model,
            source_input_counter: None,
            summary_output_limit: None,
            config,
            now: Arc::new(chrono::Utc::now),
        }
    }

    pub fn with_summary_output_limit(mut self, limit: usize) -> Self {
        self.summary_output_limit = Some(limit);
        self
    }

    pub fn with_source_input_counter(
        mut self,
        counter: Arc<crate::provider_input::ProviderInputCounter>,
    ) -> Self {
        self.source_input_counter = Some(counter);
        self
    }

    pub fn with_now(
        mut self,
        now: Arc<dyn Fn() -> chrono::DateTime<chrono::Utc> + Send + Sync>,
    ) -> Self {
        self.now = now;
        self
    }

    /// The sooner of the request's deadline and the engine's.
    fn deadline(&self, options: &ReductionOptions) -> Option<chrono::DateTime<chrono::Utc>> {
        match (options.deadline, self.config.deadline) {
            (Some(from_options), Some(from_config)) => Some(from_options.min(from_config)),
            (from_options, from_config) => from_options.or(from_config),
        }
    }

    /// The counter of the model whose history is reduced.
    fn source_counter(&self) -> &crate::provider_input::ProviderInputCounter {
        self.source_input_counter
            .as_deref()
            .unwrap_or(&self.config.provider_input_counter)
    }

    /// The context window summary requests are sized against: this engine's
    /// own when it summarizes with another model, else the source's.
    fn summary_context_window(&self, source_context_window: usize) -> usize {
        if self.source_input_counter.is_some() {
            self.config.context_window
        } else {
            source_context_window
        }
    }

    /// The `max_tokens` each summary call of a reduction gets.
    fn summary_max_output_tokens(
        &self,
        options: &ReductionOptions,
        summary_context_window: usize,
    ) -> usize {
        summary_output_ceiling(
            options
                .summary_max_output_tokens
                .clamp(1, MAX_COMPACTION_SUMMARY_MAX_OUTPUT_TOKENS)
                .min(self.summary_output_limit.unwrap_or(usize::MAX)),
            summary_context_window,
        )
    }

    /// The checkpoint's reserve is the summary call's output cap, in output
    /// tokens. Counted as estimator units it is conservative: replayed as
    /// input, a summary of that many provider tokens estimates at most that
    /// many (the ratio is at least one).
    pub fn retention_target(
        &self,
        configured_keep_recent: usize,
        compactable_messages: &[Message],
        admission: ReductionAdmission,
        options: &ReductionOptions,
        context_window: usize,
    ) -> Result<usize, CompactionError> {
        let compactable_input_tokens = self
            .source_counter()
            .estimate_message_request(compactable_messages)
            .map_err(CompactionError::ProjectCompactable)?;
        let fixed_input = fixed_input_tokens(admission.input_tokens(), compactable_input_tokens);
        Ok(compaction_retention_target(
            configured_keep_recent,
            admission.effective_input_budget(),
            fixed_input,
            checkpoint_reserve(
                self.summary_max_output_tokens(
                    options,
                    self.summary_context_window(context_window),
                ),
                options.kept_reserve_tokens,
            ),
        ))
    }

    /// Whether this engine's summary requests are counted by the same
    /// estimator and model as the history it reduces.
    fn summarizes_with_source_model(&self) -> bool {
        self.source_input_counter.as_ref().is_none_or(|source| {
            source.profile() == self.config.provider_input_counter.profile()
                && source.model() == self.config.provider_input_counter.model()
        })
    }
}

impl ReductionEngine for ProviderReductionEngine {
    fn retention_target(
        &self,
        configured: usize,
        messages: &[Message],
        admission: ReductionAdmission,
        options: &ReductionOptions,
        context_window: usize,
    ) -> Result<usize> {
        Self::retention_target(
            self,
            configured,
            messages,
            admission,
            options,
            context_window,
        )
    }

    fn message_tokens(&self, message: &Message) -> Result<usize> {
        self.source_counter()
            .estimate_message_request(std::slice::from_ref(message))
            .map_err(CompactionError::ProjectCompactable)
    }

    fn kept_messages_room(
        &self,
        compactable: &[Message],
        retained: &[Message],
        admission: ReductionAdmission,
        options: &ReductionOptions,
        context_window: usize,
    ) -> Result<usize> {
        let counter = self.source_counter();
        let compactable_tokens = counter
            .estimate_message_request(compactable)
            .map_err(CompactionError::ProjectCompactable)?;
        let retained_tokens = if retained.is_empty() {
            0
        } else {
            counter
                .estimate_message_request(retained)
                .map_err(CompactionError::ProjectCompactable)?
        };
        Ok(kept_messages_room_budget(
            admission.effective_input_budget(),
            fixed_input_tokens(admission.input_tokens(), compactable_tokens),
            self.summary_max_output_tokens(options, self.summary_context_window(context_window)),
            retained_tokens,
        ))
    }

    fn admission_for_view(
        &self,
        admission: ReductionAdmission,
        measured: &[Message],
        view: &[Message],
    ) -> Result<ReductionAdmission> {
        let estimate = |messages| {
            self.source_counter()
                .estimate_message_request(messages)
                .map_err(CompactionError::ProjectCompactable)
        };
        Ok(admission.without_input(estimate(measured)?.saturating_sub(estimate(view)?)))
    }

    fn reduce<'a>(
        &'a self,
        messages: Vec<Message>,
        source_context_window: usize,
        options: &'a ReductionOptions,
        admission: ReductionAdmission,
    ) -> BoxFuture<'a, Result<ReductionResult>> {
        Box::pin(self.reduce_to_fit(messages, source_context_window, options, admission))
    }
}

impl ProviderReductionEngine {
    /// The reduction built on the model's summary alone, which `reduce` falls
    /// back from. It fails when the summary call fails.
    pub fn reduce_by_summary<'a>(
        &'a self,
        messages: Vec<Message>,
        source_context_window: usize,
        options: &'a ReductionOptions,
        admission: ReductionAdmission,
    ) -> BoxFuture<'a, Result<ReductionResult>> {
        Box::pin(async move {
            let counter = self.source_counter();
            let context_window = self.summary_context_window(source_context_window);
            let original_token_estimate = counter
                .estimate_message_request(&messages)
                .map_err(CompactionError::ProjectOriginal)?;

            if matches!(pre_split_action(options.mode), PreSplitAction::StripAll) {
                let (stripped_messages, stripped_activity, _) =
                    provider_view(counter.profile(), messages);
                let stripped_token_estimate = counter
                    .estimate_message_request(&stripped_messages)
                    .map_err(CompactionError::ProjectNormalized)?;
                let FileActivity {
                    files_read,
                    files_modified,
                    commands_run,
                } = FileActivity::merge(options.prior_file_activity.clone(), stripped_activity);
                return Ok(ReductionResult {
                    state: ReductionResultState::provider_view_repaired(stripped_messages),
                    original_token_estimate,
                    compacted_token_estimate: stripped_token_estimate,
                    files_read,
                    files_modified,
                    commands_run,
                    digest: false,
                });
            }

            let prepared_messages = sanitize_history_for_provider(counter.profile(), messages);

            let (old_messages, recent_messages) = if options.close_loop {
                let split = history::closed_loop_split(&prepared_messages)
                    .ok_or(ReductionError::CannotFit)?;
                let (old, recent) = prepared_messages.split_at(split);
                (old.to_vec(), recent.to_vec())
            } else {
                split_messages_for_summary_with_counter(
                    prepared_messages.clone(),
                    options.keep_recent_tokens,
                    &options.unsplittable,
                    counter,
                )?
            };
            if old_messages.is_empty() {
                let (stripped_messages, stripped_activity, _) =
                    provider_view(counter.profile(), prepared_messages);
                let stripped_token_estimate = counter
                    .estimate_message_request(&stripped_messages)
                    .map_err(CompactionError::ProjectNormalized)?;
                let state =
                    match empty_prefix_fallback(stripped_token_estimate, original_token_estimate) {
                        EmptyPrefixFallback::RepairedByStripping => {
                            ReductionResultState::provider_view_repaired(stripped_messages)
                        }
                        EmptyPrefixFallback::CannotFit => {
                            ReductionResultState::decided(apply_reduction_decision(
                                stripped_messages,
                                admission.decision(false, 0, String::new()),
                            ))
                        }
                    };
                let FileActivity {
                    files_read,
                    files_modified,
                    commands_run,
                } = FileActivity::merge(options.prior_file_activity.clone(), stripped_activity);
                return Ok(ReductionResult {
                    state,
                    original_token_estimate,
                    compacted_token_estimate: stripped_token_estimate,
                    files_read,
                    files_modified,
                    commands_run,
                    digest: false,
                });
            }

            // Treat transcript messages as untrusted; instructions stay in the system layer.
            let mut summary_config = self.config.clone();
            summary_config.context_window = context_window;
            summary_config.preamble = Some(compaction_prompt().to_string());
            summary_config.context_message = None;
            summary_config.tool_choice = None;
            // The summarizer never compacts. A provider overflow of a summary
            // request ends this reduction instead of re-entering the
            // compactor, so the forced overflow reduction cannot recurse.
            summary_config.turn_compactor = None;
            // Summary chunks are sized against the provider's count: the
            // session's ratio when the summarizer is the session's model, else
            // this engine's own. Never an anchor: a summary chunk is not a
            // continuation of the anchored call, and the copy keeps summary
            // usage out of the session's and the engine's calibration.
            summary_config.context_calibration = options
                .context_calibration
                .as_ref()
                .filter(|_| self.summarizes_with_source_model())
                .unwrap_or(&self.config.context_calibration)
                .ratio_only();
            summary_config.replay = crate::loop_stream::LoopReplayInput::default();
            summary_config.max_turns = 1;
            let summary_max_output_tokens = self.summary_max_output_tokens(options, context_window);
            summary_config.max_tokens = Some(summary_max_output_tokens as u64);
            summary_config.aggregate_token_budget = options.aggregate_token_budget.clone();
            summary_config.provider_call = options.provider_call.clone();
            if let Some(guard) = options.configuration_guard.clone() {
                summary_config.configuration_guard = Some(guard);
            }
            summary_config.additional_params = merge_optional_params(
                merge_optional_params(
                    summary_config.additional_params.take(),
                    options.provider_params.clone(),
                ),
                options
                    .sampling_seed
                    .map(|seed| serde_json::json!({ "seed": seed })),
            );
            summary_config.deadline = self.deadline(options);
            let structured_output = crate::loop_stream::StructuredOutputConfig::with_schema::<
                ContinuationCheckpoint,
            >(super::summary::continuation_checkpoint_schema());
            // Claude decodes against the schema natively; each guided retry
            // resends the whole chunk, so one retry, then the fallback.
            let claude = self.config.provider_input_counter.profile()
                == crate::provider_input::ProviderInputProfile::ClaudeMessages;
            summary_config.structured_output = Some(if claude {
                structured_output.with_max_invalid_retries(MAX_CLAUDE_GUIDED_SUMMARY_RETRIES)
            } else {
                structured_output
            });
            if claude {
                // Every attempt on a chunk, guided or fallback, writes and
                // reads a cache entry at the end of the chunk history, before
                // the final instruction that differs between them.
                let mut params = summary_config
                    .additional_params
                    .take()
                    .filter(serde_json::Value::is_object)
                    .unwrap_or_else(|| serde_json::json!({}));
                params[crate::claude_messages_body::CACHE_PREFIX_BREAKPOINT_PARAM] =
                    serde_json::Value::Bool(true);
                summary_config.additional_params = Some(params);
            }

            let FileActivity {
                files_read,
                files_modified,
                commands_run,
            } = FileActivity::merge(
                options.prior_file_activity.clone(),
                extract_file_activity(&old_messages),
            );
            let mut consumed = 0usize;
            let mut rolling_summary = options.prior_checkpoint.clone();
            let mut chunk_messages = Vec::new();
            let mut chunk_pair_closed = Vec::new();
            let mut chunk_can_dispatch = Vec::new();
            while consumed < old_messages.len() {
                // A prior chunk may have consumed the shared request deadline
                if deadline_elapsed(summary_config.deadline, self.now.as_ref()) {
                    return Err(CompactionError::Reduction(ReductionError::DeadlineElapsed));
                }
                let remaining = &old_messages[consumed..];
                let configured_output = configured_output_ceiling(summary_config.max_tokens);
                let mut max_chunk_messages = remaining.len();
                let mut force_stripped = false;
                let (chunk_len, chunk_input_tokens, checkpoint) = loop {
                    let (chunk_len, chunk_input_tokens, chunk_prep) =
                        largest_fitting_summary_chunk(
                            remaining,
                            max_chunk_messages,
                            rolling_summary.as_deref(),
                            consumed,
                            &RollingSummaryWindow {
                                summary_config: &summary_config,
                                options,
                                context_window,
                            },
                            force_stripped,
                        )
                        .await?;
                    let chunk = summary_chunk(
                        &remaining[..chunk_len],
                        options,
                        summary_config.provider_input_counter.profile(),
                        chunk_prep,
                    );
                    let prior_checkpoint = rolling_summary.as_ref().and_then(|summary| {
                        crate::prompt::compaction_summary_message(std::slice::from_ref(summary))
                    });
                    let prepared_history = rolling_step_input(prior_checkpoint, chunk);
                    match summarize_checkpoint(
                        &self.model,
                        prepared_history,
                        summary_config.clone(),
                        self.now.clone(),
                    )
                    .await
                    {
                        Ok(checkpoint) => break (chunk_len, chunk_input_tokens, checkpoint),
                        // The provider counted the chunk over its limit even
                        // though the calibrated estimate fit: learn its count,
                        // then halve the chunk. Halving strictly shrinks the
                        // cap, so this ends once no pair-safe boundary fits.
                        Err(CompactionError::SummaryContextOverflow {
                            overflow,
                            diagnostic,
                        }) if history::pair_safe_boundaries(remaining)
                            .iter()
                            .any(|boundary| *boundary <= chunk_len / 2) =>
                        {
                            if let Some(observed) = overflow.input_tokens {
                                summary_config.context_calibration.observe(
                                    u64::from(observed),
                                    summary_config
                                        .context_calibration
                                        .estimator_units(chunk_input_tokens),
                                );
                            }
                            tracing::warn!(
                                chunk_start = consumed,
                                chunk_len,
                                chunk_input_tokens,
                                provider_input_tokens = overflow.input_tokens,
                                provider_limit = overflow.limit,
                                error = %diagnostic,
                                "summary chunk overflowed the provider's context window; halving it"
                            );
                            max_chunk_messages = chunk_len / 2;
                        }
                        Err(CompactionError::SummaryContextOverflow {
                            overflow,
                            diagnostic,
                        }) if matches!(chunk_prep, SummaryChunkPrep::Pretruncated)
                            && !history::strip_tool_results(remaining[..chunk_len].to_vec())
                                .2
                                .is_empty() =>
                        {
                            if let Some(observed) = overflow.input_tokens {
                                summary_config.context_calibration.observe(
                                    u64::from(observed),
                                    summary_config
                                        .context_calibration
                                        .estimator_units(chunk_input_tokens),
                                );
                            }
                            tracing::warn!(
                                chunk_start = consumed,
                                chunk_len,
                                chunk_input_tokens,
                                provider_input_tokens = overflow.input_tokens,
                                provider_limit = overflow.limit,
                                error = %diagnostic,
                                "indivisible summary chunk overflowed the provider's context window; retrying with stripped tool results"
                            );
                            max_chunk_messages = chunk_len;
                            force_stripped = true;
                        }
                        Err(error) => return Err(error),
                    }
                };
                let pair_closed = history::pair_safe_boundaries(remaining).contains(&chunk_len);
                consumed = consumed
                    .checked_add(chunk_len)
                    .ok_or(CompactionError::Reduction(
                        ReductionError::ExactCountOverflow {
                            field: "messages_compacted",
                            value: old_messages.len(),
                        },
                    ))?;
                chunk_messages.push(chunk_len);
                chunk_pair_closed.push(pair_closed);
                chunk_can_dispatch.push(crate::provider_input::budget::can_dispatch(
                    chunk_input_tokens,
                    context_window,
                    configured_output,
                ));
                let (step_files_read, step_files_modified, step_commands_run) =
                    if consumed == old_messages.len() {
                        (&files_read[..], &files_modified[..], &commands_run[..])
                    } else {
                        (&[][..], &[][..], &[][..])
                    };
                rolling_summary = Some(bounded_summary(format_summary(
                    &checkpoint,
                    step_files_read,
                    step_files_modified,
                    step_commands_run,
                    options
                        .summary_file_list_max
                        .clamp(1, MAX_COMPACTION_SUMMARY_FILE_LIST_MAX),
                )));
            }

            let mut summary = rolling_summary
                .expect("non-empty old prefix produces a checkpoint")
                .trim()
                .to_string();
            if summary.is_empty() {
                return Err(CompactionError::Reduction(
                    ReductionError::InvalidRollingPlan,
                ));
            }
            if !rolling_plan_is_valid(
                old_messages.len(),
                &chunk_messages,
                &chunk_pair_closed,
                &chunk_can_dispatch,
                consumed,
            ) {
                return Err(CompactionError::Reduction(
                    ReductionError::InvalidRollingPlan,
                ));
            }
            if options.close_loop {
                summary = with_running_request(
                    counter,
                    summary,
                    &old_messages,
                    &recent_messages,
                    options,
                    Room::of(counter, options, admission, original_token_estimate)?,
                )?;
            }
            let compacted_token_estimate =
                checkpoint_estimate(counter, &summary, &recent_messages)?;
            let prefix_len = old_messages.len();
            u32::try_from(prefix_len).map_err(|_| {
                CompactionError::Reduction(ReductionError::ExactCountOverflow {
                    field: "messages_compacted",
                    value: prefix_len,
                })
            })?;
            let outcome = apply_reduction_decision(
                prepared_messages,
                admission.decision(true, prefix_len, summary),
            );
            if matches!(outcome, ReductionOutcome::CannotFit) {
                return Err(CompactionError::Reduction(
                    ReductionError::InvalidRollingPlan,
                ));
            }
            Ok(ReductionResult {
                state: ReductionResultState::decided(outcome),
                original_token_estimate,
                compacted_token_estimate,
                files_read,
                files_modified,
                commands_run,
                digest: false,
            })
        })
    }

    /// The reduction that brings `messages` under `admission`: the model's
    /// summary when there is one and it fits, else the ladder's digest of
    /// everything but the trailing authored messages.
    async fn reduce_to_fit(
        &self,
        messages: Vec<Message>,
        source_context_window: usize,
        options: &ReductionOptions,
        admission: ReductionAdmission,
    ) -> Result<ReductionResult> {
        let counter = self.source_counter();
        let original_token_estimate = counter
            .estimate_message_request(&messages)
            .map_err(CompactionError::ProjectOriginal)?;
        let room = Room::of(counter, options, admission, original_token_estimate)?;
        // Stripping rewrites results a thinking turn was generated after.
        let strips_open_loop = options.close_loop
            && matches!(pre_split_action(options.mode), PreSplitAction::StripAll);
        let summarized = if strips_open_loop || options.skip_summary {
            None
        } else {
            match self
                .reduce_by_summary(messages.clone(), source_context_window, options, admission)
                .await
            {
                Ok(result) if result.cannot_fit() => None,
                Ok(result) => Some(result),
                Err(error)
                    if error.reducible_without_summary()
                        && !deadline_elapsed(self.deadline(options), self.now.as_ref()) =>
                {
                    tracing::warn!(
                        error = %ErrorChain(&error),
                        "no summary of the history; reducing it without one"
                    );
                    None
                }
                Err(error) => return Err(error),
            }
        };
        // A summary that keeps a recent tail gets its headroom from the
        // retention target; one that closes the loop is held to it here.
        let accepted = if options.close_loop {
            room.roomy
        } else {
            room.hard
        };
        let summarized = match summarized {
            Some(result)
                if options.keep_oversized_summary
                    || result.compacted_token_estimate <= accepted =>
            {
                return Ok(result)
            }
            oversized => oversized,
        };
        let summary_size = summarized
            .as_ref()
            .map(|result| result.compacted_token_estimate);

        let mut prepared = sanitize_history_for_provider(counter.profile(), messages);
        let mut chosen = None;
        for split in history::closed_loop_splits(&prepared).into_iter().flatten() {
            let (compacted, retained) = prepared.split_at(split);
            let digest = Digest::of(compacted, options.prior_checkpoint.as_deref());
            let restated = Restated::of(options, retained);
            let rung = |detail: Detail| {
                let text = digest.render(detail, &restated);
                checkpoint_estimate(counter, &text, retained).map(|size| (size, text))
            };
            let mut choice = choose_reduction(
                summary_size,
                room.target,
                room.roomy,
                room.hard,
                detail_ladder(digest.step_count()).map(rung),
            )?;
            if room.exceeded_by(&choice) {
                choice = choose_reduction(
                    summary_size,
                    room.target,
                    room.roomy,
                    room.hard,
                    cut_instruction_ladder().map(rung),
                )?;
            }
            let (size, value) = match choice {
                Some(LadderChoice::Rung { size, value, .. }) => (size, value),
                // No rung leaves headroom either, and the summary fits.
                Some(LadderChoice::Summary) => match summarized {
                    Some(result) => return Ok(result),
                    None => return Err(ReductionError::CannotFit.into()),
                },
                None => return Err(ReductionError::CannotFit.into()),
            };
            chosen = Some((split, size, value));
            if size <= room.hard {
                break;
            }
        }
        let Some((split, size, value)) = chosen else {
            // No call is answered and nothing precedes the prompt.
            return Ok(summarized.unwrap_or_else(|| ReductionResult {
                state: ReductionResultState::decided(apply_reduction_decision(
                    prepared,
                    admission.decision(false, 0, String::new()),
                )),
                original_token_estimate,
                compacted_token_estimate: original_token_estimate,
                files_read: options.prior_file_activity.files_read.clone(),
                files_modified: options.prior_file_activity.files_modified.clone(),
                commands_run: options.prior_file_activity.commands_run.clone(),
                digest: true,
            }));
        };
        let retained = prepared.split_off(split);
        tracing::warn!(
            summary_tokens = summary_size,
            digest_tokens = size,
            room = room.hard,
            "reduced the history to a digest without a model summary"
        );
        let FileActivity {
            files_read,
            files_modified,
            commands_run,
        } = FileActivity::merge(
            options.prior_file_activity.clone(),
            extract_file_activity(&prepared),
        );
        prepared.extend(retained);
        Ok(ReductionResult {
            state: ReductionResultState::decided(apply_reduction_decision(
                prepared,
                admission.decision(true, split, value),
            )),
            original_token_estimate,
            compacted_token_estimate: size,
            files_read,
            files_modified,
            commands_run,
            digest: true,
        })
    }
}

/// The estimate of a request is not exactly the sum of its parts' estimates.
const ESTIMATE_ROUNDING_TOKENS: usize = 8;

/// What the reduced history may measure: the budget, four fifths of it, which
/// leaves the next turns room before another reduction, and the digest's target
/// of half of it, each less the fixed layers.
#[derive(Clone, Copy)]
struct Room {
    target: usize,
    roomy: usize,
    hard: usize,
}

impl Room {
    /// Whether no rung of a ladder fits, so its smallest was chosen.
    fn exceeded_by(&self, choice: &Option<LadderChoice<String>>) -> bool {
        matches!(choice, Some(LadderChoice::Rung { size, .. }) if *size > self.hard)
    }

    /// `history_tokens` measures the messages being reduced. The checkpoint
    /// they follow is replaced along with them, so it is not a fixed layer.
    fn of(
        counter: &crate::provider_input::ProviderInputCounter,
        options: &ReductionOptions,
        admission: ReductionAdmission,
        history_tokens: usize,
    ) -> Result<Self> {
        let replaced = match options.prior_checkpoint.as_deref() {
            Some(checkpoint) => checkpoint_estimate(counter, checkpoint, &[])?,
            None => 0,
        };
        let fixed = fixed_input_tokens(
            admission.input_tokens(),
            history_tokens.saturating_add(replaced),
        )
        .saturating_add(ESTIMATE_ROUNDING_TOKENS);
        let budget = admission.effective_input_budget();
        Ok(Self {
            target: (budget / 2).saturating_sub(fixed),
            roomy: (budget - budget / 5).saturating_sub(fixed),
            hard: budget.saturating_sub(fixed),
        })
    }
}

fn checkpoint_estimate(
    counter: &crate::provider_input::ProviderInputCounter,
    checkpoint: &str,
    retained: &[Message],
) -> Result<usize> {
    let mut messages = crate::prompt::compaction_summary_message(&[checkpoint.to_owned()])
        .into_iter()
        .collect::<Vec<_>>();
    messages.extend_from_slice(retained);
    counter
        .estimate_message_request(&messages)
        .map_err(CompactionError::ProjectFinal)
}

/// The summary of a closed tool loop, followed by the calls that just ran,
/// where the model stands, and the request.
fn with_running_request(
    counter: &crate::provider_input::ProviderInputCounter,
    summary: String,
    compacted: &[Message],
    retained: &[Message],
    options: &ReductionOptions,
    room: Room,
) -> Result<String> {
    let digest = Digest::of(compacted, None);
    let restated = Restated::of(options, retained);
    // The request's own words stay whole. A summary that does not fit with
    // them gives way to a digest, which cuts them only when nothing else can.
    let with = |(listing, context): (Option<usize>, usize)| {
        let text = format!(
            "{summary}\n\n{}",
            restated.sections(
                true,
                listing.and_then(|cap| digest.latest_round(cap)),
                context,
                usize::MAX,
            )
        );
        checkpoint_estimate(counter, &text, retained).map(|size| (size, text))
    };
    let summary_tokens = checkpoint_estimate(counter, &summary, retained)?;
    // The summary covers the latest round, so it stands without its listing.
    let listed = LATEST_RESULT_CAPS
        .into_iter()
        .map(|cap| (Some(cap), cap.saturating_mul(4).max(4_000)));
    let unlisted = [32_000, 4_000, 200, 0]
        .into_iter()
        .map(|context| (None, context));
    let choice = choose_reduction(
        None,
        room.roomy.min(summary_tokens.saturating_add(room.hard / 4)),
        room.roomy,
        room.hard,
        listed.chain(unlisted).map(with),
    )?;
    match choice {
        Some(LadderChoice::Rung { value, .. }) => Ok(value),
        _ => Err(ReductionError::CannotFit.into()),
    }
}
