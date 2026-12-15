use std::collections::BTreeSet;
use std::io;
use std::path::{Component, Path, PathBuf};

#[cfg(target_os = "linux")]
pub mod linux;

pub const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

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
}
