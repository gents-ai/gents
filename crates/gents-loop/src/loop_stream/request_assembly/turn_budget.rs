use super::dispatch::TurnContextDecision;
use super::*;
use gents_protocol::error_chain::ErrorChain;

pub(in crate::loop_stream) struct TurnInputs<'a> {
    pub(in crate::loop_stream) tools: &'a [Box<dyn ToolDyn>],
    pub(in crate::loop_stream) config: &'a LoopConfig,
    pub(in crate::loop_stream) turn_index: usize,
}

pub(in crate::loop_stream) struct TurnState<'a> {
    pub(in crate::loop_stream) history: &'a mut Vec<TaggedMessage>,
    pub(in crate::loop_stream) new_messages: &'a mut Vec<TaggedMessage>,
    pub(in crate::loop_stream) replay: &'a mut LoopReplayInput,
    pub(in crate::loop_stream) reduction_chain_keys: &'a mut Vec<String>,
    pub(in crate::loop_stream) active_reduction_keys: &'a mut Vec<String>,
    pub(in crate::loop_stream) uncertain_reduction_keys: &'a mut Vec<String>,
}

pub(in crate::loop_stream) struct RejectedProviderInput {
    pub(in crate::loop_stream) overflow: crate::error::ContextOverflow,
    pub(in crate::loop_stream) input_tokens: usize,
}

/// Lean `Compaction.DurableReduction.defaultPersistRetries`.
pub const COMPACTION_PERSIST_MAX_RETRIES: usize = 2;

/// Lean `Compaction.DurableReduction.CompactionStage`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompactionStage {
    Compactor,
    Persist,
}

/// Lean `Compaction.DurableReduction.CompactionPersistFailure`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompactionPersistFailure {
    TransientUncommitted,
    TransientUnknownOutcome,
    Permanent,
}

/// Lean `Compaction.DurableReduction.CompactionFallbackDecision`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompactionFallbackDecision {
    RetryPersist,
    ContinueUncompacted,
    ContinueUncompactedUncertain,
    FailHard,
}

/// Lean `Compaction.DurableReduction.decideCompactionPersistFallback`.
pub fn decide_compaction_persist_fallback(
    stage: CompactionStage,
    failure: CompactionPersistFailure,
    attempt: usize,
    input_fits_hard_window: bool,
) -> CompactionFallbackDecision {
    match failure {
        CompactionPersistFailure::Permanent => CompactionFallbackDecision::FailHard,
        CompactionPersistFailure::TransientUncommitted => match stage {
            CompactionStage::Persist => {
                if attempt < COMPACTION_PERSIST_MAX_RETRIES {
                    CompactionFallbackDecision::RetryPersist
                } else if input_fits_hard_window {
                    CompactionFallbackDecision::ContinueUncompacted
                } else {
                    CompactionFallbackDecision::FailHard
                }
            }
            CompactionStage::Compactor => {
                if input_fits_hard_window {
                    CompactionFallbackDecision::ContinueUncompacted
                } else {
                    CompactionFallbackDecision::FailHard
                }
            }
        },
        CompactionPersistFailure::TransientUnknownOutcome => match stage {
            CompactionStage::Persist => {
                if attempt < COMPACTION_PERSIST_MAX_RETRIES {
                    CompactionFallbackDecision::RetryPersist
                } else if input_fits_hard_window {
                    CompactionFallbackDecision::ContinueUncompactedUncertain
                } else {
                    CompactionFallbackDecision::FailHard
                }
            }
            CompactionStage::Compactor => {
                if input_fits_hard_window {
                    CompactionFallbackDecision::ContinueUncompacted
                } else {
                    CompactionFallbackDecision::FailHard
                }
            }
        },
    }
}

fn continue_uncompacted(
    fallback: Option<CompletionRequest>,
    turn_index: usize,
    before_tokens: usize,
    attempts: usize,
    error: &TurnCompactionError,
    retained_key: Option<(String, &mut Vec<String>)>,
) -> (CompletionRequest, TurnContextDecision) {
    let fallback = fallback.expect("continueUncompacted requires uncompacted fallback");
    if let Some((key, uncertain_keys)) = retained_key {
        if !uncertain_keys.contains(&key) {
            uncertain_keys.push(key);
        }
    }
    tracing::warn!(
        target: "gents::runtime::agent::loop_stream",
        turn = turn_index,
        attempts,
        before_tokens,
        error = %ErrorChain(error),
        "per-turn compaction hit a transient store error; continuing turn uncompacted within hard window"
    );
    (
        fallback,
        TurnContextDecision {
            reason: ContextCompactionReason::PersistFallback,
            pre_compaction_input_tokens: None,
        },
    )
}

struct ReductionPlan {
    admission: crate::compaction::ReductionAdmission,
    provider_budget: usize,
    pre_compaction_tokens: usize,
    uncompacted_fallback: Option<CompletionRequest>,
}

pub(in crate::loop_stream) async fn build_budgeted_request(
    turn: &TurnInputs<'_>,
    state: &mut TurnState<'_>,
) -> Result<(CompletionRequest, TurnContextDecision), crate::error::LoopStreamError> {
    let TurnInputs { tools, config, .. } = *turn;
    let request = assemble_provider_request(
        state.history,
        state.new_messages,
        tools,
        config,
        state.replay,
    )
    .await?;
    let projection =
        completion_request_input_components(&request, config.provider_input_counter.as_ref())?;
    let before_tokens = projection.estimated_input_tokens;

    if config.turn_compactor.is_none() {
        return Ok((
            request,
            TurnContextDecision {
                reason: ContextCompactionReason::CompactorUnavailable,
                pre_compaction_input_tokens: None,
            },
        ));
    }
    let provider_budget = crate::provider_input::budget::compaction_input_budget(
        config.context_window,
        config.compaction_threshold,
        crate::provider_input::budget::configured_output_ceiling(config.max_tokens),
    );
    let context = config.context_calibration.context(before_tokens);
    let Some(admission) =
        crate::compaction::ReductionAdmission::for_context(context, provider_budget)
    else {
        return Ok((
            request,
            TurnContextDecision {
                reason: ContextCompactionReason::BelowThreshold,
                pre_compaction_input_tokens: None,
            },
        ));
    };
    let uncompacted_fallback = ensure_context_can_dispatch(&request, config, before_tokens)
        .is_ok()
        .then_some(request);
    reduce_and_rebuild(
        turn,
        state,
        ReductionPlan {
            admission,
            provider_budget,
            pre_compaction_tokens: context.tokens,
            uncompacted_fallback,
        },
    )
    .await
}

/// Rebuild the turn's request after the provider rejected it as over its
/// context window. The rejected request's provider/estimate ratio becomes the
/// session's calibration, and the budget is the provider's limit
/// (`overflow.limit`, else the configured window) less the output reserve, in
/// this estimator's units at that ratio, so the reduced request is measured
/// against what the provider will count.
pub(in crate::loop_stream) async fn rebuild_after_provider_overflow(
    turn: &TurnInputs<'_>,
    state: &mut TurnState<'_>,
    rejected: RejectedProviderInput,
) -> Result<(CompletionRequest, TurnContextDecision), crate::error::LoopStreamError> {
    let TurnInputs {
        tools,
        config,
        turn_index,
    } = *turn;
    let RejectedProviderInput {
        overflow,
        input_tokens: rejected_input_tokens,
    } = rejected;
    use crate::provider_input::budget;
    let provider_limit = overflow
        .limit
        .and_then(|limit| usize::try_from(limit).ok())
        .map_or(config.context_window, |limit| {
            limit.min(config.context_window)
        });
    let observed_input_tokens = overflow.input_tokens.map_or_else(
        || {
            u64::try_from(provider_limit)
                .unwrap_or(u64::MAX)
                .saturating_add(1)
        },
        u64::from,
    );
    config
        .context_calibration
        .observe(observed_input_tokens, rejected_input_tokens);
    let ratio = config.context_calibration.ratio_basis_points();
    let provider_budget = budget::compaction_input_budget(
        provider_limit,
        config.compaction_threshold,
        budget::configured_output_ceiling(config.max_tokens),
    );
    let estimator_budget = config.context_calibration.estimator_budget(provider_budget);
    let request = assemble_provider_request(
        state.history,
        state.new_messages,
        tools,
        config,
        state.replay,
    )
    .await?;
    let before_tokens =
        completion_request_input_components(&request, config.provider_input_counter.as_ref())?
            .estimated_input_tokens;
    tracing::warn!(
        target: "gents::runtime::agent::loop_stream",
        turn = turn_index,
        provider_limit,
        observed_input_tokens,
        rejected_input_tokens,
        ratio_basis_points = ratio,
        provider_budget,
        estimator_budget,
        "provider rejected the request as over its context window; compacting once"
    );
    reduce_and_rebuild(
        turn,
        state,
        ReductionPlan {
            admission: crate::compaction::ReductionAdmission::required(
                before_tokens,
                estimator_budget,
            ),
            provider_budget,
            pre_compaction_tokens: usize::try_from(observed_input_tokens).unwrap_or(usize::MAX),
            uncompacted_fallback: None,
        },
    )
    .await
}

/// Run the turn compactor under `admission` and rebuild the request. The
/// rebuilt request, in provider tokens (calibrated: the anchor describes the
/// unreduced transcript), must fit `provider_budget`, the budget that
/// admitted the reduction. `pre_compaction_tokens` is the unreduced
/// request's size in provider tokens, for the accounting.
///
/// The transcript, replay keys and anchor change only when the rebuilt
/// request fits: a reduction that fails, or cannot fit, leaves the session as
/// it was.
async fn reduce_and_rebuild(
    turn: &TurnInputs<'_>,
    state: &mut TurnState<'_>,
    plan: ReductionPlan,
) -> Result<(CompletionRequest, TurnContextDecision), crate::error::LoopStreamError> {
    let TurnInputs {
        tools,
        config,
        turn_index,
    } = *turn;
    let ReductionPlan {
        admission,
        provider_budget,
        pre_compaction_tokens,
        uncompacted_fallback,
    } = plan;
    let Some(compactor) = config.turn_compactor.as_ref() else {
        return Err(StreamingError::Completion(CompletionError::RequestError(Box::new(
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "provider input must be reduced but this completion loop has no per-turn compactor",
            ),
        )))
        .into());
    };
    let before_tokens = admission.input_tokens();
    let provider_messages = state
        .history
        .iter()
        .chain(state.new_messages.iter())
        .cloned()
        .collect::<Vec<_>>();
    let outcome = match compactor(TurnCompactionRequest {
        messages: provider_messages,
        required: state.replay.required.clone(),
        admission,
        turn_index,
        prior_reduction_keys: state.reduction_chain_keys.clone(),
        uncertain_reduction_keys: state.uncertain_reduction_keys.clone(),
        provider_call: config.provider_call.clone(),
    })
    .await
    {
        Ok(outcome) => outcome,
        Err(error) => {
            if matches!(
                decide_compaction_persist_fallback(
                    CompactionStage::Compactor,
                    error.persist_failure(),
                    0,
                    uncompacted_fallback.is_some(),
                ),
                CompactionFallbackDecision::ContinueUncompacted
                    | CompactionFallbackDecision::ContinueUncompactedUncertain
            ) {
                return Ok(continue_uncompacted(
                    uncompacted_fallback,
                    turn_index,
                    before_tokens,
                    1,
                    &error,
                    None,
                ));
            }
            return Err(turn_compaction_failure(error));
        }
    };
    let (mut compacted, staged, reason) = match outcome {
        TurnCompactionOutcome::ProviderViewRepaired { messages } => (
            messages,
            None,
            ContextCompactionReason::ProviderViewRepaired,
        ),
        TurnCompactionOutcome::Reduced {
            messages,
            reduction_key,
            adopted_reduction_keys,
            commit,
        } => {
            for adopted in adopted_reduction_keys {
                if !state.reduction_chain_keys.contains(&adopted) {
                    state.reduction_chain_keys.push(adopted.clone());
                }
                state.uncertain_reduction_keys.retain(|key| key != &adopted);
            }
            (
                messages,
                Some((reduction_key, commit)),
                ContextCompactionReason::Compacted,
            )
        }
        TurnCompactionOutcome::CannotFit => {
            let mut history = state.history.clone();
            let mut new_messages = state.new_messages.clone();
            let unreduced = assemble_provider_request(
                &mut history,
                &mut new_messages,
                tools,
                config,
                state.replay,
            )
            .await?;
            return Err(exceeds_budget(&unreduced, config, provider_budget)?);
        }
    };
    let compacted_prompt = compacted.pop().ok_or_else(|| {
        StreamingError::Completion(CompletionError::RequestError(Box::new(
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "per-turn provider-input compaction returned no prompt",
            ),
        )))
    })?;
    let mut rebuilt_history = compacted;
    let mut rebuilt_new_messages = vec![compacted_prompt];
    let rebuilt = assemble_provider_request(
        &mut rebuilt_history,
        &mut rebuilt_new_messages,
        tools,
        config,
        state.replay,
    )
    .await?;
    let rebuilt_projection =
        completion_request_input_components(&rebuilt, config.provider_input_counter.as_ref())?;
    let after_tokens = rebuilt_projection.estimated_input_tokens;
    // Provider tokens at the session ratio. Not anchored: the anchor counted
    // the unreduced transcript, which this request no longer extends.
    let after_context_tokens = config.context_calibration.calibrated(after_tokens);
    tracing::info!(
        target: "gents::runtime::agent::loop_stream",
        turn = turn_index,
        before_tokens,
        after_tokens,
        after_context_tokens,
        provider_budget,
        context_window = config.context_window,
        max_output_tokens = config.max_tokens.unwrap_or_default(),
        "compacted provider input before completion dispatch"
    );

    ensure_context_can_dispatch(&rebuilt, config, after_tokens)?;
    if crate::provider_input::budget::threshold_decision(after_context_tokens, provider_budget)
        == crate::provider_input::budget::ThresholdDecision::ReduceEligible
    {
        tracing::warn!(
            estimated_input_tokens = after_tokens,
            after_context_tokens,
            provider_budget,
            "provider input remains over threshold after reduction"
        );
        return Err(exceeds_budget(&rebuilt, config, provider_budget)?);
    }

    let reduction_key = match staged {
        Some((reduction_key, mut commit)) => {
            let mut attempt = 0usize;
            loop {
                match commit.run().await {
                    Ok(()) => break Some(reduction_key),
                    Err(error) => match decide_compaction_persist_fallback(
                        CompactionStage::Persist,
                        error.persist_failure(),
                        attempt,
                        uncompacted_fallback.is_some(),
                    ) {
                        CompactionFallbackDecision::RetryPersist => {
                            tracing::warn!(
                                target: "gents::runtime::agent::loop_stream",
                                turn = turn_index,
                                attempt,
                                max_retries = COMPACTION_PERSIST_MAX_RETRIES,
                                error = %ErrorChain(&error),
                                "per-turn compaction persist hit a transient store error; retrying"
                            );
                            attempt += 1;
                            crate::rt::task::yield_now().await;
                        }
                        CompactionFallbackDecision::ContinueUncompacted => {
                            return Ok(continue_uncompacted(
                                uncompacted_fallback,
                                turn_index,
                                before_tokens,
                                attempt + 1,
                                &error,
                                None,
                            ));
                        }
                        CompactionFallbackDecision::ContinueUncompactedUncertain => {
                            return Ok(continue_uncompacted(
                                uncompacted_fallback,
                                turn_index,
                                before_tokens,
                                attempt + 1,
                                &error,
                                Some((reduction_key, state.uncertain_reduction_keys)),
                            ));
                        }
                        CompactionFallbackDecision::FailHard => {
                            return Err(turn_compaction_failure(error));
                        }
                    },
                }
            }
        }
        None => None,
    };
    *state.history = rebuilt_history;
    *state.new_messages = rebuilt_new_messages;
    super::retain_required(
        &mut state.replay.required,
        state.history.iter().chain(state.new_messages.iter()),
    );
    config.context_calibration.invalidate_anchor();
    if let Some(reduction_key) = reduction_key {
        state.reduction_chain_keys.push(reduction_key.clone());
        state.active_reduction_keys.clear();
        state.active_reduction_keys.push(reduction_key);
    }

    Ok((
        rebuilt,
        TurnContextDecision {
            reason,
            pre_compaction_input_tokens: Some(pre_compaction_tokens),
        },
    ))
}

/// The failure of a request no reduction brings under `budget`: only what
/// cannot be reduced is left, and these are its sizes.
fn exceeds_budget(
    request: &CompletionRequest,
    config: &LoopConfig,
    budget: usize,
) -> Result<crate::error::LoopStreamError, crate::error::LoopStreamError> {
    let projection =
        completion_request_input_components(request, config.provider_input_counter.as_ref())?;
    let calibrated = |tokens| config.context_calibration.calibrated(tokens);
    let system_prompt = match config.preamble.as_deref() {
        Some(preamble) => config
            .provider_input_counter
            .estimate_message_request(&[Message::System {
                content: preamble.to_owned(),
            }])
            .map_err(|error| {
                StreamingError::Completion(CompletionError::RequestError(Box::new(error)))
            })?,
        None => 0,
    };
    let tool_schemas = projection
        .components
        .tool_schemas
        .saturating_add(projection.components.output_schema);
    let prompt = projection
        .estimated_input_tokens
        .saturating_sub(system_prompt)
        .saturating_sub(tool_schemas);
    Ok(
        StreamingError::Completion(CompletionError::RequestError(Box::new(
            crate::compaction::ReductionError::FixedInputExceedsBudget {
                system_prompt: calibrated(system_prompt),
                tool_schemas: calibrated(tool_schemas),
                prompt: calibrated(prompt),
                budget,
            },
        )))
        .into(),
    )
}

fn turn_compaction_failure(
    error: super::super::TurnCompactionError,
) -> crate::error::LoopStreamError {
    if super::super::ProviderConfigurationGuardError::in_chain(&error).is_some() {
        return crate::provider::error::loop_verdict_error(
            crate::error::LoopVerdict::ConfigurationUnavailable,
            format!(
                "per-turn provider-input compaction failed: {}",
                ErrorChain(&error)
            ),
        );
    }
    if matches!(
        error,
        super::super::TurnCompactionError::Compaction(
            crate::compaction::CompactionError::Reduction(
                crate::compaction::ReductionError::CannotFit
            ) | crate::compaction::CompactionError::ReplayCheckpoint(_)
                | crate::compaction::CompactionError::ReplayEvidence(_)
        )
    ) {
        return StreamingError::Completion(CompletionError::RequestError(Box::new(error))).into();
    }
    error.aggregate_token_budget_exhaustion().map_or_else(
        || {
            StreamingError::Completion(CompletionError::ProviderError(format!(
                "per-turn provider-input compaction failed: {}",
                ErrorChain(&error)
            )))
            .into()
        },
        |reason| {
            crate::provider::error::loop_verdict_error(
                crate::error::LoopVerdict::AggregateTokenBudgetExhausted,
                reason,
            )
        },
    )
}

#[cfg(test)]
mod persist_fallback_tests {
    use super::*;
    use crate::loop_stream::contract::TurnCompactor;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    #[test]
    fn compaction_persist_fallback_follows_the_lean_model() {
        gents_lean_vocab::families::contract_cases_compaction_persist_fallback::replay::<
            String,
            String,
            String,
        >(|input| {
            let stage = match input.stage.as_str() {
                "compactor" => CompactionStage::Compactor,
                "persist" => CompactionStage::Persist,
                other => panic!("unknown compaction stage {other}"),
            };
            let failure = match input.failure.as_str() {
                "transient_uncommitted" => CompactionPersistFailure::TransientUncommitted,
                "transient_unknown_outcome" => CompactionPersistFailure::TransientUnknownOutcome,
                "permanent" => CompactionPersistFailure::Permanent,
                other => panic!("unknown compaction persist failure {other}"),
            };
            match decide_compaction_persist_fallback(
                stage,
                failure,
                usize::try_from(input.attempt).unwrap(),
                input.input_fits_hard_window,
            ) {
                CompactionFallbackDecision::RetryPersist => "retry_persist",
                CompactionFallbackDecision::ContinueUncompacted => "continue_uncompacted",
                CompactionFallbackDecision::ContinueUncompactedUncertain => {
                    "continue_uncompacted_uncertain"
                }
                CompactionFallbackDecision::FailHard => "fail_hard",
            }
            .to_owned()
        });
    }

    fn compaction_config(
        context_window: usize,
        compaction_threshold: f64,
        compactor: TurnCompactor,
    ) -> LoopConfig {
        let mut config = crate::test_support::owned_loop::test_loop_config();
        config.context_window = context_window;
        config.compaction_threshold = compaction_threshold;
        config.max_tokens = Some(64);
        config.turn_compactor = Some(compactor);
        config
    }

    fn transient_store_error() -> TurnCompactionError {
        TurnCompactionError::TransientStore(Box::new(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "query execution timed out after 30 seconds",
        )))
    }

    fn transient_unknown_outcome_error() -> TurnCompactionError {
        TurnCompactionError::TransientStoreUnknownOutcome(Box::new(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "embedded transaction commit timed out after 30s",
        )))
    }

    fn permanent_error() -> TurnCompactionError {
        TurnCompactionError::Compactor(Box::new(std::io::Error::other(
            "provider context reduction integrity conflict",
        )))
    }

    #[nuclei::test]
    async fn transient_store_timeout_on_compaction_persist_retries_and_commits() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let attempts_in_commit = Arc::clone(&attempts);
        let compactor: TurnCompactor = Arc::new(move |_| {
            let attempts = Arc::clone(&attempts_in_commit);
            Box::pin(async move {
                Ok(TurnCompactionOutcome::Reduced {
                    messages: vec![
                        TaggedMessage::unassociated(Message::user("summary")),
                        TaggedMessage::unassociated(Message::user("next")),
                    ],
                    reduction_key: "red-retry-ok".to_string(),
                    adopted_reduction_keys: Vec::new(),
                    commit: crate::loop_stream::TurnReductionCommit::new(move || {
                        let attempts = Arc::clone(&attempts);
                        async move {
                            if attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                                Err(transient_store_error())
                            } else {
                                Ok(())
                            }
                        }
                    }),
                })
            })
        });
        let config = compaction_config(512, 0.2, compactor);
        let mut history = vec![TaggedMessage::unassociated(Message::user("x".repeat(600)))];
        let mut new_messages = vec![TaggedMessage::unassociated(Message::user("next"))];
        let mut replay = LoopReplayInput::default();
        let mut chain_keys = Vec::new();
        let mut active_keys = Vec::new();
        let mut uncertain_keys = Vec::new();

        let (_request, decision) = build_budgeted_request(
            &TurnInputs {
                tools: &[],
                config: &config,
                turn_index: 1,
            },
            &mut TurnState {
                history: &mut history,
                new_messages: &mut new_messages,
                replay: &mut replay,
                reduction_chain_keys: &mut chain_keys,
                active_reduction_keys: &mut active_keys,
                uncertain_reduction_keys: &mut uncertain_keys,
            },
        )
        .await
        .expect("transient timeout should succeed on retry");
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        assert_eq!(decision.reason, ContextCompactionReason::Compacted);
        assert_eq!(active_keys, vec!["red-retry-ok".to_string()]);
    }

    #[nuclei::test]
    async fn exhausted_transient_store_timeout_within_hard_window_continues_uncompacted() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let attempts_in_commit = Arc::clone(&attempts);
        let compactor: TurnCompactor = Arc::new(move |_| {
            let attempts = Arc::clone(&attempts_in_commit);
            Box::pin(async move {
                Ok(TurnCompactionOutcome::Reduced {
                    messages: vec![
                        TaggedMessage::unassociated(Message::user("summary")),
                        TaggedMessage::unassociated(Message::user("next")),
                    ],
                    reduction_key: "red-fallback".to_string(),
                    adopted_reduction_keys: Vec::new(),
                    commit: crate::loop_stream::TurnReductionCommit::new(move || {
                        let attempts = Arc::clone(&attempts);
                        async move {
                            attempts.fetch_add(1, Ordering::SeqCst);
                            Err(transient_store_error())
                        }
                    }),
                })
            })
        });
        let config = compaction_config(512, 0.2, compactor);
        let original_history = vec![TaggedMessage::unassociated(Message::user("x".repeat(600)))];
        let original_prompt = vec![TaggedMessage::unassociated(Message::user("next"))];
        let mut history = original_history.clone();
        let mut new_messages = original_prompt.clone();
        let mut replay = LoopReplayInput::default();
        let mut chain_keys = vec!["prior-key".to_string()];
        let mut active_keys = vec!["prior-key".to_string()];
        let mut uncertain_keys = Vec::new();

        let (_request, decision) = build_budgeted_request(
            &TurnInputs {
                tools: &[],
                config: &config,
                turn_index: 1,
            },
            &mut TurnState {
                history: &mut history,
                new_messages: &mut new_messages,
                replay: &mut replay,
                reduction_chain_keys: &mut chain_keys,
                active_reduction_keys: &mut active_keys,
                uncertain_reduction_keys: &mut uncertain_keys,
            },
        )
        .await
        .expect("threshold-triggered compaction within hard window should fall back uncompacted");
        assert_eq!(
            attempts.load(Ordering::SeqCst),
            COMPACTION_PERSIST_MAX_RETRIES + 1
        );
        assert_eq!(decision.reason, ContextCompactionReason::PersistFallback);
        assert_eq!(history.len(), original_history.len());
        assert_eq!(active_keys, vec!["prior-key".to_string()]);
    }

    #[nuclei::test]
    async fn forced_overflow_compaction_fails_hard_when_persist_retries_exhaust() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let attempts_in_commit = Arc::clone(&attempts);
        let compactor: TurnCompactor = Arc::new(move |_| {
            let attempts = Arc::clone(&attempts_in_commit);
            Box::pin(async move {
                Ok(TurnCompactionOutcome::Reduced {
                    messages: vec![
                        TaggedMessage::unassociated(Message::user("summary")),
                        TaggedMessage::unassociated(Message::user("next")),
                    ],
                    reduction_key: "red-overflow".to_string(),
                    adopted_reduction_keys: Vec::new(),
                    commit: crate::loop_stream::TurnReductionCommit::new(move || {
                        let attempts = Arc::clone(&attempts);
                        async move {
                            attempts.fetch_add(1, Ordering::SeqCst);
                            Err(transient_store_error())
                        }
                    }),
                })
            })
        });
        let config = compaction_config(512, 0.8, compactor);
        let mut history = vec![TaggedMessage::unassociated(Message::user("x".repeat(600)))];
        let mut new_messages = vec![TaggedMessage::unassociated(Message::user("next"))];
        let mut replay = LoopReplayInput::default();
        let mut chain_keys = Vec::new();
        let mut active_keys = Vec::new();
        let mut uncertain_keys = Vec::new();

        let error = rebuild_after_provider_overflow(
            &TurnInputs {
                tools: &[],
                config: &config,
                turn_index: 1,
            },
            &mut TurnState {
                history: &mut history,
                new_messages: &mut new_messages,
                replay: &mut replay,
                reduction_chain_keys: &mut chain_keys,
                active_reduction_keys: &mut active_keys,
                uncertain_reduction_keys: &mut uncertain_keys,
            },
            RejectedProviderInput {
                overflow: crate::error::ContextOverflow {
                    input_tokens: Some(600),
                    limit: Some(512),
                },
                input_tokens: 200,
            },
        )
        .await
        .expect_err("forced overflow compaction must fail hard when retries exhaust");
        assert_eq!(
            attempts.load(Ordering::SeqCst),
            COMPACTION_PERSIST_MAX_RETRIES + 1
        );
        assert!(error.to_string().contains("timed out"), "{error}");
    }

    #[nuclei::test]
    async fn permanent_compaction_persist_error_fails_hard_without_retrying() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let attempts_in_commit = Arc::clone(&attempts);
        let compactor: TurnCompactor = Arc::new(move |_| {
            let attempts = Arc::clone(&attempts_in_commit);
            Box::pin(async move {
                Ok(TurnCompactionOutcome::Reduced {
                    messages: vec![
                        TaggedMessage::unassociated(Message::user("summary")),
                        TaggedMessage::unassociated(Message::user("next")),
                    ],
                    reduction_key: "red-perm".to_string(),
                    adopted_reduction_keys: Vec::new(),
                    commit: crate::loop_stream::TurnReductionCommit::new(move || {
                        let attempts = Arc::clone(&attempts);
                        async move {
                            attempts.fetch_add(1, Ordering::SeqCst);
                            Err(permanent_error())
                        }
                    }),
                })
            })
        });
        let config = compaction_config(512, 0.2, compactor);
        let mut history = vec![TaggedMessage::unassociated(Message::user("x".repeat(600)))];
        let mut new_messages = vec![TaggedMessage::unassociated(Message::user("next"))];
        let mut replay = LoopReplayInput::default();
        let mut chain_keys = Vec::new();
        let mut active_keys = Vec::new();
        let mut uncertain_keys = Vec::new();

        let error = build_budgeted_request(
            &TurnInputs {
                tools: &[],
                config: &config,
                turn_index: 1,
            },
            &mut TurnState {
                history: &mut history,
                new_messages: &mut new_messages,
                replay: &mut replay,
                reduction_chain_keys: &mut chain_keys,
                active_reduction_keys: &mut active_keys,
                uncertain_reduction_keys: &mut uncertain_keys,
            },
        )
        .await
        .expect_err("permanent persist error must fail hard immediately");
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        assert!(error.to_string().contains("integrity conflict"), "{error}");
    }

    #[nuclei::test]
    async fn unknown_outcome_persist_fallback_retains_key_and_adopts_on_next_compaction() {
        let turn_seen = Arc::new(std::sync::Mutex::new(Vec::<Vec<String>>::new()));
        let turn_seen_in_compactor = Arc::clone(&turn_seen);
        let compactor: TurnCompactor = Arc::new(move |request| {
            let turn_seen = Arc::clone(&turn_seen_in_compactor);
            Box::pin(async move {
                turn_seen
                    .lock()
                    .unwrap()
                    .push(request.uncertain_reduction_keys.clone());
                if request.turn_index == 1 {
                    Ok(TurnCompactionOutcome::Reduced {
                        messages: vec![
                            TaggedMessage::unassociated(Message::user("summary-1")),
                            TaggedMessage::unassociated(Message::user("next")),
                        ],
                        reduction_key: "red-uncertain-1".to_string(),
                        adopted_reduction_keys: Vec::new(),
                        commit: crate::loop_stream::TurnReductionCommit::new(|| async {
                            Err(transient_unknown_outcome_error())
                        }),
                    })
                } else {
                    Ok(TurnCompactionOutcome::Reduced {
                        messages: vec![
                            TaggedMessage::unassociated(Message::user("summary-2")),
                            TaggedMessage::unassociated(Message::user("next")),
                        ],
                        reduction_key: "red-2".to_string(),
                        adopted_reduction_keys: request.uncertain_reduction_keys,
                        commit: crate::loop_stream::TurnReductionCommit::new(|| async { Ok(()) }),
                    })
                }
            })
        });
        let config = compaction_config(512, 0.2, compactor);
        let mut history = vec![TaggedMessage::unassociated(Message::user("x".repeat(600)))];
        let mut new_messages = vec![TaggedMessage::unassociated(Message::user("next"))];
        let mut replay = LoopReplayInput::default();
        let mut chain_keys = Vec::new();
        let mut active_keys = Vec::new();
        let mut uncertain_keys = Vec::new();

        let (_, first_decision) = build_budgeted_request(
            &TurnInputs {
                tools: &[],
                config: &config,
                turn_index: 1,
            },
            &mut TurnState {
                history: &mut history,
                new_messages: &mut new_messages,
                replay: &mut replay,
                reduction_chain_keys: &mut chain_keys,
                active_reduction_keys: &mut active_keys,
                uncertain_reduction_keys: &mut uncertain_keys,
            },
        )
        .await
        .expect("unknown-outcome commit within hard window continues uncompacted");
        assert_eq!(
            first_decision.reason,
            ContextCompactionReason::PersistFallback
        );
        assert_eq!(uncertain_keys, vec!["red-uncertain-1".to_string()]);
        assert!(chain_keys.is_empty());

        let (_, second_decision) = build_budgeted_request(
            &TurnInputs {
                tools: &[],
                config: &config,
                turn_index: 2,
            },
            &mut TurnState {
                history: &mut history,
                new_messages: &mut new_messages,
                replay: &mut replay,
                reduction_chain_keys: &mut chain_keys,
                active_reduction_keys: &mut active_keys,
                uncertain_reduction_keys: &mut uncertain_keys,
            },
        )
        .await
        .expect("second compaction adopts the landed uncertain key and commits");
        assert_eq!(second_decision.reason, ContextCompactionReason::Compacted);
        assert_eq!(
            *turn_seen.lock().unwrap(),
            vec![Vec::<String>::new(), vec!["red-uncertain-1".to_string()]]
        );
        assert_eq!(
            chain_keys,
            vec!["red-uncertain-1".to_string(), "red-2".to_string()]
        );
        assert!(uncertain_keys.is_empty());
    }
}
