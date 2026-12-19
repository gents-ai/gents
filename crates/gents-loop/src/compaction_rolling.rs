use std::sync::Arc;

use gents_protocol::error_chain::ErrorChain;
use gents_protocol::message::{Message, ToolResultContent, UserContent};

use super::history::{self, pretruncate_tool_results};
use super::summary::{
    bounded_error_diagnostic, compaction_json_fallback_prompt, compaction_request_prompt,
    parse_fallback_checkpoint, ContinuationCheckpoint,
};
use super::{rolling_step_input, CompactionError, ReductionError, ReductionOptions};
use crate::provider::model::DynProviderModel;
use crate::provider_input::budget::{configured_output_ceiling, rolling_summary_input_budget};
use crate::provider_input::ProviderInputProfile;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SummaryChunkPrep {
    Pretruncated,
    Stripped,
}

pub(super) struct RollingSummaryWindow<'a> {
    pub(super) summary_config: &'a crate::loop_stream::LoopConfig,
    pub(super) options: &'a ReductionOptions,
    pub(super) context_window: usize,
}

/// The longest pair-safe prefix of `remaining`, at most `max_messages` long,
/// whose summary request fits the calibrated input budget. When even the first
/// pair-safe unit exceeds the summary budget with pre-truncated tool results,
/// falls back to stubbing that unit's tool results in the summary copy alone.
pub(super) async fn largest_fitting_summary_chunk(
    remaining: &[Message],
    max_messages: usize,
    prior_summary: Option<&str>,
    absolute_start: usize,
    window: &RollingSummaryWindow<'_>,
    force_stripped: bool,
) -> Result<(usize, usize, SummaryChunkPrep), CompactionError> {
    let RollingSummaryWindow {
        summary_config,
        options,
        context_window,
    } = *window;
    let initial_prep = if force_stripped {
        SummaryChunkPrep::Stripped
    } else {
        SummaryChunkPrep::Pretruncated
    };
    let mut boundaries = history::pair_safe_boundaries(remaining);
    let all_boundaries = boundaries.len();
    boundaries.retain(|boundary| *boundary <= max_messages);
    if boundaries.is_empty() && all_boundaries > 0 {
        boundaries = history::pair_safe_boundaries(remaining);
        boundaries.truncate(1);
    }
    let configured_output = configured_output_ceiling(summary_config.max_tokens);
    let input_budget = rolling_summary_input_budget(context_window, configured_output);
    let Some(&first_boundary) = boundaries.first() else {
        let estimated_input_tokens = summary_candidate_tokens(
            remaining,
            prior_summary,
            summary_config,
            options,
            initial_prep,
        )
        .await?;
        let absolute_end = absolute_start.checked_add(remaining.len()).ok_or(
            ReductionError::ExactCountOverflow {
                field: "indivisible_unit_end",
                value: absolute_start,
            },
        )?;
        return Err(ReductionError::IndivisibleUnitCannotFit {
            start: absolute_start,
            end: absolute_end,
            estimated_input_tokens,
            input_budget,
            reserved_output_tokens: configured_output,
            context_window,
        }
        .into());
    };

    let mut low = 0usize;
    let mut high = boundaries.len();
    let mut best = None;
    while low < high {
        let middle = low + (high - low) / 2;
        let boundary = boundaries[middle];
        let estimate = summary_candidate_tokens(
            &remaining[..boundary],
            prior_summary,
            summary_config,
            options,
            initial_prep,
        )
        .await?;
        if estimate <= input_budget
            && crate::provider_input::budget::can_dispatch(
                estimate,
                context_window,
                configured_output,
            )
        {
            best = Some((boundary, estimate));
            low = middle + 1;
        } else {
            high = middle;
        }
    }

    if let Some((boundary, estimate)) = best {
        return Ok((boundary, estimate, initial_prep));
    }

    if matches!(initial_prep, SummaryChunkPrep::Pretruncated) {
        let stripped_estimate = summary_candidate_tokens(
            &remaining[..first_boundary],
            prior_summary,
            summary_config,
            options,
            SummaryChunkPrep::Stripped,
        )
        .await?;
        if stripped_estimate <= input_budget
            && crate::provider_input::budget::can_dispatch(
                stripped_estimate,
                context_window,
                configured_output,
            )
        {
            return Ok((
                first_boundary,
                stripped_estimate,
                SummaryChunkPrep::Stripped,
            ));
        }
        let absolute_end = absolute_start.checked_add(first_boundary).ok_or(
            ReductionError::ExactCountOverflow {
                field: "indivisible_unit_end",
                value: absolute_start,
            },
        )?;
        return Err(ReductionError::IndivisibleUnitCannotFit {
            start: absolute_start,
            end: absolute_end,
            estimated_input_tokens: stripped_estimate,
            input_budget,
            reserved_output_tokens: configured_output,
            context_window,
        }
        .into());
    }

    let estimated_input_tokens = summary_candidate_tokens(
        &remaining[..first_boundary],
        prior_summary,
        summary_config,
        options,
        initial_prep,
    )
    .await?;
    let absolute_end =
        absolute_start
            .checked_add(first_boundary)
            .ok_or(ReductionError::ExactCountOverflow {
                field: "indivisible_unit_end",
                value: absolute_start,
            })?;
    Err(ReductionError::IndivisibleUnitCannotFit {
        start: absolute_start,
        end: absolute_end,
        estimated_input_tokens,
        input_budget,
        reserved_output_tokens: configured_output,
        context_window,
    }
    .into())
}

/// The messages of `chunk` the summarizer reads.
pub(super) fn summary_chunk(
    chunk: &[Message],
    options: &ReductionOptions,
    summary_profile: ProviderInputProfile,
    prep: SummaryChunkPrep,
) -> Vec<Message> {
    let stored = crate::loop_stream::stored_history(
        crate::loop_stream::HistoryReader::Summarizer,
        chunk.to_vec(),
        crate::loop_stream::is_request_context_message,
        |_| false,
        |_| true,
    );
    let sized = match prep {
        SummaryChunkPrep::Pretruncated => {
            pretruncate_tool_results(stored, options.tool_result_max_chars)
        }
        SummaryChunkPrep::Stripped => history::strip_tool_results(stored).0,
    };
    omit_unsupported_tool_result_images(sized, summary_profile)
}

fn omit_unsupported_tool_result_images(
    messages: Vec<Message>,
    summary_profile: ProviderInputProfile,
) -> Vec<Message> {
    if summary_profile.carries_tool_result_images() {
        return messages;
    }
    messages
        .into_iter()
        .map(|message| match message {
            Message::User { content } => Message::User {
                content: content
                    .into_iter()
                    .map(|item| match item {
                        UserContent::ToolResult(mut tool_result) => {
                            tool_result.content = tool_result
                                .content
                                .into_iter()
                                .map(|part| match part {
                                    ToolResultContent::Image(_) => ToolResultContent::text(
                                        crate::loop_stream::TOOL_RESULT_IMAGE_OMITTED,
                                    ),
                                    other => other,
                                })
                                .collect();
                            UserContent::ToolResult(tool_result)
                        }
                        other => other,
                    })
                    .collect(),
            },
            other => other,
        })
        .collect()
}

async fn summary_candidate_tokens(
    chunk: &[Message],
    prior_summary: Option<&str>,
    summary_config: &crate::loop_stream::LoopConfig,
    options: &ReductionOptions,
    prep: SummaryChunkPrep,
) -> Result<usize, CompactionError> {
    let prepared_chunk = summary_chunk(
        chunk,
        options,
        summary_config.provider_input_counter.profile(),
        prep,
    );
    let prior_checkpoint = prior_summary.and_then(|summary| {
        let summaries = [summary.to_string()];
        crate::prompt::compaction_summary_message(&summaries)
    });
    let history = rolling_step_input(prior_checkpoint, prepared_chunk);
    let request = crate::loop_stream::build_request(
        Message::user(compaction_request_prompt()),
        &history,
        &[],
        &[],
        summary_config,
    )
    .await
    .map_err(crate::provider::error::loop_stream_error)?;
    summary_config
        .provider_input_counter
        .estimate_request(&request)
        .map(|estimate| summary_config.context_calibration.calibrated(estimate))
        .map_err(CompactionError::ProjectSummaryRequest)
}

#[inline(never)]
pub(super) async fn summarize_checkpoint(
    model: &Arc<dyn DynProviderModel>,
    prepared_history: Vec<Message>,
    summary_config: crate::loop_stream::LoopConfig,
    now: Arc<dyn Fn() -> chrono::DateTime<chrono::Utc> + Send + Sync>,
) -> Result<ContinuationCheckpoint, CompactionError> {
    if deadline_elapsed(summary_config.deadline, now.as_ref()) {
        return Err(ReductionError::DeadlineElapsed.into());
    }
    let guided_result = crate::loop_stream::run_loop_to_typed_dyn(
        Arc::clone(model),
        Message::user(compaction_request_prompt()),
        prepared_history.clone(),
        std::sync::Arc::new(Vec::new()),
        summary_config.clone(),
        super::summary::continuation_checkpoint_schema(),
    )
    .await;
    match guided_result {
        Ok(checkpoint) => Ok(checkpoint),
        Err(guided_error)
            if is_guided_output_failure(&guided_error)
                && !deadline_elapsed(summary_config.deadline, now.as_ref()) =>
        {
            tracing::warn!(
                error = %bounded_error_diagnostic(&ErrorChain(&guided_error).to_string()),
                "guided compaction output exhausted recovery; trying one strict non-guided JSON fallback"
            );
            let mut fallback_config = summary_config;
            fallback_config.structured_output = None;
            fallback_config.on_rendered_request =
                Some(crate::rendered_request::scope::arming_sink(
                    crate::rendered_request::CaptureScopeKind::CompactionFallback,
                ));
            fallback_config.retry_policy = crate::completion_retry::CompletionRetryPolicy {
                max_rate_limit_wait: fallback_config.retry_policy.max_rate_limit_wait,
                ..crate::completion_retry::CompletionRetryPolicy::no_retry()
            };
            // The system prefix stays byte-identical to the guided attempts so
            // the provider's prompt cache still covers the chunk; the strict
            // JSON instruction rides in the final user message instead.
            let raw = crate::loop_stream::run_loop_to_text_dyn(
                Arc::clone(model),
                Message::user(format!(
                    "{}\n\n{}",
                    compaction_request_prompt(),
                    compaction_json_fallback_prompt()
                )),
                prepared_history,
                std::sync::Arc::new(Vec::new()),
                fallback_config,
            )
            .await
            .map_err(|fallback_error| {
                if crate::loop_stream::ProviderConfigurationGuardError::in_chain(&fallback_error)
                    .is_some()
                {
                    CompactionError::ConfigurationUnavailable(Box::new(fallback_error))
                } else if fallback_error.aggregate_token_budget_exhaustion().is_some() {
                    CompactionError::FallbackBudgetExhausted(fallback_error)
                } else {
                    CompactionError::FallbackProviderFailure {
                        guided: bounded_error_diagnostic(&ErrorChain(&guided_error).to_string()),
                        fallback: bounded_error_diagnostic(
                            &ErrorChain(&fallback_error).to_string(),
                        ),
                    }
                }
            })?;
            parse_fallback_checkpoint(&raw).map_err(|fallback_error| {
                CompactionError::FallbackProviderFailure {
                    guided: bounded_error_diagnostic(&ErrorChain(&guided_error).to_string()),
                    fallback: bounded_error_diagnostic(&fallback_error),
                }
            })
        }
        Err(error) => {
            if crate::loop_stream::ProviderConfigurationGuardError::in_chain(&error).is_some() {
                return Err(CompactionError::ConfigurationUnavailable(Box::new(error)));
            }
            if error.aggregate_token_budget_exhaustion().is_some() {
                return Err(CompactionError::GuidedBudgetExhausted(error));
            }
            if let Some(crate::error::InferenceError::ContextLengthExceeded {
                input_tokens,
                limit,
                ..
            }) = error
                .loop_stream_error()
                .map(crate::error::LoopStreamError::classify)
            {
                return Err(CompactionError::SummaryContextOverflow {
                    overflow: crate::error::ContextOverflow {
                        input_tokens,
                        limit,
                    },
                    diagnostic: bounded_error_diagnostic(&ErrorChain(&error).to_string()),
                });
            }
            let deadline_context = if deadline_elapsed(summary_config.deadline, now.as_ref()) {
                "compaction deadline elapsed after "
            } else {
                ""
            };
            Err(CompactionError::GuidedProviderFailure {
                deadline_context,
                diagnostic: bounded_error_diagnostic(&ErrorChain(&error).to_string()),
                source: Box::new(error),
            })
        }
    }
}

fn is_guided_output_failure(error: &crate::loop_stream::OneShotError) -> bool {
    matches!(
        error
            .loop_stream_error()
            .and_then(crate::error::LoopStreamError::loop_verdict),
        Some((
            crate::error::LoopVerdict::StructuredOutputInvalid
                | crate::error::LoopVerdict::NoVisibleOutput,
            _
        ))
    )
}

pub(super) fn deadline_elapsed(
    deadline: Option<chrono::DateTime<chrono::Utc>>,
    now: &(dyn Fn() -> chrono::DateTime<chrono::Utc> + Send + Sync),
) -> bool {
    deadline.is_some_and(|deadline| now() >= deadline)
}
