//! Prompt turn execution, live streaming, tool-call tracking, and cancellation.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use gents_protocol::operations::request::{
    DeliveryChoice, MessageSendInput, RequestInterruptInput, RequestOperationError, RequestReceipt,
    RequestRef, RequestWaitInput,
};
use gents_protocol::request_input::RequestInput;
use gents_protocol::row::AgentRequestRow;
use gents_protocol::session::SessionScope;
use gents_session::operations::request;
use gents_session::session::{
    load_tool_call_presentation, observe_request_output, CanonicalRequestOutput,
};
use gents_session::views::transcript::ToolCallRows;
use gents_store::config_client::ConfigAccess;
use nuclei::sync::{mpsc, watch};
use rapidhash::RapidHashMap;

use super::approvals::{run_turn_approvals, PermissionDispatch};
use super::decision::{
    advance_stream, tool_status, tool_update, turn_outcome, GentsToolStatus, PromptOutcome,
    TerminalState, ToolEmission, ToolStatus, TurnEndReason,
};
use super::session::{parse_json_or_string, send_update, AcpError, PreparedPrompt, SessionBridge};
use super::wire::{
    tool_kind_for, ContentBlock, PromptResult, SessionUpdate, StopReason, ToolCallContent,
};

const TURN_WAIT_TIMEOUT_SECS: u64 = 86_400;
const TURN_WAIT_POLL_SECS: u64 = 1;

pub(super) struct ActiveTurnControl {
    turn_gen: u64,
    request_id: Mutex<String>,
    cancel_requested: AtomicBool,
    cancel_tx: watch::Sender<bool>,
}

impl ActiveTurnControl {
    pub(super) fn new(turn_gen: u64, request_id: String) -> (Arc<Self>, watch::Receiver<bool>) {
        let (cancel_tx, cancel_rx) = watch::channel(false);
        (
            Arc::new(Self {
                turn_gen,
                request_id: Mutex::new(request_id),
                cancel_requested: AtomicBool::new(false),
                cancel_tx,
            }),
            cancel_rx,
        )
    }

    pub(super) fn turn_gen(&self) -> u64 {
        self.turn_gen
    }

    fn update_request_id(&self, request_id: String) {
        *self
            .request_id
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = request_id;
    }

    pub(super) fn request_id(&self) -> String {
        self.request_id
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub(super) fn mark_cancelled(&self) {
        self.cancel_requested.store(true, Ordering::SeqCst);
        let _ = self.cancel_tx.send(true);
    }

    pub(super) fn is_cancelled(&self) -> bool {
        self.cancel_requested.load(Ordering::SeqCst)
    }
}

pub(super) async fn cancel_request(
    bridge: &SessionBridge,
    request_id: &str,
) -> Result<(), AcpError> {
    let target_ref = RequestRef {
        node_did: bridge.node_did().to_owned(),
        requester_did: None,
        request_id: request_id.to_owned(),
    };
    let effective_id = match request::resolve_current(bridge.access(), &target_ref).await {
        Ok(Some(row)) => row.request_id,
        _ => request_id.to_owned(),
    };
    request::interrupt(
        bridge.access(),
        RequestInterruptInput {
            request: RequestRef {
                node_did: bridge.node_did().to_owned(),
                requester_did: None,
                request_id: effective_id,
            },
        },
    )
    .await
    .map(|_| ())
    .map_err(|error| AcpError::Runtime(error.to_string()))
}

pub(super) async fn run_prompt(
    bridge: &SessionBridge,
    prepared: PreparedPrompt,
    control: Arc<ActiveTurnControl>,
    cancel_rx: watch::Receiver<bool>,
    outgoing: mpsc::Sender<String>,
    permission_tx: mpsc::Sender<PermissionDispatch>,
) -> Result<PromptResult, AcpError> {
    if control.is_cancelled() {
        return Ok(PromptResult {
            stop_reason: StopReason::Cancelled,
        });
    }
    let signer = bridge
        .access()
        .client_signer()
        .map_err(AcpError::from_err)?;
    let request_id = control.request_id();
    let send_input = MessageSendInput {
        node_did: bridge.node_did().to_owned(),
        session_id: Some(prepared.session_id.clone()),
        agent_did: prepared.agent_did,
        request_id: Some(request_id.clone()),
        content: prepared.content,
        input: RequestInput {
            cwd: Some(prepared.cwd),
            attachments: prepared.attachments,
            ..RequestInput::default()
        },
        delivery: DeliveryChoice::Queue,
        ..MessageSendInput::default()
    };

    let receipt = match gents::operations::request::send(bridge.access(), &signer, send_input).await
    {
        Ok(receipt) => receipt,
        Err(
            error @ (RequestOperationError::ReceiptUnavailable { .. }
            | RequestOperationError::Unconfirmed { .. }),
        ) => {
            if control.is_cancelled() {
                let _ = cancel_request(bridge, &request_id).await;
                return Ok(PromptResult {
                    stop_reason: StopReason::Cancelled,
                });
            }
            let _ = cancel_request(bridge, &request_id).await;
            return Err(AcpError::Runtime(error.to_string()));
        }
        Err(error) => {
            if control.is_cancelled() {
                return Ok(PromptResult {
                    stop_reason: StopReason::Cancelled,
                });
            }
            return Err(AcpError::Runtime(error.to_string()));
        }
    };
    control.update_request_id(receipt.request_id.clone());

    if control.is_cancelled() {
        let _ = cancel_request(bridge, &receipt.request_id).await;
    }

    let (turn_ended_tx, turn_ended_rx) = watch::channel(false);
    let approval_task = bridge.local_home().map(|home| {
        nuclei::spawn(run_turn_approvals(
            home.to_path_buf(),
            receipt.session_id.clone(),
            control.clone(),
            cancel_rx.clone(),
            turn_ended_rx,
            permission_tx.clone(),
        ))
    });

    let stream_state = nuclei::sync::Mutex::new(TurnStreamState::default());
    let request_ref = RequestRef {
        node_did: bridge.node_did().to_owned(),
        requester_did: receipt.requester_did.clone(),
        request_id: receipt.request_id.clone(),
    };

    let mut last_state = None;
    let wait_result = request::wait(
        bridge.access(),
        RequestWaitInput {
            request: request_ref.clone(),
            timeout_secs: TURN_WAIT_TIMEOUT_SECS,
            poll_secs: TURN_WAIT_POLL_SECS,
        },
        &mut last_state,
        || {
            let request_ref = request_ref.clone();
            let receipt = receipt.clone();
            let outgoing = outgoing.clone();
            let control = control.clone();
            let stream_state = &stream_state;
            async move {
                Ok(poll_turn_progress(
                    bridge,
                    &request_ref,
                    &receipt,
                    &control,
                    stream_state,
                    &outgoing,
                )
                .await)
            }
        },
    )
    .await;

    let _ = turn_ended_tx.send(true);
    if let Some(task) = approval_task {
        task.await;
    }

    let (final_row, final_output) = match wait_result {
        Ok(pair) => pair,
        Err(error) => {
            if control.is_cancelled() {
                return Ok(PromptResult {
                    stop_reason: StopReason::Cancelled,
                });
            }
            return Err(AcpError::Runtime(error.to_string()));
        }
    };

    flush_final_progress(
        bridge,
        &final_row,
        &final_output,
        &receipt,
        &stream_state,
        &outgoing,
    )
    .await;

    let terminal = final_row
        .lifecycle_state
        .and_then(TerminalState::from_lifecycle)
        .unwrap_or(TerminalState::Failed);
    let end_reason = TurnEndReason::parse(final_row.end_reason.as_deref());
    match turn_outcome(terminal, end_reason, control.is_cancelled()) {
        PromptOutcome::EndTurn => Ok(PromptResult {
            stop_reason: StopReason::EndTurn,
        }),
        PromptOutcome::MaxTurnRequests => Ok(PromptResult {
            stop_reason: StopReason::MaxTurnRequests,
        }),
        PromptOutcome::Cancelled => Ok(PromptResult {
            stop_reason: StopReason::Cancelled,
        }),
        PromptOutcome::Error => {
            let reason = final_row
                .failure_reason
                .as_deref()
                .map(str::trim)
                .filter(|reason| !reason.is_empty())
                .unwrap_or("request terminated unsuccessfully")
                .to_owned();
            Err(AcpError::TurnFailed(reason))
        }
    }
}

#[derive(Default)]
struct TurnStreamState {
    source: Option<(String, u32)>,
    emitted_reasoning: String,
    emitted_body: String,
    seen_tools: RapidHashMap<String, SeenTool>,
    cancel_interrupt_sent: bool,
}

#[derive(Clone, PartialEq, Eq)]
struct SeenTool {
    status: ToolStatus,
    output: Option<String>,
}

async fn poll_turn_progress(
    bridge: &SessionBridge,
    request_ref: &RequestRef,
    receipt: &RequestReceipt,
    control: &ActiveTurnControl,
    stream_state: &nuclei::sync::Mutex<TurnStreamState>,
    outgoing: &mpsc::Sender<String>,
) -> bool {
    let mut state = stream_state.lock().await;
    if control.is_cancelled()
        && !state.cancel_interrupt_sent
        && cancel_request(bridge, &control.request_id()).await.is_ok()
    {
        state.cancel_interrupt_sent = true;
    }

    let mut progressed = false;
    let current_row = match request::resolve_current(bridge.access(), request_ref).await {
        Ok(row) => row,
        Err(error) => {
            tracing::warn!(%error, request_id = %request_ref.request_id, "transient ACP request poll failed");
            None
        }
    };

    let active_request_doc_id = current_row
        .as_ref()
        .and_then(|row| row.doc_id.as_deref())
        .unwrap_or(&receipt.request_doc_id);
    if let Some(row) = &current_row {
        if row.request_id != control.request_id() {
            control.update_request_id(row.request_id.clone());
        }
        match observe_request_output(bridge.access(), row).await {
            Ok(output) => {
                if emit_output_deltas(&receipt.session_id, &output, &mut state, outgoing).await {
                    progressed = true;
                }
            }
            Err(error) => {
                tracing::warn!(%error, request_id = %row.request_id, "transient ACP output observation failed");
            }
        }
    }

    match emit_tool_updates(
        bridge.access(),
        receipt,
        active_request_doc_id,
        &mut state,
        outgoing,
    )
    .await
    {
        Ok(changed) => progressed |= changed,
        Err(error) => {
            tracing::warn!(%error, request_id = %receipt.request_id, "transient ACP tool poll failed");
        }
    }
    progressed
}

async fn flush_final_progress(
    bridge: &SessionBridge,
    row: &AgentRequestRow,
    output: &CanonicalRequestOutput,
    receipt: &RequestReceipt,
    stream_state: &nuclei::sync::Mutex<TurnStreamState>,
    outgoing: &mpsc::Sender<String>,
) {
    let mut state = stream_state.lock().await;
    let active_request_doc_id = row.doc_id.as_deref().unwrap_or(&receipt.request_doc_id);
    if let Err(error) = emit_tool_updates(
        bridge.access(),
        receipt,
        active_request_doc_id,
        &mut state,
        outgoing,
    )
    .await
    {
        tracing::warn!(%error, request_id = %row.request_id, "final ACP tool flush failed");
    }
    let final_output = if matches!(output, CanonicalRequestOutput::Absent) {
        match observe_request_output(bridge.access(), row).await {
            Ok(observed) => observed,
            Err(error) => {
                tracing::warn!(%error, request_id = %row.request_id, "final ACP output flush failed");
                return;
            }
        }
    } else {
        output.clone()
    };
    let _ = emit_output_deltas(&receipt.session_id, &final_output, &mut state, outgoing).await;
}

impl TurnStreamState {
    fn select_stream(&mut self, source: Option<(&str, u32)>) -> bool {
        let Some(source) = source else { return false };
        if self
            .source
            .as_ref()
            .is_some_and(|(request, turn)| (request.as_str(), *turn) == source)
        {
            return false;
        }
        self.source = Some((source.0.to_owned(), source.1));
        self.emitted_body.clear();
        self.emitted_reasoning.clear();
        true
    }
}

async fn emit_output_deltas(
    session_id: &str,
    output: &CanonicalRequestOutput,
    state: &mut TurnStreamState,
    outgoing: &mpsc::Sender<String>,
) -> bool {
    let mut progressed = false;
    let (presentation, source) = match output {
        CanonicalRequestOutput::Live(presentation)
        | CanonicalRequestOutput::Settling(presentation) => {
            let source = presentation
                .selected_source
                .as_ref()
                .and_then(|selected| match &selected.source {
                    gents_protocol::output::OutputSource::ProviderTurn { turn_index, .. } => {
                        Some((selected.request_doc_id.as_str(), *turn_index))
                    }
                    _ => None,
                });
            (presentation, source)
        }
        CanonicalRequestOutput::Published {
            presentation,
            header,
            ..
        }
        | CanonicalRequestOutput::TerminalMessage {
            presentation,
            header,
            ..
        } => {
            let source = header.request_doc_id.as_deref().and_then(|id| {
                gents_protocol::output::rows::provider_turn_index(&header.message_key, id)
                    .map(|index| (id, index))
            });
            (presentation, source)
        }
        _ => return false,
    };
    state.select_stream(source);
    let reasoning = presentation.reasoning_markdown.as_deref();
    let body =
        (!presentation.body_markdown.is_empty()).then_some(presentation.body_markdown.as_str());
    if let Some(observed_reasoning) = reasoning {
        if let Some(delta) = advance_stream(&mut state.emitted_reasoning, observed_reasoning) {
            send_update(
                outgoing,
                session_id,
                SessionUpdate::AgentThoughtChunk {
                    content: ContentBlock::text(delta),
                },
            )
            .await;
            progressed = true;
        }
    }
    if let Some(observed_body) = body {
        if let Some(delta) = advance_stream(&mut state.emitted_body, observed_body) {
            send_update(
                outgoing,
                session_id,
                SessionUpdate::AgentMessageChunk {
                    content: ContentBlock::text(delta),
                },
            )
            .await;
            progressed = true;
        }
    }
    progressed
}

async fn emit_tool_updates(
    access: &ConfigAccess,
    receipt: &RequestReceipt,
    request_doc_id: &str,
    state: &mut TurnStreamState,
    outgoing: &mpsc::Sender<String>,
) -> anyhow::Result<bool> {
    let scope = SessionScope {
        node_did: receipt.node_did.clone(),
        session_id: receipt.session_id.clone(),
        requester_did: receipt.requester_did.clone(),
    };
    let rows = access
        .read_view(&ToolCallRows::for_request(scope.clone(), request_doc_id))
        .await?;
    let mut progressed = false;
    for row in &rows {
        let Some(doc_id) = row.doc_id.as_deref() else {
            continue;
        };
        let tool_call_id = row.tool_call_key.clone();
        let tool_name = row.tool_name.as_deref().unwrap_or("tool").to_owned();
        let raw_status = row
            .lifecycle_state
            .as_deref()
            .or(row.status.as_deref())
            .unwrap_or("running");
        let mapped_status = tool_status(GentsToolStatus::from_persisted(raw_status));

        let presentation = load_tool_call_presentation(
            access,
            doc_id,
            &scope.node_did,
            &scope.session_id,
            scope.requester_did.as_deref(),
        )
        .await
        .ok();
        let output_text = presentation
            .as_ref()
            .and_then(|p| p.result.as_ref().or(p.live_output.as_ref()))
            .cloned();

        let previous = state.seen_tools.get(&tool_call_id);
        let emission = tool_update(
            previous.is_some(),
            previous.is_some_and(|prev| prev.status != mapped_status),
            previous.is_some_and(|prev| prev.output != output_text),
        );
        match emission {
            ToolEmission::None => {}
            ToolEmission::Create => {
                let raw_input = presentation
                    .as_ref()
                    .map(|p| parse_json_or_string(&p.arguments));
                let raw_output = output_text.as_deref().map(parse_json_or_string);
                let content = output_text
                    .as_deref()
                    .map(tool_text_content)
                    .unwrap_or_default();
                send_update(
                    outgoing,
                    &receipt.session_id,
                    SessionUpdate::ToolCall {
                        tool_call_id: tool_call_id.clone(),
                        title: tool_name.clone(),
                        kind: tool_kind_for(&tool_name),
                        status: mapped_status,
                        raw_input,
                        raw_output,
                        content,
                    },
                )
                .await;
                state.seen_tools.insert(
                    tool_call_id,
                    SeenTool {
                        status: mapped_status,
                        output: output_text,
                    },
                );
                progressed = true;
            }
            ToolEmission::Update => {
                let content = output_text.as_deref().map(tool_text_content);
                let raw_output = output_text.as_deref().map(parse_json_or_string);
                send_update(
                    outgoing,
                    &receipt.session_id,
                    SessionUpdate::ToolCallUpdate {
                        tool_call_id: tool_call_id.clone(),
                        status: Some(mapped_status),
                        content,
                        raw_output,
                    },
                )
                .await;
                state.seen_tools.insert(
                    tool_call_id,
                    SeenTool {
                        status: mapped_status,
                        output: output_text,
                    },
                );
                progressed = true;
            }
        }
    }
    Ok(progressed)
}

fn tool_text_content(text: &str) -> Vec<ToolCallContent> {
    vec![ToolCallContent::Content {
        content: ContentBlock::text(text),
    }]
}

#[cfg(test)]
mod stream_tests {
    use super::*;
    use gents_protocol::output::{OutputSource, OutputWriter};
    use gents_protocol::rendered_request::{CaptureScope, CaptureScopeKind};
    use gents_session::session::{CanonicalPresentation, CanonicalSelectedSource};

    fn source(turn_index: u32) -> CanonicalSelectedSource {
        CanonicalSelectedSource {
            request_doc_id: "request".into(),
            source: OutputSource::ProviderTurn {
                scope: CaptureScope {
                    kind: CaptureScopeKind::Inference,
                    seq: 0,
                },
                turn_index,
                attempt: 0,
            },
            writer: OutputWriter::RequestExecution {
                execution_generation: "generation".into(),
            },
        }
    }

    #[test]
    fn stream_selection_follows_lean() {
        gents_lean_vocab::families::acp_adapter_starts_stream::replay(|i| {
            let mut state = TurnStreamState {
                source: Some(("request".into(), 0)),
                ..Default::default()
            };
            let observed = i.has_source.then_some(("request", u32::from(!i.same_call)));
            state.select_stream(observed)
        });
    }

    #[nuclei::test]
    async fn answer_after_tool_starts_fresh_body_and_reasoning_streams() {
        let mut state = TurnStreamState::default();
        let (tx, mut rx) = mpsc::channel(16);
        for (turn, body, thought) in [
            (0, "Let me look.", "Check"),
            (1, "The answer is 42.", "Done"),
        ] {
            let output = CanonicalRequestOutput::Live(CanonicalPresentation {
                body_markdown: body.into(),
                reasoning_markdown: Some(thought.into()),
                selected_source: Some(source(turn)),
            });
            assert!(emit_output_deltas("session", &output, &mut state, &tx).await);
            assert!(!emit_output_deltas("session", &output, &mut state, &tx).await);
            for expected in [thought, body] {
                let frame: serde_json::Value =
                    serde_json::from_str(&rx.try_recv().unwrap()).unwrap();
                assert_eq!(frame["params"]["update"]["content"]["text"], expected);
            }
        }
        use gents_protocol::output::{
            MessagePublication, MessageRole, OutputOutcome, TranscriptMessage,
        };
        let terminal = CanonicalRequestOutput::TerminalMessage {
            header: TranscriptMessage {
                message_key: gents_protocol::output::rows::provider_message_key(
                    "request",
                    &source(2).source,
                ),
                session_id: "session".into(),
                node_did: "node".into(),
                requester_did: None,
                request_doc_id: Some("request".into()),
                publication: MessagePublication::RequestExecution {
                    execution_generation: "generation".into(),
                },
                outcome: OutputOutcome::Complete,
                sequence: 3,
                role: MessageRole::Assistant,
                native_id: None,
                native_request_id: None,
                blocks: vec![],
                created_at: "2026-12-01T00:00:00Z".into(),
            },
            message: gents_protocol::message::Message::assistant("Final answer"),
            presentation: CanonicalPresentation {
                body_markdown: "Final answer".into(),
                reasoning_markdown: None,
                selected_source: None,
            },
        };
        assert!(emit_output_deltas("session", &terminal, &mut state, &tx).await);
        assert!(!emit_output_deltas("session", &terminal, &mut state, &tx).await);
        let frame: serde_json::Value = serde_json::from_str(&rx.try_recv().unwrap()).unwrap();
        assert_eq!(frame["params"]["update"]["content"]["text"], "Final answer");
        assert!(rx.try_recv().is_err());
    }
}
