use anyhow::Result;
use tracing::Instrument;

use super::{AgentDaemon, HandleRequestOutcome, RequestInterruptionSource};
use gents_loop::loop_stream::TaggedMessage;
use gents_loop::provider_call::admission::AdmissionCallContext;
use gents_observe::observe::runtime_trace::RequestTraceAttrs;

pub(super) mod prepare;

/// Keep polling the interrupt while a stream item is being persisted.
/// Cancellation propagates to the provider and tools, but the owner still
/// finishes its in-flight write and drains the received turn.
async fn run_until_drained<T>(
    mut interrupt: nuclei::sync::watch::Receiver<
        Option<gents_session::request::interrupt::InterruptIntent>,
    >,
    token: &nuclei::sync::CancellationToken,
    work: impl std::future::Future<Output = T>,
) -> T {
    let mut work = std::pin::pin!(work);
    nuclei::select! {
        biased;
        () = wait_for_interrupt(&mut interrupt) => {
            token.cancel();
            work.await
        }
        result = &mut work => result,
    }
}

/// Waits until an actual `InterruptIntent` is observed on `interrupt_rx`.
/// Channel closure with `None` (e.g. when the interrupt observer exits on
/// graceful shutdown) pends forever instead of firing a spurious interrupt.
pub(super) async fn wait_for_interrupt(
    interrupt_rx: &mut nuclei::sync::watch::Receiver<
        Option<gents_session::request::interrupt::InterruptIntent>,
    >,
) {
    loop {
        if interrupt_rx.borrow_and_update().is_some() {
            return;
        }
        if interrupt_rx.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

/// Waits until graceful shutdown is signalled (`true`). Ignores spurious
/// `false` notifications and never fires if the sender is dropped while `false`.
pub(super) async fn wait_for_shutdown(shutdown: &mut nuclei::sync::watch::Receiver<bool>) {
    loop {
        if *shutdown.borrow() {
            return;
        }
        if shutdown.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

pub(super) enum PreparationOutcome<T> {
    Ready(T),
    Interrupted,
    Shutdown,
}

/// Like [`prepare_unless_interrupted`], also stopping on graceful shutdown with
/// user interruption strictly prioritized over shutdown.
pub(super) async fn prepare_unless_stopped<T>(
    interrupt_rx: &mut nuclei::sync::watch::Receiver<
        Option<gents_session::request::interrupt::InterruptIntent>,
    >,
    shutdown: &mut nuclei::sync::watch::Receiver<bool>,
    preparation: impl std::future::Future<Output = T>,
) -> PreparationOutcome<T> {
    if interrupt_rx.borrow_and_update().is_some() {
        return PreparationOutcome::Interrupted;
    }
    if *shutdown.borrow() {
        return PreparationOutcome::Shutdown;
    }
    nuclei::select! {
        biased;
        () = wait_for_interrupt(interrupt_rx) => PreparationOutcome::Interrupted,
        () = wait_for_shutdown(shutdown) => PreparationOutcome::Shutdown,
        result = preparation => PreparationOutcome::Ready(result),
    }
}

/// Callers must flush received auxiliary output after interruption. The future
/// must not own a recorded host command (task hook, tool call) or a terminal
/// transaction, whose completion has separate drain and fencing obligations;
/// an unrecorded managed process is killed with its group when dropped.
pub(super) async fn prepare_unless_interrupted<T>(
    interrupt_rx: &mut nuclei::sync::watch::Receiver<
        Option<gents_session::request::interrupt::InterruptIntent>,
    >,
    preparation: impl std::future::Future<Output = T>,
) -> Option<T> {
    if interrupt_rx.borrow_and_update().is_some() {
        return None;
    }
    nuclei::select! {
        biased;
        () = wait_for_interrupt(interrupt_rx) => None,
        result = preparation => Some(result),
    }
}

pub(super) async fn flush_received_preparation_partial(
    capture: Option<&std::sync::Arc<gents_inference::rendered_request::scope::RequestCaptureScope>>,
    context: &str,
) -> Result<()> {
    match nuclei::time::timeout(
        gents_store::config_client::EMBEDDED_TRANSACTION_STORAGE_STEP_TIMEOUT,
        gents_inference::rendered_request::scope::flush_received_auxiliary_partial(capture),
    ).await {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(error)) => Err(super::ShutdownDrainFailure {
            reason: format!(
                "{context} partial output persistence failed: {}",
                gents_protocol::error_chain::ErrorChain(&error)
            ),
        }.into()),
        Err(_) => Err(super::ShutdownDrainFailure {
            reason: format!("{context} partial output persistence exceeded the embedded storage-step deadline; commit outcome must be recovered from durable state"),
        }.into()),
    }
}

impl AgentDaemon {
    /// Size the exact first-turn provider request for session-compaction
    /// admission through the owned loop's assembly owner. The loop remains the
    /// sole final legality authority.
    async fn estimate_initial_provider_input(
        &self,
        inputs: prepare::RequestInputs<'_>,
        built: &crate::turn::prompt::BuiltPrompt,
        assembly: prepare::PromptAssembly<'_>,
        replay: &gents_loop::loop_stream::LoopReplayInput,
    ) -> Result<usize> {
        let prepare::RequestInputs {
            request,
            aggregate_token_budget,
            resume_from_history,
            files,
            ..
        } = inputs;
        let prepare::PromptAssembly {
            request_context_message,
            folded_prompts,
            wake_notifications,
            ..
        } = assembly;
        let request_context_message = request_context_message.as_ref();
        let mut config = crate::turn::completion_factory::loop_config_for_request(
            &self.agent_config,
            built.preamble.clone(),
            request,
            aggregate_token_budget.clone(),
            self.loop_tools.len(),
            self.account_hops,
        )?;
        config.configuration_guard = inputs.in_flight_selection.configuration_guard();
        config.provider_call.files = Some(files.clone());
        let provider_history = built.messages.clone();
        let has_stored_context = provider_history
            .iter()
            .any(|row| row.current_request_context);
        let (provider_history, prompt) = super::inference::request_entry(
            provider_history,
            &request.input.authored_message(&request.content)?,
            resume_from_history,
            request_context_message,
            has_stored_context,
            wake_notifications,
        )?;
        let mut provider_history = gents_loop::loop_stream::stored_history(
            gents_loop::loop_stream::HistoryReader::AdmissionEstimate,
            provider_history,
            |row| row.is_runtime_context,
            |row| row.current_request_context,
            |row| row.covered_by_prune_cursor,
        );
        let mut new_messages = gents_loop::loop_stream::assemble_new_messages(
            if resume_from_history {
                None
            } else {
                request_context_message.cloned()
            },
            prompt,
        );
        new_messages.extend(
            folded_prompts
                .iter()
                .map(|folded| TaggedMessage::unassociated(folded.message.clone())),
        );
        let assembled = {
            let _estimate_seed = replay.arm_estimate_seed();
            gents_loop::loop_stream::assemble_provider_request(
                &mut provider_history,
                &mut new_messages,
                self.loop_tools.as_ref(),
                &config,
                replay,
            )
            .await
        };
        let provider_request = assembled.map_err(anyhow::Error::new)?;
        Ok(config
            .provider_input_counter
            .estimate_request(&provider_request)?)
    }

    pub(super) async fn handle_request(
        &mut self,
        lifecycle: &mut gents_session::request::lifecycle::RequestLifecycle,
        stream_writer: &gents_session::request::streaming::DefraStreamWriter,
        mut shutdown: nuclei::sync::watch::Receiver<bool>,
        mut interrupt_rx: nuclei::sync::watch::Receiver<
            Option<gents_session::request::interrupt::InterruptIntent>,
        >,
        worker: Option<&std::sync::Arc<crate::runtime::agent::worker_capacity::WorkerLease>>,
    ) -> Result<HandleRequestOutcome> {
        let request_token = nuclei::sync::CancellationToken::new();
        let request = lifecycle.request().clone();
        let effective_sampling = self.agent_config.sampling;
        effective_sampling.validate_for_provider(
            self.agent_config.backend_provider_kind,
            self.agent_config.openai_wire_api,
        )?;
        let effective_seed = effective_sampling.seed;
        let admitted = self.load_admission(&request, lifecycle.resumed_from_backend());
        let admitted =
            match prepare_unless_stopped(&mut interrupt_rx, &mut shutdown, admitted).await {
                PreparationOutcome::Ready(admitted) => admitted,
                PreparationOutcome::Interrupted => {
                    return Ok(HandleRequestOutcome::Interrupted(
                        RequestInterruptionSource::Claimed,
                    ));
                }
                PreparationOutcome::Shutdown => {
                    return Ok(HandleRequestOutcome::Shutdown(anyhow::anyhow!(
                        "shutdown requested before inference"
                    )));
                }
            };
        let prepare::LoadedAdmission {
            resume_from_history,
            resume_same_request,
            aggregate_token_budget,
            context_calibration,
            last_call_seq,
        } = admitted?;
        let trace_attrs = RequestTraceAttrs::from_request(&request);
        let agent_name = self.agent_config.agent_did.clone();
        let admission_context = AdmissionCallContext::for_request(
            &request,
            lifecycle.agent_did(),
            lifecycle.backend_id(),
        )
        .resumed_after(last_call_seq);
        // One capture scope for the whole request: the pre-request compaction
        // summarizer issues real provider calls whose input is the entire
        // pre-truncated transcript, so capturing only the inference loop left
        // those calls with no capture scope and no durable record. It must
        // stay a single scope instance: the per-kind sequence keeping the
        // inference loop, the summarizer, and its JSON fallback from colliding
        // on `(turn 0, attempt 0)` lives in the scope.
        let request_commit_cid = lifecycle
            .request_commit_cid()
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "claimed AgentRequest {} has no exact DefraDB commit CID",
                    request.doc_id
                )
            })?
            .to_string();
        let capture_scope = self
            .request_capture_scope(&request, lifecycle, stream_writer, &request_commit_cid)
            .await?;
        let handled = async {
            let response_agent_did = lifecycle.agent_did().to_string();
            lifecycle
                .begin_owned_execution(stream_writer)
                .instrument(tracing::info_span!(
                    "request.begin_response",
                    request_id = %request.request_id,
                    session_id = %request.session_id,
                    node_did = %request.node_did,
                    agent_did = %response_agent_did,
                    request_hop = trace_attrs.request_hop,
                ))
                .await?;
            let in_flight_selection =
                std::sync::Arc::new(super::in_flight_selection::InFlightSelection::new(
                    self.agent_config.clone(),
                    request.clone(),
                    self.slot_generation,
                    self.tool_rebinding
                        .as_ref()
                        .map(|source| source.active_snapshots.clone()),
                    lifecycle.claimed_deadline_at(),
                    request_token.clone(),
                    shutdown.clone(),
                ));
            let files = std::sync::Arc::new(gents_loop::request_files::RequestFiles::new(
                std::sync::Arc::new(super::attachment_source::SessionAttachments::new(
                    super::managed_agent_access(
                        &self.node,
                        &self.agent_config,
                        &request.agent_did,
                    )?,
                    request.node_did.clone(),
                    request.session_id.clone(),
                )),
            ));
            let inputs = prepare::RequestInputs {
                request: &request,
                request_commit_cid: &request_commit_cid,
                agent_name: &agent_name,
                trace_attrs: &trace_attrs,
                aggregate_token_budget: &aggregate_token_budget,
                context_calibration: &context_calibration,
                effective_seed,
                resume_from_history,
                resume_same_request,
                admission: &admission_context,
                capture: capture_scope.as_ref(),
                files: &files,
                in_flight_selection: &in_flight_selection,
                worker,
            };
            let preparation = self.prepare_request_input(&*lifecycle, inputs);
            let prepared =
                match prepare_unless_stopped(&mut interrupt_rx, &mut shutdown, preparation).await {
                    PreparationOutcome::Ready(prepared) => prepared,
                    PreparationOutcome::Interrupted => {
                        flush_received_preparation_partial(
                            capture_scope.as_ref(),
                            "interrupted request preparation",
                        )
                        .await?;
                        return Ok(HandleRequestOutcome::Interrupted(
                            RequestInterruptionSource::Preparation,
                        ));
                    }
                    PreparationOutcome::Shutdown => {
                        flush_received_preparation_partial(
                            capture_scope.as_ref(),
                            "shutdown during request preparation",
                        )
                        .await?;
                        if interrupt_rx.borrow().is_some() {
                            return Ok(HandleRequestOutcome::Interrupted(
                                RequestInterruptionSource::Preparation,
                            ));
                        }
                        return Ok(HandleRequestOutcome::Shutdown(anyhow::anyhow!(
                            "shutdown requested during request preparation"
                        )));
                    }
                };
            let prepared = match prepared {
                Ok(prepared) => prepared,
                Err(error)
                    if gents_loop::loop_stream::ProviderConfigurationGuardError::in_chain(
                        error.as_ref(),
                    )
                    .is_some() =>
                {
                    return Ok(HandleRequestOutcome::ConfigurationUnavailable(error));
                }
                Err(error) => return Err(error),
            };

            let inference_agent_did = lifecycle.agent_did().to_string();
            let inference_backend_id = lifecycle.backend_id().to_string();
            let inference_interrupt = interrupt_rx.clone();
            let work = self
                .run_inference(
                    lifecycle,
                    stream_writer,
                    super::inference::RequestSignals {
                        shutdown: &mut shutdown,
                        interrupt_rx: &mut interrupt_rx,
                        request_token: &request_token,
                    },
                    inputs,
                    prepared,
                )
                .instrument(tracing::info_span!(
                    "request.run_inference",
                    request_id = %request.request_id,
                    session_id = %request.session_id,
                    node_did = %request.node_did,
                    agent_did = %inference_agent_did,
                    backend_id = %inference_backend_id,
                    deadline_at = %trace_attrs.deadline_at,
                    has_deadline = trace_attrs.has_deadline,
                    request_hop = trace_attrs.request_hop,
                    selected_skill_count = trace_attrs.selected_skill_count,
                    workspace_cwd_set = trace_attrs.workspace_cwd_set,
                ));
            let result = run_until_drained(inference_interrupt, &request_token, work).await;

            // A failed or timed-out graceful drain has an uncertain durable
            // extent: do not claim the received bytes were saved.
            if result
                .as_ref()
                .err()
                .is_some_and(super::ShutdownDrainFailure::occurs_in)
            {
                return result;
            }

            resolve_inference_outcome(lifecycle, &request, &request_token, &interrupt_rx, result)
                .await
        };

        Box::pin(handled).await
    }
}

async fn resolve_inference_outcome(
    lifecycle: &gents_session::request::lifecycle::RequestLifecycle,
    request: &gents_protocol::row::AgentRequest,
    request_token: &nuclei::sync::CancellationToken,
    interrupt_rx: &nuclei::sync::watch::Receiver<
        Option<gents_session::request::interrupt::InterruptIntent>,
    >,
    result: Result<HandleRequestOutcome>,
) -> Result<HandleRequestOutcome> {
    let interrupt_access = lifecycle.access()?;
    let token_was_cancelled = request_token.is_cancelled();
    let watched_interrupt = { interrupt_rx.borrow().clone() };
    let interrupt_at = if token_was_cancelled {
        if let Some(intent) = watched_interrupt {
            Some(intent.at.to_rfc3339())
        } else {
            gents_session::request::interrupt::request_interrupted_at_by_doc_id_with_access(
                &interrupt_access,
                &request.doc_id,
            )
            .await?
        }
    } else if let Some(intent) = watched_interrupt {
        request_token.cancel();
        Some(intent.at.to_rfc3339())
    } else {
        let persisted =
            gents_session::request::interrupt::request_interrupted_at_by_doc_id_with_access(
                &interrupt_access,
                &request.doc_id,
            )
            .await?;
        if persisted.is_some() {
            request_token.cancel();
        }
        persisted
    };

    if token_was_cancelled && interrupt_at.is_none() {
        tracing::warn!(
            request_id = %lifecycle.request().request_id,
            "request_token was cancelled without an interrupt latch; \
             treating as failure rather than interrupt"
        );
        return Ok(HandleRequestOutcome::FailedAfterResponse(anyhow::anyhow!(
            "request_token cancelled without interrupt latch"
        )));
    }

    if let Some(interrupt_at) = interrupt_at {
        if !request_token.is_cancelled() {
            request_token.cancel();
        }
        if interrupt_at.trim().is_empty() {
            tracing::warn!(
                request_id = %lifecycle.request().request_id,
                "request_token was cancelled without an interrupt latch; \
                 treating as failure rather than interrupt"
            );
            return Ok(HandleRequestOutcome::FailedAfterResponse(anyhow::anyhow!(
                "request_token cancelled without interrupt latch"
            )));
        }

        tracing::info!(
            request_id = %lifecycle.request().request_id,
            interrupt_at = %interrupt_at,
            "interrupt.flow"
        );
        return Ok(HandleRequestOutcome::Interrupted(
            RequestInterruptionSource::Inference,
        ));
    }

    result
}

#[cfg(test)]
mod cancellation_tests {
    use super::run_until_drained;
    use gents_session::request::interrupt::InterruptIntent;
    use nuclei::sync::{oneshot, watch, CancellationToken};

    #[nuclei::test(start_paused = true)]
    async fn provider_cancels_while_the_owner_still_has_a_write_to_drain() {
        let trace: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../proofs/tla/generated/traces/MCInterruptDeliveryStall.json"
        ))
        .unwrap();
        let steps = trace["steps"].as_array().unwrap();
        assert_eq!(
            steps
                .iter()
                .map(|step| step["action"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["Commit", "Read"]
        );
        assert_eq!(steps[1]["before"]["writing"], true);
        let (tx, rx) = watch::channel(None);
        let token = CancellationToken::new();
        let child = token.child_token();
        let (writing, started) = oneshot::channel();
        let (finish, pending) = oneshot::channel();
        let start = nuclei::time::Instant::now();
        let owner = nuclei::spawn(async move {
            run_until_drained(rx, &token, async {
                writing.send(()).unwrap();
                pending.await.unwrap()
            })
            .await
        });
        started.await.unwrap();
        assert!(!child.is_cancelled());
        tx.send(Some(InterruptIntent {
            at: chrono::Utc::now(),
        }))
        .unwrap();
        nuclei::time::timeout(std::time::Duration::from_secs(1), child.cancelled())
            .await
            .unwrap();
        assert!(start.elapsed().is_zero());
        finish.send(42).unwrap();
        assert_eq!(owner.await, 42);
    }

    #[nuclei::test]
    async fn closing_the_observer_does_not_cancel_the_owner() {
        let (tx, rx) = watch::channel(None);
        drop(tx);
        let token = CancellationToken::new();
        run_until_drained(rx, &token, async {}).await;
        assert!(!token.is_cancelled());
    }
}
