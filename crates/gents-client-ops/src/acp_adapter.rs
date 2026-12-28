//! Agent Client Protocol (ACP) JSON-RPC 2.0 stdio adapter for IDEs and editors.
//!
//! Lean owner: `Proofs/Clients/AcpAdapter.lean`.
//! TLA+ coordinator spec: `crates/gents/proofs/tla/AcpAdapterCoordinator.tla`.

mod approvals;
mod decision;
mod history;
mod session;
#[cfg(test)]
mod tests;
mod turn;
mod wire;

use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use gents_store::config_client::ConfigAccess;
use nuclei::sync::{mpsc, oneshot, watch};
use rapidhash::RapidHashMap;
use serde::de::DeserializeOwned;
use serde_json::Value;

use approvals::{ApprovalHeartbeat, PermissionDispatch};
use decision::{admit_request, Method, RequestAction};
use session::SessionBridge;
use turn::{cancel_request, run_prompt, ActiveTurnControl};
use wire::{
    encode_error, encode_request, encode_result, initialize_result, parse_frame, CancelParams,
    IncomingFrame, InitializeParams, JsonRpcErrorObject, LoadSessionParams, NewSessionParams,
    PromptParams, RequestId, RequestPermissionResult, INVALID_REQUEST, MAX_FRAME_BYTES,
    PARSE_ERROR,
};

pub use session::AcpError;

const CHANNEL_CAPACITY: usize = 256;
const RETAINED_LINE_CAP: usize = 64 * 1024;
const EOF_CLEANUP_BUDGET: Duration = Duration::from_secs(5);

#[derive(Clone)]
pub struct AcpAdapter {
    bridge: Arc<SessionBridge>,
}

impl AcpAdapter {
    pub fn new(
        access: ConfigAccess,
        node_did: String,
        default_agent_did: Option<String>,
        local_home: Option<PathBuf>,
    ) -> Self {
        Self {
            bridge: Arc::new(SessionBridge::new(
                access,
                node_did,
                default_agent_did,
                local_home,
            )),
        }
    }
}

#[derive(Debug)]
pub(super) enum StdinLine {
    Frame(String),
    Oversized,
    InvalidUtf8,
}

fn read_bounded_line<R>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max_bytes: usize,
) -> std::io::Result<Option<StdinLine>>
where
    R: BufRead,
{
    buf.clear();
    let limit = u64::try_from(max_bytes.saturating_add(2)).unwrap_or(u64::MAX);
    let read = reader.take(limit).read_until(b'\n', buf)?;
    if read == 0 {
        return Ok(None);
    }
    let ended_with_newline = buf.ends_with(b"\n");
    if !ended_with_newline && buf.len() > max_bytes {
        let mut drain = Vec::new();
        while reader.read_until(b'\n', &mut drain)? > 0 {
            if drain.ends_with(b"\n") {
                break;
            }
            drain.clear();
        }
        buf.clear();
        if buf.capacity() > RETAINED_LINE_CAP {
            buf.shrink_to(RETAINED_LINE_CAP);
        }
        return Ok(Some(StdinLine::Oversized));
    }
    while matches!(buf.last(), Some(b'\n' | b'\r')) {
        buf.pop();
    }
    let result = if buf.len() > max_bytes {
        StdinLine::Oversized
    } else {
        match std::str::from_utf8(buf) {
            Ok(text) => StdinLine::Frame(text.to_owned()),
            Err(_) => StdinLine::InvalidUtf8,
        }
    };
    if buf.capacity() > RETAINED_LINE_CAP {
        buf.clear();
        buf.shrink_to(RETAINED_LINE_CAP);
    }
    Ok(Some(result))
}

fn decode_params<T>(params: Value) -> Result<T, AcpError>
where
    T: DeserializeOwned,
{
    serde_json::from_value(params).map_err(|error| AcpError::InvalidParams(error.to_string()))
}

fn trim_session_id(raw: &str) -> Result<String, AcpError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AcpError::InvalidParams(
            "sessionId must not be empty".to_owned(),
        ));
    }
    Ok(trimmed.to_owned())
}

/// Serves ACP JSON-RPC 2.0 over newline-delimited stdin/stdout until EOF or
/// broken stdout pipe.
pub async fn serve_stdio(adapter: AcpAdapter) -> Result<()> {
    serve_reader_writer(adapter, std::io::stdin(), std::io::stdout()).await
}

pub(super) async fn serve_reader_writer<R, W>(
    adapter: AcpAdapter,
    input: R,
    output: W,
) -> Result<()>
where
    R: Read + Send + 'static,
    W: Write + Send + 'static,
{
    let (in_tx, in_rx) = mpsc::channel::<StdinLine>(CHANNEL_CAPACITY);
    let (out_tx, mut out_rx) = mpsc::channel::<String>(CHANNEL_CAPACITY);
    let (stdout_closed_tx, stdout_closed_rx) = watch::channel(false);

    let reader = nuclei::task::spawn_blocking(move || {
        let mut reader = BufReader::new(input);
        let mut buf = Vec::new();
        loop {
            match read_bounded_line(&mut reader, &mut buf, MAX_FRAME_BYTES) {
                Ok(None) => break,
                Ok(Some(StdinLine::Frame(ref text))) if text.is_empty() => continue,
                Ok(Some(line)) => {
                    if in_tx.blocking_send(line).is_err() {
                        break;
                    }
                }
                Err(error) => {
                    tracing::warn!(%error, "ACP stdin read failed");
                    break;
                }
            }
        }
    });

    let writer = nuclei::task::spawn_blocking(move || -> Result<()> {
        let mut writer = output;
        let result = loop {
            let Some(frame) = out_rx.blocking_recv() else {
                break Ok(());
            };
            if let Err(error) = writer
                .write_all(frame.as_bytes())
                .and_then(|()| writer.write_all(b"\n"))
                .and_then(|()| writer.flush())
            {
                let _ = stdout_closed_tx.send(true);
                break Err(error).context("writing ACP stdout frame");
            }
        };
        result
    });

    let served = serve_lines(adapter, in_rx, out_tx, stdout_closed_rx).await;
    reader.detach();
    let write_res = writer.await;
    served?;
    if let Err(error) = write_res {
        tracing::debug!(%error, "ACP stdout closed");
    }
    Ok(())
}

/// Runs the ACP JSON-RPC coordinator over raw string line channels.
pub async fn serve_channels(
    adapter: AcpAdapter,
    mut incoming: mpsc::Receiver<String>,
    outgoing: mpsc::Sender<String>,
) -> Result<()> {
    let (line_tx, line_rx) = mpsc::channel(CHANNEL_CAPACITY);
    let (_closed_tx, closed_rx) = watch::channel(false);
    let bridge = nuclei::spawn(async move {
        while let Some(line) = incoming.recv().await {
            if line_tx.send(StdinLine::Frame(line)).await.is_err() {
                break;
            }
        }
    });
    let res = serve_lines(adapter, line_rx, outgoing, closed_rx).await;
    drop(bridge);
    res
}

enum SessionSlot {
    Loading(nuclei::Task<()>),
    Running {
        control: Arc<ActiveTurnControl>,
        task: nuclei::Task<()>,
    },
}

struct PendingPermission {
    session_id: String,
    turn_gen: u64,
    reply: oneshot::Sender<Result<RequestPermissionResult, String>>,
}

struct TurnFinished {
    session_id: String,
    turn_gen: u64,
    frame: String,
}

struct LoadFinished {
    session_id: String,
    frame: String,
}

async fn wait_closed(rx: &mut watch::Receiver<bool>) {
    let _ = rx.wait_for(|closed| *closed).await;
}

async fn serve_lines(
    adapter: AcpAdapter,
    mut incoming: mpsc::Receiver<StdinLine>,
    outgoing: mpsc::Sender<String>,
    mut stdout_closed_rx: watch::Receiver<bool>,
) -> Result<()> {
    let _heartbeat = adapter
        .bridge
        .local_home()
        .map(|home| ApprovalHeartbeat::start(home.to_path_buf()));

    let mut initialized = false;
    let mut active_sessions: RapidHashMap<String, SessionSlot> = RapidHashMap::default();
    let mut pending_permissions: RapidHashMap<String, PendingPermission> = RapidHashMap::default();
    let mut next_server_id: i64 = 1;
    let mut next_turn_gen: u64 = 1;

    let (turn_done_tx, mut turn_done_rx) = mpsc::channel::<TurnFinished>(CHANNEL_CAPACITY);
    let (load_done_tx, mut load_done_rx) = mpsc::channel::<LoadFinished>(CHANNEL_CAPACITY);
    let (perm_tx, mut perm_rx) = mpsc::channel::<PermissionDispatch>(CHANNEL_CAPACITY);

    loop {
        nuclei::select! {
            () = wait_closed(&mut stdout_closed_rx) => {
                shutdown_active(&adapter.bridge, &mut active_sessions, &mut pending_permissions).await;
                break;
            }
            maybe_line = incoming.recv() => {
                let Some(stdin_line) = maybe_line else {
                    shutdown_active(&adapter.bridge, &mut active_sessions, &mut pending_permissions).await;
                    break;
                };
                let line = match stdin_line {
                    StdinLine::Oversized => {
                        if outgoing.send(encode_error(None, &JsonRpcErrorObject {
                            code: INVALID_REQUEST,
                            message: format!("frame exceeds maximum size of {MAX_FRAME_BYTES} bytes"),
                            data: None,
                        })).await.is_err() {
                            shutdown_active(&adapter.bridge, &mut active_sessions, &mut pending_permissions).await;
                            break;
                        }
                        continue;
                    }
                    StdinLine::InvalidUtf8 => {
                        if outgoing.send(encode_error(None, &JsonRpcErrorObject {
                            code: PARSE_ERROR,
                            message: "frame is not valid UTF-8".to_owned(),
                            data: None,
                        })).await.is_err() {
                            shutdown_active(&adapter.bridge, &mut active_sessions, &mut pending_permissions).await;
                            break;
                        }
                        continue;
                    }
                    StdinLine::Frame(line) => line,
                };

                let frame = match parse_frame(&line) {
                    Ok(frame) => frame,
                    Err((id, error)) => {
                        if outgoing.send(encode_error(id.as_ref(), &error)).await.is_err() {
                            shutdown_active(&adapter.bridge, &mut active_sessions, &mut pending_permissions).await;
                            break;
                        }
                        continue;
                    }
                };

                match frame {
                    IncomingFrame::MalformedResponse { id, reason } => {
                        tracing::warn!(?id, %reason, "ignoring malformed JSON-RPC response from client");
                        if let Some(id) = id {
                            if let Some(pending) = pending_permissions.remove(&id.key()) {
                                let _ = pending.reply.send(Err(reason));
                            }
                        }
                    }
                    IncomingFrame::Response { id, result, error } => {
                        if let Some(pending) = pending_permissions.remove(&id.key()) {
                            let outcome = if let Some(err) = error {
                                Err(err.message)
                            } else if let Some(value) = result {
                                serde_json::from_value::<RequestPermissionResult>(value)
                                    .map_err(|err| err.to_string())
                            } else {
                                Err("missing permission response result".to_owned())
                            };
                            let _ = pending.reply.send(outcome);
                        }
                    }
                    IncomingFrame::Notification { method, params } => {
                        handle_notification(
                            initialized,
                            &method,
                            params,
                            &adapter.bridge,
                            &active_sessions,
                            &mut pending_permissions,
                        );
                    }
                    IncomingFrame::Request { id, method, params } => {
                        let outcome = handle_request(
                            &mut initialized,
                            id,
                            method,
                            params,
                            &adapter.bridge,
                            &mut active_sessions,
                            &mut next_turn_gen,
                            &outgoing,
                            &turn_done_tx,
                            &load_done_tx,
                            &perm_tx,
                        )
                        .await;
                        if outcome.is_err() {
                            shutdown_active(&adapter.bridge, &mut active_sessions, &mut pending_permissions).await;
                            break;
                        }
                    }
                }
            }
            Some(dispatch) = perm_rx.recv() => {
                let stale = match active_sessions.get(&dispatch.session_id) {
                    Some(SessionSlot::Running { control, .. }) => {
                        control.turn_gen() != dispatch.turn_gen || control.is_cancelled()
                    }
                    _ => true,
                };
                if stale {
                    let _ = dispatch.reply.send(Err("turn is no longer active".to_owned()));
                    continue;
                }
                let req_id = RequestId::String(format!("gents-perm-{next_server_id}"));
                next_server_id += 1;
                pending_permissions.insert(
                    req_id.key(),
                    PendingPermission {
                        session_id: dispatch.session_id,
                        turn_gen: dispatch.turn_gen,
                        reply: dispatch.reply,
                    },
                );
                let frame = encode_request(&req_id, "session/request_permission", &dispatch.params);
                if outgoing.send(frame).await.is_err() {
                    if let Some(pending) = pending_permissions.remove(&req_id.key()) {
                        let _ = pending.reply.send(Err("ACP output channel closed".to_owned()));
                    }
                    shutdown_active(&adapter.bridge, &mut active_sessions, &mut pending_permissions).await;
                    break;
                }
            }
            Some(finished) = turn_done_rx.recv() => {
                // Ordering: release the session's active turn slot and purge
                // stale permissions BEFORE delivering PromptResponse so an
                // immediate back-to-back prompt never sees SessionBusy.
                if matches!(
                    active_sessions.get(&finished.session_id),
                    Some(SessionSlot::Running { control, .. }) if control.turn_gen() == finished.turn_gen
                ) {
                    active_sessions.remove(&finished.session_id);
                }
                purge_session_permissions(
                    &mut pending_permissions,
                    &finished.session_id,
                    Some(finished.turn_gen),
                    "turn finished",
                );
                if outgoing.send(finished.frame).await.is_err() {
                    shutdown_active(&adapter.bridge, &mut active_sessions, &mut pending_permissions).await;
                    break;
                }
            }
            Some(loaded) = load_done_rx.recv() => {
                if matches!(active_sessions.get(&loaded.session_id), Some(SessionSlot::Loading(_))) {
                    active_sessions.remove(&loaded.session_id);
                }
                if outgoing.send(loaded.frame).await.is_err() {
                    shutdown_active(&adapter.bridge, &mut active_sessions, &mut pending_permissions).await;
                    break;
                }
            }
        }
    }
    Ok(())
}

fn handle_notification(
    initialized: bool,
    method: &str,
    params: Value,
    bridge: &Arc<SessionBridge>,
    active_sessions: &RapidHashMap<String, SessionSlot>,
    pending_permissions: &mut RapidHashMap<String, PendingPermission>,
) {
    let parsed_method = Method::parse(method);
    if parsed_method != Method::SessionCancel {
        let _ = admit_request(initialized, false, parsed_method, false, false);
        return;
    }
    let Ok(cancel) = decode_params::<CancelParams>(params) else {
        return;
    };
    let Ok(session_id) = trim_session_id(&cancel.session_id) else {
        return;
    };
    let session_known = bridge.session_known(&session_id);
    let turn_active = matches!(
        active_sessions.get(&session_id),
        Some(SessionSlot::Running { .. })
    );
    if admit_request(
        initialized,
        false,
        parsed_method,
        session_known,
        turn_active,
    ) != RequestAction::DispatchCancel
    {
        return;
    }
    if let Some(SessionSlot::Running { control, .. }) = active_sessions.get(&session_id) {
        let turn_gen = control.turn_gen();
        control.mark_cancelled();
        purge_session_permissions(
            pending_permissions,
            &session_id,
            Some(turn_gen),
            "session cancelled",
        );
        let request_id = control.request_id();
        let bridge = bridge.clone();
        nuclei::spawn(async move {
            if let Err(error) = cancel_request(&bridge, &request_id).await {
                tracing::warn!(%error, %request_id, "ACP cancel interrupt failed");
            }
        })
        .detach();
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_request(
    initialized: &mut bool,
    id: RequestId,
    method: String,
    params: Value,
    bridge: &Arc<SessionBridge>,
    active_sessions: &mut RapidHashMap<String, SessionSlot>,
    next_turn_gen: &mut u64,
    outgoing: &mpsc::Sender<String>,
    turn_done_tx: &mpsc::Sender<TurnFinished>,
    load_done_tx: &mpsc::Sender<LoadFinished>,
    perm_tx: &mpsc::Sender<PermissionDispatch>,
) -> Result<(), ()> {
    let parsed_method = Method::parse(&method);

    if !*initialized {
        return match admit_request(false, true, parsed_method, false, false) {
            RequestAction::DispatchInitialize => match decode_params::<InitializeParams>(params) {
                Ok(_init) => {
                    *initialized = true;
                    send_frame(outgoing, encode_result(&id, &initialize_result())).await
                }
                Err(error) => send_frame(outgoing, encode_error(Some(&id), &error.to_rpc())).await,
            },
            RequestAction::RejectNotInitialized => {
                send_frame(
                    outgoing,
                    encode_error(Some(&id), &AcpError::NotInitialized.to_rpc()),
                )
                .await
            }
            _ => Ok(()),
        };
    }

    match parsed_method {
        Method::Initialize => {
            let _ = admit_request(true, true, Method::Initialize, false, false);
            send_frame(
                outgoing,
                encode_error(Some(&id), &AcpError::AlreadyInitialized.to_rpc()),
            )
            .await
        }
        Method::SessionCancel => {
            let _ = admit_request(true, true, Method::SessionCancel, false, false);
            send_frame(
                outgoing,
                encode_error(
                    Some(&id),
                    &AcpError::InvalidRequest(
                        "`session/cancel` is a notification and must not carry an id".to_owned(),
                    )
                    .to_rpc(),
                ),
            )
            .await
        }
        Method::Other => {
            let _ = admit_request(true, true, Method::Other, false, false);
            send_frame(
                outgoing,
                encode_error(Some(&id), &AcpError::MethodNotFound(method).to_rpc()),
            )
            .await
        }
        Method::SessionNew => {
            let new_params = match decode_params::<NewSessionParams>(params) {
                Ok(parsed) => parsed,
                Err(error) => {
                    return send_frame(outgoing, encode_error(Some(&id), &error.to_rpc())).await;
                }
            };
            let _ = admit_request(true, true, Method::SessionNew, false, false);
            let bridge = bridge.clone();
            let outgoing = outgoing.clone();
            nuclei::spawn(async move {
                let frame = match bridge.new_session(new_params).await {
                    Ok(result) => encode_result(&id, &result),
                    Err(error) => encode_error(Some(&id), &error.to_rpc()),
                };
                let _ = outgoing.send(frame).await;
            })
            .detach();
            Ok(())
        }
        Method::SessionLoad => {
            let load_params = match decode_params::<LoadSessionParams>(params) {
                Ok(parsed) => parsed,
                Err(error) => {
                    return send_frame(outgoing, encode_error(Some(&id), &error.to_rpc())).await;
                }
            };
            let session_id = match trim_session_id(&load_params.session_id) {
                Ok(sid) => sid,
                Err(error) => {
                    return send_frame(outgoing, encode_error(Some(&id), &error.to_rpc())).await;
                }
            };
            let session_known = bridge.session_known(&session_id);
            let turn_active = active_sessions.contains_key(&session_id);
            match admit_request(true, true, Method::SessionLoad, session_known, turn_active) {
                RequestAction::DispatchSessionLoad => {
                    let bridge = bridge.clone();
                    let outgoing = outgoing.clone();
                    let load_done_tx = load_done_tx.clone();
                    let task_sid = session_id.clone();
                    let task = nuclei::spawn(async move {
                        let frame = match history::load_session(
                            &bridge,
                            task_sid.clone(),
                            load_params,
                            &outgoing,
                        )
                        .await
                        {
                            Ok(result) => encode_result(&id, &result),
                            Err(error) => encode_error(Some(&id), &error.to_rpc()),
                        };
                        let _ = load_done_tx
                            .send(LoadFinished {
                                session_id: task_sid,
                                frame,
                            })
                            .await;
                    });
                    active_sessions.insert(session_id, SessionSlot::Loading(task));
                    Ok(())
                }
                RequestAction::RejectBusy => {
                    send_frame(
                        outgoing,
                        encode_error(Some(&id), &AcpError::SessionBusy(session_id).to_rpc()),
                    )
                    .await
                }
                _ => Ok(()),
            }
        }
        Method::SessionPrompt => {
            let prompt_params = match decode_params::<PromptParams>(params) {
                Ok(parsed) => parsed,
                Err(error) => {
                    return send_frame(outgoing, encode_error(Some(&id), &error.to_rpc())).await;
                }
            };
            let session_id = match trim_session_id(&prompt_params.session_id) {
                Ok(sid) => sid,
                Err(error) => {
                    return send_frame(outgoing, encode_error(Some(&id), &error.to_rpc())).await;
                }
            };
            let session_known = bridge.session_known(&session_id);
            let turn_active = active_sessions.contains_key(&session_id);
            match admit_request(
                true,
                true,
                Method::SessionPrompt,
                session_known,
                turn_active,
            ) {
                RequestAction::DispatchPrompt => {
                    let prepared = match bridge.prepare_prompt(session_id.clone(), prompt_params) {
                        Ok(prepared) => prepared,
                        Err(error) => {
                            return send_frame(outgoing, encode_error(Some(&id), &error.to_rpc()))
                                .await;
                        }
                    };
                    let turn_gen = *next_turn_gen;
                    *next_turn_gen += 1;
                    let request_id = uuid::Uuid::new_v4().to_string();
                    let (control, cancel_rx) = ActiveTurnControl::new(turn_gen, request_id);
                    let bridge = bridge.clone();
                    let outgoing_turn = outgoing.clone();
                    let done_turn = turn_done_tx.clone();
                    let perm_turn = perm_tx.clone();
                    let task_control = control.clone();
                    let task_sid = session_id.clone();
                    let task = nuclei::spawn(async move {
                        let frame = match run_prompt(
                            &bridge,
                            prepared,
                            task_control,
                            cancel_rx,
                            outgoing_turn,
                            perm_turn,
                        )
                        .await
                        {
                            Ok(result) => encode_result(&id, &result),
                            Err(error) => encode_error(Some(&id), &error.to_rpc()),
                        };
                        let _ = done_turn
                            .send(TurnFinished {
                                session_id: task_sid,
                                turn_gen,
                                frame,
                            })
                            .await;
                    });
                    active_sessions.insert(session_id, SessionSlot::Running { control, task });
                    Ok(())
                }
                RequestAction::RejectUnknownSession => {
                    send_frame(
                        outgoing,
                        encode_error(Some(&id), &AcpError::SessionNotFound(session_id).to_rpc()),
                    )
                    .await
                }
                RequestAction::RejectBusy => {
                    send_frame(
                        outgoing,
                        encode_error(Some(&id), &AcpError::SessionBusy(session_id).to_rpc()),
                    )
                    .await
                }
                _ => Ok(()),
            }
        }
    }
}

async fn send_frame(outgoing: &mpsc::Sender<String>, frame: String) -> Result<(), ()> {
    outgoing.send(frame).await.map_err(|_| ())
}

fn purge_session_permissions(
    pending_permissions: &mut RapidHashMap<String, PendingPermission>,
    session_id: &str,
    turn_gen: Option<u64>,
    reason: &str,
) {
    let keys: Vec<String> = pending_permissions
        .iter()
        .filter(|(_, p)| {
            p.session_id == session_id && turn_gen.is_none_or(|gen_id| p.turn_gen == gen_id)
        })
        .map(|(k, _)| k.clone())
        .collect();
    for key in keys {
        if let Some(pending) = pending_permissions.remove(&key) {
            let _ = pending.reply.send(Err(reason.to_owned()));
        }
    }
}

async fn shutdown_active(
    bridge: &Arc<SessionBridge>,
    active_sessions: &mut RapidHashMap<String, SessionSlot>,
    pending_permissions: &mut RapidHashMap<String, PendingPermission>,
) {
    for (_, pending) in pending_permissions.drain() {
        let _ = pending.reply.send(Err("ACP transport closed".to_owned()));
    }
    let mut running_tasks = Vec::new();
    let mut interrupt_ids = Vec::new();
    for (_, slot) in active_sessions.drain() {
        match slot {
            SessionSlot::Loading(task) => drop(task),
            SessionSlot::Running { control, task } => {
                control.mark_cancelled();
                interrupt_ids.push(control.request_id());
                running_tasks.push(task);
            }
        }
    }
    let cleanup = async {
        for request_id in interrupt_ids {
            if let Err(error) = cancel_request(bridge, &request_id).await {
                tracing::debug!(%error, %request_id, "ACP EOF cancel interrupt failed");
            }
        }
        for task in running_tasks {
            task.await;
        }
    };
    if nuclei::time::timeout(EOF_CLEANUP_BUDGET, cleanup)
        .await
        .is_err()
    {
        tracing::warn!("ACP EOF cleanup exceeded budget; terminating remaining tasks");
    }
}
