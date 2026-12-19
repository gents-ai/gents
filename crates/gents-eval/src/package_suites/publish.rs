use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};

use tempfile::{NamedTempFile, TempDir};

use super::{PackageSuitesError, PackageSuitesOptions};
use crate::runner::freeze::pack::write_pack_files;

pub(super) fn validate_output_paths(
    options: &PackageSuitesOptions,
) -> Result<(), PackageSuitesError> {
    let out_dir = &options.out_dir;
    if inspect_target(out_dir, true)? && !options.force && dir_is_non_empty(out_dir)? {
        return Err(PackageSuitesError::OutputNotEmpty(out_dir.clone()));
    }

    let resolved_out = resolve_through_existing_ancestor(out_dir)?;
    let resolved_suites = resolve_through_existing_ancestor(&options.suites_dir)?;
    if resolved_out.parent().is_none() {
        return Err(unsafe_path(out_dir, "refusing filesystem root"));
    }
    if resolved_out.starts_with(&resolved_suites) {
        return Err(unsafe_path(
            out_dir,
            format!(
                "output path overlaps input suites directory {}",
                options.suites_dir.display()
            ),
        ));
    }
    let cwd = std::env::current_dir()
        .and_then(|dir| dir.canonicalize())
        .ok();
    let home = std::env::home_dir().and_then(|dir| dir.canonicalize().ok());
    for (label, protected) in [
        ("input suites directory", Some(resolved_suites.as_path())),
        ("current working directory", cwd.as_deref()),
        ("user home directory", home.as_deref()),
    ] {
        if protected.is_some_and(|dir| dir == resolved_out || dir.starts_with(&resolved_out)) {
            return Err(unsafe_path(
                out_dir,
                format!("refusing {label} or its ancestor"),
            ));
        }
    }

    if let Some(archive_path) = &options.archive {
        if inspect_target(archive_path, false)? && !options.force {
            return Err(PackageSuitesError::ArchiveExists(archive_path.clone()));
        }
        let resolved_archive = resolve_through_existing_ancestor(archive_path)?;
        for (label, forbidden) in [
            ("output directory", resolved_out.as_path()),
            ("input suites directory", resolved_suites.as_path()),
        ] {
            if resolved_archive == forbidden || resolved_archive.starts_with(forbidden) {
                return Err(unsafe_path(
                    archive_path,
                    format!("archive path must not lie inside {label}"),
                ));
            }
        }
    }
    Ok(())
}

pub(super) fn publish(
    out_dir: &Path,
    archive_path: Option<&Path>,
    files: &BTreeMap<String, Vec<u8>>,
    archive_bytes: Option<&[u8]>,
    force: bool,
) -> Result<(), PackageSuitesError> {
    let parent = parent_dir(out_dir);
    std::fs::create_dir_all(parent).map_err(io_err(parent))?;
    let staging_holder = private_sibling_dir(parent, ".package-suites-stage-")?;
    let staging = staging_holder.path().join("pack");
    std::fs::create_dir_all(&staging).map_err(io_err(&staging))?;
    write_pack_files(&staging, files).map_err(|source| PackageSuitesError::StageWrite {
        path: staging.clone(),
        source,
    })?;

    let staged_archive = match (archive_path, archive_bytes) {
        (Some(path), Some(bytes)) => Some((path, stage_archive_file(path, bytes)?)),
        _ => None,
    };

    publish_staged_directory(out_dir, &staging, force)?;
    drop(staging_holder);

    if let Some((path, temp)) = staged_archive {
        persist_staged_archive(temp, path, force)?;
    }
    Ok(())
}

/// Validates target kind without following symlinks. Returns `true` if the path exists.
fn inspect_target(path: &Path, expect_dir: bool) -> Result<bool, PackageSuitesError> {
    if path.as_os_str().is_empty() || path.file_name().is_none() {
        return Err(unsafe_path(
            path,
            if expect_dir {
                "output path must name a directory"
            } else {
                "archive path must name a file"
            },
        ));
    }
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(io_err(path)(source)),
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(unsafe_path(path, "path must not be a symlink"));
            }
            if expect_dir && !meta.is_dir() {
                return Err(unsafe_path(path, "path exists and is not a directory"));
            }
            if !expect_dir && meta.is_dir() {
                return Err(unsafe_path(path, "path exists and is a directory"));
            }
            Ok(true)
        }
    }
}

fn dir_is_non_empty(dir: &Path) -> Result<bool, PackageSuitesError> {
    let mut entries = std::fs::read_dir(dir).map_err(io_err(dir))?;
    Ok(entries.next().transpose().map_err(io_err(dir))?.is_some())
}

/// Canonicalizes the deepest existing ancestor of `path` so symlinked parent
/// aliases resolve to the same real path even when the leaf does not exist yet.
fn resolve_through_existing_ancestor(path: &Path) -> Result<PathBuf, PackageSuitesError> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().map_err(io_err(path))?.join(path)
    };
    let mut tail: Vec<Option<OsString>> = Vec::new();
    let mut cursor = absolute.as_path();
    let mut resolved = loop {
        match cursor.canonicalize() {
            Ok(canonical) => break canonical,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                match cursor.components().next_back() {
                    Some(Component::Normal(name)) => tail.push(Some(name.to_os_string())),
                    Some(Component::ParentDir) => tail.push(None),
                    Some(Component::CurDir) => {}
                    _ => break cursor.to_path_buf(),
                }
                let Some(parent) = cursor.parent() else {
                    break PathBuf::new();
                };
                cursor = parent;
            }
            Err(source) => return Err(io_err(cursor)(source)),
        }
    };
    for segment in tail.into_iter().rev() {
        match segment {
            Some(name) => resolved.push(name),
            None => {
                resolved.pop();
            }
        }
    }
    Ok(resolved)
}

fn stage_archive_file(path: &Path, bytes: &[u8]) -> Result<NamedTempFile, PackageSuitesError> {
    let parent = parent_dir(path);
    std::fs::create_dir_all(parent).map_err(io_err(parent))?;
    let mut temp = tempfile::Builder::new()
        .prefix(".package-suites-archive-")
        .tempfile_in(parent)
        .map_err(io_err(parent))?;
    temp.write_all(bytes)
        .and_then(|()| temp.flush())
        .map_err(io_err(path))?;
    Ok(temp)
}

fn publish_staged_directory(
    out_dir: &Path,
    staging: &Path,
    force: bool,
) -> Result<(), PackageSuitesError> {
    let existing = inspect_target(out_dir, true)?;
    if !force {
        // POSIX rename replaces an empty target directory atomically and fails
        // with DirectoryNotEmpty if another writer populated it concurrently.
        return std::fs::rename(staging, out_dir).map_err(|source| {
            if matches!(
                source.kind(),
                std::io::ErrorKind::DirectoryNotEmpty | std::io::ErrorKind::AlreadyExists
            ) {
                PackageSuitesError::OutputNotEmpty(out_dir.to_owned())
            } else {
                io_err(out_dir)(source)
            }
        });
    }
    if !existing {
        return std::fs::rename(staging, out_dir).map_err(io_err(out_dir));
    }

    let backup_holder = private_sibling_dir(parent_dir(out_dir), ".package-suites-backup-")?;
    let backup = backup_holder.path().join("pack");
    std::fs::rename(out_dir, &backup).map_err(io_err(out_dir))?;
    if let Err(publish_error) = std::fs::rename(staging, out_dir) {
        if let Err(restore_error) = std::fs::rename(&backup, out_dir) {
            let kept = backup_holder.keep();
            return Err(PackageSuitesError::RestoreFailed {
                path: out_dir.to_owned(),
                backup: kept.join("pack"),
                source: restore_error,
            });
        }
        return Err(io_err(out_dir)(publish_error));
    }
    backup_holder.close().map_err(io_err(out_dir))
}

fn persist_staged_archive(
    temp: NamedTempFile,
    path: &Path,
    force: bool,
) -> Result<(), PackageSuitesError> {
    if force {
        temp.persist(path).map_err(|e| io_err(path)(e.error))?;
    } else {
        temp.persist_noclobber(path).map_err(|e| {
            if e.error.kind() == std::io::ErrorKind::AlreadyExists {
                PackageSuitesError::ArchiveExists(path.to_owned())
            } else {
                io_err(path)(e.error)
            }
        })?;
    }
    Ok(())
}

fn parent_dir(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn private_sibling_dir(parent: &Path, prefix: &str) -> Result<TempDir, PackageSuitesError> {
    tempfile::Builder::new()
        .prefix(prefix)
        .tempdir_in(parent)
        .map_err(io_err(parent))
}

fn unsafe_path(path: &Path, detail: impl Into<String>) -> PackageSuitesError {
    PackageSuitesError::UnsafePath {
        path: path.to_owned(),
        detail: detail.into(),
    }
}

fn io_err(path: &Path) -> impl FnOnce(std::io::Error) -> PackageSuitesError + '_ {
    move |source| PackageSuitesError::Io {
        path: path.to_owned(),
        source,
    }
}
