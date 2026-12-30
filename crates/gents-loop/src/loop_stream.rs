use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use serde::de::DeserializeOwned;

use crate::completion_retry::{
    CompletionRetryPolicy, CompletionRetryState, MidStreamDirective, PreStreamDirective,
};
use crate::error::{InferenceError, LoopStreamError};
use crate::provider::completion::CompletionRequest;
use crate::provider::error::{loop_verdict_error, CompletionError, PromptError, StreamingError};
use crate::provider::model::DynProviderModel;
use crate::provider::streaming::{ingested_tool_call, StreamedAssistantContent};
use crate::provider::usage::contract_usage_input_tokens;
use crate::provider::ProviderModel;
use crate::rendered_request::{
    AssemblyBuildPath, AssemblyTrace, ContextAccounting, ContextCompactionReason,
    CONTEXT_ACCOUNTING_VERSION,
};
use crate::{HookAction, ToolCallHookAction};
use async_stream::try_stream;
use futures::{Stream, StreamExt};
use gents_protocol::error_chain::ErrorChain;
use gents_protocol::message::{
    AssistantContent, Message, ToolCall, ToolResult, ToolResultContent, UserContent,
};
use gents_protocol::output::OutputSource;

use crate::tool::ToolDyn;
use crate::ToolChoice;

use crate::output_obligation::OutputObligationCheck;
use crate::provider_audit::ClaudeAuditEvent;
use crate::session_hook::{DynSessionHook, SessionHook};
use crate::stream_processor::{AssistantTurnAccumulator, StreamProcessorError};
use crate::tool_call_lifecycle::runtime::{deadline_remaining, ToolOutcome};
use crate::truncation::{tool_result_truncation_mode, truncate_text, TruncationLimits};

mod aggregate_budget;
mod contract;
mod invalid_tool_progress;
pub(crate) mod json_syntax_heal;
mod one_shot;
mod parallel;
mod provider_idle;
mod repeated_tool_failure;
mod request_assembly;
mod schema_argument_repair;
mod tail_dedup;
mod tool_dispatch;
mod turn_progress;
mod turn_threading;

pub use contract::LoopStopReason;
pub use contract::{
    AdoptedTurnSettings, AuthoredInput, AuthoredInputPublication, EstimateSeedGuard,
    FinishOrIntake, FoldedPrompt, LoopConfig, LoopReplayInput, LoopStreamItem,
    ProviderConfigurationGuard, ProviderConfigurationGuardError, ReboundTools, RenderedRequestSink,
    ReplayEstimateSeed, ReplayEvidenceResolveError, ReplayEvidenceResolver, ReplayEvidenceRow,
    ReplayEvidenceViolation, SteeringSnapshot, StructuredOutputConfig, TaggedMessage,
    ToolRebinding, TurnCompactionError, TurnCompactionOutcome, TurnCompactionRequest,
    TurnReductionCommit, TurnSelectionRefresh,
};
pub use invalid_tool_progress::DEFAULT_MAX_INVALID_TOOL_CALLS;
#[cfg(feature = "schema-gen")]
pub use one_shot::run_loop_to_typed;
pub(crate) use one_shot::run_loop_to_typed_dyn;
pub use one_shot::{
    run_loop_to_text, run_loop_to_text_dyn, AuxiliaryPersistenceFailure, OneShotError,
    OneShotNoVisibleOutput, OneShotProviderFailure,
};
pub use repeated_tool_failure::{
    DEFAULT_REPEATED_TOOL_FAILURE_LIMIT, REPEATED_TOOL_FAILURE_PREFIX, REPEATED_TOOL_SUCCESS_PREFIX,
};
pub use request_assembly::dispatch::{
    clamp_request_output_budget, completion_request_input_components, ensure_context_can_dispatch,
};
pub use request_assembly::plaintext_replay::retain as retain_plaintext_reasoning;
pub use request_assembly::repair::repair_provider_input;
pub use request_assembly::resolve_replay_evidence;
pub use request_assembly::tagged_history::{
    association_reduction, association_reduction_with_time, provider_messages,
    provider_messages_with_time, provider_view_tagged, provider_view_tagged_preserving,
    sanitize_tagged_history, select_tagged_assistant_blocks,
};
pub use request_assembly::{
    assemble_new_messages, is_request_context_message, keeps_stored_context, stored_history,
    HistoryReader,
};
pub use request_assembly::{assemble_provider_request, replay_compaction_prefix_bound};
use tool_dispatch::admit_tool;
pub use tool_dispatch::tool_effect_dispatcher;
pub use tool_dispatch::{child_dispatcher_at, child_envelope, dispatch_tool, foreground_envelope};

use provider_idle::{within_provider_idle, ProviderAttemptFailure};
use request_assembly::dispatch::{context_accounting_for_request, prepare_dispatch_attempt};
use request_assembly::message_values;
use request_assembly::repair::repair_and_rebuild_request;
use request_assembly::tagged_history::dispatched_stubbing;
use request_assembly::turn_budget::{
    build_budgeted_request, rebuild_after_provider_overflow, RejectedProviderInput, TurnInputs,
    TurnState,
};
pub use tool_dispatch::value_to_json_string;
use turn_threading::{bounded_tool_result, close_streaming_turn, tool_result_text, ProviderIds};
pub use turn_threading::{
    replayed_tool_result_text, TOOL_RESULT_IMAGE_NOT_REPLAYED, TOOL_RESULT_IMAGE_OMITTED,
};

pub use aggregate_budget::{
    aggregate_post_charge_action, AggregatePostChargeAction, AggregateTokenCharge,
    AggregateTokenLedger,
};
pub use aggregate_budget::{
    aggregate_token_budget_exhaustion_message, AggregateTokenBudget,
    AGGREGATE_TOKEN_BUDGET_EXHAUSTED_PREFIX,
};

pub const NO_VISIBLE_OUTPUT_PREFIX: &str = "completion produced no visible output: ";

pub const OUTPUT_LIMIT_REMINDER: &str = "Your last reply hit the model's output limit before producing visible output. Write large files in parts or shorten your reasoning before continuing.";

/// Lean `TurnProgress.noProgressLimit` renders this prefix, as the repeated-call
/// owners beside it render theirs.
pub const NO_PROGRESS_PREFIX: &str = "no_progress: ";

/// Lean `TurnProgress.Streak.outOfReads` renders this prefix.
pub const NO_WRITE_PREFIX: &str = "no_write: ";

fn no_progress_reminder() -> String {
    format!(
        "Your last {} turns repeated calls you had already made and changed nothing. If you \
         are waiting on a running process, say what you are waiting for and wait with fewer, \
         longer checks. Otherwise change approach.",
        turn_progress::NO_PROGRESS_LIMIT
    )
}

fn no_write_reminder(limit: Option<usize>) -> String {
    let interval = turn_progress::interval(limit);
    let base = format!(
        "You have made {} tool calls without writing anything. If you already have what you \
         need, write your result now; if you are stuck, say what is blocking you.",
        interval
    );
    match limit {
        Some(n) => format!(
            "{base} This request ends after {} tool calls without a write.",
            2 * n
        ),
        None => base,
    }
}

/// The wrap-up turn's instruction: the run reports what it did, with no tool
/// offered, so its budget's last turn is a reply rather than a failed call.
pub const WRAP_UP_REMINDER: &str = "This request has spent its turn budget. Do not call any tool. \
Report what you did, what you found and what remains undone.";

pub fn is_no_visible_output_failure(error: &LoopStreamError) -> bool {
    matches!(
        error.loop_verdict(),
        Some((crate::error::LoopVerdict::NoVisibleOutput, _))
    )
}

pub fn run_loop_stream<M, H>(
    model: M,
    hook: Option<H>,
    prompt: TaggedMessage,
    history: Vec<TaggedMessage>,
    tools: Arc<Vec<Box<dyn ToolDyn>>>,
    config: LoopConfig,
) -> impl Stream<Item = Result<LoopStreamItem, LoopStreamError>>
where
    M: ProviderModel,
    H: SessionHook + 'static,
{
    run_loop_stream_dyn(Arc::new(model), hook, prompt, history, tools, config)
}

pub fn run_loop_stream_dyn<H>(
    model: Arc<dyn DynProviderModel>,
    hook: Option<H>,
    prompt: TaggedMessage,
    history: Vec<TaggedMessage>,
    tools: Arc<Vec<Box<dyn ToolDyn>>>,
    config: LoopConfig,
) -> impl Stream<Item = Result<LoopStreamItem, LoopStreamError>>
where
    H: SessionHook + 'static,
{
    let hook: Option<Arc<dyn DynSessionHook>> =
        hook.map(|hook| Arc::new(hook) as Arc<dyn DynSessionHook>);
    run_loop_stream_erased(model, hook, prompt, history, tools, config)
}

#[inline(never)]
pub(crate) fn run_loop_stream_erased(
    model: Arc<dyn DynProviderModel>,
    hook: Option<Arc<dyn DynSessionHook>>,
    prompt: TaggedMessage,
    history: Vec<TaggedMessage>,
    tools: Arc<Vec<Box<dyn ToolDyn>>>,
    mut config: LoopConfig,
) -> impl Stream<Item = Result<LoopStreamItem, LoopStreamError>> {
    let (sender, receiver) = crate::rt::sync::mpsc::unbounded_channel();
    if let Some(compactor) = config.turn_compactor.take() {
        config.turn_compactor = Some(Arc::new(move |request| {
            let future = compactor(request);
            let sender = sender.clone();
            Box::pin(async move {
                let (reply, result) = crate::rt::sync::oneshot::channel();
                sender.send(CompactionWork { future, reply }).map_err(|_| {
                    TurnCompactionError::Compactor(Box::new(std::io::Error::new(
                        std::io::ErrorKind::BrokenPipe,
                        "compaction driver closed",
                    )))
                })?;
                result.await.map_err(|_| {
                    TurnCompactionError::Compactor(Box::new(std::io::Error::new(
                        std::io::ErrorKind::BrokenPipe,
                        "compaction reply closed",
                    )))
                })?
            })
        }));
    }
    drive_admissions(
        owned_loop_stream(model, hook, prompt, history, tools, config),
        receiver,
    )
}

struct CompactionWork {
    future: crate::tool::BoxFuture<'static, Result<TurnCompactionOutcome, TurnCompactionError>>,
    reply: crate::rt::sync::oneshot::Sender<Result<TurnCompactionOutcome, TurnCompactionError>>,
}

struct AdmissionWork {
    future: crate::tool::BoxFuture<'static, ToolCallHookAction>,
    reply: crate::rt::sync::oneshot::Sender<ToolCallHookAction>,
}

enum OwnedLoopItem {
    Output(LoopStreamItem),
    Admission(AdmissionWork),
    ProviderWork(crate::tool::BoxFuture<'static, ()>),
    ForegroundWork(crate::tool::BoxFuture<'static, ()>),
}

fn admission_work(
    hook: Arc<dyn DynSessionHook>,
    name: String,
    call_id: Option<String>,
    internal_id: String,
    arguments: String,
    context: crate::tool::ToolCallEnvelope,
) -> (
    AdmissionWork,
    crate::rt::sync::oneshot::Receiver<ToolCallHookAction>,
) {
    let (reply, receiver) = crate::rt::sync::oneshot::channel();
    let future = Box::pin(async move {
        hook.on_tool_call(&name, call_id, &internal_id, &arguments, &context)
            .await
    });
    (AdmissionWork { future, reply }, receiver)
}

fn drive_admissions<S>(
    stream: S,
    mut compactions: crate::rt::sync::mpsc::UnboundedReceiver<CompactionWork>,
) -> impl Stream<Item = Result<LoopStreamItem, LoopStreamError>>
where
    S: Stream<Item = Result<OwnedLoopItem, LoopStreamError>>,
{
    async_stream::stream! {
        futures::pin_mut!(stream);
        let mut resumed = None;
        loop {
            let item = match resumed.take() {
                Some(item) => item,
                None => crate::rt::select! {
                    item = stream.next() => item,
                    Some(work) = compactions.recv() => {
                        // The summarizer runs another owned loop. Poll it after the
                        // outer loop returns, while retaining the caller's task scope.
                        let result = work.future.await;
                        let _ = work.reply.send(result);
                        continue;
                    }
                },
            };
            let Some(item) = item else { break };
            match item {
                Ok(OwnedLoopItem::Output(item)) => yield Ok(item),
                Ok(OwnedLoopItem::Admission(work)) => {
                    let action = work.future.await;
                    // Return control to the owning select at each handoff boundary.
                    crate::rt::task::yield_now().await;
                    if work.reply.send(action).is_err() {
                        yield Err(LoopStreamError::new(
                            crate::error::LoopFailureCause::Tool,
                            std::io::Error::new(std::io::ErrorKind::BrokenPipe, "tool admission reply receiver closed"),
                        ));
                        break;
                    }
                    crate::rt::task::yield_now().await;
                }
                // Admission and transport capture can enter native transactions;
                // poll them outside the owned-loop frame on the calling task.
                Ok(OwnedLoopItem::ProviderWork(work)) => {
                    work.await;
                    // Resume the loop directly: `select!` returns `Pending` on
                    // a spent task budget, which would hold a chunk the
                    // provider already delivered across the consumer's next
                    // select, where an interrupt drops the stream (TLA+
                    // `InterruptPartialOutput`). The loop is waiting on this
                    // work's reply, so it has no compaction queued.
                    resumed = Some(stream.next().await);
                }
                // Foreground execution carries its existing task scopes and
                // is dropped with the owning stream on cancellation.
                Ok(OwnedLoopItem::ForegroundWork(work)) => work.await,
                Err(error) => {
                    yield Err(error);
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod admission_tests;

#[inline(never)]
fn owned_loop_stream(
    model: Arc<dyn DynProviderModel>,
    hook: Option<Arc<dyn DynSessionHook>>,
    prompt: TaggedMessage,
    history: Vec<TaggedMessage>,
    tools: Arc<Vec<Box<dyn ToolDyn>>>,
    config: LoopConfig,
) -> impl Stream<Item = Result<OwnedLoopItem, LoopStreamError>> {
    try_stream! {
        let mut config = config;
        let mut tools = tools;
        if let Some(hook) = &hook { hook.bind_tool_surface(tools.clone()).await; }
        let provider_profile = config.provider_input_counter.profile();
        let routing_affinity = crate::provider_input::routing_affinity::RoutingAffinity::start(
            provider_profile == crate::provider_input::ProviderInputProfile::ChatGptCodexResponses,
            hook.is_some(),
            match hook.as_ref() { Some(hook) => hook.session_id().await, None => None },
        );
        let mut replay = config.replay.clone();
        let mut entry_projection = history;
        entry_projection.push(prompt);
        let mut entry_projection = sanitize_tagged_history(entry_projection)?;
        let prompt = entry_projection.pop().ok_or_else(|| {
            StreamingError::Completion(CompletionError::RequestError(Box::new(
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "provider-bound loop entry has no prompt after sanitization",
                ),
            )))
        })?;
        let history = entry_projection;
        let authored_prompt = prompt.message.clone();
        let mut history: Vec<TaggedMessage> = stored_history(
            HistoryReader::Dispatch,
            history,
            |row| row.is_runtime_context || is_request_context_message(&row.message),
            |row| row.current_request_context,
            |row| row.covered_by_prune_cursor,
        );
        let mut new_messages: Vec<TaggedMessage> =
            assemble_new_messages(config.context_message.clone(), prompt);
        if hook.is_none() {
            new_messages.extend(config.folded_prompts.iter().map(|row| TaggedMessage::unassociated(row.message.clone())));
        }
        let mut invalid_tool_progress =
            invalid_tool_progress::InvalidToolProgress::new(config.max_invalid_tool_calls);
        let mut repeated_tool_failure =
            repeated_tool_failure::RepeatedToolProgress::new(config.repeated_tool_failure_limit);
        let aggregate_token_budget = config.aggregate_token_budget.clone();
        let mut current_turn: usize = config.initial_turn_index;
        let mut turn_progress = turn_progress::TurnProgress::new();
        let mut wrap_up_turn: Option<usize> = None;
        let mut retry = CompletionRetryState::new(config.retry_policy.clone());
        let mut structured_output_retries = 0u32;
        let mut retain_effective_messages_oracle =
            config.context_message.is_some()
                || config.resume_from_history
                || !config.active_reduction_keys.is_empty()
                || provider_profile == crate::provider_input::ProviderInputProfile::ClaudeMessages;
        let mut active_reduction_keys = config.active_reduction_keys.clone();
        let mut reduction_chain_keys = config.reduction_chain_keys.clone();
        let mut reductions_counted = reduction_chain_keys.len();
        let mut uncertain_reduction_keys = Vec::new();

        'turns: loop {
            refresh_turn_selection(&mut config).await?;
            // Lean `CompletionLoop.run` decides the turn's fate in this order: the
            // budget, the wrap-up, then the progress streak. The budget counts
            // dispatches, so a turn past it is the `turnLimit` it is, and the
            // wrap-up spends the budget's *last* turn: gating it on
            // `current_turn >= max_turns` decided it only after the budget was
            // already spent, so the run dispatched `max_turns + 1` provider turns
            // and a request pinned at the ceiling exceeded its budget by one.
            if current_turn >= config.max_turns {
                Err(StreamingError::Prompt(Box::new(PromptError::MaxTurnsError {
                    max_turns: config.max_turns,
                })))?;
            } else if config.summary_at_limit && current_turn + 1 >= config.max_turns {
                // The wrap-up is offered once: a second turn at it is a budget
                // already spent (Lean `wrapUp.isSome`).
                if wrap_up_turn.is_some() {
                    Err(StreamingError::Prompt(Box::new(PromptError::MaxTurnsError {
                        max_turns: config.max_turns,
                    })))?;
                }
                wrap_up_turn = Some(current_turn);
            }
            if config.no_progress_stop && turn_progress.stopped() {
                Err(loop_verdict_error(
                    crate::error::LoopVerdict::NoProgress,
                    format!(
                        "{NO_PROGRESS_PREFIX}{} provider turns in a row made no progress; \
                         limit={}",
                        turn_progress::STOP_LIMIT, turn_progress::STOP_LIMIT
                    ),
                ))?;
            }
            if turn_progress.out_of_reads(config.write_within) {
                let limit = config.write_within.unwrap_or_default();
                Err(loop_verdict_error(
                    crate::error::LoopVerdict::NoWrite,
                    format!(
                        "{NO_WRITE_PREFIX}{} tool calls without a write; limit={}",
                        turn_progress.calls(),
                        2 * limit
                    ),
                ))?;
            }
            let wrap_up = wrap_up_turn.is_some_and(|wrap_up| wrap_up == current_turn);
            if config.no_progress_stop {
                let (reminded, nudged) = turn_progress.take_notices();
                if reminded {
                    new_messages.push(TaggedMessage::unassociated(crate::prompt::system_reminder(
                        &no_progress_reminder(),
                    )));
                }
                if nudged {
                    new_messages.push(TaggedMessage::unassociated(crate::prompt::system_reminder(
                        &no_write_reminder(config.write_within),
                    )));
                }
            }
            current_turn += 1;

            let turn_index = current_turn - 1;
            let include_time = config.provider_input_counter.message_time_mode()
                != gents_protocol::message_time::MessageTimeMode::None;
            if current_turn == 1 && hook.is_some() && turn_index == 0 && !config.resume_from_history {
                let authored = config.authored_input.clone().unwrap_or_else(|| AuthoredInput {
                    context: config.context_message.clone(),
                    prompt: authored_prompt.clone(),
                    folded: config.folded_prompts.clone(),
                });
                let (reply, committed) = crate::rt::sync::oneshot::channel();
                yield OwnedLoopItem::Output(LoopStreamItem::AuthoredInputReady {
                    context: authored.context,
                    prompt: authored.prompt,
                    include_time,
                    folded: authored
                        .folded
                        .into_iter()
                        .map(|folded| (folded.key, folded.message))
                        .collect(),
                    reply,
                });
                let input = receive_publication(committed).await?;
                new_messages.last_mut().expect("publication follows the authored prompt").message_time = input.prompt_time;
                new_messages.extend(input.folded);
            }
            let mut steered_now = false;
            if hook.is_some() {
                let (reply, committed) = crate::rt::sync::oneshot::channel();
                yield OwnedLoopItem::Output(LoopStreamItem::SteeringBoundary { include_time, reply });
                let folded = receive_publication(committed).await?.folded;
                steered_now = !folded.is_empty();
                new_messages.extend(folded);
            }
            let staged = take_rebound_tools(&mut config).await;
            // A toolset staged by an earlier call takes effect here, which is the
            // turn that stages the tools it uses rather than the call that wrote
            // them: `Runtime.TurnProgress` counts that as the turn's commitment.
            let rebound_now = staged.is_some();
            if let Some(rebound) = staged {
                tools = rebound;
                if let Some(hook) = &hook { hook.bind_tool_surface(tools.clone()).await; }
            }
            // The wrap-up turn spends the budget's last turn on a reply rather
            // than a tool call, so the run keeps what it found: no toolset is
            // offered and the model is told to report instead of act.
            if wrap_up {
                new_messages.push(TaggedMessage::unassociated(crate::prompt::system_reminder(
                    WRAP_UP_REMINDER,
                )));
            }
            let no_tools: [Box<dyn ToolDyn>; 0] = [];
            let offered_tools: &[Box<dyn ToolDyn>] = if wrap_up {
                &no_tools
            } else {
                tools.as_slice()
            };
            let preparation_started = std::time::Instant::now();
            let (mut request, turn_context_decision) = build_budgeted_request(
                &TurnInputs {
                    tools: offered_tools,
                    config: &config,
                    turn_index,
                },
                &mut TurnState {
                    history: &mut history,
                    new_messages: &mut new_messages,
                    replay: &mut replay,
                    reduction_chain_keys: &mut reduction_chain_keys,
                    active_reduction_keys: &mut active_reduction_keys,
                    uncertain_reduction_keys: &mut uncertain_reduction_keys,
                },
            )
            .await?;
            if wrap_up {
                request.tools.clear();
                request.tool_choice = Some(ToolChoice::None);
            }
            tracing::info!(
                target: "gents::runtime::agent::loop_stream",
                request_doc_id = replay.request_doc_id.as_deref().unwrap_or_default(),
                turn = turn_index,
                history_count = history.len(),
                new_message_count = new_messages.len(),
                context_window = config.context_window,
                elapsed_ms = preparation_started.elapsed().as_millis() as u64,
                "prepared provider request before completion dispatch"
            );
            let mut compaction_reason = turn_context_decision.reason;
            let mut pre_compaction_input_tokens =
                turn_context_decision.pre_compaction_input_tokens;
            retain_effective_messages_oracle |= matches!(
                compaction_reason,
                ContextCompactionReason::Compacted
                    | ContextCompactionReason::ProviderViewRepaired
            );

            let current_prompt = new_messages
                .last()
                .map(|row| row.message.clone())
                .expect("new_messages always retains at least the initial prompt");
            let prior = message_values(&new_messages[..new_messages.len() - 1]);

            if let Some(hook) = hook.as_ref() {
                let history_snapshot: Vec<Message> =
                    history.iter().map(|row| row.message.clone()).chain(prior.iter().cloned()).collect();
                if let HookAction::Terminate { reason } =
                    hook.on_completion_call_with_context(
                        &current_prompt,
                        &history_snapshot,
                        (current_turn == 1)
                            .then_some(config.context_message.as_ref())
                            .flatten(),
                    ).await
                {
                    Err(StreamingError::Prompt(Box::new(PromptError::PromptCancelled { reason })))?;
                }
            }

            let mut attempt = 0_u32;
            let mut build_path = AssemblyBuildPath::Budgeted;
            // Lean `repairAttempt`: a turn that repaired its input is a turn that
            // moved the request, whichever way the repair turns out.
            let mut turn_repaired = false;
            'attempts: loop {
                let (mut stream, activity, mut audit_receiver, advertised_tools, dispatched_input_tokens) = loop {
                    // Lean offers the wrap-up once and re-reads the budget for
                    // every call: a failed wrap-up attempt is the budget's
                    // `turnLimit`, not another turn's worth of resampling.
                    if wrap_up && attempt > 0 {
                        Err(StreamingError::Prompt(Box::new(PromptError::MaxTurnsError {
                            max_turns: config.max_turns,
                        })))?;
                    }
                    let prepared_dispatch = prepare_dispatch_attempt(
                        &request,
                        &config,
                        aggregate_token_budget.as_ref(),
                    )?;
                    let dispatch_request = prepared_dispatch.request().clone();
                    if let Some(on_rendered_request) = config.on_rendered_request.as_ref() {
                        let mode = config.provider_input_counter.message_time_mode();
                        let effective_messages = history
                            .iter()
                            .chain(new_messages.iter())
                            .map(|row| {
                                crate::provider_input::message_time::project_message(
                                    &row.message,
                                    mode,
                                    row.message_time,
                                )
                            })
                            .collect();
                        let assembly_trace = if retain_effective_messages_oracle {
                            AssemblyTrace::from_effective_messages(build_path, effective_messages)
                        } else {
                            AssemblyTrace::from_reconstructible_messages(
                                build_path,
                                effective_messages,
                            )
                        }
                        .with_reduction_keys(active_reduction_keys.clone())
                        .with_context_accounting(context_accounting_for_request(
                            &prepared_dispatch,
                            &config,
                            turn_index,
                            attempt,
                            compaction_reason,
                            pre_compaction_input_tokens,
                            dispatched_stubbing(history.iter().chain(new_messages.iter())),
                        ));
                        on_rendered_request(
                            &config.provider_call,
                            turn_index,
                            attempt,
                            dispatch_request.clone(),
                            assembly_trace,
                        )
                            .await
                            .map_err(|error| {
                                StreamingError::Completion(CompletionError::ProviderError(format!(
                                    "capturing rendered completion request failed: {}", ErrorChain(&error)
                                )))
                            })?;
                    }
                    let audit_receiver =
                        crate::rendered_request::scope::take_audit_receiver(
                            config.provider_call.capture.as_ref(),
                            turn_index,
                            attempt,
                        );

                    let activity =
                        crate::rendered_request::scope::attempt_activity(
                            config.provider_call.capture.as_ref(),
                            turn_index,
                            attempt,
                        );
                    if let Some(hook) = &hook {
                        hook.observe_provider(crate::session_hook::ProviderObservation::Attempt {
                            turn: turn_index,
                            attempt,
                            activity: activity.clone(),
                        });
                    }
                    let advertised_tools = dispatch_request.tools.clone();
                    let dispatched_input_tokens =
                        prepared_dispatch.projection().estimated_input_tokens;
                    let dispatch_model = model.clone();
                    let dispatch_call = crate::provider_call::ProviderCall {
                        routing_affinity: routing_affinity.clone(),
                        chat_reasoning: config.provider_input_counter.chat_reasoning_field(),
                        ..config.provider_call.clone()
                    };
                    let dispatch_activity = activity.clone();
                    let dispatch_idle_timeout = config.provider_idle_timeout;
                    let (reply, result) = crate::rt::sync::oneshot::channel();
                    yield OwnedLoopItem::ProviderWork(Box::pin(async move {
                        let dispatch =
                            dispatch_model.completion_stream(&dispatch_request, &dispatch_call);
                        let outcome = within_provider_idle(
                            dispatch,
                            dispatch_idle_timeout,
                            dispatch_activity.as_deref(),
                            true,
                        )
                        .await
                        .and_then(|result| result.map_err(ProviderAttemptFailure::Completion));
                        let _ = reply.send(outcome);
                    }));
                    let dispatched = result.await.map_err(|_| {
                        StreamingError::Completion(CompletionError::ProviderError(
                            "provider dispatch handoff closed".to_owned(),
                        ))
                    })?;
                    match dispatched {
                        Ok(stream) => break (
                            stream,
                            activity,
                            audit_receiver,
                            advertised_tools,
                            dispatched_input_tokens,
                        ),
                        Err(failure) => {
                            let failure = retry.read_failure(failure.classify(), Utc::now());
                            let directive =
                                retry.on_pre_stream_failure(&failure, Utc::now(), config.deadline);
                            let backend_unavailable = crate::completion_retry::exhausted_verdict(
                                crate::completion_retry::failure_class(&failure),
                                failure.capture.is_some(),
                            ) == crate::completion_retry::ExhaustedVerdict::BackendUnavailable;
                            let crate::error::ClassifiedFailure {
                                error: classified,
                                text: error_text,
                                report,
                                capture,
                                ..
                            } = failure;
                            match directive {
                                PreStreamDirective::RetryAfter { delay, kind } => {
                                    yield OwnedLoopItem::Output(LoopStreamItem::AttemptFailed {
                                        turn: turn_index,
                                        attempt,
                                        error: classified,
                                        will_retry: true,
                                        backoff: delay,
                                    });
                                    tracing::warn!(
                                        turn = turn_index,
                                        attempt,
                                        kind = ?kind,
                                        delay_ms = delay.as_millis() as u64,
                                        error = %error_text,
                                        "retrying completion after transient failure"
                                    );
                                    if let Some(hook) = &hook {
                                        hook.observe_provider(crate::session_hook::ProviderObservation::Retrying {
                                            turn: turn_index,
                                            attempt,
                                            reason: crate::session_hook::RetryReason::of(
                                                &report,
                                                config.provider_input_counter.model(),
                                            ),
                                        });
                                    }
                                    sleep_retry_delay(delay, config.deadline).await?;
                                    yield OwnedLoopItem::Output(LoopStreamItem::RetryWake);
                                    attempt += 1;
                                }
                                PreStreamDirective::Repair => {
                                    if let Some(hook) = &hook {
                                        hook.observe_provider(crate::session_hook::ProviderObservation::Retrying {
                                            turn: turn_index,
                                            attempt,
                                            reason: None,
                                        });
                                    }
                                    retry.mark_repair_used();
                                    turn_repaired = true;
                                    yield OwnedLoopItem::Output(LoopStreamItem::AttemptFailed {
                                        turn: turn_index,
                                        attempt,
                                        error: classified,
                                        will_retry: true,
                                        backoff: std::time::Duration::ZERO,
                                    });
                                    request = repair_and_rebuild_request(
                                        &mut history,
                                        &mut new_messages,
                                        tools.as_slice(),
                                        &config,
                                    )
                                    .await?;
                                    build_path = AssemblyBuildPath::Repair;
                                    retain_effective_messages_oracle = true;
                                    attempt += 1;
                                }
                                PreStreamDirective::CompactAndRetry { overflow } => {
                                    let planned = plan_overflow_compaction(&config, &mut retry, &classified);
                                    if let (Ok(()), Some(hook)) = (&planned, &hook) {
                                        hook.observe_provider(crate::session_hook::ProviderObservation::Retrying {
                                            turn: turn_index,
                                            attempt,
                                            reason: None,
                                        });
                                    }
                                    yield OwnedLoopItem::Output(LoopStreamItem::AttemptFailed {
                                        turn: turn_index,
                                        attempt,
                                        error: classified,
                                        will_retry: planned.is_ok(),
                                        backoff: std::time::Duration::ZERO,
                                    });
                                    if let Err(terminal_reason) = planned {
                                        Err(StreamingError::Completion(
                                            CompletionError::ProviderError(terminal_reason),
                                        ))?;
                                        unreachable!("Err(..)? above ends the stream");
                                    }
                                    let (rebuilt, decision) = rebuild_after_provider_overflow(
                                        &TurnInputs {
                                            tools: tools.as_slice(),
                                            config: &config,
                                            turn_index,
                                        },
                                        &mut TurnState {
                                            history: &mut history,
                                            new_messages: &mut new_messages,
                                            replay: &mut replay,
                                            reduction_chain_keys: &mut reduction_chain_keys,
                                            active_reduction_keys: &mut active_reduction_keys,
                                            uncertain_reduction_keys: &mut uncertain_reduction_keys,
                                        },
                                        RejectedProviderInput {
                                            overflow,
                                            input_tokens: dispatched_input_tokens,
                                        },
                                    )
                                    .await?;
                                    request = rebuilt;
                                    build_path = AssemblyBuildPath::Budgeted;
                                    compaction_reason = decision.reason;
                                    pre_compaction_input_tokens = decision.pre_compaction_input_tokens;
                                    retain_effective_messages_oracle = true;
                                    attempt += 1;
                                }
                                PreStreamDirective::Fail { reason } => {
                                    let terminal_reason =
                                        terminal_pre_stream_retry_reason(&classified, attempt, reason);
                                    yield OwnedLoopItem::Output(LoopStreamItem::AttemptFailed {
                                        turn: turn_index,
                                        attempt,
                                        error: classified,
                                        will_retry: false,
                                        backoff: std::time::Duration::ZERO,
                                    });
                                    if backend_unavailable {
                                        Err(loop_verdict_error(
                                            crate::error::LoopVerdict::BackendUnavailable,
                                            terminal_reason,
                                        ))?;
                                    } else {
                                        Err(crate::provider::error::terminal_completion_error(
                                            capture,
                                            terminal_reason,
                                        ))?;
                                    }
                                    unreachable!("Err(..)? above ends the stream");
                                }
                            }
                        }
                    }
                };

            let attempt_capture_scope = if let Some(scope) = crate::rendered_request::scope::armed_capture_scope(
                config.provider_call.capture.as_ref(),
                turn_index,
                attempt,
            ) {
                let capture_scope = scope.parse().map_err(|error| {
                    StreamingError::Completion(CompletionError::ProviderError(
                        format!("invalid rendered-request capture scope: {error}"),
                    ))
                })?;
                yield OwnedLoopItem::Output(LoopStreamItem::ProviderAttemptStarted {
                    turn: turn_index,
                    attempt,
                    capture_scope,
                });
                Some(capture_scope)
            } else if hook.is_some() {
                Err(StreamingError::Completion(CompletionError::ProviderError(
                    "provider attempt has no exact rendered-request capture scope".into(),
                )))?;
                unreachable!("missing capture scope ends the stream")
            } else {
                None
            };

            let mut accumulator = AssistantTurnAccumulator::default();
            let mut pending_calls = Vec::new();
            let mut pending_results: Vec<(ToolCall, String, Vec<ToolResultContent>)> = Vec::new();
            let mut pending_tail_meta: Vec<tail_dedup::TailResultMeta> = Vec::new();
            let mut turn_text = String::new();
            let mut saw_stream_item = false;
            let mut saw_final_usage_event = false;
            let mut provider_request_id = None::<String>;
            // The attempt's provider count; it anchors later requests only
            // once the turn is accepted into the transcript.
            let mut completed_anchor = None;
            let mut aggregate_budget_exhausted = false;
            let mut aggregate_usage_failure = None::<String>;

            loop {
                let item = loop {
                    let poll_activity = activity.clone();
                    let poll_receiver = audit_receiver.clone();
                    let poll_idle_timeout = config.provider_idle_timeout;
                    let first_item = !saw_stream_item;
                    let (reply, mut result) = crate::rt::sync::oneshot::channel();
                    yield OwnedLoopItem::ProviderWork(Box::pin(async move {
                        let mut stream = stream;
                        let next = {
                            let next_item = within_provider_idle(
                                stream.next(),
                                poll_idle_timeout,
                                poll_activity.as_deref(),
                                first_item,
                            );
                            let mut next_item = std::pin::pin!(next_item);
                            if let Some(receiver) = poll_receiver.as_ref() {
                                crate::rt::select! {
                                    biased;
                                    audit = crate::provider_audit::recv_one(receiver) => (Some(audit), None),
                                    item = &mut next_item => (None, Some(item)),
                                }
                            } else {
                                (None, Some(next_item.await))
                            }
                        };
                        if let (Some(Ok(Some(Ok(StreamedAssistantContent::Text(_))))), Some(activity)) =
                            (&next.1, poll_activity.as_ref())
                        {
                            activity.received_text();
                        }
                        let _ = reply.send((stream, next));
                    }));
                    // `drive_admissions` resumes this generator only after the
                    // provider work finished, so the reply is already present.
                    // Awaiting it would add a suspension point (a spent task
                    // budget returns `Pending`) at which the consumer's
                    // interrupt branch drops the stream with a chunk the
                    // provider already delivered (TLA+ `InterruptPartialOutput`).
                    let (returned_stream, next) = result.try_recv().map_err(|_| {
                        StreamingError::Completion(CompletionError::ProviderError(
                            "provider stream poll handoff closed".to_owned(),
                        ))
                    })?;
                    stream = returned_stream;
                    match next {
                        (Some(Some(observation)), _) => {
                            if !saw_stream_item {
                                ensure_rendered_request_was_captured(config.provider_call.capture.as_ref(), turn_index, attempt)?;
                            }
                            saw_stream_item = true;
                            if let ClaudeAuditEvent::BlockStart { index, ref kind } = observation.event {
                                accumulator.begin_provider_block(index, kind)
                                    .map_err(|error| StreamingError::Completion(
                                        CompletionError::ProviderError(error.to_string())
                                    ))?;
                            }
                            yield OwnedLoopItem::Output(LoopStreamItem::ProviderAudit(observation));
                        }
                        (Some(None), _) => audit_receiver = None,
                        (_, Some(item)) => break item.map_or_else(
                            |stall| Some(Err(stall)),
                            |next| next.map(|item| item.map_err(ProviderAttemptFailure::Completion)),
                        ),
                        _ => unreachable!("one selected provider item"),
                    };
                };
                if let Some(receiver) = audit_receiver.as_ref() {
                    while let Some(observation) =
                        crate::provider_audit::try_recv_one(receiver)
                    {
                        if !saw_stream_item {
                            ensure_rendered_request_was_captured(config.provider_call.capture.as_ref(), turn_index, attempt)?;
                        }
                        saw_stream_item = true;
                        if let ClaudeAuditEvent::BlockStart { index, ref kind } = observation.event {
                            accumulator.begin_provider_block(index, kind)
                                .map_err(|error| StreamingError::Completion(
                                    CompletionError::ProviderError(error.to_string())
                                ))?;
                        }
                        yield OwnedLoopItem::Output(LoopStreamItem::ProviderAudit(observation));
                    }
                }
                let Some(item) = item else { break; };
                let item = match item {
                    Ok(item) => {
                        if !saw_stream_item {
                            ensure_rendered_request_was_captured(config.provider_call.capture.as_ref(), turn_index, attempt)?;
                        }
                        saw_stream_item = true;
                        item
                    }
                    Err(_) if saw_stream_item && activity.as_deref().is_some_and(crate::provider_activity::ProviderActivity::unterminated_eof) => break,
                    Err(failure) => {
                        let failure = retry.read_failure(failure.classify(), Utc::now());
                        drop(stream);
                        // A usage limit or a model refusal is permanent while
                        // streaming too: resampling after partial output earns
                        // the same result, so neither takes the mid-stream
                        // retract-and-resample lane.
                        let pre_stream = !saw_stream_item
                            || matches!(failure.error, InferenceError::UsageLimited(_))
                            || failure.report.refusal;
                        let directive = pre_stream.then(|| {
                            retry.on_pre_stream_failure(&failure, Utc::now(), config.deadline)
                        });
                        let backend_unavailable = crate::completion_retry::exhausted_verdict(
                            crate::completion_retry::failure_class(&failure),
                            failure.capture.is_some(),
                        ) == crate::completion_retry::ExhaustedVerdict::BackendUnavailable;
                        let crate::error::ClassifiedFailure {
                            error: classified,
                            text: error_text,
                            report,
                            capture,
                            ..
                        } = failure;
                        if let Some(directive) = directive {
                            match directive {
                                PreStreamDirective::RetryAfter { delay, kind } => {
                                    yield OwnedLoopItem::Output(LoopStreamItem::AttemptFailed {
                                        turn: turn_index,
                                        attempt,
                                        error: classified,
                                        will_retry: true,
                                        backoff: delay,
                                    });
                                    tracing::warn!(
                                        turn = turn_index,
                                        attempt,
                                        kind = ?kind,
                                        delay_ms = delay.as_millis() as u64,
                                        error = %error_text,
                                        "retrying completion after first stream item failed"
                                    );
                                    if let Some(hook) = &hook {
                                        hook.observe_provider(crate::session_hook::ProviderObservation::Retrying {
                                            turn: turn_index,
                                            attempt,
                                            reason: crate::session_hook::RetryReason::of(
                                                &report,
                                                config.provider_input_counter.model(),
                                            ),
                                        });
                                    }
                                    sleep_retry_delay(delay, config.deadline).await?;
                                    yield OwnedLoopItem::Output(LoopStreamItem::RetryWake);
                                    attempt += 1;
                                    continue 'attempts;
                                }
                                PreStreamDirective::Repair => {
                                    if let Some(hook) = &hook {
                                        hook.observe_provider(crate::session_hook::ProviderObservation::Retrying {
                                            turn: turn_index,
                                            attempt,
                                            reason: None,
                                        });
                                    }
                                    retry.mark_repair_used();
                                    turn_repaired = true;
                                    yield OwnedLoopItem::Output(LoopStreamItem::AttemptFailed {
                                        turn: turn_index,
                                        attempt,
                                        error: classified,
                                        will_retry: true,
                                        backoff: std::time::Duration::ZERO,
                                    });
                                    request = repair_and_rebuild_request(
                                        &mut history,
                                        &mut new_messages,
                                        tools.as_slice(),
                                        &config,
                                    )
                                    .await?;
                                    build_path = AssemblyBuildPath::Repair;
                                    retain_effective_messages_oracle = true;
                                    attempt += 1;
                                    continue 'attempts;
                                }
                                PreStreamDirective::CompactAndRetry { overflow } => {
                                    let planned = plan_overflow_compaction(&config, &mut retry, &classified);
                                    if let (Ok(()), Some(hook)) = (&planned, &hook) {
                                        hook.observe_provider(crate::session_hook::ProviderObservation::Retrying {
                                            turn: turn_index,
                                            attempt,
                                            reason: None,
                                        });
                                    }
                                    yield OwnedLoopItem::Output(LoopStreamItem::AttemptFailed {
                                        turn: turn_index,
                                        attempt,
                                        error: classified,
                                        will_retry: planned.is_ok(),
                                        backoff: std::time::Duration::ZERO,
                                    });
                                    if let Err(terminal_reason) = planned {
                                        Err(StreamingError::Completion(
                                            CompletionError::ProviderError(terminal_reason),
                                        ))?;
                                        unreachable!("Err(..)? above ends the stream");
                                    }
                                    let (rebuilt, decision) = rebuild_after_provider_overflow(
                                        &TurnInputs {
                                            tools: tools.as_slice(),
                                            config: &config,
                                            turn_index,
                                        },
                                        &mut TurnState {
                                            history: &mut history,
                                            new_messages: &mut new_messages,
                                            replay: &mut replay,
                                            reduction_chain_keys: &mut reduction_chain_keys,
                                            active_reduction_keys: &mut active_reduction_keys,
                                            uncertain_reduction_keys: &mut uncertain_reduction_keys,
                                        },
                                        RejectedProviderInput {
                                            overflow,
                                            input_tokens: dispatched_input_tokens,
                                        },
                                    )
                                    .await?;
                                    request = rebuilt;
                                    build_path = AssemblyBuildPath::Budgeted;
                                    compaction_reason = decision.reason;
                                    pre_compaction_input_tokens = decision.pre_compaction_input_tokens;
                                    retain_effective_messages_oracle = true;
                                    attempt += 1;
                                    continue 'attempts;
                                }
                                PreStreamDirective::Fail { reason } => {
                                    let terminal_reason = terminal_pre_stream_retry_reason(
                                        &classified,
                                        attempt,
                                        reason,
                                    );
                                    yield OwnedLoopItem::Output(LoopStreamItem::AttemptFailed {
                                        turn: turn_index,
                                        attempt,
                                        error: classified,
                                        will_retry: false,
                                        backoff: std::time::Duration::ZERO,
                                    });
                                    if backend_unavailable {
                                        Err(loop_verdict_error(
                                            crate::error::LoopVerdict::BackendUnavailable,
                                            terminal_reason,
                                        ))?;
                                    } else {
                                        Err(crate::provider::error::terminal_completion_error(
                                            capture,
                                            terminal_reason,
                                        ))?;
                                    }
                                    unreachable!("Err(..)? above ends the stream");
                                }
                            }
                        }
                        if let Some(budget) = aggregate_token_budget.as_ref() {
                            let ledger = budget.snapshot()?;
                            budget.invalidate()?;
                            Err(StreamingError::Completion(
                                CompletionError::ProviderError(format!(
                                    "aggregate_token_usage_missing: limit={}, used={}; \
                                     provider stream failed after emitting content without a \
                                     final usage event",
                                    ledger.limit, ledger.used,
                                )),
                            ))?;
                            unreachable!("Err(..)? above ends the stream");
                        }
                        match retry.on_mid_stream_failure(false, Utc::now(), config.deadline) {
                            MidStreamDirective::RetractAndResample { delay } => {
                                yield OwnedLoopItem::Output(LoopStreamItem::TurnRetracted {
                                    turn: turn_index,
                                    attempt,
                                    backoff: delay,
                                });
                                tracing::warn!(
                                    turn = turn_index,
                                    attempt,
                                    delay_ms = delay.as_millis() as u64,
                                    error = %error_text,
                                    "retracting partial completion turn after mid-stream failure"
                                );
                                if let Some(hook) = &hook {
                                        hook.observe_provider(crate::session_hook::ProviderObservation::Retrying {
                                            turn: turn_index,
                                            attempt,
                                            reason: None,
                                        });
                                    }
                                    sleep_retry_delay(delay, config.deadline).await?;
                                    yield OwnedLoopItem::Output(LoopStreamItem::RetryWake);
                                attempt += 1;
                                continue 'attempts;
                            }
                            MidStreamDirective::CloseAndContinue { .. } => {
                                unreachable!(
                                    "no-effect mid-stream failure cannot close and continue"
                                );
                            }
                            MidStreamDirective::GuideAndContinue { .. } => {
                                unreachable!(
                                    "output-limit guidance only follows an empty provider turn"
                                );
                            }
                            MidStreamDirective::Fail { reason } => {
                                let terminal_reason =
                                    terminal_pre_stream_retry_reason(&classified, attempt, reason);
                                if backend_unavailable {
                                    Err(loop_verdict_error(
                                        crate::error::LoopVerdict::BackendUnavailable,
                                        terminal_reason,
                                    ))?;
                                } else {
                                    Err(crate::provider::error::terminal_completion_error(
                                        capture,
                                        terminal_reason,
                                    ))?;
                                }
                                unreachable!("Err(..)? above ends the stream");
                            }
                        }
                    }
                };

                match item {
                    StreamedAssistantContent::Text(text) => {
                        turn_text.push_str(&text.text);
                        accumulator.push_text(&text.text);
                        yield OwnedLoopItem::Output(LoopStreamItem::Text(text.text));
                    }
                    StreamedAssistantContent::Reasoning(reasoning) => {
                        accumulator
                            .push_provider_reasoning(provider_profile, reasoning.clone())
                            .map_err(|error| StreamingError::Completion(
                                CompletionError::RequestError(Box::new(std::io::Error::new(
                                    std::io::ErrorKind::InvalidInput,
                                    error.to_string(),
                                ))),
                            ))?;
                        yield OwnedLoopItem::Output(LoopStreamItem::Reasoning(reasoning));
                    }
                    StreamedAssistantContent::ReasoningDelta { id, reasoning } => {
                        accumulator.push_reasoning_delta(id.clone(), &reasoning);
                        yield OwnedLoopItem::Output(LoopStreamItem::ReasoningDelta { id, reasoning });
                    }
                    StreamedAssistantContent::ToolCall { mut tool_call, internal_call_id } => {
                        if let serde_json::Value::String(raw) = &tool_call.function.arguments {
                            let (kind, healed) = json_syntax_heal::heal_json_object(raw);
                            if let Some(object) = healed {
                                tool_call.function.arguments = object;
                                if kind != json_syntax_heal::HealKind::Exact {
                                    tool_call.raw_arguments = None;
                                    tracing::info!(
                                        tool = %tool_call.function.name,
                                        tool_call_id = %internal_call_id,
                                        turn = turn_index,
                                        attempt,
                                        heal_kind = kind.as_str(),
                                        "healed malformed top-level JSON tool-call arguments"
                                    );
                                }
                            }
                        }
                        if let Some(definition) = advertised_tools.iter().find(|tool| tool.name == tool_call.function.name) {
                            let paths = schema_argument_repair::repair_arguments(
                                &definition.parameters,
                                &mut tool_call.function.arguments,
                            );
                            if !paths.is_empty() {
                                let recorded_paths = paths.iter().take(16)
                                    .map(|path| path.chars().take(160).collect::<String>())
                                    .collect::<Vec<_>>();
                                tracing::info!(
                                    tool = %tool_call.function.name,
                                    tool_call_id = %internal_call_id,
                                    turn = turn_index,
                                    attempt,
                                    repair_count = paths.len(),
                                    repair_paths = ?recorded_paths,
                                    "decoded stringified JSON containers using the advertised tool schema"
                                );
                            }
                        }
                        let native_call = ingested_tool_call(&tool_call);
                        accumulator.push_tool_call(native_call.clone());
                        yield OwnedLoopItem::Output(LoopStreamItem::ToolCall {
                            tool_call: native_call,
                            internal_call_id: internal_call_id.clone(),
                        });

                        pending_calls.push((tool_call, internal_call_id));
                    }
                    StreamedAssistantContent::ToolCallDelta { .. } => {
                    }
                    StreamedAssistantContent::Final(raw) => {
                        saw_final_usage_event = true;
                        provider_request_id = raw.request_id.clone().filter(|id| !id.is_empty());
                        let usage = raw.usage;
                        if let Some((observed, output)) = usage.as_ref().and_then(|usage| {
                            contract_usage_input_tokens(usage)
                                .map(|input| (input, usage.output_tokens))
                        }) {
                            config
                                .context_calibration
                                .observe(observed, dispatched_input_tokens);
                            completed_anchor = Some(crate::provider_input::budget::ContextAnchor {
                                input_tokens: observed,
                                output_tokens: output,
                                estimated_input_tokens: dispatched_input_tokens,
                            });
                        }
                        if let Some(budget) = aggregate_token_budget.as_ref() {
                            let (charge, ledger) = budget.charge_reported(usage)?;
                            match charge {
                                AggregateTokenCharge::Missing => {
                                    aggregate_usage_failure = Some(format!(
                                        "aggregate_token_usage_missing: limit={}, used={}; \
                                         provider completed without a non-zero usage report",
                                        ledger.limit, ledger.used,
                                    ));
                                }
                                AggregateTokenCharge::Within => {}
                                AggregateTokenCharge::Exhausted => {
                                    aggregate_budget_exhausted = true;
                                }
                                AggregateTokenCharge::Overrun => {
                                    aggregate_usage_failure = Some(format!(
                                        "aggregate_token_budget_overrun: limit={}, observed_used={}",
                                        ledger.limit, ledger.used,
                                    ));
                                }
                            }
                        }
                    }
                }
            }

            let turn_ids = ProviderIds {
                message_id: stream.message_id.clone(),
                request_id: provider_request_id,
            };

            if !saw_stream_item {
                ensure_rendered_request_was_captured(config.provider_call.capture.as_ref(), turn_index, attempt)?;
            }

            if let Some(budget) = aggregate_token_budget
                .as_ref()
                .filter(|_| !saw_final_usage_event)
            {
                let ledger = budget.snapshot()?;
                budget.invalidate()?;
                aggregate_usage_failure = Some(format!(
                    "aggregate_token_usage_missing: limit={}, used={}; \
                     provider stream ended without a final usage event",
                    ledger.limit, ledger.used,
                ));
            }

            if let Some(reason) = aggregate_usage_failure {
                for item in close_streaming_turn(
                    &mut new_messages,
                    &mut accumulator,
                    turn_ids.clone(),
                    None,
                    None,
                    pending_results,
                ) {
                    yield OwnedLoopItem::Output(item);
                }
                Err(StreamingError::Completion(CompletionError::ProviderError(reason)))?;
                unreachable!("Err(..)? above ends the stream");
            }

            if crate::execution_policy::provider_eof_is_failure(saw_final_usage_event) {
                for item in close_streaming_turn(
                    &mut new_messages, &mut accumulator, turn_ids.clone(), None, None, pending_results,
                ) {
                    yield OwnedLoopItem::Output(item);
                }
                Err(StreamingError::Completion(CompletionError::ProviderError(
                    "provider stream ended without an explicit terminal response".to_string(),
                )))?;
                unreachable!("terminal EOF failure ends the stream");
            }

            let structured_output_error = if pending_calls.is_empty() {
                config
                    .structured_output
                    .as_ref()
                    .and_then(|output| (output.validate)(&turn_text).err())
            } else {
                None
            };
            let terminal_valid = pending_calls.is_empty()
                && !turn_text.trim().is_empty()
                && structured_output_error.is_none();
            if aggregate_budget_exhausted
                && aggregate_post_charge_action(
                    AggregateTokenCharge::Exhausted,
                    terminal_valid,
                )
                    == AggregatePostChargeAction::Fail
            {
                for item in close_streaming_turn(
                    &mut new_messages,
                    &mut accumulator,
                    turn_ids.clone(),
                    None,
                    None,
                    pending_results,
                ) {
                    yield OwnedLoopItem::Output(item);
                }
                let ledger = aggregate_token_budget
                    .as_ref()
                    .expect("exhaustion requires a configured aggregate token budget")
                    .snapshot()?;
                let contract_detail = structured_output_error
                    .as_deref()
                    .map(|error| format!("; terminal output did not satisfy the structured contract: {error}"))
                    .unwrap_or_default();
                Err(loop_verdict_error(
                    crate::error::LoopVerdict::AggregateTokenBudgetExhausted,
                    format!(
                        "{AGGREGATE_TOKEN_BUDGET_EXHAUSTED_PREFIX}limit={}, used={} after provider call{}",
                        ledger.limit, ledger.used, contract_detail,
                    ),
                ))?;
                unreachable!("Err(..)? above ends the stream");
            }

            if pending_calls.is_empty() && turn_text.trim().is_empty() {
                let wire = activity
                    .as_deref()
                    .map(crate::provider_activity::ProviderActivity::wire_diagnostics)
                    .unwrap_or_default();
                let empty_kind = wire.empty_completion_kind(
                    activity
                        .as_deref()
                        .is_some_and(crate::provider_activity::ProviderActivity::token_limit_reached),
                );
                match retry.on_no_visible_output(empty_kind, Utc::now(), config.deadline) {
                    MidStreamDirective::RetractAndResample { delay } => {
                        yield OwnedLoopItem::Output(LoopStreamItem::TurnRetracted {
                            turn: turn_index,
                            attempt,
                            backoff: delay,
                        });
                        tracing::warn!(
                            turn = turn_index,
                            attempt,
                            delay_ms = delay.as_millis() as u64,
                            empty_kind = ?empty_kind,
                            finish_metadata = %wire.format_finish_metadata(),
                            "retracting completion turn with no visible output"
                        );
                        if let Some(hook) = &hook {
                                        hook.observe_provider(crate::session_hook::ProviderObservation::Retrying {
                                            turn: turn_index,
                                            attempt,
                                            reason: None,
                                        });
                                    }
                                    sleep_retry_delay(delay, config.deadline).await?;
                                    yield OwnedLoopItem::Output(LoopStreamItem::RetryWake);
                        attempt += 1;
                        continue 'attempts;
                    }
                    MidStreamDirective::CloseAndContinue { .. } => {
                        unreachable!(
                            "no-output completion without tool effects cannot close and continue"
                        );
                    }
                    MidStreamDirective::GuideAndContinue { reason } => {
                        if wrap_up {
                            Err(StreamingError::Prompt(Box::new(
                                PromptError::MaxTurnsError {
                                    max_turns: config.max_turns,
                                },
                            )))?;
                            unreachable!("Err(..)? above ends the stream");
                        }
                        tracing::warn!(
                            turn = turn_index,
                            attempt,
                            empty_kind = ?empty_kind,
                            finish_metadata = %wire.format_finish_metadata(),
                            reason = %reason,
                            "guiding the next attempt after an empty output-limit completion"
                        );
                        yield OwnedLoopItem::Output(LoopStreamItem::TurnRetracted {
                            turn: turn_index,
                            attempt,
                            backoff: std::time::Duration::ZERO,
                        });
                        if let Some(hook) = &hook {
                            hook.observe_provider(crate::session_hook::ProviderObservation::Retrying {
                                turn: turn_index,
                                attempt,
                                reason: None,
                            });
                        }
                        yield OwnedLoopItem::Output(LoopStreamItem::RetryWake);
                        let reminder = crate::prompt::system_reminder(OUTPUT_LIMIT_REMINDER);
                        if new_messages.last().is_none_or(|row| row.message != reminder) {
                            new_messages.push(TaggedMessage::unassociated(reminder));
                        }
                        let (rebuilt, decision) = build_budgeted_request(
                            &TurnInputs {
                                tools: offered_tools,
                                config: &config,
                                turn_index,
                            },
                            &mut TurnState {
                                history: &mut history,
                                new_messages: &mut new_messages,
                                replay: &mut replay,
                                reduction_chain_keys: &mut reduction_chain_keys,
                                active_reduction_keys: &mut active_reduction_keys,
                                uncertain_reduction_keys: &mut uncertain_reduction_keys,
                            },
                        )
                        .await?;
                        request = rebuilt;
                        build_path = AssemblyBuildPath::Budgeted;
                        compaction_reason = decision.reason;
                        pre_compaction_input_tokens = decision.pre_compaction_input_tokens;
                        retain_effective_messages_oracle = true;
                        attempt += 1;
                        continue 'attempts;
                    }
                    MidStreamDirective::Fail { reason } => {
                        let verdict = match empty_kind.terminal_disposition() {
                            crate::completion_retry::EmptyTerminalDisposition::BackendUnavailable => {
                                crate::error::LoopVerdict::BackendUnavailable
                            }
                            crate::completion_retry::EmptyTerminalDisposition::NoVisibleOutput
                            | crate::completion_retry::EmptyTerminalDisposition::OutputLimit => {
                                crate::error::LoopVerdict::NoVisibleOutput
                            }
                        };
                        let finish_metadata = wire.format_finish_metadata();
                        Err(loop_verdict_error(
                            verdict,
                            format!(
                                "{NO_VISIBLE_OUTPUT_PREFIX}{reason}; \
                                 raw_output_preview=\"\"; \
                                 finish_metadata={finish_metadata}"
                            ),
                        ))?;
                        unreachable!("Err(..)? above ends the stream");
                    }
                }
            }

            if let Some(error) = structured_output_error {
                let wire = activity
                    .as_deref()
                    .map(crate::provider_activity::ProviderActivity::wire_diagnostics)
                    .unwrap_or_default();
                let capped = config
                    .structured_output
                    .as_ref()
                    .and_then(|output| output.max_invalid_retries)
                    .filter(|max| structured_output_retries >= *max);
                let directive = match capped {
                    Some(max) => MidStreamDirective::Fail {
                        reason: format!(
                            "structured-output retry budget exhausted after {max} retr{}",
                            if max == 1 { "y" } else { "ies" }
                        ),
                    },
                    None => retry.on_mid_stream_failure(false, Utc::now(), config.deadline),
                };
                if matches!(directive, MidStreamDirective::RetractAndResample { .. }) {
                    structured_output_retries += 1;
                }
                match directive {
                    MidStreamDirective::RetractAndResample { delay } => {
                        yield OwnedLoopItem::Output(LoopStreamItem::TurnRetracted {
                            turn: turn_index,
                            attempt,
                            backoff: delay,
                        });
                        tracing::warn!(
                            turn = turn_index,
                            attempt,
                            delay_ms = delay.as_millis() as u64,
                            error = %error,
                            "retracting completion turn after structured-output validation failure"
                        );
                        if let Some(hook) = &hook {
                                        hook.observe_provider(crate::session_hook::ProviderObservation::Retrying {
                                            turn: turn_index,
                                            attempt,
                                            reason: None,
                                        });
                                    }
                                    sleep_retry_delay(delay, config.deadline).await?;
                                    yield OwnedLoopItem::Output(LoopStreamItem::RetryWake);
                        attempt += 1;
                        continue 'attempts;
                    }
                    MidStreamDirective::CloseAndContinue { .. } => {
                        unreachable!(
                            "invalid structured output without tool effects cannot close and continue"
                        );
                    }
                    MidStreamDirective::GuideAndContinue { .. } => {
                        unreachable!(
                            "output-limit guidance only follows an empty provider turn"
                        );
                    }
                    MidStreamDirective::Fail { reason } => {
                        let finish_metadata = wire.format_finish_metadata();
                        Err(loop_verdict_error(
                            crate::error::LoopVerdict::StructuredOutputInvalid,
                            format!(
                                "structured-output validation failed: {error}; finish_metadata={finish_metadata}; {reason}"
                            ),
                        ))?;
                        unreachable!("Err(..)? above ends the stream");
                    }
                }
            }

            let mut accepted_message = accumulator.clone().take_message().ok_or_else(|| {
                StreamingError::Completion(CompletionError::ProviderError(
                    "provider completed without an acceptable native message".to_string(),
                ))
            })?;
            if let Some(anchor) = completed_anchor.take() {
                config.context_calibration.anchor_accepted(anchor);
            }
            retry.on_turn_accepted();
            turn_ids.stamp(&mut accepted_message);
            let accepted_reasoning = match &accepted_message {
                Message::Assistant { content, .. } =>
                    crate::claude_messages_body::reasoning_witness(content),
                _ => Vec::new(),
            };
            let (time_tx, time_rx) = if include_time && hook.is_some() {
                let (tx, rx) = crate::rt::sync::oneshot::channel();
                (Some(tx), Some(rx))
            } else {
                (None, None)
            };
            yield OwnedLoopItem::Output(LoopStreamItem::ProviderTurnReady {
                turn: turn_index,
                attempt,
                message: accepted_message,
                message_time_reply: time_tx,
            });
            let accepted_message_time = match time_rx {
                Some(rx) => rx.await.ok().flatten(),
                None => None,
            };
            let accepted_source = match (hook.is_some(), replay.request_doc_id.as_ref(), attempt_capture_scope) {
                (true, Some(request_doc_id), Some(scope)) => {
                    let turn_index = u32::try_from(turn_index).map_err(|_| {
                        StreamingError::Completion(CompletionError::RequestError(Box::new(
                            std::io::Error::new(std::io::ErrorKind::InvalidInput, "provider turn index exceeds canonical coordinate"),
                        )))
                    })?;
                    Some(crate::claude_messages_body::ReplayTag {
                        request_doc_id: request_doc_id.clone(),
                        source: OutputSource::ProviderTurn { scope, turn_index, attempt },
                    })
                }
                (false, _, _) => None,
                _ if provider_profile == crate::provider_input::ProviderInputProfile::ClaudeMessages => {
                    Err(StreamingError::Completion(CompletionError::RequestError(Box::new(
                        std::io::Error::new(std::io::ErrorKind::InvalidInput, "persisted Claude provider turn lacks a canonical replay coordinate"),
                    ))))?
                }
                _ => None,
            };
            if config.provider_input_counter.replays_plaintext_reasoning() {
                replay.plaintext_capture_scope = attempt_capture_scope;
            }
            if provider_profile == crate::provider_input::ProviderInputProfile::ClaudeMessages
                && !pending_calls.is_empty()
                && !accepted_reasoning.is_empty()
            {
                let tag = accepted_source.as_ref().ok_or_else(|| {
                    StreamingError::Completion(CompletionError::RequestError(Box::new(
                        std::io::Error::new(std::io::ErrorKind::InvalidInput,
                            "documentless Claude thinking cannot continue to another provider turn"),
                    )))
                })?;
                replay.required.push(tag.clone());
            }

            if wrap_up && !pending_calls.is_empty() {
                // Lean `call.tool && wrapUp == some turn`: the wrap-up offers no
                // tool, so a call it makes anyway leaves the run where the budget
                // put it rather than spending a turn on work nobody asked for.
                for item in close_streaming_turn(
                    &mut new_messages,
                    &mut accumulator,
                    turn_ids.clone(),
                    accepted_source.clone(),
                    accepted_message_time,
                    Vec::new(),
                ) {
                    yield OwnedLoopItem::Output(item);
                }
                Err(StreamingError::Prompt(Box::new(PromptError::MaxTurnsError {
                    max_turns: config.max_turns,
                })))?;
            }

            let tool_scope = config.tool_context.runtime();
            let tool_context = config.tool_context.clone();
            if reduction_chain_keys.len() > reductions_counted {
                reductions_counted = reduction_chain_keys.len();
                turn_progress.reduce();
            }
            // The calls this accepted turn dispatched, with what each returned:
            // Lean `TurnProgress.Print`, read after dispatch because a skipped or
            // denied call still counts.
            let mut dispatched: Vec<turn_progress::Print> = Vec::new();
            let dispatch_started = std::time::Instant::now();
            let mut pending_calls: std::collections::VecDeque<_> = pending_calls.into();
            while let Some((first_call, _)) = pending_calls.front() {
                let first_args = value_to_json_string(&first_call.function.arguments);
                let first_decision = repeated_tool_failure.decide(&first_call.function.name, &first_args);
                let read_limit = invalid_tool_progress.remaining().min(crate::tool_effects::parallel::MAX_PARALLEL_READ_TOOLS);
                let candidates: Vec<_> = pending_calls.iter().take(read_limit).map(|(call, _)| {
                    let name = call.function.name.as_str();
                    let args = value_to_json_string(&call.function.arguments);
                    let read = crate::tool_effects::parallel::is_read(tools.as_slice(), name, &args, &tool_context)
                        && crate::tool_policy::presentation::admit(tools.as_slice(), name, crate::tool_policy::presentation::Origin::Provider).is_ok();
                    (name, args, read)
                }).collect();
                let batch_len = if first_decision == repeated_tool_failure::RepeatDecision::Dispatch
                    && !repeated_tool_failure.success_may_stop(&first_call.function.name, &first_args) {
                    crate::tool_effects::parallel::read_prefix(candidates.iter().map(|(name, args, read)| (*name, args.as_str(), *read)), read_limit)
                } else { 0 };
                if batch_len > 1 {
                    let batch = (0..batch_len).map(|_| pending_calls.pop_front().expect("batch prefix exists")).collect();
                    let (admission_tx, mut admission_rx) = crate::rt::sync::mpsc::unbounded_channel();
                    let batch_work = parallel::run_batch(batch, tools.clone(), hook.clone(), tool_scope.clone(), tool_context.clone(), activity.as_ref().is_some_and(|activity| activity.token_limit_reached()), Some(admission_tx));
                    let mut batch_work = std::pin::pin!(batch_work);
                    let (results, termination) = loop {
                        crate::rt::select! {
                            Some(work) = admission_rx.recv() => yield OwnedLoopItem::Admission(work),
                            result = &mut batch_work => break result,
                        }
                    };
                    if let Some(reason) = termination {
                        Err(StreamingError::Prompt(Box::new(PromptError::PromptCancelled { reason })))?;
                    }
                    for result in results {
                        let name = &result.call.function.name;
                        let (bounded, is_error) = if let Some(reason) = result.skipped {
                            repeated_tool_failure.reset();
                            (ToolResultContent::from_tool_output(reason), true)
                        } else {
                            let outcome = result.outcome.expect("accepted call has a terminal outcome");
                            invalid_tool_progress.record(&outcome);
                            let command_envelope = tools.iter().find(|tool| tool.name() == *name).is_some_and(|tool| tool.emits_command_envelope());
                            repeated_tool_failure.record_dispatched(name, &result.args, &outcome, command_envelope);
                            let is_error = !matches!(outcome, ToolOutcome::Completed(_));
                            (bounded_tool_result(provider_profile, name, outcome.model_facing_text()), is_error)
                        };
                        dispatched.push(turn_progress::Print {
                            tool: name.clone(),
                            arguments: result.args.clone(),
                            result: tool_result_text(&bounded),
                        });
                        pending_tail_meta.push(tail_dedup::TailResultMeta {
                            is_read: true,
                            is_error,
                            args: result.args.clone(),
                        });
                        pending_results.push((ingested_tool_call(&result.call), result.internal_id, bounded));
                    }
                    let stop_reason = repeated_tool_failure.success_stop_reason().or_else(|| invalid_tool_progress.exhausted().then(|| invalid_tool_progress.exhaustion_reason()));
                    if let Some(reason) = stop_reason {
                        for item in close_streaming_turn(&mut new_messages, &mut accumulator, turn_ids.clone(), accepted_source.clone(), accepted_message_time, pending_results) { yield OwnedLoopItem::Output(item); }
                        Err(StreamingError::Completion(CompletionError::ProviderError(reason)))?;
                        unreachable!("tool progress guard ends the stream");
                    }
                    continue;
                }
                let (tool_call, internal_call_id) = pending_calls.pop_front().expect("front exists");
                let tool_name = tool_call.function.name.clone();
                let tool_args = value_to_json_string(&tool_call.function.arguments);
                let repeat_decision = repeated_tool_failure.decide(&tool_name, &tool_args);
                if repeat_decision == repeated_tool_failure::RepeatDecision::Stop {
                    for item in close_streaming_turn(
                        &mut new_messages,
                        &mut accumulator,
                        turn_ids.clone(),
                        accepted_source.clone(),
                        accepted_message_time,
                        pending_results,
                    ) {
                        yield OwnedLoopItem::Output(item);
                    }
                    Err(StreamingError::Completion(CompletionError::ProviderError(
                        repeated_tool_failure.stop_reason(),
                    )))?;
                    unreachable!("repeated tool failure ends the stream");
                }
                if let Some(outcome) = admit_tool(tools.as_slice(), &tool_name, &tool_args, &tool_context) {
                    if let Some(hook) = hook.as_ref() {
                        let action = hook
                            .on_tool_admission_rejected(
                                &tool_name,
                                tool_call.call_id.clone(),
                                &internal_call_id,
                                &tool_args,
                                &outcome,
                            )
                            .await;
                        if let HookAction::Terminate { reason } = action {
                            Err(StreamingError::Prompt(Box::new(PromptError::PromptCancelled { reason })))?;
                        }
                    }
                    invalid_tool_progress.record(&outcome);
                    let command_envelope = tools
                        .iter()
                        .find(|tool| tool.name() == tool_name)
                        .is_some_and(|tool| tool.emits_command_envelope());
                    repeated_tool_failure.record_dispatched(
                        &tool_name,
                        &tool_args,
                        &outcome,
                        command_envelope,
                    );
                    let bounded = bounded_tool_result(provider_profile, &tool_name, outcome.model_facing_text());
                    dispatched.push(turn_progress::Print {
                        tool: tool_name.clone(),
                        arguments: tool_args.clone(),
                        result: tool_result_text(&bounded),
                    });
                    pending_tail_meta.push(tail_dedup::TailResultMeta {
                        is_read: tools
                            .iter()
                            .find(|tool| tool.name() == tool_name)
                            .is_some_and(|tool| {
                                tool.footprint(&tool_args, &tool_context)
                                    == crate::tool::ToolFootprint::Read
                            }),
                        is_error: true,
                        args: tool_args.clone(),
                    });
                    pending_results.push((
                        ingested_tool_call(&tool_call),
                        internal_call_id,
                        bounded,
                    ));
                    if invalid_tool_progress.exhausted() {
                        for item in close_streaming_turn(
                            &mut new_messages,
                            &mut accumulator,
                            turn_ids.clone(),
                            accepted_source.clone(),
                            accepted_message_time,
                            pending_results,
                        ) {
                            yield OwnedLoopItem::Output(item);
                        }
                        Err(StreamingError::Completion(CompletionError::ProviderError(
                            invalid_tool_progress.exhaustion_reason(),
                        )))?;
                        unreachable!("invalid tool budget exhaustion ends the stream");
                    }
                    continue;
                }
                let call_action = match hook.as_ref() {
                    Some(hook) => {
                        let (work, reply) = admission_work(
                            Arc::clone(hook), tool_name.clone(), tool_call.call_id.clone(),
                            internal_call_id.clone(), tool_args.clone(), tool_context.clone(),
                        );
                        yield OwnedLoopItem::Admission(work);
                        reply.await.map_err(|_| StreamingError::Completion(
                            CompletionError::ProviderError("tool admission handoff closed".to_owned()),
                        ))?
                    }
                    None => ToolCallHookAction::Continue,
                };
                let (bounded_result, is_error) = match call_action {
                    ToolCallHookAction::Terminate { reason } => {
                        Err(StreamingError::Prompt(Box::new(PromptError::PromptCancelled { reason })))?;
                        unreachable!("Err(..)? above ends the stream");
                    }
                    ToolCallHookAction::Skip { reason } => {
                        repeated_tool_failure.reset();
                        (ToolResultContent::from_tool_output(reason), true)
                    }
                    _ => {
                        let live_output = match hook.as_ref() {
                            Some(hook) => Some(
                                hook.foreground_live_output_writer(&internal_call_id).await,
                            ),
                            None => None,
                        };
                        let session_id = match hook.as_ref() {
                            Some(hook) => hook.session_id().await,
                            None => None,
                        };
                        let suppressed =
                            repeat_decision == repeated_tool_failure::RepeatDecision::Suppress;
                        let effects = hook.as_ref().filter(|_| !suppressed).map(|hook| {
                            Arc::new(tool_dispatch::EffectDispatcher {
                                tools: tools.clone(),
                                hook: hook.clone(),
                                parent_internal_id: internal_call_id.clone(),
                                depth: 0,
                                fatal: Default::default(),
                                ancestor_fatals: Vec::new(),
                                composed: Default::default(),
                            })
                        });
                        let execution = if suppressed {
                            drop(live_output);
                            crate::session_hook::ForegroundResult::Settled(repeated_tool_failure.suppress())
                        } else {
                            let call = tool_dispatch::foreground_call(tool_dispatch::ForegroundExecution {
                                tools: tools.clone(), name: tool_name.clone(), args: tool_args.clone(),
                                live_output, session_id, effects: effects.clone(), scope: tool_scope.clone(),
                                token_limit: activity.as_ref().is_some_and(|activity| activity.token_limit_reached()),
                                batch_token: None,
                            });
                            let execution_hook = hook.clone();
                            let execution_name = tool_name.clone();
                            let execution_id = internal_call_id.clone();
                            let execution_context = tool_context.clone();
                            let execution_args = tool_args.clone();
                            let (reply, result) = crate::rt::sync::oneshot::channel();
                            yield OwnedLoopItem::ForegroundWork(Box::pin(async move {
                                let execution = match execution_hook {
                                    Some(hook) => hook.run_foreground_tool(&execution_name, &execution_id, &execution_args, call, &execution_context).await,
                                    None => crate::session_hook::ForegroundResult::Settled(call(crate::tool::ToolCallEnvelope::default().with_extensions(execution_context.extensions().clone()), None).await),
                                };
                                let _ = reply.send(execution);
                            }));
                            result.await.map_err(|_| StreamingError::Completion(
                                CompletionError::ProviderError("foreground tool handoff closed".to_owned()),
                            ))?
                        };
                        let (mut outcome, already_persisted) = match execution {
                            crate::session_hook::ForegroundResult::Settled(outcome) => (outcome, false),
                            crate::session_hook::ForegroundResult::Backgrounded(receipt) => (ToolOutcome::Completed(receipt), true),
                        };
                        if let Some(hook) = hook.as_ref().filter(|_| !already_persisted) {
                            let settle_hook = Arc::clone(hook);
                            let settle_effects = effects.clone();
                            let settle_name = tool_name.clone();
                            let settle_call_id = tool_call.call_id.clone();
                            let settle_internal_id = internal_call_id.clone();
                            let settle_args = tool_args.clone();
                            let (reply, result) = crate::rt::sync::oneshot::channel();
                            yield OwnedLoopItem::ForegroundWork(Box::pin(async move {
                                let action = tool_dispatch::settle_foreground(
                                    settle_hook.as_ref(), settle_effects.as_ref(), &settle_name,
                                    settle_call_id, &settle_internal_id, &settle_args, &outcome,
                                ).await;
                                let _ = reply.send((outcome, action));
                            }));
                            let (settled_outcome, result_action) = result.await.map_err(|_| {
                                StreamingError::Completion(CompletionError::ProviderError(
                                    "foreground settlement handoff closed".to_owned(),
                                ))
                            })?;
                            outcome = settled_outcome;
                            match result_action {
                                crate::ToolResultHookAction::Continue => {}
                                crate::ToolResultHookAction::ReplaceOutcome(replaced) => {
                                    outcome = *replaced;
                                }
                                crate::ToolResultHookAction::Terminate { reason } => {
                                    Err(StreamingError::Prompt(Box::new(
                                        PromptError::PromptCancelled { reason },
                                    )))?;
                                }
                            }
                        }
                        invalid_tool_progress.record(&outcome);
                        if !suppressed {
                            let command_envelope = tools
                                .iter()
                                .find(|tool| tool.name() == tool_name)
                                .is_some_and(|tool| tool.emits_command_envelope());
                            repeated_tool_failure.record_dispatched(
                                &tool_name,
                                &tool_args,
                                &outcome,
                                command_envelope,
                            );
                        }
                        let is_error = suppressed || !matches!(outcome, ToolOutcome::Completed(_));
                        (
                            bounded_tool_result(provider_profile, &tool_name, outcome.model_facing_text()),
                            is_error,
                        )
                    }
                };
                dispatched.push(turn_progress::Print {
                    tool: tool_name.clone(),
                    arguments: tool_args.clone(),
                    result: tool_result_text(&bounded_result),
                });
                pending_tail_meta.push(tail_dedup::TailResultMeta {
                    is_read: tools
                        .iter()
                        .find(|tool| tool.name() == tool_name)
                        .is_some_and(|tool| {
                            tool.footprint(&tool_args, &tool_context)
                                == crate::tool::ToolFootprint::Read
                        }),
                    is_error,
                    args: tool_args.clone(),
                });
                pending_results.push((
                    ingested_tool_call(&tool_call),
                    internal_call_id,
                    bounded_result,
                ));
                let stop_reason = repeated_tool_failure.success_stop_reason().or_else(|| invalid_tool_progress.exhausted().then(|| invalid_tool_progress.exhaustion_reason()));
                if let Some(reason) = stop_reason {
                    for item in close_streaming_turn(
                        &mut new_messages,
                        &mut accumulator,
                        turn_ids.clone(),
                        accepted_source.clone(),
                        accepted_message_time,
                        pending_results,
                    ) {
                        yield OwnedLoopItem::Output(item);
                    }
                    Err(StreamingError::Completion(CompletionError::ProviderError(
                        reason,
                    )))?;
                    unreachable!("tool progress guard ends the stream");
                }
            }

            if pending_results.is_empty() {
                if !wrap_up && hook.is_some() {
                    let (reply, committed) = crate::rt::sync::oneshot::channel();
                    yield OwnedLoopItem::Output(LoopStreamItem::SteeringBoundary { include_time, reply });
                    let committed = receive_publication(committed).await?.folded;
                    if !committed.is_empty() {
                        if let Some(mut message) = accumulator.take_message() {
                            turn_ids.stamp(&mut message);
                            new_messages.push(TaggedMessage {
                                message_time: accepted_message_time,
                                message, source: accepted_source.clone(),
                                physical_header: None, block_indices: Vec::new(),
                                stub_receipts: Vec::new(),
                                current_request_context: false,
                                is_runtime_context: false,
                                covered_by_prune_cursor: false,
                            });
                        }
                        turn_progress.record(config.write_within, Vec::new(), true, std::time::Duration::ZERO);
                        new_messages.extend(committed);
                        continue 'turns;
                    }
                }
                if let Some(gate) = config.output_obligation_gate.as_ref() {
                    let unmet = gate.unmet().await.map_err(|error| {
                        StreamingError::Completion(CompletionError::ProviderError(format!(
                            "checking output obligations failed: {}",
                            ErrorChain(&error)
                        )))
                    })?;
                    if !unmet.is_empty() {
                        if let Some(mut assistant_message) = accumulator.take_message() {
                            turn_ids.stamp(&mut assistant_message);
                            new_messages.push(TaggedMessage {
                                message_time: accepted_message_time,
                                message: assistant_message,
                                source: accepted_source.clone(),
                                physical_header: None,
                                block_indices: Vec::new(),
                                stub_receipts: Vec::new(),
                                current_request_context: false,
                                is_runtime_context: false,
                                covered_by_prune_cursor: false,
                            });
                        }
                        turn_progress.record(config.write_within, Vec::new(), rebound_now || turn_repaired || steered_now, std::time::Duration::ZERO);
                        let reminder = Message::user(
                            crate::output_obligation::continuation_message(&unmet),
                        );
                        new_messages.push(TaggedMessage::unassociated(reminder.clone()));
                        yield OwnedLoopItem::Output(LoopStreamItem::OutputObligationPending { reminder });
                        continue 'turns;
                    }
                }
                if hook.is_some() {
                    let (reply, decision) = crate::rt::sync::oneshot::channel();
                    yield OwnedLoopItem::Output(LoopStreamItem::FinishOrIntake {
                        text: turn_text.clone(),
                        include_time,
                        stop_reason: wrap_up.then_some(LoopStopReason::TurnBudget),
                        reply,
                    });
                    match decision
                        .await
                        .map_err(|error| {
                            StreamingError::Completion(CompletionError::ProviderError(format!(
                                "finish acknowledgment dropped: {error}"
                            )))
                        })?
                        .map_err(|error| {
                            if matches!(error, StreamProcessorError::NaturalFinish(_)) {
                                StreamingError::Completion(CompletionError::ProviderError(format!(
                                    "finish or intake failed: {}",
                                    ErrorChain(&error)
                                )))
                            } else {
                                StreamingError::Completion(CompletionError::publication_failed(
                                    "finish or intake failed",
                                    error,
                                ))
                            }
                        })?
                    {
                        FinishOrIntake::Finished => {
                            yield OwnedLoopItem::Output(LoopStreamItem::Final {
                                text: turn_text.clone(),
                                stop_reason: wrap_up.then_some(LoopStopReason::TurnBudget),
                            });
                            break 'turns;
                        },
                        FinishOrIntake::Continue(inputs) => {
                            if let Some(mut message) = accumulator.take_message() {
                                turn_ids.stamp(&mut message);
                                new_messages.push(TaggedMessage {
                                    message_time: accepted_message_time,
                                    message,
                                    source: accepted_source.clone(),
                                    physical_header: None,
                                    block_indices: Vec::new(),
                                    stub_receipts: Vec::new(),
                                    current_request_context: false,
                                    is_runtime_context: false,
                                    covered_by_prune_cursor: false,
                                });
                            }
                            turn_progress.record(config.write_within, Vec::new(), true, std::time::Duration::ZERO);
                            new_messages.extend(inputs);
                            continue 'turns;
                        }
                    }
                }
                yield OwnedLoopItem::Output(LoopStreamItem::Final {
                    text: turn_text.clone(),
                    stop_reason: wrap_up.then_some(LoopStopReason::TurnBudget),
                });
                break 'turns;
            }

            let mut prints = dispatched;
            prints.sort_by(|left, right| {
                left.tool
                    .cmp(&right.tool)
                    .then_with(|| left.arguments.cmp(&right.arguments))
                    .then_with(|| left.result.cmp(&right.result))
            });
            turn_progress.record(config.write_within, prints, rebound_now || turn_repaired || steered_now, dispatch_started.elapsed());
            tail_dedup::dedup_pending_results(
                &history,
                &new_messages,
                tools.as_slice(),
                &tool_context,
                &mut pending_results,
                &pending_tail_meta,
            );
            for item in close_streaming_turn(
                &mut new_messages,
                &mut accumulator,
                turn_ids.clone(),
                accepted_source,
                accepted_message_time,
                pending_results,
            ) {
                yield OwnedLoopItem::Output(item);
            }
            break 'attempts;
        }
        }
    }
}

/// Refreshes an in-flight request's configuration selection at a turn boundary
/// and applies compatible turn settings when the request moves to a newer
/// generation (Lean `RuntimeReconcile.InFlightSelection.decide`).
async fn refresh_turn_selection(config: &mut LoopConfig) -> Result<(), StreamingError> {
    let Some(refresh) = &config.turn_selection_refresh else {
        return Ok(());
    };
    let adopted = refresh().await.map_err(|error| {
        StreamingError::Completion(CompletionError::RequestError(Box::new(error)))
    })?;
    if let Some(settings) = adopted {
        config.temperature = settings.temperature;
        config.max_tokens = settings.max_tokens;
        config.additional_params = settings.additional_params;
        config.context_window = settings.context_window;
        config.compaction_threshold = settings.compaction_threshold;
        config.provider_idle_timeout = settings.provider_idle_timeout;
        config.max_turns = settings.max_turns;
    }
    Ok(())
}

/// The toolset staged since the last turn boundary, installed in `config`:
/// its preamble, configuration check and tool choice. The anchored call was
/// sent another toolset, so it no longer describes a prefix of the next
/// request (Lean `ContextCalibration.State.invalidate`).
async fn take_rebound_tools(config: &mut LoopConfig) -> Option<Arc<Vec<Box<dyn ToolDyn>>>> {
    let rebound = (config.tool_rebinding.as_ref()?)().await?;
    config.preamble = rebound.preamble;
    if rebound.configuration_guard.is_some() {
        config.configuration_guard = rebound.configuration_guard;
    }
    config.tool_choice = (!rebound.tools.is_empty()).then_some(ToolChoice::Auto);
    config.context_calibration.invalidate_anchor();
    Some(rebound.tools)
}

async fn receive_publication(
    committed: crate::rt::sync::oneshot::Receiver<
        Result<AuthoredInputPublication, StreamProcessorError>,
    >,
) -> Result<AuthoredInputPublication, StreamingError> {
    committed
        .await
        .map_err(|error| {
            StreamingError::Completion(CompletionError::ProviderError(format!(
                "steering publication acknowledgment dropped: {error}"
            )))
        })?
        .map_err(|error| {
            StreamingError::Completion(CompletionError::publication_failed(
                "steering publication failed",
                error,
            ))
        })
}

async fn sleep_retry_delay(
    delay: std::time::Duration,
    deadline: Option<DateTime<Utc>>,
) -> Result<(), StreamingError> {
    crate::rt::time::sleep(delay).await;
    let observed_at = Utc::now();
    if crate::completion_retry::retry_wake_fits_deadline(observed_at, deadline) {
        return Ok(());
    }
    Err(StreamingError::Completion(CompletionError::ProviderError(
        format!(
            "retry wake at {observed_at} exceeded the request deadline ({}); refusing to reissue provider attempt",
            deadline.expect("failed wake guard requires a deadline")
        ),
    )))
}

/// The forced reduction a provider overflow asks for: spent from `retry`
/// when this loop can reduce, else the request's terminal reason.
fn plan_overflow_compaction(
    config: &LoopConfig,
    retry: &mut CompletionRetryState,
    classified: &InferenceError,
) -> Result<(), String> {
    if config.turn_compactor.is_none() {
        return Err(format!(
            "provider rejected the request as over its context window and this completion loop \
             has no per-turn compactor to reduce it: {classified}"
        ));
    }
    retry.mark_compaction_used();
    Ok(())
}

fn terminal_pre_stream_retry_reason(
    classified: &InferenceError,
    attempt: u32,
    reason: String,
) -> String {
    if !classified.is_retryable() {
        reason
    } else {
        format!(
            "completion retry budget exhausted after {} attempts: {reason}; last error: {classified}",
            attempt + 1
        )
    }
}

fn current_rag_text(prompt: &Message, history: &[Message], prior: &[Message]) -> String {
    if let Some(text) = prompt.rag_text() {
        return text;
    }
    history
        .iter()
        .chain(prior.iter())
        .rev()
        .find_map(Message::rag_text)
        .unwrap_or_default()
}

fn ensure_rendered_request_was_captured(
    capture: Option<&Arc<crate::rendered_request::scope::RequestCaptureScope>>,
    turn_index: usize,
    attempt: u32,
) -> Result<(), StreamingError> {
    if crate::rendered_request::scope::pending_is_armed(capture) {
        return Err(StreamingError::Completion(CompletionError::ProviderError(
            format!(
                "provider response for turn {turn_index} attempt {attempt} \
                 arrived without a durable rendered-request capture; the \
                 completion client is missing its capturing transport"
            ),
        )));
    }
    Ok(())
}

pub async fn tool_definitions(
    tools: &[Box<dyn ToolDyn>],
    prompt: &str,
    context: &crate::tool::ToolCallEnvelope,
) -> Vec<crate::tool::ToolDefinition> {
    let context = context.for_definitions();
    let mut definitions = Vec::with_capacity(tools.len());
    for tool in tools.iter().filter(|tool| !tool.hidden()) {
        definitions.push(tool.definition_for(prompt.to_owned(), &context).await);
    }
    definitions
}

pub async fn build_request(
    prompt: Message,
    history: &[Message],
    prior: &[Message],
    tools: &[Box<dyn ToolDyn>],
    config: &LoopConfig,
) -> Result<CompletionRequest, StreamingError> {
    let rag_text = current_rag_text(&prompt, history, prior);
    let tool_defs = tool_definitions(tools, &rag_text, &config.tool_context).await;

    Ok(CompletionRequest {
        chat_history: assemble_chat_history(config, &prompt, history, prior).await?,
        tools: tool_defs,
        temperature: config.temperature,
        max_tokens: config.max_tokens,
        tool_choice: config.tool_choice.clone(),
        additional_params: config.additional_params.clone(),
        output_schema: config
            .structured_output
            .as_ref()
            .map(|output| output.schema.clone()),
    })
}

async fn assemble_chat_history(
    config: &LoopConfig,
    prompt: &Message,
    history: &[Message],
    prior: &[Message],
) -> Result<Vec<Message>, StreamingError> {
    let mut messages = history
        .iter()
        .chain(prior)
        .chain(std::iter::once(prompt))
        .cloned()
        .collect::<Vec<_>>();
    crate::request_files::restore(config.provider_call.files.as_deref(), &mut messages)
        .await
        .map_err(|error| StreamingError::Completion(CompletionError::RequestError(error.into())))?;
    let ordered = request_assembly::tagged_history::provider_order(
        config.provider_input_counter.profile(),
        messages,
    );
    let mut projected = config
        .preamble
        .as_ref()
        .map(|preamble| Message::system(preamble.clone()))
        .into_iter()
        .collect::<Vec<_>>();
    for message in ordered {
        let message =
            crate::provider_input::captured_context_for_provider(message).map_err(|error| {
                StreamingError::Completion(CompletionError::RequestError(error.into()))
            })?;
        projected.push(crate::provider_input::tool_result_text::for_provider(
            message,
        ));
    }
    Ok(projected)
}

async fn replace_core_chat_history(
    request: &mut CompletionRequest,
    config: &LoopConfig,
    history: &[TaggedMessage],
    new_messages: &[TaggedMessage],
) -> Result<(), StreamingError> {
    let mut prior = request_assembly::provider_rows(config, new_messages);
    let prompt = prior.pop().expect("new messages retain a prompt");
    let history = request_assembly::provider_rows(config, history);
    request.chat_history = assemble_chat_history(config, &prompt, &history, &prior).await?;
    Ok(())
}

#[cfg(test)]
mod candidate_conformance;
#[cfg(test)]
mod output_limit_tests;
