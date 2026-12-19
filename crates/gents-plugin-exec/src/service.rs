use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use anyhow::{Context, Result};
use nuclei::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use nuclei::sync::{watch, CancellationToken};
use nuclei::task::JoinSet;
use rapidhash::{HashMapExt, RapidHashMap, RapidHashSet};
use serde_json::Value;

use crate::service_lifecycle::{
    prepare_decision, publish_decision, reconcile_decision, state_dir_disposition, CachedEntry,
    InstalledState, PrepareAction, PublishAction, ReconcileAction, RuntimePhase,
    StateDirDisposition,
};
use gents_pack::plugin::store::InstalledPlugin;
use gents_session::exec::{
    spawn_managed_process, ManagedExecKind, ManagedProcess, SpawnManagedProcessRequest,
};

const MAX_MANAGED_SERVICES: usize = 8;
const OWNER_LOCK_FILE_NAME: &str = ".owner.lock";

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

struct StartingSlot {
    plugin_coordinate: String,
    pack_digest: String,
    started_seq: u64,
    invalidated: bool,
    done: watch::Sender<bool>,
}

struct ServicesState {
    phase: RuntimePhase,
    seq: u64,
    entries: BTreeMap<String, Service>,
    starting: RapidHashMap<String, StartingSlot>,
}

impl Default for ServicesState {
    fn default() -> Self {
        Self {
            phase: RuntimePhase::Active,
            seq: 0,
            entries: BTreeMap::new(),
            starting: RapidHashMap::new(),
        }
    }
}

#[derive(Default)]
pub struct Services {
    state: StdMutex<ServicesState>,
    shutdown_cancel: CancellationToken,
}

struct StartGuard<'a> {
    state: &'a StdMutex<ServicesState>,
    key: String,
    done: Option<watch::Sender<bool>>,
}

impl Drop for StartGuard<'_> {
    fn drop(&mut self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.starting.remove(&self.key);
        drop(state);
        if let Some(done) = self.done.take() {
            let _ = done.send(true);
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
) -> Vec<String> {
    entries
        .iter()
        .filter(|(existing_key, service)| {
            (service.owner_pack == owner && service.pack_digest != digest)
                || (service.plugin_coordinates.contains(plugin_coordinate)
                    && existing_key.as_str() != key)
        })
        .map(|(k, _)| k.clone())
        .collect()
}

fn observe_cached_entry(
    entries: &mut BTreeMap<String, Service>,
    key: &str,
    digest: &str,
) -> Result<(CachedEntry, bool)> {
    let Some(service) = entries.get_mut(key) else {
        return Ok((CachedEntry::Absent, false));
    };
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
    Ok((cached, spec_matches))
}

fn drain_keys(entries: &mut BTreeMap<String, Service>, keys: &[String]) -> Vec<Service> {
    keys.iter().filter_map(|k| entries.remove(k)).collect()
}

async fn retire_all(services: Vec<Service>, clean: bool) {
    if services.is_empty() {
        return;
    }
    let mut set = JoinSet::new();
    for mut service in services {
        set.spawn(async move {
            service.retire(clean).await;
        });
    }
    while set.join_next().await.is_some() {}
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

struct MaterializedStart<'a> {
    home: &'a Path,
    archive: gents_pack::pack::archive::PackArchive,
    record: &'a InstalledPlugin,
    declaration: &'a gents_pack::pack::PluginService,
    key: &'a str,
    owner: &'a str,
    plugin_coordinate: &'a str,
    digest: &'a str,
    started_seq: u64,
    shutdown_cancel: &'a CancellationToken,
}

async fn spawn_materialized(params: MaterializedStart<'_>) -> Result<Service> {
    let home_owned = params.home.to_path_buf();
    let archive = params.archive;
    let (state, pack, owner_lock) =
        nuclei::task::spawn_blocking(move || -> Result<(PathBuf, PathBuf, std::fs::File)> {
            let root = home_owned.join(gents_store::local::home::PLUGIN_SERVICES_DIR_NAME);
            std::fs::create_dir_all(&root)?;
            let state = tempfile::Builder::new()
                .prefix("run-")
                .tempdir_in(root)?
                .keep();
            let lock_file = std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(false)
                .open(state.join(OWNER_LOCK_FILE_NAME))?;
            lock_file
                .try_lock()
                .context("locking new plugin service run directory")?;
            let pack = state.join("pack");
            gents_pack::pack::materialize::materialize(&archive, &pack)?;
            Ok((state, pack, lock_file))
        })
        .join()
        .await
        .map_err(|error| anyhow::anyhow!("materializing plugin service task failed: {error}"))??;
    if params.shutdown_cancel.is_cancelled() {
        drop(owner_lock);
        remove_dir_clean(state).await;
        anyhow::bail!("runtime is shutting down; managed plugin service startup cancelled");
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
    let state_for_cancel = state.clone();
    let launch_fut = Service::start_with_launch(ServiceLaunch {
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
    });
    let started = nuclei::select! {
        biased;
        () = params.shutdown_cancel.cancelled() => {
            remove_dir_clean(state_for_cancel).await;
            anyhow::bail!("runtime is shutting down; managed plugin service startup cancelled");
        }
        res = launch_fut => res,
    };
    started.with_context(|| {
        format!(
            "starting plugin service {}; state retained at {}. The tool request was not sent to the service",
            params.key,
            state.display()
        )
    })
}

enum SlotPlan {
    Wait(watch::Receiver<bool>),
    Reuse {
        data: Value,
        obsolete: Vec<Service>,
    },
    ReportExited {
        process: Option<Box<ManagedProcess>>,
        log_path: PathBuf,
        done_tx: watch::Sender<bool>,
    },
    NeedsArchive,
    RejectShuttingDown,
    RejectCapacity,
    Start {
        started_seq: u64,
        done_tx: watch::Sender<bool>,
        obsolete: Vec<Service>,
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
        !state.entries.is_empty() || !state.starting.is_empty()
    }

    pub fn current_seq(&self) -> u64 {
        self.lock_state().seq
    }

    fn plan_slot(
        &self,
        owner: &str,
        digest: &str,
        plugin_coordinate: &str,
        key: &str,
        reserve_on_start: bool,
    ) -> Result<SlotPlan> {
        let mut state = self.lock_state();
        if let Some(in_flight) = state.starting.get(key) {
            return Ok(SlotPlan::Wait(in_flight.done.subscribe()));
        }
        let obsolete = obsolete_keys(&state.entries, owner, digest, plugin_coordinate, key);
        let (cached, spec_matches) = observe_cached_entry(&mut state.entries, key, digest)?;
        let has_capacity = state.entries.len().saturating_sub(obsolete.len())
            + state.starting.len()
            < MAX_MANAGED_SERVICES;
        match prepare_decision(state.phase, cached, spec_matches, has_capacity) {
            PrepareAction::RejectShuttingDown => Ok(SlotPlan::RejectShuttingDown),
            PrepareAction::Reuse => {
                let service = state.entries.get_mut(key).expect("checked present");
                service
                    .plugin_coordinates
                    .insert(plugin_coordinate.to_owned());
                let data = service.data.clone();
                let retired = drain_keys(&mut state.entries, &obsolete);
                Ok(SlotPlan::Reuse {
                    data,
                    obsolete: retired,
                })
            }
            PrepareAction::ReportExited => {
                let service = state.entries.get_mut(key).expect("checked present");
                let log_path = service.log_path.clone();
                let process = service.process.take();
                let started_seq = service.started_seq;
                let (done_tx, _) = watch::channel(false);
                state.starting.insert(
                    key.to_owned(),
                    StartingSlot {
                        plugin_coordinate: plugin_coordinate.to_owned(),
                        pack_digest: digest.to_owned(),
                        started_seq,
                        invalidated: true,
                        done: done_tx.clone(),
                    },
                );
                Ok(SlotPlan::ReportExited {
                    process: process.map(Box::new),
                    log_path,
                    done_tx,
                })
            }
            PrepareAction::RejectCapacity if reserve_on_start => Ok(SlotPlan::RejectCapacity),
            PrepareAction::Start if reserve_on_start => {
                state.seq = state.seq.saturating_add(1);
                let started_seq = state.seq;
                let (done_tx, _) = watch::channel(false);
                state.starting.insert(
                    key.to_owned(),
                    StartingSlot {
                        plugin_coordinate: plugin_coordinate.to_owned(),
                        pack_digest: digest.to_owned(),
                        started_seq,
                        invalidated: false,
                        done: done_tx.clone(),
                    },
                );
                let retired = drain_keys(&mut state.entries, &obsolete);
                Ok(SlotPlan::Start {
                    started_seq,
                    done_tx,
                    obsolete: retired,
                })
            }
            PrepareAction::Start | PrepareAction::RejectCapacity => Ok(SlotPlan::NeedsArchive),
        }
    }

    async fn await_in_flight(&self, mut rx: watch::Receiver<bool>) -> bool {
        nuclei::select! {
            biased;
            () = self.shutdown_cancel.cancelled() => false,
            _ = rx.wait_for(|done| *done) => true,
        }
    }

    async fn finish_exited(
        &self,
        key: &str,
        process: Option<Box<ManagedProcess>>,
        log_path: PathBuf,
        done_tx: watch::Sender<bool>,
        optional: bool,
        input: &mut serde_json::Map<String, Value>,
    ) -> Result<()> {
        let _guard = StartGuard {
            state: &self.state,
            key: key.to_owned(),
            done: Some(done_tx),
        };
        if let Some(mut process) = process {
            process.terminate().await;
        }
        let removed = {
            let mut state = self.lock_state();
            if state.entries.get(key).is_some_and(|s| s.process.is_none()) {
                state.entries.remove(key)
            } else {
                None
            }
        };
        if let Some(mut service) = removed {
            service.retire(false).await;
        }
        let error = anyhow::anyhow!(
            "plugin service exited; inspect {} and retry or restart the runtime. Previous actions may have executed; do not replay writes blindly",
            log_path.display()
        );
        optional_start(Err(error), optional, input).map(|_| ())
    }

    async fn start_and_publish(
        &self,
        params: MaterializedStart<'_>,
        done_tx: watch::Sender<bool>,
        obsolete: Vec<Service>,
        input: &mut serde_json::Map<String, Value>,
    ) -> Result<()> {
        let optional = params.declaration.optional;
        let key = params.key.to_owned();
        let guard = StartGuard {
            state: &self.state,
            key: key.clone(),
            done: Some(done_tx),
        };
        retire_all(obsolete, true).await;
        let started = spawn_materialized(params).await;
        let Some(service) = optional_start(started, optional, input)? else {
            return Ok(());
        };
        let published = {
            let mut state = self.lock_state();
            let reservation_valid = state
                .starting
                .get(&key)
                .is_some_and(|slot| !slot.invalidated);
            match publish_decision(state.phase, reservation_valid) {
                PublishAction::Publish => {
                    let data = service.data.clone();
                    state.entries.insert(key, service);
                    Ok(data)
                }
                PublishAction::DiscardAndTerminate => Err(service),
            }
        };
        match published {
            Ok(data) => {
                drop(guard);
                input.insert("service".into(), data);
                Ok(())
            }
            Err(mut discarded) => {
                discarded.retire(true).await;
                drop(guard);
                optional_start(
                    Err(anyhow::anyhow!(
                        "plugin service was recycled or runtime is shutting down during startup"
                    )),
                    optional,
                    input,
                )
                .map(|_| ())
            }
        }
    }

    pub async fn prepare(
        &self,
        home: &Path,
        record: &InstalledPlugin,
        input: &mut Value,
    ) -> Result<()> {
        let Some(declaration) = &record.declaration.service else {
            return Ok(());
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
            return Ok(());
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

        loop {
            match self.plan_slot(owner, digest, &plugin_coordinate, &key, false)? {
                SlotPlan::Wait(rx) => {
                    if !self.await_in_flight(rx).await {
                        return shutdown_unavailable(declaration.optional, input);
                    }
                    continue;
                }
                SlotPlan::RejectShuttingDown => {
                    return shutdown_unavailable(declaration.optional, input);
                }
                SlotPlan::Reuse { data, obsolete } => {
                    retire_all(obsolete, true).await;
                    input.insert("service".into(), data);
                    return Ok(());
                }
                SlotPlan::ReportExited {
                    process,
                    log_path,
                    done_tx,
                } => {
                    return self
                        .finish_exited(
                            &key,
                            process,
                            log_path,
                            done_tx,
                            declaration.optional,
                            input,
                        )
                        .await;
                }
                SlotPlan::NeedsArchive => {}
                SlotPlan::RejectCapacity | SlotPlan::Start { .. } => unreachable!(),
            }

            let archive = verify_service_archive(home, digest, &record.declaration).await?;
            match self.plan_slot(owner, digest, &plugin_coordinate, &key, true)? {
                SlotPlan::Wait(rx) => {
                    if !self.await_in_flight(rx).await {
                        return shutdown_unavailable(declaration.optional, input);
                    }
                }
                SlotPlan::RejectShuttingDown => {
                    return shutdown_unavailable(declaration.optional, input);
                }
                SlotPlan::Reuse { data, obsolete } => {
                    retire_all(obsolete, true).await;
                    input.insert("service".into(), data);
                    return Ok(());
                }
                SlotPlan::ReportExited {
                    process,
                    log_path,
                    done_tx,
                } => {
                    return self
                        .finish_exited(
                            &key,
                            process,
                            log_path,
                            done_tx,
                            declaration.optional,
                            input,
                        )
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
                    .map(|_| ());
                }
                SlotPlan::Start {
                    started_seq,
                    done_tx,
                    obsolete,
                } => {
                    return self
                        .start_and_publish(
                            MaterializedStart {
                                home,
                                archive,
                                record,
                                declaration,
                                key: &key,
                                owner,
                                plugin_coordinate: &plugin_coordinate,
                                digest,
                                started_seq,
                                shutdown_cancel: &self.shutdown_cancel,
                            },
                            done_tx,
                            obsolete,
                            input,
                        )
                        .await;
                }
                SlotPlan::NeedsArchive => unreachable!(),
            }
        }
    }

    /// Explicitly retire matching cached services and invalidate matching
    /// in-flight startups without disturbing unrelated plugins.
    pub async fn recycle(&self, plugin_coordinate: Option<&str>) -> usize {
        let drained: Vec<Service> = {
            let mut state = self.lock_state();
            for slot in state.starting.values_mut() {
                if plugin_coordinate.is_none_or(|target| slot.plugin_coordinate == target) {
                    slot.invalidated = true;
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
            drain_keys(&mut state.entries, &keys)
        };
        let count = drained.len();
        retire_all(drained, true).await;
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
        let drained: Vec<Service> = {
            let mut state = self.lock_state();
            let phase = state.phase;
            for (key, slot) in &mut state.starting {
                if slot.started_seq > observed_before_seq {
                    continue;
                }
                let coords = BTreeSet::from([slot.plugin_coordinate.clone()]);
                let installed_state = classify_installed(&desired, &coords, &slot.pack_digest, key);
                if reconcile_decision(phase, installed_state) == ReconcileAction::Retire {
                    slot.invalidated = true;
                }
            }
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
            drain_keys(&mut state.entries, &to_retire)
        };
        let count = drained.len();
        retire_all(drained, true).await;
        count
    }

    /// Transition to shutting down, invalidate and await in-flight startups,
    /// and gracefully terminate every owned service process group and run dir.
    pub async fn shutdown(&self) -> usize {
        let (drained, in_flight_waiters): (Vec<Service>, Vec<watch::Receiver<bool>>) = {
            let mut state = self.lock_state();
            state.phase = RuntimePhase::ShuttingDown;
            let waiters = state
                .starting
                .values_mut()
                .map(|slot| {
                    slot.invalidated = true;
                    slot.done.subscribe()
                })
                .collect();
            let keys: Vec<String> = state.entries.keys().cloned().collect();
            (drain_keys(&mut state.entries, &keys), waiters)
        };
        self.shutdown_cancel.cancel();
        let count = drained.len();
        retire_all(drained, true).await;
        for mut rx in in_flight_waiters {
            let _ = rx.wait_for(|done| *done).await;
        }
        count
    }

    /// Sweep orphaned `plugin-services/run-*` directories whose advisory owner
    /// lock is not held by any live process.
    pub async fn sweep_stale_run_dirs(&self, home: &Path) -> usize {
        let active_dirs: RapidHashSet<PathBuf> = {
            let state = self.lock_state();
            state
                .entries
                .values()
                .filter_map(|service| service.state_dir.clone())
                .collect()
        };
        let root = home.join(gents_store::local::home::PLUGIN_SERVICES_DIR_NAME);
        nuclei::task::spawn_blocking(move || {
            let Ok(entries) = std::fs::read_dir(&root) else {
                return 0;
            };
            let mut removed = 0usize;
            for entry in entries.flatten() {
                let path = entry.path();
                let is_run_dir = entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.starts_with("run-"))
                    && path.is_dir();
                if !is_run_dir || active_dirs.contains(&path) {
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
                    drop(lock_file);
                }
                if let Err(error) = std::fs::remove_dir_all(&path) {
                    tracing::warn!(path = %path.display(), %error, "failed removing stale plugin service run directory");
                } else {
                    removed += 1;
                }
            }
            removed
        })
        .join()
        .await
        .unwrap_or(0)
    }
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
}

impl Service {
    async fn terminate(&mut self) {
        if let Some(mut process) = self.process.take() {
            process.terminate().await;
        }
    }

    async fn retire(&mut self, clean: bool) {
        self.terminate().await;
        self._owner_lock = None;
        if state_dir_disposition(clean) == StateDirDisposition::Remove {
            if let Some(dir) = self.state_dir.take() {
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
        })
        .await
    }

    async fn start_with_launch(launch: ServiceLaunch<'_>) -> Result<Self> {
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
        .map_err(anyhow::Error::msg)?;
        let stdout = process
            .stdout
            .take()
            .context("service stdout unavailable")?;
        let mut stderr = process
            .stderr
            .take()
            .context("service stderr unavailable")?;
        let tail = Arc::new(StdMutex::new(Vec::new()));
        let captured = tail.clone();
        let log_path = state.join("service.stderr.log");
        let mut log = nuclei::fs::File::create(&log_path).await?;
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
        };
        let mut reader = BufReader::new(stdout);
        let ready = nuclei::time::timeout(Duration::from_secs(u64::from(timeout)), async {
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
        })
        .await
        .context("service readiness timed out")
        .and_then(|result| result);
        match ready {
            Ok(value) => service.data = value,
            Err(error) => {
                service.terminate().await;
                let detail = String::from_utf8_lossy(&tail.lock().unwrap()).into_owned();
                anyhow::bail!("{error:#}; service stderr: {detail}");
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
        assert!(services.lock_state().entries[&key].process.is_none());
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
        })
        .await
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
            state.starting.insert(
                "start_a".into(),
                StartingSlot {
                    plugin_coordinate: "test/svc_a_sibling".into(),
                    pack_digest: "digest-a".into(),
                    started_seq: 1,
                    invalidated: false,
                    done: tx_a,
                },
            );
            state.starting.insert(
                "start_b".into(),
                StartingSlot {
                    plugin_coordinate: "test/svc_b".into(),
                    pack_digest: "digest-b".into(),
                    started_seq: 3,
                    invalidated: false,
                    done: tx_b,
                },
            );
        }

        assert_eq!(services.recycle(Some("test/svc_a_sibling")).await, 1);
        assert_ne!(unsafe { libc::kill(pid_a, 0) }, 0);
        assert!(!run_a.exists());
        assert_eq!(unsafe { libc::kill(pid_b, 0) }, 0);
        assert!(run_b.exists());
        {
            let mut state = services.lock_state();
            assert!(state.starting["start_a"].invalidated);
            assert!(!state.starting["start_b"].invalidated);
            state.starting.remove("start_a");
        }

        assert_eq!(services.reconcile_installed(&[], 2).await, 0);
        assert_eq!(unsafe { libc::kill(pid_b, 0) }, 0);
        assert!(!services.lock_state().starting["start_b"].invalidated);

        assert_eq!(services.reconcile_installed(&[], 3).await, 1);
        assert_ne!(unsafe { libc::kill(pid_b, 0) }, 0);
        assert!(!run_b.exists());
        assert!(services.lock_state().starting["start_b"].invalidated);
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
}
