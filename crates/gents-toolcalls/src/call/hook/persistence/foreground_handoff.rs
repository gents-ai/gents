use super::*;
use anyhow::Context;
use futures::FutureExt;
use gents_loop::session_hook::{ForegroundCall, ForegroundResult};
use nuclei::sync::oneshot;
use nuclei::sync::CancellationToken;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;

impl DefraSessionHook {
    pub(in crate::call::hook) async fn foreground_background_request(
        &self,
        doc: &str,
    ) -> anyhow::Result<Option<String>> {
        let query = {
            use gents_protocol::document_query::{
                fields::agent_tool_call as fields, Filter, Query, Selection,
            };
            Query::select(Selection::new().field(fields::BACKGROUND_REQUESTED_AT))
                .filter(Filter::eq(fields::DOC_ID, doc))
                .limit(2)
                .render()
        };
        let response = self.actor_access()?.read(&query).await?;
        let rows = response["data"]["AgentToolCall"]
            .as_array()
            .context("foreground background request query omitted rows")?;
        let [row] = rows.as_slice() else {
            anyhow::bail!("foreground background request is unavailable or ambiguous");
        };
        match row.get("background_requested_at") {
            Some(serde_json::Value::Null) => Ok(None),
            Some(serde_json::Value::String(value)) => Ok(Some(value.clone())),
            _ => anyhow::bail!("foreground background request timestamp is unavailable"),
        }
    }

    pub(in crate::call::hook) async fn handoff_unverified_process(
        &self,
        lifecycle: &mut ToolCallLifecycle,
        internal_id: &str,
        doc: &str,
    ) -> anyhow::Result<String> {
        let receipt = json!({"tool_call_id": lifecycle.tool_call_id(), "status": "running", "await_mode": "background", "message": "Process exit could not be confirmed; the call remains available for control."}).to_string();
        lifecycle.background_with_recovery_receipt(&receipt).await?;
        self.in_flight_lifecycles.lock().await.remove(internal_id);
        self.foreground_process_evidence.lock().await.remove(doc);
        Ok(receipt)
    }

    pub(in crate::call::hook) async fn run_backgroundable_foreground(
        &self,
        name: &str,
        internal_id: &str,
        args: &str,
        call: ForegroundCall,
        envelope: &gents_loop::tool::ToolCallEnvelope,
    ) -> ForegroundResult {
        if !gents_session::command_policy::is_bash_tool_name(name) {
            if self.is_mcp_tool_call(name, args) {
                return self
                    .run_mcp_foreground(name, internal_id, call, envelope)
                    .await;
            }
            return ForegroundResult::Settled(call(envelope.clone(), None).await);
        }
        let Some(context) = envelope.runtime() else {
            return ForegroundResult::Settled(
                gents_loop::tool_call_lifecycle::ToolOutcome::from_tool_call_error(
                    "native process requires an owned execution context",
                ),
            );
        };
        let Some(lifecycle) = self
            .in_flight_lifecycles
            .lock()
            .await
            .get(internal_id)
            .cloned()
        else {
            return ForegroundResult::Settled(
                gents_loop::tool_call_lifecycle::ToolOutcome::from_tool_call_error(
                    "native process requires an accepted invocation",
                ),
            );
        };
        let changes = match gents_store::subscription_source::subscribe_collections(
            &self.node,
            ["AgentToolCall"],
        ) {
            Ok(changes) => changes,
            Err(error) => {
                tracing::warn!(%error, "foreground handoff observation unavailable");
                return ForegroundResult::Settled(
                    gents_loop::tool_call_lifecycle::ToolOutcome::from_tool_call_error(
                        "native process observation is unavailable",
                    ),
                );
            }
        };
        let parent_token = context.cancellation_token.clone();
        let (answer, result) = oneshot::channel();
        let hook = self.clone();
        let internal_id = internal_id.to_owned();
        let doc = lifecycle
            .doc_id()
            .expect("accepted foreground tool")
            .to_owned();
        let process_token = CancellationToken::new();
        let reservation = match self.background_executions.reserve(
            lifecycle.tool_call_id().to_owned(),
            doc.clone(),
            process_token.clone(),
        ) {
            Ok(reservation) => reservation,
            Err(error) => {
                return ForegroundResult::Settled(
                    gents_loop::tool_call_lifecycle::ToolOutcome::from_tool_call_error(
                        &error.to_string(),
                    ),
                );
            }
        };
        // Serialize the pre-spawn ownership registration with interruption sweeps.
        let in_flight = hook.in_flight_lifecycles.lock().await;
        if !in_flight.contains_key(&internal_id) || parent_token.is_cancelled() {
            drop(in_flight);
            drop(reservation);
            return ForegroundResult::Settled(
                gents_loop::tool_call_lifecycle::ToolOutcome::Cancelled,
            );
        }
        let recorder = hook
            .background_executions
            .process_recorder(lifecycle.tool_call_id(), &doc);
        let evidence = hook
            .background_executions
            .live_process_evidence_owner(lifecycle.tool_call_id(), &doc)
            .expect("reserved foreground execution has evidence");
        hook.foreground_process_evidence
            .lock()
            .await
            .insert(doc.clone(), evidence);
        drop(in_flight);
        let handoff = crate::call::spawned_envelope::handoff_envelope(
            envelope,
            process_token.clone(),
            recorder,
        )
        .unwrap_or_default();
        nuclei::spawn(async move {
            let mut lifecycle = lifecycle;
            let check_registry = hook.background_executions.clone();
            let check_call = lifecycle.tool_call_id().to_owned();
            let check_doc = doc.clone();
            let cleanup: gents_loop::session_hook::NativeCleanupCheck = Arc::new(move |outcome| {
                if let Some(outcome) = outcome.filter(|outcome| {
                    gents_session::exec::ownership::native_terminal_needs_confirmation(Some(
                        outcome,
                    ))
                }) {
                    check_registry.set_stop_receipt(
                        &check_call,
                        &check_doc,
                        crate::call::hook::background_executions::RetainedStopReceipt::from_outcome(
                            outcome,
                        ),
                    );
                }
                check_registry.live_process_evidence(&check_call, &check_doc)
                    != gents_session::exec::ownership::LiveProcessEvidence::NeverSpawned
            });
            let mut execution = std::pin::pin!(
                AssertUnwindSafe(async { call(handoff.clone(), Some(cleanup)).await })
                    .catch_unwind()
            );
            let mut changes = Some(changes);
            let mut answer = Some(answer);
            let mut backgrounded = false;
            let mut inspect = true;
            loop {
                if inspect && !backgrounded {
                    inspect = false;
                    match hook.foreground_background_request(&doc).await {
                        Ok(Some(requested_at)) => {
                            let receipt = json!({
                                "tool_call_id": lifecycle.tool_call_id(),
                                "status": "running", "await_mode": "background",
                                "message": "The same process continues in the background. Its result will arrive in this conversation."
                            }).to_string();
                            // Cancellation drains this same request-local map. Hold it through
                            // the receipt commit so it cannot terminalize a stale foreground copy.
                            let mut in_flight = hook.in_flight_lifecycles.lock().await;
                            let admitted = if in_flight.contains_key(&internal_id)
                                && !parent_token.is_cancelled()
                            {
                                lifecycle.background_with_receipt(&receipt).await
                            } else {
                                Err(anyhow::anyhow!("foreground request already stopped"))
                            };
                            match admitted {
                                Ok(()) => {
                                    // The receipt and mode commit before releasing the parent. Once
                                    // committed, dropping the parent's receiver must not cancel this process.
                                    backgrounded = true;
                                    hook.foreground_process_evidence.lock().await.remove(&doc);
                                    changes = None;
                                    in_flight.remove(&internal_id);
                                    if let Some(answer) = answer.take() {
                                        let _ =
                                            answer.send(ForegroundResult::Backgrounded(receipt));
                                    }
                                }
                                Err(error) => {
                                    drop(in_flight);
                                    tracing::warn!(%error, tool_call_doc_id = %doc, "foreground background handoff refused");
                                    if let Err(error) = lifecycle
                                        .clear_background_request(Some(&requested_at))
                                        .await
                                    {
                                        tracing::warn!(%error, "could not clear refused background request");
                                    }
                                }
                            }
                        }
                        Ok(None) => {}
                        Err(error) => tracing::warn!(%error, tool_call_doc_id = %doc,
                            "foreground background request read failed"),
                    }
                }
                nuclei::select! {
                    biased;
                    _ = async {
                        nuclei::select! {
                            _ = parent_token.cancelled() => {},
                            _ = async {
                                if let Some(answer) = answer.as_mut() { answer.closed().await }
                                else { std::future::pending::<()>().await }
                            } => {},
                        }
                    }, if !backgrounded => {
                        process_token.cancel();
                        if let Err(error) = lifecycle.clear_background_request(None).await {
                            tracing::warn!(%error, "could not clear cancelled background request");
                        }
                        let outcome = execution.await.unwrap_or_else(|_| {
                            if let Some(evidence) = hook.background_executions.live_process_evidence_owner(lifecycle.tool_call_id(), &doc) { evidence.mark_unverified_failure(); }
                            gents_loop::tool_call_lifecycle::ToolOutcome::tool_returned_error("native command panicked")
                        });
                        let outcome = hook.background_executions.finalize_pending_failure(lifecycle.tool_call_id(), &doc).unwrap_or(outcome);
                        if gents_session::exec::ownership::native_terminal_needs_confirmation(Some(&outcome))
                            && !hook.background_executions.process_exit_confirmed(lifecycle.tool_call_id(), &doc).await {
                            hook.background_executions.set_stop_receipt(lifecycle.tool_call_id(), &doc, crate::call::hook::background_executions::RetainedStopReceipt::from_outcome(&outcome));
                            match hook.handoff_unverified_process(&mut lifecycle, &internal_id, &doc).await {
                                Ok(receipt) => {
                                    if let Some(answer) = answer.take() { let _ = answer.send(ForegroundResult::Backgrounded(receipt)); }
                                    reservation.retain_stopped_worker(lifecycle, false);
                                }
                                Err(error) => {
                                    tracing::warn!(%error, tool_call_doc_id = %doc, "foreground recovery handoff retained for retry");
                                    reservation.retain_for_recovery(lifecycle);
                                    if let Some(answer) = answer.take() { let _ = answer.send(ForegroundResult::Settled(outcome)); }
                                }
                            }
                            return;
                        }
                        if gents_session::exec::ownership::native_terminal_needs_confirmation(Some(&outcome)) {
                            let receipt = crate::call::hook::background_executions::RetainedStopReceipt::from_outcome(&outcome);
                            hook.background_executions.retain_confirmed_worker(lifecycle, reservation, receipt);
                            if let Some(answer) = answer.take() { let _ = answer.send(ForegroundResult::Settled(outcome)); }
                            return;
                        }
                        if hook.background_executions.process_exit_confirmed(lifecycle.tool_call_id(), &doc).await {
                            if let Some(evidence) = hook.background_executions.live_process_evidence_owner(lifecycle.tool_call_id(), &doc) { evidence.exited(); }
                            hook.background_executions.release_process_record(lifecycle.tool_call_id(), &doc).await;
                        }
                        if let Some(answer) = answer.take() { let _ = answer.send(ForegroundResult::Settled(outcome)); }
                        drop(reservation);
                        return;
                    }
                    outcome = execution.as_mut() => {
                        if backgrounded {
                            super::background_tools::finish::finish_background_execution(
                                lifecycle, hook.node.clone(), hook.background_live_outputs.clone(),
                                hook.background_executions.clone(), reservation, outcome,
                            ).await;
                        } else {
                            let outcome = outcome.unwrap_or_else(|_| {
                                if let Some(evidence) = hook.background_executions.live_process_evidence_owner(lifecycle.tool_call_id(), &doc) { evidence.mark_unverified_failure(); }
                                gents_loop::tool_call_lifecycle::ToolOutcome::tool_returned_error("native command panicked")
                            });
                            let outcome = hook.background_executions.finalize_pending_failure(lifecycle.tool_call_id(), &doc).unwrap_or(outcome);
                            let needs_confirmation = gents_session::exec::ownership::native_terminal_needs_confirmation(Some(&outcome));
                            if needs_confirmation && !hook.background_executions.process_exit_confirmed(lifecycle.tool_call_id(), &doc).await {
                                hook.background_executions.set_stop_receipt(lifecycle.tool_call_id(), &doc, crate::call::hook::background_executions::RetainedStopReceipt::from_outcome(&outcome));
                                match hook.handoff_unverified_process(&mut lifecycle, &internal_id, &doc).await {
                                    Ok(receipt) => {
                                        if let Some(answer) = answer.take() { let _ = answer.send(ForegroundResult::Backgrounded(receipt)); }
                                        reservation.retain_stopped_worker(lifecycle, false);
                                    }
                                    Err(error) => {
                                        tracing::warn!(%error, tool_call_doc_id = %doc, "foreground recovery handoff retained for retry");
                                        reservation.retain_for_recovery(lifecycle);
                                        if let Some(answer) = answer.take() { let _ = answer.send(ForegroundResult::Settled(outcome)); }
                                    }
                                }
                                return;
                            }
                            if needs_confirmation {
                                let receipt = crate::call::hook::background_executions::RetainedStopReceipt::from_outcome(&outcome);
                                hook.background_executions.retain_confirmed_worker(lifecycle, reservation, receipt);
                                if let Some(answer) = answer.take() { let _ = answer.send(ForegroundResult::Settled(outcome)); }
                                return;
                            }
                            if hook.background_executions.process_exit_confirmed(lifecycle.tool_call_id(), &doc).await {
                                if let Some(evidence) = hook.background_executions.live_process_evidence_owner(lifecycle.tool_call_id(), &doc) { evidence.exited(); }
                                hook.background_executions.release_process_record(lifecycle.tool_call_id(), &doc).await;
                            }
                            if let Some(answer) = answer.take() {
                                let _ = answer.send(ForegroundResult::Settled(outcome));
                            }
                            drop(reservation);
                        }
                        return;
                    }
                    batch = async {
                        match changes.as_mut() {
                            Some(changes) => changes.recv().await,
                            None => std::future::pending().await,
                        }
                    }, if !backgrounded => match batch {
                        Some(batch) => inspect = batch.resync_required
                            || batch.changes.iter().any(|change| change.doc_id == doc),
                        None => changes = None,
                    },
                }
            }
        })
        .detach();
        result.await.unwrap_or_else(|_| {
            ForegroundResult::Settled(
                gents_loop::tool_call_lifecycle::ToolOutcome::tool_returned_error(
                    "native execution owner stopped",
                ),
            )
        })
    }

    pub(in crate::call::hook) fn is_mcp_tool_call(&self, name: &str, args: &str) -> bool {
        if name == gents_tools::mcp::meta::CALL_TOOL_NAME {
            return true;
        }
        let bindings = self.tool_bindings();
        bindings.remote_tools.as_ref().is_some_and(|remote| {
            gents_tools::mcp::meta::selected_remote_identity(name, args, remote).is_some()
        })
    }

    async fn run_mcp_foreground(
        &self,
        name: &str,
        internal_id: &str,
        call: ForegroundCall,
        envelope: &gents_loop::tool::ToolCallEnvelope,
    ) -> ForegroundResult {
        let Some(lifecycle) = self
            .in_flight_lifecycles
            .lock()
            .await
            .get(internal_id)
            .cloned()
        else {
            return ForegroundResult::Settled(call(envelope.clone(), None).await);
        };
        let parent_token = envelope
            .runtime()
            .map(|scope| scope.cancellation_token)
            .unwrap_or_default();
        let (call_envelope, mut promotion_rx) =
            gents_tools::mcp::meta::with_mcp_task_handoff(envelope.clone());
        let outcome = call(call_envelope, None).await;
        let Ok(promotion) = promotion_rx.try_recv() else {
            return ForegroundResult::Settled(outcome);
        };
        if !matches!(
            outcome,
            gents_loop::tool_call_lifecycle::ToolOutcome::Completed(_)
        ) || parent_token.is_cancelled()
        {
            gents_tools::mcp::meta::cancel_remote_task_best_effort(&promotion).await;
            return ForegroundResult::Settled(if parent_token.is_cancelled() {
                gents_loop::tool_call_lifecycle::ToolOutcome::Cancelled
            } else {
                outcome
            });
        }
        let Some(doc) = lifecycle.doc_id().map(str::to_owned) else {
            gents_tools::mcp::meta::cancel_remote_task_best_effort(&promotion).await;
            return ForegroundResult::Settled(
                gents_loop::tool_call_lifecycle::ToolOutcome::tool_returned_error(
                    "MCP task promotion requires an accepted physical tool call",
                ),
            );
        };
        let now = chrono::Utc::now();
        let background_lifetime = self
            .tool_bindings()
            .background_tool_registry
            .timeouts()
            .for_execution(name, Some(&promotion.service_id))
            .lifetime;
        let background_deadline_at = now
            + chrono::Duration::from_std(background_lifetime)
                .unwrap_or_else(|_| chrono::Duration::days(36_500));
        let effective_deadline_at = gents_tools::mcp::meta::effective_task_deadline(
            now,
            background_deadline_at,
            Some(promotion.initial_task.created_at.as_str()),
            promotion.initial_task.ttl_ms,
        );
        let projected_state = gents_session::mcp::pool::mcp_task_status_to_tool_call_state(
            promotion.initial_task.status,
        );
        let receipt = json!({
            "ok": true,
            "tool_call_id": lifecycle.tool_call_id(),
            "tool_name": lifecycle.tool_name(),
            "service_id": promotion.service_id,
            "mcp_tool_name": promotion.tool_name,
            "mcp_task_id": promotion.initial_task.task_id,
            "await_mode": "background",
            "status": projected_state.as_str(),
            "task_status": promotion.initial_task.status.as_str(),
            "status_message": promotion.initial_task.status_message,
            "message": "The MCP tool returned a background task and continues running. Its result will arrive in this conversation."
        })
        .to_string();
        let task_token = CancellationToken::new();
        let reservation = match self.background_executions.reserve(
            lifecycle.tool_call_id().to_owned(),
            doc.clone(),
            task_token.clone(),
        ) {
            Ok(reservation) => reservation,
            Err(error) => {
                gents_tools::mcp::meta::cancel_remote_task_best_effort(&promotion).await;
                return ForegroundResult::Settled(
                    gents_loop::tool_call_lifecycle::ToolOutcome::from_tool_call_error(
                        &error.to_string(),
                    ),
                );
            }
        };
        let (answer_tx, answer_rx) = oneshot::channel();
        spawn_mcp_promotion_worker(
            self.clone(),
            McpPromotionWork {
                lifecycle,
                promotion,
                reservation,
                doc,
                internal_id: internal_id.to_owned(),
                tool_name: name.to_owned(),
                receipt,
                effective_deadline_at,
                parent_token,
                task_token,
                answer_tx,
            },
        );
        answer_rx.await.unwrap_or_else(|_| {
            ForegroundResult::Settled(
                gents_loop::tool_call_lifecycle::ToolOutcome::tool_returned_error(
                    "MCP task promotion owner stopped",
                ),
            )
        })
    }
}

struct McpPromotionWork {
    lifecycle: ToolCallLifecycle,
    promotion: gents_tools::mcp::meta::McpTaskPromotion,
    reservation: crate::call::hook::background_executions::BackgroundExecutionReservation,
    doc: String,
    internal_id: String,
    tool_name: String,
    receipt: String,
    effective_deadline_at: chrono::DateTime<chrono::Utc>,
    parent_token: CancellationToken,
    task_token: CancellationToken,
    answer_tx: oneshot::Sender<ForegroundResult>,
}

// Run promotion commit and poller inside one detached worker so dropping
// the parent stream after commit cannot orphan a committed background row.
fn spawn_mcp_promotion_worker(hook: DefraSessionHook, work: McpPromotionWork) {
    nuclei::spawn(async move {
        let McpPromotionWork {
            mut lifecycle,
            promotion,
            reservation,
            doc,
            internal_id,
            tool_name,
            receipt,
            effective_deadline_at,
            parent_token,
            task_token,
            answer_tx,
        } = work;
        let mut in_flight = hook.in_flight_lifecycles.lock().await;
        let admitted = if in_flight.contains_key(&internal_id)
            && !parent_token.is_cancelled()
            && !answer_tx.is_closed()
        {
            lifecycle
                .background_with_receipt_at_deadline(&receipt, effective_deadline_at)
                .await
        } else {
            Err(anyhow::anyhow!("foreground request already stopped"))
        };
        match admitted {
            Ok(()) => {
                in_flight.remove(&internal_id);
                drop(in_flight);
                let _ = answer_tx.send(ForegroundResult::Backgrounded(receipt));
            }
            Err(error)
                if lifecycle.await_mode()
                    == gents_protocol::tool_call::AwaitMode::Background =>
            {
                tracing::warn!(
                    %error,
                    tool_call_doc_id = %doc,
                    "MCP task background row committed before post-commit child publish failed; continuing poller"
                );
                in_flight.remove(&internal_id);
                drop(in_flight);
                let _ = answer_tx.send(ForegroundResult::Backgrounded(receipt));
            }
            Err(error) => {
                drop(in_flight);
                drop(reservation);
                gents_tools::mcp::meta::cancel_remote_task_best_effort(&promotion).await;
                let settled = mcp_promotion_refusal_outcome(
                    &tool_name,
                    &error,
                    parent_token.is_cancelled(),
                );
                let _ = answer_tx.send(ForegroundResult::Settled(settled));
                return;
            }
        }

        let live_output_writer = match lifecycle.tool_output_binding() {
            Ok(binding) => Some(
                hook.background_live_outputs
                    .canonical_writer_for(binding)
                    .await,
            ),
            Err(error) => {
                tracing::warn!(%error, tool_call_doc_id = %doc, "MCP task background live output unavailable");
                None
            }
        };
        let attention = match (
            lifecycle.access(),
            lifecycle.request_doc_id().map(str::to_owned),
            lifecycle.calling_request_id().await,
        ) {
            (Ok(access), Some(request_doc_id), Ok(request_id)) => {
                Some(gents_tools::mcp::meta::McpTaskAttentionContext {
                    access,
                    tool_call_doc_id: doc.clone(),
                    request_doc_id,
                    request_id,
                    session_id: lifecycle.session_id().to_owned(),
                    open_question_doc_id: Arc::new(std::sync::Mutex::new(None)),
                })
            }
            _ => None,
        };
        let promotion = Arc::new(promotion);
        let execution = AssertUnwindSafe(gents_tools::mcp::meta::run_mcp_task_poll_loop(
            Arc::clone(&promotion),
            effective_deadline_at,
            task_token,
            live_output_writer,
            attention.clone(),
        ))
        .catch_unwind()
        .await;
        if execution.is_err() {
            if let Some(ctx) = attention.as_ref() {
                gents_tools::mcp::meta::withdraw_open_mcp_question(ctx).await;
            }
            gents_tools::mcp::meta::cancel_remote_task_best_effort(&promotion).await;
        }
        super::background_tools::finish::finish_background_execution(
            lifecycle,
            hook.node.clone(),
            hook.background_live_outputs.clone(),
            hook.background_executions.clone(),
            reservation,
            execution,
        )
        .await;
    })
    .detach();
}

fn mcp_promotion_refusal_outcome(
    tool_name: &str,
    error: &anyhow::Error,
    parent_cancelled: bool,
) -> gents_loop::tool_call_lifecycle::ToolOutcome {
    if let Some(BackgroundSlotRefusal::CapacityExceeded { admitted, limit }) =
        BackgroundSlotRefusal::in_failure(error)
    {
        return gents_loop::tool_call_lifecycle::ToolOutcome::Failed {
            class: FailureClass::ServiceUnavailable,
            denial: None,
            text: background_budget_exceeded_payload(tool_name, *admitted, *limit),
        };
    }
    if parent_cancelled
        || matches!(
            BackgroundSlotRefusal::in_failure(error),
            Some(BackgroundSlotRefusal::RequestStopped)
        )
    {
        return gents_loop::tool_call_lifecycle::ToolOutcome::Cancelled;
    }
    gents_loop::tool_call_lifecycle::ToolOutcome::Failed {
        class: FailureClass::External,
        denial: None,
        text: format!("MCP task background promotion failed: {error:#}"),
    }
}
