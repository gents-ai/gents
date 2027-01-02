use std::path::{Path, PathBuf};

mod custody;
mod init_config;
mod lock;
mod retire;
#[cfg(feature = "http-server")]
mod served;
mod test_guard;

pub use custody::{
    load_home_node_identity, load_recorded_home_identity, HomeNodeIdentityError, RecordedCustody,
};
pub use init_config::{
    default_key_path, ensure_home_identity_can_serve, init_config_path, keys_dir,
    normalize_registry, read_init_config, recorded_client_identity, recorded_registry,
    write_init_config, StoredInitConfig, KEYCHAIN_IDENTITY_BACKEND,
    SECURE_ENCLAVE_IDENTITY_BACKEND, SYSTEM_KEYCHAIN_IDENTITY_BACKEND,
};
pub use lock::{
    acquire_home_store, acquire_store, acquire_store_as, acquire_store_at,
    is_runtime_startup_reserved, lock_home_store, lock_home_store_as, lock_store, lock_store_as,
    lock_store_at, reserve_runtime_startup, try_store, wait_for_engine_release,
    wait_for_engine_release_within, wait_for_runtime_startup, wait_for_store_release,
    RuntimeStartupReservation, StoreAttempt, StoreHolder, StoreHolderKind, StoreLock,
    StoreLockHeld, StoreRelease, STORE_RELEASE_WAIT,
};
pub use retire::{
    archive_preflight, home_entries, retire_entries, HomeEntries, RetireDisposition, RetireGroup,
};
#[cfg(feature = "http-server")]
pub use served::{
    agent_routes, HomeRoutes, HomeServing, NodeConfigure, NodeProjection, ServedHome,
    ServedHomeError, ServedNode,
};
pub use test_guard::refuse_real_gents_home;
const INIT_CONFIG_FILE_NAME: &str = "init.json";

#[derive(Debug, thiserror::Error)]
pub enum HomeError {
    #[error("unable to resolve the user's home directory; pass --home")]
    HomeDirUnresolved,
    #[error("cannot resolve the OS account's home directory")]
    AccountHomeUnresolved,
    #[error("reading the remembered home file {}", path.display())]
    RememberedHomeRead {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("the remembered home file {} must hold one absolute path", path.display())]
    RememberedHomeInvalid { path: PathBuf },
    #[error("writing the remembered home file {}", path.display())]
    RememberedHomeWrite {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error(transparent)]
    LockHeld(#[from] StoreLockHeld),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("resolving data directory {}", path.display())]
    ResolveDataDir {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("data directory {} cannot be the filesystem root", path.display())]
    DataDirRoot { path: PathBuf },
    #[error("resolving {}", path.display())]
    ResolveParent {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("inspecting data directory {}", path.display())]
    InspectDataDir {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("opening runtime lock {}", path.display())]
    OpenLock {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("inspecting runtime lock {}", path.display())]
    InspectLock {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("runtime lock {} is not a regular file", path.display())]
    LockNotRegular { path: PathBuf },
    #[error("runtime startup waiter stopped before completing")]
    StartupWaiterStopped(#[source] nuclei::sync::oneshot::error::RecvError),
    #[error("starting runtime startup waiter")]
    StartStartupWaiter(#[source] std::io::Error),
    #[error("resolving runtime home {}", path.display())]
    ResolveRuntimeHome {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error(
        "a Gents runtime startup or update is currently in progress on {}. Try again once it finishes",
        home.display()
    )]
    RuntimeStarting { home: PathBuf },
    #[error("reserving runtime startup")]
    ReserveStartup(#[source] std::io::Error),
    #[error("store release waiter stopped before completing")]
    ReleaseWaiterStopped(#[source] nuclei::sync::oneshot::error::RecvError),
    #[error("starting store release waiter")]
    StartReleaseWaiter(#[source] std::io::Error),
    #[error("joining the store release waiter stopped: {0}")]
    JoinReleaseWaiter(String),
    #[error("waiting for store lock {}", path.display())]
    WaitForLock {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error(
        "the store at {} is still held by a node this process stopped; restart the process to release it",
        path.display()
    )]
    EngineStillOpen { path: PathBuf },
    #[error("locking {}", path.display())]
    Lock {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("creating home directory {}", path.display())]
    CreateHome {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("encoding local init config JSON")]
    EncodeInitConfig(#[source] serde_json::Error),
    #[error("staging init config {}", path.display())]
    StageInitConfig {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("writing init config {}", path.display())]
    WriteInitConfig {
        path: PathBuf,
        #[source]
        source: Box<tempfile::PersistError>,
    },
    #[error("reading init config {}", path.display())]
    ReadInitConfig {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("decoding init config {}", path.display())]
    DecodeInitConfig {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error(
        "home {} uses the {SECURE_ENCLAVE_IDENTITY_BACKEND} identity backend, whose key cannot own the served node's access control; re-initialize the home with a file, {KEYCHAIN_IDENTITY_BACKEND}, or {SYSTEM_KEYCHAIN_IDENTITY_BACKEND} identity (`gents init --home {} --dangerously-overwrite --identity-backend file`) to serve it",
        home.display(),
        home.display()
    )]
    SecureEnclaveHome { home: PathBuf },
    #[error("listing home {}", home.display())]
    ListHome {
        home: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("backup {} has no parent directory", backup.display())]
    BackupWithoutParent { backup: PathBuf },
    #[error("inspecting {}", path.display())]
    Inspect {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("{} is on a different filesystem than the backup location {}; nothing was changed", entry.display(), parent.display())]
    CrossFilesystem { entry: PathBuf, parent: PathBuf },
    #[error("creating backup {}", path.display())]
    CreateBackup {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("creating {}", path.display())]
    CreateDirectory {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("{} has no file name to archive", path.display())]
    NoFileName { path: PathBuf },
    #[error("moving {} to {}", from.display(), to.display())]
    Move {
        from: PathBuf,
        to: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("archiving was rolled back; nothing was moved")]
    ArchiveRolledBack {
        #[source]
        source: Box<HomeError>,
    },
    #[error("archiving failed and these entries could not be moved back: {entries}")]
    ArchiveUnrestored {
        entries: String,
        #[source]
        source: Box<HomeError>,
    },
    #[error("deleting stopped after deleting [{removed}]")]
    DeleteStopped {
        removed: String,
        #[source]
        source: Box<HomeError>,
    },
    #[error("deleting {} failed after deleting [{removed}]", path.display())]
    DeleteFailed {
        path: PathBuf,
        removed: String,
        #[source]
        source: std::io::Error,
    },
}

impl HomeError {
    pub fn lock_held(&self) -> Option<&StoreLockHeld> {
        match self {
            Self::LockHeld(held) => Some(held),
            _ => None,
        }
    }
}

/// The store lock contention anywhere in an application error's chain,
/// including through the owners that wrap [`HomeError`] transparently.
pub fn store_lock_held<'a>(
    error: &'a (dyn std::error::Error + 'static),
) -> Option<&'a StoreLockHeld> {
    use gents_protocol::error_chain::as_owner;
    gents_protocol::error_chain::find_map_source(error, |cause| {
        as_owner::<StoreLockHeld>(cause)
            .or_else(|| as_owner::<HomeError>(cause)?.lock_held())
            .or_else(|| as_owner::<crate::local::store_key::StoreKeyError>(cause)?.lock_held())
    })
}

type Result<T, E = HomeError> = std::result::Result<T, E>;

/// The folder `gents` opens with no `--home`: the remembered folder, else
/// `~/.gents` (Lean `HomeResolution.resolve`).
pub fn default_home_dir() -> Result<PathBuf> {
    let home = default_home_from(dirs::config_dir().as_deref(), dirs::home_dir().as_deref())?;
    refuse_real_gents_home(&home, "--home");
    Ok(home)
}

/// The OS account record's home, which no environment setting moves, and `HOME`'s.
pub fn account_homes() -> Result<Vec<PathBuf>> {
    #[cfg(unix)]
    let mut homes = vec![account_record_home()?];
    #[cfg(not(unix))]
    let mut homes = Vec::new();
    homes.extend(dirs::home_dir());
    Ok(homes)
}

/// Each account's `~/.gents` and the home the operator's commands open without `--home`: the
/// homes agents are kept from though the runtime at hand serves none of them. An unreadable
/// remembered file is an error rather than a home left unguarded.
#[cfg(not(any(test, feature = "test-home-guard")))]
pub fn standard_home_dirs(accounts: &[PathBuf]) -> Result<Vec<PathBuf>> {
    Ok(accounts
        .iter()
        .map(|account| account.join(".gents"))
        .chain(Some(default_home_dir()?))
        .collect())
}

/// A test build's standard home is one of its own.
#[cfg(any(test, feature = "test-home-guard"))]
pub fn standard_home_dirs(_accounts: &[PathBuf]) -> Result<Vec<PathBuf>> {
    static NAMESPACE: std::sync::LazyLock<tempfile::TempDir> = std::sync::LazyLock::new(|| {
        tempfile::Builder::new()
            .prefix("gents-test-credentials-")
            .tempdir()
            .unwrap()
    });
    Ok(vec![NAMESPACE.path().join("runtime")])
}

/// `getpwuid_r` owns only caller-provided storage.
#[cfg(unix)]
fn account_record_home() -> Result<PathBuf> {
    use std::os::unix::ffi::OsStrExt;

    let mut size = 16 * 1024;
    loop {
        let mut buffer = vec![0_u8; size];
        let mut record = std::mem::MaybeUninit::<libc::passwd>::uninit();
        let mut result = std::ptr::null_mut();
        // SAFETY: passwd and buffer are writable for their declared sizes; the
        // returned strings remain valid until this caller-owned buffer drops.
        let status = unsafe {
            libc::getpwuid_r(
                libc::getuid(),
                record.as_mut_ptr(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                &mut result,
            )
        };
        if status == libc::ERANGE && size < 1024 * 1024 {
            size *= 2;
            continue;
        }
        if status != 0 || result.is_null() {
            return Err(HomeError::AccountHomeUnresolved);
        }
        // SAFETY: successful getpwuid_r initialized the passwd and its pw_dir.
        let pointer = unsafe { (*result).pw_dir };
        if pointer.is_null() {
            return Err(HomeError::AccountHomeUnresolved);
        }
        // SAFETY: pw_dir is non-null and points into the live passwd buffer.
        let directory = unsafe { std::ffi::CStr::from_ptr(pointer) };
        let directory = PathBuf::from(std::ffi::OsStr::from_bytes(directory.to_bytes()));
        if !directory.is_absolute() {
            return Err(HomeError::AccountHomeUnresolved);
        }
        return Ok(directory);
    }
}

/// Where Gents keeps state about its homes, outside every home.
pub fn gents_config_dir() -> Result<PathBuf> {
    Ok(remembered_home_dir(
        &dirs::config_dir().ok_or(HomeError::HomeDirUnresolved)?,
    ))
}

/// An unreadable remembered file is an error: falling back to `~/.gents` would
/// open the wrong data.
fn default_home_from(config_dir: Option<&Path>, user_home: Option<&Path>) -> Result<PathBuf> {
    if let Some(home) = config_dir.map(read_remembered_home).transpose()?.flatten() {
        return Ok(home);
    }
    Ok(user_home
        .ok_or(HomeError::HomeDirUnresolved)?
        .join(".gents"))
}

/// Outside any home, so resetting a home cannot remove it.
fn remembered_home_dir(config_dir: &Path) -> PathBuf {
    config_dir.join("gents")
}

const REMEMBERED_HOME_FILE_NAME: &str = "home";

/// Only the trailing newline is trimmed; other whitespace belongs to the path. A
/// further line break means this is not the one line `remember_home` writes.
fn read_remembered_home(config_dir: &Path) -> Result<Option<PathBuf>> {
    let path = remembered_home_dir(config_dir).join(REMEMBERED_HOME_FILE_NAME);
    let contents = match std::fs::read_to_string(&path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(HomeError::RememberedHomeRead { path, source }),
    };
    let home = contents.strip_suffix('\n').unwrap_or(&contents);
    if home.contains(['\n', '\r']) || !Path::new(home).is_absolute() {
        return Err(HomeError::RememberedHomeInvalid { path });
    }
    Ok(Some(PathBuf::from(home)))
}

/// Makes `chosen` the default home for later commands, or forgets any earlier
/// choice when `chosen` is `~/.gents`. Only setup calls this: a one-off `--home`
/// never changes what is remembered.
pub fn remember_home(chosen: &Path) -> Result<()> {
    let config_dir = dirs::config_dir().ok_or(HomeError::HomeDirUnresolved)?;
    refuse_real_gents_home(&remembered_home_dir(&config_dir), "--home");
    remember_home_in(
        &config_dir,
        &dirs::home_dir().ok_or(HomeError::HomeDirUnresolved)?,
        chosen,
    )
}

fn remember_home_in(config_dir: &Path, user_home: &Path, chosen: &Path) -> Result<()> {
    let dir = remembered_home_dir(config_dir);
    let path = dir.join(REMEMBERED_HOME_FILE_NAME);
    write_remembered_home(&dir, &path, user_home, chosen)
        .map_err(|source| HomeError::RememberedHomeWrite { path, source })
}

fn write_remembered_home(
    dir: &Path,
    path: &Path,
    user_home: &Path,
    chosen: &Path,
) -> std::io::Result<()> {
    let chosen = std::path::absolute(chosen)?;
    if chosen == user_home.join(".gents") {
        return match std::fs::remove_file(path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        };
    }
    let chosen = chosen
        .to_str()
        .filter(|chosen| !chosen.contains(['\n', '\r']))
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "the home path must be UTF-8 with no line break",
            )
        })?;
    std::fs::create_dir_all(dir)?;
    let staged = tempfile::NamedTempFile::new_in(dir)?;
    use std::io::Write as _;
    writeln!(staged.as_file(), "{chosen}")?;
    staged.as_file().sync_all()?;
    staged.persist(path).map_err(|error| error.error)?;
    #[cfg(unix)]
    std::fs::File::open(dir)?.sync_all()?;
    Ok(())
}

const DATA_DIR_NAME: &str = "data";
const KEYS_DIR_NAME: &str = "keys";
/// The node key of a home opened without an `init.json` — a trial or embedded
/// home, which `ServedHome::open_at` creates and `EmbeddedHome::open_retained`
/// requires. Initialized homes keep theirs under `init.json`'s `key_path`.
pub const HOME_NODE_KEY_FILE_NAME: &str = "node.key";
pub const RUNTIME_STATE_FILE_NAME: &str = "runtime.json";
/// Durable boot sentinel tracking whether the last runtime instance exited cleanly.
pub const BOOT_SENTINEL_FILE_NAME: &str = "runtime-boot.json";
/// Subdirectory under the gents home directory holding post-crash recovery state.
pub const RECOVERY_DIR_NAME: &str = "recovery";
/// Written with the first `runtime.json` and kept by `gents reset`, so a home
/// that has served is never taken for a new one.
pub const SERVED_MARKER_FILE_NAME: &str = "served";
pub const RUNTIME_STARTUP_LOCK_FILE_NAME: &str = "runtime-startup.lock";
/// Host-local listen addresses for `gents runtime server`; binding precedes opening
/// the store, so they cannot live in a document.
pub const NETWORK_CONFIG_FILE_NAME: &str = "network.json";
/// Where `gents config client set` chose the interface before the built-in shell was the only
/// one; `gents` names a file left here and ignores it.
pub const CLIENT_CONFIG_FILE_NAME: &str = "client.json";
/// The built-in shell's own client-local choices, such as its key set.
pub const SHELL_CONFIG_FILE_NAME: &str = "shell.json";
pub const P2P_SECRET_KEY_FILE_NAME: &str = "p2p-secret-key";
pub const P2P_SECRET_KEY_LOCK_FILE_NAME: &str = "p2p-secret-key.lock";
/// The key of the hub an always-on device runs for its account's other
/// devices (`gents server --always-on`).
pub const HUB_SECRET_KEY_FILE_NAME: &str = "hub-secret-key";
pub const HUB_SECRET_KEY_LOCK_FILE_NAME: &str = "hub-secret-key.lock";

/// Byte length of an older Ed25519-only P2P peer key file that upstream would
/// otherwise rewrite in place with a fresh ML-DSA seed.
pub const LEGACY_PEER_KEY_LEN: u64 = 32;

/// Matches the temporary sibling files `defra_pinc::load_or_generate_seeds`
/// writes (`<base>.<32-hex-uuid>.tmp`) while staging a key file.
pub fn is_secret_key_tmp_file_name(base: &str, name: &str) -> bool {
    name.strip_prefix(base)
        .and_then(|rest| rest.strip_prefix('.'))
        .and_then(|rest| rest.strip_suffix(".tmp"))
        .is_some_and(|mid| mid.len() == 32 && mid.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

pub fn is_legacy_peer_key_file(path: &Path) -> std::io::Result<bool> {
    match std::fs::metadata(path) {
        Ok(metadata) => Ok(metadata.is_file() && metadata.len() == LEGACY_PEER_KEY_LEN),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

pub fn legacy_peer_key_in_home(home: &Path) -> std::io::Result<Option<PathBuf>> {
    for path in [
        home.join(P2P_SECRET_KEY_FILE_NAME),
        home.join(HUB_SECRET_KEY_FILE_NAME),
    ] {
        if is_legacy_peer_key_file(&path)? {
            return Ok(Some(path));
        }
    }
    Ok(None)
}
pub const PACKS_DIR_NAME: &str = "packs";
pub const ALLOWED_DIRS_FILE_NAME: &str = "allowed-dirs.json";
pub const ALLOWED_DIRS_LOCK_FILE_NAME: &str = "allowed-dirs.lock";
pub const WORKSPACE_APPROVALS_FILE_NAME: &str = "workspace-approvals.json";
pub const WORKSPACE_APPROVALS_LOCK_FILE_NAME: &str = "workspace-approvals.lock";
pub const PERMISSION_STAGING_DIR_NAME: &str = ".permission-staging";
pub const PLUGIN_APPROVALS_DIR_NAME: &str = "plugin-approvals";
pub const PLUGIN_APPROVALS_LOCK_FILE_NAME: &str = ".plugin-approvals.lock";
pub const PLUGINS_DIR_NAME: &str = "plugins";
pub const PLUGIN_BUILDS_DIR_NAME: &str = "plugin-builds";
pub const PLUGIN_SERVICES_DIR_NAME: &str = "plugin-services";
pub const REGISTRY_DIR_NAME: &str = "registry";
/// The removed Codex app-server's state; listed so retiring a home still removes it.
pub const CODEX_UI_DIR_NAME: &str = "codex-ui";
pub const SERVICE_UPDATES_DIR_NAME: &str = "service-updates";
pub const EVAL_DIR_NAME: &str = "eval";
pub const PACK_INSTALLS_DIR_NAME: &str = "pack-installs";
/// Screenshots and `report.json` that `config ux preview` writes, one
/// directory per previewed page; each preview replaces its own.
pub const UX_PREVIEW_DIR_NAME: &str = "ux-preview";
/// Managed scratch (`local::scratch`): the registry and each owner's leased
/// directory, by class and key.
pub const SCRATCH_DIR_NAME: &str = "scratch";
pub const SCRATCH_LOCK_FILE_NAME: &str = "scratch.lock";
/// Per-process runtime state a running shell publishes for its terminal; removed with the
/// home and never part of a backup.
pub const RUN_DIR_NAME: &str = "run";
/// Present from when `init` records key custody until it publishes configuration. A home in
/// that window has `init.json` but no default agent, and a service started on it exits at once
/// and is restarted forever.
pub const INIT_PENDING_FILE_NAME: &str = "init-pending";
/// The one-shot bootstrap reservation the CLI writes before a fresh home may
/// grant itself authority. Ordinary initialization never clears it, so an
/// ambiguous or interrupted grant cannot become a fresh attempt; only a locked
/// retirement that moves the store itself retires the reservation with it, so a
/// bootstrap after retirement observes a genuinely fresh store. A retirement
/// interrupted after the reservation moves but before the data directory does
/// leaves a home whose initialization fails on the non-empty store it finds
/// rather than bootstrapping again.
pub const BOOTSTRAP_CONSUMED_FILE_NAME: &str = ".node-bootstrap-consumed";
/// Written by setup before it finishes the home's settings and removed once
/// it has installed its core packs, so a setup stopped in between is offered
/// to continue. Holds the JSON list of those packs.
pub const SETUP_UNFINISHED_FILE_NAME: &str = "setup-unfinished.json";

/// Binds an interrupted join to its destination until the home is initialized.
pub const JOINING_MARKER_FILE_NAME: &str = ".joining-shared-home";

pub const RUNTIME_HOME_ENTRIES: &[&str] = &[
    DATA_DIR_NAME,
    INIT_CONFIG_FILE_NAME,
    INIT_PENDING_FILE_NAME,
    JOINING_MARKER_FILE_NAME,
    HOME_NODE_KEY_FILE_NAME,
    BOOTSTRAP_CONSUMED_FILE_NAME,
    SETUP_UNFINISHED_FILE_NAME,
    KEYS_DIR_NAME,
    RUNTIME_STATE_FILE_NAME,
    BOOT_SENTINEL_FILE_NAME,
    RECOVERY_DIR_NAME,
    gents_protocol::startup_recovery::STARTUP_RECOVERY_REPORT_FILE,
    SERVED_MARKER_FILE_NAME,
    NETWORK_CONFIG_FILE_NAME,
    CLIENT_CONFIG_FILE_NAME,
    SHELL_CONFIG_FILE_NAME,
    P2P_SECRET_KEY_FILE_NAME,
    HUB_SECRET_KEY_FILE_NAME,
    PACKS_DIR_NAME,
    PLUGINS_DIR_NAME,
    PLUGIN_BUILDS_DIR_NAME,
    PLUGIN_SERVICES_DIR_NAME,
    ALLOWED_DIRS_FILE_NAME,
    WORKSPACE_APPROVALS_FILE_NAME,
    PERMISSION_STAGING_DIR_NAME,
    PLUGIN_APPROVALS_DIR_NAME,
    REGISTRY_DIR_NAME,
    CODEX_UI_DIR_NAME,
    EVAL_DIR_NAME,
    PACK_INSTALLS_DIR_NAME,
    UX_PREVIEW_DIR_NAME,
    SCRATCH_DIR_NAME,
    RUN_DIR_NAME,
];

/// Ephemeral or regenerable runtime directories that belong to home retirement
/// (`RUNTIME_HOME_ENTRIES`) but are excluded from cold/repair backups of node
/// state. Eval workspaces in particular can grow to tens of gigabytes.
pub const COLD_BACKUP_EXCLUDED_ENTRIES: &[&str] = &[
    EVAL_DIR_NAME,
    SCRATCH_DIR_NAME,
    UX_PREVIEW_DIR_NAME,
    PLUGIN_BUILDS_DIR_NAME,
    RUN_DIR_NAME,
];

/// Lock files stay in place when state is retired: replacing a held lock file
/// would let another writer acquire a different lock for the same resource.
/// A custom data directory's store lock lives beside that directory instead.
pub const RUNTIME_HOME_LOCK_FILES: &[&str] = &[
    "data.lock",
    RUNTIME_STARTUP_LOCK_FILE_NAME,
    ALLOWED_DIRS_LOCK_FILE_NAME,
    WORKSPACE_APPROVALS_LOCK_FILE_NAME,
    PLUGIN_APPROVALS_LOCK_FILE_NAME,
    SCRATCH_LOCK_FILE_NAME,
    P2P_SECRET_KEY_LOCK_FILE_NAME,
    HUB_SECRET_KEY_LOCK_FILE_NAME,
];

/// Independently supervised maintenance retains its receipts, executables and
/// cold backups across retirement of live node state. Moving these paths on
/// reset would strand a running helper; it authenticates the node/build again
/// before retirement, so retained receipts confer no authority on a fresh node.
pub const RUNTIME_HOME_RETAINED_ENTRIES: &[&str] = &[SERVICE_UPDATES_DIR_NAME];

/// The core packs a setup stopped before installing, as setup recorded them
/// in [`SETUP_UNFINISHED_FILE_NAME`]; `None` once its setup finished. The
/// CLI's repair and the desktop's bootstrap both ask this.
pub fn unfinished_setup(home_dir: &Path) -> Option<Vec<String>> {
    let recorded = std::fs::read(home_dir.join(SETUP_UNFINISHED_FILE_NAME)).ok()?;
    Some(serde_json::from_slice(&recorded).unwrap_or_default())
}

pub fn default_data_dir(home_dir: &Path) -> PathBuf {
    home_dir.join(DATA_DIR_NAME)
}

#[cfg(test)]
mod tests;
