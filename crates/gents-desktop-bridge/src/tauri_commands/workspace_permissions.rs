//! The access mode of a chat folder, for the desktop's own views. They read
//! and write the entries an attached editor does through the client host, but
//! write for one chat only: the folder default is read here and never changed.
use std::future::Future;

use serde::Deserialize;
use tauri::State;

use crate::client_runtime::ClientRuntime;
use crate::host::permissions::{
    self, WorkspacePermissionsForgetCommandsRequest, WorkspacePermissionsRequest,
    WorkspacePermissionsSaveRequest, WorkspacePermissionsState,
};
use crate::runtime_setup::on_edge_pinned;
use crate::state::{current_core, DesktopAppState};
use gents_session::plugin_approval::workspace::Mode;
use gents_store::client_error::BridgeError;

/// A started chat in its folder: the only thing these commands write for.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChatPermissionsScope {
    pub node_did: String,
    pub agent_did: String,
    pub workspace_path: String,
    pub session_id: String,
}

impl ChatPermissionsScope {
    /// Refused here, before a client is asked, when it names no chat.
    fn checked(self) -> Result<WorkspacePermissionsRequest, BridgeError> {
        let scope = WorkspacePermissionsRequest {
            node_did: self.node_did,
            agent_did: self.agent_did,
            workspace_path: self.workspace_path,
            session_id: Some(self.session_id),
        };
        permissions::chat(&scope)?;
        Ok(scope)
    }
}

#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChatPermissionsSaveRequest {
    pub scope: ChatPermissionsScope,
    pub expected_revision: String,
    pub expected_workspace_path: String,
    /// Whether the revision was read from the folder default the chat
    /// follows, rather than from the chat's own entry.
    pub expected_inherited: bool,
    pub mode: Mode,
}

#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChatPermissionsForgetCommandsRequest {
    pub scope: ChatPermissionsScope,
    pub expected_revision: String,
    pub expected_workspace_path: String,
}

async fn with_core<F, Fut>(
    state: &DesktopAppState,
    run: F,
) -> Result<WorkspacePermissionsState, BridgeError>
where
    F: FnOnce(std::sync::Arc<ClientRuntime>) -> Fut + Send + 'static,
    Fut: Future<Output = Result<WorkspacePermissionsState, BridgeError>> + 'static,
{
    let core =
        current_core(state).ok_or_else(|| BridgeError::untyped("desktop client is not running"))?;
    on_edge_pinned(move || run(core))
        .await
        .map_err(|error| BridgeError::untyped(error.to_string()))?
}

/// Reads the mode a chat runs under, or without `sessionId` the folder
/// default a chat that has not started will follow.
#[tauri::command]
pub async fn desktop_workspace_permissions(
    request: WorkspacePermissionsRequest,
    state: State<'_, DesktopAppState>,
) -> Result<WorkspacePermissionsState, BridgeError> {
    with_core(&state, move |core| async move {
        permissions::state(&core, request).await
    })
    .await
}

#[tauri::command]
pub async fn desktop_workspace_permissions_save(
    request: ChatPermissionsSaveRequest,
    state: State<'_, DesktopAppState>,
) -> Result<WorkspacePermissionsState, BridgeError> {
    let expected_inherited = request.expected_inherited;
    let request = WorkspacePermissionsSaveRequest {
        scope: request.scope.checked()?,
        expected_revision: request.expected_revision,
        expected_workspace_path: request.expected_workspace_path,
        mode: request.mode,
    };
    with_core(&state, move |core| async move {
        permissions::save_for_chat(&core, request, expected_inherited).await
    })
    .await
}

#[tauri::command]
pub async fn desktop_workspace_permissions_forget_commands(
    request: ChatPermissionsForgetCommandsRequest,
    state: State<'_, DesktopAppState>,
) -> Result<WorkspacePermissionsState, BridgeError> {
    let request = WorkspacePermissionsForgetCommandsRequest {
        scope: request.scope.checked()?,
        expected_revision: request.expected_revision,
        expected_workspace_path: request.expected_workspace_path,
    };
    with_core(&state, move |core| async move {
        permissions::forget_commands_for_chat(&core, request).await
    })
    .await
}

#[cfg(test)]
#[path = "workspace_permissions_tests.rs"]
mod tests;
