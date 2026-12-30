pub mod allowed_dirs;
pub mod attachments;
pub mod chat;
pub mod config;
pub mod db_explorer;
mod desktop_op;
pub mod e2e;
pub mod eval;
pub mod external_url;
pub mod inference_setup;
pub mod join_requests;
pub mod lifecycle;
pub mod managed_server;
pub mod operations;
pub mod packs;
pub mod peers;
pub mod questions;
pub(crate) mod service_executable;
pub mod tasks;
pub mod ux_plugins;

#[cfg(test)]
#[path = "tauri_commands/operations_tests.rs"]
mod operations_tests;

use std::sync::Arc;

use crate::client_runtime::ClientRuntime;
use tauri::{AppHandle, Emitter, Runtime, State};

use crate::snapshot::build_client_snapshot_with_grants;
use crate::state::{snapshot_grants, DesktopAppState};
use crate::types::{ClientUpdateEvent, DesktopClientSnapshot};
use gents_store::client_error::BridgeError;

pub(crate) async fn emit_config_update_and_snapshot<R>(
    app: &AppHandle<R>,
    core: &Arc<ClientRuntime>,
    state: &State<'_, DesktopAppState>,
) -> Result<DesktopClientSnapshot, BridgeError>
where
    R: Runtime,
{
    let _ = app.emit(
        "desktop://client-updated",
        ClientUpdateEvent::coarse("config"),
    );
    let core = Arc::clone(core);
    let policy = state.policy.clone();
    let grants = snapshot_grants(state);
    crate::runtime_setup::run_bridge_on_edge(async move {
        build_client_snapshot_with_grants(Some(&core), &policy, grants)
            .await
            .map_err(BridgeError::untyped)
    })
    .await
}
pub mod workspace;
pub mod workspace_permissions;
