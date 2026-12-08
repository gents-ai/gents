//! UX plugins from the desktop: the two runtime doors the webview loader
//! reads (`<home>/ux-plugins/` and installed packs' `ux[]`), one module
//! at a time, a UX plugin's call into its own pack's `.afb` plugins, and
//! its calls into the datastore tools its manifest declares. All through
//! `gents_server::packs`, against the managed local agent's home; the
//! desktop owns loading, gating and enable/disable.

use serde::Deserialize;
use serde_json::Value;
use tauri::State;
use ts_rs::TS;

use crate::runtime_pack_watch::{WatchAcquireError, WatchDelivery, WatchNotice};
use crate::state::{current_core, DesktopAppState};
use crate::ux_watch::WatchScope;
use gents_pack::plugin::ux::{page::page_id, UxDoor};
use gents_server::packs;
use gents_store::client_error::{BridgeError, BridgeErrorCode};
use gents_store::config_client::{ConfigAccess, GraphqlEndpoint};

fn home(state: &DesktopAppState) -> Result<std::path::PathBuf, BridgeError> {
    state.policy.node_home.clone().ok_or_else(|| {
        BridgeError::new(
            BridgeErrorCode::Unsupported,
            "ux plugins load from a local agent's home; start one first",
        )
    })
}

fn failed(error: anyhow::Error) -> BridgeError {
    BridgeError::untyped(format!("{error:#}"))
}

/// The operator's access to the agent `node_did`'s node: the principal a
/// page's data call reads and writes as.
fn operator_access(state: &DesktopAppState, node_did: &str) -> Result<ConfigAccess, BridgeError> {
    let core = current_core(state).ok_or_else(|| {
        BridgeError::new(
            BridgeErrorCode::ClientNotRunning,
            "the desktop client is not started; a ux plugin's data call needs the agent's node",
        )
    })?;
    core.operator_access(node_did).map_err(|error| {
        BridgeError::new(
            BridgeErrorCode::EndpointUnreachable,
            format!("resolving the operator's access to node {node_did}: {error:#}"),
        )
    })
}

/// Runs a pack operation on a blocking thread, as `packs.rs` does: a
/// producer run opens the WASI runtime, which must not sit on an async
/// task's thread.
async fn run<F, Fut, T>(operation: F) -> Result<T, BridgeError>
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = anyhow::Result<T>>,
    T: Send + 'static,
{
    gents_store::local::storage_backend::drive_unsendable(
        tauri::async_runtime::handle().inner(),
        operation,
    )
    .await
    .map_err(|error| BridgeError::untyped(format!("the ux plugin operation stopped: {error}")))?
    .map_err(failed)
}

/// The local home's listings, then the page documents of `node_did` (the
/// window's selected node) read as the operator. A node whose pages cannot be
/// read contributes none and is reported in `pagesError`, so one unreachable
/// node never hides the home's plugins.
#[tauri::command]
pub async fn desktop_ux_plugins_list(
    node_did: Option<String>,
    state: State<'_, DesktopAppState>,
) -> Result<Value, BridgeError> {
    let (mut plugins, installing_node_did) = match home(&state) {
        Ok(home) => {
            let plugins = packs::ux_list(&home).map_err(failed)?;
            let installing_node_did = if plugins.iter().any(|listing| listing.door == UxDoor::Pack)
            {
                match packs::ux_installing_node(&home) {
                    Ok(node_did) => Some(node_did),
                    Err(error) => {
                        tracing::warn!(%error, "could not identify the pack apps' installing node");
                        None
                    }
                }
            } else {
                None
            };
            (plugins, installing_node_did)
        }
        Err(error) if node_did.is_none() => return Err(error),
        Err(_) => (Vec::new(), None),
    };
    let mut pages_error = None;
    if let Some(node_did) = node_did {
        match operator_access(&state, &node_did) {
            Ok(access) => match packs::ux_pages(access, node_did).await {
                Ok(pages) => plugins.extend(pages),
                Err(error) => pages_error = Some(format!("{error:#}")),
            },
            Err(error) => pages_error = Some(error.message),
        }
    }
    Ok(serde_json::json!({
        "plugins": plugins,
        "installingNodeDid": installing_node_did,
        "pagesError": pages_error,
    }))
}

/// One module: a page document's from `node_did`, read as the operator; any
/// other listing's from the local home.
#[tauri::command]
pub async fn desktop_ux_plugin_source(
    id: String,
    node_did: Option<String>,
    state: State<'_, DesktopAppState>,
) -> Result<Value, BridgeError> {
    let module = if page_id(&id).is_some() {
        let node_did = node_did.ok_or_else(|| {
            BridgeError::new(
                BridgeErrorCode::Unsupported,
                "a page document is read from a node; name the selected node",
            )
        })?;
        let access = operator_access(&state, &node_did)?;
        packs::ux_page_module(access, node_did, id)
            .await
            .map_err(failed)?
    } else {
        let home = home(&state)?;
        run(move || packs::ux_module(home, id)).await?
    };
    serde_json::to_value(module).map_err(|error| BridgeError::untyped(error.to_string()))
}

#[derive(Debug, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct PluginCallRequest {
    /// The runtime listing of the calling ux plugin (`<ns>/<pack>/<name>`);
    /// the pack is resolved from it here, never named by the webview.
    pub ux: String,
    /// One of that pack's `.afb` plugins.
    pub name: String,
    #[serde(default)]
    pub input: Value,
}

#[tauri::command]
pub async fn desktop_plugin_call(
    request: PluginCallRequest,
    state: State<'_, DesktopAppState>,
) -> Result<Value, BridgeError> {
    let home = home(&state)?;
    let operator =
        if packs::plugin_call_uses_data(&home, &request.ux, &request.name).map_err(failed)? {
            let node_did = packs::ux_installing_node(&home).map_err(failed)?;
            let core = current_core(&state).ok_or_else(|| {
                BridgeError::new(
                    BridgeErrorCode::ClientNotRunning,
                    "the local node that installed this app is not connected",
                )
            })?;
            let endpoint = core
                .local_home_operator_endpoint(&node_did, &home)
                .map_err(|error| failed(error.into()))?;
            Some((
                gents_store::config_client::ConfigAccess::Graphql(endpoint),
                node_did,
            ))
        } else {
            None
        };
    let output =
        run(move || packs::plugin_call(home, request.ux, request.name, request.input, operator))
            .await?;
    Ok(serde_json::json!({ "output": output }))
}

#[derive(Debug, Clone, Deserialize, serde::Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct UxDataCallRequest {
    /// The runtime listing of the calling ux plugin (`<ns>/<pack>/<name>`);
    /// its manifest's `data` is what the call is checked against.
    pub ux: String,
    /// The agent whose `DatastoreToolSurface` is called.
    pub node_did: String,
    pub surface: String,
    pub tool: String,
    /// The tool's own arguments.
    #[serde(default)]
    pub args: Value,
}

#[derive(Debug, Deserialize, serde::Serialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum UxDataCallKind {
    Query,
    Create,
    Upsert,
}

#[derive(Debug, Deserialize, serde::Serialize, TS)]
pub struct UxDataCallResult {
    pub kind: UxDataCallKind,
    pub output: Value,
}

/// What a pack page's watch channel carries (Lean `ClientShell.PackWatch`
/// `Notice`): a snapshot makes the page live; `reconnecting` follows a failed
/// attempt and the page keeps its last snapshot until the next one; `error`
/// ends the watch.
#[derive(Debug, serde::Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UxDataWatchEvent {
    Snapshot {
        value: UxDataCallResult,
    },
    Reconnecting {
        #[ts(type = "number")]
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

fn check_window_scope(
    state: &DesktopAppState,
    label: &str,
    ux: &str,
    node_did: &str,
) -> Result<WatchScope, BridgeError> {
    let scope = watch_scope(ux);
    let bridge = state.bridge.lock().expect("desktop bridge lock poisoned");
    if !scope.can_start(
        bridge.has_window(label),
        bridge.window_selects_node(label, node_did),
    ) {
        return Err(BridgeError::untyped("the selected node changed"));
    }
    Ok(scope)
}

/// One declared datastore tool, run as the operator on the agent's node;
/// answers `{"kind": "query" | "create" | "upsert", "output": <the tool's result>}`.
#[tauri::command]
pub async fn desktop_ux_data_call<R>(
    window: tauri::WebviewWindow<R>,
    request: UxDataCallRequest,
    state: State<'_, DesktopAppState>,
) -> Result<Value, BridgeError>
where
    R: tauri::Runtime,
{
    let home = home(&state)?;
    check_window_scope(&state, window.label(), &request.ux, &request.node_did)?;
    let access = ux_data_access(&state, &home, &request.ux, &request.node_did)?;
    packs::ux_data_call(
        home,
        access,
        gents_tools::ux_data::UxDataCall {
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

#[derive(Debug, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct UxDataSurfacesRequest {
    pub ux: String,
    pub node_did: String,
}

/// The surfaces and tools the ux plugin may call on the agent, as the
/// node has them: `{"surfaces": [...]}`.
#[tauri::command]
pub async fn desktop_ux_data_surfaces<R>(
    window: tauri::WebviewWindow<R>,
    request: UxDataSurfacesRequest,
    state: State<'_, DesktopAppState>,
) -> Result<Value, BridgeError>
where
    R: tauri::Runtime,
{
    let home = home(&state)?;
    check_window_scope(&state, window.label(), &request.ux, &request.node_did)?;
    let access = ux_data_access(&state, &home, &request.ux, &request.node_did)?;
    packs::ux_data_surfaces(home, access, request.ux, request.node_did)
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
    let home = home(&state)?;
    let scope = watch_scope(&request.ux);
    if scope == WatchScope::InstallingNode {
        check_installing_node(&home, &request.node_did)?;
    }
    acquire(&state, &request.node_did, &home).map_err(acquire_failed)?;
    let id = uuid::Uuid::new_v4().to_string();
    let label = window.label().to_owned();
    let registry = state.ux_watches.clone();
    let cancel = {
        let bridge = state.bridge.lock().expect("desktop bridge lock poisoned");
        if !scope.can_start(
            bridge.has_window(&label),
            bridge.window_selects_node(&label, &request.node_did),
        ) {
            return Err(BridgeError::untyped("the selected node changed"));
        }
        registry.insert(&label, &id, scope).map_err(failed)?
    };
    let app = tauri::Manager::app_handle(&window).clone();
    let task_id = id.clone();
    tauri::async_runtime::spawn(async move {
        let node_did = request.node_did.clone();
        let acquire = || acquire(&tauri::Manager::state(&app), &node_did, &home);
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

fn watch_scope(ux: &str) -> WatchScope {
    if page_id(ux).is_some() {
        WatchScope::Selection
    } else {
        WatchScope::InstallingNode
    }
}

fn pack_node_matches(installing: &str, requested: &str) -> bool {
    installing == requested
}

fn check_installing_node(home: &std::path::Path, requested: &str) -> Result<(), BridgeError> {
    let installing = packs::ux_installing_node(home).map_err(failed)?;
    if pack_node_matches(&installing, requested) {
        Ok(())
    } else {
        Err(BridgeError::new(
            BridgeErrorCode::Unsupported,
            "this app’s data belongs to the local node that installed it",
        ))
    }
}

fn ux_data_access(
    state: &DesktopAppState,
    home: &std::path::Path,
    ux: &str,
    requested: &str,
) -> Result<ConfigAccess, BridgeError> {
    match watch_scope(ux) {
        WatchScope::Selection => operator_access(state, requested),
        WatchScope::InstallingNode => {
            check_installing_node(home, requested)?;
            let endpoint = acquire(state, requested, home).map_err(acquire_failed)?;
            Ok(ConfigAccess::Graphql(endpoint))
        }
    }
}

fn acquire_failed(error: WatchAcquireError) -> BridgeError {
    match error {
        WatchAcquireError::ClientRestarting => {
            BridgeError::new(BridgeErrorCode::ClientNotRunning, error.to_string())
        }
        WatchAcquireError::Access(_) => failed(error.into()),
    }
}

/// The User's current endpoint on the node's managed runtime. A missing core
/// is the client restarting; everything else is the core's typed refusal.
fn acquire(
    state: &DesktopAppState,
    node_did: &str,
    home: &std::path::Path,
) -> Result<GraphqlEndpoint, WatchAcquireError> {
    let core = current_core(state).ok_or(WatchAcquireError::ClientRestarting)?;
    Ok(core.local_home_operator_endpoint(node_did, home)?)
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
        let error = acquire(&state, "did:key:node", temp.path()).unwrap_err();
        assert!(matches!(error, WatchAcquireError::ClientRestarting));
    }

    #[test]
    fn pack_data_matches_its_installing_identity() {
        gents_lean_vocab::families::client_window_scope_bound_pack_node_matches::replay::<String>(
            |input| pack_node_matches(&input.installing, &input.requested),
        );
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
