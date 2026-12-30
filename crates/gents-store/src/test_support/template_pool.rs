use std::ffi::OsStr;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

const FORMAT_VERSION: u32 = 1;
const ROOT_DIR: &str = "gents-test-templates";
const HOME_DIR: &str = "home";
const METADATA_FILE: &str = "metadata.json";
const READY_FILE: &str = "READY";
const LIVE_FILE: &str = "live";
const OWNER_FILE: &str = "owner.json";
const GC_LOCK_FILE: &str = ".gc.lock";

struct Slot<M> {
    index: usize,
    in_use: AtomicBool,
    published: OnceLock<(PathBuf, M)>,
}

/// A live checkout from a [`TemplateHomePool`]. Until it is dropped, no other
/// checkout from the same pool in this process is given its slot; another
/// pool or process may hold the same slot at the same time.
pub struct TemplateLease {
    release: Box<dyn FnOnce() + Send + Sync>,
}

impl std::fmt::Debug for TemplateLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TemplateLease")
    }
}

impl Drop for TemplateLease {
    fn drop(&mut self) {
        let release = std::mem::replace(&mut self.release, Box::new(|| {}));
        release();
    }
}

/// Pool of cleanly shut-down template home directories, published on disk and
/// shared by every process of one test executable.
///
/// Each slot holds its own distinct node identity and encrypted Regolith store
/// created through the production owner. Concurrent checkouts from one pool in
/// one process take distinct slots, so that pool's concurrently live fixtures
/// never share a node DID; a dropped lease returns its slot for reuse over a
/// fresh temporary copy. Separate pools and separate processes share the same
/// slots, so their fixtures may share a node DID. A published slot is
/// immutable: every process copies it without a lock, and the first to find it
/// missing builds it under the slot's file lock while the others wait for that
/// build.
///
/// Slots are named for the test executable that seeds them. A process holds a
/// shared lock on its executable's slots for as long as its pool lives; a
/// builder removes the slots of an executable that is gone or rebuilt once no
/// process holds them.
pub struct TemplateHomePool<M> {
    namespace: &'static str,
    root: Option<PathBuf>,
    held: OnceLock<(PathBuf, std::fs::File)>,
    slots: Mutex<Vec<Arc<Slot<M>>>>,
}

impl<M> TemplateHomePool<M> {
    /// A pool whose slots hold what one `create` builds; `namespace` names
    /// that content apart from every other pool's.
    pub const fn new(namespace: &'static str) -> Self {
        Self {
            namespace,
            root: None,
            held: OnceLock::new(),
            slots: Mutex::new(Vec::new()),
        }
    }

    #[cfg(test)]
    pub(super) fn rooted_at(root: PathBuf, namespace: &'static str) -> Self {
        Self {
            namespace,
            root: Some(root),
            held: OnceLock::new(),
            slots: Mutex::new(Vec::new()),
        }
    }

    fn claim(&self) -> Arc<Slot<M>> {
        let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        let idle = slots.iter().find(|slot| {
            slot.in_use
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        });
        if let Some(idle) = idle {
            return Arc::clone(idle);
        }
        let slot = Arc::new(Slot {
            index: slots.len(),
            in_use: AtomicBool::new(true),
            published: OnceLock::new(),
        });
        slots.push(Arc::clone(&slot));
        slot
    }
}

impl<M> TemplateHomePool<M>
where
    M: Clone + Serialize + DeserializeOwned + Send + Sync + 'static,
{
    /// Checks out a slot, returning its directory and the metadata `create`
    /// returned when the slot was built. `create` receives the directory to
    /// build in, puts the home at [`template_home`] of it, and returns only
    /// once that home's store is released.
    pub async fn checkout<F, Fut>(&self, create: F) -> (TemplateLease, PathBuf, M)
    where
        F: FnOnce(PathBuf) -> Fut,
        Fut: Future<Output = M>,
    {
        let slot = self.claim();
        let lease = lease_for(Arc::clone(&slot));
        if let Some((dir, metadata)) = slot.published.get() {
            return (lease, dir.clone(), metadata.clone());
        }
        let templates = match self.held.get() {
            Some((templates, _live)) => templates.clone(),
            None => {
                let (root, namespace) = (self.root.clone(), self.namespace);
                let held =
                    blocking(move || hold_templates(root, namespace).expect("hold template slots"))
                        .await;
                self.held.get_or_init(|| held).0.clone()
            }
        };
        let dir = templates.join(format!("slot-{}", slot.index));
        let slot_dir = dir.clone();
        let published =
            blocking(move || read_published(&slot_dir).expect("read published template slot"))
                .await;
        let metadata = match published {
            Some(metadata) => metadata,
            None => build_slot(&dir, create).await,
        };
        let (dir, metadata) = slot.published.get_or_init(|| (dir, metadata));
        (lease, dir.clone(), metadata.clone())
    }
}

fn lease_for<M>(slot: Arc<Slot<M>>) -> TemplateLease
where
    M: Send + Sync + 'static,
{
    TemplateLease {
        release: Box::new(move || {
            slot.in_use.store(false, Ordering::Release);
        }),
    }
}

pub fn template_home(slot_dir: &Path) -> PathBuf {
    slot_dir.join(HOME_DIR)
}

async fn blocking<T, F>(work: F) -> T
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    nuclei::task::spawn_blocking(work)
        .join()
        .await
        .expect("template pool blocking task")
}

enum Claimed<M> {
    Published(M),
    Staging(Staging),
}

async fn build_slot<M, F, Fut>(dir: &Path, create: F) -> M
where
    M: Clone + Serialize + DeserializeOwned + Send + Sync + 'static,
    F: FnOnce(PathBuf) -> Fut,
    Fut: Future<Output = M>,
{
    let slot_dir = dir.to_path_buf();
    let claimed = blocking(move || {
        let build_lock = lock_slot(&slot_dir).expect("lock template slot");
        let templates = slot_dir.parent().expect("template slot parent");
        let root = templates.parent().expect("template root");
        let _best_effort = collect_stale(root, templates);
        match read_published(&slot_dir).expect("read published template slot") {
            Some(published) => Claimed::Published(published),
            None => Claimed::Staging(Staging {
                dir: Some(stage_slot(&slot_dir).expect("stage template slot")),
                build_lock: Some(build_lock),
            }),
        }
    })
    .await;
    let mut staging = match claimed {
        Claimed::Published(published) => return published,
        Claimed::Staging(staging) => staging,
    };
    let metadata = create(staging.path().to_path_buf()).await;
    let (slot_dir, published) = (dir.to_path_buf(), metadata.clone());
    blocking(move || {
        publish(staging.path(), &slot_dir, &published).expect("publish template slot");
        let _published = staging.dir.take();
    })
    .await;
    metadata
}

/// The directory a builder fills while it holds the slot's build lock. Dropped
/// before the slot is published (a panicking or cancelled `create`), it hands
/// the directory's removal to the blocking pool and releases the build lock
/// only after that removal, so the next builder never meets a directory still
/// being removed.
struct Staging {
    dir: Option<PathBuf>,
    build_lock: Option<std::fs::File>,
}

impl Staging {
    fn path(&self) -> &Path {
        self.dir.as_deref().expect("unpublished staging directory")
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        let Some(dir) = self.dir.take() else {
            return;
        };
        let build_lock = self.build_lock.take();
        let removal = nuclei::task::Builder::new().spawn_blocking(move || {
            let _removed = std::fs::remove_dir_all(&dir);
            drop(build_lock);
        });
        if let Ok(removal) = removal {
            removal.detach();
        }
    }
}

/// The seeding code is compiled into the test executable, so slots are named
/// for it and a rebuilt executable never reads a slot an older build seeded.
#[derive(PartialEq, Eq, Serialize, Deserialize)]
struct Executable {
    path: PathBuf,
    len: u64,
    modified_nanos: u64,
}

impl Executable {
    fn current() -> std::io::Result<Self> {
        Self::at(std::env::current_exe()?)
    }

    fn at(path: PathBuf) -> std::io::Result<Self> {
        let built = std::fs::metadata(&path)?;
        let modified = built
            .modified()?
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(std::io::Error::other)?;
        let modified_nanos = u64::try_from(modified.as_nanos()).map_err(std::io::Error::other)?;
        Ok(Self {
            path,
            len: built.len(),
            modified_nanos,
        })
    }

    fn is_current(&self) -> bool {
        Self::at(self.path.clone()).is_ok_and(|built| built == *self)
    }
}

fn template_key(namespace: &str, executable: &Executable) -> String {
    let mut hasher = blake3::Hasher::new();
    let mut field = |bytes: &[u8]| {
        hasher.update(&(bytes.len() as u64).to_le_bytes());
        hasher.update(bytes);
    };
    field(&FORMAT_VERSION.to_le_bytes());
    field(namespace.as_bytes());
    let ids = gents_protocol::schemas::HomePolicyIds::node_store();
    for collection in crate::schema::catalog::baseline(ids) {
        field(collection.name.as_bytes());
        field(collection.sdl.as_bytes());
    }
    for policy in gents_protocol::schemas::BuiltInPolicy::ALL {
        field(ids.id(policy).as_bytes());
        field(policy.definition().as_bytes());
    }
    field(executable.path.as_os_str().as_encoded_bytes());
    field(&executable.len.to_le_bytes());
    field(&executable.modified_nanos.to_le_bytes());
    hasher.finalize().to_hex().to_string()
}

fn hold_templates(
    root: Option<PathBuf>,
    namespace: &str,
) -> std::io::Result<(PathBuf, std::fs::File)> {
    let executable = Executable::current()?;
    let root = match root {
        Some(root) => root,
        None => private_root()?.to_path_buf(),
    };
    let templates = root.join(template_key(namespace, &executable));
    let live = hold_live(&root, &templates, &executable)?;
    Ok((templates, live))
}

/// The directory every pool of this user's processes publishes under, which
/// only this user can enter. A path of that name another user made first is
/// never used: the process publishes under a directory of its own instead.
fn private_root() -> std::io::Result<&'static Path> {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    if let Some(root) = ROOT.get() {
        return Ok(root);
    }
    let root = make_private_root(&std::env::temp_dir())?;
    Ok(ROOT.get_or_init(|| root))
}

#[cfg(unix)]
fn make_private_root(shared: &Path) -> std::io::Result<PathBuf> {
    use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, PermissionsExt as _};
    let uid = tempfile::NamedTempFile::new_in(shared)?
        .as_file()
        .metadata()?
        .uid();
    let root = shared.join(format!("{ROOT_DIR}-{uid}"));
    match std::fs::DirBuilder::new().mode(0o700).create(&root) {
        Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => return Err(error),
        _ => {}
    }
    let found = std::fs::symlink_metadata(&root)?;
    if !found.is_dir() || found.uid() != uid {
        let own = tempfile::Builder::new()
            .prefix(&format!("{ROOT_DIR}-"))
            .tempdir_in(shared)?;
        return Ok(own.keep());
    }
    if found.mode() & 0o077 != 0 {
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(root)
}

#[cfg(not(unix))]
fn make_private_root(shared: &Path) -> std::io::Result<PathBuf> {
    let root = shared.join(ROOT_DIR);
    std::fs::create_dir_all(&root)?;
    Ok(root)
}

fn open_lock(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
}

/// Takes the shared lock that keeps `templates` from being collected, after
/// recording the executable they belong to. The root's collection lock is held
/// from before the directory exists until the shared lock is held, so no
/// collector sees the directory between those steps. The locked file is never
/// written: a write through a shared byte-range lock fails on Windows.
fn hold_live(
    root: &Path,
    templates: &Path,
    executable: &Executable,
) -> std::io::Result<std::fs::File> {
    use std::io::Write as _;
    std::fs::create_dir_all(root)?;
    let collection = open_lock(&root.join(GC_LOCK_FILE))?;
    collection.lock()?;
    std::fs::create_dir_all(templates)?;
    let owner = templates.join(OWNER_FILE);
    if !owner.is_file() {
        let mut staged = tempfile::NamedTempFile::new_in(templates)?;
        staged.write_all(&serde_json::to_vec(executable)?)?;
        staged.persist(&owner).map_err(|persist| persist.error)?;
    }
    let live = open_lock(&templates.join(LIVE_FILE))?;
    live.lock_shared()?;
    Ok(live)
}

fn is_held(templates: &Path) -> bool {
    match std::fs::File::open(templates.join(LIVE_FILE)) {
        Ok(live) => live.try_lock().is_err(),
        Err(error) => error.kind() != std::io::ErrorKind::NotFound,
    }
}

fn belongs_to_a_current_executable(templates: &Path) -> bool {
    std::fs::read(templates.join(OWNER_FILE))
        .ok()
        .and_then(|owner| serde_json::from_slice::<Executable>(&owner).ok())
        .is_some_and(|executable| executable.is_current())
}

/// Removes every sibling of `current` under `root` that no process holds and
/// whose executable is gone or rebuilt, so no later process can name it. It
/// holds the root's collection lock throughout, so no process enters a sibling
/// it is judging, and gives way at once to a holder or another collector.
fn collect_stale(root: &Path, current: &Path) -> std::io::Result<()> {
    let collection = open_lock(&root.join(GC_LOCK_FILE))?;
    if collection.try_lock().is_err() {
        return Ok(());
    }
    for entry in std::fs::read_dir(root)? {
        let entry = entry?;
        let sibling = entry.path();
        if sibling == current || !entry.file_type()?.is_dir() {
            continue;
        }
        if is_held(&sibling) || belongs_to_a_current_executable(&sibling) {
            continue;
        }
        let _removed = std::fs::remove_dir_all(&sibling);
    }
    Ok(())
}

/// A slot is published once its `READY` file exists; from then on a failure
/// to read it is an error, never a slot to rebuild under its readers.
fn read_published<M>(slot_dir: &Path) -> std::io::Result<Option<M>>
where
    M: DeserializeOwned,
{
    if !slot_dir.join(READY_FILE).try_exists()? {
        return Ok(None);
    }
    let metadata = std::fs::read(slot_dir.join(METADATA_FILE))?;
    Ok(Some(serde_json::from_slice(&metadata)?))
}

fn sibling(slot_dir: &Path, suffix: &str) -> (PathBuf, String) {
    let parent = slot_dir.parent().expect("template slot parent");
    let name = slot_dir.file_name().expect("template slot name");
    (
        parent.to_path_buf(),
        format!("{}.{suffix}", name.to_string_lossy()),
    )
}

/// Takes the slot's build lock, which the operating system releases when its
/// holder exits. Only the lock's holder stages the slot, so a staging
/// directory found while holding it was left by a builder that died.
fn lock_slot(slot_dir: &Path) -> std::io::Result<std::fs::File> {
    let (parent, lock_name) = sibling(slot_dir, "lock");
    std::fs::create_dir_all(&parent)?;
    let lock = open_lock(&parent.join(lock_name))?;
    lock.lock()?;
    let (_, staging_prefix) = sibling(slot_dir, "staging.");
    for entry in std::fs::read_dir(&parent)? {
        let entry = entry?;
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with(&staging_prefix)
        {
            std::fs::remove_dir_all(entry.path())?;
        }
    }
    Ok(lock)
}

fn stage_slot(slot_dir: &Path) -> std::io::Result<PathBuf> {
    let (parent, prefix) = sibling(slot_dir, &format!("staging.{}.", std::process::id()));
    let staging = tempfile::Builder::new()
        .prefix(&prefix)
        .tempdir_in(parent)?;
    Ok(staging.keep())
}

fn publish<M>(staging: &Path, slot_dir: &Path, metadata: &M) -> std::io::Result<()>
where
    M: Serialize,
{
    seal(staging)?;
    std::fs::write(staging.join(METADATA_FILE), serde_json::to_vec(metadata)?)?;
    std::fs::write(staging.join(READY_FILE), [])?;
    if slot_dir.join(READY_FILE).try_exists()? {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!("template slot {} is already published", slot_dir.display()),
        ));
    }
    if slot_dir.try_exists()? {
        std::fs::remove_dir_all(slot_dir)?;
    }
    std::fs::rename(staging, slot_dir)
}

/// `data/LOCK` is not one of these: `regolith::Db::open_read_only` opens it
/// without `O_CREAT`, and copying it creates a fresh unlocked inode.
fn is_lock_file(name: &OsStr) -> bool {
    name == "data.lock" || name == ".sgax.lock"
}

#[cfg(unix)]
fn restrict_private_key(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    if path.extension().is_some_and(|extension| extension == "key") {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn restrict_private_key(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

fn seal(dir: &Path) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            seal(&path)?;
        } else if is_lock_file(&entry.file_name()) {
            std::fs::remove_file(&path)?;
        } else {
            restrict_private_key(&path)?;
        }
    }
    Ok(())
}

/// Copies a cleanly shut-down template home directory into `dst`, skipping
/// lock files and preserving private key file modes.
pub fn clone_template_home(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        if is_lock_file(&name) {
            continue;
        }
        let source_path = entry.path();
        let target_path = dst.join(&name);
        let kind = entry.file_type()?;
        if kind.is_dir() {
            clone_template_home(&source_path, &target_path)?;
        } else if kind.is_file() {
            std::fs::copy(&source_path, &target_path)?;
            restrict_private_key(&target_path)?;
        }
    }
    Ok(())
}
