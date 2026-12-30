use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::anyhow;
use chrono::{DateTime, Utc};
use gents_loop::live_output::{LiveOutputStream, LiveToolOutputWriter};
use gents_loop::tool::ToolCallEnvelope;
use gents_loop::tool_call_lifecycle::runtime::{deadline_remaining, ToolOutcome};
use gents_loop::tool_call_lifecycle::FailureClass;
use gents_loop::truncation::{truncate_text, TruncationLimits, TruncationMode};
use gents_protocol::mcp::{CallToolResult, CreateTaskResult, GetTaskResult, TaskStatus};
use gents_session::mcp::pool::{
    clamp_poll_interval_ms, classify_poll_failure, decide_mcp_task_creation,
    decide_mcp_task_poll_step, effective_task_lifetime_ms, poll_failure_to_failure_class,
    McpCallFailureClass, McpTaskCreationAction, McpTaskPollAction, McpTaskPollObservation,
    MAX_CONSECUTIVE_POLL_FAILURES,
};
use gents_session::session::question::{self, FileQuestion, Withdrawal};
use gents_store::config_client::ConfigAccess;
use nuclei::sync::{oneshot, CancellationToken};

use super::call::{CALL_TOOL_MAX_BYTES, CALL_TOOL_MAX_LINES, CALL_TOOL_NAME};
use super::shared::{
    extract_text, lookup_service, outbound_node_did, MetaToolContext, MetaToolError,
    ResolvedMcpService, StructuredToolError,
};

pub const MCP_TASK_CANCEL_TIMEOUT: Duration = Duration::from_secs(2);
const MCP_TASK_POLL_RPC_TIMEOUT: Duration = Duration::from_secs(30);

pub struct McpTaskPromotion {
    pub service_id: String,
    pub tool_name: String,
    pub resolved_service: ResolvedMcpService,
    pub connect_timeout: Duration,
    pub initial_task: CreateTaskResult,
    pub ctx: MetaToolContext,
}

#[derive(Clone)]
pub struct McpTaskHandoff {
    sender: Arc<Mutex<Option<oneshot::Sender<McpTaskPromotion>>>>,
}

impl McpTaskHandoff {
    pub fn promote(&self, promotion: McpTaskPromotion) -> Result<(), Box<McpTaskPromotion>> {
        let sender = self
            .sender
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        match sender {
            Some(sender) => sender.send(promotion).map_err(Box::new),
            None => Err(Box::new(promotion)),
        }
    }
}

pub fn with_mcp_task_handoff(
    envelope: ToolCallEnvelope,
) -> (ToolCallEnvelope, oneshot::Receiver<McpTaskPromotion>) {
    let (tx, rx) = oneshot::channel();
    let handoff = McpTaskHandoff {
        sender: Arc::new(Mutex::new(Some(tx))),
    };
    (envelope.with_extension(handoff), rx)
}

pub(super) fn mcp_task_handoff(envelope: &ToolCallEnvelope) -> Option<&McpTaskHandoff> {
    envelope.extensions().get::<McpTaskHandoff>()
}

#[derive(Clone)]
pub struct McpTaskAttentionContext {
    pub access: ConfigAccess,
    pub tool_call_doc_id: String,
    pub request_doc_id: String,
    pub request_id: String,
    pub session_id: String,
    /// The open core Question this task's input request filed.
    pub open_question_doc_id: Arc<Mutex<Option<String>>>,
}

#[derive(Clone)]
pub struct McpTaskBackgroundBinding {
    pub attention: McpTaskAttentionContext,
    pub cancel_token: CancellationToken,
    pub active: Arc<AtomicBool>,
    pub terminal_outcome: Arc<Mutex<Option<ToolOutcome>>>,
}

pub fn with_mcp_task_background_binding(
    envelope: ToolCallEnvelope,
    binding: McpTaskBackgroundBinding,
) -> ToolCallEnvelope {
    envelope.with_extension(binding)
}

pub(super) fn mcp_task_background_binding(
    envelope: &ToolCallEnvelope,
) -> Option<&McpTaskBackgroundBinding> {
    envelope.extensions().get::<McpTaskBackgroundBinding>()
}

pub fn effective_task_deadline(
    now: DateTime<Utc>,
    background_deadline_at: DateTime<Utc>,
    created_at: Option<&str>,
    task_ttl_ms: Option<i64>,
) -> DateTime<Utc> {
    let bg_remaining = (background_deadline_at - now)
        .to_std()
        .unwrap_or(Duration::ZERO);
    let bg_ms = u64::try_from(bg_remaining.as_millis()).unwrap_or(u64::MAX);
    let ttl_remaining_ms = match task_ttl_ms {
        Some(ttl) if ttl > 0 => {
            if let Some(created) = created_at
                .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
                .map(|value| value.with_timezone(&Utc))
            {
                match chrono::TimeDelta::try_milliseconds(ttl)
                    .and_then(|delta| created.checked_add_signed(delta))
                {
                    Some(expiry) if expiry <= now => {
                        return now.min(background_deadline_at);
                    }
                    Some(expiry) => {
                        let remaining = (expiry - now).num_milliseconds();
                        Some(u64::try_from(remaining).unwrap_or(u64::MAX).max(1))
                    }
                    // Overflowing server-supplied ttlMs exceeds any finite local
                    // deadline; let Lean's background cap govern.
                    None => None,
                }
            } else {
                u64::try_from(ttl).ok()
            }
        }
        _ => None,
    };
    let effective_ms = effective_task_lifetime_ms(bg_ms, ttl_remaining_ms);
    let Some(delta) = i64::try_from(effective_ms)
        .ok()
        .and_then(chrono::TimeDelta::try_milliseconds)
    else {
        return background_deadline_at;
    };
    now.checked_add_signed(delta)
        .map_or(background_deadline_at, |deadline| {
            deadline.min(background_deadline_at)
        })
}

pub(super) fn format_call_tool_result(
    service_id: &str,
    tool_name: &str,
    result: &CallToolResult,
) -> Result<String, MetaToolError> {
    if result.is_error == Some(true) {
        let error_text = extract_text(result);
        return Err(anyhow!(
            "tool '{}' on service '{}' returned an error: {}",
            tool_name,
            service_id,
            if error_text.is_empty() {
                "(no error message)".to_string()
            } else {
                error_text
            }
        )
        .into());
    }

    let text = extract_text(result);
    if text.is_empty() {
        return Ok("(tool returned no text content)".to_string());
    }

    let limits = TruncationLimits {
        max_bytes: CALL_TOOL_MAX_BYTES,
        max_lines: CALL_TOOL_MAX_LINES,
    };
    let (capped, _trigger, _was_truncated) = truncate_text(&text, TruncationMode::Head, &limits);
    Ok(capped)
}

pub(super) struct InlineTaskTarget<'a> {
    pub ctx: &'a MetaToolContext,
    pub service: &'a ResolvedMcpService,
    pub service_id: &'a str,
    pub tool_name: &'a str,
    pub connect_timeout: Duration,
    pub call_timeout: Duration,
}

pub(super) async fn settle_inline_task(
    target: InlineTaskTarget<'_>,
    task: &CreateTaskResult,
    action: McpTaskCreationAction,
) -> Result<String, MetaToolError> {
    let service_id = target.service_id;
    let tool_name = target.tool_name;
    match action {
        McpTaskCreationAction::SettleInlineCompleted => {
            let result = if task.result.is_some() {
                task.decode_call_tool_result().map_err(|error| {
                    MetaToolError::structured(StructuredToolError::unsupported_protocol_response(
                        service_id,
                        tool_name,
                        "mcp_task_invalid_result",
                        error.to_string(),
                    ))
                })?
            } else {
                let node_did = outbound_node_did(target.service, target.ctx);
                let detailed = nuclei::time::timeout(
                    target.call_timeout.min(MCP_TASK_POLL_RPC_TIMEOUT),
                    target.ctx.mcp_pool.get_task(
                        service_id,
                        &target.service.endpoint,
                        &task.task_id,
                        node_did,
                        target.connect_timeout,
                    ),
                )
                .await
                .map_err(|_| {
                    anyhow!(
                        "tasks/get for completed MCP task '{}' on service '{}' timed out",
                        task.task_id,
                        service_id
                    )
                })?
                .map_err(|failure| anyhow!("tasks/get failed: {failure}"))?;
                if detailed.task_id != task.task_id {
                    return Err(MetaToolError::structured(
                        StructuredToolError::unsupported_protocol_response(
                            service_id,
                            tool_name,
                            "mcp_task_id_mismatch",
                            format!(
                                "tasks/get returned mismatched taskId '{}' (expected '{}')",
                                detailed.task_id, task.task_id
                            ),
                        ),
                    ));
                }
                if detailed.status != TaskStatus::Completed {
                    return Err(MetaToolError::structured(
                        StructuredToolError::unsupported_protocol_response(
                            service_id,
                            tool_name,
                            "mcp_task_unexpected_status",
                            format!(
                                "tasks/get for completed task '{}' returned status '{}'",
                                detailed.task_id,
                                detailed.status.as_str()
                            ),
                        ),
                    ));
                }
                detailed.decode_call_tool_result().map_err(|error| {
                    MetaToolError::structured(StructuredToolError::unsupported_protocol_response(
                        service_id,
                        tool_name,
                        "mcp_task_invalid_result",
                        error.to_string(),
                    ))
                })?
            };
            format_call_tool_result(service_id, tool_name, &result)
        }
        McpTaskCreationAction::SettleInlineFailed => {
            if task.status == TaskStatus::Cancelled {
                let detail = task
                    .status_message
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .unwrap_or("cancelled by server");
                return Err(anyhow!(
                    "MCP task '{}' for tool '{}' on service '{}' was cancelled: {}",
                    task.task_id,
                    tool_name,
                    service_id,
                    detail
                )
                .into());
            }
            let detail = format_task_failure_detail(
                &task.task_id,
                task.error.as_ref(),
                task.status_message.as_deref(),
            );
            Err(anyhow!(
                "MCP task '{}' for tool '{}' on service '{}' failed: {}",
                task.task_id,
                tool_name,
                service_id,
                detail
            )
            .into())
        }
        McpTaskCreationAction::RunInBackground
        | McpTaskCreationAction::RunInBackgroundWithAttention => {
            unreachable!("settle_inline_task only handles terminal creation actions")
        }
    }
}

pub async fn cancel_remote_task_best_effort(promotion: &McpTaskPromotion) {
    let service = match lookup_service(&promotion.ctx, &promotion.service_id).await {
        Ok(current) if current == promotion.resolved_service => current,
        Ok(_) => {
            tracing::warn!(
                service_id = %promotion.service_id,
                task_id = %promotion.initial_task.task_id,
                "skipping MCP tasks/cancel because service route changed"
            );
            return;
        }
        Err(error) => {
            tracing::warn!(
                service_id = %promotion.service_id,
                task_id = %promotion.initial_task.task_id,
                %error,
                "skipping MCP tasks/cancel because service authorization lookup failed"
            );
            return;
        }
    };
    let node_did = outbound_node_did(&service, &promotion.ctx);
    let cancel_future = promotion.ctx.mcp_pool.cancel_task(
        &promotion.service_id,
        &service.endpoint,
        &promotion.initial_task.task_id,
        node_did,
        promotion.connect_timeout.min(MCP_TASK_CANCEL_TIMEOUT),
    );
    match nuclei::time::timeout(MCP_TASK_CANCEL_TIMEOUT, cancel_future).await {
        Ok(Ok(_)) => {}
        Ok(Err(error)) => {
            tracing::warn!(
                service_id = %promotion.service_id,
                task_id = %promotion.initial_task.task_id,
                %error,
                "best-effort MCP tasks/cancel failed"
            );
        }
        Err(_) => {
            tracing::warn!(
                service_id = %promotion.service_id,
                task_id = %promotion.initial_task.task_id,
                "best-effort MCP tasks/cancel timed out"
            );
        }
    }
}

/// The title of the Question an MCP task's input request files.
pub fn mcp_input_question_title(service_id: &str, tool_name: &str) -> String {
    format!("{service_id}/{tool_name}: input required")
}

/// Withdraw the open Question an MCP task's input request filed. When no
/// document ID is tracked in memory (for example, after a cancel or drop
/// between `question::file` committing and recording `open_question_doc_id`),
/// falls back to withdrawing open Questions scoped to this tool call. Returns
/// false when the withdrawal failed and a Question may still be open.
pub async fn withdraw_open_mcp_question(ctx: &McpTaskAttentionContext) -> bool {
    let doc_id = ctx
        .open_question_doc_id
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    match doc_id {
        Some(doc_id) => match question::withdraw(&ctx.access, &doc_id).await {
            Ok(Withdrawal::Withdrawn | Withdrawal::Closed) => {
                *ctx.open_question_doc_id
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
                true
            }
            Err(error) => {
                tracing::warn!(
                    question_doc_id = %doc_id,
                    tool_call_doc_id = %ctx.tool_call_doc_id,
                    %error,
                    "failed to withdraw the Question of an MCP task that left input_required"
                );
                false
            }
        },
        None => match withdraw_recovered_mcp_question(
            &ctx.access,
            &ctx.request_id,
            &ctx.tool_call_doc_id,
        )
        .await
        {
            Ok(_) => true,
            Err(error) => {
                tracing::warn!(
                    tool_call_doc_id = %ctx.tool_call_doc_id,
                    request_id = %ctx.request_id,
                    %error,
                    "failed to sweep open Questions for an MCP task"
                );
                false
            }
        },
    }
}

/// Recovery settles a backgrounded MCP call whose poll loop is gone:
/// withdraw the open Question the call `tool_call_doc_id` filed in
/// `request_id`. A Question another call of the same tool filed in that
/// request stays open.
pub async fn withdraw_recovered_mcp_question(
    access: &ConfigAccess,
    request_id: &str,
    tool_call_doc_id: &str,
) -> anyhow::Result<usize> {
    question::withdraw_open(access, request_id, tool_call_doc_id).await
}

pub async fn run_mcp_task_poll_loop(
    promotion: Arc<McpTaskPromotion>,
    background_deadline_at: DateTime<Utc>,
    cancellation_token: CancellationToken,
    live_output: Option<LiveToolOutputWriter>,
    attention: Option<McpTaskAttentionContext>,
) -> ToolOutcome {
    let mut attention_handle = AttentionHandle::new(attention);
    let mut last_streamed: Option<(TaskStatus, Option<String>)> = None;
    let mut poll_interval_ms = clamp_poll_interval_ms(promotion.initial_task.poll_interval_ms);
    let mut deadline_at = effective_task_deadline(
        Utc::now(),
        background_deadline_at,
        Some(promotion.initial_task.created_at.as_str()),
        promotion.initial_task.ttl_ms,
    );
    let mut consecutive_poll_failures = 0usize;

    stream_status_if_changed(
        live_output.as_ref(),
        &mut last_streamed,
        &promotion.initial_task.task_id,
        promotion.initial_task.status,
        promotion.initial_task.status_message.as_deref(),
    )
    .await;

    let Some(initial_remaining) = deadline_remaining(Some(deadline_at)) else {
        unreachable!("effective MCP task deadline is always present")
    };
    if cancellation_token.is_cancelled() || initial_remaining.is_zero() {
        let action = decide_mcp_task_poll_step(
            cancellation_token.is_cancelled(),
            initial_remaining.is_zero(),
            McpTaskPollObservation::Working,
            attention_handle.is_open(),
            false,
        );
        return finish_local_stop(action, &promotion, &mut attention_handle, deadline_at).await;
    }

    if decide_mcp_task_creation(promotion.initial_task.status)
        == McpTaskCreationAction::RunInBackgroundWithAttention
    {
        attention_handle
            .open_or_update(
                &promotion,
                promotion.initial_task.status_message.as_deref(),
                promotion.initial_task.input_requests.as_ref(),
            )
            .await;
    }

    loop {
        let Some(remaining) = deadline_remaining(Some(deadline_at)) else {
            unreachable!("effective MCP task deadline is always present")
        };
        if cancellation_token.is_cancelled() || remaining.is_zero() {
            let action = decide_mcp_task_poll_step(
                cancellation_token.is_cancelled(),
                remaining.is_zero(),
                McpTaskPollObservation::Working,
                attention_handle.is_open(),
                false,
            );
            return finish_local_stop(action, &promotion, &mut attention_handle, deadline_at).await;
        }

        let wait = Duration::from_millis(poll_interval_ms).min(remaining);
        let cancelled_during_wait = nuclei::select! {
            biased;
            _ = cancellation_token.cancelled() => true,
            _ = nuclei::time::sleep(wait) => false,
        };
        let remaining_after_wait = deadline_remaining(Some(deadline_at)).unwrap_or(Duration::ZERO);
        if cancelled_during_wait || remaining_after_wait.is_zero() {
            let action = decide_mcp_task_poll_step(
                cancelled_during_wait || cancellation_token.is_cancelled(),
                remaining_after_wait.is_zero(),
                McpTaskPollObservation::Working,
                attention_handle.is_open(),
                false,
            );
            return finish_local_stop(action, &promotion, &mut attention_handle, deadline_at).await;
        }

        let poll_outcome = poll_task_once(
            &promotion,
            remaining_after_wait.min(MCP_TASK_POLL_RPC_TIMEOUT),
            &cancellation_token,
        )
        .await;

        let (observation, polled_task, poll_error) = match poll_outcome {
            PollAttempt::Cancelled => {
                let action = decide_mcp_task_poll_step(
                    true,
                    false,
                    McpTaskPollObservation::Working,
                    attention_handle.is_open(),
                    false,
                );
                return finish_local_stop(action, &promotion, &mut attention_handle, deadline_at)
                    .await;
            }
            PollAttempt::Polled(task) => {
                consecutive_poll_failures = 0;
                poll_interval_ms = clamp_poll_interval_ms(
                    task.poll_interval_ms
                        .or(promotion.initial_task.poll_interval_ms),
                );
                deadline_at = effective_task_deadline(
                    Utc::now(),
                    background_deadline_at,
                    Some(task.created_at.as_str()),
                    task.ttl_ms,
                );
                stream_status_if_changed(
                    live_output.as_ref(),
                    &mut last_streamed,
                    &task.task_id,
                    task.status,
                    task.status_message.as_deref(),
                )
                .await;
                (
                    McpTaskPollObservation::from_status(task.status),
                    Some(task),
                    None,
                )
            }
            PollAttempt::Failed { class, message } => {
                let observation = classify_poll_failure(class);
                if observation == McpTaskPollObservation::PollTransientFailure {
                    consecutive_poll_failures = consecutive_poll_failures.saturating_add(1);
                }
                (observation, None, Some((class, message)))
            }
        };

        let deadline_exceeded =
            deadline_remaining(Some(deadline_at)).is_some_and(|duration| duration.is_zero());
        let action = decide_mcp_task_poll_step(
            cancellation_token.is_cancelled(),
            deadline_exceeded,
            observation,
            attention_handle.is_open(),
            consecutive_poll_failures >= MAX_CONSECUTIVE_POLL_FAILURES,
        );

        if let std::ops::ControlFlow::Break(outcome) = apply_poll_action(
            action,
            &promotion,
            polled_task,
            poll_error,
            deadline_at,
            live_output.as_ref(),
            &mut attention_handle,
        )
        .await
        {
            return outcome;
        }
    }
}

async fn apply_poll_action(
    action: McpTaskPollAction,
    promotion: &McpTaskPromotion,
    polled_task: Option<Box<GetTaskResult>>,
    poll_error: Option<(McpCallFailureClass, String)>,
    deadline_at: DateTime<Utc>,
    live_output: Option<&LiveToolOutputWriter>,
    attention_handle: &mut AttentionHandle,
) -> std::ops::ControlFlow<ToolOutcome, ()> {
    match action {
        McpTaskPollAction::ContinuePolling => std::ops::ControlFlow::Continue(()),
        McpTaskPollAction::OpenOrUpdateAttentionAndPoll => {
            let message = polled_task
                .as_ref()
                .and_then(|task| task.status_message.as_deref());
            let input_requests = polled_task
                .as_ref()
                .and_then(|task| task.input_requests.as_ref());
            attention_handle
                .open_or_update(promotion, message, input_requests)
                .await;
            std::ops::ControlFlow::Continue(())
        }
        McpTaskPollAction::CloseAttentionAndPoll => {
            attention_handle.close().await;
            std::ops::ControlFlow::Continue(())
        }
        McpTaskPollAction::SettleCompleted => {
            attention_handle.close_terminal().await;
            std::ops::ControlFlow::Break(
                settle_completed_poll(promotion, polled_task, live_output).await,
            )
        }
        McpTaskPollAction::SettleFailed => {
            attention_handle.close_terminal().await;
            let detail = match polled_task.as_ref() {
                Some(task) => format_task_failure_detail(
                    &task.task_id,
                    task.error.as_ref(),
                    task.status_message.as_deref(),
                ),
                None => format!(
                    "task '{}' failed without error details",
                    promotion.initial_task.task_id
                ),
            };
            std::ops::ControlFlow::Break(ToolOutcome::Failed {
                class: FailureClass::ToolReturnedError,
                denial: None,
                text: format!(
                    "MCP task '{}' for tool '{}' on service '{}' failed: {}",
                    promotion.initial_task.task_id,
                    promotion.tool_name,
                    promotion.service_id,
                    detail
                ),
            })
        }
        McpTaskPollAction::CancelRemoteAndSettleFailed => {
            attention_handle.close_terminal().await;
            cancel_remote_task_best_effort(promotion).await;
            let (class, message) = poll_error.unwrap_or((
                McpCallFailureClass::ProtocolOrToolError,
                "MCP task polling failed".to_owned(),
            ));
            std::ops::ControlFlow::Break(ToolOutcome::Failed {
                class: poll_failure_to_failure_class(class),
                denial: None,
                text: format!(
                    "MCP task '{}' for tool '{}' on service '{}' failed while polling: {}",
                    promotion.initial_task.task_id,
                    promotion.tool_name,
                    promotion.service_id,
                    message
                ),
            })
        }
        McpTaskPollAction::SettleCancelled => {
            attention_handle.close_terminal().await;
            std::ops::ControlFlow::Break(ToolOutcome::Cancelled)
        }
        McpTaskPollAction::CancelRemoteAndSettleCancelled
        | McpTaskPollAction::CancelRemoteAndSettleTimedOut => std::ops::ControlFlow::Break(
            finish_local_stop(action, promotion, attention_handle, deadline_at).await,
        ),
    }
}

async fn settle_completed_poll(
    promotion: &McpTaskPromotion,
    polled_task: Option<Box<GetTaskResult>>,
    live_output: Option<&LiveToolOutputWriter>,
) -> ToolOutcome {
    let Some(task) = polled_task else {
        return ToolOutcome::Failed {
            class: FailureClass::External,
            denial: None,
            text: format!(
                "MCP task '{}' completed without a poll payload",
                promotion.initial_task.task_id
            ),
        };
    };
    match task
        .decode_call_tool_result()
        .map_err(|error| {
            MetaToolError::structured(StructuredToolError::unsupported_protocol_response(
                &promotion.service_id,
                &promotion.tool_name,
                "mcp_task_invalid_result",
                error.to_string(),
            ))
        })
        .and_then(|result| {
            format_call_tool_result(&promotion.service_id, &promotion.tool_name, &result)
        }) {
        Ok(text) => {
            if let Some(writer) = live_output {
                let _ = writer
                    .append_and_prepare_tail_presentation(LiveOutputStream::Stdout, &text)
                    .await;
            }
            ToolOutcome::Completed(text)
        }
        Err(error) => ToolOutcome::from_dispatch(CALL_TOOL_NAME, Err(error.into_dispatch_error())),
    }
}

pub(super) async fn run_inline_mcp_task(
    promotion: McpTaskPromotion,
    context: &ToolCallEnvelope,
) -> Result<String, MetaToolError> {
    let runtime = context.runtime();
    let background_binding = mcp_task_background_binding(context).cloned();
    let _active_guard = background_binding.as_ref().map(|binding| {
        binding.active.store(true, Ordering::Release);
        ActiveFlagGuard(Arc::clone(&binding.active))
    });
    let background_deadline_at = runtime
        .as_ref()
        .and_then(|scope| scope.deadline_at)
        .unwrap_or_else(|| Utc::now() + chrono::Duration::seconds(300));
    let cancellation_token = background_binding
        .as_ref()
        .map(|binding| binding.cancel_token.clone())
        .or_else(|| {
            runtime
                .as_ref()
                .map(|scope| scope.cancellation_token.clone())
        })
        .unwrap_or_default();
    let live_output = runtime.and_then(|scope| scope.live_output);
    let attention = background_binding
        .as_ref()
        .map(|binding| binding.attention.clone());
    let terminal_outcome_slot = background_binding
        .as_ref()
        .map(|binding| Arc::clone(&binding.terminal_outcome));

    let outcome = run_mcp_task_poll_loop(
        Arc::new(promotion),
        background_deadline_at,
        cancellation_token,
        live_output,
        attention,
    )
    .await;
    if let Some(slot) = terminal_outcome_slot {
        *slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(outcome.clone());
    }
    match outcome {
        ToolOutcome::Completed(output) => Ok(output),
        ToolOutcome::Failed { text, .. } | ToolOutcome::CommandTimedOut { text } => {
            Err(anyhow!("{text}").into())
        }
        ToolOutcome::TimedOut { .. } => Err(anyhow!("MCP task timed out before completion").into()),
        ToolOutcome::Cancelled => Err(anyhow!("MCP task was cancelled").into()),
    }
}

struct ActiveFlagGuard(Arc<AtomicBool>);

impl Drop for ActiveFlagGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

async fn finish_local_stop(
    action: McpTaskPollAction,
    promotion: &McpTaskPromotion,
    attention_handle: &mut AttentionHandle,
    deadline_at: DateTime<Utc>,
) -> ToolOutcome {
    // Withdraw the Question before waiting on remote tasks/cancel so a slow
    // remote cancel or process cleanup grace window cannot leave it open.
    attention_handle.close_terminal().await;
    cancel_remote_task_best_effort(promotion).await;
    match action {
        McpTaskPollAction::CancelRemoteAndSettleTimedOut => ToolOutcome::TimedOut {
            deadline_at: Some(deadline_at),
        },
        _ => ToolOutcome::Cancelled,
    }
}

enum PollAttempt {
    Cancelled,
    Polled(Box<GetTaskResult>),
    Failed {
        class: McpCallFailureClass,
        message: String,
    },
}

async fn poll_task_once(
    promotion: &McpTaskPromotion,
    timeout: Duration,
    cancellation_token: &CancellationToken,
) -> PollAttempt {
    let service = match lookup_service(&promotion.ctx, &promotion.service_id).await {
        Ok(current) if current == promotion.resolved_service => current,
        Ok(_) => {
            return PollAttempt::Failed {
                class: McpCallFailureClass::ProtocolOrToolError,
                message: "MCP service route changed while task was running".to_owned(),
            };
        }
        Err(error) => {
            return PollAttempt::Failed {
                class: McpCallFailureClass::ProtocolOrToolError,
                message: format!("{error:#}"),
            };
        }
    };
    let node_did = outbound_node_did(&service, &promotion.ctx);
    let get_future = promotion.ctx.mcp_pool.get_task(
        &promotion.service_id,
        &service.endpoint,
        &promotion.initial_task.task_id,
        node_did,
        promotion.connect_timeout.min(timeout),
    );
    nuclei::select! {
        biased;
        _ = cancellation_token.cancelled() => PollAttempt::Cancelled,
        result = nuclei::time::timeout(timeout, get_future) => match result {
            Ok(Ok(task)) if task.task_id != promotion.initial_task.task_id => PollAttempt::Failed {
                class: McpCallFailureClass::ProtocolOrToolError,
                message: format!(
                    "tasks/get returned mismatched taskId '{}' (expected '{}')",
                    task.task_id, promotion.initial_task.task_id
                ),
            },
            Ok(Ok(task)) => PollAttempt::Polled(Box::new(task)),
            Ok(Err(failure)) => PollAttempt::Failed {
                class: failure.class(),
                message: failure.to_string(),
            },
            Err(_) => PollAttempt::Failed {
                class: McpCallFailureClass::TimedOut,
                message: format!("tasks/get timed out after {}s", timeout.as_secs()),
            },
        },
    }
}

async fn stream_status_if_changed(
    live_output: Option<&LiveToolOutputWriter>,
    last_streamed: &mut Option<(TaskStatus, Option<String>)>,
    task_id: &str,
    status: TaskStatus,
    status_message: Option<&str>,
) {
    let normalized = status_message
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned);
    let current = (status, normalized);
    if last_streamed.as_ref() == Some(&current) {
        return;
    }
    if let Some(writer) = live_output {
        let status_label = status.as_str();
        let line = match current.1.as_deref() {
            Some(message) => format!("[mcp task {task_id}] {status_label}: {message}\n"),
            None => format!("[mcp task {task_id}] {status_label}\n"),
        };
        writer
            .append(LiveOutputStream::Stdout, line.as_bytes())
            .await;
    }
    *last_streamed = Some(current);
}

fn format_task_failure_detail(
    task_id: &str,
    error: Option<&gents_protocol::mcp::JsonRpcError>,
    status_message: Option<&str>,
) -> String {
    match (
        error,
        status_message.map(str::trim).filter(|s| !s.is_empty()),
    ) {
        (Some(rpc), Some(message)) => format!("{rpc} ({message})"),
        (Some(rpc), None) => rpc.to_string(),
        (None, Some(message)) => message.to_owned(),
        (None, None) => format!("task '{task_id}' failed without error details"),
    }
}

/// The longest summary an MCP input Question carries, in bytes: a service
/// controls the status message and the input keys, and the prompt is stored
/// and shown whole.
const MCP_INPUT_SUMMARY_MAX_BYTES: usize = 4_000;

/// The prompt of the Question an MCP task in `input_required` files: the
/// service's status message, or the requested input keys, shortened to
/// [`MCP_INPUT_SUMMARY_MAX_BYTES`], then where the answer goes.
fn mcp_input_question_prompt(
    service_id: &str,
    status_message: Option<&str>,
    input_requests: Option<&serde_json::Map<String, serde_json::Value>>,
) -> String {
    let summary = status_message
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| match input_requests.filter(|map| !map.is_empty()) {
            Some(map) => {
                let mut keys: Vec<&str> = map.keys().map(String::as_str).collect();
                keys.sort_unstable();
                format!("MCP task requires input ({})", keys.join(", "))
            }
            None => "MCP task requires input to continue".to_owned(),
        });
    let summary = gents_protocol::failure_text::truncate(&summary, MCP_INPUT_SUMMARY_MAX_BYTES);
    format!("{summary}\n\nYour answer goes to the Agent as a new message, not to {service_id}.")
}

struct AttentionHandle {
    ctx: Option<McpTaskAttentionContext>,
    /// The prompt of the open Question.
    last_prompt: Option<String>,
    /// Questions filed so far; each new one is its own filing.
    filed: usize,
}

impl AttentionHandle {
    fn new(ctx: Option<McpTaskAttentionContext>) -> Self {
        Self {
            ctx,
            last_prompt: None,
            filed: 0,
        }
    }

    fn is_open(&self) -> bool {
        self.ctx.as_ref().is_some_and(|ctx| {
            ctx.open_question_doc_id
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_some()
        })
    }

    /// Ask the person behind the request for the input the task needs. The
    /// answer reaches the Agent as a new message, not the service. Questions
    /// are not edited: new text withdraws the open one and files another.
    async fn open_or_update(
        &mut self,
        promotion: &McpTaskPromotion,
        status_message: Option<&str>,
        input_requests: Option<&serde_json::Map<String, serde_json::Value>>,
    ) {
        let Some(ctx) = self.ctx.clone() else {
            return;
        };
        let prompt =
            mcp_input_question_prompt(&promotion.service_id, status_message, input_requests);
        if self.is_open() {
            if self.last_prompt.as_ref() == Some(&prompt) {
                return;
            }
            if !withdraw_open_mcp_question(&ctx).await {
                return;
            }
            self.last_prompt = None;
        }
        let addressee = match question::addressee_for_request_doc(
            &promotion.ctx.node,
            &ctx.access,
            &ctx.request_doc_id,
            &promotion.ctx.node_did,
            promotion.ctx.actor.as_str(),
        )
        .await
        {
            Ok(Some(did)) => did,
            Ok(None) => {
                tracing::debug!(
                    tool_call_doc_id = %ctx.tool_call_doc_id,
                    task_id = %promotion.initial_task.task_id,
                    "no one to ask for MCP input_required"
                );
                return;
            }
            Err(error) => {
                tracing::warn!(
                    tool_call_doc_id = %ctx.tool_call_doc_id,
                    task_id = %promotion.initial_task.task_id,
                    %error,
                    "failed to resolve whom to ask for MCP input_required"
                );
                return;
            }
        };
        let asked = gents_protocol::question::Question {
            prompt: prompt.clone(),
            options: Vec::new(),
            multi_select: false,
            allow_free_text: true,
            optional: false,
            recommended_order: None,
        };
        let title = mcp_input_question_title(&promotion.service_id, &promotion.tool_name);
        match question::file(
            &ctx.access,
            FileQuestion {
                node_did: &promotion.ctx.node_did,
                addressee_did: &addressee,
                session_id: &ctx.session_id,
                request_id: &ctx.request_id,
                request_doc_id: &ctx.request_doc_id,
                title: &title,
                question: &asked,
                occasion: Some(question::Occasion {
                    scope: &ctx.tool_call_doc_id,
                    ordinal: self.filed + 1,
                }),
            },
        )
        .await
        {
            Ok((_, row)) => {
                *ctx.open_question_doc_id
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(row.doc_id);
                self.last_prompt = Some(prompt);
                self.filed += 1;
            }
            Err(error) => {
                tracing::warn!(
                    tool_call_doc_id = %ctx.tool_call_doc_id,
                    task_id = %promotion.initial_task.task_id,
                    %error,
                    "failed to file the Question for MCP input_required"
                );
            }
        }
    }

    async fn close(&mut self) -> bool {
        let Some(ctx) = self.ctx.as_ref() else {
            return true;
        };
        if withdraw_open_mcp_question(ctx).await {
            self.last_prompt = None;
            true
        } else {
            false
        }
    }

    async fn close_terminal(&mut self) {
        if !self.close().await {
            let _ = self.close().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effective_task_deadline_handles_extreme_server_ttl_without_panic() {
        let now = Utc::now();
        let bg_deadline = now + chrono::Duration::seconds(300);
        let created_at = now.to_rfc3339();
        let clamped = effective_task_deadline(now, bg_deadline, Some(&created_at), Some(i64::MAX));
        assert_eq!(clamped, bg_deadline);
    }

    #[test]
    fn a_long_mcp_status_message_is_shortened_in_the_question_prompt() {
        let tail = "\n\nYour answer goes to the Agent as a new message, not to svc.";
        let long = "é".repeat(MCP_INPUT_SUMMARY_MAX_BYTES);
        let prompt = mcp_input_question_prompt("svc", Some(&long), None);
        let summary = prompt
            .strip_suffix(tail)
            .expect("the fixed sentence is kept");
        assert!(summary.len() <= MCP_INPUT_SUMMARY_MAX_BYTES);
        assert!(summary.ends_with(gents_protocol::failure_text::TRUNCATION_MARKER));

        let mut keys = serde_json::Map::new();
        for index in 0..MCP_INPUT_SUMMARY_MAX_BYTES {
            keys.insert(format!("key{index}"), serde_json::Value::Null);
        }
        let prompt = mcp_input_question_prompt("svc", None, Some(&keys));
        let summary = prompt
            .strip_suffix(tail)
            .expect("the fixed sentence is kept");
        assert!(summary.len() <= MCP_INPUT_SUMMARY_MAX_BYTES);
        assert!(summary.ends_with(gents_protocol::failure_text::TRUNCATION_MARKER));

        let short = mcp_input_question_prompt("svc", Some("  Pick a repo  "), None);
        assert_eq!(short, format!("Pick a repo{tail}"));
    }
}
