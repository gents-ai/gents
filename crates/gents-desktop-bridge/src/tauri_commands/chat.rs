use gents_store::client_error::BridgeError;
use tauri::State;

use crate::commands::{rename_session, send_chat_message};
use crate::runtime_setup::run_bridge_on_edge;

#[tauri::command]
pub async fn desktop_session_goal(
    node_did: String,
    session_id: String,
    state: State<'_, DesktopAppState>,
) -> Result<Option<crate::types::SessionGoalState>, BridgeError> {
    let Some(core) = current_core(&state) else {
        return Ok(None);
    };
    run_bridge_on_edge(async move {
        crate::commands::session_goal(&core, &node_did, &session_id)
            .await
            .map(Some)
            .map_err(BridgeError::classify_transport_error)
    })
    .await
}

#[tauri::command]
pub async fn desktop_goal_control(
    request: crate::types::GoalControlRequest,
    state: State<'_, DesktopAppState>,
) -> Result<crate::types::GoalControlResult, BridgeError> {
    let core = current_core(&state)
        .ok_or_else(|| BridgeError::untyped("desktop client is not running"))?;
    run_bridge_on_edge(async move { crate::commands::control_goal(&core, request).await }).await
}

#[tauri::command]
pub async fn desktop_goal_submission_recover(
    query: crate::types::GoalSubmissionQuery,
    state: State<'_, DesktopAppState>,
) -> Result<crate::types::GoalSubmissionRecovery, BridgeError> {
    let core = current_core(&state)
        .ok_or_else(|| BridgeError::untyped("desktop client is not running"))?;
    run_bridge_on_edge(async move {
        crate::commands::recover_goal_submission(&core, query)
            .await
            .map_err(BridgeError::classify_transport_error)
    })
    .await
}

#[tauri::command]
pub async fn desktop_goal_submission_resume(
    request: crate::types::GoalControlRequest,
    receipt: crate::types::GoalSubmissionReceipt,
    state: State<'_, DesktopAppState>,
) -> Result<crate::types::GoalControlResult, BridgeError> {
    let core = current_core(&state)
        .ok_or_else(|| BridgeError::untyped("desktop client is not running"))?;
    run_bridge_on_edge(async move {
        crate::commands::resume_goal_submission(&core, request, receipt).await
    })
    .await
}

#[tauri::command]
pub async fn desktop_goal_submission_acknowledge(
    receipt: crate::types::GoalSubmissionReceipt,
    state: State<'_, DesktopAppState>,
) -> Result<(), BridgeError> {
    let core = current_core(&state)
        .ok_or_else(|| BridgeError::untyped("desktop client is not running"))?;
    run_bridge_on_edge(async move {
        crate::commands::acknowledge_goal_submission(&core, receipt)
            .await
            .map_err(BridgeError::classify_transport_error)
    })
    .await
}

#[tauri::command]
pub async fn desktop_submission_withdraw(
    request: crate::types::SubmissionWithdrawRequest,
    state: State<'_, DesktopAppState>,
) -> Result<crate::types::SubmissionWithdrawal, BridgeError> {
    let core = current_core(&state)
        .ok_or_else(|| BridgeError::untyped("desktop client is not running"))?;
    run_bridge_on_edge(async move {
        crate::commands::withdraw_submission(&core, request)
            .await
            .map_err(BridgeError::classify_transport_error)
    })
    .await
}
use crate::snapshot::build_session_live_delta;
use crate::state::{current_core, DesktopAppState};
use crate::types::{
    ChatSendRequest, ChatSendResult, DesktopSessionSnapshot, SessionLiveDeltaRequest,
    SessionLiveDeltaView, SessionOutlineView, SessionRenameRequest, SessionRowsView,
    SessionRowsWindow,
};

#[tauri::command]
pub async fn desktop_session_snapshot(
    session_id: String,
    node_did: Option<String>,
    request_id: Option<String>,
    timeline_limit: Option<usize>,
    state: State<'_, DesktopAppState>,
) -> Result<Option<DesktopSessionSnapshot>, BridgeError> {
    let Some(core) = current_core(&state) else {
        return Ok(None);
    };
    run_bridge_on_edge(async move {
        session_snapshot(&core, session_id, node_did, request_id, timeline_limit).await
    })
    .await
}

pub(crate) use crate::commands::session_snapshot;

#[tauri::command]
pub async fn desktop_session_rows(
    session_id: String,
    node_did: Option<String>,
    window: SessionRowsWindow,
    limit: Option<usize>,
    state: State<'_, DesktopAppState>,
) -> Result<Option<SessionRowsView>, BridgeError> {
    let Some(core) = current_core(&state) else {
        return Ok(None);
    };
    run_bridge_on_edge(async move {
        crate::commands::session_rows(&core, session_id, node_did, window, limit)
            .await
            .map(Some)
    })
    .await
}

#[tauri::command]
pub async fn desktop_session_outline(
    session_id: String,
    node_did: Option<String>,
    state: State<'_, DesktopAppState>,
) -> Result<Option<SessionOutlineView>, BridgeError> {
    let Some(core) = current_core(&state) else {
        return Ok(None);
    };
    run_bridge_on_edge(async move {
        crate::commands::session_outline(&core, session_id, node_did)
            .await
            .map(Some)
    })
    .await
}

/// The exact file versions one native file tool call recorded before and
/// after its edit, for showing what that edit changed.
#[tauri::command]
pub async fn desktop_tool_file_changes(
    node_did: String,
    session_id: String,
    request_id: String,
    tool_call_doc_id: String,
    state: State<'_, DesktopAppState>,
) -> Result<Option<gents_protocol::file_changes::ToolFileChanges>, BridgeError> {
    let Some(core) = current_core(&state) else {
        return Ok(None);
    };
    run_bridge_on_edge(async move {
        crate::commands::tool_file_changes(
            &core,
            node_did,
            session_id,
            request_id,
            tool_call_doc_id,
            None,
        )
        .await
        .map_err(BridgeError::classify_transport_error)
    })
    .await
}

/// The edits a session's agents recorded, for a person to keep or undo.
#[tauri::command]
pub async fn desktop_session_review(
    node_did: String,
    session_id: String,
    state: State<'_, DesktopAppState>,
) -> Result<Option<gents_protocol::session_review::SessionReview>, BridgeError> {
    let Some(core) = current_core(&state) else {
        return Ok(None);
    };
    run_bridge_on_edge(async move {
        core.session_review(&node_did, &session_id)
            .await
            .map(Some)
            .map_err(BridgeError::classify_transport_error)
    })
    .await
}

/// Returns one file to the version before the edits under review.
#[tauri::command]
pub async fn desktop_review_undo(
    request: gents_protocol::session_review::ReviewUndoRequest,
    state: State<'_, DesktopAppState>,
) -> Result<gents_protocol::session_review::ReviewUndone, BridgeError> {
    let core = current_core(&state)
        .ok_or_else(|| BridgeError::untyped("desktop client is not running"))?;
    run_bridge_on_edge(async move {
        core.undo_reviewed_file(&request)
            .await
            .map_err(BridgeError::classify_transport_error)
    })
    .await
}

#[tauri::command]
pub async fn desktop_session_reload(
    session_id: String,
    node_did: Option<String>,
    state: State<'_, DesktopAppState>,
) -> Result<(), BridgeError> {
    let Some(core) = current_core(&state) else {
        return Err(BridgeError::untyped("desktop client is not running"));
    };
    let node_did =
        crate::commands::session::resolve_session_node(core.as_ref(), &session_id, node_did)?;
    run_bridge_on_edge(async move {
        core.reload_session(&session_id, &node_did)
            .await
            .map_err(BridgeError::classify_transport_error)
    })
    .await
}

#[tauri::command]
pub async fn desktop_session_live_delta(
    request: SessionLiveDeltaRequest,
    state: State<'_, DesktopAppState>,
) -> Result<Option<SessionLiveDeltaView>, BridgeError> {
    let Some(core) = current_core(&state) else {
        return Ok(None);
    };
    let node_did = crate::commands::session::resolve_session_node(
        core.as_ref(),
        &request.session_id,
        request.node_did.clone(),
    )?;
    run_bridge_on_edge(async move {
        Ok(Some(
            build_session_live_delta(
                core.as_ref(),
                &request.session_id,
                Some(&node_did),
                &request.request_id,
                request.base(),
            )
            .await
            .map_err(BridgeError::classify_transport_error)?,
        ))
    })
    .await
}

#[tauri::command]
pub async fn desktop_chat_send(
    request: ChatSendRequest,
    state: State<'_, DesktopAppState>,
) -> Result<ChatSendResult, BridgeError> {
    let Some(core) = current_core(&state) else {
        return Err(BridgeError::untyped("desktop client is not running"));
    };

    run_bridge_on_edge(async move {
        send_chat_message(core.as_ref(), request)
            .await
            .map_err(BridgeError::classify_transport_error)
    })
    .await
}

#[tauri::command]
pub async fn desktop_session_fork_before_message(
    request: crate::types::SessionForkBeforeRequest,
    state: State<'_, DesktopAppState>,
) -> Result<crate::types::SessionForkResult, BridgeError> {
    let core = current_core(&state)
        .ok_or_else(|| BridgeError::untyped("desktop client is not running"))?;
    run_bridge_on_edge(async move {
        crate::commands::fork_session_before_message(&core, request)
            .await
            .map_err(BridgeError::classify_transport_error)
    })
    .await
}

#[tauri::command]
pub async fn desktop_session_archive(
    request: crate::types::SessionArchiveRequest,
    state: State<'_, DesktopAppState>,
) -> Result<gents_protocol::session::SessionArchiveReceipt, BridgeError> {
    let core = current_core(&state)
        .ok_or_else(|| BridgeError::untyped("desktop client is not running"))?;
    run_bridge_on_edge(async move {
        crate::commands::set_session_archived(&core, request)
            .await
            .map_err(BridgeError::classify_transport_error)
    })
    .await
}

#[tauri::command]
pub async fn desktop_session_rename(
    request: SessionRenameRequest,
    state: State<'_, DesktopAppState>,
) -> Result<(), BridgeError> {
    let Some(core) = current_core(&state) else {
        return Err(BridgeError::untyped("desktop client is not running"));
    };

    run_bridge_on_edge(async move {
        rename_session(core.as_ref(), request)
            .await
            .map_err(BridgeError::classify_transport_error)
    })
    .await
}

#[tauri::command]
pub async fn desktop_request_retry<R>(
    window: tauri::WebviewWindow<R>,
    request_id: String,
    node_did: Option<String>,
    state: State<'_, DesktopAppState>,
) -> Result<ChatSendResult, BridgeError>
where
    R: tauri::Runtime,
{
    let Some(core) = current_core(&state) else {
        return Err(BridgeError::untyped("desktop client is not running"));
    };

    let node_did = state
        .window_command_node(window.label(), node_did.as_deref())
        .ok_or_else(|| BridgeError::untyped("a retry names its node"))?;
    run_bridge_on_edge(async move {
        crate::commands::retry_request(&core, &request_id, &node_did)
            .await
            .map_err(BridgeError::classify_transport_error)
    })
    .await
}

#[tauri::command]
pub async fn desktop_request_timeline(
    node_did: String,
    request_id: String,
    state: State<'_, DesktopAppState>,
) -> Result<crate::types::RequestTimelineView, BridgeError> {
    let Some(core) = current_core(&state) else {
        return Err(BridgeError::untyped("desktop client is not running"));
    };

    run_bridge_on_edge(async move {
        let timeline = core
            .request_timeline(&node_did, &request_id)
            .await
            .map_err(|error| {
                let mut presented = BridgeError::classify_transport_error(error);
                presented.message = strip_cli_operator_hints(&presented.message);
                presented
            })?;
        let encoding = |error: serde_json::Error| {
            BridgeError::untyped(format!(
                "the request timeline could not be encoded: {error}"
            ))
        };
        let value = serde_json::to_value(&timeline).map_err(encoding)?;
        serde_json::from_value(value).map_err(encoding)
    })
    .await
}

fn strip_cli_operator_hints(message: &str) -> String {
    message
        .lines()
        .filter(|line| {
            !line.contains("gents init")
                && !line.contains("gents runtime server")
                && !line.contains("--graphql")
        })
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

#[tauri::command]
pub async fn desktop_pending_queue_edit(
    request: crate::types::PendingQueueEditRequest,
    state: State<'_, DesktopAppState>,
) -> Result<crate::types::PendingQueueEditResult, BridgeError> {
    let Some(core) = current_core(&state) else {
        return Err(BridgeError::untyped("desktop client is not running"));
    };
    run_bridge_on_edge(async move {
        crate::commands::edit_pending_queue(core.as_ref(), request)
            .await
            .map_err(BridgeError::classify_transport_error)
    })
    .await
}

#[tauri::command]
pub async fn desktop_pending_message_steer(
    request: crate::types::PendingMessageSteerRequest,
    state: State<'_, DesktopAppState>,
) -> Result<crate::types::PendingQueueEditResult, BridgeError> {
    let Some(core) = current_core(&state) else {
        return Err(BridgeError::untyped("desktop client is not running"));
    };
    run_bridge_on_edge(async move {
        crate::commands::steer_pending_message(core.as_ref(), request)
            .await
            .map_err(BridgeError::classify_transport_error)
    })
    .await
}

#[tauri::command]
pub async fn desktop_session_context_details(
    request: crate::types::SessionContextDetailsRequest,
    state: State<'_, DesktopAppState>,
) -> Result<Option<gents_session::usage::SessionContextDetails>, BridgeError> {
    let core = current_core(&state)
        .ok_or_else(|| BridgeError::untyped("desktop client is not running"))?;
    crate::commands::session_context_details(&core, request).await
}
