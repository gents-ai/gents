use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

use anyhow::Context as _;
use gents_store::local::home::{account_homes, standard_home_dirs, SHELL_CONFIG_FILE_NAME};
use same_file::Handle;

static PROTECTED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

fn reserved_paths(home: &Path) -> [PathBuf; 7] {
    [
        super::file(home),
        super::lock_file(home),
        home.join(gents_store::local::home::PLUGIN_APPROVALS_LOCK_FILE_NAME),
        home.join(gents_store::local::home::WORKSPACE_APPROVALS_FILE_NAME),
        home.join(gents_store::local::home::WORKSPACE_APPROVALS_LOCK_FILE_NAME),
        home.join(gents_store::local::home::PLUGIN_APPROVALS_DIR_NAME),
        home.join(gents_store::local::home::PERMISSION_STAGING_DIR_NAME),
    ]
}

pub fn protect(home: &Path) {
    let home = home.canonicalize().unwrap_or_else(|_| home.to_path_buf());
    // Not a `reserved_paths` entry: `CommandProtection` refuses every command over a link among
    // those, and `shell.json` may be a link.
    let paths = reserved_paths(&home)
        .into_iter()
        .chain([home.join(SHELL_CONFIG_FILE_NAME)]);
    if let Ok(mut protected) = PROTECTED.lock() {
        for path in paths {
            if !protected.contains(&path) {
                protected.push(path);
            }
        }
    }
}

/// What `protect` reserved, and the `shell.json` of each standard home: a plain `gents` runs
/// what that one names, whichever home this runtime serves. Read each time, as setup may
/// remember another home meanwhile.
fn guarded() -> io::Result<Vec<PathBuf>> {
    let mut paths = PROTECTED
        .lock()
        .map_err(|_| io::Error::other("operator path guard is unavailable"))?
        .clone();
    let accounts = account_homes().map_err(io::Error::other)?;
    for home in standard_home_dirs(&accounts).map_err(io::Error::other)? {
        // Resolved as far as it exists, as the paths compared with it are.
        let home = home
            .ancestors()
            .find_map(|ancestor| {
                let below = home.strip_prefix(ancestor).ok()?;
                Some(ancestor.canonicalize().ok()?.join(below))
            })
            .unwrap_or_else(|| home.clone());
        let settings = home.join(SHELL_CONFIG_FILE_NAME);
        if !paths.contains(&settings) {
            paths.push(settings);
        }
    }
    Ok(paths)
}

pub struct CommandProtection {
    home: PathBuf,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    paths: Vec<PathBuf>,
}

impl CommandProtection {
    pub fn home(&self) -> &Path {
        &self.home
    }

    pub fn capture(home: &Path, supported: bool) -> anyhow::Result<Self> {
        use gents_loop::tool_policy::operator_paths::command_guard_allows;

        anyhow::ensure!(
            command_guard_allows(true, supported, true, true),
            "Command isolation for runtime permissions is unavailable. Use native file tools or a runtime with supported command isolation."
        );
        let canonical = home
            .canonicalize()
            .context("resolving command permission state")?;
        anyhow::ensure!(
            canonical == home,
            "The runtime permission home changed. Retry the command."
        );
        let paths = reserved_paths(home).to_vec();
        let links = visit_objects(&paths, true, single_linked)?;
        anyhow::ensure!(
            command_guard_allows(true, supported, true, links.into_iter().all(|single| single)),
            "A runtime permission file has a hard-link alias. Remove the alias outside this session, then retry the command."
        );
        Ok(Self {
            home: canonical,
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            paths,
        })
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    pub fn paths(&self) -> &[PathBuf] {
        &self.paths
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    pub fn ancestors(&self) -> std::collections::BTreeSet<PathBuf> {
        self.paths
            .iter()
            .flat_map(|path| path.ancestors().skip(1).map(Path::to_owned))
            .collect()
    }

    pub fn revalidate(&self) -> anyhow::Result<()> {
        Self::capture(&self.home, true).map(|_| ())
    }
}

fn single_linked(path: &Path) -> io::Result<bool> {
    let file = open_regular_file(path, true)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let links = file.metadata()?.nlink();
        if links == 0 {
            return Err(io::Error::other(
                "Runtime permission state changed during inspection. Retry the action.",
            ));
        }
        Ok(links == 1)
    }
    #[cfg(not(unix))]
    {
        let _ = file;
        Ok(false)
    }
}

/// Temporary permission data shares the reserved boundary of its final file.
/// Retained handles detect directory or object replacement before publication;
/// namespace changes after the last inspection remain a host filesystem premise.
pub fn write_permission_file(
    home: &Path,
    target: &Path,
    write: impl FnOnce(&mut fs::File) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let home = home
        .canonicalize()
        .context("resolving the permission home")?;
    anyhow::ensure!(
        target
            .parent()
            .context("permission target has no parent")?
            .canonicalize()?
            == home,
        "permission target is outside its runtime home"
    );
    let target = home.join(
        target
            .file_name()
            .context("permission target has no name")?,
    );
    let directory = home.join(gents_store::local::home::PERMISSION_STAGING_DIR_NAME);
    #[cfg(unix)]
    let create = {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = fs::DirBuilder::new();
        builder.mode(0o700);
        builder.create(&directory)
    };
    #[cfg(not(unix))]
    let create = fs::DirBuilder::new().create(&directory);
    match create {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error).context("creating permission staging directory"),
    }
    super::canonical_target(&directory, Some(true))?;
    let directory_identity = Handle::from_path(&directory)?;
    protect(&home);
    let mut staged =
        tempfile::NamedTempFile::new_in(&directory).context("staging runtime permissions")?;
    let file_identity = Handle::from_file(staged.as_file().try_clone()?)?;
    validate_staging(&directory, &directory_identity, &staged, &file_identity)?;
    write(staged.as_file_mut())?;
    staged
        .as_file()
        .sync_all()
        .context("flushing runtime permissions")?;
    validate_staging(&directory, &directory_identity, &staged, &file_identity)?;
    staged
        .persist(&target)
        .map_err(|error| error.error)
        .context("publishing runtime permissions")?;
    Ok(())
}

fn validate_staging(
    directory: &Path,
    directory_identity: &Handle,
    staged: &tempfile::NamedTempFile,
    file_identity: &Handle,
) -> anyhow::Result<()> {
    super::canonical_target(directory, Some(true))?;
    super::canonical_target(staged.path(), Some(false))?;
    anyhow::ensure!(
        Handle::from_path(directory)? == *directory_identity
            && regular_file(staged.path())? == *file_identity,
        "permission staging directory or file changed before publication"
    );
    Ok(())
}

/// Missing targets have already had their existing ancestors canonicalized
/// by the path owner. Object comparisons retain both handles until the
/// comparison finishes, including on filesystems that reuse closed file IDs.
///
/// Safety: an error is a path to refuse, as it may be one of those.
pub fn is_protected(path: &Path) -> anyhow::Result<bool> {
    told(path, guarded().and_then(|paths| inspect(&paths, path)))
}

fn told(path: &Path, answer: io::Result<bool>) -> anyhow::Result<bool> {
    answer.map_err(|cause| {
        let cause = format!("{:#}", anyhow::Error::from(cause));
        let path = path.display();
        tracing::warn!(%path, %cause, "a path is refused: whether it holds the operator's settings cannot be told");
        anyhow::anyhow!(
            "cannot tell whether {path} holds the operator's settings, so it is refused: {cause}"
        )
    })
}

/// WASI preopens reject links outside their root. Inspect physical descendants
/// without following links; an in-root link's target is visited at its own name.
/// Namespace changes after the final inspection remain a host filesystem premise.
pub fn ensure_mount_safe(root: &Path) -> anyhow::Result<()> {
    let paths = guarded()?;
    anyhow::ensure!(
        !mount_contains_protected(&paths, root)?,
        "The shared folder contains protected runtime permissions. Choose another file or folder."
    );
    Ok(())
}

#[doc(hidden)]
pub fn mount_contains_protected(paths: &[PathBuf], root: &Path) -> io::Result<bool> {
    let root = root.canonicalize()?;
    if paths
        .iter()
        .any(|guarded| root.starts_with(guarded) || guarded.starts_with(&root))
    {
        return Ok(true);
    }
    let objects = protected_objects(paths)?;
    if objects.is_empty() {
        return Ok(false);
    }
    let mut directories = vec![root.clone()];
    while let Some(directory) = directories.pop() {
        if directory.canonicalize()? != directory || !directory.starts_with(&root) {
            return Err(io::Error::other(
                "the shared folder changed during inspection",
            ));
        }
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_dir() {
                directories.push(entry.path());
            } else if kind.is_file() {
                let file = regular_file(&entry.path())?;
                if objects.contains(&file) {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

#[doc(hidden)]
pub fn inspect(paths: &[PathBuf], path: &Path) -> io::Result<bool> {
    if paths.iter().any(|guarded| path.starts_with(guarded)) {
        return Ok(true);
    }
    let canonical = match path.canonicalize() {
        Ok(path) => path,
        // A case-insensitive volume gives one name many spellings. Canonicalizing yields the
        // names the volume stored, but nothing stores the spelling of a missing one, and a write
        // below a missing guarded name creates it.
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let (stored, missing) = path
                .ancestors()
                .skip(1)
                .find_map(|ancestor| {
                    Some((
                        ancestor.canonicalize().ok()?,
                        path.strip_prefix(ancestor).ok()?,
                    ))
                })
                .unwrap_or_else(|| (PathBuf::new(), path));
            let spelled = stored.join(missing);
            let asked = folded(missing, cfg!(windows));
            return Ok(paths.iter().any(|guarded| {
                spelled.starts_with(guarded)
                    || guarded
                        .strip_prefix(&stored)
                        .is_ok_and(|rest| asked.starts_with(folded(rest, cfg!(windows))))
            }));
        }
        Err(error) => return Err(error),
    };
    if paths.iter().any(|guarded| canonical.starts_with(guarded)) {
        return Ok(true);
    }
    if fs::metadata(&canonical)?.is_dir() {
        return Ok(false);
    }
    let target = regular_file(&canonical)?;
    Ok(protected_objects(paths)?.contains(&target))
}

/// `path` as a volume that ignores case takes it and, with `windows`, as Windows opens it.
///
/// External premise: Windows drops the dots and spaces a name ends with, and `name:stream`, as
/// `name::$DATA`, opens a stream of `name`.
fn folded(path: &Path, windows: bool) -> PathBuf {
    path.components()
        .map(|component| {
            let mut name = component.as_os_str().to_string_lossy();
            if windows && matches!(component, Component::Normal(_)) {
                let file = name.split_once(':').map_or(&*name, |(file, _)| file);
                name = file.trim_end_matches(['.', ' ']).to_owned().into();
            }
            name.to_uppercase()
        })
        .collect()
}

fn is_shell_settings(path: &Path) -> bool {
    path.file_name() == Some(gents_store::local::home::SHELL_CONFIG_FILE_NAME.as_ref())
}

fn protected_objects(paths: &[PathBuf]) -> io::Result<Vec<Handle>> {
    visit_objects(paths, false, regular_file)
}

fn visit_objects<T>(
    paths: &[PathBuf],
    canonical_only: bool,
    inspect: impl Fn(&Path) -> io::Result<T>,
) -> io::Result<Vec<T>> {
    let mut objects = Vec::new();
    let mut remaining = paths.to_vec();
    while let Some(guarded) = remaining.pop() {
        let metadata = match fs::symlink_metadata(&guarded) {
            Ok(metadata) => metadata,
            // Nothing can exist below what is not a directory.
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                continue
            }
            Err(error) => return Err(error),
        };
        if metadata.is_symlink() && is_shell_settings(&guarded) && paths.contains(&guarded) {
            continue;
        }
        if canonical_only {
            if metadata.is_symlink() {
                return Err(io::Error::other(
                    "runtime permission state contains a symbolic link",
                ));
            }
            let canonical = match guarded.canonicalize() {
                Ok(path) => path,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            if canonical != guarded {
                return Err(io::Error::other(
                    "runtime permission state changed during inspection",
                ));
            }
        }
        if metadata.is_dir() {
            if let Some(entries) = optional_directory(&guarded)? {
                for entry in entries {
                    remaining.push(entry?.path());
                }
            }
        } else {
            if metadata.is_symlink() && fs::metadata(&guarded)?.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "operator state contains a directory link",
                ));
            }
            match inspect(&guarded) {
                Ok(current) => objects.push(current),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
    }
    Ok(objects)
}

#[doc(hidden)]
pub fn optional_directory(path: &Path) -> io::Result<Option<fs::ReadDir>> {
    match fs::read_dir(path) {
        Ok(entries) => Ok(Some(entries)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn regular_file(path: &Path) -> io::Result<Handle> {
    Handle::from_file(open_regular_file(path, false)?)
}

fn open_regular_file(path: &Path, _no_follow: bool) -> io::Result<fs::File> {
    if !fs::metadata(path)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "operator file identity is unavailable",
        ));
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK | if _no_follow { libc::O_NOFOLLOW } else { 0 });
    }
    let file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            options.read(false).write(true).open(path)?
        }
        Err(error) => return Err(error),
    };
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "operator file changed during inspection",
        ));
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use gents_store::local::home::HomeError;

    use super::*;

    #[test]
    fn a_name_windows_opens_as_a_guarded_one_folds_to_it_only_there() {
        let guarded = Path::new("gents/shell.json");
        let same =
            |asked: &str, windows| folded(Path::new(asked), windows) == folded(guarded, windows);
        for asked in [
            "gents/shell.json.",
            "gents/shell.json ",
            "gents/SHELL.JSON . .",
            "gents/shell.json::$DATA",
            "gents/shell.json:other",
            "gents/shell.json. ::$DATA",
            "gents./shell.json",
        ] {
            assert!(same(asked, true), "{asked:?}");
            assert!(!same(asked, false), "{asked:?}");
        }
        for asked in [
            "gents/shell.jsonl",
            "gents/shell..json",
            "gents/ shell.json",
            "gents/.shell.json",
        ] {
            assert!(!same(asked, true), "{asked:?}");
        }
        assert!(same("gents/Shell.JSON", false));
    }

    #[test]
    fn a_standard_home_below_a_file_refuses_no_other_path() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().canonicalize().unwrap();
        let home = root.join("home");
        fs::write(&home, "").unwrap();
        let shared = root.join("shared");
        fs::create_dir(&shared).unwrap();
        let notes = shared.join("notes.txt");
        fs::write(&notes, "").unwrap();
        let paths = [home.join(".gents").join(SHELL_CONFIG_FILE_NAME)];

        assert!(!inspect(&paths, &notes).unwrap());
        assert!(!mount_contains_protected(&paths, &shared).unwrap());
    }

    #[test]
    fn a_refusal_that_cannot_tell_says_why() {
        let unreadable = HomeError::RememberedHomeRead {
            path: "/config/gents/home".into(),
            source: io::ErrorKind::PermissionDenied.into(),
        };
        for (cause, said) in [
            (
                unreadable,
                "reading the remembered home file /config/gents/home: permission denied",
            ),
            (
                HomeError::AccountHomeUnresolved,
                "cannot resolve the OS account's home directory",
            ),
        ] {
            let refusal = told(Path::new("/work/notes.txt"), Err(io::Error::other(cause)));
            assert_eq!(
                refusal.unwrap_err().to_string(),
                format!(
                    "cannot tell whether /work/notes.txt holds the operator's settings, \
                     so it is refused: {said}"
                )
            );
        }
    }
}
