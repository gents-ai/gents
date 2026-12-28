use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use anyhow::{Context, Result};
use nuclei::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use nuclei::sync::{watch, CancellationToken};
use rapidhash::{HashMapExt, RapidHashMap, RapidHashSet};
use serde_json::Value;

use crate::service_lifecycle::{
    prepare_decision, publish_decision, reconcile_decision, retained_diagnostic_run_dirs,
    stale_run_dir_action, state_dir_disposition, CachedEntry, InstalledState, PrepareAction,
    PublishAction, ReconcileAction, RuntimePhase, StaleRunDirAction, StateDirDisposition,
};
use gents_pack::plugin::store::InstalledPlugin;
use gents_session::exec::{
    ownership::{HostRecord, HostRecordStore, ProcessIdentity, ProcessObservation},
    spawn_managed_process, ManagedExecKind, ManagedProcess, SpawnManagedProcessRequest,
};

const MAX_MANAGED_SERVICES: usize = 8;
const OWNER_LOCK_FILE_NAME: &str = ".owner.lock";
const PROCESS_RECORDS_DIR_NAME: &str = ".process-records";
const SERVICE_RECYCLE_DRAIN_GRACE: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct ServiceProcessRecord {
    run_dir_name: String,
    identity: ProcessIdentity,
}

impl HostRecord for ServiceProcessRecord {
    fn key(&self) -> &str {
        &self.run_dir_name
    }
}

fn service_process_store(root: &Path) -> HostRecordStore<ServiceProcessRecord> {
    HostRecordStore::Durable(root.join(PROCESS_RECORDS_DIR_NAME))
}

const BASELINE_SERVICE_ENV: &[&str] = &[
    "PATH",
    "HOME",
    "TMPDIR",
    "USER",
    "LANG",
    "LC_ALL",
    "XDG_CACHE_HOME",
    "XDG_DATA_HOME",
    "UV_CACHE_DIR",
    "UV_PYTHON_INSTALL_DIR",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
];

fn filter_service_environment<I>(
    access: &afterburner_core::manifold::EnvAccess,
    host_env: I,
) -> RapidHashMap<String, String>
where
    I: IntoIterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
{
    let allow: Option<&[String]> = match access {
        afterburner_core::manifold::EnvAccess::Full => None,
        afterburner_core::manifold::EnvAccess::AllowList(keys) => Some(keys.as_slice()),
        afterburner_core::manifold::EnvAccess::None => Some(&[]),
    };
    host_env
        .into_iter()
        .filter_map(|(key, value)| {
            let key_str = key.to_str()?;
            let permitted = match allow {
                None => true,
                Some(keys) => {
                    BASELINE_SERVICE_ENV.contains(&key_str)
                        || keys.iter().any(|allowed| allowed == key_str)
                }
            };
            if !permitted {
                return None;
            }
            Some((key_str.to_owned(), value.into_string().ok()?))
        })
        .collect()
}

fn service_environment(
    access: &afterburner_core::manifold::EnvAccess,
) -> RapidHashMap<String, String> {
    filter_service_environment(access, std::env::vars_os())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InvalidationReason {
    Recycle,
    Reconcile,
    Shutdown,
}

#[derive(Debug)]
struct ActiveCallTracker {
    active: watch::Sender<usize>,
}

impl Default for ActiveCallTracker {
    fn default() -> Self {
        let (active, _) = watch::channel(0);
        Self { active }
    }
}

impl ActiveCallTracker {
    fn acquire(
        self: &Arc<Self>,
        key: String,
        owner_pack: String,
        pack_digest: String,
        data: Value,
    ) -> ServiceLease {
        self.active.send_modify(|count| *count += 1);
        ServiceLease {
            key,
            owner_pack,
            pack_digest,
            data,
            tracker: Arc::clone(self),
        }
    }

    async fn wait_drained(&self, shutdown_cancel: &CancellationToken, grace: Duration) {
        let mut rx = self.active.subscribe();
        if *rx.borrow_and_update() == 0 {
            return;
        }
        nuclei::select! {
            biased;
            () = shutdown_cancel.cancelled() => {}
            _ = nuclei::time::timeout(grace, rx.wait_for(|count| *count == 0)) => {}
        }
    }
}

#[derive(Clone)]
struct ActiveAncestorLease {
    key: String,
    owner_pack: String,
    pack_digest: String,
    data: Value,
    tracker: Arc<ActiveCallTracker>,
}

/// Ancestor service leases propagated explicitly through `ToolCallEnvelope`
/// extensions across nested `tool_calls` so a nested call never deadlocks
/// waiting on its own ancestor's retirement drain.
#[derive(Clone, Default)]
pub(crate) struct ActiveServiceLeases {
    leases: Vec<ActiveAncestorLease>,
}

/// Generation-scoped lease held while a plugin invocation is actively using a
/// prepared pack-owned native service.
#[derive(Debug)]
pub struct ServiceLease {
    key: String,
    owner_pack: String,
    pack_digest: String,
    data: Value,
    tracker: Arc<ActiveCallTracker>,
}

impl ServiceLease {
    pub(crate) fn extend_envelope(
        &self,
        envelope: gents_loop::tool::ToolCallEnvelope,
    ) -> gents_loop::tool::ToolCallEnvelope {
        let mut active = envelope
            .extensions()
            .get::<ActiveServiceLeases>()
            .cloned()
            .unwrap_or_default();
        active.leases.push(ActiveAncestorLease {
            key: self.key.clone(),
            owner_pack: self.owner_pack.clone(),
            pack_digest: self.pack_digest.clone(),
            data: self.data.clone(),
            tracker: Arc::clone(&self.tracker),
        });
        envelope.with_extension(active)
    }
}

impl Drop for ServiceLease {
    fn drop(&mut self) {
        self.tracker
            .active
            .send_modify(|count| *count = count.saturating_sub(1));
    }
}

struct StartingSlot {
    owner_pack: String,
    plugin_coordinates: BTreeSet<String>,
    pack_digest: String,
    started_seq: u64,
    invalidated: Option<InvalidationReason>,
    cancel: CancellationToken,
    done: watch::Sender<bool>,
    state_dir: Option<PathBuf>,
}

struct RetiringSlot {
    key: String,
    owner_pack: String,
    plugin_coordinates: BTreeSet<String>,
    done: watch::Sender<bool>,
}

struct PendingCrash {
    owner_pack: String,
    pack_digest: String,
    started_seq: u64,
    plugin_coordinates: BTreeSet<String>,
    log_path: PathBuf,
}

struct PendingRetirement {
    id: u64,
    done_tx: watch::Sender<bool>,
    service: Service,
    already_exited: bool,
}

struct ServicesState {
    phase: RuntimePhase,
    seq: u64,
    next_retire_id: u64,
    entries: BTreeMap<String, Service>,
    starting: RapidHashMap<String, StartingSlot>,
    retiring: RapidHashMap<u64, RetiringSlot>,
    pending_crash_reports: RapidHashMap<String, PendingCrash>,
}

impl Default for ServicesState {
    fn default() -> Self {
        Self {
            phase: RuntimePhase::Active,
            seq: 0,
            next_retire_id: 0,
            entries: BTreeMap::new(),
            starting: RapidHashMap::new(),
            retiring: RapidHashMap::new(),
            pending_crash_reports: RapidHashMap::new(),
        }
    }
}

#[derive(Default)]
pub struct Services {
    state: Arc<StdMutex<ServicesState>>,
    shutdown_cancel: CancellationToken,
}

struct StartGuard {
    state: Arc<StdMutex<ServicesState>>,
    key: String,
    done: Option<watch::Sender<bool>>,
}

impl Drop for StartGuard {
    fn drop(&mut self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.starting.remove(&self.key);
        drop(state);
        if let Some(done) = self.done.take() {
            done.send_replace(true);
        }
    }
}

struct RetireGuard {
    state: Arc<StdMutex<ServicesState>>,
    id: u64,
    done: Option<watch::Sender<bool>>,
}

impl Drop for RetireGuard {
    fn drop(&mut self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.retiring.remove(&self.id);
        drop(state);
        if let Some(done) = self.done.take() {
            done.send_replace(true);
        }
    }
}

struct Service {
    process: Option<ManagedProcess>,
    data: Value,
    owner_pack: String,
    plugin_coordinates: BTreeSet<String>,
    pack_digest: String,
    started_seq: u64,
    state_dir: Option<PathBuf>,
    _owner_lock: Option<std::fs::File>,
    log_path: PathBuf,
    drains: Vec<nuclei::Task<()>>,
    active_calls: Arc<ActiveCallTracker>,
}

impl Drop for Service {
    fn drop(&mut self) {
        for task in &self.drains {
            task.abort();
        }
    }
}

fn service_cache_key(
    owner: &str,
    resolved_declaration: &gents_pack::pack::PluginService,
    env_grant: &afterburner_core::manifold::EnvAccess,
) -> Result<String> {
    let specification = gents_pack::plugin::store::content_digest_hex(&serde_json::to_vec(&(
        resolved_declaration,
        env_grant,
    ))?);
    Ok(format!("{owner}/{specification}"))
}

fn obsolete_keys(
    entries: &BTreeMap<String, Service>,
    owner: &str,
    digest: &str,
    plugin_coordinate: &str,
    key: &str,
) -> (Vec<String>, Vec<String>) {
    let mut retire_keys = Vec::new();
    let mut detach_keys = Vec::new();
    for (existing_key, service) in entries {
        if service.owner_pack == owner && service.pack_digest != digest {
            retire_keys.push(existing_key.clone());
            continue;
        }
        if existing_key.as_str() != key && service.plugin_coordinates.contains(plugin_coordinate) {
            if service.plugin_coordinates.len() <= 1 {
                retire_keys.push(existing_key.clone());
            } else {
                detach_keys.push(existing_key.clone());
            }
        }
    }
    (retire_keys, detach_keys)
}

fn detach_plugin_coordinate(
    entries: &mut BTreeMap<String, Service>,
    keys: &[String],
    plugin_coordinate: &str,
) {
    for key in keys {
        if let Some(service) = entries.get_mut(key) {
            service.plugin_coordinates.remove(plugin_coordinate);
        }
    }
}

fn observe_cached_entry(
    entries: &mut BTreeMap<String, Service>,
    pending_crash_reports: &RapidHashMap<String, PendingCrash>,
    key: &str,
    digest: &str,
) -> Result<(CachedEntry, bool)> {
    if let Some(service) = entries.get_mut(key) {
        let spec_matches = service.pack_digest == digest;
        let exited = service
            .process
            .as_mut()
            .map(ManagedProcess::has_exited)
            .transpose()?
            .unwrap_or(true);
        let cached = if exited {
            CachedEntry::Exited
        } else {
            CachedEntry::Live
        };
        return Ok((cached, spec_matches));
    }
    if let Some(crash) = pending_crash_reports.get(key) {
        return Ok((CachedEntry::Exited, crash.pack_digest == digest));
    }
    Ok((CachedEntry::Absent, false))
}

fn drain_to_retiring(
    state: &mut ServicesState,
    keys: &[String],
    record_crashes: bool,
) -> Vec<PendingRetirement> {
    let mut pending = Vec::with_capacity(keys.len());
    for key in keys {
        let Some(mut service) = state.entries.remove(key) else {
            continue;
        };
        let already_exited = service
            .process
            .as_mut()
            .and_then(|process| process.has_exited().ok())
            .unwrap_or(false);
        if record_crashes && already_exited {
            state.pending_crash_reports.insert(
                key.clone(),
                PendingCrash {
                    owner_pack: service.owner_pack.clone(),
                    pack_digest: service.pack_digest.clone(),
                    started_seq: service.started_seq,
                    plugin_coordinates: service.plugin_coordinates.clone(),
                    log_path: service.log_path.clone(),
                },
            );
        }
        state.next_retire_id = state.next_retire_id.saturating_add(1);
        let id = state.next_retire_id;
        let (done_tx, _) = watch::channel(false);
        state.retiring.insert(
            id,
            RetiringSlot {
                key: key.clone(),
                owner_pack: service.owner_pack.clone(),
                plugin_coordinates: service.plugin_coordinates.clone(),
                done: done_tx.clone(),
            },
        );
        pending.push(PendingRetirement {
            id,
            done_tx,
            service,
            already_exited,
        });
    }
    pending
}

async fn remove_dir_clean(dir: PathBuf) {
    let _ = nuclei::task::spawn_blocking(move || {
        if let Err(error) = std::fs::remove_dir_all(&dir) {
            if error.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(path = %dir.display(), %error, "failed removing retired plugin service run directory");
            }
        }
    })
    .join()
    .await;
}

async fn verify_service_archive(
    home: &Path,
    digest: &str,
    declaration: &gents_pack::pack::PackPlugin,
) -> Result<gents_pack::pack::archive::PackArchive> {
    let home_verify = home.to_path_buf();
    let digest_verify = digest.to_owned();
    let decl_verify = declaration.clone();
    nuclei::task::spawn_blocking(move || -> Result<gents_pack::pack::archive::PackArchive> {
        let archive = gents_pack::pack::store::PackStore::new(&home_verify).open(&digest_verify)?;
        anyhow::ensure!(
            archive
                .manifest()
                .metadata
                .plugins
                .iter()
                .any(|plugin| plugin == &decl_verify),
            "installed service declaration does not match its owner pack; reinstall the pack"
        );
        Ok(archive)
    })
    .join()
    .await
    .map_err(|error| anyhow::anyhow!("opening plugin service archive task failed: {error}"))?
}

async fn revalidate_published_record(
    pin: &gents_pack::plugin::store::StoreReadPin,
    record: &InstalledPlugin,
    expected_key: &str,
) -> Result<()> {
    let pin = pin.clone();
    let namespace = record.namespace.clone();
    let name = record.name.clone();
    let expected_digest = record.digest.clone();
    let expected_pack_digest = record.owner_pack_digest.clone();
    let expected_key = expected_key.to_owned();
    nuclei::task::spawn_blocking(move || -> Result<()> {
        let (current, _guard) =
            gents_pack::plugin::store::read_pinned_record(&pin, &namespace, &name)
                .map_err(|error| {
                    anyhow::anyhow!(
                        "plugin {namespace}/{name} is unavailable while preparing its service: {error}"
                    )
                })?;
        let Some(declaration) = &current.declaration.service else {
            anyhow::bail!(
                "plugin {namespace}/{name} no longer declares a service while starting; retry"
            );
        };
        let Some(owner) = current.owner_pack_coordinate.as_deref() else {
            anyhow::bail!(
                "plugin {namespace}/{name} lost owner pack provenance while starting; retry"
            );
        };
        let resolved_argv = gents_pack::plugin::authority::resolve_service_argv(
            declaration,
            &current.install_variables,
        )?;
        let resolved_declaration = gents_pack::pack::PluginService {
            argv: resolved_argv,
            ..declaration.clone()
        };
        let current_key =
            service_cache_key(owner, &resolved_declaration, &current.ceiling().env)?;
        anyhow::ensure!(
            current.digest == expected_digest
                && current.owner_pack_digest == expected_pack_digest
                && current.ceiling().child_process
                && current_key == expected_key,
            "plugin {namespace}/{name} changed or was revoked while preparing its service; the tool request was not sent — retry"
        );
        Ok(())
    })
    .join()
    .await
    .map_err(|error| anyhow::anyhow!("revalidating plugin service installation failed: {error}"))?
}

struct MaterializedStart<'a> {
    home: &'a Path,
    archive: gents_pack::pack::archive::PackArchive,
    record: &'a InstalledPlugin,
    store_pin: Option<&'a gents_pack::plugin::store::StoreReadPin>,
    declaration: &'a gents_pack::pack::PluginService,
    key: &'a str,
    owner: &'a str,
    plugin_coordinate: &'a str,
    digest: &'a str,
    started_seq: u64,
    shutdown_cancel: &'a CancellationToken,
    slot_cancel: &'a CancellationToken,
    state: &'a Arc<StdMutex<ServicesState>>,
}

async fn spawn_materialized(params: MaterializedStart<'_>) -> Result<Service> {
    let home_owned = params.home.to_path_buf();
    let archive = params.archive;
    let state_for_staging = Arc::clone(params.state);
    let key_for_staging = params.key.to_owned();
    let (state, pack, owner_lock) =
        nuclei::task::spawn_blocking(move || -> Result<(PathBuf, PathBuf, std::fs::File)> {
            let root = home_owned.join(gents_store::local::home::PLUGIN_SERVICES_DIR_NAME);
            std::fs::create_dir_all(&root)?;
            let staging = tempfile::Builder::new()
                .prefix(".staging-")
                .tempdir_in(&root)?
                .keep();
            let lock_file = std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(false)
                .open(staging.join(OWNER_LOCK_FILE_NAME))?;
            lock_file
                .try_lock()
                .context("locking new plugin service run directory")?;
            {
                let mut locked = state_for_staging.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(slot) = locked.starting.get_mut(&key_for_staging) {
                    slot.state_dir = Some(staging.clone());
                }
            }
            let staging_pack = staging.join("pack");
            if let Err(error) = gents_pack::pack::materialize::materialize(&archive, &staging_pack)
            {
                let _ = lock_file.unlock();
                drop(lock_file);
                let _ = std::fs::remove_dir_all(&staging);
                return Err(error);
            }
            let suffix = staging
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(|name| name.strip_prefix(".staging-"))
                .context("unexpected staging directory name")?;
            let published = root.join(format!("run-{suffix}"));
            if let Err(error) = std::fs::rename(&staging, &published) {
                let _ = lock_file.unlock();
                drop(lock_file);
                let _ = std::fs::remove_dir_all(&staging);
                return Err(error).context("publishing plugin service run directory");
            }
            let pack = published.join("pack");
            Ok((published, pack, lock_file))
        })
        .join()
        .await
        .map_err(|error| anyhow::anyhow!("materializing plugin service task failed: {error}"))??;
    {
        let mut locked = params.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(slot) = locked.starting.get_mut(params.key) {
            slot.state_dir = Some(state.clone());
        }
    }
    if params.shutdown_cancel.is_cancelled() || params.slot_cancel.is_cancelled() {
        let _ = owner_lock.unlock();
        drop(owner_lock);
        remove_dir_clean(state).await;
        anyhow::bail!(
            "managed plugin service startup cancelled before launch; the tool request was not sent to the service"
        );
    }
    if let Some(pin) = params.store_pin {
        if let Err(error) = revalidate_published_record(pin, params.record, params.key).await {
            let _ = owner_lock.unlock();
            drop(owner_lock);
            remove_dir_clean(state).await;
            return Err(error);
        }
    }
    let pack_str = pack.to_string_lossy();
    let state_str = state.to_string_lossy();
    let argv = gents_pack::plugin::authority::resolve_service_argv_with_paths(
        params.declaration,
        &params.record.install_variables,
        Some(&pack_str),
        Some(&state_str),
    )?;
    let env = service_environment(&params.record.ceiling().env);
    match Service::start_with_launch(ServiceLaunch {
        argv,
        environment: env,
        state: &state,
        owned_state_dir: Some(state.clone()),
        owner_lock: Some(owner_lock),
        name: params.key,
        owner_pack: params.owner,
        plugin_coordinate: params.plugin_coordinate,
        digest: params.digest,
        started_seq: params.started_seq,
        timeout: params.declaration.startup_timeout_secs,
        shutdown_cancel: Some(params.shutdown_cancel),
        slot_cancel: Some(params.slot_cancel),
    })
    .await
    {
        Ok(service) => Ok(service),
        Err(LaunchError::Cancelled) => anyhow::bail!(
            "managed plugin service startup cancelled during readiness; the tool request was not sent to the service"
        ),
        Err(LaunchError::Failed(error)) => Err(error).with_context(|| {
            format!(
                "starting plugin service {}; state retained at {}. The tool request was not sent to the service",
                params.key,
                state.display()
            )
        }),
    }
}

enum LaunchError {
    Cancelled,
    Failed(anyhow::Error),
}

enum WaitOutcome {
    Ready,
    ShuttingDown,
    CallerCancelled,
    CallerTimedOut,
}

enum SlotPlan {
    Wait(watch::Receiver<bool>),
    Reuse {
        data: Value,
        lease: ServiceLease,
        obsolete: Vec<PendingRetirement>,
    },
    RejectReentrantRetirement,
    ReportExited {
        log_path: PathBuf,
        retiring: Vec<PendingRetirement>,
    },
    NeedsArchive,
    RejectShuttingDown,
    RejectCapacity,
    Start {
        started_seq: u64,
        slot_cancel: CancellationToken,
        done_tx: watch::Sender<bool>,
        obsolete: Vec<PendingRetirement>,
    },
}

fn shutdown_unavailable(optional: bool, input: &mut serde_json::Map<String, Value>) -> Result<()> {
    optional_start(
        Err(anyhow::anyhow!(
            "runtime is shutting down; managed plugin service is unavailable"
        )),
        optional,
        input,
    )
    .map(|_| ())
}

fn build_desired_index(
    installed: &[InstalledPlugin],
) -> RapidHashMap<String, (String, String, bool)> {
    let mut desired = RapidHashMap::new();
    for record in installed {
        let Some(declaration) = &record.declaration.service else {
            continue;
        };
        let (Some(owner), Some(digest)) = (
            record.owner_pack_coordinate.as_deref(),
            record.owner_pack_digest.as_deref(),
        ) else {
            continue;
        };
        let Ok(resolved_argv) = gents_pack::plugin::authority::resolve_service_argv(
            declaration,
            &record.install_variables,
        ) else {
            continue;
        };
        let resolved_declaration = gents_pack::pack::PluginService {
            argv: resolved_argv,
            ..declaration.clone()
        };
        let Ok(key) = service_cache_key(owner, &resolved_declaration, &record.ceiling().env) else {
            continue;
        };
        let coord = format!("{}/{}", record.namespace, record.name);
        desired.insert(
            coord,
            (digest.to_owned(), key, record.ceiling().child_process),
        );
    }
    desired
}

fn classify_installed(
    desired: &RapidHashMap<String, (String, String, bool)>,
    plugin_coordinates: &BTreeSet<String>,
    pack_digest: &str,
    key: &str,
) -> InstalledState {
    let mut worst = InstalledState::Missing;
    for coord in plugin_coordinates {
        let state = match desired.get(coord) {
            None => InstalledState::Missing,
            Some((_, _, false)) => InstalledState::Unauthorized,
            Some((digest, expected_key, true)) if digest != pack_digest || expected_key != key => {
                InstalledState::Changed
            }
            Some((_, _, true)) => return InstalledState::Current,
        };
        worst = state;
    }
    worst
}

impl Services {
    fn lock_state(&self) -> std::sync::MutexGuard<'_, ServicesState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn has_tracked(&self) -> bool {
        let state = self.lock_state();
        !state.entries.is_empty()
            || !state.starting.is_empty()
            || !state.retiring.is_empty()
            || !state.pending_crash_reports.is_empty()
    }

    pub fn current_seq(&self) -> u64 {
        self.lock_state().seq
    }

    async fn retire_registered(
        &self,
        pending: Vec<PendingRetirement>,
        clean: bool,
        drain_leases: bool,
    ) {
        if pending.is_empty() {
            return;
        }
        let mut waiters = Vec::with_capacity(pending.len());
        for item in pending {
            waiters.push(item.done_tx.subscribe());
            let state = Arc::clone(&self.state);
            let shutdown_cancel = self.shutdown_cancel.clone();
            let PendingRetirement {
                id,
                done_tx,
                mut service,
                already_exited,
            } = item;
            nuclei::spawn(async move {
                let _guard = RetireGuard {
                    state,
                    id,
                    done: Some(done_tx),
                };
                if drain_leases && !already_exited {
                    service
                        .active_calls
                        .wait_drained(&shutdown_cancel, SERVICE_RECYCLE_DRAIN_GRACE)
                        .await;
                }
                service.retire(clean && !already_exited).await;
            })
            .detach();
        }
        for mut rx in waiters {
            let _ = rx.wait_for(|done| *done).await;
        }
    }

    fn plan_slot(
        &self,
        owner: &str,
        digest: &str,
        plugin_coordinate: &str,
        key: &str,
        ancestor_leases: Option<&ActiveServiceLeases>,
        reserve_on_start: bool,
    ) -> Result<SlotPlan> {
        let mut state_guard = self.lock_state();
        let state = &mut *state_guard;
        if let Some(in_flight) = state.starting.get_mut(key) {
            in_flight
                .plugin_coordinates
                .insert(plugin_coordinate.to_owned());
            return Ok(SlotPlan::Wait(in_flight.done.subscribe()));
        }
        if let Some(competing) = state
            .starting
            .values()
            .find(|slot| slot.owner_pack == owner && slot.pack_digest != digest)
        {
            return Ok(SlotPlan::Wait(competing.done.subscribe()));
        }
        if let Some(retiring) = state
            .retiring
            .values()
            .find(|slot| slot.key == key || slot.owner_pack == owner)
        {
            if let Some(leases) = ancestor_leases {
                if state.retiring.values().any(|slot| slot.key == key) {
                    if let Some(ancestor) = leases
                        .leases
                        .iter()
                        .find(|lease| lease.key == key && lease.pack_digest == digest)
                    {
                        if state.phase == RuntimePhase::ShuttingDown {
                            return Ok(SlotPlan::RejectShuttingDown);
                        }
                        let lease = ancestor.tracker.acquire(
                            ancestor.key.clone(),
                            ancestor.owner_pack.clone(),
                            ancestor.pack_digest.clone(),
                            ancestor.data.clone(),
                        );
                        return Ok(SlotPlan::Reuse {
                            data: ancestor.data.clone(),
                            lease,
                            obsolete: Vec::new(),
                        });
                    }
                }
                if leases.leases.iter().any(|lease| lease.owner_pack == owner) {
                    return Ok(SlotPlan::RejectReentrantRetirement);
                }
            }
            return Ok(SlotPlan::Wait(retiring.done.subscribe()));
        }
        let (obsolete, detach_shared) =
            obsolete_keys(&state.entries, owner, digest, plugin_coordinate, key);
        let (cached, spec_matches) = observe_cached_entry(
            &mut state.entries,
            &state.pending_crash_reports,
            key,
            digest,
        )?;
        let has_capacity = state.entries.len().saturating_sub(obsolete.len())
            + state.starting.len()
            + state.retiring.len()
            < MAX_MANAGED_SERVICES;
        match prepare_decision(state.phase, cached, spec_matches, has_capacity) {
            PrepareAction::RejectShuttingDown => Ok(SlotPlan::RejectShuttingDown),
            PrepareAction::Reuse => {
                detach_plugin_coordinate(&mut state.entries, &detach_shared, plugin_coordinate);
                let service = state.entries.get_mut(key).expect("checked present");
                service
                    .plugin_coordinates
                    .insert(plugin_coordinate.to_owned());
                let data = service.data.clone();
                let lease = service.active_calls.acquire(
                    key.to_owned(),
                    service.owner_pack.clone(),
                    service.pack_digest.clone(),
                    data.clone(),
                );
                let retired = drain_to_retiring(state, &obsolete, false);
                Ok(SlotPlan::Reuse {
                    data,
                    lease,
                    obsolete: retired,
                })
            }
            PrepareAction::ReportExited => {
                if let Some(service) = state.entries.get(key) {
                    let log_path = service.log_path.clone();
                    let retiring = drain_to_retiring(state, &[key.to_owned()], true);
                    Ok(SlotPlan::ReportExited { log_path, retiring })
                } else {
                    let crash = state
                        .pending_crash_reports
                        .get(key)
                        .expect("pending crash checked present");
                    Ok(SlotPlan::ReportExited {
                        log_path: crash.log_path.clone(),
                        retiring: Vec::new(),
                    })
                }
            }
            PrepareAction::RejectCapacity if reserve_on_start => Ok(SlotPlan::RejectCapacity),
            PrepareAction::Start if reserve_on_start => {
                detach_plugin_coordinate(&mut state.entries, &detach_shared, plugin_coordinate);
                state.seq = state.seq.saturating_add(1);
                let started_seq = state.seq;
                let (done_tx, _) = watch::channel(false);
                let slot_cancel = CancellationToken::new();
                state.pending_crash_reports.retain(|crash_key, crash| {
                    if crash_key == key
                        || (crash.owner_pack == owner && crash.pack_digest != digest)
                    {
                        return false;
                    }
                    if crash.plugin_coordinates.contains(plugin_coordinate) {
                        crash.plugin_coordinates.remove(plugin_coordinate);
                        if crash.plugin_coordinates.is_empty() {
                            return false;
                        }
                    }
                    true
                });
                state.starting.insert(
                    key.to_owned(),
                    StartingSlot {
                        owner_pack: owner.to_owned(),
                        plugin_coordinates: BTreeSet::from([plugin_coordinate.to_owned()]),
                        pack_digest: digest.to_owned(),
                        started_seq,
                        invalidated: None,
                        cancel: slot_cancel.clone(),
                        done: done_tx.clone(),
                        state_dir: None,
                    },
                );
                let retired = drain_to_retiring(state, &obsolete, false);
                Ok(SlotPlan::Start {
                    started_seq,
                    slot_cancel,
                    done_tx,
                    obsolete: retired,
                })
            }
            PrepareAction::Start | PrepareAction::RejectCapacity => Ok(SlotPlan::NeedsArchive),
        }
    }

    async fn await_in_flight(
        &self,
        mut rx: watch::Receiver<bool>,
        call_cancel: Option<&CancellationToken>,
        call_deadline: Option<chrono::DateTime<chrono::Utc>>,
    ) -> WaitOutcome {
        let caller_cancel_fut = async {
            match call_cancel {
                Some(token) => token.cancelled().await,
                None => std::future::pending().await,
            }
        };
        let deadline_fut = async {
            match call_deadline {
                Some(deadline) => {
                    let remaining = (deadline - chrono::Utc::now())
                        .to_std()
                        .unwrap_or(Duration::ZERO);
                    let _ = nuclei::time::timeout(remaining, std::future::pending::<()>()).await;
                }
                None => std::future::pending::<()>().await,
            }
        };
        nuclei::select! {
            biased;
            () = self.shutdown_cancel.cancelled() => WaitOutcome::ShuttingDown,
            () = caller_cancel_fut => WaitOutcome::CallerCancelled,
            () = deadline_fut => WaitOutcome::CallerTimedOut,
            _ = rx.wait_for(|done| *done) => WaitOutcome::Ready,
        }
    }

    async fn finish_exited(
        &self,
        home: &Path,
        key: &str,
        log_path: PathBuf,
        retiring: Vec<PendingRetirement>,
        optional: bool,
        input: &mut serde_json::Map<String, Value>,
    ) -> Result<Option<ServiceLease>> {
        self.retire_registered(retiring, false, false).await;
        self.lock_state().pending_crash_reports.remove(key);
        self.prune_diagnostic_run_dirs(home).await;
        let error = anyhow::anyhow!(
            "plugin service exited; inspect {} and retry or restart the runtime. Previous actions may have executed; do not replay writes blindly",
            log_path.display()
        );
        optional_start(Err(error), optional, input).map(|_| None)
    }

    async fn start_and_publish(
        &self,
        params: MaterializedStart<'_>,
        done_tx: watch::Sender<bool>,
        obsolete: Vec<PendingRetirement>,
        input: &mut serde_json::Map<String, Value>,
    ) -> Result<StartOutcome> {
        let optional = params.declaration.optional;
        let home = params.home.to_path_buf();
        let key = params.key.to_owned();
        let guard = StartGuard {
            state: Arc::clone(&self.state),
            key: key.clone(),
            done: Some(done_tx),
        };
        self.retire_registered(obsolete, true, false).await;
        let started = spawn_materialized(params).await;
        let service = match started {
            Ok(service) => service,
            Err(error) => {
                let reason = {
                    let state = self.lock_state();
                    if state.phase == RuntimePhase::ShuttingDown {
                        Some(InvalidationReason::Shutdown)
                    } else {
                        state.starting.get(&key).and_then(|slot| slot.invalidated)
                    }
                };
                drop(guard);
                self.prune_diagnostic_run_dirs(&home).await;
                return match reason {
                    Some(InvalidationReason::Recycle) => Ok(StartOutcome::RetryAfterRecycle),
                    Some(InvalidationReason::Shutdown) => {
                        shutdown_unavailable(optional, input).map(|_| StartOutcome::Ready(None))
                    }
                    _ => optional_start(Err(error), optional, input)
                        .map(|_| StartOutcome::Ready(None)),
                };
            }
        };
        let published = {
            let mut state_guard = self.lock_state();
            let state = &mut *state_guard;
            let invalidation = state.starting.get(&key).and_then(|slot| slot.invalidated);
            let reservation_valid = state.starting.contains_key(&key) && invalidation.is_none();
            match publish_decision(state.phase, reservation_valid) {
                PublishAction::Publish => {
                    let data = service.data.clone();
                    let lease = service.active_calls.acquire(
                        key.clone(),
                        service.owner_pack.clone(),
                        service.pack_digest.clone(),
                        data.clone(),
                    );
                    state.entries.insert(key, service);
                    Ok((data, lease))
                }
                PublishAction::DiscardAndTerminate => {
                    let reason = if state.phase == RuntimePhase::ShuttingDown {
                        InvalidationReason::Shutdown
                    } else {
                        invalidation.unwrap_or(InvalidationReason::Reconcile)
                    };
                    Err((service, reason))
                }
            }
        };
        match published {
            Ok((data, lease)) => {
                drop(guard);
                input.insert("service".into(), data);
                Ok(StartOutcome::Ready(Some(lease)))
            }
            Err((mut discarded, reason)) => {
                discarded.retire(true).await;
                drop(guard);
                match reason {
                    InvalidationReason::Recycle => Ok(StartOutcome::RetryAfterRecycle),
                    InvalidationReason::Shutdown => {
                        shutdown_unavailable(optional, input).map(|_| StartOutcome::Ready(None))
                    }
                    InvalidationReason::Reconcile => optional_start(
                        Err(anyhow::anyhow!(
                            "plugin service installation changed or was revoked during startup; the tool request was not sent to the service — retry"
                        )),
                        optional,
                        input,
                    )
                    .map(|_| StartOutcome::Ready(None)),
                }
            }
        }
    }

    #[cfg(test)]
    pub async fn prepare(
        &self,
        home: &Path,
        record: &InstalledPlugin,
        input: &mut Value,
    ) -> Result<Option<ServiceLease>> {
        self.prepare_checked(home, record, None, None, input).await
    }

    pub async fn prepare_checked(
        &self,
        home: &Path,
        record: &InstalledPlugin,
        store_pin: Option<&gents_pack::plugin::store::StoreReadPin>,
        context: Option<&gents_loop::tool::ToolCallEnvelope>,
        input: &mut Value,
    ) -> Result<Option<ServiceLease>> {
        let Some(declaration) = &record.declaration.service else {
            return Ok(None);
        };
        let input = input
            .as_object_mut()
            .context("managed service requires an object input")?;
        input.remove("service");
        if (!declaration.skip_when.is_empty()
            && declaration
                .skip_when
                .iter()
                .all(|(key, value)| input.get(key) == Some(value)))
            || record.declaration.bind_dir.as_ref().is_some_and(|binding| {
                input
                    .get(&binding.input_field)
                    .is_some_and(|v| !v.is_null())
            })
        {
            return Ok(None);
        }
        anyhow::ensure!(
            record.ceiling().child_process,
            "plugin service is not authorized; reinstall with --grant-authority"
        );
        let digest = record
            .owner_pack_digest
            .as_deref()
            .context("managed service requires an installed owner pack; install the .pack")?;
        let owner = record
            .owner_pack_coordinate
            .as_deref()
            .context("managed service requires an owner pack coordinate")?;
        let resolved_argv = gents_pack::plugin::authority::resolve_service_argv(
            declaration,
            &record.install_variables,
        )?;
        let resolved_declaration = gents_pack::pack::PluginService {
            argv: resolved_argv,
            ..declaration.clone()
        };
        let plugin_coordinate = format!("{}/{}", record.namespace, record.name);
        let key = service_cache_key(owner, &resolved_declaration, &record.ceiling().env)?;
        let call_runtime = context.and_then(gents_loop::tool::ToolCallEnvelope::runtime);
        let call_cancel = call_runtime
            .as_ref()
            .map(|runtime| runtime.cancellation_token.clone());
        let call_deadline = call_runtime.and_then(|runtime| runtime.deadline_at);
        let ancestor_leases = context.and_then(|ctx| ctx.extensions().get::<ActiveServiceLeases>());
        let mut recycle_retries = 0u8;

        loop {
            match self.plan_slot(
                owner,
                digest,
                &plugin_coordinate,
                &key,
                ancestor_leases,
                false,
            )? {
                SlotPlan::Wait(rx) => {
                    match self
                        .await_in_flight(rx, call_cancel.as_ref(), call_deadline)
                        .await
                    {
                        WaitOutcome::Ready => continue,
                        WaitOutcome::ShuttingDown => {
                            return shutdown_unavailable(declaration.optional, input).map(|_| None);
                        }
                        WaitOutcome::CallerCancelled => {
                            anyhow::bail!(
                                "tool call cancelled while waiting for managed plugin service; the tool request was not sent to the service"
                            );
                        }
                        WaitOutcome::CallerTimedOut => {
                            anyhow::bail!(
                                "tool call timed out while waiting for managed plugin service; the tool request was not sent to the service"
                            );
                        }
                    }
                }
                SlotPlan::RejectShuttingDown => {
                    return shutdown_unavailable(declaration.optional, input).map(|_| None);
                }
                SlotPlan::RejectReentrantRetirement => {
                    return optional_start(
                        Err(anyhow::anyhow!(
                            "managed plugin service is retiring while an outer call holds an active lease on the same pack; retry after the outer call completes"
                        )),
                        declaration.optional,
                        input,
                    )
                    .map(|_| None);
                }
                SlotPlan::Reuse {
                    data,
                    lease,
                    obsolete,
                } => {
                    self.retire_registered(obsolete, true, false).await;
                    input.insert("service".into(), data);
                    return Ok(Some(lease));
                }
                SlotPlan::ReportExited { log_path, retiring } => {
                    return self
                        .finish_exited(home, &key, log_path, retiring, declaration.optional, input)
                        .await;
                }
                SlotPlan::NeedsArchive => {}
                SlotPlan::RejectCapacity | SlotPlan::Start { .. } => unreachable!(),
            }

            let archive = verify_service_archive(home, digest, &record.declaration).await?;
            if let Some(pin) = store_pin {
                revalidate_published_record(pin, record, &key).await?;
            }
            match self.plan_slot(
                owner,
                digest,
                &plugin_coordinate,
                &key,
                ancestor_leases,
                true,
            )? {
                SlotPlan::Wait(rx) => {
                    match self
                        .await_in_flight(rx, call_cancel.as_ref(), call_deadline)
                        .await
                    {
                        WaitOutcome::Ready => continue,
                        WaitOutcome::ShuttingDown => {
                            return shutdown_unavailable(declaration.optional, input).map(|_| None);
                        }
                        WaitOutcome::CallerCancelled => {
                            anyhow::bail!(
                                "tool call cancelled while waiting for managed plugin service; the tool request was not sent to the service"
                            );
                        }
                        WaitOutcome::CallerTimedOut => {
                            anyhow::bail!(
                                "tool call timed out while waiting for managed plugin service; the tool request was not sent to the service"
                            );
                        }
                    }
                }
                SlotPlan::RejectShuttingDown => {
                    return shutdown_unavailable(declaration.optional, input).map(|_| None);
                }
                SlotPlan::RejectReentrantRetirement => {
                    return optional_start(
                        Err(anyhow::anyhow!(
                            "managed plugin service is retiring while an outer call holds an active lease on the same pack; retry after the outer call completes"
                        )),
                        declaration.optional,
                        input,
                    )
                    .map(|_| None);
                }
                SlotPlan::Reuse {
                    data,
                    lease,
                    obsolete,
                } => {
                    self.retire_registered(obsolete, true, false).await;
                    input.insert("service".into(), data);
                    return Ok(Some(lease));
                }
                SlotPlan::ReportExited { log_path, retiring } => {
                    return self
                        .finish_exited(home, &key, log_path, retiring, declaration.optional, input)
                        .await;
                }
                SlotPlan::RejectCapacity => {
                    return optional_start(
                        Err(anyhow::anyhow!(
                            "runtime managed-plugin service limit reached ({MAX_MANAGED_SERVICES}); recycle pack services or restart the runtime to release cached services"
                        )),
                        declaration.optional,
                        input,
                    )
                    .map(|_| None);
                }
                SlotPlan::Start {
                    started_seq,
                    slot_cancel,
                    done_tx,
                    obsolete,
                } => {
                    match self
                        .start_and_publish(
                            MaterializedStart {
                                home,
                                archive,
                                record,
                                store_pin,
                                declaration,
                                key: &key,
                                owner,
                                plugin_coordinate: &plugin_coordinate,
                                digest,
                                started_seq,
                                shutdown_cancel: &self.shutdown_cancel,
                                slot_cancel: &slot_cancel,
                                state: &self.state,
                            },
                            done_tx,
                            obsolete,
                            input,
                        )
                        .await?
                    {
                        StartOutcome::Ready(lease) => return Ok(lease),
                        StartOutcome::RetryAfterRecycle if recycle_retries < 1 => {
                            recycle_retries += 1;
                            continue;
                        }
                        StartOutcome::RetryAfterRecycle => {
                            return optional_start(
                                Err(anyhow::anyhow!(
                                    "plugin service was repeatedly recycled during startup; the tool request was not sent to the service — retry"
                                )),
                                declaration.optional,
                                input,
                            )
                            .map(|_| None);
                        }
                    }
                }
                SlotPlan::NeedsArchive => unreachable!(),
            }
        }
    }

    /// Explicitly retire matching cached services and invalidate matching
    /// in-flight startups without disturbing unrelated plugins. Active tool
    /// calls drain cleanly before their service is terminated, and unexpected
    /// crashes are preserved for the next caller.
    pub async fn recycle(&self, plugin_coordinate: Option<&str>) -> usize {
        let (pending, extra_waiters): (Vec<PendingRetirement>, Vec<watch::Receiver<bool>>) = {
            let mut state_guard = self.lock_state();
            let state = &mut *state_guard;
            let mut waiters = Vec::new();
            for slot in state.starting.values_mut() {
                if plugin_coordinate.is_none_or(|target| slot.plugin_coordinates.contains(target)) {
                    if slot.invalidated.is_none() {
                        slot.invalidated = Some(InvalidationReason::Recycle);
                    }
                    slot.cancel.cancel();
                    waiters.push(slot.done.subscribe());
                }
            }
            for slot in state.retiring.values() {
                if plugin_coordinate.is_none_or(|target| slot.plugin_coordinates.contains(target)) {
                    waiters.push(slot.done.subscribe());
                }
            }
            let keys: Vec<String> = state
                .entries
                .iter()
                .filter(|(_, service)| {
                    plugin_coordinate
                        .is_none_or(|target| service.plugin_coordinates.contains(target))
                })
                .map(|(k, _)| k.clone())
                .collect();
            (drain_to_retiring(state, &keys, true), waiters)
        };
        let count = pending.len();
        self.retire_registered(pending, true, true).await;
        for mut rx in extra_waiters {
            let _ = rx.wait_for(|done| *done).await;
        }
        count
    }

    /// Proactively retire any cached service and invalidate any in-flight
    /// startup observed at or before `observed_before_seq` whose installed pack
    /// was removed, revoked, upgraded, or reconfigured on disk.
    pub async fn reconcile_installed(
        &self,
        installed: &[InstalledPlugin],
        observed_before_seq: u64,
    ) -> usize {
        let desired = build_desired_index(installed);
        let (pending, invalidated_waiters): (Vec<PendingRetirement>, Vec<watch::Receiver<bool>>) = {
            let mut state_guard = self.lock_state();
            let state = &mut *state_guard;
            let phase = state.phase;
            let mut waiters = Vec::new();
            for (key, slot) in &mut state.starting {
                if slot.started_seq > observed_before_seq {
                    continue;
                }
                let installed_state =
                    classify_installed(&desired, &slot.plugin_coordinates, &slot.pack_digest, key);
                if reconcile_decision(phase, installed_state) == ReconcileAction::Retire {
                    slot.invalidated = Some(InvalidationReason::Reconcile);
                    slot.cancel.cancel();
                    waiters.push(slot.done.subscribe());
                }
            }
            state.pending_crash_reports.retain(|key, crash| {
                if phase == RuntimePhase::Active && crash.started_seq > observed_before_seq {
                    return true;
                }
                let installed_state = classify_installed(
                    &desired,
                    &crash.plugin_coordinates,
                    &crash.pack_digest,
                    key,
                );
                reconcile_decision(phase, installed_state) == ReconcileAction::Keep
            });
            let to_retire: Vec<String> = state
                .entries
                .iter()
                .filter(|(key, service)| {
                    if service.started_seq > observed_before_seq {
                        return false;
                    }
                    let installed_state = classify_installed(
                        &desired,
                        &service.plugin_coordinates,
                        &service.pack_digest,
                        key,
                    );
                    reconcile_decision(phase, installed_state) == ReconcileAction::Retire
                })
                .map(|(k, _)| k.clone())
                .collect();
            (drain_to_retiring(state, &to_retire, false), waiters)
        };
        let count = pending.len();
        self.retire_registered(pending, true, false).await;
        for mut rx in invalidated_waiters {
            let _ = rx.wait_for(|done| *done).await;
        }
        count
    }

    /// Immediately close admission and cancel any in-flight service startups
    /// when runtime teardown begins, before awaiting background joins.
    pub fn begin_shutdown(&self) {
        {
            let mut state_guard = self.lock_state();
            let state = &mut *state_guard;
            state.phase = RuntimePhase::ShuttingDown;
            state.pending_crash_reports.clear();
            for slot in state.starting.values_mut() {
                slot.invalidated = Some(InvalidationReason::Shutdown);
                slot.cancel.cancel();
            }
        }
        self.shutdown_cancel.cancel();
    }

    /// Transition to shutting down, invalidate and await in-flight startups and
    /// retirements, and gracefully terminate every owned service process group
    /// and run dir.
    pub async fn shutdown(&self) -> usize {
        let pending = {
            let mut state_guard = self.lock_state();
            let state = &mut *state_guard;
            state.phase = RuntimePhase::ShuttingDown;
            state.pending_crash_reports.clear();
            for slot in state.starting.values_mut() {
                slot.invalidated = Some(InvalidationReason::Shutdown);
                slot.cancel.cancel();
            }
            let keys: Vec<String> = state.entries.keys().cloned().collect();
            drain_to_retiring(state, &keys, false)
        };
        self.shutdown_cancel.cancel();
        let count = pending.len();
        self.retire_registered(pending, true, false).await;
        loop {
            let waiters: Vec<watch::Receiver<bool>> = {
                let state = self.lock_state();
                state
                    .starting
                    .values()
                    .map(|slot| slot.done.subscribe())
                    .chain(state.retiring.values().map(|slot| slot.done.subscribe()))
                    .collect()
            };
            if waiters.is_empty() {
                break;
            }
            for mut rx in waiters {
                let _ = rx.wait_for(|done| *done).await;
            }
        }
        count
    }

    /// Sweep orphaned `plugin-services/run-*` directories whose advisory owner
    /// lock is not held by any live process. Any recorded child process group
    /// Sweep unlocked stale `plugin-services/run-*` and `.staging-*`
    /// directories left behind by a crashed runtime. Each directory is locked
    /// and processed one at a time (avoiding unbounded open lock FDs) and
    /// routed through `stale_run_dir_action` using the daemon-owned
    /// `HostRecordStore` outside the child's working directory.
    pub async fn sweep_stale_run_dirs(&self, home: &Path) -> usize {
        let active_dirs = self.active_state_dirs();
        let root = home.join(gents_store::local::home::PLUGIN_SERVICES_DIR_NAME);
        let scan_root = root.clone();
        let candidates = nuclei::task::spawn_blocking(move || {
            let Ok(entries) = std::fs::read_dir(&scan_root) else {
                return Vec::new();
            };
            let mut found = Vec::new();
            for entry in entries.flatten() {
                let path = entry.path();
                let name = entry.file_name();
                let Some(name_str) = name.to_str() else {
                    continue;
                };
                let is_run_dir = name_str.starts_with("run-") && path.is_dir();
                let is_staging_dir = name_str.starts_with(".staging-") && path.is_dir();
                if (!is_run_dir && !is_staging_dir) || active_dirs.contains(&path) {
                    continue;
                }
                found.push((path, name_str.to_owned(), is_staging_dir));
            }
            found
        })
        .join()
        .await
        .unwrap_or_default();

        let store = service_process_store(&root);
        let mut removed = 0usize;
        for (path, dir_name, is_staging_dir) in candidates {
            if reap_and_remove_stale_dir(&store, &path, &dir_name, is_staging_dir).await {
                removed += 1;
            }
        }
        removed
    }

    fn active_state_dirs(&self) -> RapidHashSet<PathBuf> {
        let state = self.lock_state();
        state
            .entries
            .values()
            .filter_map(|service| service.state_dir.clone())
            .chain(
                state
                    .starting
                    .values()
                    .filter_map(|slot| slot.state_dir.clone()),
            )
            .collect()
    }

    /// Prune unlocked diagnostic `plugin-services/run-*` directories beyond
    /// `DIAGNOSTIC_RUN_DIR_LIMIT` so repeated startup or crash failures cannot
    /// accumulate unbounded run directories on disk while keeping recent
    /// `service.stderr.log` files inspectable. Every excess directory is routed
    /// through `stale_run_dir_action` so a live orphan is always terminated
    /// before removal and lock FDs are never held open across the scan.
    pub(crate) async fn prune_diagnostic_run_dirs(&self, home: &Path) -> usize {
        let active_dirs = self.active_state_dirs();
        let root = home.join(gents_store::local::home::PLUGIN_SERVICES_DIR_NAME);
        let scan_root = root.clone();
        let excess = nuclei::task::spawn_blocking(move || {
            let Ok(entries) = std::fs::read_dir(&scan_root) else {
                return Vec::new();
            };
            let mut unlocked = Vec::new();
            for entry in entries.flatten() {
                let path = entry.path();
                let name = entry.file_name();
                let Some(name_str) = name.to_str() else {
                    continue;
                };
                if !name_str.starts_with("run-") || !path.is_dir() || active_dirs.contains(&path) {
                    continue;
                }
                let lock_path = path.join(OWNER_LOCK_FILE_NAME);
                if lock_path.exists() {
                    let Ok(lock_file) = std::fs::OpenOptions::new().write(true).open(&lock_path)
                    else {
                        continue;
                    };
                    if lock_file.try_lock().is_err() {
                        continue;
                    }
                    // Drop lock immediately so we never accumulate O(N) open FDs;
                    // `reap_and_remove_stale_dir` re-acquires the lock per dir.
                    drop(lock_file);
                }
                let stamp = entry
                    .metadata()
                    .and_then(|meta| meta.modified().or_else(|_| meta.created()))
                    .unwrap_or(std::time::UNIX_EPOCH);
                unlocked.push((stamp, path, name_str.to_owned()));
            }
            unlocked.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| right.1.cmp(&left.1)));
            let keep = retained_diagnostic_run_dirs(&unlocked).len();
            unlocked.into_iter().skip(keep).collect::<Vec<_>>()
        })
        .join()
        .await
        .unwrap_or_default();

        let store = service_process_store(&root);
        let mut removed = 0usize;
        for (_, path, dir_name) in excess {
            if reap_and_remove_stale_dir(&store, &path, &dir_name, false).await {
                removed += 1;
            }
        }
        removed
    }
}

async fn reap_and_remove_stale_dir(
    store: &HostRecordStore<ServiceProcessRecord>,
    path: &Path,
    dir_name: &str,
    is_staging_dir: bool,
) -> bool {
    let inspect_path = path.to_path_buf();
    let inspect_store = store.clone();
    let inspect_name = dir_name.to_owned();
    let inspected = nuclei::task::spawn_blocking(move || {
        let lock_path = inspect_path.join(OWNER_LOCK_FILE_NAME);
        let (lock_acquired, held_lock) = if lock_path.exists() {
            let Ok(lock_file) = std::fs::OpenOptions::new().write(true).open(&lock_path) else {
                return None;
            };
            if lock_file.try_lock().is_err() {
                (false, None)
            } else {
                #[cfg(unix)]
                {
                    (true, Some(lock_file))
                }
                #[cfg(not(unix))]
                {
                    drop(lock_file);
                    (true, None)
                }
            }
        } else if is_staging_dir {
            // A fresh `.staging-*` directory that has not yet created
            // `.owner.lock` may belong to an in-flight startup; skip it.
            return None;
        } else {
            (true, None)
        };
        let recorded = if lock_acquired {
            match inspect_store.try_read(&inspect_name) {
                Ok(record) => record.map(|record| record.identity),
                Err(error) => {
                    // Fail closed on transient I/O errors (e.g. EMFILE/EACCES)
                    // or unreadable records: never treat an unreadable record
                    // as absent and delete a potentially live orphan's run dir.
                    tracing::warn!(
                        path = %inspect_path.display(),
                        %error,
                        "could not read plugin service process record; skipping stale run dir"
                    );
                    return None;
                }
            }
        } else {
            None
        };
        let matches_identity = recorded
            .as_ref()
            .is_some_and(|identity| identity.observe() == ProcessObservation::Running);
        let safe_own_group = recorded
            .as_ref()
            .is_some_and(ProcessIdentity::is_safe_own_group);
        let action = stale_run_dir_action(
            lock_acquired,
            recorded.is_some(),
            matches_identity,
            safe_own_group,
        );
        Some((held_lock, recorded, action))
    })
    .join()
    .await
    .ok()
    .flatten();

    let Some((held_lock, recorded, action)) = inspected else {
        return false;
    };
    match action {
        StaleRunDirAction::SkipLocked => return false,
        StaleRunDirAction::SkipUnsafeProcess => {
            tracing::warn!(
                path = %path.display(),
                "refusing to signal or remove plugin service run directory whose recorded process is not an isolated process group"
            );
            return false;
        }
        StaleRunDirAction::TerminateProcessAndRemove => {
            if let Some(identity) = recorded {
                let (before, after) = identity.stop().await;
                if after == ProcessObservation::Running {
                    tracing::warn!(
                        path = %path.display(),
                        pid = identity.pid,
                        pgid = identity.pgid,
                        ?before,
                        ?after,
                        "orphaned plugin service process group did not exit; retaining run directory and process record for retry"
                    );
                    return false;
                }
                tracing::info!(
                    path = %path.display(),
                    pid = identity.pid,
                    pgid = identity.pgid,
                    ?before,
                    ?after,
                    "terminated orphaned plugin service process group from stale run directory"
                );
            }
        }
        StaleRunDirAction::RemoveOnly => {}
    }

    let remove_path = path.to_path_buf();
    let remove_store = store.clone();
    let remove_name = dir_name.to_owned();
    let result = nuclei::task::spawn_blocking(move || {
        let _held_lock = held_lock;
        let removed = std::fs::remove_dir_all(&remove_path);
        if removed.is_ok() {
            remove_store.remove(&remove_name);
        }
        removed
    })
    .join()
    .await;
    match result {
        Ok(Ok(())) => true,
        Ok(Err(error)) => {
            tracing::warn!(path = %path.display(), %error, "failed removing stale plugin service run directory");
            false
        }
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "stale plugin service run directory removal task failed");
            false
        }
    }
}

fn record_service_process_identity(state_dir: &Path, identity: &ProcessIdentity) {
    let (Some(root), Some(run_dir_name)) = (
        state_dir.parent(),
        state_dir.file_name().and_then(std::ffi::OsStr::to_str),
    ) else {
        return;
    };
    let record = ServiceProcessRecord {
        run_dir_name: run_dir_name.to_owned(),
        identity: identity.clone(),
    };
    if let Err(error) = service_process_store(root).write(&record) {
        tracing::warn!(
            path = %state_dir.display(),
            %error,
            "failed recording plugin service process identity in host record store"
        );
    }
}

fn remove_service_process_record(state_dir: &Path) {
    let (Some(root), Some(run_dir_name)) = (
        state_dir.parent(),
        state_dir.file_name().and_then(std::ffi::OsStr::to_str),
    ) else {
        return;
    };
    service_process_store(root).remove(run_dir_name);
}

enum StartOutcome {
    Ready(Option<ServiceLease>),
    RetryAfterRecycle,
}

fn optional_start(
    started: Result<Service>,
    optional: bool,
    input: &mut serde_json::Map<String, Value>,
) -> Result<Option<Service>> {
    match started {
        Ok(service) => Ok(Some(service)),
        Err(error) if optional => {
            input.insert(
                "service".into(),
                serde_json::json!({
                    "status":"unavailable", "error":format!("{error:#}"), "code_executed":false
                }),
            );
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

struct ServiceLaunch<'a> {
    argv: Vec<String>,
    environment: RapidHashMap<String, String>,
    state: &'a Path,
    owned_state_dir: Option<PathBuf>,
    owner_lock: Option<std::fs::File>,
    name: &'a str,
    owner_pack: &'a str,
    plugin_coordinate: &'a str,
    digest: &'a str,
    started_seq: u64,
    timeout: u32,
    shutdown_cancel: Option<&'a CancellationToken>,
    slot_cancel: Option<&'a CancellationToken>,
}

impl Service {
    async fn terminate(&mut self) {
        if let Some(mut process) = self.process.take() {
            process.terminate().await;
        }
    }

    async fn retire(&mut self, clean: bool) {
        let already_exited = self
            .process
            .as_mut()
            .and_then(|process| process.has_exited().ok())
            .unwrap_or(false);
        self.terminate().await;
        if let Some(lock) = self._owner_lock.take() {
            let _ = lock.unlock();
        }
        if state_dir_disposition(clean && !already_exited) == StateDirDisposition::Remove {
            if let Some(dir) = self.state_dir.take() {
                let record_dir = dir.clone();
                let _ = nuclei::task::spawn_blocking(move || {
                    remove_service_process_record(&record_dir);
                })
                .join()
                .await;
                remove_dir_clean(dir).await;
            }
        }
    }

    #[cfg(test)]
    async fn start(
        argv: Vec<String>,
        state: &Path,
        name: &str,
        owner_pack: &str,
        plugin_coordinate: &str,
        digest: &str,
        timeout: u32,
    ) -> Result<Self> {
        Self::start_with_launch(ServiceLaunch {
            argv,
            environment: service_environment(&afterburner_core::manifold::EnvAccess::None),
            state,
            owned_state_dir: None,
            owner_lock: None,
            name,
            owner_pack,
            plugin_coordinate,
            digest,
            started_seq: 0,
            timeout,
            shutdown_cancel: None,
            slot_cancel: None,
        })
        .await
        .map_err(|error| match error {
            LaunchError::Cancelled => anyhow::anyhow!("service startup cancelled"),
            LaunchError::Failed(error) => error,
        })
    }

    async fn start_with_launch(
        launch: ServiceLaunch<'_>,
    ) -> std::result::Result<Self, LaunchError> {
        let ServiceLaunch {
            argv,
            environment,
            state,
            owned_state_dir,
            owner_lock,
            name,
            owner_pack,
            plugin_coordinate,
            digest,
            started_seq,
            timeout,
            shutdown_cancel,
            slot_cancel,
        } = launch;
        let mut process = spawn_managed_process(SpawnManagedProcessRequest {
            argv,
            cwd: state.to_path_buf(),
            environment: Some(environment),
            tool_name: Some(name.to_owned()),
            kind: ManagedExecKind::PersistentService,
            linux_sandbox: None,
        })
        .await
        .map_err(|error| LaunchError::Failed(anyhow::Error::msg(error)))?;
        if let Some(identity) = process.process_identity() {
            let identity_dir = state.to_path_buf();
            let _ = nuclei::task::spawn_blocking(move || {
                record_service_process_identity(&identity_dir, &identity);
            })
            .join()
            .await;
        }
        let stdout = process
            .stdout
            .take()
            .context("service stdout unavailable")
            .map_err(LaunchError::Failed)?;
        let mut stderr = process
            .stderr
            .take()
            .context("service stderr unavailable")
            .map_err(LaunchError::Failed)?;
        let tail = Arc::new(StdMutex::new(Vec::new()));
        let captured = tail.clone();
        let log_path = state.join("service.stderr.log");
        let mut log = nuclei::fs::File::create(&log_path)
            .await
            .map_err(|error| LaunchError::Failed(error.into()))?;
        let stderr_task = nuclei::spawn(async move {
            let mut buf = [0; 4096];
            let mut saved = 0usize;
            while let Ok(count) = stderr.read(&mut buf).await {
                if count == 0 {
                    break;
                }
                let keep = count.min((1024usize * 1024).saturating_sub(saved));
                let _ = log.write_all(&buf[..keep]).await;
                saved += keep;
                let mut tail = captured.lock().unwrap();
                tail.extend_from_slice(&buf[..count]);
                let excess = tail.len().saturating_sub(4096);
                tail.drain(..excess);
            }
        });
        let mut service = Self {
            process: Some(process),
            data: Value::Null,
            owner_pack: owner_pack.to_owned(),
            plugin_coordinates: BTreeSet::from([plugin_coordinate.to_owned()]),
            pack_digest: digest.to_owned(),
            started_seq,
            state_dir: owned_state_dir,
            _owner_lock: owner_lock,
            log_path,
            drains: vec![stderr_task],
            active_calls: Arc::new(ActiveCallTracker::default()),
        };
        let mut reader = BufReader::new(stdout);
        let ready_outcome = {
            let ready_fut = nuclei::time::timeout(Duration::from_secs(u64::from(timeout)), async {
                let mut line = Vec::new();
                const MAX_READY_LINE: usize = 65536;
                loop {
                    let available = reader.fill_buf().await?;
                    if available.is_empty() {
                        break;
                    }
                    if let Some(pos) = available.iter().position(|&b| b == b'\n') {
                        let take = (pos + 1).min(MAX_READY_LINE + 1 - line.len());
                        line.extend_from_slice(&available[..take]);
                        reader.consume(pos + 1);
                        break;
                    }
                    let take = available.len().min(MAX_READY_LINE + 1 - line.len());
                    line.extend_from_slice(&available[..take]);
                    let len = available.len();
                    reader.consume(len);
                    if line.len() > MAX_READY_LINE {
                        break;
                    }
                }
                anyhow::ensure!(
                    line.len() <= 65536 && line.last() == Some(&b'\n'),
                    "service must emit one bounded JSON readiness line on stdout"
                );
                let value: Value =
                    serde_json::from_slice(&line).context("invalid service readiness JSON")?;
                anyhow::ensure!(value.is_object(), "service readiness must be a JSON object");
                anyhow::ensure!(
                    !service.process.as_mut().unwrap().has_exited()?,
                    "service exited during startup"
                );
                Ok::<_, anyhow::Error>(value)
            });
            let cancel_fut = async {
                match (shutdown_cancel, slot_cancel) {
                    (Some(shutdown), Some(slot)) => nuclei::select! {
                        biased;
                        () = shutdown.cancelled() => {}
                        () = slot.cancelled() => {}
                    },
                    (Some(shutdown), None) => shutdown.cancelled().await,
                    (None, Some(slot)) => slot.cancelled().await,
                    (None, None) => std::future::pending().await,
                }
            };
            nuclei::select! {
                biased;
                () = cancel_fut => None,
                res = ready_fut => Some(
                    res.context("service readiness timed out")
                        .and_then(|result| result),
                ),
            }
        };
        match ready_outcome {
            None => {
                service.retire(true).await;
                return Err(LaunchError::Cancelled);
            }
            Some(Ok(value)) => service.data = value,
            Some(Err(error)) => {
                service.terminate().await;
                let detail = String::from_utf8_lossy(&tail.lock().unwrap()).into_owned();
                return Err(LaunchError::Failed(anyhow::anyhow!(
                    "{error:#}; service stderr: {detail}"
                )));
            }
        }
        service.drains.push(nuclei::spawn(async move {
            let _ = nuclei::io::copy(&mut reader, &mut nuclei::io::sink()).await;
        }));
        Ok(service)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[nuclei::test]
    async fn optional_service_failure_reaches_wasm_without_submitting_work() {
        let state = tempfile::tempdir().unwrap();
        for optional in [false, true] {
            let started = Service::start(
                vec![state.path().join("missing-runtime").display().to_string()],
                state.path(),
                "optional",
                "test/optional",
                "test/optional",
                "digest",
                1,
            )
            .await;
            let mut input = serde_json::Map::new();
            let result = optional_start(started, optional, &mut input);
            if optional {
                assert!(result.unwrap().is_none());
                assert_eq!(input["service"]["status"], "unavailable");
                assert_eq!(input["service"]["code_executed"], false);
                assert!(input["service"]["error"]
                    .as_str()
                    .is_some_and(|s| !s.is_empty()));
            } else {
                assert!(result.is_err());
                assert!(input.is_empty());
            }
        }
    }

    #[test]
    fn service_environment_strips_undeclared_host_secrets() {
        let host = vec![
            (
                std::ffi::OsString::from("PATH"),
                std::ffi::OsString::from("/usr/bin"),
            ),
            (
                std::ffi::OsString::from("AWS_SECRET_ACCESS_KEY"),
                std::ffi::OsString::from("secret"),
            ),
            (
                std::ffi::OsString::from("ALLOWED_TOKEN"),
                std::ffi::OsString::from("ok"),
            ),
        ];
        let none =
            filter_service_environment(&afterburner_core::manifold::EnvAccess::None, host.clone());
        assert_eq!(none.get("PATH").map(String::as_str), Some("/usr/bin"));
        assert!(!none.contains_key("AWS_SECRET_ACCESS_KEY"));
        assert!(!none.contains_key("ALLOWED_TOKEN"));

        let listed = filter_service_environment(
            &afterburner_core::manifold::EnvAccess::AllowList(vec!["ALLOWED_TOKEN".to_owned()]),
            host.clone(),
        );
        assert_eq!(listed.get("ALLOWED_TOKEN").map(String::as_str), Some("ok"));
        assert!(!listed.contains_key("AWS_SECRET_ACCESS_KEY"));

        let full = filter_service_environment(&afterburner_core::manifold::EnvAccess::Full, host);
        assert_eq!(
            full.get("AWS_SECRET_ACCESS_KEY").map(String::as_str),
            Some("secret")
        );
    }

    #[nuclei::test]
    async fn caller_cannot_forge_readiness_or_start_without_consent() {
        let home = tempfile::tempdir().unwrap();
        let record: InstalledPlugin = serde_json::from_value(serde_json::json!({
            "namespace":"test", "name":"service", "version":"1", "digest":"sha256:test", "language":"rust",
            "declaration": {"name":"service", "description":"test", "artifact":"plugins/test.afb", "language":"rust", "input_schema":{"type":"object"},
                "service":{"argv":["/bin/sh", "-c", "exit 99"], "startup_timeout_secs":1, "optional":true, "skip_when":{"op":"help"}}}
        })).unwrap();
        let services = Services::default();
        let mut input = serde_json::json!({"service":{"forged":true}});
        let error = services
            .prepare(home.path(), &record, &mut input)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("not authorized"));
        assert!(input.get("service").is_none());
        input = serde_json::json!({"op":"help", "service":{"forged":true}});
        services
            .prepare(home.path(), &record, &mut input)
            .await
            .unwrap();
        assert!(input.get("service").is_none());
        assert!(services.lock_state().entries.is_empty());
    }

    #[nuclei::test]
    async fn reinstall_retires_changed_service_specifications_only_for_its_owner() {
        let home = tempfile::tempdir().unwrap();
        let mut record: InstalledPlugin = serde_json::from_value(serde_json::json!({
            "namespace":"test", "name":"service", "version":"2", "digest":"sha256:test", "language":"rust",
            "owner_pack_coordinate":"test/web", "owner_pack_digest":"new-digest",
            "declaration":{"name":"service", "description":"test", "artifact":"plugins/test.afb", "language":"rust", "input_schema":{"type":"object"},
                "service":{"argv":["changed-command"], "startup_timeout_secs":2}}
        })).unwrap();
        let mut granted = gents_pack::plugin::Manifold::sealed();
        granted.child_process = true;
        record.granted = Some(granted);
        let current_key = service_cache_key(
            "test/web",
            record.declaration.service.as_ref().unwrap(),
            &record.ceiling().env,
        )
        .unwrap();
        let services = Services::default();
        let mut old_pid = 0;
        for (key, owner_pack, plugin_coordinate, digest) in [
            (
                "test/web/old-spec",
                "test/web",
                "test/service",
                "old-digest",
            ),
            (
                current_key.as_str(),
                "test/web",
                "test/service",
                "new-digest",
            ),
            (
                "test/other/old-spec",
                "test/other",
                "test/other_service",
                "old-digest",
            ),
        ] {
            let service = Service::start(
                vec![
                    "/bin/sh".into(),
                    "-c".into(),
                    "printf '{\"pid\":%s}\\n' $$; exec sleep 60".into(),
                ],
                home.path(),
                key,
                owner_pack,
                plugin_coordinate,
                digest,
                2,
            )
            .await
            .unwrap();
            if key == "test/web/old-spec" {
                old_pid = service.data["pid"].as_i64().unwrap() as i32;
            }
            services.lock_state().entries.insert(key.into(), service);
        }
        let mut input = serde_json::json!({});
        services
            .prepare(home.path(), &record, &mut input)
            .await
            .unwrap();
        assert!(input["service"]["pid"].is_number());
        let mut state = services.lock_state();
        let entries = &mut state.entries;
        assert_eq!(entries.len(), 2);
        assert!(!entries
            .get_mut("test/other/old-spec")
            .unwrap()
            .process
            .as_mut()
            .unwrap()
            .has_exited()
            .unwrap());
        assert_ne!(unsafe { libc::kill(old_pid, 0) }, 0);
    }

    #[nuclei::test]
    async fn readiness_and_drop_own_the_process_group() {
        use gents_session::exec::ownership::{ProcessIdentity, ProcessObservation};

        let dir = tempfile::tempdir().unwrap();
        let mut service = Service::start(
            vec![
                "/bin/sh".into(),
                "-c".into(),
                "printf '{\"pid\":%s}\\n' $$; exec sleep 60".into(),
            ],
            dir.path(),
            "test",
            "test/owner",
            "test/service",
            "digest",
            2,
        )
        .await
        .unwrap();
        let pid = service.data["pid"].as_i64().unwrap() as i32;
        assert!(!service.process.as_mut().unwrap().has_exited().unwrap());
        let identity = ProcessIdentity::of_live(pid).expect("live service process");
        drop(service);
        assert_eq!(
            identity
                .await_signalled_group_exit(Duration::from_secs(2))
                .await,
            ProcessObservation::Exited,
            "managed service survived owner drop"
        );
    }

    #[nuclei::test]
    async fn exited_service_keeps_identity_until_cleanup_and_then_stays_retired() {
        use gents_session::exec::ownership::{ProcessIdentity, ProcessObservation};

        let dir = tempfile::tempdir().unwrap();
        let mut service = Service::start(
            vec![
                "/bin/sh".into(),
                "-c".into(),
                "printf '{\"pid\":%s}\\n' $$; exec sleep 60".into(),
            ],
            dir.path(),
            "identity",
            "test/owner",
            "test/service",
            "digest",
            2,
        )
        .await
        .unwrap();
        let pid = service.data["pid"].as_i64().unwrap() as i32;
        let identity = ProcessIdentity::of_live(pid).expect("live service process");
        assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
        assert_ne!(
            identity.await_leader_exit(Duration::from_secs(2)).await,
            ProcessObservation::Running
        );
        assert!(service.process.as_mut().unwrap().has_exited().unwrap());
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        assert_eq!(
            unsafe {
                libc::waitid(
                    libc::P_PID,
                    pid as libc::id_t,
                    &mut info,
                    libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
                )
            },
            0
        );
        assert_eq!(unsafe { info.si_pid() }, pid);
        service.terminate().await;
        assert!(service.process.is_none());
        assert_ne!(unsafe { libc::kill(pid, 0) }, 0);
        service.terminate().await;
        assert!(service.process.is_none());
    }

    #[nuclei::test]
    async fn invalid_readiness_kills_term_resistant_descendants() {
        let dir = tempfile::tempdir().unwrap();
        let result = Service::start(
            vec![
                "/bin/sh".into(),
                "-c".into(),
                r#"/bin/sh -c 'trap "" TERM; echo $$ > descendant; exec sleep 60' &
while [ ! -s descendant ]; do sleep 0.01; done
echo invalid-json
wait"#
                    .into(),
            ],
            dir.path(),
            "descendants",
            "test/owner",
            "test/service",
            "digest",
            2,
        )
        .await;
        assert!(result.is_err());
        let pid: i32 = std::fs::read_to_string(dir.path().join("descendant"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert_stopped(pid).await;
    }

    async fn assert_stopped(pid: i32) {
        use gents_session::exec::ownership::{ProcessIdentity, ProcessObservation};

        if let Some(identity) = ProcessIdentity::of_live(pid) {
            assert_ne!(
                identity.await_leader_exit(Duration::from_secs(3)).await,
                ProcessObservation::Running,
                "TERM-resistant descendant survived cleanup"
            );
        }
    }

    #[nuclei::test]
    async fn cancelled_cached_retirement_kills_descendants_without_restarting() {
        use gents_session::exec::ownership::{ProcessIdentity, ProcessObservation};

        let home = tempfile::tempdir().unwrap();
        let mut record: InstalledPlugin = serde_json::from_value(serde_json::json!({
            "namespace":"test", "name":"service", "version":"1", "digest":"sha256:test", "language":"rust",
            "owner_pack_coordinate":"test/cancel", "owner_pack_digest":"digest",
            "declaration":{"name":"service", "description":"test", "artifact":"plugin.afb", "language":"rust", "input_schema":{"type":"object"},
                "service":{"argv":["must-not-restart"], "startup_timeout_secs":1, "optional":true}}
        })).unwrap();
        let mut granted = gents_pack::plugin::Manifold::sealed();
        granted.child_process = true;
        record.granted = Some(granted);
        let key = service_cache_key(
            "test/cancel",
            record.declaration.service.as_ref().unwrap(),
            &record.ceiling().env,
        )
        .unwrap();
        let mut service = Service::start(
            vec![
                "/bin/sh".into(),
                "-c".into(),
                r#"/bin/sh -c 'trap "" TERM; echo $$ > descendant; exec sleep 60' &
while [ ! -s descendant ]; do sleep 0.01; done
printf '{"pid":%s}\n' $$
wait"#
                    .into(),
            ],
            home.path(),
            "cancel",
            "test/cancel",
            "test/service",
            "digest",
            2,
        )
        .await
        .unwrap();
        let pid = service.data["pid"].as_i64().unwrap() as i32;
        let identity = ProcessIdentity::of_live(pid).expect("live service process");
        let descendant: i32 = std::fs::read_to_string(home.path().join("descendant"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
        assert_ne!(
            identity.await_leader_exit(Duration::from_secs(2)).await,
            ProcessObservation::Running
        );
        assert!(service.process.as_mut().unwrap().has_exited().unwrap());
        let services = Services::default();
        services.lock_state().entries.insert(key.clone(), service);
        assert!(nuclei::time::timeout(
            Duration::from_millis(20),
            services.prepare(home.path(), &record, &mut serde_json::json!({}))
        )
        .await
        .is_err());
        assert!(services
            .lock_state()
            .pending_crash_reports
            .contains_key(&key));
        assert_stopped(descendant).await;
        let mut input = serde_json::json!({});
        services
            .prepare(home.path(), &record, &mut input)
            .await
            .unwrap();
        assert_eq!(input["service"]["status"], "unavailable");
        assert!(input["service"]["error"]
            .as_str()
            .unwrap()
            .contains("service exited"));
        assert!(!home
            .path()
            .join(gents_store::local::home::PLUGIN_SERVICES_DIR_NAME)
            .exists());
    }

    #[nuclei::test]
    async fn capacity_failure_is_optional_but_archive_mismatch_is_not() {
        let home = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        std::fs::create_dir(source.path().join("plugins")).unwrap();
        let mut granted = gents_pack::plugin::Manifold::sealed();
        granted.child_process = true;
        std::fs::write(source.path().join("README.md"), "# Capacity fixture").unwrap();
        let services = Services::default();
        for index in 0..8 {
            let service = Service::start(
                vec![
                    "/bin/sh".into(),
                    "-c".into(),
                    "echo '{}'; exec sleep 60".into(),
                ],
                home.path(),
                "capacity",
                "other/pack",
                &format!("other/service_{index}"),
                "other",
                2,
            )
            .await
            .unwrap();
            services
                .lock_state()
                .entries
                .insert(format!("other/{index}"), service);
        }
        std::fs::write(
            source.path().join("plugins/plugin.afb"),
            gents_pack::plugin::test_fixtures::build_plugin_afb(
                gents_pack::plugin::test_fixtures::ECHO_WAT,
            ),
        )
        .unwrap();
        for optional in [false, true] {
            let declaration = serde_json::json!({
                "name":"service", "description":"test", "artifact":"plugins/plugin.afb", "language":"rust",
                "input_schema":{"type":"object"}, "manifold":granted,
                "service":{"argv":["missing-runtime"],"startup_timeout_secs":1,"optional":optional}
            });
            let manifest = serde_json::json!({
                "manifest_version":1,"namespace":"test","name":"capacity","version":"1.0.0",
                "description":"test","authors":["test"],"tags":[],
                "assets":["README.md","plugins/plugin.afb"],"plugins":[declaration]
            });
            std::fs::write(
                source.path().join("manifest.json"),
                serde_json::to_vec(&manifest).unwrap(),
            )
            .unwrap();
            let (bytes, _) = gents_pack::pack::archive::pack_dir(source.path()).unwrap();
            let stored = gents_pack::pack::store::PackStore::new(home.path())
                .import(bytes.as_slice(), None)
                .unwrap();
            let mut record: InstalledPlugin = serde_json::from_value(serde_json::json!({
                "namespace":"test", "name":"service", "version":"1", "digest":"sha256:test", "language":"rust",
                "owner_pack_coordinate":"test/capacity", "owner_pack_digest":stored.header.digest,
                "declaration":declaration, "granted":granted
            })).unwrap();
            let mut input = serde_json::json!({});
            let result = services.prepare(home.path(), &record, &mut input).await;
            if optional {
                result.unwrap();
                assert_eq!(input["service"]["status"], "unavailable");
                assert_eq!(input["service"]["code_executed"], false);
                assert!(input["service"]["error"]
                    .as_str()
                    .unwrap()
                    .contains("limit reached"));
            } else {
                assert!(result.unwrap_err().to_string().contains("limit reached"));
            }
            record.declaration.service.as_mut().unwrap().argv = vec!["tampered".into()];
            assert!(services
                .prepare(home.path(), &record, &mut serde_json::json!({}))
                .await
                .unwrap_err()
                .to_string()
                .contains("does not match"));
        }
        assert!(!home
            .path()
            .join(gents_store::local::home::PLUGIN_SERVICES_DIR_NAME)
            .exists());
    }

    #[nuclei::test]
    async fn invalid_readiness_and_timeout_are_failures() {
        let dir = tempfile::tempdir().unwrap();
        for command in ["echo not-json; exec sleep 60", "exec sleep 60"] {
            assert!(Service::start(
                vec!["/bin/sh".into(), "-c".into(), command.into()],
                dir.path(),
                "test",
                "test/owner",
                "test/service",
                "digest",
                1
            )
            .await
            .is_err());
        }
    }

    #[nuclei::test]
    async fn reconfiguring_install_variables_within_one_archive_replaces_the_running_service() {
        let home = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        std::fs::create_dir(source.path().join("plugins")).unwrap();
        std::fs::write(source.path().join("README.md"), "# Configurable service").unwrap();
        std::fs::write(
            source.path().join("plugins/plugin.afb"),
            gents_pack::plugin::test_fixtures::build_plugin_afb(
                gents_pack::plugin::test_fixtures::ECHO_WAT,
            ),
        )
        .unwrap();
        let declaration = serde_json::json!({
            "name": "browser_exec",
            "description": "test",
            "artifact": "plugins/plugin.afb",
            "language": "rust",
            "input_schema": {"type": "object"},
            "manifold": {
                "fs": "None",
                "net": {"OutboundHttp": ["http://127.0.0.1:${GENTS_BROWSER_WORKER_PORT:-18765}"]},
                "env": "None",
                "crypto": false,
                "child_process": true
            },
            "service": {
                "argv": [
                    "/bin/sh",
                    "-c",
                    "printf '{\"endpoint\":\"http://127.0.0.1:%s\",\"pid\":%s}\\n' \"$1\" $$$$; exec sleep 60",
                    "--",
                    "${GENTS_BROWSER_WORKER_PORT:-18765}"
                ],
                "startup_timeout_secs": 2
            }
        });
        let manifest = serde_json::json!({
            "manifest_version": 1,
            "namespace": "test",
            "name": "web",
            "version": "1.0.0",
            "description": "test",
            "authors": ["test"],
            "tags": [],
            "assets": ["README.md", "plugins/plugin.afb"],
            "plugins": [declaration]
        });
        std::fs::write(
            source.path().join("manifest.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        let (bytes, _) = gents_pack::pack::archive::pack_dir(source.path()).unwrap();
        let stored = gents_pack::pack::store::PackStore::new(home.path())
            .import(bytes.as_slice(), None)
            .unwrap();
        let make_record = |port: Option<&str>| {
            let mut record: InstalledPlugin = serde_json::from_value(serde_json::json!({
                "namespace": "test",
                "name": "browser_exec",
                "version": "1.0.0",
                "digest": "sha256:test",
                "language": "rust",
                "owner_pack_coordinate": "test/web",
                "owner_pack_digest": stored.header.digest,
                "declaration": declaration,
            }))
            .unwrap();
            if let Some(port) = port {
                record
                    .install_variables
                    .insert("GENTS_BROWSER_WORKER_PORT".into(), port.into());
            }
            record.granted = Some(
                gents_pack::plugin::authority::resolved_manifold(
                    &record.declaration,
                    &record.install_variables,
                )
                .unwrap(),
            );
            record
        };

        let services = Services::default();

        let default_record = make_record(None);
        let mut input = serde_json::json!({});
        services
            .prepare(home.path(), &default_record, &mut input)
            .await
            .unwrap();
        assert_eq!(input["service"]["endpoint"], "http://127.0.0.1:18765");
        let default_pid = input["service"]["pid"].as_i64().unwrap() as i32;

        let mut tampered = make_record(Some("19442"));
        tampered.declaration.service.as_mut().unwrap().argv = vec!["tampered".into()];
        assert!(services
            .prepare(home.path(), &tampered, &mut serde_json::json!({}))
            .await
            .unwrap_err()
            .to_string()
            .contains("does not match"));
        assert_eq!(unsafe { libc::kill(default_pid, 0) }, 0);

        for index in 0..7 {
            let filler = Service::start(
                vec![
                    "/bin/sh".into(),
                    "-c".into(),
                    "echo '{}'; exec sleep 60".into(),
                ],
                home.path(),
                "filler",
                "other/pack",
                &format!("other/service_{index}"),
                "other",
                2,
            )
            .await
            .unwrap();
            services
                .lock_state()
                .entries
                .insert(format!("other/{index}"), filler);
        }
        assert_eq!(services.lock_state().entries.len(), 8);

        let custom_record = make_record(Some("19442"));
        let mut input = serde_json::json!({});
        services
            .prepare(home.path(), &custom_record, &mut input)
            .await
            .unwrap();
        assert_eq!(input["service"]["endpoint"], "http://127.0.0.1:19442");
        let custom_pid = input["service"]["pid"].as_i64().unwrap() as i32;
        assert_ne!(custom_pid, default_pid);
        assert_ne!(unsafe { libc::kill(default_pid, 0) }, 0);
        assert_eq!(services.lock_state().entries.len(), 8);
    }

    #[nuclei::test]
    async fn pack_upgrade_with_unchanged_service_specification_replaces_running_service() {
        let home = tempfile::tempdir().unwrap();
        let declaration = serde_json::json!({
            "name": "browser_exec",
            "description": "test",
            "artifact": "plugins/plugin.afb",
            "language": "rust",
            "input_schema": {"type": "object"},
            "manifold": {
                "fs": "None",
                "net": {"OutboundHttp": ["http://127.0.0.1:${GENTS_BROWSER_WORKER_PORT:-18765}"]},
                "env": "None",
                "crypto": false,
                "child_process": true
            },
            "service": {
                "argv": [
                    "/bin/sh",
                    "-c",
                    "printf '{\"endpoint\":\"http://127.0.0.1:%s\",\"pid\":%s}\\n' \"$1\" $$$$; exec sleep 60",
                    "--",
                    "${GENTS_BROWSER_WORKER_PORT:-18765}"
                ],
                "startup_timeout_secs": 2
            }
        });
        let import_version = |version: &str| {
            let source = tempfile::tempdir().unwrap();
            std::fs::create_dir(source.path().join("plugins")).unwrap();
            std::fs::write(source.path().join("README.md"), format!("# v{version}")).unwrap();
            std::fs::write(
                source.path().join("plugins/plugin.afb"),
                gents_pack::plugin::test_fixtures::build_plugin_afb(
                    gents_pack::plugin::test_fixtures::ECHO_WAT,
                ),
            )
            .unwrap();
            let manifest = serde_json::json!({
                "manifest_version": 1,
                "namespace": "test",
                "name": "web",
                "version": version,
                "description": "test",
                "authors": ["test"],
                "tags": [],
                "assets": ["README.md", "plugins/plugin.afb"],
                "plugins": [declaration]
            });
            std::fs::write(
                source.path().join("manifest.json"),
                serde_json::to_vec(&manifest).unwrap(),
            )
            .unwrap();
            let (bytes, _) = gents_pack::pack::archive::pack_dir(source.path()).unwrap();
            let stored = gents_pack::pack::store::PackStore::new(home.path())
                .import(bytes.as_slice(), None)
                .unwrap();
            let mut record: InstalledPlugin = serde_json::from_value(serde_json::json!({
                "namespace": "test",
                "name": "browser_exec",
                "version": version,
                "digest": "sha256:test",
                "language": "rust",
                "owner_pack_coordinate": "test/web",
                "owner_pack_digest": stored.header.digest,
                "declaration": declaration,
            }))
            .unwrap();
            record.granted = Some(
                gents_pack::plugin::authority::resolved_manifold(
                    &record.declaration,
                    &record.install_variables,
                )
                .unwrap(),
            );
            (stored.header.digest, record)
        };

        let (digest_v1, record_v1) = import_version("1.0.0");
        let (digest_v2, record_v2) = import_version("2.0.0");
        assert_ne!(digest_v1, digest_v2);

        let services = Services::default();
        let mut input = serde_json::json!({});
        services
            .prepare(home.path(), &record_v1, &mut input)
            .await
            .unwrap();
        let v1_pid = input["service"]["pid"].as_i64().unwrap() as i32;

        let mut input = serde_json::json!({});
        services
            .prepare(home.path(), &record_v2, &mut input)
            .await
            .unwrap();
        let v2_pid = input["service"]["pid"].as_i64().unwrap() as i32;
        assert_ne!(v2_pid, v1_pid);
        assert_ne!(unsafe { libc::kill(v1_pid, 0) }, 0);
        let state = services.lock_state();
        assert_eq!(state.entries.len(), 1);
        assert_eq!(
            state.entries.values().next().unwrap().pack_digest,
            digest_v2
        );
    }

    async fn start_sleep_service(
        dir: &Path,
        name: &str,
        owner_pack: &str,
        plugin_coordinate: &str,
        digest: &str,
        started_seq: u64,
    ) -> (Service, i32) {
        std::fs::create_dir_all(dir).unwrap();
        let lock_file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(dir.join(OWNER_LOCK_FILE_NAME))
            .unwrap();
        lock_file.try_lock().unwrap();
        let mut service = Service::start_with_launch(ServiceLaunch {
            argv: vec![
                "/bin/sh".into(),
                "-c".into(),
                "printf '{\"pid\":%s}\\n' $$; exec sleep 60".into(),
            ],
            environment: service_environment(&afterburner_core::manifold::EnvAccess::None),
            state: dir,
            owned_state_dir: Some(dir.to_path_buf()),
            owner_lock: Some(lock_file),
            name,
            owner_pack,
            plugin_coordinate,
            digest,
            started_seq,
            timeout: 2,
            shutdown_cancel: None,
            slot_cancel: None,
        })
        .await
        .map_err(|error| match error {
            LaunchError::Cancelled => anyhow::anyhow!("cancelled"),
            LaunchError::Failed(error) => error,
        })
        .unwrap();
        let pid = service.data["pid"].as_i64().unwrap() as i32;
        assert!(!service.process.as_mut().unwrap().has_exited().unwrap());
        (service, pid)
    }

    #[nuclei::test]
    async fn recycle_shutdown_reconcile_and_sweep_manage_owned_processes_deterministically() {
        let home = tempfile::tempdir().unwrap();
        let services = Services::default();
        let svc_root = home
            .path()
            .join(gents_store::local::home::PLUGIN_SERVICES_DIR_NAME);
        let stale_dir = svc_root.join("run-stale-prev");
        let locked_dir = svc_root.join("run-live-external");
        let keep_dir = svc_root.join("persistent");
        std::fs::create_dir_all(&stale_dir).unwrap();
        std::fs::create_dir_all(&locked_dir).unwrap();
        std::fs::create_dir_all(&keep_dir).unwrap();
        let external_lock = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(locked_dir.join(OWNER_LOCK_FILE_NAME))
            .unwrap();
        external_lock.try_lock().unwrap();
        assert_eq!(services.sweep_stale_run_dirs(home.path()).await, 1);
        assert!(!stale_dir.exists());
        assert!(locked_dir.exists());
        assert!(keep_dir.exists());
        external_lock.unlock().unwrap();
        drop(external_lock);
        assert_eq!(services.sweep_stale_run_dirs(home.path()).await, 1);
        assert!(!locked_dir.exists());

        let run_a = svc_root.join("run-live-a");
        let run_b = svc_root.join("run-live-b");
        let (mut svc_a, pid_a) =
            start_sleep_service(&run_a, "test/a", "test/pack_a", "test/svc_a", "digest-a", 1).await;
        svc_a.plugin_coordinates.insert("test/svc_a_sibling".into());
        let (svc_b, pid_b) =
            start_sleep_service(&run_b, "test/b", "test/pack_b", "test/svc_b", "digest-b", 3).await;
        {
            let mut state = services.lock_state();
            state.entries.insert("k_a".into(), svc_a);
            state.entries.insert("k_b".into(), svc_b);
            let (tx_a, _) = watch::channel(false);
            let (tx_b, _) = watch::channel(false);
            let cancel_a = CancellationToken::new();
            let cancel_b = CancellationToken::new();
            state.starting.insert(
                "start_a".into(),
                StartingSlot {
                    owner_pack: "test/pack_a".into(),
                    plugin_coordinates: BTreeSet::from(["test/svc_a_sibling".into()]),
                    pack_digest: "digest-a".into(),
                    started_seq: 1,
                    invalidated: None,
                    cancel: cancel_a,
                    done: tx_a.clone(),
                    state_dir: None,
                },
            );
            state.starting.insert(
                "start_b".into(),
                StartingSlot {
                    owner_pack: "test/pack_b".into(),
                    plugin_coordinates: BTreeSet::from(["test/svc_b".into()]),
                    pack_digest: "digest-b".into(),
                    started_seq: 3,
                    invalidated: None,
                    cancel: cancel_b,
                    done: tx_b.clone(),
                    state_dir: None,
                },
            );
            tx_a.send_replace(true);
            tx_b.send_replace(true);
        }

        assert_eq!(services.recycle(Some("test/svc_a_sibling")).await, 1);
        assert_ne!(unsafe { libc::kill(pid_a, 0) }, 0);
        assert!(!run_a.exists());
        assert_eq!(unsafe { libc::kill(pid_b, 0) }, 0);
        assert!(run_b.exists());
        {
            let mut state = services.lock_state();
            assert_eq!(
                state.starting["start_a"].invalidated,
                Some(InvalidationReason::Recycle)
            );
            assert!(state.starting["start_a"].cancel.is_cancelled());
            assert!(state.starting["start_b"].invalidated.is_none());
            state.starting.remove("start_a");
        }

        assert_eq!(services.reconcile_installed(&[], 2).await, 0);
        assert_eq!(unsafe { libc::kill(pid_b, 0) }, 0);
        assert!(services.lock_state().starting["start_b"]
            .invalidated
            .is_none());

        assert_eq!(services.reconcile_installed(&[], 3).await, 1);
        assert_ne!(unsafe { libc::kill(pid_b, 0) }, 0);
        assert!(!run_b.exists());
        assert_eq!(
            services.lock_state().starting["start_b"].invalidated,
            Some(InvalidationReason::Reconcile)
        );
        assert!(services.lock_state().starting["start_b"]
            .cancel
            .is_cancelled());
        services.lock_state().starting.remove("start_b");

        assert_eq!(services.shutdown().await, 0);
        let mut record: InstalledPlugin = serde_json::from_value(serde_json::json!({
            "namespace":"test", "name":"svc_c", "version":"1", "digest":"sha256:test", "language":"rust",
            "owner_pack_coordinate":"test/pack_c", "owner_pack_digest":"digest-c",
            "declaration":{"name":"svc_c", "description":"test", "artifact":"plugin.afb", "language":"rust", "input_schema":{"type":"object"},
                "service":{"argv":["/bin/sh", "-c", "echo '{}'"], "startup_timeout_secs":1, "optional":true}}
        })).unwrap();
        let mut granted = gents_pack::plugin::Manifold::sealed();
        granted.child_process = true;
        record.granted = Some(granted);
        let mut input = serde_json::json!({});
        services
            .prepare(home.path(), &record, &mut input)
            .await
            .unwrap();
        assert_eq!(input["service"]["status"], "unavailable");
        assert!(input["service"]["error"]
            .as_str()
            .unwrap()
            .contains("shutting down"));
    }

    fn import_test_service_pack(
        home: &Path,
        version: &str,
        argv: Vec<String>,
        timeout_secs: u32,
    ) -> InstalledPlugin {
        let declaration = serde_json::json!({
            "name": "svc_tool",
            "description": "test",
            "artifact": "plugins/plugin.afb",
            "language": "rust",
            "input_schema": {"type": "object"},
            "manifold": {
                "fs": "None",
                "net": "None",
                "env": "None",
                "crypto": false,
                "child_process": true
            },
            "service": {
                "argv": argv,
                "startup_timeout_secs": timeout_secs
            }
        });
        let source = tempfile::tempdir().unwrap();
        std::fs::create_dir(source.path().join("plugins")).unwrap();
        std::fs::write(source.path().join("README.md"), format!("# v{version}")).unwrap();
        std::fs::write(
            source.path().join("plugins/plugin.afb"),
            gents_pack::plugin::test_fixtures::build_plugin_afb(
                gents_pack::plugin::test_fixtures::ECHO_WAT,
            ),
        )
        .unwrap();
        let manifest = serde_json::json!({
            "manifest_version": 1,
            "namespace": "test",
            "name": "lifecycle",
            "version": version,
            "description": "test",
            "authors": ["test"],
            "tags": [],
            "assets": ["README.md", "plugins/plugin.afb"],
            "plugins": [declaration]
        });
        std::fs::write(
            source.path().join("manifest.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        let (bytes, _) = gents_pack::pack::archive::pack_dir(source.path()).unwrap();
        let stored = gents_pack::pack::store::PackStore::new(home)
            .import(bytes.as_slice(), None)
            .unwrap();
        let mut record: InstalledPlugin = serde_json::from_value(serde_json::json!({
            "namespace": "test",
            "name": "svc_tool",
            "version": version,
            "digest": format!("sha256:test-{version}"),
            "language": "rust",
            "owner_pack_coordinate": "test/lifecycle",
            "owner_pack_digest": stored.header.digest,
            "declaration": declaration,
        }))
        .unwrap();
        record.granted = Some(
            gents_pack::plugin::authority::resolved_manifold(
                &record.declaration,
                &record.install_variables,
            )
            .unwrap(),
        );
        record
    }

    #[nuclei::test]
    async fn lease_drains_before_recycle_and_crash_survives_recycle_with_log() {
        use gents_session::exec::ownership::{ProcessIdentity, ProcessObservation};

        let home = tempfile::tempdir().unwrap();
        let record = import_test_service_pack(
            home.path(),
            "1.0.0",
            vec![
                "/bin/sh".into(),
                "-c".into(),
                "printf '{\"pid\":%s}\\n' $$$$; exec sleep 60".into(),
            ],
            2,
        );
        let services = Arc::new(Services::default());

        let mut input = serde_json::json!({});
        let lease = services
            .prepare(home.path(), &record, &mut input)
            .await
            .unwrap()
            .expect("live service lease");
        let pid1 = input["service"]["pid"].as_i64().unwrap() as i32;

        let services_for_recycle = Arc::clone(&services);
        let recycle_task = nuclei::spawn(async move { services_for_recycle.recycle(None).await });
        while services.lock_state().retiring.is_empty() {
            nuclei::task::yield_now().await;
        }
        assert!(services.lock_state().entries.is_empty());
        assert_eq!(unsafe { libc::kill(pid1, 0) }, 0);

        drop(lease);
        assert_eq!(recycle_task.join().await.unwrap(), 1);
        assert_ne!(unsafe { libc::kill(pid1, 0) }, 0);

        let mut input2 = serde_json::json!({});
        let lease2 = services
            .prepare(home.path(), &record, &mut input2)
            .await
            .unwrap()
            .expect("fresh service lease");
        let pid2 = input2["service"]["pid"].as_i64().unwrap() as i32;
        assert_ne!(pid2, pid1);
        let log_path = services
            .lock_state()
            .entries
            .values()
            .next()
            .unwrap()
            .log_path
            .clone();
        drop(lease2);

        let identity2 = ProcessIdentity::of_live(pid2).expect("live service 2");
        assert_eq!(unsafe { libc::kill(pid2, libc::SIGKILL) }, 0);
        assert_eq!(
            identity2
                .await_signalled_group_exit(Duration::from_secs(2))
                .await,
            ProcessObservation::Exited
        );
        assert_eq!(services.recycle(None).await, 1);
        assert!(
            log_path.exists(),
            "crash log must be retained across recycle"
        );

        let err = services
            .prepare(home.path(), &record, &mut serde_json::json!({}))
            .await
            .expect_err("pending crash must be reported after recycle");
        assert!(err.to_string().contains("plugin service exited"), "{err:#}");
        assert!(
            err.to_string().contains("do not replay writes blindly"),
            "{err:#}"
        );

        let mut input3 = serde_json::json!({});
        let _lease3 = services
            .prepare(home.path(), &record, &mut input3)
            .await
            .unwrap()
            .expect("post-report fresh service lease");
        assert_eq!(services.shutdown().await, 1);
    }

    #[nuclei::test]
    async fn reconcile_cancels_in_flight_readiness_and_reaps_process() {
        let home = tempfile::tempdir().unwrap();
        let fifo_path = home.path().join("started.fifo");
        let c_fifo = std::ffi::CString::new(fifo_path.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0);

        let record = import_test_service_pack(
            home.path(),
            "1.0.0",
            vec![
                "/bin/sh".into(),
                "-c".into(),
                format!(
                    "printf '%s\\n' $$$$ > '{}'; exec sleep 60",
                    fifo_path.display()
                ),
            ],
            30,
        );
        let services = Arc::new(Services::default());
        let services_for_start = Arc::clone(&services);
        let home_for_start = home.path().to_path_buf();
        let record_for_start = record.clone();
        let start_task = nuclei::spawn(async move {
            let mut input = serde_json::json!({});
            services_for_start
                .prepare(&home_for_start, &record_for_start, &mut input)
                .await
                .map(|_| ())
        });

        let fifo_read = fifo_path.clone();
        let pid_str = nuclei::task::spawn_blocking(move || std::fs::read_to_string(&fifo_read))
            .join()
            .await
            .unwrap()
            .unwrap();
        let child_pid: i32 = pid_str.trim().parse().expect("child pid");
        assert_eq!(unsafe { libc::kill(child_pid, 0) }, 0);

        let seq = services.current_seq();
        assert_eq!(services.reconcile_installed(&[], seq).await, 0);
        let start_result = start_task.join().await.unwrap();
        assert!(start_result.is_err());
        assert_ne!(unsafe { libc::kill(child_pid, 0) }, 0);
        assert!(!services.has_tracked());
    }

    #[nuclei::test]
    async fn stale_record_revalidation_does_not_displace_upgraded_service() {
        let home = tempfile::tempdir().unwrap();
        let record_v1 = import_test_service_pack(
            home.path(),
            "1.0.0",
            vec![
                "/bin/sh".into(),
                "-c".into(),
                "printf '{\"pid\":%s,\"v\":1}\\n' $$$$; exec sleep 60".into(),
            ],
            2,
        );
        let record_v2 = import_test_service_pack(
            home.path(),
            "2.0.0",
            vec![
                "/bin/sh".into(),
                "-c".into(),
                "printf '{\"pid\":%s,\"v\":2}\\n' $$$$; exec sleep 60".into(),
            ],
            2,
        );
        gents_pack::plugin::store::write_record(home.path(), &record_v1).unwrap();
        let pin = gents_pack::plugin::store::StoreReadPin::capture(home.path());
        gents_pack::plugin::store::write_record(home.path(), &record_v2).unwrap();

        let services = Services::default();
        let mut input_v2 = serde_json::json!({});
        let _lease_v2 = services
            .prepare_checked(home.path(), &record_v2, Some(&pin), None, &mut input_v2)
            .await
            .unwrap()
            .expect("v2 lease");
        let v2_pid = input_v2["service"]["pid"].as_i64().unwrap() as i32;

        let err = services
            .prepare_checked(
                home.path(),
                &record_v1,
                Some(&pin),
                None,
                &mut serde_json::json!({}),
            )
            .await
            .expect_err("stale v1 must not displace v2");
        assert!(
            err.to_string().contains("changed or was revoked"),
            "{err:#}"
        );
        assert_eq!(unsafe { libc::kill(v2_pid, 0) }, 0);
        assert_eq!(services.shutdown().await, 1);
    }

    #[nuclei::test]
    async fn reentrant_nested_call_under_retiring_lease_never_deadlocks() {
        let home = tempfile::tempdir().unwrap();
        let record_a = import_test_service_pack(
            home.path(),
            "1.0.0",
            vec![
                "/bin/sh".into(),
                "-c".into(),
                "printf '{\"pid\":%s}\\n' $$$$; exec sleep 60".into(),
            ],
            2,
        );
        let record_b = import_test_service_pack(
            home.path(),
            "2.0.0",
            vec![
                "/bin/sh".into(),
                "-c".into(),
                "printf '{\"pid\":%s,\"v\":2}\\n' $$$$; exec sleep 60".into(),
            ],
            2,
        );
        let services = Arc::new(Services::default());

        let mut parent_input = serde_json::json!({});
        let parent_lease = services
            .prepare(home.path(), &record_a, &mut parent_input)
            .await
            .unwrap()
            .expect("parent lease");
        let parent_pid = parent_input["service"]["pid"].as_i64().unwrap() as i32;

        let services_for_recycle = Arc::clone(&services);
        let recycle_task = nuclei::spawn(async move { services_for_recycle.recycle(None).await });
        while services.lock_state().retiring.is_empty() {
            nuclei::task::yield_now().await;
        }

        // Propagate parent's lease into the child ToolCallEnvelope (as executor.rs does).
        let child_envelope =
            parent_lease.extend_envelope(gents_loop::tool::ToolCallEnvelope::default());

        // Same-key nested call reuses the ancestor's live service immediately without deadlocking.
        let mut same_key_input = serde_json::json!({});
        let child_lease = services
            .prepare_checked(
                home.path(),
                &record_a,
                None,
                Some(&child_envelope),
                &mut same_key_input,
            )
            .await
            .unwrap()
            .expect("nested same-key lease");
        assert_eq!(
            same_key_input["service"]["pid"].as_i64().unwrap() as i32,
            parent_pid
        );
        drop(child_lease);

        // Different-key nested call in the same pack fails fast rather than deadlocking on retiring.
        let mut diff_key_input = serde_json::json!({});
        let err = services
            .prepare_checked(
                home.path(),
                &record_b,
                None,
                Some(&child_envelope),
                &mut diff_key_input,
            )
            .await
            .expect_err("different-key nested call on retiring pack must fail fast");
        assert!(
            err.to_string().contains("outer call holds an active lease"),
            "{err:#}"
        );

        // Dropping parent's lease lets recycle finish cleanly and reap the old service.
        drop(parent_lease);
        assert_eq!(recycle_task.join().await.unwrap(), 1);
        assert_ne!(unsafe { libc::kill(parent_pid, 0) }, 0);
    }

    #[nuclei::test]
    async fn stale_reconcile_preserves_newer_pending_crash_and_sweep_cleans_locked_staging() {
        use gents_session::exec::ownership::{ProcessIdentity, ProcessObservation};

        let home = tempfile::tempdir().unwrap();
        let svc_root = home
            .path()
            .join(gents_store::local::home::PLUGIN_SERVICES_DIR_NAME);
        let crashed_staging = svc_root.join(".staging-crashed");
        let fresh_staging = svc_root.join(".staging-brand-new");
        std::fs::create_dir_all(&crashed_staging).unwrap();
        std::fs::create_dir_all(&fresh_staging).unwrap();
        std::fs::write(crashed_staging.join(OWNER_LOCK_FILE_NAME), b"").unwrap();

        let services = Services::default();
        assert_eq!(services.sweep_stale_run_dirs(home.path()).await, 1);
        assert!(
            !crashed_staging.exists(),
            "unlocked crashed .staging-* must be swept"
        );
        assert!(
            fresh_staging.exists(),
            ".staging-* without lock file yet must be skipped"
        );

        let before_seq = services.current_seq();
        let record = import_test_service_pack(
            home.path(),
            "1.0.0",
            vec![
                "/bin/sh".into(),
                "-c".into(),
                "printf '{\"pid\":%s}\\n' $$$$; exec sleep 60".into(),
            ],
            2,
        );
        let mut input = serde_json::json!({});
        let lease = services
            .prepare(home.path(), &record, &mut input)
            .await
            .unwrap()
            .expect("live lease");
        let pid = input["service"]["pid"].as_i64().unwrap() as i32;
        drop(lease);

        let identity = ProcessIdentity::of_live(pid).expect("live service");
        assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
        assert_eq!(
            identity
                .await_signalled_group_exit(Duration::from_secs(2))
                .await,
            ProcessObservation::Exited
        );
        assert_eq!(services.recycle(None).await, 1);

        // Stale reconcile with observed_before_seq < started_seq must NOT drop the newer crash report.
        assert_eq!(services.reconcile_installed(&[], before_seq).await, 0);
        let err = services
            .prepare(home.path(), &record, &mut serde_json::json!({}))
            .await
            .expect_err("newer pending crash must survive stale reconcile");
        assert!(err.to_string().contains("plugin service exited"), "{err:#}");
    }

    #[nuclei::test]
    async fn sweep_stale_run_dirs_terminates_orphaned_process_from_crashed_owner() {
        let home = tempfile::tempdir().unwrap();
        let root = home
            .path()
            .join(gents_store::local::home::PLUGIN_SERVICES_DIR_NAME);
        let stale = root.join("run-orphaned-worker");
        std::fs::create_dir_all(&stale).unwrap();
        std::fs::write(stale.join(OWNER_LOCK_FILE_NAME), b"").unwrap();

        let mut command = nuclei::process::Command::new("/bin/sh");
        command
            .args(["-c", "exec sleep 60"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        std::os::unix::process::CommandExt::process_group(command.as_std_mut(), 0);
        let mut child = gents_store::native_spawn::spawn_nuclei(&mut command).unwrap();
        let pid = i32::try_from(child.id()).unwrap();
        let identity = ProcessIdentity::of_live(pid).expect("live orphan process");
        record_service_process_identity(&stale, &identity);

        let services = Services::default();
        assert_eq!(services.sweep_stale_run_dirs(home.path()).await, 1);
        assert!(!stale.exists(), "stale run dir must be removed");
        assert!(
            service_process_store(&root)
                .read("run-orphaned-worker")
                .is_none(),
            "host process record must be removed after reaping"
        );
        let _ = nuclei::time::timeout(gents_store::test_support::STALL_CEILING, child.wait()).await;
        assert_eq!(
            identity
                .await_signalled_group_exit(gents_store::test_support::STALL_CEILING)
                .await,
            ProcessObservation::Exited,
            "orphaned process group must be terminated during startup sweep"
        );
    }

    #[nuclei::test]
    async fn sweep_stale_run_dirs_refuses_unsafe_group_record() {
        let home = tempfile::tempdir().unwrap();
        let root = home
            .path()
            .join(gents_store::local::home::PLUGIN_SERVICES_DIR_NAME);
        let stale = root.join("run-unsafe-group");
        std::fs::create_dir_all(&stale).unwrap();
        std::fs::write(stale.join(OWNER_LOCK_FILE_NAME), b"").unwrap();

        let self_pid = std::process::id() as i32;
        let self_identity = ProcessIdentity::of_live(self_pid).expect("current process identity");
        assert!(!self_identity.is_safe_own_group());
        record_service_process_identity(&stale, &self_identity);

        let services = Services::default();
        assert_eq!(services.sweep_stale_run_dirs(home.path()).await, 0);
        assert!(
            stale.is_dir(),
            "unsafe recorded process group must neither be signalled nor have its dir deleted"
        );
    }

    #[nuclei::test]
    async fn prune_diagnostic_run_dirs_bounds_repeated_startup_failures() {
        let home = tempfile::tempdir().unwrap();
        let root = home
            .path()
            .join(gents_store::local::home::PLUGIN_SERVICES_DIR_NAME);
        std::fs::create_dir_all(&root).unwrap();
        let mut dirs = Vec::new();
        for idx in 0..7u64 {
            let dir = root.join(format!("run-fail-{idx}"));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("service.stderr.log"), b"bind failed").unwrap();
            let time = std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + idx * 10);
            let times = std::fs::FileTimes::new().set_modified(time);
            std::fs::File::open(&dir).unwrap().set_times(times).unwrap();
            dirs.push(dir);
        }

        let services = Services::default();
        let removed = services.prune_diagnostic_run_dirs(home.path()).await;
        assert_eq!(
            removed,
            7 - crate::service_lifecycle::DIAGNOSTIC_RUN_DIR_LIMIT
        );
        for dir in &dirs[..3] {
            assert!(!dir.exists(), "older diagnostic run dir must be pruned");
        }
        for dir in &dirs[3..] {
            assert!(dir.is_dir(), "newest diagnostic run dirs must be kept");
        }
    }
}
