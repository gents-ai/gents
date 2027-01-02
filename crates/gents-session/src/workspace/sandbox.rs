use std::collections::BTreeSet;
use std::io;
use std::path::{Component, Path, PathBuf};

#[cfg(target_os = "linux")]
pub mod linux;

pub const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

const MACOS_DATA_VOLUME_PREFIX: &str = "/System/Volumes/Data";
const MACOS_FIRMLINKS_TABLE_PATH: &str = "/usr/share/firmlinks";
const REQUIRED_MACOS_FIRMLINK_ROOT: &str = "/Users";

#[derive(Debug, thiserror::Error)]
pub enum FirmlinkTableError {
    #[error("reading macOS firmlink table {}: {source}", path.display())]
    Read {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("malformed macOS firmlink entry on line {line}: {entry:?}")]
    MalformedEntry { line: usize, entry: String },
    #[error("macOS firmlink table {} declared no mappings", path.display())]
    Empty { path: PathBuf },
    #[error("macOS firmlink table {} is missing required mapping for {root}", path.display())]
    MissingRequiredRoot { path: PathBuf, root: &'static str },
}

/// macOS APFS firmlink mount pairs `(system_prefix, data_prefix)` mapping the
/// system view (such as `/Users`) to `/System/Volumes/Data/...`.
///
/// External premise: macOS Seatbelt evaluates `(subpath ...)` rules against
/// the firmlink-resolved system-volume spelling (e.g. `/Users/...`), whereas
/// callers or `canonicalize` may supply `/System/Volumes/Data/...`, and
/// pre-resolution operations can name either spelling. The host table at
/// `/usr/share/firmlinks` is tab-separated `<system_path>\t<data_relative>`.
/// Missing, unreadable, empty, malformed, or `/Users`-lacking tables fail
/// closed so a broken host table cannot silently drop deny rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacosFirmlinks {
    mappings: Vec<(PathBuf, PathBuf)>,
}

impl MacosFirmlinks {
    pub fn load() -> Result<Self, FirmlinkTableError> {
        Self::load_from(Path::new(MACOS_FIRMLINKS_TABLE_PATH))
    }

    pub fn load_from(path: &Path) -> Result<Self, FirmlinkTableError> {
        let contents =
            std::fs::read_to_string(path).map_err(|source| FirmlinkTableError::Read {
                path: path.to_path_buf(),
                source,
            })?;
        let table = Self::parse_table(&contents)?;
        if table.mappings.is_empty() {
            return Err(FirmlinkTableError::Empty {
                path: path.to_path_buf(),
            });
        }
        if !table
            .mappings
            .iter()
            .any(|(system_prefix, _)| system_prefix == Path::new(REQUIRED_MACOS_FIRMLINK_ROOT))
        {
            return Err(FirmlinkTableError::MissingRequiredRoot {
                path: path.to_path_buf(),
                root: REQUIRED_MACOS_FIRMLINK_ROOT,
            });
        }
        Ok(table)
    }

    pub fn parse_table(contents: &str) -> Result<Self, FirmlinkTableError> {
        let data_root = Path::new(MACOS_DATA_VOLUME_PREFIX);
        let mut mappings = Vec::new();
        for (index, raw_line) in contents.lines().enumerate() {
            let trimmed = raw_line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let Some((system, data_rel)) = raw_line.split_once('\t') else {
                return Err(FirmlinkTableError::MalformedEntry {
                    line: index + 1,
                    entry: raw_line.to_owned(),
                });
            };
            let system_path = PathBuf::from(system.trim());
            let data_rel_path = Path::new(data_rel.trim());
            if data_rel.contains('\t')
                || !is_valid_firmlink_system_path(&system_path)
                || !is_valid_firmlink_data_relative(data_rel_path)
            {
                return Err(FirmlinkTableError::MalformedEntry {
                    line: index + 1,
                    entry: raw_line.to_owned(),
                });
            }
            mappings.push((system_path, data_root.join(data_rel_path)));
        }
        Ok(Self { mappings })
    }

    /// Returns any APFS firmlink twin spelling for `path`.
    ///
    /// Ordering: paths under `/System/Volumes/Data` are matched only against
    /// `data_prefix` so `/System/Volumes/Data` itself or a non-firmlinked
    /// child never collapses to `/` or gets double-prefixed. `Path::strip_prefix`
    /// is component-wise, so sibling names like `/Users2` never match `/Users`.
    pub fn aliases(&self, path: &Path) -> Vec<PathBuf> {
        let mut aliases = Vec::new();
        let from_data = path.starts_with(MACOS_DATA_VOLUME_PREFIX);
        for (system_prefix, data_prefix) in &self.mappings {
            let (source, target) = if from_data {
                (data_prefix, system_prefix)
            } else {
                (system_prefix, data_prefix)
            };
            if let Ok(rest) = path.strip_prefix(source) {
                let alias = join_firmlink_prefix(target, rest);
                if alias != path && !aliases.contains(&alias) {
                    aliases.push(alias);
                }
            }
        }
        aliases
    }
}

fn is_valid_firmlink_system_path(path: &Path) -> bool {
    if !path.is_absolute() || path.starts_with(MACOS_DATA_VOLUME_PREFIX) {
        return false;
    }
    let mut saw_normal = false;
    for component in path.components() {
        match component {
            Component::RootDir => {}
            Component::Normal(_) => saw_normal = true,
            Component::CurDir | Component::ParentDir | Component::Prefix(_) => return false,
        }
    }
    saw_normal
}

fn is_valid_firmlink_data_relative(path: &Path) -> bool {
    let mut saw_normal = false;
    for component in path.components() {
        match component {
            Component::Normal(_) => saw_normal = true,
            Component::RootDir
            | Component::CurDir
            | Component::ParentDir
            | Component::Prefix(_) => {
                return false;
            }
        }
    }
    saw_normal
}

fn join_firmlink_prefix(prefix: &Path, rest: &Path) -> PathBuf {
    if rest.as_os_str().is_empty() {
        prefix.to_path_buf()
    } else {
        prefix.join(rest)
    }
}

/// Normalizes each denied path lexically and, whenever any existing prefix
/// resolves through symbolic links, includes that canonical target too so
/// symlinked ancestors cannot bypass a sandbox read denial.
pub fn expand_denied_paths(paths: &[PathBuf]) -> BTreeSet<PathBuf> {
    let mut expanded = BTreeSet::new();
    for path in paths {
        let normalized = normalize_lexical(path);
        if let Some(resolved) = resolve_existing_prefix(&normalized) {
            expanded.insert(resolved);
        }
        expanded.insert(normalized);
    }
    expanded
}

/// Expands denied paths via `expand_denied_paths` and adds macOS APFS
/// firmlink twin spellings for every normalized and symlink-resolved path.
pub fn expand_macos_denied_paths(
    paths: &[PathBuf],
    firmlinks: &MacosFirmlinks,
) -> BTreeSet<PathBuf> {
    let base = expand_denied_paths(paths);
    let mut expanded = BTreeSet::new();
    for path in base {
        expanded.extend(firmlinks.aliases(&path));
        expanded.insert(path);
    }
    expanded
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut normalized = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

fn resolve_existing_prefix(path: &Path) -> Option<PathBuf> {
    let mut ancestor = path;
    let mut suffix = Vec::new();
    loop {
        match ancestor.canonicalize() {
            Ok(mut resolved) => {
                for component in suffix.into_iter().rev() {
                    resolved.push(component);
                }
                return Some(resolved);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let name = ancestor.file_name()?;
                suffix.push(name.to_os_string());
                ancestor = ancestor.parent()?;
            }
            Err(_) => return None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxBackend {
    None,
    MacosSeatbelt,
    LinuxLandlock,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinuxSandboxConfig {
    pub writable_root: Option<PathBuf>,
    pub network: gents_loop::tool_policy::CommandNetworkMode,
    pub deny_hard_links: bool,
    pub denied_paths: Vec<PathBuf>,
    /// True only for Unrestricted commands guarded solely against operator
    /// permission-state tampering (`linux_operator_state_guard`).
    pub allow_writes_outside_denied: bool,
}

pub fn host_sandbox_backend() -> SandboxBackend {
    #[cfg(target_os = "macos")]
    {
        if std::path::Path::new(SANDBOX_EXEC).exists() {
            SandboxBackend::MacosSeatbelt
        } else {
            SandboxBackend::None
        }
    }
    #[cfg(target_os = "linux")]
    {
        if linux::landlock_abi_version().is_some() {
            SandboxBackend::LinuxLandlock
        } else {
            SandboxBackend::None
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        SandboxBackend::None
    }
}

pub fn workspace_write_sandbox_enforced() -> bool {
    host_sandbox_backend() != SandboxBackend::None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expand_denied_paths_normalizes_dotdot_and_resolves_symlinked_prefixes() {
        let root = tempfile::tempdir().unwrap();
        let real_dir = root.path().join("real");
        std::fs::create_dir_all(&real_dir).unwrap();
        let link_dir = root.path().join("link");
        std::os::unix::fs::symlink(&real_dir, &link_dir).unwrap();

        let requested = link_dir.join("sub/../definitions/cases");
        let expanded = expand_denied_paths(&[requested]);
        let canonical_real = std::fs::canonicalize(&real_dir).unwrap();
        assert!(expanded.contains(&canonical_real.join("definitions/cases")));
        assert!(expanded.contains(&link_dir.join("definitions/cases")));
    }

    #[test]
    fn macos_firmlinks_parse_table_and_expand_boundaries() {
        let table = MacosFirmlinks::parse_table(
            "# comment\n\n/Users\tUsers\n/Volumes\tVolumes\n/private\tprivate\n/usr/local\tusr/local\n/opt\topt\n/opt\topt\n",
        )
        .unwrap();
        assert_eq!(
            table.aliases(Path::new("/System/Volumes/Data/Users/alice/.ssh")),
            vec![PathBuf::from("/Users/alice/.ssh")]
        );
        assert_eq!(
            table.aliases(Path::new("/Users/alice/.ssh")),
            vec![PathBuf::from("/System/Volumes/Data/Users/alice/.ssh")]
        );
        assert_eq!(
            table.aliases(Path::new("/Users")),
            vec![PathBuf::from("/System/Volumes/Data/Users")]
        );
        assert_eq!(
            table.aliases(Path::new("/System/Volumes/Data/Users")),
            vec![PathBuf::from("/Users")]
        );
        assert_eq!(
            table.aliases(Path::new("/Volumes/External/.gents")),
            vec![PathBuf::from(
                "/System/Volumes/Data/Volumes/External/.gents"
            )]
        );
        assert_eq!(
            table.aliases(Path::new("/System/Volumes/Data/Volumes/External/.gents")),
            vec![PathBuf::from("/Volumes/External/.gents")]
        );
        assert_eq!(
            table.aliases(Path::new("/usr/local/bin/x")),
            vec![PathBuf::from("/System/Volumes/Data/usr/local/bin/x")]
        );
        assert_eq!(
            table.aliases(Path::new("/System/Volumes/Data/usr/local/bin/x")),
            vec![PathBuf::from("/usr/local/bin/x")]
        );
        assert_eq!(
            table.aliases(Path::new("/opt/bin/tool")),
            vec![PathBuf::from("/System/Volumes/Data/opt/bin/tool")]
        );
        for unmapped in [
            "/System/Volumes/Data",
            "/System/Volumes/Data/not-a-firmlink/x",
            "/tmp/scratch",
            "/Users2/alice/.ssh",
            "/",
        ] {
            assert!(
                table.aliases(Path::new(unmapped)).is_empty(),
                "unexpected alias for {unmapped}"
            );
        }

        for invalid in [
            "/\tUsers\n",
            "/System/Volumes/Data/Users\tElsewhere\n",
            "/Users\t../etc\n",
            "/Users\t/Users\n",
            "/unused\t\n",
            "/unused2\t.\n",
            "/unused3\t   \n",
            "relative\trelative\n",
            "no_tab_entry\n",
            "/Users\tUsers\textra\n",
        ] {
            assert!(
                matches!(
                    MacosFirmlinks::parse_table(invalid),
                    Err(FirmlinkTableError::MalformedEntry { line: 1, .. })
                ),
                "expected MalformedEntry for {invalid:?}"
            );
        }
    }

    #[test]
    fn macos_firmlinks_load_from_fails_closed_on_missing_invalid_or_incomplete_tables() {
        let folder = tempfile::tempdir().unwrap();
        assert!(matches!(
            MacosFirmlinks::load_from(&folder.path().join("missing")),
            Err(FirmlinkTableError::Read { source, .. }) if source.kind() == io::ErrorKind::NotFound
        ));
        assert!(matches!(
            MacosFirmlinks::load_from(folder.path()),
            Err(FirmlinkTableError::Read { .. })
        ));

        let comments_only = folder.path().join("empty-firmlinks");
        std::fs::write(&comments_only, "# only comments\n\n").unwrap();
        assert!(matches!(
            MacosFirmlinks::load_from(&comments_only),
            Err(FirmlinkTableError::Empty { .. })
        ));

        let malformed = folder.path().join("malformed-firmlinks");
        std::fs::write(&malformed, "/Users\tUsers\nbad-entry\n").unwrap();
        assert!(matches!(
            MacosFirmlinks::load_from(&malformed),
            Err(FirmlinkTableError::MalformedEntry { line: 2, .. })
        ));

        let missing_users = folder.path().join("missing-users-firmlinks");
        std::fs::write(&missing_users, "/Volumes\tVolumes\n").unwrap();
        assert!(matches!(
            MacosFirmlinks::load_from(&missing_users),
            Err(FirmlinkTableError::MissingRequiredRoot { root: "/Users", .. })
        ));

        let valid = folder.path().join("valid-firmlinks");
        std::fs::write(&valid, "/Users\tUsers\n/Volumes\tVolumes\n").unwrap();
        let table = MacosFirmlinks::load_from(&valid).unwrap();
        assert_eq!(
            table.aliases(Path::new("/System/Volumes/Data/Users/alice/.ssh")),
            vec![PathBuf::from("/Users/alice/.ssh")]
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_firmlinks_load_and_expand_denied_paths() {
        let firmlinks = MacosFirmlinks::load().unwrap();
        assert_eq!(
            firmlinks.aliases(Path::new("/Users/alice/.ssh")),
            vec![PathBuf::from("/System/Volumes/Data/Users/alice/.ssh")]
        );
        assert_eq!(
            firmlinks.aliases(Path::new("/System/Volumes/Data/Users/alice/.ssh")),
            vec![PathBuf::from("/Users/alice/.ssh")]
        );
        assert_eq!(
            firmlinks.aliases(Path::new("/System/Volumes/Data/Volumes/External/secret")),
            vec![PathBuf::from("/Volumes/External/secret")]
        );

        let expanded = expand_macos_denied_paths(
            &[
                PathBuf::from("/System/Volumes/Data/Users/alice/secret"),
                PathBuf::from("/System/Volumes/Data/Volumes/External/secret"),
            ],
            &firmlinks,
        );
        for expected in [
            "/Users/alice/secret",
            "/System/Volumes/Data/Users/alice/secret",
            "/Volumes/External/secret",
            "/System/Volumes/Data/Volumes/External/secret",
        ] {
            assert!(
                expanded.contains(Path::new(expected)),
                "{expected} missing from expanded denied paths: {expanded:?}"
            );
        }

        let folder = tempfile::tempdir().unwrap();
        let raw = folder.path().join("secret");
        let canonical = folder.path().canonicalize().unwrap().join("secret");
        let data_canonical = firmlinks
            .aliases(&canonical)
            .into_iter()
            .find(|alias| alias.starts_with(MACOS_DATA_VOLUME_PREFIX))
            .expect("macOS tempdir canonical path must lie under an APFS firmlink");
        if raw != canonical {
            assert!(
                firmlinks.aliases(&raw).is_empty(),
                "raw symlinked tempdir path should not match firmlink directly: {}",
                raw.display()
            );
        }
        let expanded_symlinked = expand_macos_denied_paths(std::slice::from_ref(&raw), &firmlinks);
        assert!(expanded_symlinked.contains(&raw));
        assert!(expanded_symlinked.contains(&canonical));
        assert!(expanded_symlinked.contains(&data_canonical));
    }
}
