use std::any::Any;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

#[cfg(unix)]
use std::sync::Mutex;

use super::{default_data_dir, HomeError, Result, RUNTIME_STARTUP_LOCK_FILE_NAME};

/// The lock file holds the holder's pid on its first line. A holder that
/// begins to stop appends [`RELEASING`] before it releases anything, and never
/// withdraws it, so an opener that finds the lock held reads whether the
/// holder is in the act of shutting down (Lean `StoreHandoff`). The append is
/// one small write: a concurrent reader sees none of it (the holder still
/// serves at that read) or a prefix of it, and any byte after the pid line
/// counts as the declaration.
const RELEASING: &[u8] = b"releasing\n";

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
    /// The OS lock first, then any caller-attached release guards, then the notice.
    fn release_with(self, guards: ReleaseGuards) {
        let Self { lock, released } = self;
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
    lock_target(home_dir, StoreTarget::of(data_dir)?, false)
}

/// What a try of the store lock decides (Lean `StoreHandoff.decide`).
#[derive(Debug)]
pub enum StoreAttempt {
    Acquired(StoreLock),
    /// The holder declared that it is releasing.
    Wait(StoreLockHeld),
    Refused(StoreLockHeld),
}

pub fn try_store(home_dir: &Path, data_dir: &Path) -> Result<StoreAttempt> {
    try_target(home_dir, StoreTarget::of(data_dir)?)
}

fn try_target(home_dir: &Path, target: StoreTarget) -> Result<StoreAttempt> {
    match lock_target(home_dir, target, false) {
        Ok(lock) => Ok(StoreAttempt::Acquired(lock)),
        Err(HomeError::LockHeld(held)) if held.releasing => Ok(StoreAttempt::Wait(held)),
        Err(HomeError::LockHeld(held)) => Ok(StoreAttempt::Refused(held)),
        Err(error) => Err(error),
    }
}

/// Opens the store for a process that may start while its previous holder is
/// still shutting down. A serving holder is refused at once with its pid and
/// how to stop it. A holder that declared its release is awaited on the OS
/// lock itself, for at most `release_wait`, the opening operation's own
/// deadline; past it the holder is reported as still releasing. The wait runs
/// on a dedicated OS thread (see [`wait_for_store_release`]): an abandoned
/// wait drops the lock it later acquires.
pub async fn acquire_store(
    home_dir: &Path,
    data_dir: &Path,
    release_wait: Duration,
) -> Result<StoreLock> {
    acquire_target(home_dir, StoreTarget::of(data_dir)?, release_wait).await
}

/// [`acquire_store`] for a data directory that may not exist yet, as
/// [`lock_store_at`] takes it.
pub async fn acquire_store_at(
    home_dir: &Path,
    data_dir: &Path,
    release_wait: Duration,
) -> Result<StoreLock> {
    acquire_target(home_dir, StoreTarget::at(data_dir)?, release_wait).await
}

/// [`acquire_store_at`] on the home's default data directory, as
/// [`lock_home_store`] takes it.
pub async fn acquire_home_store(home_dir: &Path, release_wait: Duration) -> Result<StoreLock> {
    acquire_store_at(home_dir, &default_data_dir(home_dir), release_wait).await
}

async fn acquire_target(
    home_dir: &Path,
    target: StoreTarget,
    release_wait: Duration,
) -> Result<StoreLock> {
    match try_target(home_dir, target.clone())? {
        StoreAttempt::Acquired(lock) => Ok(lock),
        StoreAttempt::Refused(held) => Err(HomeError::LockHeld(held)),
        StoreAttempt::Wait(held) => {
            tracing::info!(
                home = %home_dir.display(),
                holder_pid = held.holder_pid,
                "waiting for the store's previous holder to release it"
            );
            let (receive, worker) = start_store_acquire_waiter(home_dir, target)?;
            drop(worker);
            match nuclei::time::timeout(release_wait, receive).await {
                Ok(acquired) => acquired.map_err(HomeError::ReleaseWaiterStopped)?,
                Err(_) => Err(HomeError::LockHeld(held)),
            }
        }
    }
}

fn start_store_acquire_waiter(
    home_dir: &Path,
    target: StoreTarget,
) -> Result<(
    nuclei::sync::oneshot::Receiver<Result<StoreLock>>,
    std::thread::JoinHandle<()>,
)> {
    let home_dir = home_dir.to_path_buf();
    let (send, receive) = nuclei::sync::oneshot::channel();
    let worker = std::thread::Builder::new()
        .name("gents-store-acquire-wait".into())
        .spawn(move || {
            let _ = send.send(lock_target(&home_dir, target, true));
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
            let result = StoreTarget::of(&data_dir)
                .and_then(|target| lock_target(&home_dir, target, true))
                .map(drop);
            let _ = send.send(result);
        })
        .map_err(HomeError::StartReleaseWaiter)?;
    Ok((receive, worker))
}

pub fn lock_home_store(home_dir: &Path) -> Result<StoreLock> {
    lock_store_at(home_dir, &default_data_dir(home_dir))
}

pub fn lock_store_at(home_dir: &Path, data_dir: &Path) -> Result<StoreLock> {
    lock_target(home_dir, StoreTarget::at(data_dir)?, false)
}

#[derive(Debug)]
pub struct StoreLockHeld {
    pub home: PathBuf,
    pub holder_pid: Option<u32>,
    /// The holder declared that it is stopping; reported only once the
    /// opener's own deadline passed while it waited for the release.
    pub releasing: bool,
}

impl std::fmt::Display for StoreLockHeld {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let holder = self
            .holder_pid
            .map(|pid| format!(" (process {pid})"))
            .unwrap_or_default();
        let home = self.home.display();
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
}

impl std::error::Error for StoreLockHeld {}

fn lock_target(home_dir: &Path, target: StoreTarget, wait: bool) -> Result<StoreLock> {
    use std::io::{Read as _, Seek as _, Write as _};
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
                let mut declared = Vec::new();
                let _ = (&mut file).take(64).read_to_end(&mut declared);
                let (pid, releasing) = match declared.iter().position(|byte| *byte == b'\n') {
                    Some(end) => (&declared[..end], end + 1 < declared.len()),
                    None => (&declared[..], false),
                };
                return Err(HomeError::LockHeld(StoreLockHeld {
                    home: home_dir.to_path_buf(),
                    holder_pid: std::str::from_utf8(pid)
                        .ok()
                        .and_then(|pid| pid.trim().parse::<u32>().ok()),
                    releasing,
                }));
            }
            Err(fs::TryLockError::Error(source)) => {
                return Err(HomeError::Lock { path, source });
            }
        }
    }
    file.set_len(0)?;
    file.rewind()?;
    writeln!(file, "{}", std::process::id())?;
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
