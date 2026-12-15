use rapidhash::{HashMapExt, RapidHashMap};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use nuclei::sync::{Mutex, Notify};

use crate::native::prepare_managed_command;
use gents_session::exec::{spawn_managed_process, ManagedExecKind, SpawnManagedProcessRequest};
use gents_store::drop_cleanup::DropCleanup;

use super::client::LspClient;
use super::LspToolConfig;
use gents_documents::CatalogServer;

/// Language servers one session's Agent keeps running; the least recently used idle server is evicted beyond it. A host process and memory bound, not agent behaviour.
const MAX_PER_SESSION: usize = 4;
/// Language servers this process keeps running across sessions, with the same eviction. A host resource bound.
const MAX_GLOBAL: usize = 16;
const SWEEP_INTERVAL: Duration = Duration::from_secs(60);
pub(crate) const INIT_BACKOFF: Duration = Duration::from_secs(180);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PoolKey {
    pub session_id: String,
    pub agent_did: String,
    pub workspace_root: std::path::PathBuf,
    pub server_name: String,
    pub config_digest: String,
    /// Bounded servers must retain the runtime credential namespace under which
    /// they were launched, including when workspace consent is unconfigured.
    pub runtime_home: Option<std::path::PathBuf>,
    pub operator_guard_home: Option<std::path::PathBuf>,
}

impl PoolKey {
    fn validate_operator_guard(
        &self,
        call: &gents_loop::tool::ToolCallEnvelope,
    ) -> Result<(), String> {
        let runtime_home = crate::runtime_context::tool_runtime_context(call)
            .and_then(|context| context.runtime_home);
        if runtime_home != self.runtime_home {
            return Err("language-server runtime protection changed; retry the action".into());
        }
        let current = crate::plugin::approval::workspace::command_guard_home(
            crate::runtime_context::host(call).approval.as_ref(),
        )
        .map_err(|error| format!("{error:#}"))?;
        if current != self.operator_guard_home {
            return Err("language-server operator protection changed; retry the action".into());
        }
        if let Some(home) = &self.operator_guard_home {
            gents_documents::plugin_allowed::CommandProtection::capture(
                home,
                gents_session::workspace::sandbox::workspace_write_sandbox_enforced(),
            )
            .map_err(|error| format!("{error:#}"))?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntryState {
    Starting,
    Ready,
    Retiring,
}

enum ClientStartError {
    Admission(String),
    Initialization(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PoolServerState {
    Starting,
    Ready,
    Retiring,
    Failed(String),
}

struct PoolEntry {
    state: EntryState,
    leases: Arc<AtomicUsize>,
    last_used: Instant,
    idle_timeout: Duration,
    client: Option<Arc<LspClient>>,
    credential_snapshot: Option<Vec<std::path::PathBuf>>,
    ready: Arc<Notify>,
    start_error: Option<String>,
}

pub(crate) struct LspLease {
    client: Arc<LspClient>,
    leases: Arc<AtomicUsize>,
    slot: Arc<Mutex<PoolEntry>>,
    runtime: DropCleanup,
}

impl LspLease {
    pub fn client(&self) -> &LspClient {
        &self.client
    }
}

impl Drop for LspLease {
    fn drop(&mut self) {
        let prev = self.leases.fetch_sub(1, Ordering::SeqCst);
        if prev == 1 {
            let slot = self.slot.clone();
            self.runtime.spawn(complete_retirement_if_idle(slot));
        }
    }
}

struct StartingCleanup {
    pool: LspPool,
    key: PoolKey,
    slot: Arc<Mutex<PoolEntry>>,
    disarm: Arc<AtomicBool>,
    runtime: DropCleanup,
}

impl Drop for StartingCleanup {
    fn drop(&mut self) {
        if self.disarm.load(Ordering::SeqCst) {
            return;
        }
        let pool = self.pool.clone();
        let key = self.key.clone();
        let slot = self.slot.clone();
        self.runtime.spawn(async move {
            {
                let mut entry = slot.lock().await;
                if entry.state == EntryState::Starting {
                    entry.start_error = Some("language-server start cancelled".into());
                    entry.state = EntryState::Retiring;
                    entry.ready.notify_waiters();
                }
            }
            pool.inner.lock().await.remove(&key);
            pool.notify_inner_changed();
        });
    }
}

async fn retire_slot(
    slot: Arc<Mutex<PoolEntry>>,
    cancel: Option<&nuclei::sync::CancellationToken>,
) {
    let client = {
        let mut entry = slot.lock().await;
        entry.state = EntryState::Retiring;
        entry.ready.notify_waiters();
        if entry.leases.load(Ordering::SeqCst) == 0 {
            entry.client.take()
        } else {
            None
        }
    };
    if let Some(client) = client {
        client.shutdown_exit(cancel).await;
    }
}

async fn lru_idle_ready(
    map: &RapidHashMap<PoolKey, Arc<Mutex<PoolEntry>>>,
    pred: impl Fn(&PoolKey) -> bool,
) -> Option<PoolKey> {
    let mut victim: Option<(PoolKey, Instant)> = None;
    for (key, slot) in map.iter() {
        if !pred(key) {
            continue;
        }
        let entry = slot.lock().await;
        if entry.state == EntryState::Ready
            && entry.leases.load(Ordering::SeqCst) == 0
            && victim
                .as_ref()
                .is_none_or(|(_, used)| entry.last_used < *used)
        {
            victim = Some((key.clone(), entry.last_used));
        }
    }
    victim.map(|(key, _)| key)
}

async fn complete_retirement_if_idle(slot: Arc<Mutex<PoolEntry>>) {
    let client = {
        let mut entry = slot.lock().await;
        if entry.state == EntryState::Retiring && entry.leases.load(Ordering::SeqCst) == 0 {
            entry.client.take()
        } else {
            None
        }
    };
    if let Some(client) = client {
        client.shutdown_exit(None).await;
    }
}

#[derive(Clone)]
pub struct LspPool {
    inner: Arc<Mutex<RapidHashMap<PoolKey, Arc<Mutex<PoolEntry>>>>>,
    failed: Arc<Mutex<RapidHashMap<PoolKey, (String, Instant)>>>,
    sweep_started: Arc<AtomicBool>,
    edge: Option<edge::Edge>,
    #[cfg(test)]
    inner_changed: Arc<Notify>,
}

impl Default for LspPool {
    fn default() -> Self {
        Self {
            inner: Arc::new(Mutex::new(RapidHashMap::new())),
            failed: Arc::new(Mutex::new(RapidHashMap::new())),
            sweep_started: Arc::new(AtomicBool::new(false)),
            edge: None,
            #[cfg(test)]
            inner_changed: Arc::new(Notify::new()),
        }
    }
}

impl LspPool {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_edge(edge: edge::Edge) -> Self {
        Self {
            edge: Some(edge),
            ..Self::default()
        }
    }

    pub fn for_node(node: &defra_node::Node) -> Self {
        match gents_store::edge_runtime::node_edge(node) {
            Some(edge) => Self::with_edge(edge),
            None => Self::new(),
        }
    }

    fn drop_cleanup(&self) -> DropCleanup {
        match &self.edge {
            Some(edge) => DropCleanup::on(edge.clone()),
            None => DropCleanup::on_current_runtime(),
        }
    }

    fn notify_inner_changed(&self) {
        #[cfg(test)]
        self.inner_changed.notify_waiters();
    }

    /// Must be called from within the runtime the pool runs on.
    fn spawn_sweeper_once(&self) {
        if self.sweep_started.swap(true, Ordering::SeqCst) {
            return;
        }
        let pool = self.clone();
        let sweeper = async move {
            let mut interval = nuclei::time::interval(SWEEP_INTERVAL);
            interval.tick().await;
            loop {
                interval.tick().await;
                pool.sweep_idle().await;
            }
        };
        if let Some(edge) = &self.edge {
            drop(edge.spawn(sweeper));
        } else {
            nuclei::spawn(sweeper).detach();
        }
    }

    pub(crate) async fn sweep_idle(&self) {
        let now = Instant::now();
        let victims: Vec<PoolKey> = {
            let map = self.inner.lock().await;
            let mut keys = Vec::new();
            for (key, slot) in map.iter() {
                let entry = slot.lock().await;
                if entry.state == EntryState::Ready
                    && entry.leases.load(Ordering::SeqCst) == 0
                    && now.duration_since(entry.last_used) >= entry.idle_timeout
                {
                    keys.push(key.clone());
                }
            }
            keys
        };
        for key in victims {
            self.retire(&key, None).await;
        }
    }

    pub(crate) async fn get_ready(
        &self,
        call: &gents_loop::tool::ToolCallEnvelope,
        key: &PoolKey,
    ) -> Option<LspLease> {
        let cancel = crate::runtime_context::tool_runtime_context(call)
            .map(|runtime| runtime.cancellation_token);
        if super::artifact_scope_denied(call) {
            return None;
        }
        let map = self.inner.lock().await;
        let slot = map.get(key)?.clone();
        drop(map);
        let captured_credentials = slot.lock().await.credential_snapshot.clone();
        let current_credentials = if captured_credentials.is_some() {
            match crate::native::current_managed_command_credential_snapshot(call, true).await {
                Ok(snapshot) => snapshot,
                Err(_) => {
                    self.retire(key, cancel.as_ref()).await;
                    return None;
                }
            }
        } else {
            None
        };
        let mut entry = slot.lock().await;
        if entry.state != EntryState::Ready {
            return None;
        }
        let client = entry.client.clone()?;
        if !client.is_alive() {
            drop(entry);
            self.retire(key, cancel.as_ref()).await;
            return None;
        }
        key.validate_operator_guard(call).ok()?;
        if entry.credential_snapshot != current_credentials {
            drop(entry);
            self.retire(key, cancel.as_ref()).await;
            return None;
        }
        entry.leases.fetch_add(1, Ordering::SeqCst);
        entry.last_used = Instant::now();
        Some(LspLease {
            client,
            leases: entry.leases.clone(),
            slot: slot.clone(),
            runtime: self.drop_cleanup(),
        })
    }

    pub(crate) async fn get_or_start(
        &self,
        call: &gents_loop::tool::ToolCallEnvelope,
        key: PoolKey,
        server: &CatalogServer,
        config: &LspToolConfig,
    ) -> Result<LspLease, String> {
        let cancel = crate::runtime_context::tool_runtime_context(call)
            .map(|runtime| runtime.cancellation_token);
        if super::artifact_scope_denied(call) {
            return Err(super::ARTIFACT_SCOPE_DENIAL.into());
        }
        key.validate_operator_guard(call)?;
        let constraints = super::overlay_lsp_constraints(call, &config.constraints)
            .ok_or_else(|| super::READ_ONLY_DENIAL.to_owned())?;
        let protects_credentials = constraints.to_spawn_policy().mode.protects_credentials();
        let current_credentials =
            crate::native::current_managed_command_credential_snapshot(call, protects_credentials)
                .await?;
        self.spawn_sweeper_once();
        {
            let mut failed = self.failed.lock().await;
            if let Some((error, at)) = failed.get(&key) {
                if at.elapsed() < INIT_BACKOFF {
                    return Err(error.clone());
                }
                failed.remove(&key);
            }
        }

        let (slot, starter, evicted) = {
            let mut map = self.inner.lock().await;
            let mut evicted = Vec::new();
            let mut reusable = None;
            if let Some(existing) = map.get(&key).cloned() {
                let dead = {
                    let entry = existing.lock().await;
                    entry.state == EntryState::Ready
                        && (entry
                            .client
                            .as_ref()
                            .is_some_and(|client| !client.is_alive())
                            || entry.credential_snapshot != current_credentials)
                };
                if dead {
                    map.remove(&key);
                    evicted.push(existing);
                } else {
                    reusable = Some(existing);
                }
            }
            if let Some(existing) = reusable {
                (existing, false, evicted)
            } else {
                let Some(cap_victims) = self.take_eviction_victims(&mut map, &key).await else {
                    return Err("language-server client cap reached".into());
                };
                evicted.extend(cap_victims);
                let slot = Arc::new(Mutex::new(PoolEntry {
                    state: EntryState::Starting,
                    leases: Arc::new(AtomicUsize::new(0)),
                    last_used: Instant::now(),
                    idle_timeout: config.idle_timeout,
                    client: None,
                    credential_snapshot: None,
                    ready: Arc::new(Notify::new()),
                    start_error: None,
                }));
                map.insert(key.clone(), slot.clone());
                drop(map);
                self.notify_inner_changed();
                (slot, true, evicted)
            }
        };
        for victim in evicted {
            retire_slot(victim, cancel.as_ref()).await;
        }

        if !starter {
            loop {
                let mut entry = slot.lock().await;
                if entry.state == EntryState::Ready {
                    if let Some(client) = entry.client.clone() {
                        key.validate_operator_guard(call)?;
                        if entry.credential_snapshot != current_credentials {
                            drop(entry);
                            self.retire(&key, cancel.as_ref()).await;
                            return Err(
                                "language-server credential exclusions changed; retry the action"
                                    .into(),
                            );
                        }
                        entry.leases.fetch_add(1, Ordering::SeqCst);
                        entry.last_used = Instant::now();
                        return Ok(LspLease {
                            client,
                            leases: entry.leases.clone(),
                            slot: slot.clone(),
                            runtime: self.drop_cleanup(),
                        });
                    }
                }
                if let Some(error) = &entry.start_error {
                    return Err(error.clone());
                }
                if entry.state == EntryState::Retiring {
                    return Err("language-server client is retiring".into());
                }
                let ready = entry.ready.clone();
                let mut notified = std::pin::pin!(ready.notified());
                // `notify_waiters` does not retain a permit; register the
                // waiter before releasing the state lock so the starter
                // cannot publish Ready in the gap.
                notified.as_mut().enable();
                drop(entry);
                notified.await;
            }
        }

        let cleanup = StartingCleanup {
            pool: self.clone(),
            key: key.clone(),
            slot: slot.clone(),
            runtime: self.drop_cleanup(),
            disarm: Arc::new(AtomicBool::new(false)),
        };
        let started = self.start_client(call, &key, server, config).await;
        let credentials_current = match &started {
            Ok((_, credential_snapshot)) => {
                crate::native::current_managed_command_credential_snapshot(
                    call,
                    credential_snapshot.is_some(),
                )
                .await
                .is_ok_and(|current| current == *credential_snapshot)
            }
            Err(_) => false,
        };
        let mut entry = slot.lock().await;
        let started = match started {
            Ok((client, credential_snapshot)) => {
                match (key.validate_operator_guard(call), credentials_current) {
                    (Ok(()), true) => Ok((client, credential_snapshot)),
                    (guard_result, false) => {
                        let error = guard_result.err().unwrap_or_else(|| {
                            "language-server credential exclusions changed; retry the action".into()
                        });
                        drop(entry);
                        client.shutdown_exit(cancel.as_ref()).await;
                        entry = slot.lock().await;
                        Err(ClientStartError::Admission(error))
                    }
                    (Err(error), true) => {
                        drop(entry);
                        client.shutdown_exit(cancel.as_ref()).await;
                        entry = slot.lock().await;
                        Err(ClientStartError::Admission(error))
                    }
                }
            }
            Err(error) => Err(error),
        };
        match started {
            Ok((client, credential_snapshot)) => {
                let client = Arc::new(client);
                let leases = {
                    entry.client = Some(client.clone());
                    entry.credential_snapshot = credential_snapshot;
                    entry.state = EntryState::Ready;
                    entry.last_used = Instant::now();
                    entry.idle_timeout = config.idle_timeout;
                    entry.leases.fetch_add(1, Ordering::SeqCst);
                    entry.ready.notify_waiters();
                    entry.leases.clone()
                };
                drop(entry);
                cleanup.disarm.store(true, Ordering::SeqCst);
                Ok(LspLease {
                    client,
                    leases,
                    slot,
                    runtime: self.drop_cleanup(),
                })
            }
            Err(error) => {
                let cache_failure = matches!(error, ClientStartError::Initialization(_));
                let error = match error {
                    ClientStartError::Admission(error)
                    | ClientStartError::Initialization(error) => error,
                };
                entry.start_error = Some(error.clone());
                entry.state = EntryState::Retiring;
                entry.ready.notify_waiters();
                drop(entry);
                self.inner.lock().await.remove(&key);
                self.notify_inner_changed();
                cleanup.disarm.store(true, Ordering::SeqCst);
                if cache_failure {
                    self.failed
                        .lock()
                        .await
                        .insert(key, (error.clone(), Instant::now()));
                }
                Err(error)
            }
        }
    }

    async fn start_client(
        &self,
        call: &gents_loop::tool::ToolCallEnvelope,
        key: &PoolKey,
        server: &CatalogServer,
        config: &LspToolConfig,
    ) -> Result<(LspClient, Option<Vec<std::path::PathBuf>>), ClientStartError> {
        let cancel = crate::runtime_context::tool_runtime_context(call)
            .map(|runtime| runtime.cancellation_token);
        let workspace = key.workspace_root.clone();
        let constraints = super::overlay_lsp_constraints(call, &config.constraints)
            .ok_or_else(|| ClientStartError::Admission(super::READ_ONLY_DENIAL.into()))?;
        let command = prepare_managed_command(
            call,
            &workspace,
            &server.command,
            &server.args,
            &constraints,
        )
        .await
        .map_err(|err| ClientStartError::Admission(err.to_string()))?;
        if command.operator_guard_home != key.operator_guard_home {
            return Err(ClientStartError::Admission(
                "language-server operator protection changed; retry the action".into(),
            ));
        }
        tracing::debug!(server = %server.name, sandbox = command.sandbox, "starting language server");
        let mut full_argv = vec![command.program.to_string_lossy().into_owned()];
        full_argv.extend(command.args);
        let process = spawn_managed_process(SpawnManagedProcessRequest {
            argv: full_argv,
            cwd: workspace.clone(),
            environment: Some(command.environment),
            tool_name: Some("lsp".into()),
            kind: ManagedExecKind::PersistentService,
            linux_sandbox: command.linux_sandbox,
        })
        .await
        .map_err(ClientStartError::Initialization)?;
        let client = LspClient::start(
            process,
            server.name.clone(),
            server,
            workspace,
            self.drop_cleanup(),
        )
        .map_err(ClientStartError::Initialization)?;
        if let Err(error) = client.initialize(cancel.as_ref()).await {
            client.shutdown_exit(cancel.as_ref()).await;
            return Err(ClientStartError::Initialization(error));
        }
        client
            .wait_until_ready(server.workspace_ready_timings.as_ref(), cancel.as_ref())
            .await;
        Ok((client, command.credential_snapshot))
    }

    async fn take_eviction_victims(
        &self,
        map: &mut RapidHashMap<PoolKey, Arc<Mutex<PoolEntry>>>,
        incoming: &PoolKey,
    ) -> Option<Vec<Arc<Mutex<PoolEntry>>>> {
        let session_count = map
            .keys()
            .filter(|key| {
                key.session_id == incoming.session_id && key.agent_did == incoming.agent_did
            })
            .count();
        let mut victims = Vec::new();
        if session_count >= MAX_PER_SESSION {
            let victim = lru_idle_ready(map, |key| {
                key.session_id == incoming.session_id && key.agent_did == incoming.agent_did
            })
            .await?;
            victims.push(map.remove(&victim)?);
        }
        if map.len() >= MAX_GLOBAL {
            let victim = lru_idle_ready(map, |_| true).await?;
            victims.push(map.remove(&victim)?);
        }
        Some(victims)
    }

    pub async fn reload_snapshot(
        &self,
        session_id: &str,
        agent_did: &str,
        workspace: &std::path::Path,
        digest: &str,
        cancel: Option<&nuclei::sync::CancellationToken>,
    ) -> usize {
        let keys: Vec<PoolKey> = {
            let map = self.inner.lock().await;
            map.keys()
                .filter(|key| {
                    key.session_id == session_id
                        && key.agent_did == agent_did
                        && key.workspace_root == workspace
                        && key.config_digest == digest
                })
                .cloned()
                .collect()
        };
        let count = keys.len();
        for key in keys {
            self.retire(&key, cancel).await;
        }
        count
    }

    /// `cancel` is the cancellation of the call that retires the server, if any.
    pub async fn retire(&self, key: &PoolKey, cancel: Option<&nuclei::sync::CancellationToken>) {
        let slot = {
            let mut map = self.inner.lock().await;
            map.remove(key)
        };
        if let Some(slot) = slot {
            self.notify_inner_changed();
            retire_slot(slot, cancel).await;
        }
    }

    pub async fn close_session(&self, session_id: &str) {
        let keys: Vec<PoolKey> = {
            let map = self.inner.lock().await;
            map.keys()
                .filter(|key| key.session_id == session_id)
                .cloned()
                .collect()
        };
        for key in keys {
            self.retire(&key, None).await;
        }
        self.failed
            .lock()
            .await
            .retain(|key, _| key.session_id != session_id);
    }

    pub async fn shutdown(&self) {
        let keys: Vec<PoolKey> = {
            let map = self.inner.lock().await;
            map.keys().cloned().collect()
        };
        for key in keys {
            self.retire(&key, None).await;
        }
        self.failed.lock().await.clear();
    }

    pub async fn has_ready(
        &self,
        call: &gents_loop::tool::ToolCallEnvelope,
        key: &PoolKey,
    ) -> bool {
        let cancel = crate::runtime_context::tool_runtime_context(call)
            .map(|runtime| runtime.cancellation_token);
        if key.validate_operator_guard(call).is_err() {
            return false;
        }
        let map = self.inner.lock().await;
        let Some(slot) = map.get(key).cloned() else {
            return false;
        };
        drop(map);
        let captured_credentials = slot.lock().await.credential_snapshot.clone();
        let current_credentials = if captured_credentials.is_some() {
            match crate::native::current_managed_command_credential_snapshot(call, true).await {
                Ok(snapshot) => snapshot,
                Err(_) => {
                    self.retire(key, cancel.as_ref()).await;
                    return false;
                }
            }
        } else {
            None
        };
        {
            let entry = slot.lock().await;
            let candidate = entry.state == EntryState::Ready && entry.client.is_some();
            let ready = candidate && entry.credential_snapshot == current_credentials;
            let stale = candidate && !ready;
            drop(entry);
            if stale {
                self.retire(key, cancel.as_ref()).await;
            }
            ready
        }
    }

    pub async fn live_count(&self) -> usize {
        self.inner.lock().await.len()
    }

    pub(crate) async fn inspect_session(
        &self,
        call: &gents_loop::tool::ToolCallEnvelope,
        session_id: &str,
        agent_did: &str,
        workspace: &std::path::Path,
        digest: &str,
    ) -> Result<RapidHashMap<String, PoolServerState>, String> {
        let runtime_home = crate::runtime_context::tool_runtime_context(call)
            .and_then(|context| context.runtime_home);
        let operator_guard_home = crate::plugin::approval::workspace::command_guard_home(
            crate::runtime_context::host(call).approval.as_ref(),
        )
        .map_err(|error| format!("{error:#}"))?;
        let guard_error = operator_guard_home.as_ref().and_then(|home| {
            gents_documents::plugin_allowed::CommandProtection::capture(
                home,
                gents_session::workspace::sandbox::workspace_write_sandbox_enforced(),
            )
            .err()
            .map(|error| format!("{error:#}"))
        });
        let map = self.inner.lock().await;
        let mut states = RapidHashMap::new();
        for (key, slot) in map.iter() {
            if key.session_id == session_id
                && key.agent_did == agent_did
                && key.workspace_root == workspace
                && key.config_digest == digest
                && key.operator_guard_home == operator_guard_home
                && key.runtime_home == runtime_home
            {
                let entry = slot.lock().await;
                if let Some(error) = &guard_error {
                    states.insert(
                        key.server_name.clone(),
                        PoolServerState::Failed(error.clone()),
                    );
                    continue;
                }
                let state = match entry.state {
                    EntryState::Starting => PoolServerState::Starting,
                    EntryState::Ready
                        if entry
                            .client
                            .as_ref()
                            .is_some_and(|client| !client.is_alive()) =>
                    {
                        PoolServerState::Failed(
                            "language server exited; next action restarts it".into(),
                        )
                    }
                    EntryState::Ready => PoolServerState::Ready,
                    EntryState::Retiring => PoolServerState::Retiring,
                };
                states.insert(key.server_name.clone(), state);
            }
        }
        drop(map);
        let failed = self.failed.lock().await;
        for (key, (error, at)) in failed.iter() {
            if key.session_id == session_id
                && key.agent_did == agent_did
                && key.workspace_root == workspace
                && key.config_digest == digest
                && key.operator_guard_home == operator_guard_home
                && key.runtime_home == runtime_home
                && at.elapsed() < INIT_BACKOFF
            {
                states.insert(
                    key.server_name.clone(),
                    PoolServerState::Failed(error.clone()),
                );
            }
        }
        Ok(states)
    }

    #[cfg(test)]
    pub async fn expire_init_backoffs(&self) {
        let mut failed = self.failed.lock().await;
        for (_, at) in failed.values_mut() {
            *at = Instant::now()
                .checked_sub(INIT_BACKOFF + Duration::from_secs(1))
                .unwrap_or_else(Instant::now);
        }
    }

    #[cfg(test)]
    pub async fn force_last_used(&self, key: &PoolKey, used: Instant) {
        let map = self.inner.lock().await;
        if let Some(slot) = map.get(key) {
            slot.lock().await.last_used = used;
        }
    }

    #[cfg(test)]
    pub async fn force_idle_timeout(&self, key: &PoolKey, timeout: Duration) {
        let map = self.inner.lock().await;
        if let Some(slot) = map.get(key) {
            slot.lock().await.idle_timeout = timeout;
        }
    }

    #[cfg(test)]
    pub(crate) async fn wait_for_live_count(&self, expected: usize) {
        loop {
            let mut notified = std::pin::pin!(self.inner_changed.notified());
            notified.as_mut().enable();
            if self.live_count().await == expected {
                return;
            }
            notified.await;
        }
    }
}
