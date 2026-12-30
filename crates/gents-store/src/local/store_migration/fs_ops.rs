use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use sha2::{Digest as _, Sha256};

use super::{Result, StoreMigrationError};

pub(crate) fn sync_directory(path: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(path)
        .and_then(|file| file.sync_all())
        .map_err(|source| StoreMigrationError::SyncDirectory {
            path: path.to_path_buf(),
            source,
        })?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

pub(crate) fn sync_tree(root: &Path) -> Result<()> {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            return Err(StoreMigrationError::SymlinkPath { path });
        }
        if meta.is_dir() {
            sync_tree(&path)?;
        } else if meta.is_file() {
            File::open(&path)?.sync_all()?;
        } else {
            return Err(StoreMigrationError::SpecialFile { path });
        }
    }
    sync_directory(root)
}

pub(crate) fn exists_no_symlink(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() {
                return Err(StoreMigrationError::SymlinkPath {
                    path: path.to_path_buf(),
                });
            }
            Ok(true)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(StoreMigrationError::Inspect {
            path: path.to_path_buf(),
            source,
        }),
    }
}

pub fn compute_source_digest(source: &Path) -> Result<String> {
    fn collect(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)?;
            if meta.file_type().is_symlink() {
                return Err(StoreMigrationError::SymlinkPath { path });
            }
            if meta.is_dir() {
                collect(root, &path, out)?;
            } else if meta.is_file() {
                out.push(path.strip_prefix(root).unwrap_or(&path).to_path_buf());
            }
        }
        Ok(())
    }
    let mut rels = Vec::new();
    collect(source, source, &mut rels)?;
    rels.sort();
    let mut hasher = Sha256::new();
    for rel in rels {
        let full = source.join(&rel);
        let meta = fs::symlink_metadata(&full)?;
        hasher.update(rel.to_string_lossy().as_bytes());
        hasher.update([0]);
        hasher.update(meta.len().to_le_bytes());
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0u128, |d| d.as_nanos());
        hasher.update(mtime.to_le_bytes());
        let name = rel.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        if meta.len() <= 1024 * 1024
            || name == "MANIFEST"
            || name == "CURRENT"
            || name.starts_with(".gents-")
            || name.ends_with(".log")
            || name.ends_with(".wal")
        {
            hasher.update(fs::read(&full)?);
        }
        hasher.update([0xff]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

pub fn copy_store_tree(source: &Path, destination: &Path) -> Result<()> {
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let target = destination.join(entry.file_name());
        let metadata = fs::symlink_metadata(entry.path())?;
        if metadata.is_dir() {
            fs::create_dir(&target)?;
            copy_store_tree(&entry.path(), &target)?;
            fs::set_permissions(&target, metadata.permissions())?;
            sync_directory(&target)?;
        } else if metadata.is_file() {
            fs::copy(entry.path(), &target)?;
            File::open(&target)?.sync_all()?;
        } else {
            return Err(StoreMigrationError::SpecialFile { path: entry.path() });
        }
    }
    sync_directory(destination)
}

/// Fast non-fsyncing recursive copy for throwaway export scratch directories.
pub fn copy_store_tree_scratch(source: &Path, destination: &Path) -> Result<()> {
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let target = destination.join(entry.file_name());
        let metadata = fs::symlink_metadata(entry.path())?;
        if metadata.is_dir() {
            fs::create_dir(&target)?;
            copy_store_tree_scratch(&entry.path(), &target)?;
        } else if metadata.is_file() {
            fs::copy(entry.path(), &target)?;
        } else {
            return Err(StoreMigrationError::SpecialFile { path: entry.path() });
        }
    }
    Ok(())
}

#[cfg(feature = "http-server")]
pub(crate) fn verify_store_lock_matches(
    data: &Path,
    lock: &crate::local::home::StoreLock,
) -> Result<()> {
    let name = data
        .file_name()
        .ok_or(StoreMigrationError::UnnamedDataDirectory)?;
    let parent = data
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let canonical_parent =
        fs::canonicalize(parent).map_err(|_| StoreMigrationError::LockMismatch {
            data: data.to_path_buf(),
        })?;
    let expected = canonical_parent.join(format!("{}.lock", name.to_string_lossy()));
    if lock.path() != expected {
        return Err(StoreMigrationError::LockMismatch {
            data: data.to_path_buf(),
        });
    }
    Ok(())
}
