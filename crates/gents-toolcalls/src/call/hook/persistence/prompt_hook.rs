use super::*;
use crate::call::hook::background_executions::RetainedStopReceipt;
use crate::call::hook::{
    decide_persistence_outcome, FailurePolicy, PolicyDecision, ToolResultHookAction,
};
use gents_protocol::tool_names::{
    is_session_message_call_str, process_verb_from_str, ProcessVerb, AGENT_TOOL_NAME,
    PROCESS_TOOL_NAME,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HookOwnedTool {
    Goal,
    AgentControl,
    SessionMessage,
    SpawnProcess,
    WaitProcess,
    ListProcesses,
    ReadProcess,
    CancelProcess,
    ProcessHelp,
}

impl HookOwnedTool {
    pub const ROUTES: [(&'static str, Self); 3] = [
        (gents_protocol::goal_names::GOAL_TOOL_NAME, Self::Goal),
        (AGENT_TOOL_NAME, Self::AgentControl),
        (PROCESS_TOOL_NAME, Self::ProcessHelp),
    ];

    pub(crate) fn of(tool_name: &str) -> Option<Self> {
        Self::ROUTES
            .iter()
            .find(|(name, _)| *name == tool_name)
            .map(|(_, route)| *route)
    }

    pub(crate) fn of_call(tool_name: &str, args: &str) -> Option<Self> {
        match tool_name {
            AGENT_TOOL_NAME => Some(if is_session_message_call_str(tool_name, args) {
                Self::SessionMessage
            } else {
                Self::AgentControl
            }),
            PROCESS_TOOL_NAME => Some(match process_verb_from_str(args) {
                ProcessVerb::Spawn => Self::SpawnProcess,
                ProcessVerb::Wait => Self::WaitProcess,
                ProcessVerb::List => Self::ListProcesses,
                ProcessVerb::Read => Self::ReadProcess,
                ProcessVerb::Cancel => Self::CancelProcess,
                ProcessVerb::Help | ProcessVerb::Unknown => Self::ProcessHelp,
            }),
            _ => Self::of(tool_name),
        }
    }

    fn persistence_context(self) -> &'static str {
        match self {
            Self::Goal => "persist goal tool call",
            Self::AgentControl => "persist agent tool call",
            Self::SessionMessage => "persist session-message tool call",
            Self::SpawnProcess => "persist process spawn tool call",
            Self::WaitProcess => "persist process wait tool call",
            Self::ListProcesses => "persist process list tool call",
            Self::ReadProcess => "persist process read tool call",
            Self::CancelProcess => "persist process cancel tool call",
            Self::ProcessHelp => "persist process help tool call",
        }
    }
}

impl DefraSessionHook {
    pub async fn on_completion_call(&self, prompt: &Message, _history: &[Message]) -> HookAction {
        self.on_completion_call_with_context(prompt, _history, None)
            .await
    }

    pub async fn on_completion_call_with_context(
        &self,
        _prompt: &Message,
        _history: &[Message],
        _context: Option<&Message>,
    ) -> HookAction {
        self.state.lock().await.reset_after_user_message();
        self.record_success();
        HookAction::Continue
    }

    pub async fn on_tool_call(
        &self,
        tool_name: &str,
        tool_call_id: Option<String>,
        internal_call_id: &str,
        args: &str,
        context: &gents_loop::tool::ToolCallEnvelope,
    ) -> ToolCallHookAction {
        self.keep_the_worker(internal_call_id, tool_name, args);
        let work: gents_loop::session_hook::WorkerlessControl<'_> = Box::pin(
            self.persist_tool_call(tool_name, tool_call_id, internal_call_id, args, context),
        );
        // A `process wait` sits through its observation here, so it never
        // reaches the loop's foreground path, where a wait lends the worker.
        let action = match HookOwnedTool::of_call(tool_name, args) {
            Some(HookOwnedTool::WaitProcess) => {
                self.answering_without_the_worker(PROCESS_TOOL_NAME, args, work)
                    .await
            }
            _ => work.await,
        };
        if !matches!(action, ToolCallHookAction::Continue) {
            self.release_the_worker(internal_call_id);
        }
        action
    }

    async fn persist_tool_call(
        &self,
        tool_name: &str,
        tool_call_id: Option<String>,
        internal_call_id: &str,
        args: &str,
        context: &gents_loop::tool::ToolCallEnvelope,
    ) -> ToolCallHookAction {
        let accepted = self
            .accepted_tool_calls
            .lock()
            .await
            .get(internal_call_id)
            .cloned();
        let refused = RefusedCall {
            tool_name,
            internal_call_id,
            accepted: accepted.as_ref(),
        };
        let bindings = self.tool_bindings();
        let owned = HookOwnedTool::of_call(tool_name, args).filter(|route| match route {
            HookOwnedTool::Goal => bindings.goal_tools_enabled,
            _ => true,
        });
        if owned == Some(HookOwnedTool::SessionMessage) {
            let result = Box::pin(self.persist_session_message_tool_call(
                tool_name,
                tool_call_id,
                internal_call_id,
                args,
            ))
            .instrument(tracing::info_span!(
                "tool.call",
                tool_name = %tool_name,
                tool_call_id = %internal_call_id,
            ))
            .await;
            return match result {
                Ok(action) => {
                    self.note_tool_persisted();
                    action
                }
                Err(error) => {
                    self.on_tool_persistence_error(
                        HookOwnedTool::SessionMessage.persistence_context(),
                        &error,
                        &refused,
                    )
                    .await
                }
            };
        }
        if let Some(route) = owned {
            let result = Box::pin(async {
                match route {
                    HookOwnedTool::Goal => {
                        self.persist_goal_tool_call(tool_call_id, internal_call_id, args)
                            .await
                    }
                    HookOwnedTool::AgentControl => after_effect(
                        self.persist_agent_control_tool_call(
                            tool_name,
                            tool_call_id,
                            internal_call_id,
                            args,
                        )
                        .await,
                    ),
                    HookOwnedTool::SessionMessage => {
                        unreachable!("session messages are handled above")
                    }
                    HookOwnedTool::SpawnProcess => {
                        self.persist_background_tool_call(
                            tool_call_id,
                            internal_call_id,
                            args,
                            context,
                        )
                        .await
                    }
                    HookOwnedTool::WaitProcess => {
                        self.persist_wait_tool_call(tool_call_id, internal_call_id, args)
                            .await
                    }
                    HookOwnedTool::ListProcesses => {
                        self.persist_list_background_tools_tool_call(
                            tool_call_id,
                            internal_call_id,
                            args,
                        )
                        .await
                    }
                    HookOwnedTool::ReadProcess => {
                        self.persist_read_tool_output_tool_call(
                            tool_call_id,
                            internal_call_id,
                            args,
                        )
                        .await
                    }
                    HookOwnedTool::CancelProcess => after_effect(
                        self.persist_cancel_tool_call(tool_call_id, internal_call_id, args)
                            .await,
                    ),
                    HookOwnedTool::ProcessHelp => {
                        self.persist_process_help_tool_call(tool_call_id, internal_call_id, args)
                            .await
                    }
                }
            })
            .instrument(tracing::info_span!(
                "tool.call",
                tool_name = %tool_name,
                tool_call_id = %internal_call_id,
            ))
            .await;
            return match result {
                Ok(action) => {
                    self.note_tool_persisted();
                    action
                }
                Err(error) => {
                    self.on_tool_persistence_error(route.persistence_context(), &error, &refused)
                        .await
                }
            };
        }

        if let Some(binding) = bindings.job_tools.get(tool_name) {
            let result = Box::pin(self.persist_job_tool_call(
                binding,
                tool_call_id,
                internal_call_id,
                args,
                context,
            ))
            .instrument(tracing::info_span!(
                "tool.call",
                tool_name = %tool_name,
                tool_call_id = %internal_call_id,
            ))
            .await;
            return match result {
                Ok(action) => {
                    self.note_tool_persisted();
                    action
                }
                Err(error) => {
                    self.on_tool_persistence_error("persist job tool call", &error, &refused)
                        .await
                }
            };
        }

        let result: anyhow::Result<()> = Box::pin(async {
            let (session_id, request_id, deadline_at, _seq) =
                self.ensure_assistant_turn_sequence().await?;
            let mut lc = self
                .adopt_accepted_tool_dispatch(
                    &crate::call::hook::ToolDispatch {
                        internal_call_id,
                        provider_call_id: tool_call_id.as_deref(),
                        request_id: &request_id,
                        session_id: &session_id,
                        tool_name,
                        args,
                        deadline_at,
                    },
                    gents_protocol::tool_call::AwaitMode::Foreground,
                )
                .await?;
            lc.start_running().await?;

            self.in_flight_lifecycles
                .lock()
                .await
                .insert(internal_call_id.to_string(), lc);

            Ok(())
        })
        .instrument(tracing::info_span!(
            "tool.call",
            tool_name = %tool_name,
            tool_call_id = %internal_call_id,
        ))
        .await;

        match result {
            Ok(()) => {
                self.note_tool_persisted();
                ToolCallHookAction::Continue
            }
            Err(e) => {
                self.on_tool_persistence_error("persist tool call", &e, &refused)
                    .await
            }
        }
    }

    /// Dispatch a job tool: step 0 runs in the foreground, and the call ends
    /// here unless its output adopts a job.
    async fn persist_job_tool_call(
        &self,
        binding: &crate::background::job::JobBinding,
        tool_call_id: Option<String>,
        internal_call_id: &str,
        args: &str,
        context: &gents_loop::tool::ToolCallEnvelope,
    ) -> anyhow::Result<ToolCallHookAction> {
        let tool_name = binding.tool_name.as_str();
        let (session_id, request_id, deadline_at, _seq) =
            self.ensure_assistant_turn_sequence().await?;
        let mut lifecycle = self
            .adopt_accepted_tool_dispatch(
                &crate::call::hook::ToolDispatch {
                    internal_call_id,
                    provider_call_id: tool_call_id.as_deref(),
                    request_id: &request_id,
                    session_id: &session_id,
                    tool_name,
                    args,
                    deadline_at,
                },
                AwaitMode::Foreground,
            )
            .await?;
        lifecycle.start_running().await?;
        let payload = match serde_json::from_str(args) {
            Ok(args) => crate::background::job::dispatch::run_step0(
                self,
                &mut lifecycle,
                binding,
                args,
                context,
            )
            .await
            .map_err(|error| error.context(AfterEffect))?,
            Err(error) => {
                let payload = invalid_tool_arguments_payload(
                    tool_name,
                    "/",
                    format!("invalid {tool_name} arguments: {error}"),
                );
                lifecycle
                    .fail(&payload, FailureClass::ArgumentInvalid)
                    .await?;
                payload
            }
        };
        Ok(self.skip_tool_result(tool_name, payload))
    }

    pub async fn on_tool_admission_rejected(
        &self,
        tool_name: &str,
        tool_call_id: Option<String>,
        internal_call_id: &str,
        args: &str,
        outcome: &gents_loop::tool_call_lifecycle::ToolOutcome,
    ) -> HookAction {
        let result: anyhow::Result<()> = async {
            let gents_loop::tool_call_lifecycle::ToolOutcome::Failed {
                class,
                denial,
                text,
            } = outcome
            else {
                anyhow::bail!("tool admission rejection must carry a failed outcome");
            };
            let (session_id, request_id, deadline_at, _seq) =
                self.ensure_assistant_turn_sequence().await?;
            let mut lc = self
                .adopt_accepted_tool_dispatch(
                    &crate::call::hook::ToolDispatch {
                        internal_call_id,
                        provider_call_id: tool_call_id.as_deref(),
                        request_id: &request_id,
                        session_id: &session_id,
                        tool_name,
                        args,
                        deadline_at,
                    },
                    gents_protocol::tool_call::AwaitMode::Foreground,
                )
                .await?;
            match denial {
                Some(denial) => lc.spawn_failed_with_command_denial(text, denial).await,
                None => lc.spawn_failed(*class, text).await,
            }
        }
        .instrument(tracing::info_span!(
            "tool.admission_rejected",
            tool_name = %tool_name,
            tool_call_id = %internal_call_id,
        ))
        .await;

        match result {
            Ok(()) => {
                self.record_success();
                HookAction::Continue
            }
            Err(e) => self.on_persistence_error("persist tool admission rejection", &e),
        }
    }

    pub async fn on_tool_result(
        &self,
        tool_name: &str,
        tool_call_id: Option<String>,
        internal_call_id: &str,
        _args: &str,
        outcome: &gents_loop::tool_call_lifecycle::ToolOutcome,
    ) -> ToolResultHookAction {
        self.release_the_worker(internal_call_id);
        use gents_loop::tool_call_lifecycle::ToolOutcome;

        let is_plugin_effect = self
            .effect_lifecycles
            .lock()
            .await
            .contains_key(internal_call_id);
        let persist_result: anyhow::Result<ToolResultHookAction> = async {
            if matches!(
                outcome,
                ToolOutcome::TimedOut { .. } | ToolOutcome::Cancelled
            ) {
                let lifecycle = self
                    .in_flight_lifecycles
                    .lock()
                    .await
                    .remove(internal_call_id);

                if let Some(mut lc) = lifecycle {
                    if !self.foreground_stop_confirmed(&lc, match outcome {
                        ToolOutcome::TimedOut { .. } => RetainedStopReceipt::Timeout,
                        _ => RetainedStopReceipt::Cancel(CancelCause::Interrupted, "request interrupted".to_owned()),
                    }).await {
                        self.in_flight_lifecycles.lock().await.insert(internal_call_id.to_owned(), lc);
                        return Ok(ToolResultHookAction::Terminate {
                            reason: "tool process exit could not be confirmed".to_owned(),
                        });
                    }
                    let receipt = if let Some(doc_id) = lc.doc_id() {
                        self.background_live_outputs.registry.plugin_receipt(doc_id).await
                    } else { None };
                    lc.stage_plugin_receipt(receipt);
                    let output_doc_id = lc.doc_id().map(str::to_owned);
                    if !self.background_executions.settle_retained_stop(&mut lc).await? {
                        match outcome {
                            ToolOutcome::TimedOut { .. } => { let _ = lc.timeout().await?; }
                            _ => { let _ = lc.cancel_during_run(CancelCause::Interrupted).await?; }
                        }
                    }
                    if lc.is_terminal() {
                        if let Some(doc) = lc.doc_id() { self.background_executions.retire_confirmed_stop(lc.tool_call_id(), doc, true); }
                    }
                    self.forget_foreground_evidence(&lc).await;
                    if let Some(output_doc_id) = output_doc_id {
                        self.release_live_output(&output_doc_id).await;
                    }
                } else {
                    tracing::debug!(
                        tool_call_id = %internal_call_id,
                        outcome = ?outcome,
                        "managed terminal tool outcome arrived after lifecycle was already swept"
                    );
                }

                if is_plugin_effect {
                    return Ok(ToolResultHookAction::Continue);
                }
                let reason = match outcome {
                    ToolOutcome::TimedOut { .. } => "tool call deadline exceeded",
                    _ => "tool call cancelled",
                };
                return Ok(ToolResultHookAction::Terminate {
                    reason: reason.to_string(),
                });
            }

            let result = outcome.model_facing_text();

            let tool_call_doc_id = {
                let lifecycles = self.in_flight_lifecycles.lock().await;
                lifecycles
                    .get(internal_call_id)
                    .and_then(|lifecycle| lifecycle.doc_id())
                    .map(str::to_string)
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "on_tool_result: persisted AgentToolCall _docID missing for tool_call_id={internal_call_id}"
                        )
                    })?
            };

            {
                let mut state = self.state.lock().await;
                state.register_tool_result_identity(
                    internal_call_id,
                    None,
                    tool_call_id.as_deref(),
                );
                anyhow::ensure!(
                    state.session_id.is_some(),
                    "session hook missing session id"
                );
            }

            let mut lc = self
                .in_flight_lifecycles
                .lock()
                .await
                .remove(internal_call_id)
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "on_tool_result: no in-flight lifecycle for tool_call_id={internal_call_id}"
                    )
                })?;

            if gents_session::exec::ownership::native_terminal_needs_confirmation(Some(outcome))
                && !self.foreground_stop_confirmed(&lc, RetainedStopReceipt::Failure(outcome.clone())).await {
                self.in_flight_lifecycles.lock().await.insert(internal_call_id.to_owned(), lc);
                return Ok(ToolResultHookAction::Terminate { reason: "tool process exit could not be confirmed".to_owned() });
            }
            self.forget_foreground_evidence(&lc).await;
            lc.stage_plugin_receipt(
                self.background_live_outputs.registry.plugin_receipt(&tool_call_doc_id).await
            );
            lc.stage_deferred_writes(
                self.background_live_outputs.registry.deferred_writes(&tool_call_doc_id).await
            );

            if gents_session::exec::ownership::native_terminal_needs_confirmation(Some(outcome))
                && self.background_executions.settle_retained_stop(&mut lc).await? {
                self.release_live_output(&tool_call_doc_id).await;
                return Ok(ToolResultHookAction::Continue);
            }

            let presentation = self.background_live_outputs.registry
                .take_prepared_presentation(&tool_call_doc_id, result)
                .await?;

            let bounded = presentation
                .is_none()
                .then(|| bounded_tool_result_with_presentation(tool_name, result, &self.truncation_limits))
                .and_then(|(bounded, presentation)| Some((bounded, presentation?)));
            let unstored = lc.clone();
            let written: anyhow::Result<()> = async {
                match (outcome, bounded) {
                    (ToolOutcome::Failed { denial: Some(denial), .. }, _) => {
                        lc.fail_with_command_denial(result, denial).await?;
                    }
                    (ToolOutcome::Completed(_), Some((bounded, presentation))) => {
                        lc.complete_raw_with_presentation(result, &bounded, presentation).await?;
                    }
                    (ToolOutcome::Failed { class, .. }, Some((bounded, presentation))) => {
                        lc.fail_raw_with_presentation(result, &bounded, *class, presentation).await?;
                    }
                    (ToolOutcome::CommandTimedOut { .. }, Some((bounded, presentation))) => {
                        lc.timeout_raw_with_presentation(result, &bounded, presentation).await?;
                    }
                    (ToolOutcome::Completed(_), None) => lc.complete_with_presentation(result, presentation).await?,
                    (ToolOutcome::Failed { class, .. }, None) => {
                        lc.fail_with_presentation(result, *class, presentation).await?;
                    }
                    (ToolOutcome::CommandTimedOut { .. }, None) => {
                        lc.timeout_with_presentation(result, presentation).await?;
                    }
                    (ToolOutcome::TimedOut { .. } | ToolOutcome::Cancelled, _) => {
                        unreachable!("managed terminals returned above")
                    }
                }
                Ok(())
            }
            .await;
            if let Err(error) = written {
                if tool_persistence_action(ToolPersistenceStage::AfterEffect, &error)
                    == ToolPersistenceAction::ReportNotRepeatable
                {
                    return Ok(self
                        .refuse_unstored_result(&unstored, tool_name, internal_call_id, &error)
                        .await);
                }
                return Err(error);
            }

            if lc.is_terminal() { self.background_executions.retire_confirmed_stop(lc.tool_call_id(), &tool_call_doc_id, true); }
            self.release_live_output(&tool_call_doc_id).await;

            if let Some(refusal) = lc.take_plugin_writes_refusal() {
                return Ok(ToolResultHookAction::replace_outcome(ToolOutcome::Failed {
                    class: FailureClass::ToolReturnedError,
                    denial: None,
                    text: refusal,
                }));
            }

            Ok(ToolResultHookAction::Continue)
        }
        .instrument(tracing::info_span!(
            "tool.result",
            tool_name = %tool_name,
            tool_call_id = %internal_call_id,
        ))
        .await;

        match persist_result {
            Ok(action) => {
                self.note_tool_persisted();
                action
            }
            Err(e) => {
                if is_plugin_effect {
                    match decide_persistence_outcome(
                        FailurePolicy::FailClosed,
                        &self.counters,
                        "persist plugin effect",
                        &e,
                    ) {
                        PolicyDecision::Terminate(reason) => {
                            ToolResultHookAction::Terminate { reason }
                        }
                        PolicyDecision::Continue => {
                            unreachable!("plugin effects require durable results")
                        }
                    }
                } else {
                    match self.decide_persistence_outcome("persist tool result", &e) {
                        PolicyDecision::Continue => ToolResultHookAction::Continue,
                        PolicyDecision::Terminate(reason) => {
                            ToolResultHookAction::Terminate { reason }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod route_tests {
    use super::HookOwnedTool;
    use gents_protocol::tool_names::{AGENT_TOOL_NAME, PROCESS_TOOL_NAME};

    /// Every `agent` and `process` verb must route through the hook so its
    /// native stub never runs directly.
    #[test]
    fn every_agent_and_process_verb_is_routed_through_the_hook() {
        for verb in ["new", "message"] {
            let args = format!(r#"{{"argv":["{verb}"]}}"#);
            assert_eq!(
                HookOwnedTool::of_call(AGENT_TOOL_NAME, &args),
                Some(HookOwnedTool::SessionMessage),
                "agent {verb} must route to SessionMessage"
            );
        }
        for verb in [
            "list",
            "sessions",
            "read",
            "interrupt",
            "stop",
            "resume",
            "help",
        ] {
            let args = format!(r#"{{"argv":["{verb}"]}}"#);
            assert_eq!(
                HookOwnedTool::of_call(AGENT_TOOL_NAME, &args),
                Some(HookOwnedTool::AgentControl),
                "agent {verb} must route to AgentControl"
            );
        }
        for (verb, expected) in [
            ("spawn", HookOwnedTool::SpawnProcess),
            ("wait", HookOwnedTool::WaitProcess),
            ("list", HookOwnedTool::ListProcesses),
            ("read", HookOwnedTool::ReadProcess),
            ("cancel", HookOwnedTool::CancelProcess),
            ("help", HookOwnedTool::ProcessHelp),
        ] {
            let args = format!(r#"{{"argv":["{verb}"]}}"#);
            assert_eq!(
                HookOwnedTool::of_call(PROCESS_TOOL_NAME, &args),
                Some(expected),
                "process {verb} must route to {expected:?}"
            );
        }
    }
}
