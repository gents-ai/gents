//! Gents runtime session bridge for the ACP IDE adapter.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gents_documents::views::agents::AgentList;
use gents_protocol::error_chain::ErrorChain;
use gents_protocol::operations::request::{
    DeliveryChoice, MessageSendInput, RequestInterruptInput, RequestReceipt, RequestRef,
    RequestWaitInput,
};
use gents_protocol::operations::session::{SessionOperationError, SessionRef};
use gents_protocol::request_input::{RequestAttachment, RequestInput};
use gents_protocol::row::{AgentRequestRow, AgentToolCallRow};
use gents_protocol::session::SessionScope;
use gents_session::operations::{request, session};
use gents_session::plugin_approval::{self as approval, Answer};
use gents_session::session::{
    load_tool_call_presentation, observe_request_output, CanonicalRequestOutput,
};
use gents_session::views::requests::{RequestOrder, RequestRows};
use gents_session::views::transcript::{Scope, ToolCallRows};
use gents_store::config_client::ConfigAccess;
use nuclei::sync::{mpsc, oneshot, watch};
use rapidhash::{RapidHashMap, RapidHashSet};
use serde_json::Value;

use super::decision::{
    advance_stream, resolve_permission, tool_status, tool_update, turn_outcome, GentsToolStatus,
    PermissionOutcome, PromptOutcome, TerminalState, ToolEmission, ToolStatus,
};
use super::wire::{
    encode_notification, tool_kind_for, ContentBlock, JsonRpcErrorObject, LoadSessionParams,
    LoadSessionResult, NewSessionParams, NewSessionResult, PermissionOption, PermissionOptionKind,
    PermissionResponseOutcome, PermissionToolCall, PromptParams, PromptResult,
    RequestPermissionParams, RequestPermissionResult, SessionUpdate, SessionUpdateNotification,
    StopReason, ToolCallContent, ToolKind, INTERNAL_ERROR, INVALID_PARAMS, INVALID_REQUEST,
    METHOD_NOT_FOUND, RESOURCE_NOT_FOUND,
};

const TURN_WAIT_TIMEOUT_SECS: u64 = 86_400;
const TURN_WAIT_POLL_SECS: u64 = 1;
const LOAD_HISTORY_LIMIT: u64 = 100;
const APPROVAL_HEARTBEAT: Duration = Duration::from_secs(5);

#[derive(Debug, thiserror::Error)]
pub enum AcpError {
    #[error("connection is not initialized; call `initialize` first")]
    NotInitialized,
    #[error("connection is already initialized")]
    AlreadyInitialized,
    #[error("method not found: {0}")]
    MethodNotFound(String),
    #[error("invalid params: {0}")]
    InvalidParams(String),
    #[error("session not found: {0}")]
    SessionNotFound(String),
    #[error("session {0} already has an active prompt turn")]
    SessionBusy(String),
    #[error("turn failed: {0}")]
    TurnFailed(String),
    #[error("runtime error: {0}")]
    Runtime(String),
}

impl AcpError {
    pub fn to_rpc(&self) -> JsonRpcErrorObject {
        let code = match self {
            Self::NotInitialized | Self::AlreadyInitialized | Self::SessionBusy(_) => {
                INVALID_REQUEST
            }
            Self::MethodNotFound(_) => METHOD_NOT_FOUND,
            Self::InvalidParams(_) => INVALID_PARAMS,
            Self::SessionNotFound(_) => RESOURCE_NOT_FOUND,
            Self::TurnFailed(_) | Self::Runtime(_) => INTERNAL_ERROR,
        };
        JsonRpcErrorObject {
            code,
            message: self.to_string(),
            data: None,
        }
    }

    fn from_err<E>(error: E) -> Self
    where
        E: Into<anyhow::Error>,
    {
        let error = error.into();
        Self::Runtime(ErrorChain(error.as_ref()).to_string())
    }
}

#[derive(Debug, Clone)]
struct SessionRecord {
    cwd: String,
    agent_did: Option<String>,
}

pub(super) struct ActiveTurnControl {
    request_id: Mutex<Option<String>>,
    cancel_requested: AtomicBool,
    cancel_tx: watch::Sender<bool>,
}

impl ActiveTurnControl {
    pub(super) fn new() -> (Arc<Self>, watch::Receiver<bool>) {
        let (cancel_tx, cancel_rx) = watch::channel(false);
        (
            Arc::new(Self {
                request_id: Mutex::new(None),
                cancel_requested: AtomicBool::new(false),
                cancel_tx,
            }),
            cancel_rx,
        )
    }

    fn set_request_id(&self, request_id: String) {
        *self
            .request_id
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(request_id);
    }

    pub(super) fn request_id(&self) -> Option<String> {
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

pub(super) struct PermissionDispatch {
    pub(super) params: RequestPermissionParams,
    pub(super) reply: oneshot::Sender<Result<RequestPermissionResult, String>>,
}

pub(super) struct PreparedPrompt {
    pub(super) session_id: String,
    pub(super) cwd: String,
    pub(super) agent_did: Option<String>,
    pub(super) content: String,
    pub(super) attachments: Vec<RequestAttachment>,
}

pub struct SessionBridge {
    access: ConfigAccess,
    node_did: String,
    default_agent_did: Option<String>,
    local_home: Option<PathBuf>,
    sessions: Mutex<RapidHashMap<String, SessionRecord>>,
}

impl SessionBridge {
    pub fn new(
        access: ConfigAccess,
        node_did: String,
        default_agent_did: Option<String>,
        local_home: Option<PathBuf>,
    ) -> Self {
        Self {
            access,
            node_did,
            default_agent_did,
            local_home,
            sessions: Mutex::new(RapidHashMap::default()),
        }
    }

    pub(super) fn session_known(&self, session_id: &str) -> bool {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(session_id)
    }

    fn validate_cwd(cwd: &str) -> Result<String, AcpError> {
        let trimmed = cwd.trim();
        if trimmed.is_empty() {
            return Err(AcpError::InvalidParams("cwd must not be empty".to_owned()));
        }
        if !Path::new(trimmed).is_absolute() {
            return Err(AcpError::InvalidParams(format!(
                "cwd must be an absolute path: {trimmed}"
            )));
        }
        Ok(trimmed.to_owned())
    }

    pub async fn new_session(
        &self,
        params: NewSessionParams,
    ) -> Result<NewSessionResult, AcpError> {
        let cwd = Self::validate_cwd(&params.cwd)?;
        let agents = self
            .access
            .read_view(&AgentList::new(&self.node_did))
            .await
            .map_err(AcpError::from_err)?;
        if agents.is_empty() {
            return Err(AcpError::Runtime(
                "this client reads no agent on the node: its access may be revoked or not yet approved"
                    .to_owned(),
            ));
        }
        let session_id = uuid::Uuid::new_v4().to_string();
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                session_id.clone(),
                SessionRecord {
                    cwd,
                    agent_did: self.default_agent_did.clone(),
                },
            );
        Ok(NewSessionResult { session_id })
    }

    pub async fn load_session(
        &self,
        params: LoadSessionParams,
        outgoing: &mpsc::Sender<String>,
    ) -> Result<LoadSessionResult, AcpError> {
        let cwd = Self::validate_cwd(&params.cwd)?;
        let session_id = params.session_id.trim();
        if session_id.is_empty() {
            return Err(AcpError::InvalidParams(
                "sessionId must not be empty".to_owned(),
            ));
        }
        let reference = SessionRef {
            node_did: self.node_did.clone(),
            session_id: session_id.to_owned(),
            requester_did: None,
        };
        let entry = match session::get(&self.access, &reference).await {
            Ok(entry) => entry,
            Err(SessionOperationError::NotFound { .. }) => {
                return Err(AcpError::SessionNotFound(session_id.to_owned()));
            }
            Err(error) => return Err(AcpError::Runtime(error.to_string())),
        };
        let scope = SessionScope::from(&entry.session);
        let mut rows = self
            .access
            .read_view(
                &RequestRows::new(Scope::Session(scope.clone()))
                    .show_unreadable()
                    .public()
                    .order(RequestOrder::Newest)
                    .limit(LOAD_HISTORY_LIMIT),
            )
            .await
            .map_err(AcpError::from_err)?;
        rows.reverse();

        for row in &rows {
            if let Some(content) = row.content.as_deref().filter(|content| !content.is_empty()) {
                send_update(
                    outgoing,
                    &entry.session.session_id,
                    SessionUpdate::UserMessageChunk {
                        content: ContentBlock::text(content),
                    },
                )
                .await;
            }
            if let Some(request_doc_id) = row.doc_id.as_deref() {
                let tool_rows = self
                    .access
                    .read_view(&ToolCallRows::for_request(scope.clone(), request_doc_id))
                    .await
                    .map_err(AcpError::from_err)?;
                for tool in &tool_rows {
                    replay_tool_call(&self.access, outgoing, &scope, tool).await?;
                }
            }
            let output = observe_request_output(&self.access, row)
                .await
                .map_err(AcpError::from_err)?;
            let (reasoning, body) = extract_presentation(&output);
            if let Some(thought) = reasoning.filter(|thought| !thought.is_empty()) {
                send_update(
                    outgoing,
                    &entry.session.session_id,
                    SessionUpdate::AgentThoughtChunk {
                        content: ContentBlock::text(thought),
                    },
                )
                .await;
            }
            if let Some(text) = body.filter(|text| !text.is_empty()) {
                send_update(
                    outgoing,
                    &entry.session.session_id,
                    SessionUpdate::AgentMessageChunk {
                        content: ContentBlock::text(text),
                    },
                )
                .await;
            }
        }

        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                entry.session.session_id.clone(),
                SessionRecord {
                    cwd,
                    agent_did: Some(entry.session.agent_did),
                },
            );
        Ok(LoadSessionResult {})
    }

    pub(super) fn prepare_prompt(&self, params: PromptParams) -> Result<PreparedPrompt, AcpError> {
        let record = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&params.session_id)
            .cloned()
            .ok_or_else(|| AcpError::SessionNotFound(params.session_id.clone()))?;
        let (content, attachments) = convert_prompt_blocks(params.prompt)?;
        Ok(PreparedPrompt {
            session_id: params.session_id,
            cwd: record.cwd,
            agent_did: record.agent_did,
            content,
            attachments,
        })
    }

    pub(super) async fn run_prompt(
        &self,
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
        let signer = self.access.client_signer().map_err(AcpError::from_err)?;
        let request_id = uuid::Uuid::new_v4().to_string();

        let send_input = MessageSendInput {
            node_did: self.node_did.clone(),
            session_id: Some(prepared.session_id.clone()),
            agent_did: prepared.agent_did,
            request_id: Some(request_id),
            content: prepared.content,
            input: RequestInput {
                cwd: Some(prepared.cwd),
                attachments: prepared.attachments,
                ..RequestInput::default()
            },
            delivery: DeliveryChoice::Queue,
            ..MessageSendInput::default()
        };
        let receipt = gents::operations::request::send(&self.access, &signer, send_input)
            .await
            .map_err(|error| AcpError::Runtime(error.to_string()))?;
        control.set_request_id(receipt.request_id.clone());

        if control.is_cancelled() {
            let _ = self.cancel_request(&receipt.request_id).await;
        }

        let stream_state = nuclei::sync::Mutex::new(TurnStreamState::default());
        let request_ref = RequestRef {
            node_did: self.node_did.clone(),
            requester_did: receipt.requester_did.clone(),
            request_id: receipt.request_id.clone(),
        };

        let mut last_state = None;
        let (final_row, final_output) = request::wait(
            &self.access,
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
                let permission_tx = permission_tx.clone();
                let mut cancel_rx = cancel_rx.clone();
                let stream_state = &stream_state;
                async move {
                    self.poll_turn_progress(
                        &request_ref,
                        &receipt,
                        stream_state,
                        &outgoing,
                        &permission_tx,
                        &mut cancel_rx,
                    )
                    .await
                }
            },
        )
        .await
        .map_err(|error| AcpError::Runtime(error.to_string()))?;

        let _ = self
            .flush_final_progress(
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
        match turn_outcome(terminal, control.is_cancelled()) {
            PromptOutcome::EndTurn => Ok(PromptResult {
                stop_reason: StopReason::EndTurn,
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

    pub(super) async fn cancel_request(&self, request_id: &str) -> Result<(), AcpError> {
        request::interrupt(
            &self.access,
            RequestInterruptInput {
                request: RequestRef {
                    node_did: self.node_did.clone(),
                    requester_did: None,
                    request_id: request_id.to_owned(),
                },
            },
        )
        .await
        .map(|_| ())
        .map_err(|error| AcpError::Runtime(error.to_string()))
    }

    async fn poll_turn_progress(
        &self,
        request_ref: &RequestRef,
        receipt: &RequestReceipt,
        stream_state: &nuclei::sync::Mutex<TurnStreamState>,
        outgoing: &mpsc::Sender<String>,
        permission_tx: &mpsc::Sender<PermissionDispatch>,
        cancel_rx: &mut watch::Receiver<bool>,
    ) -> anyhow::Result<bool> {
        let mut progressed = false;

        if let Some(home) = &self.local_home {
            if self
                .poll_local_approvals(
                    home,
                    &receipt.session_id,
                    stream_state,
                    permission_tx,
                    cancel_rx,
                )
                .await?
            {
                progressed = true;
            }
        }

        let mut state = stream_state.lock().await;
        if let Some(row) = request::resolve_current(&self.access, request_ref).await? {
            let output = observe_request_output(&self.access, &row).await?;
            if emit_output_deltas(&receipt.session_id, &output, &mut state, outgoing).await {
                progressed = true;
            }
        }
        if emit_tool_updates(&self.access, receipt, &mut state, outgoing).await? {
            progressed = true;
        }
        Ok(progressed)
    }

    async fn flush_final_progress(
        &self,
        row: &AgentRequestRow,
        output: &CanonicalRequestOutput,
        receipt: &RequestReceipt,
        stream_state: &nuclei::sync::Mutex<TurnStreamState>,
        outgoing: &mpsc::Sender<String>,
    ) -> anyhow::Result<()> {
        let mut state = stream_state.lock().await;
        let _ = emit_tool_updates(&self.access, receipt, &mut state, outgoing).await?;
        let final_output = if matches!(output, CanonicalRequestOutput::Absent) {
            observe_request_output(&self.access, row).await?
        } else {
            output.clone()
        };
        let _ = emit_output_deltas(&receipt.session_id, &final_output, &mut state, outgoing).await;
        Ok(())
    }

    async fn poll_local_approvals(
        &self,
        home: &Path,
        session_id: &str,
        stream_state: &nuclei::sync::Mutex<TurnStreamState>,
        permission_tx: &mpsc::Sender<PermissionDispatch>,
        cancel_rx: &mut watch::Receiver<bool>,
    ) -> anyhow::Result<bool> {
        let should_mark = {
            let mut state = stream_state.lock().await;
            let now = Instant::now();
            let due = state
                .last_approval_mark
                .is_none_or(|last| now.duration_since(last) >= APPROVAL_HEARTBEAT);
            if due {
                state.last_approval_mark = Some(now);
            }
            due
        };

        let home_owned = home.to_path_buf();
        let pending =
            nuclei::task::spawn_blocking(move || -> anyhow::Result<Vec<approval::Request>> {
                if should_mark {
                    approval::mark_listening(&home_owned)?;
                }
                approval::pending_requests(&home_owned)
            })
            .await?;

        let mut handled = false;
        for req in pending {
            if req
                .session_id
                .as_deref()
                .is_some_and(|scoped| scoped != session_id)
            {
                continue;
            }
            {
                let mut state = stream_state.lock().await;
                if !state.asked_approvals.insert(req.id.clone()) {
                    continue;
                }
            }
            handled = true;
            let offered = req.answers();
            let options = build_permission_options(&offered);
            let tool_kind = if req.command().is_some() {
                ToolKind::Execute
            } else {
                ToolKind::Edit
            };
            let params = RequestPermissionParams {
                session_id: session_id.to_owned(),
                tool_call: PermissionToolCall {
                    tool_call_id: format!("approval:{}", req.id),
                    title: req.prompt(),
                    kind: tool_kind,
                },
                options,
            };
            let (reply_tx, reply_rx) = oneshot::channel();
            let outcome = if permission_tx
                .send(PermissionDispatch {
                    params,
                    reply: reply_tx,
                })
                .await
                .is_err()
            {
                PermissionOutcome::TransportError
            } else {
                nuclei::select! {
                    response = reply_rx => match response {
                        Ok(Ok(result)) => classify_permission_response(result.outcome),
                        Ok(Err(_)) | Err(_) => PermissionOutcome::TransportError,
                    },
                    changed = cancel_rx.changed() => {
                        let _ = changed;
                        PermissionOutcome::Cancelled
                    }
                }
            };
            let offered_selected = outcome_is_offered(outcome, &offered);
            let decided: Answer = resolve_permission(outcome, offered_selected).into();
            let home_decide = home.to_path_buf();
            let approval_id = req.id.clone();
            let _ = nuclei::task::spawn_blocking(move || {
                approval::decide(&home_decide, &approval_id, decided)
            })
            .await;
        }
        Ok(handled)
    }
}

#[derive(Default)]
struct TurnStreamState {
    emitted_reasoning: String,
    emitted_body: String,
    seen_tools: RapidHashMap<String, SeenTool>,
    asked_approvals: RapidHashSet<String>,
    last_approval_mark: Option<Instant>,
}

#[derive(Clone, PartialEq, Eq)]
struct SeenTool {
    status: ToolStatus,
    output: Option<String>,
}

fn extract_presentation(output: &CanonicalRequestOutput) -> (Option<&str>, Option<&str>) {
    match output {
        CanonicalRequestOutput::Live(presentation)
        | CanonicalRequestOutput::Settling(presentation)
        | CanonicalRequestOutput::Published { presentation, .. }
        | CanonicalRequestOutput::TerminalMessage { presentation, .. } => (
            presentation.reasoning_markdown.as_deref(),
            (!presentation.body_markdown.is_empty()).then_some(presentation.body_markdown.as_str()),
        ),
        _ => (None, None),
    }
}

async fn emit_output_deltas(
    session_id: &str,
    output: &CanonicalRequestOutput,
    state: &mut TurnStreamState,
    outgoing: &mpsc::Sender<String>,
) -> bool {
    let mut progressed = false;
    let (reasoning, body) = extract_presentation(output);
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
    state: &mut TurnStreamState,
    outgoing: &mpsc::Sender<String>,
) -> anyhow::Result<bool> {
    let scope = SessionScope {
        node_did: receipt.node_did.clone(),
        session_id: receipt.session_id.clone(),
        requester_did: receipt.requester_did.clone(),
    };
    let rows = access
        .read_view(&ToolCallRows::for_request(
            scope.clone(),
            &receipt.request_doc_id,
        ))
        .await?;
    let mut progressed = false;
    for row in &rows {
        let Some(doc_id) = row.doc_id.as_deref() else {
            continue;
        };
        let tool_call_id = row
            .tool_call_id
            .as_deref()
            .filter(|id| !id.trim().is_empty())
            .unwrap_or(&row.tool_call_key)
            .to_owned();
        let tool_name = row.tool_name.as_deref().unwrap_or("tool").to_owned();
        let raw_status = row
            .lifecycle_state
            .as_deref()
            .or(row.status.as_deref())
            .unwrap_or("running");
        let mapped_status = tool_status(GentsToolStatus::parse(raw_status));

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

async fn replay_tool_call(
    access: &ConfigAccess,
    outgoing: &mpsc::Sender<String>,
    scope: &SessionScope,
    row: &AgentToolCallRow,
) -> Result<(), AcpError> {
    let tool_call_id = row
        .tool_call_id
        .as_deref()
        .filter(|id| !id.trim().is_empty())
        .unwrap_or(&row.tool_call_key)
        .to_owned();
    let tool_name = row.tool_name.as_deref().unwrap_or("tool").to_owned();
    let raw_status = row
        .lifecycle_state
        .as_deref()
        .or(row.status.as_deref())
        .unwrap_or("completed");
    let mapped_status = tool_status(GentsToolStatus::parse(raw_status));
    let presentation = match row.doc_id.as_deref() {
        Some(doc_id) => load_tool_call_presentation(
            access,
            doc_id,
            &scope.node_did,
            &scope.session_id,
            scope.requester_did.as_deref(),
        )
        .await
        .ok(),
        None => None,
    };
    let raw_input = presentation
        .as_ref()
        .map(|p| parse_json_or_string(&p.arguments));
    let output_text = presentation
        .as_ref()
        .and_then(|p| p.result.as_ref().or(p.live_output.as_ref()));
    send_update(
        outgoing,
        &scope.session_id,
        SessionUpdate::ToolCall {
            tool_call_id: tool_call_id.clone(),
            title: tool_name.clone(),
            kind: tool_kind_for(&tool_name),
            status: mapped_status,
            raw_input,
            content: output_text
                .map(|text| tool_text_content(text))
                .unwrap_or_default(),
        },
    )
    .await;
    Ok(())
}

fn tool_text_content(text: &str) -> Vec<ToolCallContent> {
    vec![ToolCallContent::Content {
        content: ContentBlock::text(text),
    }]
}

fn parse_json_or_string(raw: &str) -> Value {
    serde_json::from_str(raw).unwrap_or_else(|_| Value::String(raw.to_owned()))
}

async fn send_update(outgoing: &mpsc::Sender<String>, session_id: &str, update: SessionUpdate) {
    let frame = encode_notification(
        "session/update",
        &SessionUpdateNotification {
            session_id: session_id.to_owned(),
            update,
        },
    );
    let _ = outgoing.send(frame).await;
}

pub(super) fn convert_prompt_blocks(
    blocks: Vec<ContentBlock>,
) -> Result<(String, Vec<RequestAttachment>), AcpError> {
    let mut parts = Vec::new();
    let mut attachments = Vec::new();
    for (index, block) in blocks.into_iter().enumerate() {
        match block {
            ContentBlock::Text { text } => {
                if !text.is_empty() {
                    parts.push(text);
                }
            }
            ContentBlock::Resource { resource } => {
                if let Some(text) = resource.text {
                    parts.push(format!("[resource: {}]\n{}", resource.uri, text));
                } else {
                    return Err(AcpError::InvalidParams(format!(
                        "binary embedded resource {} is not supported",
                        resource.uri
                    )));
                }
            }
            ContentBlock::ResourceLink {
                uri,
                name,
                title,
                description,
                ..
            } => {
                let label = title.or(name).unwrap_or_else(|| uri.clone());
                match description {
                    Some(desc) if !desc.trim().is_empty() => {
                        parts.push(format!("[resource: {label} ({uri}) — {desc}]"));
                    }
                    _ => parts.push(format!("[resource: {label} ({uri})]")),
                }
            }
            ContentBlock::Image {
                data,
                mime_type,
                uri,
            } => {
                let name = uri
                    .as_deref()
                    .and_then(|u| u.rsplit('/').next())
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("image-{index}"));
                attachments.push(RequestAttachment {
                    name,
                    media_type: mime_type,
                    data,
                });
            }
            ContentBlock::Audio { .. } => {
                return Err(AcpError::InvalidParams(
                    "audio content blocks are not supported".to_owned(),
                ));
            }
        }
    }
    let content = parts.join("\n\n");
    if content.trim().is_empty() && attachments.is_empty() {
        return Err(AcpError::InvalidParams(
            "prompt must contain at least one text, resource, or image block".to_owned(),
        ));
    }
    Ok((content, attachments))
}

fn build_permission_options(offered: &[Answer]) -> Vec<PermissionOption> {
    offered
        .iter()
        .map(|answer| match answer {
            Answer::Once => PermissionOption {
                option_id: "once".to_owned(),
                name: "Allow once".to_owned(),
                kind: PermissionOptionKind::AllowOnce,
            },
            Answer::AlwaysPath => PermissionOption {
                option_id: "always_path".to_owned(),
                name: "Always allow this path".to_owned(),
                kind: PermissionOptionKind::AllowAlways,
            },
            Answer::AlwaysFolder => PermissionOption {
                option_id: "always_folder".to_owned(),
                name: "Always allow this folder".to_owned(),
                kind: PermissionOptionKind::AllowAlways,
            },
            Answer::AlwaysInvocation => PermissionOption {
                option_id: "always_invocation".to_owned(),
                name: "Always allow this command".to_owned(),
                kind: PermissionOptionKind::AllowAlways,
            },
            Answer::Deny => PermissionOption {
                option_id: "deny".to_owned(),
                name: "Reject".to_owned(),
                kind: PermissionOptionKind::RejectOnce,
            },
        })
        .collect()
}

fn classify_permission_response(outcome: PermissionResponseOutcome) -> PermissionOutcome {
    match outcome {
        PermissionResponseOutcome::Cancelled => PermissionOutcome::Cancelled,
        PermissionResponseOutcome::Selected { option_id } => match option_id.as_str() {
            "once" => PermissionOutcome::SelectedOnce,
            "always_path" => PermissionOutcome::SelectedAlwaysPath,
            "always_folder" => PermissionOutcome::SelectedAlwaysFolder,
            "always_invocation" => PermissionOutcome::SelectedAlwaysInvocation,
            "deny" => PermissionOutcome::SelectedDeny,
            _ => PermissionOutcome::SelectedUnknown,
        },
    }
}

fn outcome_is_offered(outcome: PermissionOutcome, offered: &[Answer]) -> bool {
    match outcome {
        PermissionOutcome::SelectedOnce => offered.contains(&Answer::Once),
        PermissionOutcome::SelectedAlwaysPath => offered.contains(&Answer::AlwaysPath),
        PermissionOutcome::SelectedAlwaysFolder => offered.contains(&Answer::AlwaysFolder),
        PermissionOutcome::SelectedAlwaysInvocation => offered.contains(&Answer::AlwaysInvocation),
        PermissionOutcome::SelectedDeny => offered.contains(&Answer::Deny),
        PermissionOutcome::SelectedUnknown
        | PermissionOutcome::Cancelled
        | PermissionOutcome::TransportError => false,
    }
}
