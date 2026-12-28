use anyhow::{anyhow, Context, Result};
use futures::{Stream, StreamExt};
use nuclei::sync::CancellationToken;

use super::super::{HandleRequestOutcome, ShutdownDrainFailure};
use super::{
    await_with_request_deadline, box_stream_branch, ensure_request_deadline_open,
    stream_failure_reason, terminal_response_has_visible_output, RequestDeadline,
};
use crate::runtime::agent::loop_stream::LoopStreamItem;
use crate::runtime::agent::stream_processor::{processor_failure, StreamProcessor};
use crate::turn::provider_input::ProviderInputProfile;
use gents_loop::error::LoopStreamError;
use gents_loop::provider_call::admission;
use gents_session::request::lifecycle::RequestLifecycle;
use gents_session::request::seam_error::RuntimeSeamError;
use gents_session::request::streaming::{DefraStreamWriter, StreamWriter};
use gents_toolcalls::call::hook::DefraSessionHook;

type Processor<'a> = StreamProcessor<'a, DefraSessionHook, DefraStreamWriter, RequestLifecycle>;

#[derive(Clone, Copy)]
pub(super) struct StreamDrive<'a> {
    pub(super) persistence_hook: &'a DefraSessionHook,
    pub(super) stream_writer: &'a DefraStreamWriter,
    pub(super) doc_id: &'a str,
    pub(super) provider_profile: ProviderInputProfile,
    pub(super) request_token: &'a CancellationToken,
    pub(super) inference_token: &'a CancellationToken,
    pub(super) request_id: &'a String,
    pub(super) session_id: &'a String,
    pub(super) request_deadline: RequestDeadline,
    pub(super) driven_deadline: Option<&'a nuclei::sync::Notify>,
    pub(super) terminal_failure_reason: &'a std::sync::Arc<std::sync::Mutex<Option<String>>>,
    pub(super) in_flight_selection:
        &'a std::sync::Arc<super::super::in_flight_selection::InFlightSelection>,
    pub(super) capture:
        Option<&'a std::sync::Arc<gents_inference::rendered_request::scope::RequestCaptureScope>>,
}

pub(super) async fn drive_inference_stream<S>(
    drive: StreamDrive<'_>,
    stream: S,
    lifecycle: &mut RequestLifecycle,
    shutdown: &mut nuclei::sync::watch::Receiver<bool>,
    interrupt_rx: &mut nuclei::sync::watch::Receiver<
        Option<gents_session::request::interrupt::InterruptIntent>,
    >,
) -> Result<HandleRequestOutcome>
where
    S: Stream<Item = Result<LoopStreamItem, LoopStreamError>> + Unpin,
{
    let StreamDrive {
        persistence_hook,
        stream_writer,
        doc_id,
        provider_profile,
        request_token,
        inference_token,
        request_id,
        session_id,
        request_deadline,
        driven_deadline,
        terminal_failure_reason,
        capture,
        ..
    } = drive;
    let ownership_lost = lifecycle.ownership_lost();
    let mut processor = crate::runtime::agent::stream_processor::StreamProcessor::new(
        persistence_hook,
        stream_writer,
        lifecycle,
        doc_id,
        provider_profile,
    )
    .with_capture(capture.cloned());
    let mut stream_error = None;
    let mut stream = Some(stream);

    // The drain and flush futures are large. Construct them only
    // after their branch wins so polling the live stream retains
    // enough stack for nested provider and storage owners.
    loop {
        let mut flush_failure = None;
        let (flush_deadline, _) = during_write(
            &mut stream,
            request_token,
            interrupt_rx,
            processor.next_flush_deadline(),
            false,
        )
        .await;
        let item = match nuclei::select! {
            biased;
            _ = async {
                nuclei::select! {
                    _ = request_token.cancelled() => {},
                    () = super::super::request::wait_for_interrupt(interrupt_rx) => {},
                }
            } => {
                request_token.cancel();
                inference_token.cancel();
                drop(stream);
                let processor = &mut processor;
                return box_stream_branch(move || {
                    drain_for_interrupt(processor, persistence_hook, request_id, session_id, None)
                })
                .await;
            }
            () = super::super::request::wait_for_shutdown(shutdown), if !processor.awaiting_complete_turn_finish() => {
                drop(stream);
                let processor = &mut processor;
                let request_id = &request_id;
                let session_id = &session_id;
                return box_stream_branch(move || async move {
                    match nuclei::time::timeout(
                        gents_store::config_client::EMBEDDED_TRANSACTION_STORAGE_STEP_TIMEOUT,
                        async {
                            match processor.validate_execution().await.map_err(RuntimeSeamError::into_inner) {
                                Ok(()) => {}
                                Err(error) if gents_session::request::lifecycle::ExecutionOwnershipLost::occurs_in(&error) => {
                                    tracing::warn!(
                                        request_id = %request_id,
                                        session_id = %session_id,
                                        error = %error,
                                        "execution ownership lost before shutdown drain; received in-memory bytes, if any, were not committed by this drain; only durable output remains recoverable"
                                    );
                                    return Ok(false);
                                }
                                Err(error) => return Err(error),
                            }
                            processor.persist_received_partial_turn("persist received assistant turn during graceful shutdown").await.map_err(processor_failure)?;
                            Ok(true)
                        },
                    ).await {
                        Ok(Ok(false)) => Err(anyhow::Error::new(gents_session::request::lifecycle::ExecutionOwnershipLost)
                            .context("shutdown drain was not attempted")),
                        Ok(Ok(true)) => Ok(HandleRequestOutcome::Shutdown(anyhow!(
                            "shutdown requested during inference stream"
                        ))),
                        Ok(Err(error)) => Err(ShutdownDrainFailure {
                            reason: format!("partial-turn persistence failed: {error:#}"),
                        }.into()),
                        Err(_) => Err(ShutdownDrainFailure {
                            reason: "partial-turn persistence exceeded the embedded storage-step deadline; commit outcome must be recovered from durable state".into(),
                        }.into()),
                    }
                }).await;
            }
            _ = ownership_lost.cancelled() => {
                let error = match processor.validate_execution().await.map_err(RuntimeSeamError::into_inner) {
                    Ok(()) => anyhow::Error::new(gents_session::request::lifecycle::ExecutionOwnershipLost),
                    Err(error) => error,
                };
                let reason = format!("request execution lease: {error:#}");
                admission::set_terminal_failure_reason(
                    terminal_failure_reason,
                    reason,
                );
                drop(stream);
                return Err(error);
            }
            _ = async {
                match flush_deadline {
                    Some(deadline) => nuclei::time::sleep_until(deadline).await,
                    None => std::future::pending::<()>().await,
                }
            } => {
                let processor = &mut processor;
                let source = &mut stream;
                let (flushed, item) = box_stream_branch(|| during_write(
                    source, request_token, interrupt_rx, processor.flush_pending(), true,
                )).await;
                if request_token.is_cancelled() && !matches!(item, Some(Some(_))) {
                    let failure = flushed.err().map(processor_failure);
                    return box_stream_branch(move || drain_for_interrupt(
                        processor, persistence_hook, request_id, session_id, failure
                    )).await;
                }
                match item {
                    Some(Some(item)) => {
                        flush_failure = flushed.err().map(processor_failure);
                        Some(item)
                    }
                    Some(None) => { flushed.map_err(processor_failure)?; None }
                    None => { flushed.map_err(processor_failure)?; continue }
                }
            }
            result = await_with_request_deadline(
                request_deadline,
                driven_deadline,
                async {stream.as_mut()?.next().await},
                "waiting for inference stream item",
            ) => {
                match result {
                    Ok(item) => item,
                    Err(error) => {
                        admission::set_terminal_failure_reason(
                            terminal_failure_reason,
                            error.to_string(),
                        );
                        drop(stream);
                        let processor = &mut processor;
                        return box_stream_branch(move || {
                            drain_for_deadline(
                                processor,
                                persistence_hook,
                                request_id,
                                session_id,
                                error,
                            )
                        })
                        .await;
                    }
                }
            }
        } {
            Some(item) => item,
            None => break,
        };
        let (processed, _) = during_write(
            &mut stream,
            request_token,
            interrupt_rx,
            Box::pin(processor.process_item(item)),
            false,
        )
        .await;
        if request_token.is_cancelled() && !processor.natural_finished {
            drop(stream);
            let failure = processed.err().map(processor_failure).or(flush_failure);
            return box_stream_branch(|| {
                drain_for_interrupt(
                    &mut processor,
                    persistence_hook,
                    request_id,
                    session_id,
                    failure,
                )
            })
            .await;
        }
        let processed = match processed.map_err(processor_failure) {
            Ok(processed) => processed,
            Err(error) => {
                drop(stream);
                let base_error = match flush_failure {
                    Some(flush_error) => error.context(format!(
                        "retaining the received stream item after a flush failed: {flush_error:#}"
                    )),
                    None => error,
                };
                if gents_store::config_client::is_transient_store_failure_in(base_error.as_ref()) {
                    if let Err(retention_error) = processor
                        .persist_received_partial_turn(
                            "persist received assistant turn after transient store failure",
                        )
                        .await
                        .map_err(processor_failure)
                    {
                        return Err(retention_error.context(format!(
                            "retaining received output after transient store failure: {base_error:#}"
                        )));
                    }
                }
                return Err(base_error);
            }
        };
        if let Some(error) = flush_failure {
            drop(stream);
            if processor.natural_finished {
                return Err(error);
            }
            let retained = processor
                .persist_received_partial_turn(
                    "persist received assistant turn after flush failure",
                )
                .await
                .map_err(processor_failure);
            return Err(match retained {
                Ok(_) => error,
                Err(retention_error) => retention_error.context(format!(
                    "retaining received output after a flush failed: {error:#}"
                )),
            });
        }
        if let Err(error) = if processor.natural_finished {
            Ok(())
        } else {
            ensure_request_deadline_open(request_deadline, "processing inference stream item")
        } {
            admission::set_terminal_failure_reason(terminal_failure_reason, error.to_string());
            let output_result = processor
                .persist_received_partial_turn("persist deadline-expired assistant turn")
                .await
                .map_err(processor_failure);
            drop(stream);
            if let Err(sweep_error) = persistence_hook.timeout_expired_tool_calls().await {
                tracing::warn!(
                    request_id = %request_id,
                    session_id = %session_id,
                    error = %sweep_error,
                    "failed to sweep expired in-flight tool calls after request deadline"
                );
            }
            output_result.context("persisting received provider audit after request deadline")?;
            return Err(error);
        }
        match processed {
            crate::runtime::agent::stream_processor::StreamAction::Continue => {}
            crate::runtime::agent::stream_processor::StreamAction::Done => break,
            crate::runtime::agent::stream_processor::StreamAction::Error(error) => {
                stream_error = Some(error);
                break;
            }
        }
    }

    drop(stream);
    finish_inference_stream(drive, processor, stream_error).await
}

/// Interrupt the producer while the consumer is committing a received item.
/// The pinned write and the (at most one) item polled alongside a flush
/// outlive the select. Losing that branch must not discard either one.
async fn during_write<S, T>(
    stream: &mut Option<S>,
    token: &CancellationToken,
    interrupt: &mut nuclei::sync::watch::Receiver<
        Option<gents_session::request::interrupt::InterruptIntent>,
    >,
    work: impl std::future::Future<Output = T>,
    poll_next: bool,
) -> (T, Option<Option<S::Item>>)
where
    S: Stream + Unpin,
{
    let mut work = std::pin::pin!(work);
    let mut item = None;
    let result = {
        let progress = async {
            if poll_next {
                if let Some(source) = stream.as_mut() {
                    item = Some(source.next().await);
                    return;
                }
            }
            std::future::pending::<()>().await;
        };
        nuclei::select! {
            biased;
            _ = token.cancelled() => None,
            () = super::super::request::wait_for_interrupt(interrupt) => None,
            (value, _) = gents_protocol::flush_while_polling::flush_while_polling(&mut work, progress) => Some(value),
        }
    };
    match result {
        Some(value) => (value, item),
        None => {
            token.cancel();
            drop(stream.take());
            (work.await, item)
        }
    }
}

async fn drain_for_interrupt(
    processor: &mut Processor<'_>,
    persistence_hook: &DefraSessionHook,
    request_id: &str,
    session_id: &str,
    failure: Option<anyhow::Error>,
) -> Result<HandleRequestOutcome> {
    if failure
        .as_ref()
        .is_some_and(gents_session::request::lifecycle::ExecutionOwnershipLost::occurs_in)
    {
        return Err(failure.expect("ownership loss was observed"));
    }
    let output_result = processor
        .persist_received_partial_turn("persist interrupted assistant turn")
        .await
        .map_err(processor_failure);
    if let Err(error) = persistence_hook.cancel_in_flight_tool_calls().await {
        tracing::warn!(
            request_id = %request_id,
            session_id = %session_id,
            error = %error,
            "failed to cancel in-flight tool calls during request interrupt"
        );
    }
    retain_interrupt_result(failure, output_result.err())?;
    Ok(HandleRequestOutcome::Interrupted(
        super::super::RequestInterruptionSource::Inference,
    ))
}

fn retain_interrupt_result(
    write: Option<anyhow::Error>,
    drain: Option<anyhow::Error>,
) -> Result<()> {
    match write.or(drain) {
        Some(error) => Err(super::super::request::InterruptWriteFailure(error).into()),
        None => Ok(()),
    }
}

async fn drain_for_deadline(
    processor: &mut Processor<'_>,
    persistence_hook: &DefraSessionHook,
    request_id: &str,
    session_id: &str,
    error: anyhow::Error,
) -> Result<HandleRequestOutcome> {
    let output_result = processor
        .persist_received_partial_turn("persist deadline-expired assistant turn")
        .await
        .map_err(processor_failure);
    if let Err(sweep_error) = persistence_hook.timeout_expired_tool_calls().await {
        tracing::warn!(
            request_id = %request_id,
            session_id = %session_id,
            error = %sweep_error,
            "failed to sweep expired in-flight tool calls after request deadline"
        );
    }
    output_result.context("persisting received provider audit after request deadline")?;
    Err(error)
}

async fn finish_inference_stream(
    drive: StreamDrive<'_>,
    mut processor: Processor<'_>,
    stream_error: Option<LoopStreamError>,
) -> Result<HandleRequestOutcome> {
    let StreamDrive {
        stream_writer,
        doc_id,
        request_deadline,
        in_flight_selection,
        ..
    } = drive;
    if let Some(error) = stream_error {
        let _ = processor
            .persist_received_partial_turn("persist errored assistant turn")
            .await
            .map_err(processor_failure)?;
        let (profile_id, reasoning_effort, model_name) = in_flight_selection.profile_context();
        let error_reason = stream_failure_reason(
            &error.to_string(),
            error.cause(),
            in_flight_selection.max_turns_provenance(),
            profile_id.as_deref(),
            reasoning_effort,
            &model_name,
        );
        match classify_stream_error(&error) {
            super::super::owned_work::OwnedWorkFailure::BackendUnavailable => {
                return Ok(HandleRequestOutcome::BackendUnavailable(
                    anyhow::Error::new(error).context("agent stream failed"),
                ));
            }
            super::super::owned_work::OwnedWorkFailure::ConfigurationUnavailable => {
                return Ok(HandleRequestOutcome::ConfigurationUnavailable(
                    anyhow::Error::new(error).context("agent stream failed"),
                ));
            }
            super::super::owned_work::OwnedWorkFailure::TransientStore => {
                return Ok(HandleRequestOutcome::StoreUnavailable(
                    anyhow::Error::new(error).context("agent stream failed"),
                ));
            }
            super::super::owned_work::OwnedWorkFailure::GracefulShutdown
            | super::super::owned_work::OwnedWorkFailure::Permanent => {}
        }
        return Ok(HandleRequestOutcome::FailedAfterResponse(anyhow!(
            error_reason
        )));
    }

    if processor.final_text.is_none() {
        processor
            .persist_received_partial_turn("persist unterminated assistant turn")
            .await
            .map_err(processor_failure)
            .context("persisting received provider audit after stream EOF")?;
        return Ok(HandleRequestOutcome::FailedAfterResponse(anyhow!(
            "provider stream ended without an explicit terminal response"
        )));
    }

    if processor.natural_finished {
        return Ok(HandleRequestOutcome::Completed);
    }

    let mut streamed_text = std::mem::take(&mut processor.streamed_text);
    let final_text = processor.final_text.take();

    if let Some(text) = final_text.as_deref() {
        if streamed_text.is_empty() {
            let _ = stream_writer.write_tokens(doc_id, text).await?;
            streamed_text.push_str(text);
        } else if let Some(remainder) = text.strip_prefix(&streamed_text) {
            if !remainder.is_empty() {
                let _ = stream_writer.write_tokens(doc_id, remainder).await?;
                streamed_text.push_str(remainder);
            }
        }
    }

    if !terminal_response_has_visible_output(&streamed_text, final_text.as_deref()) {
        let error_reason = "agent stream completed without producing any visible response content";
        return Ok(HandleRequestOutcome::FailedAfterResponse(anyhow!(
            error_reason
        )));
    }

    if let Err(error) =
        ensure_request_deadline_open(request_deadline, "finalizing inference response")
    {
        processor
            .persist_received_partial_turn("persist deadline-expired assistant turn")
            .await
            .map_err(processor_failure)
            .context("persisting received provider audit after request deadline")?;
        return Err(error);
    }
    Ok(HandleRequestOutcome::Completed)
}

/// Lean `RuntimeReconcile.InFlightSelection.classifyStreamError`.
fn classify_stream_error(error: &LoopStreamError) -> super::super::owned_work::OwnedWorkFailure {
    use super::super::owned_work::OwnedWorkFailure;
    match error.loop_verdict() {
        Some((gents_loop::error::LoopVerdict::BackendUnavailable, _)) => {
            OwnedWorkFailure::BackendUnavailable
        }
        Some((gents_loop::error::LoopVerdict::ConfigurationUnavailable, _)) => {
            OwnedWorkFailure::ConfigurationUnavailable
        }
        _ if gents_store::config_client::is_transient_store_failure_in(error) => {
            OwnedWorkFailure::TransientStore
        }
        _ if error
            .capture_refusal()
            .is_some_and(gents_loop::completion_retry::capture_refusal_parks) =>
        {
            OwnedWorkFailure::TransientStore
        }
        _ => OwnedWorkFailure::Permanent,
    }
}

#[cfg(test)]
mod cancellation_tests {
    use super::{classify_stream_error, during_write, retain_interrupt_result};

    #[test]
    fn classify_stream_error_replays_the_lean_owner() {
        use gents_loop::error::LoopVerdict;
        use gents_loop::provider::error::{
            loop_stream_error, loop_verdict_error, CompletionError, StreamingError,
        };
        use gents_loop::rendered_request::scope::CaptureFailureKind;
        use gents_loop::stream_processor::StreamProcessorError;
        use gents_session::request::seam_error::RuntimeSeamError;

        gents_lean_vocab::families::runtime_reconcile_in_flight_selection_classify_stream_error::replay::<
            super::super::super::owned_work::OwnedWorkFailure,
            String,
        >(|input| {
            let error = match input.kind.as_str() {
                "backend_unavailable" => {
                    loop_verdict_error(LoopVerdict::BackendUnavailable, "backend down".into())
                }
                "configuration_unavailable" => loop_verdict_error(
                    LoopVerdict::ConfigurationUnavailable,
                    "config unavailable".into(),
                ),
                "publication_transient_store" => {
                    let store_error =
                        gents_store::config_client::ConfigClientError::PhaseTimeout {
                            phase: "commit",
                            timeout: std::time::Duration::from_secs(60),
                        };
                    let seam = RuntimeSeamError::from(anyhow::Error::new(store_error));
                    let proc_error = StreamProcessorError::Writer(Box::new(seam));
                    loop_stream_error(StreamingError::Completion(
                        CompletionError::publication_failed(
                            "steering publication failed",
                            proc_error,
                        ),
                    ))
                }
                "publication_permanent" => {
                    let seam = RuntimeSeamError::from(anyhow::anyhow!("permission denied"));
                    let proc_error = StreamProcessorError::Writer(Box::new(seam));
                    loop_stream_error(StreamingError::Completion(
                        CompletionError::publication_failed(
                            "steering publication failed",
                            proc_error,
                        ),
                    ))
                }
                "capture_transient_store" => {
                    loop_stream_error(StreamingError::Completion(CompletionError::CaptureRefusal {
                        kind: CaptureFailureKind::PersistTransientStore,
                        message: "capture timed out".into(),
                    }))
                }
                "other" => loop_stream_error(StreamingError::Completion(
                    CompletionError::ProviderError("permanent provider error".into()),
                )),
                other => panic!("unexpected stream error kind: {other}"),
            };
            classify_stream_error(&error)
        });
    }

    #[test]
    fn interrupt_retention_matches_lean() {
        use gents_lean_vocab::families::session_queue_interrupt_generation_drain_outcome as family;
        family::replay::<String>(|input| {
            let write = input.write_failed.then(|| anyhow::anyhow!("write"));
            let drain = input.drain_failed.then(|| anyhow::anyhow!("drain"));
            match retain_interrupt_result(write, drain) {
                Ok(()) => "interrupted",
                Err(error) if error.root_cause().to_string() == "write" => "write_failure",
                Err(_) => "drain_failure",
            }
            .to_owned()
        });
    }

    #[test]
    fn the_stop_acknowledgement_cannot_hide_a_write_failure() {
        let trace: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../../proofs/tla/generated/traces/MCInterruptDeliveryMask.json"
        ))
        .unwrap();
        let steps = trace["steps"].as_array().unwrap();
        let last = steps.last().unwrap();
        assert_eq!(last["action"], "FailWrite");
        assert_eq!(last["before"]["cancelled"], true);
        let failure =
            retain_interrupt_result(Some(anyhow::anyhow!("store failure")), None).unwrap_err();
        use super::super::super::request::InterruptWriteFailure;
        assert!(InterruptWriteFailure::occurs_in(&failure));
        let failure = failure.context("finishing interrupted inference");
        assert!(InterruptWriteFailure::occurs_in(&failure));
        assert!(!InterruptWriteFailure::occurs_in(&anyhow::anyhow!(
            "other failure"
        )));
        assert_eq!(failure.root_cause().to_string(), "store failure");
    }
    use futures::StreamExt;
    use gents_session::request::interrupt::InterruptIntent;
    use nuclei::sync::{oneshot, watch, CancellationToken};

    #[nuclei::test(start_paused = true)]
    async fn provider_cancels_while_the_owner_still_has_a_write_to_drain() {
        let trace: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../../proofs/tla/generated/traces/MCInterruptDeliveryStall.json"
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
        let (tx, mut rx) = watch::channel(None);
        let token = CancellationToken::new();
        let child = token.child_token();
        let (writing, started) = oneshot::channel();
        let (finish, pending) = oneshot::channel();
        let start = nuclei::time::Instant::now();
        let (connection, closed) = oneshot::channel::<()>();
        let provider = futures::stream::iter([17]).chain(futures::stream::poll_fn(move |_| {
            let _keep_alive = &connection;
            std::task::Poll::Pending
        }));
        let owner = nuclei::spawn(async move {
            let mut provider = Some(provider);
            during_write(
                &mut provider,
                &token,
                &mut rx,
                async {
                    writing.send(()).unwrap();
                    pending.await.unwrap()
                },
                true,
            )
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
        assert!(closed.await.is_err());
        assert!(start.elapsed().is_zero());
        finish.send(42).unwrap();
        assert_eq!(owner.await, (42, Some(Some(17))));
    }

    #[nuclei::test]
    async fn closing_the_observer_does_not_cancel_the_owner() {
        let (tx, mut rx) = watch::channel(None);
        drop(tx);
        let token = CancellationToken::new();
        let mut provider = Some(futures::stream::pending::<()>());
        during_write(&mut provider, &token, &mut rx, async {}, false).await;
        assert!(provider.is_some());
        assert!(!token.is_cancelled());
    }
}
