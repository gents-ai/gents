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
    build_shell_env_from_vars(std::env::vars())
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
    use super::build_shell_env_from_vars;

    #[test]
    fn build_limit_env_vars_are_inherited_when_present_and_omitted_when_absent() {
        let env = build_shell_env_from_vars([
            ("CARGO_BUILD_JOBS".to_string(), "4".to_string()),
            ("RAYON_NUM_THREADS".to_string(), "4".to_string()),
            ("RUSTFLAGS".to_string(), "-C target-cpu=native".to_string()),
            (
                "CARGO_ENCODED_RUSTFLAGS".to_string(),
                "-Ctarget-cpu=native".to_string(),
            ),
            ("RUSTC_WRAPPER".to_string(), "sccache".to_string()),
        ]);

        assert_eq!(env.get("CARGO_BUILD_JOBS").map(String::as_str), Some("4"));
        assert_eq!(env.get("RAYON_NUM_THREADS").map(String::as_str), Some("4"));
        assert!(!env.contains_key("RUSTFLAGS"));
        assert!(!env.contains_key("CARGO_ENCODED_RUSTFLAGS"));
        assert!(!env.contains_key("RUSTC_WRAPPER"));

        let empty = build_shell_env_from_vars(Vec::<(String, String)>::new());
        assert!(!empty.contains_key("CARGO_BUILD_JOBS"));
        assert!(!empty.contains_key("RAYON_NUM_THREADS"));
    }

    #[test]
    fn build_limit_env_vars_match_case_insensitively() {
        let env = build_shell_env_from_vars([
            ("cargo_build_jobs".to_string(), "2".to_string()),
            ("rayon_num_threads".to_string(), "2".to_string()),
        ]);

        assert_eq!(env.get("cargo_build_jobs").map(String::as_str), Some("2"));
        assert_eq!(env.get("rayon_num_threads").map(String::as_str), Some("2"));
    }
}
