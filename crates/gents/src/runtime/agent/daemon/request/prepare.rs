use anyhow::{Context, Result};
use tracing::Instrument;

use super::super::{managed_agent_access, AgentDaemon};
use crate::runtime::agent::loop_stream::{AggregateTokenBudget, FoldedPrompt};
use crate::turn::prompt::BuiltPrompt;
use crate::turn::provider_input::budget::ContextCalibration;
use crate::turn::provider_input::ProviderInputProfile;
use gents_inference::compaction;
use gents_inference::llm::message::Message;
use gents_loop::loop_stream::{
    provider_messages_with_time, provider_view_tagged, sanitize_tagged_history, LoopReplayInput,
    TaggedMessage,
};
use gents_loop::provider_call::admission::{AdmissionCallContext, CallKind};
use gents_observe::observe::runtime_trace::RequestTraceAttrs;
use gents_protocol::row::AgentRequest;
use gents_session::session;
use gents_tools::runtime_context::ToolWorkspaceScope;

type Observation =
    Option<std::sync::Arc<gents_inference::inference_observation::InferenceObservationGuard>>;

#[derive(Clone, Copy)]
pub(in crate::runtime::agent::daemon) struct RequestInputs<'a> {
    pub(in crate::runtime::agent::daemon) observation: &'a (dyn Fn() -> Observation + Send + Sync),
    pub(in crate::runtime::agent::daemon) request: &'a AgentRequest,
    pub(in crate::runtime::agent::daemon) request_commit_cid: &'a String,
    pub(in crate::runtime::agent::daemon) agent_name: &'a str,
    pub(in crate::runtime::agent::daemon) trace_attrs: &'a RequestTraceAttrs,
    pub(in crate::runtime::agent::daemon) aggregate_token_budget: &'a Option<AggregateTokenBudget>,
    pub(in crate::runtime::agent::daemon) context_calibration: &'a ContextCalibration,
    pub(in crate::runtime::agent::daemon) effective_seed: Option<i64>,
    pub(in crate::runtime::agent::daemon) resume_from_history: bool,
    pub(in crate::runtime::agent::daemon) resume_same_request: bool,
    /// The request's admission, from which its calls are admitted.
    pub(in crate::runtime::agent::daemon) admission: &'a AdmissionCallContext,
    /// The request's capture scope, which its provider calls are captured in.
    pub(in crate::runtime::agent::daemon) capture:
        Option<&'a std::sync::Arc<gents_inference::rendered_request::scope::RequestCaptureScope>>,
    /// The stored files its messages name, read once for all of its calls.
    pub(in crate::runtime::agent::daemon) files:
        &'a std::sync::Arc<gents_loop::request_files::RequestFiles>,
    pub(in crate::runtime::agent::daemon) in_flight_selection:
        &'a std::sync::Arc<super::super::in_flight_selection::InFlightSelection>,
    /// The worker lease of this request, so its hook can lend the worker back
    /// while the request only waits on a tool call.
    pub(in crate::runtime::agent::daemon) worker:
        Option<&'a std::sync::Arc<crate::runtime::agent::worker_capacity::WorkerLease>>,
}

pub(in crate::runtime::agent::daemon) struct PreparedRequestInput {
    pub(in crate::runtime::agent::daemon) workspace: ToolWorkspaceScope,
    pub(in crate::runtime::agent::daemon) request_context_message: Option<Message>,
    pub(in crate::runtime::agent::daemon) built: BuiltPrompt,
    pub(in crate::runtime::agent::daemon) replay: LoopReplayInput,
    pub(in crate::runtime::agent::daemon) prior_file_activity: compaction::FileActivity,
    pub(in crate::runtime::agent::daemon) consumed_prompts: Vec<FoldedPrompt>,
    pub(in crate::runtime::agent::daemon) folded_prompts: Vec<FoldedPrompt>,
    pub(in crate::runtime::agent::daemon) current_notices:
        Vec<super::super::wake_input::CurrentNotice>,
}

#[derive(Clone, Copy)]
pub(super) struct PromptAssembly<'a> {
    pub(super) request_context_message: &'a Option<Message>,
    /// The notifications a wake answers.
    pub(super) current_notices: &'a [super::super::wake_input::CurrentNotice],
    pub(super) folded_prompts: &'a [FoldedPrompt],
    pub(super) message_times:
        &'a rapidhash::RapidHashMap<String, gents_protocol::message_time::MessageTime>,
}

#[derive(Clone, Copy)]
struct SessionReduction<'a> {
    replay: &'a LoopReplayInput,
    provider_profile: ProviderInputProfile,
    sequenced_history: &'a [session::SequencedMessage],
    message_times: &'a rapidhash::RapidHashMap<String, gents_protocol::message_time::MessageTime>,
    compaction_access: &'a gents_store::config_client::ConfigAccess,
    compaction_generation: &'a str,
    compaction_generation_is_latest: bool,
    prior_cursor: Option<u32>,
    assembly_attempt: i32,
    prior_file_activity: &'a compaction::FileActivity,
}

pub(super) struct LoadedAdmission {
    pub(super) resume_from_history: bool,
    pub(super) resume_same_request: bool,
    pub(super) aggregate_token_budget: Option<AggregateTokenBudget>,
    pub(super) context_calibration: ContextCalibration,
    /// The call sequence this execution continues: zero for a fresh claim.
    pub(super) last_call_seq: u64,
}

impl AgentDaemon {
    pub(super) async fn load_admission(
        &self,
        request: &AgentRequest,
        resumed_from_backend: bool,
    ) -> Result<LoadedAdmission> {
        if let Some(guard) = &self.root_execution_guard {
            guard
                .validate(&self.node, self.agent_config.agent_identity.as_ref())
                .await
                .context("validating current WorkspaceRoot policy for fresh request")?;
        }
        // A retry sends its parent's prompt, so it publishes none of its own.
        let retried = session::retry_has_published_input(&self.node, request).await?;
        let own_input = if retried { "context" } else { "prompt" };
        let resume_same_request = resumed_from_backend
            && session::resumed_request_has_published_input(&self.node, request, own_input).await?;
        let resume_from_history = resume_same_request || retried;
        let access = managed_agent_access(&self.node, &self.agent_config, &request.agent_did)?;
        let aggregate_token_budget =
            crate::turn::completion_factory::aggregate_token_budget_for_request(&access, request)
                .await?;
        let context_calibration = crate::turn::completion_factory::context_calibration_for_session(
            &access,
            &self.agent_config,
            &request.node_did,
            &request.session_id,
        )
        .await;
        let last_call_seq = if resumed_from_backend {
            gents_inference::admission::last_recorded_call_seq(&access, request).await?
        } else {
            0
        };
        Ok(LoadedAdmission {
            resume_from_history,
            resume_same_request,
            aggregate_token_budget,
            context_calibration,
            last_call_seq,
        })
    }

    pub(super) async fn request_capture_scope(
        &self,
        request: &AgentRequest,
        lifecycle: &gents_session::request::lifecycle::RequestLifecycle,
        stream_writer: &gents_session::request::streaming::DefraStreamWriter,
        request_commit_cid: &str,
    ) -> Result<Option<std::sync::Arc<gents_inference::rendered_request::scope::RequestCaptureScope>>>
    {
        let capture_context = gents_inference::rendered_request::context_for_claimed_request(
            request,
            request_commit_cid,
            self.agent_config.model_name.clone(),
            self.provider_family.clone(),
        );
        let mut capture_scope = gents_inference::rendered_request::scope_from_factory(
            capture_context.clone(),
            self.rendered_request_capture_factory.as_ref(),
        );
        let previous_scopes = if lifecycle.resumed_from_backend() && capture_scope.is_some() {
            gents_inference::rendered_request::load_scope_allocations(&lifecycle.access()?, request)
                .await?
        } else {
            Vec::new()
        };
        if let Some(scope) = capture_scope.as_mut() {
            let scope = std::sync::Arc::get_mut(scope)
                .context("fresh request capture scope unexpectedly shared")?;
            scope
                .restore_allocations(previous_scopes)
                .map_err(anyhow::Error::msg)?;
            if let Some(family) = &self.compaction_provider_family {
                scope.set_compaction_provider_family(family.clone());
            }
            scope.set_auxiliary_output_sink(stream_writer.auxiliary_output_sink(
                request.clone(),
                lifecycle.execution_generation()?.to_owned(),
                crate::turn::provider_input::ProviderInputProfile::resolve(
                    self.agent_config.backend_provider_kind,
                    self.agent_config.openai_wire_api,
                ),
            ));
        }
        Ok(capture_scope)
    }

    pub(super) async fn prepare_request_input(
        &self,
        lifecycle: &gents_session::request::lifecycle::RequestLifecycle,
        inputs: RequestInputs<'_>,
    ) -> Result<PreparedRequestInput> {
        let RequestInputs {
            request,
            agent_name,
            trace_attrs,
            resume_from_history,
            resume_same_request,
            ..
        } = inputs;
        self.spawn_conversation_title_generation(request);
        let selected_skill_ids = &request.input.selected_skill_ids;
        let skill_reminders_section = self
            .prompt_builder
            .selected_skill_reminder_section(selected_skill_ids);
        let overlay = gents_session::workspace::resolve_request_workspace_overlay_with_identity(
            &self.node,
            self.agent_config.agent_identity.as_ref(),
            request,
            lifecycle.execution_generation()?,
            self.tool_config.static_policy().bash.execution_mode
                == gents_session::command_policy::CommandExecutionMode::ArtifactWrite,
            self.operator_tool_root.as_deref(),
        )
        .await?;
        let frozen_instruction_manifest =
            gents_session::workspace::frozen_instruction_manifest_from_overlay(overlay.as_ref())
                .map(str::to_owned);
        let workspace = match overlay {
            Some(overlay) => gents_tools::runtime_context::ToolWorkspaceScope {
                runtime_home: None,
                workspace_cwd: Some(overlay.cwd),
                workspace_root: Some(overlay.root),
                workspace_authority: Some(overlay.authority),
                workspace_artifact: overlay.workspace_artifact,
            },
            None => gents_tools::runtime_context::ToolWorkspaceScope::cwd_only(
                gents_session::workspace::request_workspace_cwd(request),
            ),
        };
        let request_context_message = super::super::inference::render_request_context_message(
            &lifecycle.access()?,
            &self.tool_config,
            request,
            &workspace,
            frozen_instruction_manifest.as_deref(),
            skill_reminders_section,
        )
        .await?;
        let prompt = |folded: gents_session::request::lifecycle::queue::FoldedInput| -> Result<_> {
            Ok(crate::runtime::agent::loop_stream::FoldedPrompt {
                key: folded.key(),
                message: folded.message()?,
            })
        };
        let consumed_prompts =
            gents_session::request::lifecycle::queue::load_consumed_folded_inputs(
                &lifecycle.access()?,
                request,
            )
            .await?
            .into_iter()
            .map(prompt)
            .collect::<Result<Vec<_>>>()?;
        let selection = if resume_from_history {
            &[][..]
        } else {
            lifecycle.folded_selection()
        };
        let mut folded_prompts = consumed_prompts.clone();
        folded_prompts.extend(
            selection
                .iter()
                .cloned()
                .map(prompt)
                .collect::<Result<Vec<_>>>()?,
        );
        let timed = self.agent_config.message_time_mode
            != gents_protocol::message_time::MessageTimeMode::None;
        let mut message_times = rapidhash::RapidHashMap::default();
        let mut current_notices = Vec::new();
        let mut request_context_message = request_context_message;
        // A resumed request stored its context on its first attempt.
        if timed || !resume_same_request {
            let access = managed_agent_access(&self.node, &self.agent_config, &request.agent_did)?;
            let through = lifecycle.background_completion_input_through_sequence();
            // A resumed request's own rows are past what its claim snapshotted.
            let history_through = through.filter(|_| !resume_same_request);
            if timed {
                message_times = session::message_times::load(
                    &access,
                    &gents_protocol::session::SessionScope {
                        node_did: request.node_did.clone(),
                        session_id: request.session_id.clone(),
                        requester_did: request.requester_did.clone(),
                    },
                    history_through,
                )
                .await?;
            }
            if !resume_same_request {
                current_notices = super::super::wake_input::load(&access, request, through).await?;
                request_context_message = super::super::wake_input::with_status(
                    &access,
                    request,
                    request_context_message,
                    &current_notices
                        .iter()
                        .filter_map(|current| current.notice.as_ref())
                        .collect::<Vec<_>>(),
                )
                .await;
            }
        }
        let (built, replay, prior_file_activity, request_context_message) = self
            .assemble_prompt(
                lifecycle,
                inputs,
                PromptAssembly {
                    request_context_message: &request_context_message,
                    current_notices: &current_notices,
                    folded_prompts: &folded_prompts,
                    message_times: &message_times,
                },
            )
            .instrument(tracing::info_span!(
                "request.prepare_prompt",
                request_id = %request.request_id,
                session_id = %request.session_id,
                node_did = %request.node_did,
                agent_did = %agent_name,
                deadline_at = %trace_attrs.deadline_at,
                has_deadline = trace_attrs.has_deadline,
                request_hop = trace_attrs.request_hop,
                selected_skill_count = trace_attrs.selected_skill_count,
                workspace_cwd_set = trace_attrs.workspace_cwd_set,
            ))
            .await?;

        Ok(PreparedRequestInput {
            workspace,
            request_context_message,
            built,
            replay,
            prior_file_activity,
            consumed_prompts,
            folded_prompts,
            current_notices,
        })
    }

    async fn assemble_prompt(
        &self,
        lifecycle: &gents_session::request::lifecycle::RequestLifecycle,
        inputs: RequestInputs<'_>,
        assembly: PromptAssembly<'_>,
    ) -> Result<(
        BuiltPrompt,
        LoopReplayInput,
        compaction::FileActivity,
        Option<Message>,
    )> {
        let RequestInputs {
            request,
            request_commit_cid,
            agent_name,
            context_calibration,
            resume_same_request,
            ..
        } = inputs;
        for assembly_attempt in 0..=1 {
            let background_cutoff = lifecycle.background_completion_input_through_sequence();
            let compaction_access =
                managed_agent_access(&self.node, &self.agent_config, &request.agent_did)?;
            let compaction_state = session::load_prompt_compaction_state_with_access(
                &compaction_access,
                &request.session_id,
                &request.node_did,
                request.requester_did.as_deref(),
                background_cutoff,
            )
            .instrument(tracing::info_span!(
                "request.load_prompt_compaction_state",
                request_id = %request.request_id,
                session_id = %request.session_id,
                agent_did = %agent_name,
                compaction_entry_count = tracing::field::Empty,
                compacted_message_count = tracing::field::Empty,
                summary_count = tracing::field::Empty,
            ))
            .await?;
            let prior_cursor = compaction_state.compacted_through_sequence;
            let total_compacted_messages = compaction_state.total_messages_compacted;
            let compaction_generation = compaction_state.generation.clone();
            let compaction_generation_len = compaction_state.generation_len;
            let compaction_generation_is_latest = compaction_state.is_latest_generation;
            let prune_state = session::load_prompt_prune_state_with_access(
                &compaction_access,
                &request.session_id,
                &request.node_did,
                request.requester_did.as_deref(),
                background_cutoff,
                prior_cursor,
            )
            .await?;
            let (cache_evidence, newest_call_started_at) =
                crate::turn::completion_factory::load_session_cache_evidence(
                    &compaction_access,
                    &self.agent_config,
                    &request.node_did,
                    &request.session_id,
                )
                .await;
            if let Some(latest_prune) = prune_state.entries.last() {
                let prune_after_last_call = match (
                    chrono::DateTime::parse_from_rfc3339(latest_prune.created_at.trim())
                        .ok()
                        .map(|dt| dt.with_timezone(&chrono::Utc)),
                    newest_call_started_at,
                ) {
                    (Some(prune_at), Some(call_at)) => prune_at >= call_at,
                    _ => true,
                };
                let active_gen = prune_state.generation_len as u64;
                let anchor_gen = if prune_after_last_call {
                    active_gen.saturating_sub(1)
                } else {
                    active_gen
                };
                if !gents_loop::compaction::prune_cursor::anchor_compatible(anchor_gen, active_gen)
                {
                    context_calibration.invalidate_anchor();
                }
            }
            let provider_profile = crate::turn::provider_input::ProviderInputProfile::resolve(
                self.agent_config.backend_provider_kind,
                self.agent_config.openai_wire_api,
            );
            let mut sequenced_history = session::load_sequenced_history_for_request(
                &self.node,
                request,
                background_cutoff.filter(|_| !resume_same_request),
                prior_cursor,
                provider_profile,
                resume_same_request,
            )
            .instrument(tracing::info_span!(
                "request.load_active_history",
                request_id = %request.request_id,
                session_id = %request.session_id,
                agent_did = %agent_name,
                compacted_through_sequence = prior_cursor.map(i64::from),
                compacted_provider_messages_skipped = total_compacted_messages as i64,
                cursor_hit = prior_cursor.is_some(),
                history_message_count = tracing::field::Empty,
            ))
            .await?;
            super::super::wake_input::project_history(&mut sequenced_history)?;
            // A wake states the notifications it claimed; any other request
            // states those it is the first to send.
            let stated = if assembly.current_notices.is_empty() && !resume_same_request {
                super::super::wake_input::with_status(
                    &compaction_access,
                    request,
                    assembly.request_context_message.clone(),
                    &session::first_sent(&sequenced_history, |row| row.completion_notice.is_some())
                        .iter()
                        .filter_map(|row| row.completion_notice.as_ref())
                        .collect::<Vec<_>>(),
                )
                .await
            } else {
                assembly.request_context_message.clone()
            };
            let assembly = PromptAssembly {
                request_context_message: &stated,
                ..assembly
            };
            let protected_call_ids =
                load_protected_plugin_call_ids(&compaction_access, request, &sequenced_history)
                    .await;
            let mut effective_prune_cursor = prune_state.effective_prune_cursor;
            let prune_mode = self.agent_config.compaction_prune_mode();
            if prune_state.is_latest_generation
                && compaction_generation_is_latest
                && prune_mode != gents_loop::compaction::PruningMode::Off
            {
                let now_sec = u64::try_from(chrono::Utc::now().timestamp()).unwrap_or(0);
                let temperature =
                    gents_loop::compaction::prune_cursor::classify_cache(cache_evidence, now_sec);
                let active_request_min_seq = sequenced_history
                    .iter()
                    .filter(|row| {
                        row.request_doc_id.as_deref() == Some(request.doc_id.as_str())
                            || request
                                .retry_parent_request_doc_id
                                .as_deref()
                                .is_some_and(|parent| row.request_doc_id.as_deref() == Some(parent))
                    })
                    .map(|row| row.sequence)
                    .min();
                let keep_recent_tokens = self
                    .agent_config
                    .compaction
                    .as_ref()
                    .and_then(|config| config.keep_recent_tokens)
                    .and_then(|value| u64::try_from(value).ok())
                    .unwrap_or(compaction::ReductionOptions::default().keep_recent_tokens as u64);
                let candidate_rows = build_candidate_prune_rows(&sequenced_history);
                let candidate_seq = gents_loop::compaction::prune_cursor::candidate_prune_cursor(
                    &candidate_rows,
                    prior_cursor.map(u64::from),
                    effective_prune_cursor.map(u64::from),
                    active_request_min_seq.map(u64::from),
                    keep_recent_tokens,
                )
                .and_then(|seq| u32::try_from(seq).ok());

                if let Some(candidate_seq) = candidate_seq {
                    let prior_effective = match (prior_cursor, effective_prune_cursor) {
                        (Some(cc), Some(pp)) => Some(cc.max(pp)),
                        (Some(cc), None) => Some(cc),
                        (None, Some(pp)) => Some(pp),
                        (None, None) => None,
                    };
                    let (messages_pruned, bytes_reclaimed) = measure_prune_reclaim(
                        &sequenced_history,
                        resume_same_request,
                        &request.doc_id,
                        (prior_effective, candidate_seq),
                        &protected_call_ids,
                        assembly.message_times,
                        self.agent_config.replay_plaintext_reasoning,
                    )?;
                    let meets_floor =
                        gents_loop::compaction::prune_cursor::meets_cold_reclaim_floor(
                            bytes_reclaimed as u64,
                        );
                    let should_advance =
                        gents_loop::compaction::prune_cursor::should_advance_prune_cursor(
                            prune_mode,
                            resume_same_request,
                            temperature
                                == gents_loop::compaction::prune_cursor::CacheTemperature::Cold,
                            meets_floor,
                            true,
                        );
                    if should_advance {
                        match session::save_prune_entry_with_access(
                            &compaction_access,
                            session::NewSessionPrune {
                                agent_did: &request.agent_did,
                                session_id: &request.session_id,
                                node_did: &request.node_did,
                                requester_did: request.requester_did.as_deref(),
                                request_id: &request.request_id,
                                request_doc_id: &request.doc_id,
                                pruned_through_sequence: candidate_seq,
                                compaction_generation_len,
                                expected_prune_generation_len: prune_state.generation_len,
                                active_request_min_seq,
                                pair_safe: true,
                                messages_pruned,
                                bytes_reclaimed,
                            },
                        )
                        .await
                        {
                            Ok(entry) => {
                                effective_prune_cursor = Some(entry.pruned_through_sequence);
                                context_calibration.invalidate_anchor();
                                tracing::info!(
                                    request_id = %request.request_id,
                                    session_id = %request.session_id,
                                    prune_sequence = entry.sequence,
                                    pruned_through_sequence = entry.pruned_through_sequence,
                                    messages_pruned = entry.messages_pruned,
                                    bytes_reclaimed = entry.bytes_reclaimed,
                                    "committed sticky PruneEntry on cold prompt cache"
                                );
                            }
                            Err(error)
                                if session::StalePruneGeneration::occurs_in(error.as_ref())
                                    && assembly_attempt == 0 =>
                            {
                                tracing::info!(
                                    request_id = %request.request_id,
                                    session_id = %request.session_id,
                                    "prune or compaction generation advanced during prompt assembly; rebuilding from the winner"
                                );
                                continue;
                            }
                            Err(error)
                                if session::StalePruneGeneration::occurs_in(error.as_ref())
                                    || session::PruneBelowReclaimFloor::occurs_in(
                                        error.as_ref(),
                                    )
                                    || session::InvalidPruneCursor::occurs_in(error.as_ref()) =>
                            {
                                tracing::warn!(
                                    request_id = %request.request_id,
                                    session_id = %request.session_id,
                                    error = format!("{error:#}"),
                                    "skipping PruneEntry advance; continuing with prior prune cursor"
                                );
                            }
                            Err(error) => return Err(error),
                        }
                    }
                }
            }
            let durable_history = sequenced_history
                .iter()
                .map(|row| row.message.clone())
                .collect::<Vec<_>>();
            let canonical_prefix_is_stable = compaction::session_prefix_is_stable(&durable_history);
            let file_activity = compaction::history::extract_file_activity(&durable_history);
            if !file_activity.is_empty() {
                tracing::debug!(
                    agent_did = %self.agent_config.agent_did,
                    session_id = %request.session_id,
                    files_read = ?file_activity.files_read,
                    files_modified = ?file_activity.files_modified,
                    "files referenced in stripped history"
                );
            }
            let replay = crate::turn::provider_input::replay::owned_replay_input(
                self.node.clone(),
                request.clone(),
                request_commit_cid.clone(),
                gents_protocol::rendered_request::CaptureScopeKind::Inference,
                self.replay_issuer.clone(),
                provider_profile,
            );
            let provider_history =
                crate::turn::provider_input::replay::project_canonical_history_for_request(
                    &sequenced_history,
                    resume_same_request,
                    &request.doc_id,
                    effective_prune_cursor,
                    &protected_call_ids,
                    assembly.message_times,
                )?;

            let history = provider_history;
            let mut prior_file_activity = compaction::FileActivity {
                files_read: compaction_state.files_read,
                files_modified: compaction_state.files_modified,
                ..Default::default()
            };
            let summaries = compaction_state
                .summaries
                .into_iter()
                .map(compaction::bounded_summary)
                .collect::<Vec<_>>();

            let mut built = self
                .prompt_builder
                .build_for_request(&history, &summaries, request.input.withhold_ask)
                .instrument(tracing::info_span!(
                    "request.build_prompt",
                    request_id = %request.request_id,
                    session_id = %request.session_id,
                    agent_did = %agent_name,
                    history_messages = history.len(),
                    summary_count = summaries.len(),
                ))
                .await?;
            let complete_input_tokens = self
                .estimate_initial_provider_input(inputs, &built, assembly, &replay)
                .await?;
            let provider_budget = crate::turn::provider_input::budget::compaction_input_budget(
                self.agent_config.context_window,
                self.agent_config.compaction_threshold(),
                crate::turn::provider_input::budget::configured_output_ceiling(
                    crate::turn::completion_factory::effective_max_tokens(
                        self.agent_config.max_output_tokens,
                        self.agent_config.sampling.max_tokens,
                    ),
                ),
            );
            let context = context_calibration.context(complete_input_tokens);
            let reduction_admission =
                compaction::ReductionAdmission::for_context(context, provider_budget);
            let over_threshold = reduction_admission.is_some();
            let may_reduce = if over_threshold {
                let gate_open = canonical_prefix_is_stable;
                if !gate_open {
                    tracing::info!(
                        request_id = %request.request_id,
                        session_id = %request.session_id,
                        agent_did = %agent_name,
                        "compaction skipped: canonical provider prefix is not a stable turn boundary"
                    );
                }
                gate_open
            } else {
                false
            };
            if may_reduce {
                let admission =
                    reduction_admission.expect("may_reduce is true only for an admitted reduction");
                let Some((rebuilt, updated_file_activity)) = self
                    .reduce_and_rebuild(
                        lifecycle,
                        inputs,
                        SessionReduction {
                            replay: &replay,
                            provider_profile,
                            sequenced_history: &sequenced_history,
                            message_times: assembly.message_times,
                            compaction_access: &compaction_access,
                            compaction_generation: &compaction_generation,
                            compaction_generation_is_latest,
                            prior_cursor,
                            assembly_attempt,
                            prior_file_activity: &prior_file_activity,
                        },
                        admission,
                        history,
                        summaries,
                    )
                    .await?
                else {
                    continue;
                };
                built = rebuilt;
                prior_file_activity = updated_file_activity;
            }

            return Ok::<_, anyhow::Error>((built, replay, prior_file_activity, stated));
        }
        unreachable!("bounded prompt assembly retry returns")
    }

    async fn reduce_and_rebuild(
        &self,
        lifecycle: &gents_session::request::lifecycle::RequestLifecycle,
        inputs: RequestInputs<'_>,
        reduction: SessionReduction<'_>,
        admission: compaction::ReductionAdmission,
        mut history: Vec<TaggedMessage>,
        mut summaries: Vec<String>,
    ) -> Result<Option<(BuiltPrompt, compaction::FileActivity)>> {
        let RequestInputs {
            request,
            agent_name,
            aggregate_token_budget,
            context_calibration,
            effective_seed,
            admission: admission_context,
            capture,
            files,
            ..
        } = inputs;
        let SessionReduction {
            replay,
            provider_profile,
            sequenced_history,
            message_times,
            compaction_access,
            compaction_generation,
            compaction_generation_is_latest,
            prior_cursor,
            assembly_attempt,
            prior_file_activity,
        } = reduction;
        let prior_provider_prefix = 0;
        let mut options = self.compaction_options_for_request(
            lifecycle.claimed_deadline_at(),
            aggregate_token_budget.clone(),
            effective_seed,
            context_calibration.clone(),
            self.compaction_provider_params(request).await?,
        );
        options.configuration_guard = inputs.in_flight_selection.configuration_guard();
        options.keep_oversized_summary = true;
        options.prior_file_activity = prior_file_activity.clone();
        options.prior_checkpoint = (!summaries.is_empty())
            .then(|| gents_loop::prompt::join_compaction_summaries(&summaries));
        let pre_split = compaction::pre_split_action(options.mode);
        let projected = match pre_split {
            compaction::PreSplitAction::StripAll => provider_view_tagged(history)?,
            compaction::PreSplitAction::KeepToolResults => sanitize_tagged_history(history)?,
        };
        let message_time_mode = self.agent_config.message_time_mode;
        let projected_native =
            provider_messages_with_time(provider_profile, message_time_mode, &projected);
        options.keep_recent_tokens = self.compactor.retention_target(
            options.keep_recent_tokens,
            &projected_native,
            admission,
            &options,
            self.agent_config.context_window,
        )?;
        let sequence_rows = sequenced_history
            .iter()
            .map(|row| {
                (
                    row.sequence,
                    gents_loop::provider_input::message_time::project_message(
                        &row.message,
                        message_time_mode,
                        message_times.get(&row.document_id).copied(),
                    ),
                )
            })
            .collect::<Vec<_>>();
        let kept = |index: usize, cursor: u32| {
            let row = &sequenced_history[index];
            session::kept_after(row.sequence, row.held.as_ref(), cursor)
        };
        // Without a moved notice every split has its cursor.
        if sequenced_history.iter().any(|row| row.held.is_some()) {
            options.unsplittable = compaction::splits_without_cursor(
                provider_profile,
                &sequence_rows,
                |index| sequenced_history[index].completion_notice.is_some(),
                kept,
            );
        }
        options.provider_call.admission = Some(admission_context.for_call(CallKind::Compaction, 1));
        options.provider_call.capture = capture.cloned();
        options.provider_call.files = Some(files.clone());
        let result = {
            let _compacting = (inputs.observation)().map(|owner| owner.begin_compaction());
            self.compactor
                .reduce(
                    projected_native.clone(),
                    self.agent_config.context_window,
                    &options,
                    admission,
                )
                .await?
        };

        // The seeded anchor described the unreduced history.
        context_calibration.invalidate_anchor();
        history = if let Some(exact) = result.exact_reduction() {
            anyhow::ensure!(
                projected_native
                    == exact
                        .compacted_prefix
                        .iter()
                        .chain(exact.retained_suffix)
                        .cloned()
                        .collect::<Vec<_>>(),
                "session reduction changed its exact provider source"
            );
            let (prefix, suffix) = projected.split_at(exact.compacted_prefix.len());
            let associations =
                gents_session::session::provider_context_reduction::ReplayAssociations::from_tagged_split(
                    replay.required.clone(),
                    prefix,
                    suffix,
                    &[],
                );
            let native = crate::runtime::agent::loop_stream::association_reduction_with_time(
                provider_profile,
                message_time_mode,
                &projected,
                exact,
            )?;
            gents_session::session::provider_context_reduction::validate_replay_associations(
                &associations,
                native.exact().compacted_prefix,
                &[],
                native.exact().retained_suffix,
                &request.doc_id,
            )?;
            suffix.to_vec()
        } else if result.cannot_fit() {
            // Nothing here to reduce: the loop's own budget check states why.
            projected
        } else {
            let expected = result.provider_messages()?;
            let (repaired, repaired_native) = match pre_split {
                compaction::PreSplitAction::StripAll => (projected, projected_native),
                compaction::PreSplitAction::KeepToolResults => {
                    let stripped = provider_view_tagged(projected)?;
                    let native =
                        provider_messages_with_time(provider_profile, message_time_mode, &stripped);
                    (stripped, native)
                }
            };
            anyhow::ensure!(
                repaired_native == expected,
                "provider repair changed its sourced projection"
            );
            repaired
        };
        if let Some(exact) = result.exact_reduction() {
            let compacted_through_sequence = compaction::session_cursor_for_reduction(
                provider_profile,
                &sequence_rows,
                kept,
                prior_provider_prefix,
                exact,
            )?
            // A prefix of held notices alone advances nothing.
            .filter(|cursor| prior_cursor.is_none_or(|prior| *cursor > prior));
            // A digest is rebuilt from the history when next needed, so it
            // never becomes the session's checkpoint.
            if result.digest {
                tracing::info!(
                    request_id = %request.request_id,
                    session_id = %request.session_id,
                    "using a request-local digest; no summary of this session prefix is stored"
                );
            } else if let (true, Some(compacted_through_sequence)) =
                (compaction_generation_is_latest, compacted_through_sequence)
            {
                match session::save_exact_compaction_entry(
                    compaction_access,
                    session::NewExactSessionCompaction {
                        agent_did: &request.agent_did,
                        session_id: &request.session_id,
                        node_did: &request.node_did,
                        requester_did: request.requester_did.as_deref(),
                        request_id: &request.request_id,
                        request_doc_id: &request.doc_id,
                        files_read: &result.files_read,
                        files_modified: &result.files_modified,
                        compacted_through_sequence,
                        original_tokens: result.original_token_estimate,
                        compacted_tokens: result.compacted_token_estimate,
                        expected_generation: compaction_generation,
                    },
                    exact,
                )
                .await
                {
                    Ok(_) => {}
                    Err(error)
                        if gents_session::session::StaleCompactionGeneration::occurs_in(
                            error.as_ref(),
                        ) && assembly_attempt == 0 =>
                    {
                        tracing::info!(
                            request_id = %request.request_id,
                            session_id = %request.session_id,
                            "compaction generation advanced during prompt assembly; rebuilding from the winner"
                        );
                        return Ok(None);
                    }
                    Err(error)
                        if gents_session::session::StaleCompactionGeneration::occurs_in(
                            error.as_ref(),
                        ) =>
                    {
                        tracing::warn!(
                            request_id = %request.request_id,
                            session_id = %request.session_id,
                            "compaction generation advanced twice; using the verified request-local compaction without appending it"
                        );
                    }
                    Err(error) => return Err(error),
                }
            } else if compacted_through_sequence.is_none() {
                tracing::warn!(
                    request_id = %request.request_id,
                    session_id = %request.session_id,
                    provider_prefix = prior_provider_prefix
                        .saturating_add(exact.compacted_prefix.len()),
                    "using non-durable request-local compaction because no canonical session cursor could be proven"
                );
            } else {
                tracing::info!(
                    request_id = %request.request_id,
                    session_id = %request.session_id,
                    "using request-local compaction for an older background snapshot"
                );
            }
            // The digest is already sized to the budget.
            summaries = vec![if result.digest {
                exact.checkpoint.to_owned()
            } else {
                compaction::bounded_summary(exact.checkpoint.to_owned())
            }];
        }

        let built = self
            .prompt_builder
            .build_for_request(&history, &summaries, request.input.withhold_ask)
            .instrument(tracing::info_span!(
                "request.build_prompt",
                request_id = %request.request_id,
                session_id = %request.session_id,
                agent_did = %agent_name,
                history_messages = history.len(),
                summary_count = summaries.len(),
                compacted = true,
            ))
            .await?;
        Ok(Some((
            built,
            compaction::FileActivity {
                files_read: result.files_read,
                files_modified: result.files_modified,
                commands_run: result.commands_run,
            },
        )))
    }
}

fn is_direct_non_plugin_tool(name: &str) -> bool {
    gents_protocol::tool_names::NATIVE_TOOL_NAMES.contains(&name)
        || gents_protocol::tool_names::META_TOOL_NAMES.contains(&name)
        || matches!(
            name,
            "load_skill"
                | gents_protocol::goal_names::GOAL_TOOL_NAME
                | gents_protocol::tool_names::MEMORY_TOOL_NAME
                | gents_protocol::tool_names::SESSION_HISTORY_TOOL_NAME
                | gents_protocol::tool_names::AGENT_TOOL_NAME
                | gents_protocol::tool_names::PROCESS_TOOL_NAME
                | gents_protocol::tool_names::CONFIG_TOOL_NAME
                | gents_protocol::tool_names::DB_TOOL_NAME
                | gents_protocol::tool_names::LSP_TOOL_NAME
                | gents_protocol::tool_names::CONTEXT_BUDGET_TOOL_NAME
                | gents_protocol::tool_names::EXTERNAL_IMPORT_TOOL_NAME
        )
}

async fn load_protected_plugin_call_ids(
    access: &gents_store::config_client::ConfigAccess,
    request: &AgentRequest,
    rows: &[session::SequencedMessage],
) -> rapidhash::RapidHashSet<String> {
    use gents_inference::llm::message::AssistantContent;

    let mut plugin_call_ids = Vec::new();
    for row in rows {
        if let Message::Assistant { content, .. } = &row.message {
            for item in content {
                if let AssistantContent::ToolCall(tc) = item {
                    if !is_direct_non_plugin_tool(&tc.function.name) {
                        plugin_call_ids.push(tc.id.clone());
                    }
                }
            }
        }
    }
    let mut protected = rapidhash::RapidHashSet::default();
    if plugin_call_ids.is_empty() {
        return protected;
    }
    match session::load_plugin_child_tool_names(
        access,
        &request.node_did,
        &request.session_id,
        request.requester_did.as_deref(),
        &plugin_call_ids,
    )
    .await
    {
        Ok(children_by_parent) => {
            for (parent_call_id, child_tools) in children_by_parent {
                if child_tools
                    .iter()
                    .any(|name| gents_tools::surface::is_prune_protected_tool(name))
                {
                    protected.insert(parent_call_id);
                }
            }
        }
        Err(error) => {
            tracing::warn!(
                request_id = %request.request_id,
                session_id = %request.session_id,
                error = format!("{error:#}"),
                "failed to load plugin child tool names for prune protection; protecting plugin calls fail-closed"
            );
            protected.extend(plugin_call_ids);
        }
    }
    protected
}

fn serialized_message_bytes(message: &Message) -> usize {
    serde_json::to_vec(message)
        .map(|bytes| bytes.len())
        .unwrap_or(0)
}

fn build_candidate_prune_rows(
    rows: &[session::SequencedMessage],
) -> Vec<gents_loop::compaction::prune_cursor::CandidateRow> {
    use gents_inference::llm::message::{AssistantContent, UserContent};
    use gents_loop::compaction::prune_cursor::{CandidateRow, CandidateRowKind};

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let sequence = u64::from(row.sequence);
        let message = gents_loop::provider_input::stand_in(&row.message);
        let tokens = (serialized_message_bytes(&message) / 4).max(1) as u64;
        if row.is_runtime_context {
            out.push(CandidateRow {
                sequence,
                kind: CandidateRowKind::RuntimeContext,
                tokens,
            });
            continue;
        }
        match &row.message {
            Message::Assistant { content, .. } => {
                let call_ids: Vec<String> = content
                    .iter()
                    .filter_map(|item| match item {
                        AssistantContent::ToolCall(tc) => Some(tc.id.clone()),
                        _ => None,
                    })
                    .collect();
                let kind = if call_ids.is_empty() {
                    CandidateRowKind::Ordinary
                } else {
                    CandidateRowKind::AssistantCalls(call_ids)
                };
                out.push(CandidateRow {
                    sequence,
                    kind,
                    tokens,
                });
            }
            Message::User { content } => {
                let result_ids: Vec<String> = content
                    .iter()
                    .filter_map(|item| match item {
                        UserContent::ToolResult(tr) => Some(tr.id.clone()),
                        _ => None,
                    })
                    .collect();
                if result_ids.is_empty() {
                    out.push(CandidateRow {
                        sequence,
                        kind: CandidateRowKind::Ordinary,
                        tokens,
                    });
                } else {
                    for (index, id) in result_ids.into_iter().enumerate() {
                        out.push(CandidateRow {
                            sequence,
                            kind: CandidateRowKind::ToolResult(id),
                            tokens: if index == 0 { tokens } else { 0 },
                        });
                    }
                }
            }
            Message::System { .. } => {
                out.push(CandidateRow {
                    sequence,
                    kind: CandidateRowKind::Ordinary,
                    tokens,
                });
            }
        }
    }
    out
}

fn measure_prune_reclaim(
    rows: &[session::SequencedMessage],
    resume_same_request: bool,
    current_request_doc_id: &str,
    (prior_effective, candidate_seq): (Option<u32>, u32),
    protected_call_ids: &rapidhash::RapidHashSet<String>,
    message_times: &rapidhash::RapidHashMap<String, gents_protocol::message_time::MessageTime>,
    replay_plaintext_reasoning: bool,
) -> Result<(u32, usize)> {
    let mut before = crate::turn::provider_input::replay::project_canonical_history_for_request(
        rows,
        resume_same_request,
        current_request_doc_id,
        prior_effective,
        protected_call_ids,
        message_times,
    )?;
    let mut after = crate::turn::provider_input::replay::project_canonical_history_for_request(
        rows,
        resume_same_request,
        current_request_doc_id,
        Some(candidate_seq),
        protected_call_ids,
        message_times,
    )?;
    if replay_plaintext_reasoning {
        gents_loop::loop_stream::retain_plaintext_reasoning(
            &mut before,
            Some(current_request_doc_id),
            None,
            true,
        );
        gents_loop::loop_stream::retain_plaintext_reasoning(
            &mut after,
            Some(current_request_doc_id),
            None,
            true,
        );
    }
    let mut messages_pruned = 0u32;
    let mut bytes_reclaimed = 0usize;
    for ((row, before_row), after_row) in rows.iter().zip(before.iter()).zip(after.iter()) {
        if prior_effective.is_some_and(|prior| row.sequence <= prior)
            || row.sequence > candidate_seq
        {
            continue;
        }
        if row.is_runtime_context && !after_row.current_request_context {
            messages_pruned = messages_pruned.saturating_add(1);
            bytes_reclaimed =
                bytes_reclaimed.saturating_add(serialized_message_bytes(&before_row.message));
        } else if before_row.message != after_row.message {
            let before_bytes = serialized_message_bytes(&before_row.message);
            let after_bytes = serialized_message_bytes(&after_row.message);
            messages_pruned = messages_pruned.saturating_add(1);
            bytes_reclaimed =
                bytes_reclaimed.saturating_add(before_bytes.saturating_sub(after_bytes));
        }
    }
    Ok((messages_pruned, bytes_reclaimed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_inference::llm::message::UserContent;
    use gents_protocol::request_input::RequestAttachment;

    #[test]
    fn a_file_row_ends_the_protected_tail_as_its_bytes_did() {
        let file =
            RequestAttachment::from_bytes("report.pdf", &[&b"%PDF-"[..], &[7; 60_000]].concat())
                .unwrap();
        let rows = |part: UserContent| {
            let conversation = [
                Message::user("first"),
                Message::assistant("answer"),
                Message::User {
                    content: vec![UserContent::text("read this"), part],
                },
                Message::assistant("read"),
            ];
            let rows = conversation
                .into_iter()
                .zip(1..)
                .map(|(message, sequence)| session::SequencedMessage {
                    completion_notice: None,
                    held: None,
                    document_id: format!("header-{sequence}"),
                    provider_source: None,
                    canonical_header_doc_id: None,
                    request_doc_id: None,
                    is_runtime_context: false,
                    block_indices: Vec::new(),
                    sequence,
                    message,
                    user_request_doc_id: None,
                })
                .collect::<Vec<_>>();
            build_candidate_prune_rows(&rows)
        };
        let inline = rows(file.to_content());
        let named = rows(file.freeze().unwrap().reference().to_content());
        assert_eq!(named, inline);
        let keep_recent_tokens = 10_000;
        assert!(inline[2].tokens > keep_recent_tokens);
        assert_eq!(
            gents_loop::compaction::prune_cursor::candidate_prune_cursor(
                &named,
                None,
                None,
                None,
                keep_recent_tokens,
            ),
            Some(2)
        );
    }
}
