use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result};
use gents_store::local::file_lock::FileLock;

use crate::pack::BindAccess;

const PRIVATE_ROOT: &str = ".gents-bind";

const STALE: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SweepDecision {
    Keep,
    Remove,
}

fn sweep_decision(older_than_threshold: bool, owner_alive: bool) -> SweepDecision {
    match (owner_alive, older_than_threshold) {
        (true, _) | (false, false) => SweepDecision::Keep,
        (false, true) => SweepDecision::Remove,
    }
}

#[derive(Debug)]
struct PrivateBinding {
    dir: Option<tempfile::TempDir>,
    lock_path: PathBuf,
    lock: Option<FileLock>,
}

impl PrivateBinding {
    fn path(&self) -> &Path {
        self.dir
            .as_ref()
            .expect("private bind directory lives until Drop")
            .path()
    }
}

impl Drop for PrivateBinding {
    fn drop(&mut self) {
        drop(self.dir.take());
        // Release the lock handle before removing the sidecar file so Windows
        // does not reject the unlink with ERROR_SHARING_VIOLATION.
        drop(self.lock.take());
        if let Err(error) = std::fs::remove_file(&self.lock_path) {
            if error.kind() != std::io::ErrorKind::NotFound {
                tracing::debug!(%error, path = %self.lock_path.display(), "could not remove plugin bind lock");
            }
        }
    }
}

/// The approval a bound directory was shared under, rechecked before each
/// use because it can outlive an approval wait or a plugin host round.
pub trait InvocationConsent: std::fmt::Debug + Send + Sync {
    fn validate(&self) -> Result<()>;

    fn validate_plugin(
        &self,
        plugin: &str,
        artifact_digest: &str,
        input_digest: &str,
    ) -> Result<()>;
}

#[derive(Debug, Clone)]
pub struct BoundDir {
    dir: PathBuf,
    target: PathBuf,
    original: PathBuf,
    access: BindAccess,
    consent: Option<Arc<dyn InvocationConsent>>,
    _private: Option<Arc<PrivateBinding>>,
}

impl BoundDir {
    pub fn new(requested: &Path, within: Option<&Path>) -> Result<Self> {
        let canonical = requested
            .canonicalize()
            .with_context(|| format!("{} does not exist or cannot be read", requested.display()))?;
        anyhow::ensure!(
            canonical.is_dir(),
            "{} is not a directory",
            canonical.display()
        );
        if let Some(within) = within {
            let within = within.canonicalize().with_context(|| {
                format!("{} does not exist or cannot be read", within.display())
            })?;
            anyhow::ensure!(
                canonical.starts_with(&within),
                "{} is outside {}, the only directory this call may bind",
                canonical.display(),
                within.display()
            );
        }
        Ok(Self {
            target: canonical.clone(),
            original: canonical.clone(),
            dir: canonical,
            access: BindAccess::ReadWrite,
            consent: None,
            _private: None,
        })
    }

    pub(crate) fn folder(dir: &Path, access: BindAccess) -> Result<Self> {
        pin(dir, PinKind::Folder)?;
        Ok(Self {
            dir: dir.to_path_buf(),
            target: dir.to_path_buf(),
            original: dir.to_path_buf(),
            access,
            consent: None,
            _private: None,
        })
    }

    pub(crate) fn beside(file: &Path, access: BindAccess) -> Result<Self> {
        let dir = file
            .parent()
            .with_context(|| format!("{} has no folder", file.display()))?;
        let mut bound = Self::folder(dir, access)?;
        bound.target = file.to_path_buf();
        bound.original = file.to_path_buf();
        Ok(bound)
    }

    pub(crate) fn for_file(file: &Path, access: BindAccess) -> Result<Self, BindFileError> {
        let name = file
            .file_name()
            .with_context(|| format!("{} has no file name", file.display()))?;
        let identity = pin(file, PinKind::File)?;
        let mut last = None;
        for root in link_roots(file) {
            let private = match private_folder(&root) {
                Ok(private) => private,
                Err(error) => {
                    last = Some(error);
                    continue;
                }
            };
            let dir = private.path().canonicalize().map_err(anyhow::Error::from)?;
            let link = dir.join(name);
            match std::fs::hard_link(file, &link) {
                Ok(()) => {
                    if identity != identity_of(&link) {
                        return Err(anyhow::anyhow!(
                            "{} changed while it was being shared",
                            file.display()
                        )
                        .into());
                    }
                    return Ok(Self {
                        dir,
                        target: link,
                        original: file.to_path_buf(),
                        access,
                        consent: None,
                        _private: Some(Arc::new(private)),
                    });
                }
                Err(error) => last = Some(error.into()),
            }
        }
        let reason = last.map(|error| format!(": {error}")).unwrap_or_default();
        Err(NotLinkable(format!(
            "{} cannot be shared on its own{reason}",
            file.display()
        ))
        .into())
    }

    // A swap after this check and before the guest's first read is contained by WASI preopen resolution.
    pub fn recheck(&self) -> Result<()> {
        if let Some(consent) = &self.consent {
            consent.validate()?;
        }
        for path in [&self.dir, &self.target] {
            let now = path.canonicalize().with_context(|| {
                format!("{} no longer exists or cannot be read", path.display())
            })?;
            anyhow::ensure!(
                &now == path,
                "{} now resolves to {}; the bound path changed after it was validated",
                path.display(),
                now.display()
            );
        }
        anyhow::ensure!(
            !super::allowed::is_protected(&self.original)?,
            "Runtime permission files cannot be shared with a plugin."
        );
        Ok(())
    }

    pub fn with_consent(mut self, consent: Option<Arc<dyn InvocationConsent>>) -> Self {
        self.consent = consent;
        self
    }

    pub fn validate_invocation(
        &self,
        plugin: &str,
        artifact_digest: &str,
        input_digest: &str,
    ) -> Result<()> {
        if let Some(consent) = &self.consent {
            consent.validate_plugin(plugin, artifact_digest, input_digest)?;
        }
        Ok(())
    }

    pub fn path(&self) -> &Path {
        &self.dir
    }

    pub fn target(&self) -> &Path {
        &self.target
    }

    pub fn original(&self) -> &Path {
        &self.original
    }

    pub fn access(&self) -> BindAccess {
        self.access
    }
}

#[derive(Debug)]
pub(crate) struct NotLinkable(String);

impl std::fmt::Display for NotLinkable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NotLinkable {}

#[derive(Debug, thiserror::Error)]
pub(crate) enum BindFileError {
    #[error(transparent)]
    NotLinkable(#[from] NotLinkable),
    #[error(fmt = gents_protocol::error_chain::held)]
    Other(#[from] anyhow::Error),
}

type Identity = Option<(u64, u64)>;

#[cfg(unix)]
fn identity_of(path: &Path) -> Identity {
    use std::os::unix::fs::MetadataExt;
    std::fs::symlink_metadata(path)
        .ok()
        .map(|meta| (meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn identity_of(_: &Path) -> Identity {
    None
}

#[cfg(unix)]
fn handle_identity(file: &File) -> Identity {
    use std::os::unix::fs::MetadataExt;
    file.metadata().ok().map(|meta| (meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn handle_identity(_: &File) -> Identity {
    None
}

#[cfg(target_os = "linux")]
fn opened_path(file: &File) -> Option<PathBuf> {
    use std::os::fd::AsRawFd;
    std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd())).ok()
}

#[cfg(target_os = "macos")]
fn opened_path(file: &File) -> Option<PathBuf> {
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    let mut buffer = [0u8; libc::PATH_MAX as usize];
    // SAFETY: F_GETPATH writes a NUL-terminated path of at most PATH_MAX
    let status = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETPATH, buffer.as_mut_ptr()) };
    if status == -1 {
        return None;
    }
    let len = buffer.iter().position(|&byte| byte == 0)?;
    Some(PathBuf::from(std::ffi::OsStr::from_bytes(&buffer[..len])))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn opened_path(_: &File) -> Option<PathBuf> {
    None
}

enum PinKind {
    File,
    Folder,
}

// Nonblocking open prevents a swapped FIFO from hanging admission.
fn pin(path: &Path, kind: PinKind) -> Result<Identity> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let handle = options
        .open(path)
        .with_context(|| format!("{} cannot be read", path.display()))?;
    let meta = handle
        .metadata()
        .with_context(|| format!("{} cannot be read", path.display()))?;
    match kind {
        PinKind::File => anyhow::ensure!(meta.is_file(), "{} is not a file", path.display()),
        PinKind::Folder => anyhow::ensure!(meta.is_dir(), "{} is not a folder", path.display()),
    }
    let identity = handle_identity(&handle);
    if let Some(opened) = opened_path(&handle) {
        anyhow::ensure!(
            opened == path || named_in_pinned_folder(path, identity),
            "{} now resolves to {}; the path changed after it was validated",
            path.display(),
            opened.display()
        );
    }
    Ok(identity)
}

#[cfg(unix)]
fn named_in_pinned_folder(path: &Path, identity: Identity) -> bool {
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::OpenOptionsExt as _;
    let (Some(folder), Some(name), Some(_)) = (path.parent(), path.file_name(), identity) else {
        return false;
    };
    let Ok(dir) = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(folder)
    else {
        return false;
    };
    if opened_path(&dir).as_deref() != Some(folder) {
        return false;
    }
    let Ok(name) = std::ffi::CString::new(name.as_bytes()) else {
        return false;
    };
    // SAFETY: `dir` is an open directory and `name` a NUL-terminated name.
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return false;
    }
    // SAFETY: `fd` was just opened and is owned by nothing else.
    let named = unsafe { File::from_raw_fd(fd) };
    named.metadata().is_ok_and(|meta| meta.is_file()) && handle_identity(&named) == identity
}

#[cfg(not(unix))]
fn named_in_pinned_folder(_: &Path, _: Identity) -> bool {
    false
}

fn link_roots(file: &Path) -> Vec<PathBuf> {
    let Some(device) = identity_of(file).map(|(device, _)| device) else {
        return vec![std::env::temp_dir()];
    };
    let same_device = |path: &Path| identity_of(path).is_some_and(|(found, _)| found == device);
    let mut roots = vec![std::env::temp_dir()];
    let mut ancestors: Vec<PathBuf> = file.ancestors().skip(1).map(Path::to_path_buf).collect();
    ancestors.reverse();
    roots.extend(ancestors);
    roots.retain(|root| same_device(root));
    roots
}

fn private_folder(root: &Path) -> Result<PrivateBinding> {
    let shared = root.join(PRIVATE_ROOT);
    #[cfg(unix)]
    let create = {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = std::fs::DirBuilder::new();
        builder.mode(0o700);
        builder.create(&shared)
    };
    #[cfg(not(unix))]
    let create = std::fs::DirBuilder::new().create(&shared);
    match create {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => {
            return Err(error).with_context(|| format!("creating {}", shared.display()));
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::symlink_metadata(&shared)?;
        // SAFETY: geteuid has no preconditions and cannot fail.
        let me = unsafe { libc::geteuid() };
        anyhow::ensure!(
            meta.is_dir() && meta.uid() == me,
            "{} is not owned by this user",
            shared.display()
        );
    }
    sweep(&shared);
    let dir = tempfile::Builder::new()
        .prefix("b-")
        .tempdir_in(&shared)
        .with_context(|| format!("creating a private folder in {}", shared.display()))?;
    let name = dir
        .path()
        .file_name()
        .and_then(|name| name.to_str())
        .context("private bind folder has no UTF-8 name")?;
    let lock_path = bind_lock_path(&shared, name);
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .with_context(|| format!("creating {}", lock_path.display()))?;
    let lock =
        FileLock::exclusive(file).with_context(|| format!("locking {}", lock_path.display()))?;
    Ok(PrivateBinding {
        dir: Some(dir),
        lock_path,
        lock: Some(lock),
    })
}

fn sweep(shared: &Path) {
    let Ok(entries) = std::fs::read_dir(shared) else {
        return;
    };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if kind.is_file() {
            if let Some(dir_name) = name
                .strip_prefix('.')
                .and_then(|rest| rest.strip_suffix(".lock"))
                .filter(|dir_name| dir_name.starts_with("b-"))
            {
                if !shared.join(dir_name).exists() && !bind_lock_held(shared, dir_name) {
                    if let Err(error) = std::fs::remove_file(entry.path()) {
                        if error.kind() != std::io::ErrorKind::NotFound {
                            tracing::debug!(%error, "could not remove an orphaned plugin bind lock");
                        }
                    }
                }
            }
            continue;
        }
        if !kind.is_dir() || !name.starts_with("b-") {
            continue;
        }
        let old = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .is_ok_and(|modified| now.duration_since(modified).is_ok_and(|age| age > STALE));
        if sweep_decision(old, bind_lock_held(shared, &name)) != SweepDecision::Remove {
            continue;
        }
        if let Err(error) = std::fs::remove_dir_all(entry.path()) {
            tracing::debug!(%error, "could not remove a stale plugin bind folder");
            continue;
        }
        if let Err(error) = std::fs::remove_file(bind_lock_path(shared, &name)) {
            if error.kind() != std::io::ErrorKind::NotFound {
                tracing::debug!(%error, "could not remove a stale plugin bind lock");
            }
        }
    }
}

fn bind_lock_path(shared: &Path, name: &str) -> PathBuf {
    shared.join(format!(".{name}.lock"))
}

fn bind_lock_held(shared: &Path, name: &str) -> bool {
    let path = bind_lock_path(shared, name);
    let file = match std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return false,
        Err(error) => {
            tracing::debug!(%error, path = %path.display(), "could not open plugin bind lock; keeping its folder");
            return true;
        }
    };
    match FileLock::try_exclusive(file) {
        Ok(lock) => {
            drop(lock);
            false
        }
        Err(TryLockError::WouldBlock) => true,
        Err(TryLockError::Error(error)) => {
            tracing::debug!(%error, "could not inspect a plugin bind lock; keeping its folder");
            true
        }
    }
}

#[cfg(test)]
#[path = "bound_tests.rs"]
mod tests;
