use std::any::Any;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

#[cfg(unix)]
use std::sync::Mutex;

use super::{default_data_dir, HomeError, Result, RUNTIME_STARTUP_LOCK_FILE_NAME};

/// The lock file holds the holder's pid, kind (`runtime` or `cli`), and optional
/// CLI command label on its first line. A holder that begins to stop appends
/// [`RELEASING`] before it releases anything, and never withdraws it, so an
/// opener that finds the lock held reads who holds it and whether it is in the
/// act of shutting down (Lean `StoreHandoff`). Only an explicit `releasing`
/// second line counts as the declaration, so leftover bytes prior to `set_len`
/// are never misread as releasing.
const RELEASING: &[u8] = b"releasing\n";
const MAX_HOLDER_COMMAND_BYTES: usize = 128;
const LOCK_DECLARATION_READ_LIMIT: u64 = 256;

/// What kind of process holds the store lock (Lean `StoreHandoff.HolderKind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreHolderKind {
    /// A long-lived serving runtime (`gents runtime server`, `ServedHome`, desktop client).
    Runtime,
    /// A short-lived offline CLI command (`resolve_config_access`).
    Cli,
    /// An unpublished/empty header (between lock acquisition and header write)
    /// or a stale header whose recorded PID is no longer alive.
    Unknown,
}

impl StoreHolderKind {
    fn as_token(self) -> &'static str {
        match self {
            Self::Runtime => "runtime",
            Self::Cli => "cli",
            Self::Unknown => "unknown",
        }
    }

    fn from_token(token: &str) -> Option<Self> {
        match token {
            "runtime" => Some(Self::Runtime),
            "cli" => Some(Self::Cli),
            "unknown" => Some(Self::Unknown),
            _ => None,
        }
    }
}

/// Identity metadata a holder writes to the store lock file's header line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreHolder {
    kind: StoreHolderKind,
    command: Option<String>,
}

impl StoreHolder {
    pub fn runtime() -> Self {
        Self {
            kind: StoreHolderKind::Runtime,
            command: None,
        }
    }

    pub fn cli(command: Option<String>) -> Self {
        Self {
            kind: StoreHolderKind::Cli,
            command: command.and_then(|value| sanitize_holder_command(&value)),
        }
    }

    pub fn kind(&self) -> StoreHolderKind {
        self.kind
    }

    pub fn command(&self) -> Option<&str> {
        self.command.as_deref()
    }
}

fn sanitize_holder_command(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    let normalized = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.is_empty() {
        return None;
    }
    let mut end = normalized.len().min(MAX_HOLDER_COMMAND_BYTES);
    while !normalized.is_char_boundary(end) {
        end -= 1;
    }
    let truncated = normalized[..end].trim_end();
    (!truncated.is_empty()).then(|| truncated.to_owned())
}

/// Decision for a store lock observed held by another process (Lean `StoreHandoff.decideHeld`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HeldDecision {
    Wait,
    Refuse,
}

pub(crate) fn decide_held(kind: StoreHolderKind, releasing: bool) -> HeldDecision {
    match (kind, releasing) {
        (StoreHolderKind::Runtime, false) => HeldDecision::Refuse,
        (StoreHolderKind::Runtime, true)
        | (StoreHolderKind::Cli, _)
        | (StoreHolderKind::Unknown, _) => HeldDecision::Wait,
    }
}

/// The storage engine's own lock on the data directory (regolith's).
#[cfg(unix)]
const ENGINE_DIRECTORY_LOCK: &str = "LOCK";

/// The compiled-query cache's advisory lock inside the data directory
/// (`db::compiled_queries::CACHE_DIR_NAME` / `sagax_cache::DirLock`).
///
/// External premise: `defradb.rs`'s `CompiledQueries` opens `sagax` under
/// `<data_dir>/compiled-queries`, which takes a non-blocking `flock` on
/// `.sgax.lock`. Its background job round holds `Arc<SagaxRuntime>`
/// independently of regolith's database handle, so `.sgax.lock` can stay held
/// after `Node::shutdown` returns and after `<data_dir>/LOCK` is already free
/// (`tla/StoreDirectoryLocks.tla`).
#[cfg(unix)]
const COMPILED_QUERIES_LOCK: &str = ".sgax.lock";

#[derive(Default)]
struct ReleaseGuards(Vec<Box<dyn Any + Send + Sync>>);

impl std::fmt::Debug for ReleaseGuards {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("ReleaseGuards").field(&self.0.len()).finish()
    }
}

/// The store lock covers the node's own advisory locks on the data directory
/// (regolith's `LOCK` and sagax's `compiled-queries/.sgax.lock`): every opener
/// takes the store lock before it builds its node, so the store lock is
/// released only once those directory locks are free (Lean
/// `StoreHandoff.mayRelease`, `tla/StoreDirectoryLocks.tla`). A stopped node's
/// storage engine and compiled-query cache keep their directory locks after
/// shutdown until their last handles drop, so a store lock dropped while either
/// lock is held declares its release and is released from a dedicated thread
/// once both have let go; the OS lock is released before the release notice
/// fires, so a notified waiter always finds the lock free.
#[derive(Debug)]
pub struct StoreLock {
    held: Option<HeldStore>,
    path: PathBuf,
    data_dir: PathBuf,
    releasing: AtomicBool,
    release_guards: ReleaseGuards,
}

#[derive(Debug)]
struct HeldStore {
    lock: crate::local::file_lock::FileLock,
    released: nuclei::sync::watch::Sender<()>,
}

impl HeldStore {
    /// Clears the lock header while still holding the exclusive OS lock so no
    /// subsequent opener can observe a stale `runtime` header before the next
    /// holder publishes its own (`tla/ServiceCliLockPriority.tla`), then drops
    /// the OS lock, caller release guards, and release notice in order.
    fn release_with(self, guards: ReleaseGuards) {
        let Self { lock, released } = self;
        let _ = lock.file().set_len(0);
        drop(lock);
        drop(guards);
        drop(released);
    }
}

impl StoreLock {
    /// A renamed or removed lock file no longer excludes a new holder.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Declares in the lock file that this holder has begun to stop, so a
    /// process that opens the store meanwhile waits for its release instead
    /// of being refused. Call it before the shutdown that ends in the release.
    pub fn declare_releasing(&self) -> std::io::Result<()> {
        match self.held.as_ref() {
            Some(held) => self.declare(held),
            None => Ok(()),
        }
    }

    fn declare(&self, held: &HeldStore) -> std::io::Result<()> {
        use std::io::Write as _;
        if self.releasing.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        // The holder's own cursor stands after its pid line.
        let mut file = held.lock.file();
        file.write_all(RELEASING)?;
        file.flush()
    }

    /// Keeps `guard` alive until the store lock and any held node directory
    /// locks have been released.
    pub fn hold_until_released<G>(&mut self, guard: G)
    where
        G: Any + Send + Sync + 'static,
    {
        self.release_guards.0.push(Box::new(guard));
    }

    /// Resolves once this lock has been released, wherever its last owner
    /// drops it and however long its node's engine keeps the directory.
    pub fn release_notice(&self) -> StoreRelease {
        StoreRelease(self.held.as_ref().map(|held| held.released.subscribe()))
    }
}

impl Drop for StoreLock {
    fn drop(&mut self) {
        let guards = std::mem::take(&mut self.release_guards);
        let Some(held) = self.held.take() else {
            drop(guards);
            return;
        };
        let abandoned = has_release_waiter(&self.data_dir);
        let held_locks = held_directory_locks(&self.data_dir);
        if held_locks.is_empty() && !abandoned {
            return held.release_with(guards);
        }
        if let Err(error) = self.declare(&held) {
            tracing::warn!(%error, "declaring the store release failed; an opener meanwhile is refused");
        }
        let data_dir = self.data_dir.clone();
        let spawned = std::thread::Builder::new()
            .name("gents-store-release".into())
            .spawn(move || {
                // A blocking wait, on this thread only, for the node's
                // directory locks: the node's last handles drop them, and a
                // waiter an earlier build abandoned first lets go of them.
                release_when_engine_free(&data_dir, held_locks);
                held.release_with(guards);
            });
        if let Err(error) = spawned {
            // The closure, and the store it held, dropped with the error.
            tracing::error!(%error, data_dir = %self.data_dir.display(), "starting the wait for the storage engine failed; the store was released at once");
        }
    }
}

/// Lean `StoreHandoff.Directory`, observed on a node directory lock file
/// without waiting. A missing file is a directory no subsystem opened.
#[cfg(unix)]
enum EngineDirectory {
    Free,
    Held(fs::File),
}

#[cfg(unix)]
fn directory_lock_paths(data_dir: &Path) -> [PathBuf; 2] {
    [
        data_dir.join(ENGINE_DIRECTORY_LOCK),
        db::compiled_queries::cache_dir_in(data_dir).join(COMPILED_QUERIES_LOCK),
    ]
}

#[cfg(unix)]
fn probe_directory_lock(path: &Path) -> EngineDirectory {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) => {
            if error.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(
                    %error,
                    path = %path.display(),
                    "a node directory lock cannot be read; releasing the store"
                );
            }
            return EngineDirectory::Free;
        }
    };
    match file.try_lock() {
        Ok(()) => {
            drop(crate::local::file_lock::FileLock::adopt(file));
            EngineDirectory::Free
        }
        Err(fs::TryLockError::WouldBlock) => EngineDirectory::Held(file),
        Err(fs::TryLockError::Error(error)) => {
            tracing::warn!(
                %error,
                path = %path.display(),
                "a node directory lock cannot be tried; releasing the store"
            );
            EngineDirectory::Free
        }
    }
}

#[cfg(unix)]
fn held_directory_locks(data_dir: &Path) -> Vec<(PathBuf, fs::File)> {
    let mut held = Vec::new();
    for path in directory_lock_paths(data_dir) {
        if let EngineDirectory::Held(file) = probe_directory_lock(&path) {
            held.push((path, file));
        }
    }
    held
}

/// Regolith excludes by share mode on Windows, which a waiter cannot block on,
/// and `sagax` locks only on Unix.
#[cfg(not(unix))]
fn held_directory_locks(_data_dir: &Path) -> Vec<(PathBuf, fs::File)> {
    Vec::new()
}

/// A release waiter thread this process started for a data directory and the
/// release notice that resolves once it has let go of the directory locks.
#[cfg(unix)]
struct ReleaseWaiter {
    done: StoreRelease,
    thread: std::thread::JoinHandle<()>,
}

#[cfg(unix)]
impl ReleaseWaiter {
    /// Joins an unbounded wait, for the release thread the holder already
    /// runs.
    fn join(self) {
        let _ = self.thread.join();
    }
}

/// The release waiters holding or awaiting a data directory's engine lock, by
/// canonical data directory. A holder starts one at most, and awaits any
/// waiter an expired or cancelled build abandoned before it observes the
/// directory again (Lean `StoreHandoff.mayRelease`, `tla/StoreReopen.tla`:
/// an active waiter stays registered until it finishes).
#[cfg(unix)]
fn release_waiters() -> &'static Mutex<rapidhash::RapidHashMap<PathBuf, ReleaseWaiter>> {
    static WAITERS: std::sync::OnceLock<Mutex<rapidhash::RapidHashMap<PathBuf, ReleaseWaiter>>> =
        std::sync::OnceLock::new();
    WAITERS.get_or_init(|| Mutex::new(rapidhash::RapidHashMap::default()))
}

#[cfg(unix)]
fn release_key(data_dir: &Path) -> PathBuf {
    fs::canonicalize(data_dir).unwrap_or_else(|_| data_dir.to_path_buf())
}

#[cfg(unix)]
fn register_release_waiter(data_dir: &Path, waiter: ReleaseWaiter) {
    release_waiters()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(release_key(data_dir), waiter);
}

#[cfg(unix)]
fn clone_release_waiter(data_dir: &Path) -> Option<(std::thread::ThreadId, StoreRelease)> {
    release_waiters()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(&release_key(data_dir))
        .map(|waiter| (waiter.thread.thread().id(), waiter.done.clone()))
}

#[cfg(unix)]
fn take_release_waiter(data_dir: &Path) -> Option<ReleaseWaiter> {
    release_waiters()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .remove(&release_key(data_dir))
}

#[cfg(unix)]
fn take_matching_release_waiter(
    data_dir: &Path,
    id: std::thread::ThreadId,
) -> Option<ReleaseWaiter> {
    let mut waiters = release_waiters()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let key = release_key(data_dir);
    let matches = waiters
        .get(&key)
        .is_some_and(|waiter| waiter.thread.thread().id() == id);
    matches.then(|| waiters.remove(&key)).flatten()
}

#[cfg(unix)]
pub(super) fn has_release_waiter(data_dir: &Path) -> bool {
    release_waiters()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .contains_key(&release_key(data_dir))
}

#[cfg(not(unix))]
pub(super) fn has_release_waiter(_data_dir: &Path) -> bool {
    false
}

/// Joins the waiter an expired or cancelled build abandoned, within `deadline`.
/// The waiter stays in `release_waiters()` until it finishes, so cancelling
/// this future never forgets it (`tla/StoreReopen.tla`).
#[cfg(unix)]
async fn join_abandoned_release_waiter(
    data_dir: &Path,
    deadline: std::time::Instant,
) -> Result<()> {
    let Some((id, done)) = clone_release_waiter(data_dir) else {
        return Ok(());
    };
    let remaining = deadline.saturating_duration_since(std::time::Instant::now());
    match nuclei::time::timeout(remaining, done.released()).await {
        Ok(()) => {
            drop(take_matching_release_waiter(data_dir, id));
            Ok(())
        }
        Err(_) => Err(HomeError::EngineStillOpen {
            path: data_dir.to_path_buf(),
        }),
    }
}

#[cfg(not(unix))]
async fn join_abandoned_release_waiter(
    _data_dir: &Path,
    _deadline: std::time::Instant,
) -> Result<()> {
    Ok(())
}

#[cfg(unix)]
fn join_release_waiter(data_dir: &Path) {
    if let Some(waiter) = take_release_waiter(data_dir) {
        waiter.join();
    }
}

#[cfg(not(unix))]
fn join_release_waiter(_data_dir: &Path) {}

/// Waits, on the release thread, for each held node directory lock and lets go
/// of it one at a time. The holder's abandoned waiter goes first, so the store
/// lock is not released while that waiter still stands between a stopped node
/// and the next holder (`tla/StoreDirectoryLocks.tla`).
fn release_when_engine_free(data_dir: &Path, held_locks: Vec<(PathBuf, fs::File)>) {
    join_release_waiter(data_dir);
    for (path, file) in held_locks {
        if let Err(error) = crate::local::file_lock::FileLock::exclusive(file).map(drop) {
            tracing::warn!(
                %error,
                path = %path.display(),
                "waiting for a node directory lock to release failed; releasing the store"
            );
        }
    }
    for (path, file) in held_directory_locks(data_dir) {
        if let Err(error) = crate::local::file_lock::FileLock::exclusive(file).map(drop) {
            tracing::warn!(
                %error,
                path = %path.display(),
                "waiting for a node directory lock to release failed; releasing the store"
            );
        }
    }
}

#[cfg(unix)]
fn await_directory_locks(held: Vec<(PathBuf, fs::File)>) -> Result<()> {
    // Acquire and immediately drop one lock at a time so no waiter ever holds
    // two directory locks simultaneously (`StoreDirectoryLocks.WaiterHoldsAtMostOneLock`).
    for (path, file) in held {
        crate::local::file_lock::FileLock::exclusive(file)
            .map(drop)
            .map_err(|source| HomeError::WaitForLock { path, source })?;
    }
    Ok(())
}

/// Resolves once no stopped node subsystem holds a directory lock under
/// `data_dir` (regolith's `LOCK` and sagax's `compiled-queries/.sgax.lock`), so
/// the next node the store lock's holder builds can open it (Lean
/// `StoreHandoff.mayRelease`, `tla/StoreReopen.tla`,
/// `tla/StoreDirectoryLocks.tla`). Only the holder calls this: no other opener
/// reaches the directory while the store lock is held, so any lock held belongs
/// to one of the holder's stopped nodes letting go. The wait runs on a
/// dedicated OS thread for at most [`STORE_RELEASE_WAIT`]; an abandoned wait
/// drops each lock it later takes, and the next call joins it before it
/// observes the directory.
pub async fn wait_for_engine_release(data_dir: &Path) -> Result<()> {
    wait_for_engine_release_within(data_dir, STORE_RELEASE_WAIT).await
}

/// [`wait_for_engine_release`] with the caller's deadline.
pub async fn wait_for_engine_release_within(data_dir: &Path, wait: Duration) -> Result<()> {
    let deadline = std::time::Instant::now() + wait;
    join_abandoned_release_waiter(data_dir, deadline).await?;
    let held = held_directory_locks(data_dir);
    if held.is_empty() {
        return Ok(());
    }
    tracing::debug!(
        data_dir = %data_dir.display(),
        held_locks = held.len(),
        "waiting for a stopped node to release its data directory locks"
    );
    #[cfg(unix)]
    {
        let (send, receive) = nuclei::sync::oneshot::channel();
        let (done_tx, done_rx) = nuclei::sync::watch::channel(());
        let worker = std::thread::Builder::new()
            .name("gents-store-engine-wait".into())
            .spawn(move || {
                // `_done` drops last, after `send` completes (or on unwind).
                let _done = done_tx;
                let released = await_directory_locks(held);
                let _ = send.send(released);
            })
            .map_err(HomeError::StartReleaseWaiter)?;
        let id = worker.thread().id();
        register_release_waiter(
            data_dir,
            ReleaseWaiter {
                done: StoreRelease(Some(done_rx)),
                thread: worker,
            },
        );
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        match nuclei::time::timeout(remaining, receive).await {
            Ok(waited) => {
                drop(take_matching_release_waiter(data_dir, id));
                waited.map_err(HomeError::ReleaseWaiterStopped)?
            }
            Err(_) => Err(HomeError::EngineStillOpen {
                path: data_dir.to_path_buf(),
            }),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (held, deadline);
        Ok(())
    }
}

/// A holder's stop, retire or quit is acknowledged only after this resolves
/// (Lean `ClientInstallation.acknowledgement_requires_closed_store`).
#[derive(Debug, Clone)]
pub struct StoreRelease(Option<nuclei::sync::watch::Receiver<()>>);

impl StoreRelease {
    pub async fn released(self) {
        let Some(mut receiver) = self.0 else {
            return;
        };
        // The sender never sends: `changed` returns only when it drops.
        while receiver.changed().await.is_ok() {}
    }
}

/// How long an opener waits for a previous holder of the store that declared
/// its release, such as the node an earlier operation in the same process
/// shut down or a runtime its supervisor is stopping (Lean
/// `StoreHandoff.decide`); a serving holder is refused at once.
pub const STORE_RELEASE_WAIT: Duration = Duration::from_secs(60);

/// The store lock file of a data directory, and the directory it covers.
#[derive(Debug, Clone)]
struct StoreTarget {
    lock: PathBuf,
    data_dir: PathBuf,
}

impl StoreTarget {
    /// An existing data directory, resolved through any link.
    fn of(data_dir: &Path) -> Result<Self> {
        let canonical = fs::canonicalize(data_dir).map_err(|source| HomeError::ResolveDataDir {
            path: data_dir.to_path_buf(),
            source,
        })?;
        let (Some(parent), Some(name)) = (canonical.parent(), canonical.file_name()) else {
            return Err(HomeError::DataDirRoot { path: canonical });
        };
        let lock = parent.join(format!("{}.lock", name.to_string_lossy()));
        Ok(Self {
            lock,
            data_dir: canonical,
        })
    }

    /// A data directory that may not exist yet: its lock sits beside where it
    /// would be.
    fn at(data_dir: &Path) -> Result<Self> {
        match fs::symlink_metadata(data_dir) {
            Ok(_) => Self::of(data_dir),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let (Some(parent), Some(name)) = (data_dir.parent(), data_dir.file_name()) else {
                    return Err(HomeError::DataDirRoot {
                        path: data_dir.to_path_buf(),
                    });
                };
                let lock_dir =
                    fs::canonicalize(parent).map_err(|source| HomeError::ResolveParent {
                        path: parent.to_path_buf(),
                        source,
                    })?;
                Ok(Self {
                    lock: lock_dir.join(format!("{}.lock", name.to_string_lossy())),
                    data_dir: lock_dir.join(name),
                })
            }
            Err(source) => Err(HomeError::InspectDataDir {
                path: data_dir.to_path_buf(),
                source,
            }),
        }
    }
}

pub fn lock_store(home_dir: &Path, data_dir: &Path) -> Result<StoreLock> {
    lock_store_as(home_dir, data_dir, &StoreHolder::runtime())
}

pub fn lock_store_as(home_dir: &Path, data_dir: &Path, holder: &StoreHolder) -> Result<StoreLock> {
    lock_target(home_dir, StoreTarget::of(data_dir)?, holder, false)
}

/// What a try of the store lock decides (Lean `StoreHandoff.decide`).
#[derive(Debug)]
pub enum StoreAttempt {
    Acquired(StoreLock),
    /// The holder declared that it is releasing or is a transient CLI command.
    Wait(StoreLockHeld),
    Refused(StoreLockHeld),
}

pub fn try_store(home_dir: &Path, data_dir: &Path) -> Result<StoreAttempt> {
    try_target(
        home_dir,
        StoreTarget::of(data_dir)?,
        &StoreHolder::runtime(),
    )
}

fn try_target(home_dir: &Path, target: StoreTarget, holder: &StoreHolder) -> Result<StoreAttempt> {
    match lock_target(home_dir, target, holder, false) {
        Ok(lock) => Ok(StoreAttempt::Acquired(lock)),
        Err(HomeError::LockHeld(held)) => match decide_held(held.holder_kind, held.releasing) {
            HeldDecision::Wait => Ok(StoreAttempt::Wait(held)),
            HeldDecision::Refuse => Ok(StoreAttempt::Refused(held)),
        },
        Err(error) => Err(error),
    }
}

/// Opens the store for a process that may start while its previous holder is
/// still shutting down or while a transient CLI command finishes. A serving
/// runtime is refused at once with its pid and how to stop it. A releasing
/// runtime or a CLI command is awaited on the OS lock itself, for at most
/// `release_wait`, the opening operation's own deadline; past it the current
/// holder is reported. The wait runs on a dedicated OS thread (see
/// [`wait_for_store_release`]): an abandoned wait drops the lock it later
/// acquires.
pub async fn acquire_store(
    home_dir: &Path,
    data_dir: &Path,
    release_wait: Duration,
) -> Result<StoreLock> {
    acquire_store_as(home_dir, data_dir, StoreHolder::runtime(), release_wait).await
}

pub async fn acquire_store_as(
    home_dir: &Path,
    data_dir: &Path,
    holder: StoreHolder,
    release_wait: Duration,
) -> Result<StoreLock> {
    acquire_target(home_dir, StoreTarget::of(data_dir)?, holder, release_wait).await
}

pub async fn acquire_store_at(
    home_dir: &Path,
    data_dir: &Path,
    release_wait: Duration,
) -> Result<StoreLock> {
    acquire_target(
        home_dir,
        StoreTarget::at(data_dir)?,
        StoreHolder::runtime(),
        release_wait,
    )
    .await
}

/// [`acquire_store_at`] on the home's default data directory, as
/// [`lock_home_store`] takes it.
pub async fn acquire_home_store(home_dir: &Path, release_wait: Duration) -> Result<StoreLock> {
    acquire_store_at(home_dir, &default_data_dir(home_dir), release_wait).await
}

struct CancelFlagGuard {
    cancelled: std::sync::Arc<AtomicBool>,
    disarmed: bool,
}

impl CancelFlagGuard {
    fn new(cancelled: std::sync::Arc<AtomicBool>) -> Self {
        Self {
            cancelled,
            disarmed: false,
        }
    }

    fn disarm(mut self) {
        self.disarmed = true;
    }
}

impl Drop for CancelFlagGuard {
    fn drop(&mut self) {
        if !self.disarmed {
            self.cancelled.store(true, Ordering::Release);
        }
    }
}

async fn acquire_target(
    home_dir: &Path,
    target: StoreTarget,
    holder: StoreHolder,
    release_wait: Duration,
) -> Result<StoreLock> {
    match try_target(home_dir, target.clone(), &holder)? {
        StoreAttempt::Acquired(lock) => Ok(lock),
        StoreAttempt::Refused(held) => Err(HomeError::LockHeld(held)),
        StoreAttempt::Wait(held) => {
            if release_wait.is_zero() {
                return Err(HomeError::LockHeld(held));
            }
            tracing::info!(
                home = %home_dir.display(),
                holder_pid = held.holder_pid,
                holder_kind = ?held.holder_kind,
                releasing = held.releasing,
                "waiting for the store's current holder to release it"
            );
            let cancelled = std::sync::Arc::new(AtomicBool::new(false));
            let cancel_guard = CancelFlagGuard::new(std::sync::Arc::clone(&cancelled));
            let (receive, worker) =
                start_store_acquire_waiter(home_dir, target.clone(), holder.clone(), cancelled)?;
            drop(worker);
            match nuclei::time::timeout(release_wait, receive).await {
                Ok(acquired) => {
                    cancel_guard.disarm();
                    acquired.map_err(HomeError::ReleaseWaiterStopped)?
                }
                Err(_) => {
                    drop(cancel_guard);
                    match try_target(home_dir, target, &holder)? {
                        StoreAttempt::Acquired(lock) => Ok(lock),
                        StoreAttempt::Wait(current) | StoreAttempt::Refused(current) => {
                            Err(HomeError::LockHeld(current))
                        }
                    }
                }
            }
        }
    }
}

fn start_store_acquire_waiter(
    home_dir: &Path,
    target: StoreTarget,
    holder: StoreHolder,
    cancelled: std::sync::Arc<AtomicBool>,
) -> Result<(
    nuclei::sync::oneshot::Receiver<Result<StoreLock>>,
    std::thread::JoinHandle<()>,
)> {
    let home_dir = home_dir.to_path_buf();
    let (send, receive) = nuclei::sync::oneshot::channel();
    let worker = std::thread::Builder::new()
        .name("gents-store-acquire-wait".into())
        .spawn(move || {
            let result = lock_target_wait(&home_dir, target, &holder, &cancelled);
            let _ = send.send(result);
        })
        .map_err(HomeError::StartReleaseWaiter)?;
    Ok((receive, worker))
}

/// Wait for the current store owner to release its OS lock, then release the
/// reservation immediately. A dedicated OS thread keeps the blocking lock
/// call out of Tokio's shared blocking pool, so an abandoned wait cannot keep
/// that runtime pool alive. Cancellation stops awaiting the result but cannot
/// cancel the OS lock call; the thread drops any lock it later acquires.
/// Callers must be standalone startup processes, with at most one waiter per
/// process, so a previous process can finish releasing the store.
pub async fn wait_for_store_release(home_dir: &Path, data_dir: &Path) -> Result<()> {
    let (receive, worker) = start_store_release_waiter(home_dir, data_dir)?;
    drop(worker);
    receive.await.map_err(HomeError::ReleaseWaiterStopped)?
}

pub(super) fn start_store_release_waiter(
    home_dir: &Path,
    data_dir: &Path,
) -> Result<(
    nuclei::sync::oneshot::Receiver<Result<()>>,
    std::thread::JoinHandle<()>,
)> {
    let home_dir = home_dir.to_path_buf();
    let data_dir = data_dir.to_path_buf();
    let (send, receive) = nuclei::sync::oneshot::channel();
    let worker = std::thread::Builder::new()
        .name("gents-store-release-wait".into())
        .spawn(move || {
            let holder = StoreHolder::runtime();
            let result = StoreTarget::of(&data_dir)
                .and_then(|target| lock_target(&home_dir, target, &holder, true))
                .map(drop);
            let _ = send.send(result);
        })
        .map_err(HomeError::StartReleaseWaiter)?;
    Ok((receive, worker))
}

pub fn lock_home_store(home_dir: &Path) -> Result<StoreLock> {
    lock_home_store_as(home_dir, &StoreHolder::runtime())
}

pub fn lock_home_store_as(home_dir: &Path, holder: &StoreHolder) -> Result<StoreLock> {
    lock_target(
        home_dir,
        StoreTarget::at(&default_data_dir(home_dir))?,
        holder,
        false,
    )
}

pub fn lock_store_at(home_dir: &Path, data_dir: &Path) -> Result<StoreLock> {
    lock_target(
        home_dir,
        StoreTarget::at(data_dir)?,
        &StoreHolder::runtime(),
        false,
    )
}

#[derive(Debug)]
pub struct StoreLockHeld {
    pub home: PathBuf,
    pub holder_pid: Option<u32>,
    pub holder_kind: StoreHolderKind,
    pub holder_command: Option<String>,
    /// The holder declared that it is stopping; reported only once the
    /// opener's own deadline passed while it waited for the release.
    pub releasing: bool,
}

impl StoreLockHeld {
    pub fn is_serving_runtime(&self) -> bool {
        decide_held(self.holder_kind, self.releasing) == HeldDecision::Refuse
    }
}

impl std::fmt::Display for StoreLockHeld {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let holder = self
            .holder_pid
            .map(|pid| format!(" (process {pid})"))
            .unwrap_or_default();
        let home = self.home.display();
        match self.holder_kind {
            StoreHolderKind::Runtime => {
                if self.releasing {
                    return write!(
                        f,
                        "the Gents runtime{holder} that was using {home} is still shutting down and has not released it. Try again once that process has exited; if it does not exit, stop it: `gents runtime service stop --home {home}` if it runs as the background service"
                    );
                }
                write!(
                    f,
                    "another Gents runtime{holder} is already using {home}. Stop it first: `gents runtime service stop --home {home}` if it runs as the background service, or Ctrl-C in the terminal running `gents runtime server`"
                )
            }
            StoreHolderKind::Cli => {
                let command = self
                    .holder_command
                    .as_deref()
                    .map(|cmd| format!(" (`{cmd}`)"))
                    .unwrap_or_default();
                if self.releasing {
                    return write!(
                        f,
                        "a Gents CLI command{command}{holder} that was using {home} is still shutting down and has not released it. Wait for that process to exit or stop it before retrying"
                    );
                }
                write!(
                    f,
                    "a Gents CLI command{command}{holder} is already using {home}. Wait for it to finish, or stop that process if it is stuck"
                )
            }
            StoreHolderKind::Unknown => {
                if self.releasing {
                    return write!(
                        f,
                        "another Gents process{holder} that was using {home} is still shutting down and has not released it. Wait a moment and try again"
                    );
                }
                write!(
                    f,
                    "another Gents process{holder} is already using {home}. Wait a moment and try again"
                )
            }
        }
    }
}

impl std::error::Error for StoreLockHeld {}

fn format_lock_header(pid: u32, holder: &StoreHolder) -> String {
    let kind = holder.kind.as_token();
    let command = holder.command.as_deref().and_then(sanitize_holder_command);
    match command.as_deref() {
        Some(command) => format!("{pid} {kind} {command}\n"),
        None => format!("{pid} {kind}\n"),
    }
}

#[cfg(unix)]
fn process_is_dead(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    if pid <= 0 {
        return false;
    }
    // SAFETY: `kill(pid, 0)` checks process existence without sending a signal.
    let rc = unsafe { libc::kill(pid, 0) };
    rc == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

#[cfg(not(unix))]
fn process_is_dead(_pid: u32) -> bool {
    false
}

fn read_lock_declaration(home_dir: &Path, file: &mut fs::File) -> StoreLockHeld {
    use std::io::Read as _;
    let mut declared = Vec::new();
    let _ = file
        .take(LOCK_DECLARATION_READ_LIMIT)
        .read_to_end(&mut declared);
    parse_lock_declaration(home_dir, &declared)
}

fn parse_lock_declaration(home_dir: &Path, declared: &[u8]) -> StoreLockHeld {
    let text = std::str::from_utf8(declared).unwrap_or("");
    let mut lines = text.split('\n');
    let header = lines.next().unwrap_or("").trim();
    let releasing = lines.next().is_some_and(|line| line.trim() == "releasing");
    let mut parts = header.splitn(3, ' ');
    let holder_pid = parts.next().and_then(|pid| pid.parse::<u32>().ok());
    let mut holder_kind = parts
        .next()
        .and_then(StoreHolderKind::from_token)
        .unwrap_or(StoreHolderKind::Unknown);
    let holder_command = parts
        .next()
        .map(str::trim)
        .filter(|cmd| !cmd.is_empty())
        .map(ToOwned::to_owned);
    if holder_kind == StoreHolderKind::Runtime
        && holder_pid.is_some_and(process_is_dead)
        && !releasing
    {
        holder_kind = StoreHolderKind::Unknown;
    }
    StoreLockHeld {
        home: home_dir.to_path_buf(),
        holder_pid,
        holder_kind,
        holder_command,
        releasing,
    }
}

fn write_lock_header(file: &mut fs::File, holder: &StoreHolder) -> std::io::Result<()> {
    use std::io::{Seek as _, Write as _};
    // Write the header at offset 0 before trimming trailing bytes so a
    // concurrent reader never observes an empty intermediate state.
    let header = format_lock_header(std::process::id(), holder);
    file.rewind()?;
    file.write_all(header.as_bytes())?;
    file.set_len(header.len() as u64)?;
    file.flush()
}

fn lock_target(
    home_dir: &Path,
    target: StoreTarget,
    holder: &StoreHolder,
    wait: bool,
) -> Result<StoreLock> {
    let StoreTarget {
        lock: path,
        data_dir,
    } = target;

    let mut file = open_runtime_lock(&path)?;
    if wait {
        if let Err(source) = file.lock() {
            return Err(HomeError::WaitForLock { path, source });
        }
    } else {
        match file.try_lock() {
            Ok(()) => {}
            Err(fs::TryLockError::WouldBlock) => {
                return Err(HomeError::LockHeld(read_lock_declaration(
                    home_dir, &mut file,
                )));
            }
            Err(fs::TryLockError::Error(source)) => {
                return Err(HomeError::Lock { path, source });
            }
        }
    }
    write_lock_header(&mut file, holder)?;
    Ok(StoreLock {
        held: Some(HeldStore {
            lock: crate::local::file_lock::FileLock::adopt(file),
            released: nuclei::sync::watch::Sender::new(()),
        }),
        path,
        data_dir,
        releasing: AtomicBool::new(false),
        release_guards: ReleaseGuards::default(),
    })
}

fn lock_target_wait(
    home_dir: &Path,
    target: StoreTarget,
    holder: &StoreHolder,
    cancelled: &AtomicBool,
) -> Result<StoreLock> {
    let StoreTarget {
        lock: path,
        data_dir,
    } = target;
    let file = open_runtime_lock(&path)?;
    if let Err(source) = file.lock() {
        return Err(HomeError::WaitForLock { path, source });
    }
    let mut adopted = crate::local::file_lock::FileLock::adopt(file);
    if cancelled.load(Ordering::Acquire) {
        // Abandoned waiter: drop the OS lock without clobbering the file header.
        drop(adopted);
        return Err(HomeError::LockHeld(StoreLockHeld {
            home: home_dir.to_path_buf(),
            holder_pid: None,
            holder_kind: StoreHolderKind::Unknown,
            holder_command: None,
            releasing: false,
        }));
    }
    write_lock_header(adopted.file_mut(), holder)?;
    Ok(StoreLock {
        held: Some(HeldStore {
            lock: adopted,
            released: nuclei::sync::watch::Sender::new(()),
        }),
        path,
        data_dir,
        releasing: AtomicBool::new(false),
        release_guards: ReleaseGuards::default(),
    })
}

fn open_existing_runtime_lock_readonly(path: &Path) -> Result<Option<fs::File>> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(HomeError::OpenLock {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    let metadata = file.metadata().map_err(|source| HomeError::InspectLock {
        path: path.to_path_buf(),
        source,
    })?;
    if !metadata.is_file() {
        return Err(HomeError::LockNotRegular {
            path: path.to_path_buf(),
        });
    }
    Ok(Some(file))
}

pub(super) fn open_runtime_lock(path: &Path) -> Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    // Never follow a planted symlink: truncating below would clobber its
    // target. A planted FIFO must not block the open either.
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path).map_err(|source| HomeError::OpenLock {
        path: path.to_path_buf(),
        source,
    })?;
    let metadata = file.metadata().map_err(|source| HomeError::InspectLock {
        path: path.to_path_buf(),
        source,
    })?;
    if !metadata.is_file() {
        return Err(HomeError::LockNotRegular {
            path: path.to_path_buf(),
        });
    }
    Ok(file)
}

/// Serializes standalone runtime preparation for one existing home. Keep the
/// reservation until the new server holds its store claim and has published
/// readiness; a failed preparation releases it by dropping the guard. This
/// reservation conveys no runtime identity or operator authority.
#[derive(Debug)]
pub struct RuntimeStartupReservation {
    _lock: crate::local::file_lock::FileLock,
}

/// A dedicated OS thread keeps an abandoned OS lock wait out of Tokio's
/// blocking pool. Only standalone preparation processes may call this, once
/// per process. Cancellation abandons the receiver; a later acquisition is
/// immediately dropped, and process exit terminates the pending OS wait.
pub async fn reserve_runtime_startup(home_dir: &Path) -> Result<RuntimeStartupReservation> {
    let (receive, worker) = start_runtime_startup_waiter(home_dir)?;
    drop(worker);
    receive.await.map_err(HomeError::StartupWaiterStopped)?
}

pub(super) fn start_runtime_startup_waiter(
    home_dir: &Path,
) -> Result<(
    nuclei::sync::oneshot::Receiver<Result<RuntimeStartupReservation>>,
    std::thread::JoinHandle<()>,
)> {
    let home_dir = home_dir.to_path_buf();
    let (send, receive) = nuclei::sync::oneshot::channel();
    let worker = std::thread::Builder::new()
        .name("gents-runtime-startup-wait".into())
        .spawn(move || {
            let result = (|| {
                let home = fs::canonicalize(&home_dir).map_err(|source| {
                    HomeError::ResolveRuntimeHome {
                        path: home_dir.clone(),
                        source,
                    }
                })?;
                let file = open_runtime_lock(&home.join(RUNTIME_STARTUP_LOCK_FILE_NAME))?;
                crate::local::file_lock::FileLock::exclusive(file)
                    .map(|lock| RuntimeStartupReservation { _lock: lock })
                    .map_err(HomeError::ReserveStartup)
            })();
            let _ = send.send(result);
        })
        .map_err(HomeError::StartStartupWaiter)?;
    Ok((receive, worker))
}

/// Whether a runtime startup currently holds the exclusive
/// [`RUNTIME_STARTUP_LOCK_FILE_NAME`] reservation on `home_dir`. Probes with a
/// non-blocking shared lock without creating the file, so concurrent CLI
/// observers never contend with one another (`tla/ServiceCliLockPriority.tla`).
pub fn is_runtime_startup_reserved(home_dir: &Path) -> Result<bool> {
    let home = match fs::canonicalize(home_dir) {
        Ok(home) => home,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(source) => {
            return Err(HomeError::ResolveRuntimeHome {
                path: home_dir.to_path_buf(),
                source,
            });
        }
    };
    let path = home.join(RUNTIME_STARTUP_LOCK_FILE_NAME);
    let Some(file) = open_existing_runtime_lock_readonly(&path)? else {
        return Ok(false);
    };
    match crate::local::file_lock::FileLock::try_shared(file) {
        Ok(lock) => {
            drop(lock);
            Ok(false)
        }
        Err(fs::TryLockError::WouldBlock) => Ok(true),
        Err(fs::TryLockError::Error(source)) => Err(HomeError::Lock { path, source }),
    }
}

/// Waits on a dedicated OS thread until any active exclusive runtime startup
/// reservation releases [`RUNTIME_STARTUP_LOCK_FILE_NAME`], using a shared lock
/// so multiple waiting CLI commands wake in parallel without serializing one
/// another (`tla/ServiceCliLockPriority.tla`).
pub async fn wait_for_runtime_startup(home_dir: &Path) -> Result<()> {
    let home_dir = home_dir.to_path_buf();
    let (send, receive) = nuclei::sync::oneshot::channel();
    let worker = std::thread::Builder::new()
        .name("gents-runtime-startup-observer".into())
        .spawn(move || {
            let result = (|| {
                let home = match fs::canonicalize(&home_dir) {
                    Ok(home) => home,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                    Err(source) => {
                        return Err(HomeError::ResolveRuntimeHome {
                            path: home_dir.clone(),
                            source,
                        });
                    }
                };
                let path = home.join(RUNTIME_STARTUP_LOCK_FILE_NAME);
                let Some(file) = open_existing_runtime_lock_readonly(&path)? else {
                    return Ok(());
                };
                crate::local::file_lock::FileLock::shared(file)
                    .map(drop)
                    .map_err(|source| HomeError::WaitForLock { path, source })
            })();
            let _ = send.send(result);
        })
        .map_err(HomeError::StartStartupWaiter)?;
    drop(worker);
    receive.await.map_err(HomeError::StartupWaiterStopped)?
}
