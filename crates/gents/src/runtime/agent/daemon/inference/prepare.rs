use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use gents_loop::output_obligation::OutputObligationCheck;

use super::super::{managed_agent_access, AgentDaemon};
use super::compactor_failure;
use crate::runtime::agent::loop_stream::{
    AggregateTokenBudget, FoldedPrompt, LoopConfig, LoopReplayInput, TaggedMessage,
    TurnCompactionError, TurnCompactionOutcome, TurnCompactionRequest,
};
use crate::turn::provider_input::budget::ContextCalibration;
use crate::turn::provider_input::ProviderInputProfile;
use gents_inference::compaction::{ReductionEngine, ReductionOptions};
use gents_inference::llm::message::Message;
use gents_loop::provider_call::admission::CallKind;
use gents_protocol::row::AgentRequest;
use gents_toolcalls::call::hook::DefraSessionHook;

#[derive(Clone, Copy)]
pub(super) struct InferencePreparation<'a> {
    pub(super) request: &'a AgentRequest,
    pub(super) lifecycle: &'a gents_session::request::lifecycle::RequestLifecycle,
    pub(super) request_deadline: Option<DateTime<Utc>>,
    pub(super) inference_observation:
        &'a Option<Arc<gents_inference::inference_observation::InferenceObservationGuard>>,
    pub(super) effective_seed: Option<i64>,
    pub(super) context_calibration: &'a ContextCalibration,
    pub(super) request_context_message: &'a Option<Message>,
    pub(super) resume_from_history: bool,
    pub(super) resume_same_request: bool,
    pub(super) consumed_prompts: &'a Vec<FoldedPrompt>,
    pub(super) folded_prompts: &'a Vec<FoldedPrompt>,
    pub(super) history: &'a [TaggedMessage],
    pub(super) prior_file_activity: &'a gents_inference::compaction::FileActivity,
    pub(super) current_notices: &'a [super::super::wake_input::CurrentNotice],
    pub(super) in_flight_selection: &'a Arc<super::super::in_flight_selection::InFlightSelection>,
    /// The worker permit of the request this preparation serves, once the
    /// claim has bound it. `None` for a request admitted without a permit.
    pub(super) worker:
        Option<&'a std::sync::Arc<crate::runtime::agent::worker_capacity::WorkerLease>>,
}

pub(super) struct PreparedInference {
    pub(super) hook: DefraSessionHook,
    pub(super) persistence_hook: DefraSessionHook,
    pub(super) model: Arc<dyn gents_loop::provider::DynProviderModel>,
    pub(super) loop_config: LoopConfig,
    pub(super) loop_history: Vec<TaggedMessage>,
    pub(super) loop_prompt: TaggedMessage,
    /// The context this retry appends at its frontier, still to be published.
    pub(super) frontier_context: Option<Message>,
}

#[derive(Clone)]
struct TurnCompaction {
    observation: std::sync::Weak<gents_inference::inference_observation::InferenceObservationGuard>,
    compactor: Arc<dyn ReductionEngine>,
    options: ReductionOptions,
    node: Arc<defra_node::Node>,
    agent_did: String,
    signer: gents_store::identity::ManagedAgentSigner,
    request: AgentRequest,
    request_commit_cid: String,
    provider_profile: ProviderInputProfile,
    message_time_mode: gents_protocol::message_time::MessageTimeMode,
    turn_context_window: usize,
    prior_file_activity: Arc<std::sync::Mutex<gents_inference::compaction::FileActivity>>,
    /// Reductions still to make without a summary call, after one failed.
    summary_cooldown: Arc<AtomicUsize>,
    /// The `<context>` the model is being sent. It leaves the messages with the
    /// first reduction, and later ones state it from here.
    request_context: Arc<std::sync::Mutex<Option<Message>>>,
}

/// How many reductions of a request follow a failed or oversized summary
/// without asking for another.
const SUMMARY_COOLDOWN: usize = 2;

type TurnCompactorCallback = Arc<
    dyn Fn(
            TurnCompactionRequest,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<Output = Result<TurnCompactionOutcome, TurnCompactionError>>
                    + Send,
            >,
        > + Send
        + Sync,
>;

fn turn_compactor_callback(compaction: TurnCompaction) -> TurnCompactorCallback {
    std::sync::Arc::new(
        move |compaction_request: crate::runtime::agent::loop_stream::TurnCompactionRequest| -> std::pin::Pin<
            Box<
                dyn std::future::Future<
                        Output = Result<
                            crate::runtime::agent::loop_stream::TurnCompactionOutcome,
                            crate::runtime::agent::loop_stream::TurnCompactionError,
                        >,
                    > + Send,
            >,
        > { compact_turn(compaction.clone(), compaction_request) },
    )
}

fn compact_turn(
    compaction: TurnCompaction,
    compaction_request: TurnCompactionRequest,
) -> std::pin::Pin<
    Box<
        dyn std::future::Future<Output = Result<TurnCompactionOutcome, TurnCompactionError>> + Send,
    >,
> {
    let TurnCompaction {
        observation,
        compactor,
        mut options,
        node,
        agent_did,
        signer,
        request,
        request_commit_cid,
        provider_profile,
        message_time_mode,
        turn_context_window,
        prior_file_activity,
        summary_cooldown,
        request_context,
    } = compaction;
    Box::pin(async move {
        options.prior_file_activity = prior_file_activity
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let pre_split = gents_inference::compaction::pre_split_action(options.mode);
        let mut admission = compaction_request.admission;
        {
            let mut sent = request_context
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            // The last one is this request's.
            if let Some(row) = compaction_request.messages.iter().rev().find(|row| {
                crate::runtime::agent::loop_stream::is_request_context_message(&row.message)
            }) {
                *sent = Some(row.message.clone());
            }
            options.request_context = sent.clone();
        }
        let mut provider_view = match pre_split {
            gents_inference::compaction::PreSplitAction::StripAll => {
                let measured = crate::runtime::agent::loop_stream::provider_messages_with_time(
                    provider_profile,
                    message_time_mode,
                    &compaction_request.messages,
                );
                let view = crate::runtime::agent::loop_stream::provider_view_tagged(
                    compaction_request.messages,
                )
                .map_err(compactor_failure)?;
                admission = compactor.admission_for_view(
                    admission,
                    &measured,
                    &crate::runtime::agent::loop_stream::provider_messages_with_time(
                        provider_profile,
                        message_time_mode,
                        &view,
                    ),
                )?;
                view
            }
            gents_inference::compaction::PreSplitAction::KeepToolResults => {
                crate::runtime::agent::loop_stream::sanitize_tagged_history(
                    compaction_request.messages,
                )
                .map_err(compactor_failure)?
            }
        };
        let access = gents_store::config_client::ConfigAccess::local_with_agent_signer(
            node.clone(),
            identity::Did::new(agent_did.clone()).map_err(compactor_failure)?,
            signer.clone(),
        )
        .map_err(compactor_failure)?;
        keep_only_user_rows(&access, &request.node_did, &mut provider_view)
            .await
            .map_err(compactor_failure)?;
        options.close_loop = crate::runtime::agent::loop_stream::replay_closes_loop(
            &provider_view,
            &compaction_request.required,
        )
        .map_err(gents_inference::compaction::CompactionError::from)?;
        let native_messages = crate::runtime::agent::loop_stream::provider_messages_with_time(
            provider_profile,
            message_time_mode,
            &provider_view,
        );
        let sent_tokens = |row: &gents_loop::loop_stream::TaggedMessage| -> Result<usize> {
            let mut tokens = 0;
            for message in crate::runtime::agent::loop_stream::provider_messages_with_time(
                provider_profile,
                message_time_mode,
                std::slice::from_ref(row),
            ) {
                tokens += compactor.message_tokens(&message)?;
            }
            Ok(tokens)
        };
        let kept_room = compactor.kept_messages_room(
            &native_messages,
            &[],
            admission,
            &options,
            turn_context_window,
        )?;
        options.kept_reserve_tokens =
            gents_loop::kept_user_messages::kept_user_rows(kept_room, &provider_view, sent_tokens)
                .map_err(compactor_failure)?
                .tokens;
        // Request-local sticky projection, not a
        // session-prefix cursor; the stronger
        // safe_to_reduce gate belongs to session compaction.
        options.keep_recent_tokens = compactor.retention_target(
            options.keep_recent_tokens,
            &native_messages,
            admission,
            &options,
            turn_context_window,
        )?;
        // Read now: the user may have steered the request since it was prepared.
        for input in gents_session::request::lifecycle::queue::load_inputs_folded_into_retry_chain(
            &access, &request,
        )
        .await
        .map_err(compactor_failure)?
        {
            options
                .instructions
                .push(input.message().map_err(compactor_failure)?);
        }
        options.skip_summary = summary_cooldown
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            })
            .is_ok();
        let source_boundary =
            gents_session::session::provider_context_reduction::capture_source_boundary(
                &access,
                &request.session_id,
                &request.node_did,
                request.requester_did.as_deref(),
                &request.doc_id,
                &request_commit_cid,
            )
            .await
            .map_err(compactor_failure)?;
        let call_admission = compaction_request
            .provider_call
            .admission
            .as_ref()
            .expect("admission call scope requires request context")
            .for_call(CallKind::Compaction, 1);
        options.provider_call.admission = Some(call_admission.clone());
        options.provider_call.capture = compaction_request.provider_call.capture.clone();
        options.provider_call.files = compaction_request.provider_call.files.clone();
        let result = {
            let _compacting = observation.upgrade().map(|owner| owner.begin_compaction());
            compactor
                .reduce(native_messages, turn_context_window, &options, admission)
                .await
        };
        let producer_join = call_admission.current_join();
        let result = result?;
        if result.digest && !options.skip_summary {
            summary_cooldown.store(SUMMARY_COOLDOWN, Ordering::SeqCst);
        }
        let producer_call = producer_join
            .filter(|join| !result.digest && matches!(join.call_kind, CallKind::Compaction))
            .map(
                |join| gents_session::session::provider_context_reduction::ProducerCallRef {
                    call_id: join.call_id,
                    call_seq: join.call_seq,
                },
            );
        let provider_values = crate::runtime::agent::loop_stream::provider_messages_with_time(
            provider_profile,
            message_time_mode,
            &provider_view,
        );
        let Some(exact) = result.exact_reduction() else {
            if result.cannot_fit() {
                return Ok(crate::runtime::agent::loop_stream::TurnCompactionOutcome::CannotFit);
            }
            let (repaired_view, repaired_values) = match pre_split {
                gents_inference::compaction::PreSplitAction::StripAll => {
                    (provider_view, provider_values)
                }
                gents_inference::compaction::PreSplitAction::KeepToolResults => {
                    let stripped =
                        crate::runtime::agent::loop_stream::provider_view_tagged(provider_view)
                            .map_err(compactor_failure)?;
                    let values = crate::runtime::agent::loop_stream::provider_messages_with_time(
                        provider_profile,
                        message_time_mode,
                        &stripped,
                    );
                    (stripped, values)
                }
            };
            if result
                .provider_messages()
                .map_err(gents_inference::compaction::CompactionError::from)?
                != repaired_values
            {
                return Err(compactor_failure(
                    "repaired provider view disagrees with source-index projection",
                ));
            }
            return Ok(
                crate::runtime::agent::loop_stream::TurnCompactionOutcome::ProviderViewRepaired {
                    messages: repaired_view,
                },
            );
        };
        if !exact
            .compacted_prefix
            .iter()
            .chain(exact.retained_suffix)
            .eq(provider_values.iter())
        {
            return Err(compactor_failure(
                "exact reduction split disagrees with source-index provider view",
            ));
        }
        let split = exact.compacted_prefix.len();
        let native = crate::runtime::agent::loop_stream::association_reduction_with_time(
            provider_profile,
            message_time_mode,
            &provider_view,
            exact,
        )?;
        let exact = native.exact();
        let kept = if exact.checkpoint.trim().is_empty() {
            gents_loop::kept_user_messages::KeptRows::default()
        } else {
            let room = compactor.kept_messages_room(
                &provider_values,
                &provider_values[split..],
                admission,
                &options,
                turn_context_window,
            )?;
            gents_loop::kept_user_messages::kept_user_rows(
                gents_loop::kept_user_messages::checkpoint_cap(
                    options.close_loop,
                    result.digest,
                    room,
                ),
                &provider_view[..split],
                sent_tokens,
            )
            .map_err(compactor_failure)?
        };
        let kept_messages = kept
            .rows
            .iter()
            .map(|row| row.message.clone())
            .collect::<Vec<_>>();
        let mut required = compaction_request.required;
        crate::runtime::agent::loop_stream::retain_required(
            &mut required,
            provider_view[split..].iter(),
        );
        let associations =
            gents_session::session::provider_context_reduction::ReplayAssociations::from_tagged_split(
                required,
                &provider_view[..split],
                &provider_view[split..],
                &kept.rows,
            );
        let (effective_prior_keys, adopted_reduction_keys) =
            gents_session::session::provider_context_reduction::resolve_prior_reduction_keys(
                &access,
                &request.node_did,
                &request.session_id,
                &compaction_request.prior_reduction_keys,
                &compaction_request.uncertain_reduction_keys,
            )
            .await
            .map_err(compactor_failure)?;
        let reduction_index = effective_prior_keys.len() + 1;
        let updated_file_activity = gents_inference::compaction::FileActivity {
            files_read: result.files_read,
            files_modified: result.files_modified,
            commands_run: result.commands_run,
        };
        gents_session::session::provider_context_reduction::stage_exact(
            gents_session::session::provider_context_reduction::NewExactProviderContextReduction {
                agent_did: &agent_did,
                node_did: &request.node_did,
                requester_did: request.requester_did.as_deref(),
                session_id: &request.session_id,
                request_id: &request.request_id,
                request_doc_id: &request.doc_id,
                request_commit_cid: &request_commit_cid,
                reduction_index,
                turn_index: compaction_request.turn_index,
                parent_reduction_key: effective_prior_keys.last().map(String::as_str),
                producer_call: producer_call.as_ref(),
                source_boundary: &source_boundary,
                kept_messages: &kept_messages,
                replay_associations: &associations,
                original_tokens: result.original_token_estimate,
                compacted_tokens: result.compacted_token_estimate.saturating_add(kept.tokens),
            },
            exact,
        )
        .and_then(|staged| staged.into_turn_outcome(node, signer))
        .map(|outcome| match outcome {
            TurnCompactionOutcome::Reduced {
                messages,
                reduction_key,
                commit,
                ..
            } => TurnCompactionOutcome::Reduced {
                messages,
                reduction_key,
                adopted_reduction_keys,
                commit: commit.on_commit(move || {
                    *prior_file_activity
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner()) = updated_file_activity;
                }),
            },
            other => other,
        })
        .map_err(compactor_failure)
    })
}

async fn keep_only_user_rows(
    access: &gents_store::config_client::ConfigAccess,
    node_did: &str,
    rows: &mut [TaggedMessage],
) -> Result<()> {
    let mut request_ids: Vec<String> = Vec::new();
    for row in rows.iter() {
        if let Some(id) = &row.user_request_doc_id {
            if !request_ids.contains(id) {
                request_ids.push(id.clone());
            }
        }
    }
    let written = gents_session::request::lifecycle::authorship::written_by_a_user(
        access,
        node_did,
        &request_ids,
    )
    .await?;
    for row in rows.iter_mut() {
        if let Some(id) = &row.user_request_doc_id {
            if !written.contains(id) {
                row.user_request_doc_id = None;
            }
        }
    }
    Ok(())
}

impl AgentDaemon {
    pub(super) async fn prepare_inference(
        &self,
        preparation: InferencePreparation<'_>,
        mut replay: LoopReplayInput,
        aggregate_token_budget: Option<AggregateTokenBudget>,
    ) -> Result<PreparedInference> {
        let InferencePreparation {
            request,
            lifecycle,
            request_deadline,
            effective_seed,
            context_calibration,
            request_context_message,
            resume_from_history,
            folded_prompts,
            in_flight_selection,
            ..
        } = preparation;
        let (hook, output_obligation_gate) = self.session_hook(preparation).await?;
        let persistence_hook = hook.clone();

        let model = Arc::clone(&self.model);
        let mut loop_config = crate::turn::completion_factory::loop_config_for_request(
            &self.agent_config,
            self.prompt_builder
                .preamble_for_request(request.input.withhold_ask)
                .to_owned(),
            request,
            aggregate_token_budget.clone(),
            gents_loop::tool::effective_tool_count(&self.loop_tools, request.input.withhold_ask),
            self.account_hops,
        )?;
        let claude_context = crate::claude_request_context::for_request(
            &managed_agent_access(&self.node, &self.agent_config, &request.agent_did)?,
            &self.agent_config,
            request,
            gents_claude::origin::Kind::Turn,
        )
        .await?;
        crate::claude_request_context::apply(&mut loop_config, claude_context.as_ref())?;
        in_flight_selection.set_claude_context(claude_context.clone());
        loop_config.deadline = request_deadline;
        loop_config.context_calibration = context_calibration.clone();
        loop_config.output_obligation_gate = output_obligation_gate;
        let turn_compactor = self.compactor.clone();
        let provider_profile = loop_config.provider_input_counter.profile();
        let turn_context_window = self.agent_config.context_window;
        // The reason a run stopped at its budget names the same resolution the
        // loop enforced, so a request that narrowed it is not reported as the
        // agent's ceiling.
        in_flight_selection.set_max_turns_provenance(
            crate::turn::completion_factory::request_turn_budget(&self.agent_config, request)?
                .provenance,
        );
        let mut turn_compaction_options = self.compaction_options_for_request(
            request_deadline,
            aggregate_token_budget,
            effective_seed,
            context_calibration.clone(),
            claude_context
                .as_ref()
                .map(crate::claude_request_context::compaction_params)
                .transpose()?,
        );
        turn_compaction_options.configuration_guard = in_flight_selection.configuration_guard();
        turn_compaction_options.instructions =
            vec![request.input.authored_message(&request.content)?];
        let turn_node = self.node.clone();
        let turn_agent_did = self.agent_config.agent_did.clone();
        let turn_agent_signer = self
            .agent_config
            .agent_identity
            .managed_agent_signer()
            .context("provider reduction requires a managed Agent signer")?;
        let turn_request = request.clone();
        let turn_request_commit_cid = lifecycle
            .request_commit_cid()
            .context("claimed request has no exact commit CID for per-turn reduction")?
            .to_string();
        let prior_file_activity = Arc::new(std::sync::Mutex::new(
            preparation.prior_file_activity.clone(),
        ));
        // A resume from a restored checkpoint sends no context message, so the
        // rendered one stands for it.
        let request_context = Arc::new(std::sync::Mutex::new(request_context_message.clone()));
        loop_config.turn_compactor = Some(turn_compactor_callback(TurnCompaction {
            observation: preparation
                .inference_observation
                .as_ref()
                .map(Arc::downgrade)
                .unwrap_or_default(),
            compactor: turn_compactor,
            options: turn_compaction_options,
            node: turn_node,
            agent_did: turn_agent_did,
            signer: turn_agent_signer,
            request: turn_request,
            request_commit_cid: turn_request_commit_cid,
            provider_profile,
            message_time_mode: self.agent_config.message_time_mode,
            turn_context_window,
            prior_file_activity: prior_file_activity.clone(),
            summary_cooldown: Arc::default(),
            request_context: request_context.clone(),
        }));
        loop_config.context_message = request_context_message.clone();
        loop_config.resume_from_history = resume_from_history;
        loop_config.folded_prompts = folded_prompts.clone();
        let (loop_history, loop_prompt, appended) = self
            .request_frontier(
                preparation,
                &mut loop_config,
                &mut replay,
                &prior_file_activity,
            )
            .await?;
        // Recall may have added to it since it was prepared.
        if let Some(sent) = loop_config.context_message.clone() {
            *request_context
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(sent);
        }
        if lifecycle.resumed_from_backend() {
            loop_config.initial_turn_index = loop_config
                .initial_turn_index
                .max(lifecycle.resumed_turn_index().await?);
        }
        loop_config.replay = replay;
        Ok(PreparedInference {
            hook,
            persistence_hook,
            model,
            loop_config,
            loop_history,
            loop_prompt,
            // A resumed request already owns its context row.
            frontier_context: appended.filter(|_| !preparation.resume_same_request),
        })
    }

    async fn session_hook(
        &self,
        preparation: InferencePreparation<'_>,
    ) -> Result<(DefraSessionHook, Option<Arc<dyn OutputObligationCheck>>)> {
        let InferencePreparation {
            request,
            lifecycle,
            request_deadline,
            inference_observation,
            resume_from_history,
            worker,
            ..
        } = preparation;
        let output_obligation_gate =
            crate::runtime::agent::output_obligation::OutputObligationGate::for_request(
                self.node.clone(),
                request,
                self.output_obligations.as_ref(),
            )
            .await?
            .map(|gate| Arc::new(gate) as Arc<dyn OutputObligationCheck>);
        let hook = DefraSessionHook::resume_with_actor_policy(
            self.node.clone(),
            &request.session_id,
            self.agent_config.node_did(),
            request.requester_did.as_deref(),
            ::identity::Did::new(request.agent_did.clone())?,
            self.hook_failure_policy,
        )
        .await?
        .with_managed_identity(self.agent_config.agent_identity.as_ref())?
        .with_inference_observation(inference_observation.clone())
        .with_request_worker(worker.map(|lease| {
            lease.clone() as std::sync::Arc<dyn gents_loop::session_hook::RequestWorker>
        }))
        .with_background_tool_registry(self.background_tool_registry.clone())
        .with_background_execution_registry(self.background_execution_registry.clone())
        .with_operator_tool_root(self.operator_tool_root.clone())
        .with_remote_tools(self.remote_tools.clone())
        .with_job_tools(self.job_tools.clone())
        .with_goal_tool_authority(
            self.tool_config.goal_tools_requested(),
            self.tool_config.goal_creation_requested(),
        )
        .with_output_obligation_gate(output_obligation_gate.clone())
        .with_session_goals(Arc::new(gents_observe::goal::session_message::SessionGoals))
        .with_goal_tools(Arc::new(gents_observe::goal::goal_tools::GoalToolAnswers));
        // Lean `CurrentInput.answersSelection`: a resumed retry
        // publishes no authored input, so steered messages stay
        // queued for a later turn instead of folding into it.
        let hook = if resume_from_history {
            hook
        } else {
            hook.with_steering_inputs(
                request.clone(),
                self.request_admission.clone(),
                self.agent_config.agent_identity.clone(),
                lifecycle.natural_finish_allowed(),
            )
        };
        let hook = match &self.job_driver {
            Some(driver) => hook.with_job_driver(driver.clone()),
            None => hook,
        };
        hook.set_active_request_binding(
            Some(request.request_id.clone()),
            Some(request.doc_id.clone()),
            request.requester_did.clone(),
        )
        .await;
        hook.set_request_deadline_at(request_deadline).await;
        Ok((hook, output_obligation_gate))
    }

    /// The stored memory and earlier sessions the Agent's Tools document adds
    /// to this request's context.
    async fn recalled_context(
        &self,
        request: &AgentRequest,
        access: &gents_store::config_client::ConfigAccess,
        prompt: &str,
    ) -> Option<String> {
        let memory = match self.tool_config.memory_injection() {
            Some(limits) => {
                gents_tools::memory::inject(
                    &self.node,
                    &request.node_did,
                    &request.agent_did,
                    access,
                    prompt,
                    &gents_tools::memory::RecallSetting {
                        model_name: &self.agent_config.model_name,
                    },
                    &limits,
                )
                .await
            }
            None => None,
        };
        let sessions = match self.tool_config.session_injection() {
            Some(limits) => {
                gents_tools::session_recall::inject(
                    access,
                    &gents_tools::session_recall::RecallRequest {
                        node_did: &request.node_did,
                        agent_did: &request.agent_did,
                        requester_did: request.requester_did.as_deref(),
                        session_id: &request.session_id,
                    },
                    prompt,
                    &limits,
                )
                .await
            }
            None => None,
        };
        match (memory, sessions) {
            (Some(memory), Some(sessions)) => Some(format!("{memory}\n{sessions}")),
            (memory, sessions) => memory.or(sessions),
        }
    }

    async fn request_frontier(
        &self,
        preparation: InferencePreparation<'_>,
        loop_config: &mut LoopConfig,
        replay: &mut LoopReplayInput,
        prior_file_activity: &Arc<std::sync::Mutex<gents_inference::compaction::FileActivity>>,
    ) -> Result<(Vec<TaggedMessage>, TaggedMessage, Option<Message>)> {
        let InferencePreparation {
            request,
            request_context_message,
            resume_from_history,
            consumed_prompts,
            folded_prompts,
            history,
            current_notices,
            ..
        } = preparation;
        let authored_prompt = request.input.authored_message(&request.content)?;
        let reduction_access =
            managed_agent_access(&self.node, &self.agent_config, &request.agent_did)?;
        let has_stored_context = history.iter().any(|row| row.current_request_context);
        let recalled = match authored_prompt.rag_text() {
            Some(prompt) if !(resume_from_history && has_stored_context) => {
                self.recalled_context(request, &reduction_access, &prompt)
                    .await
            }
            _ => None,
        };
        let request_context_message = match recalled {
            Some(section) => Some(gents_tools::memory::merge_context(
                (*request_context_message).clone(),
                section,
            )),
            None => (*request_context_message).clone(),
        };
        let request_context_message = super::super::wake_input::restate_covered(
            request_context_message,
            current_notices,
            history,
        )?;
        loop_config.context_message = request_context_message.clone();
        let authored_input = |folded: Vec<crate::runtime::agent::loop_stream::FoldedPrompt>| {
            crate::runtime::agent::loop_stream::AuthoredInput {
                context: request_context_message.clone(),
                prompt: authored_prompt.clone(),
                folded,
            }
        };
        loop_config.authored_input = Some(authored_input(folded_prompts.clone()));
        let reduction_scope = gents_protocol::output::rows::RequestOutputScope {
            node_did: &request.node_did,
            session_id: &request.session_id,
            request_doc_id: &request.doc_id,
        };
        let all_request_reductions =
            gents_session::session::provider_context_reduction::load_for_request(
                &reduction_access,
                reduction_scope,
            )
            .await?;
        for row in &all_request_reductions {
            if let Ok(prefix) = row.compacted_prefix_messages() {
                let recovered =
                    gents_inference::compaction::history::extract_file_activity(&prefix);
                if !recovered.is_empty() {
                    let mut guard = prior_file_activity
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    *guard =
                        gents_inference::compaction::FileActivity::merge(guard.clone(), recovered);
                }
            }
        }
        let restored =
            gents_session::session::provider_context_reduction::load_unconsumed_for_request(
                &reduction_access,
                reduction_scope,
            )
            .await?;
        let (loop_history, loop_prompt, appended) = if let Some((row, lineage_keys)) = restored {
            let mut messages = row.checkpoint_tagged_messages()?;
            let prompt = messages
                .pop()
                .context("durable provider-context checkpoint has no current prompt")?;
            anyhow::ensure!(
                row.node_did == request.node_did
                    && row.requester_did == request.requester_did
                    && row.session_id == request.session_id
                    && row.request_id == request.request_id
                    && row.request_doc_id == request.doc_id,
                "durable provider-context checkpoint crossed its current request scope"
            );
            let boundary = row.source_boundary()?;
            let replay_scope = gents_session::session::CanonicalReplayScope {
                expected_scope_kind: gents_protocol::rendered_request::CaptureScopeKind::Inference,
                node_did: &request.node_did,
                requester_did: request.requester_did.as_deref(),
                session_id: &request.session_id,
                request_id: &request.request_id,
                request_doc_id: &request.doc_id,
                request_commit_cid: &row.request_commit_cid,
            };
            replay.required = row.replay_associations()?.required;
            gents_session::session::validate_canonical_replay_boundary(
                &reduction_access,
                replay_scope,
                &boundary,
            )
            .await?;
            loop_config.context_message = None;
            // The checkpoint's provider view already holds every
            // consumed message; a selection made at this claim
            // waits for the next turn.
            loop_config.folded_prompts = Vec::new();
            loop_config.authored_input = Some(authored_input(consumed_prompts.clone()));
            loop_config.active_reduction_keys = row.active_reduction_keys();
            loop_config.reduction_chain_keys = lineage_keys;
            loop_config.initial_turn_index = usize::try_from(row.turn_index)
                .context("durable provider-context checkpoint has invalid turn index")?;
            tracing::info!(
                request_id = %request.request_id,
                reduction_key = %row.reduction_key,
                reduction_index = row.reduction_index,
                "restored unconsumed durable provider-context checkpoint"
            );
            (messages, prompt, None)
        } else {
            loop_config.reduction_chain_keys = all_request_reductions
                .into_iter()
                .map(|row| row.reduction_key)
                .collect();
            let (entry_history, mut entry_prompt, appended) = super::request_entry(
                history.to_vec(),
                &authored_prompt,
                resume_from_history,
                loop_config.context_message.as_ref(),
                has_stored_context,
            )?;
            if resume_from_history {
                loop_config.context_message = None;
            } else {
                entry_prompt.user_request_doc_id = Some(request.doc_id.clone());
            }
            (entry_history, entry_prompt, appended)
        };
        Ok((loop_history, loop_prompt, appended))
    }
}
