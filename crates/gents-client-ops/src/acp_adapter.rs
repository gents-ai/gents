//! Agent Client Protocol (ACP) JSON-RPC 2.0 stdio adapter for IDEs and editors.
//!
//! Lean owner: `Proofs/Clients/AcpAdapter.lean`.

mod decision;
mod session;
#[cfg(test)]
mod tests;
pub mod wire;

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use gents_store::config_client::ConfigAccess;
use nuclei::sync::{mpsc, oneshot};
use rapidhash::RapidHashMap;
use serde::de::DeserializeOwned;
use serde_json::Value;

use decision::{admit_request, Method, RequestAction};
use session::{ActiveTurnControl, PermissionDispatch, SessionBridge};
use wire::{
    encode_error, encode_request, encode_result, initialize_result, parse_frame, CancelParams,
    IncomingFrame, InitializeParams, JsonRpcErrorObject, LoadSessionParams, NewSessionParams,
    PromptParams, RequestId, RequestPermissionResult, INVALID_PARAMS,
};

pub use decision::ToolStatus;
pub use session::AcpError;

const CHANNEL_CAPACITY: usize = 256;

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

fn decode_params<T>(params: Value) -> Result<T, AcpError>
where
    T: DeserializeOwned,
{
    serde_json::from_value(params).map_err(|error| AcpError::InvalidParams(error.to_string()))
}

fn extract_session_id(params: &Value) -> Option<&str> {
    params.get("sessionId").and_then(Value::as_str)
}

/// Serves ACP JSON-RPC 2.0 over newline-delimited stdin/stdout until EOF.
pub async fn serve_stdio(adapter: AcpAdapter) -> Result<()> {
    let (in_tx, in_rx) = mpsc::channel::<String>(CHANNEL_CAPACITY);
    let (out_tx, mut out_rx) = mpsc::channel::<String>(CHANNEL_CAPACITY);

    let reader = nuclei::task::spawn_blocking(move || {
        let stdin = std::io::stdin();
        let mut reader = BufReader::new(stdin.lock());
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => {
                    let trimmed = line.trim_end_matches(['\r', '\n']);
                    if trimmed.is_empty() {
                        continue;
                    }
                    if in_tx.blocking_send(trimmed.to_owned()).is_err() {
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
        let stdout = std::io::stdout();
        let mut writer = stdout.lock();
        while let Some(frame) = out_rx.blocking_recv() {
            writer
                .write_all(frame.as_bytes())
                .context("writing ACP stdout frame")?;
            writer
                .write_all(b"\n")
                .context("writing ACP stdout newline")?;
            writer.flush().context("flushing ACP stdout")?;
        }
        Ok(())
    });

    let served = serve_channels(adapter, in_rx, out_tx).await;
    drop(reader);
    writer.await?;
    served
}

struct ActiveTurnEntry {
    control: Arc<ActiveTurnControl>,
    _task: nuclei::Task<()>,
}

/// Runs the ACP JSON-RPC coordinator over line channels. Used directly by
/// `serve_stdio` and in-process integration tests.
pub async fn serve_channels(
    adapter: AcpAdapter,
    mut incoming: mpsc::Receiver<String>,
    outgoing: mpsc::Sender<String>,
) -> Result<()> {
    let mut initialized = false;
    let mut active_turns: RapidHashMap<String, ActiveTurnEntry> = RapidHashMap::default();
    let mut pending_permissions: RapidHashMap<
        String,
        oneshot::Sender<Result<RequestPermissionResult, String>>,
    > = RapidHashMap::default();
    let mut next_server_id: i64 = 1;

    let (done_tx, mut done_rx) = mpsc::channel::<String>(CHANNEL_CAPACITY);
    let (perm_tx, mut perm_rx) = mpsc::channel::<PermissionDispatch>(CHANNEL_CAPACITY);

    loop {
        nuclei::select! {
            maybe_line = incoming.recv() => {
                let Some(line) = maybe_line else {
                    for (_, entry) in active_turns.drain() {
                        entry.control.mark_cancelled();
                        if let Some(request_id) = entry.control.request_id() {
                            let _ = adapter.bridge.cancel_request(&request_id).await;
                        }
                    }
                    break;
                };
                match parse_frame(&line) {
                    Err((id, error)) => {
                        let _ = outgoing.send(encode_error(id.as_ref(), &error)).await;
                    }
                    Ok(IncomingFrame::Response { id, result, error }) => {
                        if let Some(reply) = pending_permissions.remove(&id.key()) {
                            let outcome = if let Some(err) = error {
                                Err(err.message)
                            } else if let Some(value) = result {
                                serde_json::from_value::<RequestPermissionResult>(value)
                                    .map_err(|err| err.to_string())
                            } else {
                                Err("missing permission response result".to_owned())
                            };
                            let _ = reply.send(outcome);
                        }
                    }
                    Ok(IncomingFrame::Notification { method, params }) => {
                        let parsed_method = Method::parse(&method);
                        let session_id = extract_session_id(&params);
                        let session_known =
                            session_id.is_some_and(|id| adapter.bridge.session_known(id));
                        let turn_active =
                            session_id.is_some_and(|id| active_turns.contains_key(id));
                        if admit_request(initialized, parsed_method, session_known, turn_active)
                            == RequestAction::DispatchCancel
                        {
                            if let Ok(cancel) = decode_params::<CancelParams>(params) {
                                if let Some(entry) = active_turns.get(&cancel.session_id) {
                                    entry.control.mark_cancelled();
                                    if let Some(request_id) = entry.control.request_id() {
                                        let bridge = adapter.bridge.clone();
                                        nuclei::spawn(async move {
                                            if let Err(error) =
                                                bridge.cancel_request(&request_id).await
                                            {
                                                tracing::warn!(%error, "ACP cancel interrupt failed");
                                            }
                                        })
                                        .detach();
                                    }
                                }
                            }
                        }
                    }
                    Ok(IncomingFrame::Request { id, method, params }) => {
                        let parsed_method = Method::parse(&method);
                        let session_id = extract_session_id(&params);
                        let session_known =
                            session_id.is_some_and(|sid| adapter.bridge.session_known(sid));
                        let turn_active =
                            session_id.is_some_and(|sid| active_turns.contains_key(sid));
                        match admit_request(initialized, parsed_method, session_known, turn_active) {
                            RequestAction::DispatchInitialize => {
                                match decode_params::<InitializeParams>(params) {
                                    Ok(_init) => {
                                        initialized = true;
                                        let _ = outgoing
                                            .send(encode_result(&id, &initialize_result()))
                                            .await;
                                    }
                                    Err(error) => {
                                        let _ = outgoing
                                            .send(encode_error(Some(&id), &error.to_rpc()))
                                            .await;
                                    }
                                }
                            }
                            RequestAction::DispatchSessionNew => {
                                match decode_params::<NewSessionParams>(params) {
                                    Ok(new_params) => {
                                        let frame = match adapter.bridge.new_session(new_params).await {
                                            Ok(result) => encode_result(&id, &result),
                                            Err(error) => encode_error(Some(&id), &error.to_rpc()),
                                        };
                                        let _ = outgoing.send(frame).await;
                                    }
                                    Err(error) => {
                                        let _ = outgoing
                                            .send(encode_error(Some(&id), &error.to_rpc()))
                                            .await;
                                    }
                                }
                            }
                            RequestAction::DispatchSessionLoad => {
                                match decode_params::<LoadSessionParams>(params) {
                                    Ok(load_params) => {
                                        let frame = match adapter
                                            .bridge
                                            .load_session(load_params, &outgoing)
                                            .await
                                        {
                                            Ok(result) => encode_result(&id, &result),
                                            Err(error) => encode_error(Some(&id), &error.to_rpc()),
                                        };
                                        let _ = outgoing.send(frame).await;
                                    }
                                    Err(error) => {
                                        let _ = outgoing
                                            .send(encode_error(Some(&id), &error.to_rpc()))
                                            .await;
                                    }
                                }
                            }
                            RequestAction::DispatchPrompt => {
                                match decode_params::<PromptParams>(params)
                                    .and_then(|p| adapter.bridge.prepare_prompt(p))
                                {
                                    Ok(prepared) => {
                                        let session_id = prepared.session_id.clone();
                                        let (control, cancel_rx) = ActiveTurnControl::new();
                                        let bridge = adapter.bridge.clone();
                                        let outgoing_turn = outgoing.clone();
                                        let done_turn = done_tx.clone();
                                        let perm_turn = perm_tx.clone();
                                        let task_control = control.clone();
                                        let task_session_id = session_id.clone();
                                        let task = nuclei::spawn(async move {
                                            let frame = match bridge
                                                .run_prompt(
                                                    prepared,
                                                    task_control,
                                                    cancel_rx,
                                                    outgoing_turn.clone(),
                                                    perm_turn,
                                                )
                                                .await
                                            {
                                                Ok(result) => encode_result(&id, &result),
                                                Err(error) => {
                                                    encode_error(Some(&id), &error.to_rpc())
                                                }
                                            };
                                            let _ = outgoing_turn.send(frame).await;
                                            let _ = done_turn.send(task_session_id).await;
                                        });
                                        active_turns.insert(
                                            session_id,
                                            ActiveTurnEntry {
                                                control,
                                                _task: task,
                                            },
                                        );
                                    }
                                    Err(error) => {
                                        let _ = outgoing
                                            .send(encode_error(Some(&id), &error.to_rpc()))
                                            .await;
                                    }
                                }
                            }
                            RequestAction::DispatchCancel | RequestAction::Ignore => {
                                let _ = outgoing
                                    .send(encode_error(
                                        Some(&id),
                                        &JsonRpcErrorObject {
                                            code: INVALID_PARAMS,
                                            message: format!(
                                                "`{method}` is a notification and must not carry an id"
                                            ),
                                            data: None,
                                        },
                                    ))
                                    .await;
                            }
                            RequestAction::RejectNotInitialized => {
                                let _ = outgoing
                                    .send(encode_error(Some(&id), &AcpError::NotInitialized.to_rpc()))
                                    .await;
                            }
                            RequestAction::RejectAlreadyInitialized => {
                                let _ = outgoing
                                    .send(encode_error(
                                        Some(&id),
                                        &AcpError::AlreadyInitialized.to_rpc(),
                                    ))
                                    .await;
                            }
                            RequestAction::RejectUnknownSession => {
                                let missing = session_id.unwrap_or_default().to_owned();
                                let _ = outgoing
                                    .send(encode_error(
                                        Some(&id),
                                        &AcpError::SessionNotFound(missing).to_rpc(),
                                    ))
                                    .await;
                            }
                            RequestAction::RejectBusy => {
                                let busy = session_id.unwrap_or_default().to_owned();
                                let _ = outgoing
                                    .send(encode_error(
                                        Some(&id),
                                        &AcpError::SessionBusy(busy).to_rpc(),
                                    ))
                                    .await;
                            }
                            RequestAction::RejectMethodNotFound => {
                                let _ = outgoing
                                    .send(encode_error(
                                        Some(&id),
                                        &AcpError::MethodNotFound(method).to_rpc(),
                                    ))
                                    .await;
                            }
                        }
                    }
                }
            }
            Some(dispatch) = perm_rx.recv() => {
                let req_id = RequestId::String(format!("gents-perm-{next_server_id}"));
                next_server_id += 1;
                pending_permissions.insert(req_id.key(), dispatch.reply);
                let frame = encode_request(&req_id, "session/request_permission", &dispatch.params);
                if outgoing.send(frame).await.is_err() {
                    if let Some(reply) = pending_permissions.remove(&req_id.key()) {
                        let _ = reply.send(Err("ACP output channel closed".to_owned()));
                    }
                }
            }
            Some(finished_session) = done_rx.recv() => {
                active_turns.remove(&finished_session);
            }
        }
    }
    Ok(())
}
