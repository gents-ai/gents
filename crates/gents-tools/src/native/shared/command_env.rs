use gents_documents::callback::is_secret_env_name;
use rapidhash::RapidHashMap;

pub(crate) const FALLBACK_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";
const CORE_ENV_VARS: &[&str] = &[
    "PATH",
    "SHELL",
    "TMPDIR",
    "TEMP",
    "TMP",
    "HOME",
    "XDG_CONFIG_HOME",
    "XDG_RUNTIME_DIR",
    "DBUS_SESSION_BUS_ADDRESS",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "LOGNAME",
    "USER",
    "RUSTUP_HOME",
    "CARGO_HOME",
    "RUSTUP_TOOLCHAIN",
    "CARGO_BUILD_JOBS",
    "RAYON_NUM_THREADS",
    "SDKROOT",
    "DEVELOPER_DIR",
];

pub(crate) fn build_shell_env() -> RapidHashMap<String, String> {
    let mut env = build_shell_env_from_vars(std::env::vars());
    if let Some(path) = env.get("PATH").cloned() {
        let user_dir = env.get("HOME").map(std::path::PathBuf::from);
        let candidates = default_user_tool_dirs(user_dir.as_deref());
        env.insert(
            "PATH".to_string(),
            augment_path_with_existing_dirs(&path, &candidates),
        );
    }
    env
}

fn default_user_tool_dirs(user_dir: Option<&std::path::Path>) -> Vec<std::path::PathBuf> {
    let mut dirs = Vec::new();
    #[cfg(target_os = "macos")]
    {
        dirs.push(std::path::PathBuf::from("/opt/homebrew/bin"));
        dirs.push(std::path::PathBuf::from("/opt/homebrew/sbin"));
    }
    #[cfg(unix)]
    {
        dirs.push(std::path::PathBuf::from("/usr/local/bin"));
    }
    if let Some(user_dir) = user_dir {
        dirs.push(user_dir.join(".cargo/bin"));
        dirs.push(user_dir.join(".local/bin"));
    }
    dirs
}

/// Appends existing standard tool directories absent from `path` so non-login
/// `bash --noprofile --norc -c` retains user tools under a minimal launchd GUI
/// `PATH` without overriding inherited entries.
fn augment_path_with_existing_dirs(path: &str, candidates: &[std::path::PathBuf]) -> String {
    let mut entries: Vec<std::path::PathBuf> = std::env::split_paths(path).collect();
    for dir in candidates {
        if dir.is_dir() && !entries.iter().any(|existing| existing == dir) {
            entries.push(dir.clone());
        }
    }
    std::env::join_paths(&entries)
        .ok()
        .and_then(|joined| joined.into_string().ok())
        .unwrap_or_else(|| path.to_owned())
}

pub(crate) fn build_shell_env_from_vars<I>(vars: I) -> RapidHashMap<String, String>
where
    I: IntoIterator<Item = (String, String)>,
{
    let mut env = vars
        .into_iter()
        .filter(|(key, _)| {
            CORE_ENV_VARS
                .iter()
                .any(|allowed| allowed.eq_ignore_ascii_case(key))
        })
        .filter(|(key, _)| !is_secret_env_name(key))
        .collect::<RapidHashMap<_, _>>();

    env.entry("PATH".to_string())
        .or_insert_with(|| FALLBACK_PATH.to_string());
    env.insert("PAGER".to_string(), "cat".to_string());
    env.insert("GIT_PAGER".to_string(), "cat".to_string());
    env.insert("NO_COLOR".to_string(), "1".to_string());
    env.insert("CLICOLOR".to_string(), "0".to_string());
    env.insert("TERM".to_string(), "dumb".to_string());
    env
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn augment_path_appends_existing_missing_dirs_without_reordering_inherited_entries() {
        let dir = tempfile::tempdir().unwrap();
        let existing_a = dir.path().join("bin_a");
        let existing_b = dir.path().join("bin_b");
        let missing = dir.path().join("missing_bin");
        std::fs::create_dir_all(&existing_a).unwrap();
        std::fs::create_dir_all(&existing_b).unwrap();

        let base = std::env::join_paths([std::path::Path::new("/usr/bin"), existing_a.as_path()])
            .unwrap()
            .into_string()
            .unwrap();
        let augmented = augment_path_with_existing_dirs(
            &base,
            &[existing_a.clone(), existing_b.clone(), missing],
        );
        let parts: Vec<std::path::PathBuf> = std::env::split_paths(&augmented).collect();
        assert_eq!(
            parts,
            vec![std::path::PathBuf::from("/usr/bin"), existing_a, existing_b]
        );
    }
}
