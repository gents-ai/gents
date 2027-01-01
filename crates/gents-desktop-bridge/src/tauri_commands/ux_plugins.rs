//! Page documents from the desktop: the document door the webview loader
//! reads (`Page` documents on the selected node), one module at a time, and
//! a page's calls into the datastore tools its `data` grants declare. All
//! through `gents_client_ops::packs`, as the operator.

use serde::Deserialize;
use serde_json::Value;
use tauri::State;

use crate::runtime_pack_watch::{WatchAcquireError, WatchDelivery, WatchNotice};
use crate::state::{current_core, DesktopAppState};
use crate::ux_watch::can_start;
use gents_documents::ux_page::{self, page_id};
use gents_session::defra_tools::ux_data::{self, UxDataCall};
use gents_store::client_error::{BridgeError, BridgeErrorCode};
use gents_store::config_client::{ConfigAccess, GraphqlEndpoint};

fn failed(error: anyhow::Error) -> BridgeError {
    BridgeError::untyped(format!("{error:#}"))
}

/// The operator's access to the agent `node_did`'s node: the principal a
/// page's data call reads and writes as.
pub(crate) fn operator_access(
    state: &DesktopAppState,
    node_did: &str,
) -> Result<ConfigAccess, BridgeError> {
    let core = current_core(state).ok_or_else(|| {
        BridgeError::new(
            BridgeErrorCode::ClientNotRunning,
            "the desktop client is not started; a page's data call needs the agent's node",
        )
    })?;
    core.operator_access(node_did).map_err(|error| {
        BridgeError::new(
            BridgeErrorCode::EndpointUnreachable,
            format!("resolving the operator's access to node {node_did}: {error:#}"),
        )
    })
}

/// The page documents of `node_did` (the window's selected node) read as the
/// operator. A node whose pages cannot be read contributes none and is
/// reported in `pagesError`.
#[tauri::command]
pub async fn desktop_ux_plugins_list(
    node_did: Option<String>,
    state: State<'_, DesktopAppState>,
) -> Result<Value, BridgeError> {
    let mut plugins = Vec::new();
    let mut pages_error = None;
    if let Some(node_did) = node_did {
        match operator_access(&state, &node_did) {
            Ok(access) => match ux_page::list(&access, &node_did).await {
                Ok(pages) => plugins.extend(pages),
                Err(error) => pages_error = Some(format!("{error:#}")),
            },
            Err(error) => pages_error = Some(error.message),
        }
    }
    Ok(serde_json::json!({
        "plugins": plugins,
        "pagesError": pages_error,
    }))
}

/// One page document's module from `node_did`, read as the operator.
#[tauri::command]
pub async fn desktop_ux_plugin_source(
    id: String,
    node_did: Option<String>,
    state: State<'_, DesktopAppState>,
) -> Result<Value, BridgeError> {
    if page_id(&id).is_none() {
        return Err(BridgeError::new(
            BridgeErrorCode::Unsupported,
            format!("expected a page document id (page/<id>), got {id:?}"),
        ));
    }
    let node_did = node_did.ok_or_else(|| {
        BridgeError::new(
            BridgeErrorCode::Unsupported,
            "a page document is read from a node; name the selected node",
        )
    })?;
    let access = operator_access(&state, &node_did)?;
    let page = ux_page::find(&access, &node_did, &id)
        .await
        .map_err(failed)?;
    let module = ux_page::load(&page).map_err(failed)?;
    serde_json::to_value(module).map_err(|error| BridgeError::untyped(error.to_string()))
}

#[derive(Debug, Clone, Deserialize, serde::Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct UxDataCallRequest {
    /// The runtime listing of the calling page (`page/<page_id>`); its `data`
    /// grants are what the call is checked against.
    pub ux: String,
    /// The agent whose `DatastoreToolSurface` is called.
    pub node_did: String,
    pub surface: String,
    pub tool: String,
    /// The tool's own arguments.
    #[serde(default)]
    pub args: Value,
}

#[derive(Debug, Deserialize, serde::Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum UxDataCallKind {
    Query,
    Create,
    Upsert,
    Update,
    Delete,
}

#[derive(Debug, Deserialize, serde::Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
pub struct UxDataCallResult {
    pub kind: UxDataCallKind,
    pub output: Value,
}

/// What a page's watch channel carries (Lean `ClientShell.PackWatch`
/// `Notice`): a snapshot makes the page live; `reconnecting` follows a failed
/// attempt and the page keeps its last snapshot until the next one; `error`
/// ends the watch.
#[derive(Debug, serde::Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UxDataWatchEvent {
    Snapshot {
        value: UxDataCallResult,
    },
    Reconnecting {
        #[cfg_attr(feature = "typegen", ts(type = "number"))]
        delay_ms: u64,
    },
    Error {
        message: String,
    },
}

impl From<WatchDelivery<UxDataCallResult>> for UxDataWatchEvent {
    fn from(delivery: WatchDelivery<UxDataCallResult>) -> Self {
        match delivery {
            WatchDelivery::Snapshot(value) => Self::Snapshot { value },
            WatchDelivery::Notice(WatchNotice::Reconnecting { delay_ms }) => {
                Self::Reconnecting { delay_ms }
            }
            WatchDelivery::Notice(WatchNotice::Unavailable { reason }) => Self::Error {
                message: reason.message().to_owned(),
            },
        }
    }
}

pub(crate) fn check_window_node(
    state: &DesktopAppState,
    label: &str,
    node_did: &str,
) -> Result<(), BridgeError> {
    let bridge = state.bridge.lock().expect("desktop bridge lock poisoned");
    if !can_start(
        bridge.has_window(label),
        bridge.window_selects_node(label, node_did),
    ) {
        return Err(BridgeError::new(
            BridgeErrorCode::InvalidArgument,
            "the selected node changed",
        ));
    }
    Ok(())
}

pub(crate) fn check_window_scope(
    state: &DesktopAppState,
    label: &str,
    ux: &str,
    node_did: &str,
) -> Result<(), BridgeError> {
    if page_id(ux).is_none() {
        return Err(BridgeError::new(
            BridgeErrorCode::Unsupported,
            format!("expected a page document id (page/<id>), got {ux:?}"),
        ));
    }
    check_window_node(state, label, node_did)
}

/// One declared datastore tool, run as the operator on the agent's node;
/// answers `{"kind": "query" | "create" | "upsert" | "update" | "delete", "output": <the tool's result>}`.
#[tauri::command]
pub async fn desktop_ux_data_call<R>(
    window: tauri::WebviewWindow<R>,
    request: UxDataCallRequest,
    state: State<'_, DesktopAppState>,
) -> Result<Value, BridgeError>
where
    R: tauri::Runtime,
{
    check_window_scope(&state, window.label(), &request.ux, &request.node_did)?;
    let access = operator_access(&state, &request.node_did)?;
    ux_data::call(
        &access,
        UxDataCall {
            ux: request.ux,
            node_did: request.node_did,
            surface: request.surface,
            tool: request.tool,
            args: request.args,
        },
    )
    .await
    .map_err(failed)
}

#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct UxDataSurfacesRequest {
    pub ux: String,
    pub node_did: String,
}

/// The surfaces and tools the page may call on the agent, as the node has
/// them: `{"surfaces": [...]}`.
#[tauri::command]
pub async fn desktop_ux_data_surfaces<R>(
    window: tauri::WebviewWindow<R>,
    request: UxDataSurfacesRequest,
    state: State<'_, DesktopAppState>,
) -> Result<Value, BridgeError>
where
    R: tauri::Runtime,
{
    check_window_scope(&state, window.label(), &request.ux, &request.node_did)?;
    let access = operator_access(&state, &request.node_did)?;
    ux_data::surfaces(&access, &request.ux, &request.node_did)
        .await
        .map_err(failed)
}

/// The page's endpoint is acquired here once, so a node this desktop cannot
/// reach fails the call, and again by the task at every connect, through the
/// same acquisition.
#[tauri::command]
pub fn desktop_ux_data_watch<R>(
    window: tauri::WebviewWindow<R>,
    state: State<'_, DesktopAppState>,
    request: UxDataCallRequest,
    channel: tauri::ipc::Channel<UxDataWatchEvent>,
) -> Result<String, BridgeError>
where
    R: tauri::Runtime,
{
    check_window_scope(&state, window.label(), &request.ux, &request.node_did)?;
    acquire(&state, &request.node_did).map_err(acquire_failed)?;
    let id = uuid::Uuid::new_v4().to_string();
    let label = window.label().to_owned();
    let registry = state.ux_watches.clone();
    let cancel = {
        let bridge = state.bridge.lock().expect("desktop bridge lock poisoned");
        if !can_start(
            bridge.has_window(&label),
            bridge.window_selects_node(&label, &request.node_did),
        ) {
            return Err(BridgeError::untyped("the selected node changed"));
        }
        registry.insert(&label, &id).map_err(failed)?
    };
    let app = tauri::Manager::app_handle(&window).clone();
    let task_id = id.clone();
    tauri::async_runtime::spawn(async move {
        let node_did = request.node_did.clone();
        let acquire = || acquire(&tauri::Manager::state(&app), &node_did);
        let deliver = |delivery: WatchDelivery<UxDataCallResult>| {
            let event = UxDataWatchEvent::from(delivery);
            registry.deliver(&label, &task_id, || channel.send(event).is_ok())
        };
        let observe = |phase, event, next| {
            tracing::debug!(?phase, ?event, ?next, "pack observation transition");
        };
        crate::runtime_pack_watch::run(
            crate::runtime_pack_watch::WATCH_TIMING,
            acquire,
            &request,
            deliver,
            &cancel,
            observe,
        )
        .await;
        registry.cancel(&label, &task_id);
    });
    Ok(id)
}

pub(crate) fn acquire_failed(error: WatchAcquireError) -> BridgeError {
    match error {
        WatchAcquireError::ClientRestarting => {
            BridgeError::new(BridgeErrorCode::ClientNotRunning, error.to_string())
        }
        WatchAcquireError::Access(access_err) => {
            BridgeError::new(BridgeErrorCode::EndpointUnreachable, access_err.to_string())
        }
    }
}

/// The User's current endpoint on the selected node's runtime (local or paired
/// remote). A missing core is the client restarting; everything else is the
/// core's typed refusal.
pub(crate) fn acquire(
    state: &DesktopAppState,
    node_did: &str,
) -> Result<GraphqlEndpoint, WatchAcquireError> {
    let core = current_core(state).ok_or(WatchAcquireError::ClientRestarting)?;
    Ok(core.operator_watch_endpoint(node_did)?)
}

#[tauri::command]
pub fn desktop_ux_data_unwatch<R>(
    window: tauri::WebviewWindow<R>,
    state: State<'_, DesktopAppState>,
    id: String,
) where
    R: tauri::Runtime,
{
    state.ux_watches.cancel(window.label(), &id);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{BootstrapPolicy, BridgeConfig, HomePolicy};

    /// A watch whose client core is gone (the client is restarting) retries
    /// its next attempt instead of ending the page's observation.
    #[test]
    fn acquiring_without_a_client_core_is_a_restart() {
        let temp = tempfile::tempdir().unwrap();
        let policy = crate::state::resolve_policy(
            &BridgeConfig {
                home: HomePolicy::FixedRoot(temp.path().join("desktop")),
                bootstrap: BootstrapPolicy::PairedRemoteOnly,
                store_key_custody: gents_store::local::store_key::StoreKeyCustodyChoice::File,
                ..Default::default()
            },
            None,
        )
        .unwrap();
        let state = DesktopAppState::new(policy);
        let error = acquire(&state, "did:key:node").unwrap_err();
        assert!(matches!(error, WatchAcquireError::ClientRestarting));
    }

    #[test]
    fn notices_reach_the_page_as_reconnecting_and_error_events() {
        let reconnecting =
            UxDataWatchEvent::from(WatchDelivery::Notice(WatchNotice::Reconnecting {
                delay_ms: 2000,
            }));
        assert_eq!(
            serde_json::to_value(reconnecting).unwrap(),
            serde_json::json!({"kind": "reconnecting", "delay_ms": 2000})
        );
        let reason = crate::runtime_pack_watch::TerminalReason::Unreachable;
        let error =
            UxDataWatchEvent::from(WatchDelivery::Notice(WatchNotice::Unavailable { reason }));
        assert_eq!(
            serde_json::to_value(error).unwrap(),
            serde_json::json!({"kind": "error", "message": reason.message()})
        );
    }
}
