use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use rapidhash::{HashSetExt, RapidHashSet};
use serde::{Deserialize, Serialize};

use super::bound::BindFileError;
use super::BoundDir;
use crate::pack::BindAccess;

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AllowedDir {
    pub path: PathBuf,
    pub access: BindAccess,
}

#[derive(Default, Serialize, Deserialize)]
struct Stored {
    #[serde(default)]
    dirs: Vec<AllowedDir>,
}

fn file(home: &Path) -> PathBuf {
    home.join(gents_store::local::home::ALLOWED_DIRS_FILE_NAME)
}

fn lock_file(home: &Path) -> PathBuf {
    home.join(gents_store::local::home::ALLOWED_DIRS_LOCK_FILE_NAME)
}

fn lock(home: &Path) -> Result<gents_store::local::file_lock::FileLock> {
    std::fs::create_dir_all(home).context("creating the allowed-folders home")?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock_file(home))
        .context("opening the allowed-folders lock")?;
    gents_store::local::file_lock::FileLock::exclusive(file).context("locking allowed folders")
}
pub fn list(home: &Path) -> Result<Vec<AllowedDir>> {
    let path = file(home);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).with_context(|| format!("reading {}", path.display())),
    };
    let mut stored: Stored = serde_json::from_slice(&bytes)
        .with_context(|| format!("{} is not a valid allowed-folders file", path.display()))?;
    stored.dirs.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(stored.dirs)
}

fn save(home: &Path, dirs: Vec<AllowedDir>) -> Result<()> {
    std::fs::create_dir_all(home).with_context(|| format!("creating {}", home.display()))?;
    let bytes = serde_json::to_vec_pretty(&Stored { dirs })?;
    let path = file(home);
    write_permission_file(home, &path, |file| {
        std::io::Write::write_all(file, &bytes).context("staging the allowed folders")
    })
}

pub fn add(home: &Path, path: &Path, access: BindAccess) -> Result<AllowedDir> {
    put(home, path, access, false)
}

/// An approval may widen a grant, but never downgrade a concurrent grant.
/// The path is the canonical target captured by the question before waiting.
/// All allowed-folder mutations share the same native exclusive lock.
pub fn grant_at_least(home: &Path, path: &Path, access: BindAccess) -> Result<AllowedDir> {
    put(home, path, access, true)
}

fn put(home: &Path, path: &Path, access: BindAccess, preserve_wider: bool) -> Result<AllowedDir> {
    let entry = if preserve_wider {
        prepare_answered_grant(home, path, access)?
    } else {
        prepare_grant(home, path, access)?
    };
    let _lock = lock(home)?;
    let mut dirs = list(home)?;
    let entry = put_entry(&mut dirs, entry, preserve_wider);
    save(home, dirs)?;
    Ok(entry)
}

pub(super) fn prepare_grant(home: &Path, path: &Path, access: BindAccess) -> Result<AllowedDir> {
    let path = path
        .canonicalize()
        .with_context(|| format!("{} does not exist or cannot be read", path.display()))?;
    anyhow::ensure!(
        path.is_dir() || path.is_file(),
        "{} is not a file or folder",
        path.display()
    );
    ensure_scope_path(&path, user_home().as_deref(), home)?;
    Ok(AllowedDir { path, access })
}

#[derive(Debug, thiserror::Error)]
#[error("The requested path changed or is unavailable: {}. Retry the action with its current path.", .0.display())]
pub struct PathChanged(pub PathBuf);

/// Consent records hold canonical targets; a later alias cannot select a
/// different target under an existing grant.
pub fn canonical_target(path: &Path, directory: Option<bool>) -> Result<PathBuf, PathChanged> {
    let current = path
        .canonicalize()
        .map_err(|_| PathChanged(path.to_owned()))?;
    if current != path
        || directory.is_some_and(|expected| {
            if expected {
                !current.is_dir()
            } else {
                !current.is_file()
            }
        })
    {
        return Err(PathChanged(path.to_owned()));
    }
    Ok(current)
}

/// A queued answer names the canonical path captured before the wait.
/// Following a replacement symlink would grant access to another target.
pub fn prepare_answered_grant(home: &Path, path: &Path, access: BindAccess) -> Result<AllowedDir> {
    let entry = prepare_grant(home, path, access)?;
    if entry.path != path {
        return Err(PathChanged(path.to_owned()).into());
    }
    Ok(entry)
}

pub fn put_entry(
    dirs: &mut Vec<AllowedDir>,
    mut entry: AllowedDir,
    preserve_wider: bool,
) -> AllowedDir {
    if preserve_wider {
        entry.access = dirs
            .iter()
            .filter(|existing| existing.path == entry.path)
            .fold(entry.access, |held, existing| held.max(existing.access));
    }
    dirs.retain(|existing| existing.path != entry.path);
    dirs.push(entry.clone());
    entry
}

pub fn remove(home: &Path, path: &Path) -> Result<bool> {
    let canonical = path.canonicalize().ok();
    let _lock = lock(home)?;
    let mut dirs = list(home)?;
    let before = dirs.len();
    dirs.retain(|entry| entry.path != path && Some(&entry.path) != canonical.as_ref());
    let removed = dirs.len() != before;
    if removed {
        save(home, dirs)?;
    }
    Ok(removed)
}

pub fn user_home() -> Option<PathBuf> {
    dirs::home_dir().and_then(|home| home.canonicalize().ok())
}

#[derive(Clone, Debug)]
pub struct Resolved {
    pub target: PathBuf,
    pub is_dir: bool,
}

impl Resolved {
    pub fn folder(&self) -> &Path {
        if self.is_dir {
            &self.target
        } else {
            self.target.parent().unwrap_or(&self.target)
        }
    }
}

pub fn resolve(
    requested: &str,
    workdir: Option<&Path>,
    user_home: Option<&Path>,
    gents_home: &Path,
) -> Result<Resolved, String> {
    let requested = requested.trim();
    let path = if requested == "~" || requested.starts_with("~/") {
        let home = user_home.ok_or("this system has no home folder to expand ~ against")?;
        home.join(requested.trim_start_matches('~').trim_start_matches('/'))
    } else if Path::new(requested).is_absolute() {
        PathBuf::from(requested)
    } else {
        workdir
            .ok_or_else(|| format!("{requested} is not an absolute path; give the full path"))?
            .join(requested)
    };
    let target = path
        .canonicalize()
        .map_err(|_| format!("{requested} does not exist or cannot be read"))?;
    reject_gents_home(&target, gents_home, requested)?;
    Ok(Resolved {
        is_dir: target.is_dir(),
        target,
    })
}

fn resolve_for_home_check(path: &Path, label: &str) -> Result<PathBuf, String> {
    if let Ok(canon) = path.canonicalize() {
        return Ok(canon);
    }
    if !path.is_absolute() {
        return Err(format!(
            "{label} must be an absolute path that can be verified outside the gents home"
        ));
    }
    if path
        .components()
        .any(|component| matches!(component, std::path::Component::ParentDir))
    {
        return Err(format!(
            "{label} contains '..' and does not exist; use a canonical path outside the gents home"
        ));
    }
    let mut tail = Vec::new();
    let mut cursor = path;
    loop {
        if let Ok(canon) = cursor.canonicalize() {
            let mut resolved = canon;
            for part in tail.into_iter().rev() {
                resolved.push(part);
            }
            return Ok(resolved);
        }
        let Some(name) = cursor.file_name() else {
            return Err(format!(
                "{label} could not be resolved to verify it is outside the gents home"
            ));
        };
        tail.push(name.to_os_string());
        let Some(parent) = cursor.parent() else {
            return Err(format!(
                "{label} could not be resolved to verify it is outside the gents home"
            ));
        };
        cursor = parent;
    }
}

/// Refuses any filesystem target that lies inside or contains `gents_home`.
/// Reused by both per-call `bind_dir` resolution and standing `manifold.fs` grants.
pub fn reject_gents_home(target: &Path, gents_home: &Path, label: &str) -> Result<(), String> {
    let target_canon = resolve_for_home_check(target, label)?;
    let home_canon = resolve_for_home_check(gents_home, &gents_home.display().to_string())?;
    for (candidate, home) in [
        (target_canon.as_path(), home_canon.as_path()),
        (target, gents_home),
    ] {
        if candidate.starts_with(home) {
            return Err(format!(
                "{label} is inside the gents home {}, which plugins never read or write. Give a path outside it; an agent whose tool root is the gents home has no folder a plugin can use, so give it a tool root outside the home",
                home.display()
            ));
        }
        if home.starts_with(candidate) {
            return Err(format!(
                "{label} contains the gents home {}, which plugins never read or write. Give a folder that does not contain it",
                home.display()
            ));
        }
    }
    Ok(())
}

fn too_broad(dir: &Path, user_home: Option<&Path>, gents_home: &Path) -> bool {
    dir.parent().is_none()
        || user_home.is_some_and(|home| home.starts_with(dir))
        || gents_home
            .canonicalize()
            .is_ok_and(|home| home.starts_with(dir))
}

fn ensure_scope_path(path: &Path, user_home: Option<&Path>, gents_home: &Path) -> Result<()> {
    anyhow::ensure!(
        !too_broad(path, user_home, gents_home)
            && !gents_home
                .canonicalize()
                .is_ok_and(|home| path.starts_with(home)),
        "{} is too broad or includes the gents home; allow a specific file or folder",
        path.display()
    );
    Ok(())
}

#[derive(Clone, Debug)]
pub struct Scope {
    entries: Vec<AllowedDir>,
}

impl Scope {
    pub fn load(
        gents_home: &Path,
        workdir: Option<&Path>,
        user_home: Option<&Path>,
    ) -> Result<Self> {
        Self::from_entries(gents_home, list(gents_home)?, workdir, user_home)
    }

    pub fn from_entries(
        gents_home: &Path,
        mut entries: Vec<AllowedDir>,
        workdir: Option<&Path>,
        user_home: Option<&Path>,
    ) -> Result<Self> {
        for entry in &entries {
            let path = canonical_target(&entry.path, None)
                .with_context(|| format!("allowed path {} is unavailable", entry.path.display()))?;
            ensure_scope_path(&path, user_home, gents_home)?;
        }
        let working = workdir
            .and_then(|dir| dir.canonicalize().ok())
            .filter(|dir| !too_broad(dir, user_home, gents_home));
        if let Some(workdir) = working {
            entries.push(AllowedDir {
                path: workdir,
                access: BindAccess::Read,
            });
        }
        Ok(Self { entries })
    }

    /// Lean `pluginScope`: this scope and, for a plugin whose pack came from
    /// this runtime's release, its agent's own folder read-write. Nothing is
    /// written to the allowed list.
    pub fn with_own_folder(
        mut self,
        gents_home: &Path,
        user_home: Option<&Path>,
        release: bool,
        own_folder: Option<&Path>,
    ) -> Self {
        self.entries
            .extend(own_folder_grant(gents_home, user_home, release, own_folder));
        self
    }

    pub fn granted(&self, target: &Path) -> Option<BindAccess> {
        self.entries
            .iter()
            .filter(|entry| {
                canonical_target(&entry.path, None).is_ok_and(|root| target.starts_with(root))
            })
            .map(|entry| entry.access)
            .max()
    }
}

/// Lean `ownFolderGrant`: a folder the allowed list could never hold is
/// never granted.
fn own_folder_grant(
    gents_home: &Path,
    user_home: Option<&Path>,
    release: bool,
    own_folder: Option<&Path>,
) -> Option<AllowedDir> {
    if !release {
        return None;
    }
    let path = own_folder?.canonicalize().ok()?;
    ensure_scope_path(&path, user_home, gents_home).ok()?;
    Some(AllowedDir {
        path,
        access: BindAccess::ReadWrite,
    })
}

/// The digests of the core pack archives this build carries: Lean
/// `ownFolderGrant`'s `release`. A registry build of the same coordinate has
/// another digest and is not release.
#[derive(Clone, Debug, Default)]
pub struct ReleaseDigests(RapidHashSet<String>);

impl ReleaseDigests {
    pub fn embedded() -> Self {
        static EMBEDDED: std::sync::LazyLock<ReleaseDigests> = std::sync::LazyLock::new(|| {
            ReleaseDigests::of_archives(
                gents_core_packs::archives()
                    .iter()
                    .map(|(_, archive)| *archive),
            )
        });
        EMBEDDED.clone()
    }

    pub fn of_archives<'a, I>(archives: I) -> Self
    where
        I: IntoIterator<Item = &'a [u8]>,
    {
        use crate::pack::archive::{peek_header, Bounds};
        Self::from_digests(archives.into_iter().filter_map(|archive| {
            peek_header(archive, Bounds::default())
                .inspect_err(|error| {
                    tracing::warn!(
                        error = %format!("{error:#}"),
                        "a core pack archive has no readable header; its plugins are not release"
                    );
                })
                .ok()
                .map(|header| header.digest)
        }))
    }

    pub fn from_digests<I, S>(digests: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut set = RapidHashSet::new();
        set.extend(digests.into_iter().map(Into::into));
        Self(set)
    }

    pub fn contains(&self, digest: &str) -> bool {
        self.0.contains(digest)
    }

    pub fn is_release(&self, record: &super::store::InstalledPlugin) -> bool {
        record
            .owner_pack_digest
            .as_deref()
            .is_some_and(|digest| self.0.contains(digest))
    }
}

pub fn bind(
    resolved: &Resolved,
    access: BindAccess,
    folder_allowed: bool,
) -> Result<BoundDir, String> {
    let failed = |error: anyhow::Error| format!("{error:#}");
    if resolved.is_dir {
        return BoundDir::folder(&resolved.target, access).map_err(failed);
    }
    if !resolved.target.is_file() {
        return Err(format!(
            "{} is not a file or folder",
            resolved.target.display()
        ));
    }
    match BoundDir::for_file(&resolved.target, access) {
        Err(BindFileError::NotLinkable(_)) if folder_allowed && access == BindAccess::Read => {
            BoundDir::beside(&resolved.target, access).map_err(failed)
        }
        Err(error @ BindFileError::NotLinkable(_)) => Err(format!(
            "{error:#}; allow its folder with `gents config pack plugin dirs add {}`",
            resolved.folder().display()
        )),
        Err(BindFileError::Other(error)) => Err(failed(error)),
        Ok(bound) => Ok(bound),
    }
}

mod protected;
pub use protected::ensure_mount_safe;
pub use protected::write_permission_file;
pub use protected::CommandProtection;
pub use protected::{is_protected, protect};

#[cfg(test)]
#[path = "allowed_tests.rs"]
mod tests;
