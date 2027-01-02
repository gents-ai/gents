use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;

use crate::client_runtime::ClientRuntime;
use gents_store::client_journal::paths::DesktopPaths;
use nuclei::sync::watch;
use tauri::async_runtime::JoinHandle;
use tauri::{AppHandle, Emitter, Runtime, State};

use crate::config::{BootstrapPolicy, BridgeConfig, HomePolicy, NodeHomePolicy};
use crate::snapshot::projection::SnapshotGrants;
use crate::types::ClientUpdateEvent;

pub use crate::config::ResolvedBridgePolicy;

#[derive(Debug, Clone)]
pub enum ClientStartProgress {
    Pending,
    Ready,
    Failed(gents_store::client_error::BridgeError),
}

pub(crate) const PACK_SERVICE_RECYCLE_PENDING: u8 = 0;
pub(crate) const PACK_SERVICE_RECYCLE_IN_FLIGHT: u8 = 1;
pub(crate) const PACK_SERVICE_RECYCLE_DONE: u8 = 2;

pub struct DesktopAppState {
    pub(crate) explorer_origin: Mutex<Option<tauri::Url>>,
    pub(crate) app_exit: Arc<crate::app_exit::AppExitState>,
    pub bridge: Mutex<DesktopBridge>,
    pub client_lifecycle: Arc<nuclei::sync::Mutex<()>>,
    pub managed_server_lifecycle: nuclei::sync::Mutex<()>,
    pub policy: ResolvedBridgePolicy,
    pub managed_server: nuclei::sync::Mutex<ManagedServerState>,
    pub pending_oauth_credentials: Arc<PendingOAuthCredentials>,
    pub(crate) ux_watches: crate::ux_watch::UxWatchRegistry,
    pub(crate) eval_http_client: Mutex<Option<net::http::Client>>,
    pub(crate) pack_services_recycle_state: Arc<std::sync::atomic::AtomicU8>,
    pub(crate) pack_services_recycle_attempts: Arc<std::sync::atomic::AtomicU8>,
}

pub use crate::accounts::{CredentialSave, IssuedOAuthCredential, PendingOAuthCredentials};

#[derive(Default)]
pub struct ManagedServerState {
    pub pairing_task: Option<JoinHandle<()>>,
    /// Lets shutdown drain an explicit enrollment before releasing its core.
    pub pairing_cancel: Option<Arc<nuclei::sync::CancellationToken>>,
    pub starting: bool,
    pub last_error: Option<gents_store::client_error::BridgeError>,
    /// The last error the background Node logged, read when its exit is observed.
    pub last_exit_error: Option<String>,
    /// The exit `last_exit_error` was read for.
    pub last_exit: Option<gents_service::native_service::ServiceExit>,
    /// Cancels a start that is waiting outside the lifecycle lock.
    pub start_wait: Option<crate::tauri_commands::managed_server::start_wait::StartWait>,
    pub crash_loop: gents_service::repair::crash_loop::CrashLoopWatch,
    pub approval_refused: bool,
    pub incompatible_store: Option<gents_protocol::operations::install_repair::IncompatibleStore>,
    /// The node home its node stopped for because it was deleted.
    pub deleted_home: Option<PathBuf>,
}

pub struct ProviderLoginWait {
    pub(crate) window: String,
    pub(crate) cancel: nuclei::sync::CancellationToken,
}

pub struct DesktopBridge {
    pub core: Option<Arc<ClientRuntime>>,
    #[cfg(any(unix, windows))]
    pub(crate) client_host: Option<crate::host::ClientHostService>,
    /// Only native destruction retires a window selection; late IPC cannot
    /// register it again.
    selected_nodes_by_window: BTreeMap<String, Option<String>>,
    pub(crate) preview: Option<(String, gents_store::local::file_lock::FileLock)>,
    pub updates_task: Option<edge::Task<()>>,
    pub approvals_watch_task: Option<edge::Task<()>>,
    pub(crate) approvals_prompt_subscriptions:
        gents_session::plugin_approval::watch::PromptSubscriptions,
    pub codex_login_cancel: Option<ProviderLoginWait>,
    pub claude_login_cancel: Option<ProviderLoginWait>,
    pub grok_login_cancel: Option<ProviderLoginWait>,
    /// Shared progress for an in-flight client start; waiters must not open a
    /// second node.
    pub start_inflight: Option<watch::Sender<ClientStartProgress>>,
    pub incompatible_client_store:
        Option<gents_protocol::operations::install_repair::IncompatibleStore>,
}

impl DesktopBridge {
    pub(crate) fn install_core(&mut self, core: Arc<ClientRuntime>) {
        core.start_authored_delivery();
        self.core = Some(core);
    }

    pub(crate) fn has_window(&self, label: &str) -> bool {
        self.selected_nodes_by_window.contains_key(label)
    }

    /// `ClientWindowScope.commandNode`: the node a window's command acts on is
    /// the node it names, else the calling window's own selection. Another
    /// window's selection is never consulted, so each window keeps working
    /// on its own node while others are open.
    pub(crate) fn window_command_node(
        &self,
        label: &str,
        explicit: Option<&str>,
    ) -> Option<String> {
        explicit
            .map(str::trim)
            .filter(|node| !node.is_empty())
            .map(str::to_owned)
            .or_else(|| self.selected_nodes_by_window.get(label).cloned().flatten())
    }

    pub(crate) fn window_selects_node(&self, label: &str, node_did: &str) -> bool {
        self.selected_nodes_by_window
            .get(label)
            .and_then(Option::as_deref)
            == Some(node_did)
    }

    fn set_window_selected_node(&mut self, label: &str, node_did: Option<String>) -> bool {
        let Some(selected) = self.selected_nodes_by_window.get_mut(label) else {
            return false;
        };
        let changed = *selected != node_did;
        *selected = node_did;
        self.retire_unselected_renderer();
        changed
    }

    fn retire_unselected_renderer(&mut self) {
        if let Some((local, _)) = &self.preview {
            if !self
                .selected_nodes_by_window
                .values()
                .flatten()
                .any(|did| did == local)
            {
                self.preview = None;
            }
        }
    }

    /// Changes a window's selected node and reports whether it changed. The
    /// window's watches are cancelled first, while the old node is
    /// still selected: a delivery holds only the watch registry's lock, so
    /// cancelling after the write would let a watch of the old node deliver
    /// to a window that already selects the new one (TLA `PackUxWatch`
    /// `CancelBeforeSelect`). The caller holds the bridge lock across both.
    pub(crate) fn select_window_node<F>(
        &mut self,
        label: &str,
        node_did: Option<String>,
        cancel_watches: F,
    ) -> bool
    where
        F: FnOnce(&Self),
    {
        match self.selected_nodes_by_window.get(label) {
            Some(selected) if *selected != node_did => {}
            _ => return false,
        }
        cancel_watches(self);
        self.set_window_selected_node(label, node_did)
    }
}

impl DesktopAppState {
    pub fn new(policy: ResolvedBridgePolicy) -> Self {
        Self {
            explorer_origin: Mutex::new(None),
            bridge: Mutex::new(DesktopBridge {
                core: None,
                #[cfg(any(unix, windows))]
                client_host: None,
                selected_nodes_by_window: BTreeMap::new(),
                preview: None,
                updates_task: None,
                approvals_watch_task: None,
                approvals_prompt_subscriptions: Default::default(),
                codex_login_cancel: None,
                claude_login_cancel: None,
                grok_login_cancel: None,
                start_inflight: None,
                incompatible_client_store: None,
            }),
            client_lifecycle: Arc::new(nuclei::sync::Mutex::new(())),
            app_exit: Arc::new(crate::app_exit::AppExitState::default()),
            managed_server_lifecycle: nuclei::sync::Mutex::new(()),
            policy,
            managed_server: nuclei::sync::Mutex::new(ManagedServerState::default()),
            pending_oauth_credentials: Arc::default(),
            ux_watches: Default::default(),
            eval_http_client: Mutex::new(None),
            pack_services_recycle_state: Arc::new(std::sync::atomic::AtomicU8::new(
                PACK_SERVICE_RECYCLE_PENDING,
            )),
            pack_services_recycle_attempts: Arc::new(std::sync::atomic::AtomicU8::new(0)),
        }
    }

    pub(crate) fn eval_http_client(
        &self,
    ) -> Result<net::http::Client, crate::eval_client::EvalClientError> {
        let mut slot = self
            .eval_http_client
            .lock()
            .expect("eval http client lock poisoned");
        if let Some(client) = slot.as_ref() {
            return Ok(client.clone());
        }
        let client = crate::eval_client::build_http_client()?;
        *slot = Some(client.clone());
        Ok(client)
    }

    /// [`DesktopBridge::window_command_node`] under the bridge lock.
    pub(crate) fn window_command_node(
        &self,
        label: &str,
        explicit: Option<&str>,
    ) -> Option<String> {
        self.bridge
            .lock()
            .expect("desktop bridge lock poisoned")
            .window_command_node(label, explicit)
    }

    pub(crate) fn register_window(&self, label: &str) {
        let mut bridge = self.bridge.lock().expect("desktop bridge lock poisoned");
        bridge
            .selected_nodes_by_window
            .entry(label.to_owned())
            .or_default();
    }

    pub(crate) fn clear_plugin_approval_subscriptions(&self, label: &str) {
        self.bridge
            .lock()
            .expect("desktop bridge lock poisoned")
            .approvals_prompt_subscriptions
            .remove_window(label);
    }

    pub(crate) fn window_event(&self, label: &str, event: &tauri::WindowEvent) {
        if !matches!(event, tauri::WindowEvent::Destroyed) {
            return;
        }
        if label == crate::navigation::EXPLORER_WINDOW {
            *self
                .explorer_origin
                .lock()
                .expect("explorer origin lock poisoned") = None;
        }
        let mut bridge = self.bridge.lock().expect("desktop bridge lock poisoned");
        // Under the bridge lock, so a late watch command cannot register a
        // watch between this cancellation and the selection's removal.
        self.ux_watches.cancel_window(label);
        bridge.approvals_prompt_subscriptions.remove_window(label);
        for wait in [
            &bridge.codex_login_cancel,
            &bridge.claude_login_cancel,
            &bridge.grok_login_cancel,
        ]
        .into_iter()
        .flatten()
        {
            if wait.window == label {
                wait.cancel.cancel();
            }
        }
        bridge.selected_nodes_by_window.remove(label);
        bridge.retire_unselected_renderer();
    }
}

#[cfg(test)]
#[path = "state/window_selection_tests.rs"]
mod window_selection_tests;

pub fn spawn_client_update_task<R>(app: AppHandle<R>, core: Arc<ClientRuntime>) -> edge::Task<()>
where
    R: Runtime,
{
    crate::runtime_setup::desktop_edge().spawn(async move {
        let mut store_updates = core.store_updates();
        let mut sync_updates = core.runtime_connection_updates();

        loop {
            nuclei::select! {
                changed = store_updates.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    let notice = *store_updates.borrow_and_update();
                    let event = ClientUpdateEvent::store(notice, core.session_list_fingerprint());
                    let _ = app.emit("desktop://client-updated", event);
                }
                changed = sync_updates.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    let _ = app.emit("desktop://client-updated", ClientUpdateEvent::coarse("health"));
                }
            }
        }
    })
}

pub fn current_core(state: &DesktopAppState) -> Option<Arc<ClientRuntime>> {
    state
        .bridge
        .lock()
        .expect("desktop bridge lock poisoned")
        .core
        .clone()
}

pub fn resolve_policy(
    config: &BridgeConfig,
    app_data_dir: Option<PathBuf>,
) -> Result<ResolvedBridgePolicy, String> {
    let desktop_paths = match &config.home {
        HomePolicy::Default => DesktopPaths::platform_default().map_err(|e| e.to_string())?,
        HomePolicy::AppDataDir { subdirectory } => {
            let base = app_data_dir.ok_or_else(|| {
                "HomePolicy::AppDataDir requires the host app data directory".to_string()
            })?;
            DesktopPaths::from_root(base.join(subdirectory))
        }
        HomePolicy::FixedRoot(root) => DesktopPaths::from_root(root.clone()),
    };

    let node_home = match &config.bootstrap {
        BootstrapPolicy::PairedRemoteOnly => None,
        BootstrapPolicy::LocalRuntimeAllowed { node_home } => Some(match node_home {
            NodeHomePolicy::Default => {
                gents_observe::client_runtime::default_node_home().map_err(|e| e.to_string())?
            }
            NodeHomePolicy::Fixed(path) => path.clone(),
        }),
    };

    Ok(ResolvedBridgePolicy {
        desktop_paths,
        node_home,
        bootstrap: config.bootstrap.clone(),
        app_meta: config.app_meta.clone(),
        snapshot_grants: config.snapshot_grants,
        managed_server: config.managed_server,
        client_host: config.client_host,
        store_key_custody: config.store_key_custody,
        service_executable: config.service_executable.clone(),
        registry: config.registry.clone(),
    })
}

pub(crate) fn local_node(
    state: &DesktopAppState,
    node_did: &str,
) -> Result<
    (
        gents_service::state::StoredInitConfig,
        gents_store::config_client::GraphqlEndpoint,
    ),
    gents_store::client_error::BridgeError,
> {
    use gents_store::client_error::{BridgeError, BridgeErrorCode};

    let core =
        current_core(state).ok_or_else(|| BridgeError::untyped("desktop client is not running"))?;
    let unavailable = || {
        BridgeError::new(
            BridgeErrorCode::Unsupported,
            "Select a node on this computer to use its workspace.",
        )
    };
    let home = state.policy.node_home.as_deref().ok_or_else(unavailable)?;
    let endpoint = core
        .local_home_operator_endpoint(node_did, home)
        .map_err(|_| unavailable())?;
    let config = gents_service::home_state::read_init_config(home)
        .map_err(|_| unavailable())?
        .filter(|config| config.node_did.trim() == node_did)
        .ok_or_else(unavailable)?;
    Ok((config, endpoint))
}

pub fn snapshot_grants(state: &State<'_, DesktopAppState>) -> SnapshotGrants {
    state.policy.snapshot_grants
}
