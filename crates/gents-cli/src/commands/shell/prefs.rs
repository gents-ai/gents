use std::path::Path;
use std::time::Duration;

use gents_shell::draw::theme::Theme;
use gents_shell::keys::KeySet;
use gents_shell::source::Prefs;
use gents_store::local::home::SHELL_CONFIG_FILE_NAME;
use serde_json::{json, Map, Value};

use super::status::StatusCommand;

pub(super) const LOG_TARGET: &str = module_path!();

/// The shell's own client-local choices.
fn keys_path(home: &Path) -> std::path::PathBuf {
    home.join(SHELL_CONFIG_FILE_NAME)
}

/// Safety: saving replaces the whole file, so one that cannot be taken as an object is an error,
/// never an empty one. `None` where nothing is there to lose: no file, or a link that leads
/// nowhere.
fn read_file(home: &Path) -> std::io::Result<Option<Map<String, Value>>> {
    let path = keys_path(home);
    let why = match std::fs::read(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => format!("cannot be read ({error})"),
        Ok(bytes) => match serde_json::from_slice(&bytes) {
            Ok(Value::Object(saved)) => return Ok(Some(saved)),
            Ok(_) => "not a JSON object".to_string(),
            Err(error) => format!(
                "not valid JSON at line {} column {}",
                error.line(),
                error.column()
            ),
        },
    };
    Err(std::io::Error::other(format!("{why}: {}", path.display())))
}

/// The saved choices, each at its default when the file is missing or cannot be taken.
pub(super) fn read_prefs(home: &Path) -> Prefs {
    let saved = read_file(home).ok().flatten().unwrap_or_default();
    let keys = match saved.get("keys").and_then(Value::as_str) {
        Some("vim") => KeySet::Vim,
        Some("emacs") => KeySet::Emacs,
        _ => KeySet::Regular,
    };
    let theme = match saved.get("theme").and_then(Value::as_str) {
        Some("light") => Theme::Light,
        _ => Theme::Dark,
    };
    let motion = saved.get("motion").and_then(Value::as_bool).unwrap_or(true);
    let sessions = saved
        .get("sessions")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    // The right panel's share of the window in thousandths; the layout keeps it in its bounds.
    let side = saved
        .get("side")
        .and_then(Value::as_u64)
        .and_then(|side| u16::try_from(side).ok())
        .filter(|side| (1..=1000).contains(side));
    Prefs {
        keys,
        theme,
        motion,
        sessions,
        side,
    }
}

#[derive(Debug, thiserror::Error)]
enum NotOwn {
    #[error("{0}")]
    NotOurs(&'static str),
    #[error("the folder holding shell.json cannot be listed ({0})")]
    CannotTell(#[from] std::io::Error),
}

/// Safety: a link can lead where nothing guards what it reads, and a case-insensitive volume also
/// opens `Shell.json`, which nothing keeps an agent from writing.
fn own_file(home: &Path) -> Result<(), NotOwn> {
    if keys_path(home).is_symlink() {
        return Err(NotOwn::NotOurs("shell.json is a link"));
    }
    for entry in std::fs::read_dir(home)? {
        if entry?.file_name() == SHELL_CONFIG_FILE_NAME {
            return Ok(());
        }
    }
    Err(NotOwn::NotOurs(
        "its name is stored as another spelling of shell.json",
    ))
}

/// Safety: whoever writes the folder holding a link on the way to `home` can repoint it. One in
/// the filesystem root, as `/var` on macOS, is the system's.
fn linked_folder(home: &Path) -> Option<&Path> {
    home.ancestors()
        .filter(|folder| folder.parent().and_then(Path::parent).is_some())
        .find(|folder| folder.is_symlink())
}

/// Safety: the command runs as the person, outside every agent's tools, so only their own file
/// may name it. Ordering: `start_log` runs before anything is logged, and with no status command
/// too, as `!` commands warn there.
pub(super) fn read_status(home: &Path, start_log: impl FnOnce()) -> Option<StatusCommand> {
    start_log();
    let saved = match read_file(home) {
        Ok(saved) => saved?,
        Err(error) => {
            tracing::warn!(%error, "shell.json is not read, so the defaults apply");
            return None;
        }
    };
    let status = saved.get("status")?;
    let command = status["command"]
        .as_str()
        .filter(|command| !command.trim().is_empty())?;
    if let Err(why) = own_file(home) {
        tracing::warn!("the status command is not read: {why}");
        return None;
    }
    if let Some(link) = linked_folder(home) {
        tracing::warn!(
            link = %link.display(),
            "the status command is not read from a home reached through a link"
        );
        return None;
    }
    let every = status["every_secs"].as_u64().unwrap_or(60).max(5);
    Some(StatusCommand {
        command: command.to_string(),
        every: Duration::from_secs(every),
    })
}

/// Safety: saving puts a plain file where a link was, so a status command is kept only from
/// `home`'s own file; where that cannot be told, the file is left as it is.
pub(super) fn save_prefs(home: &Path, prefs: Prefs) -> std::io::Result<()> {
    let mut contents = read_file(home)?.unwrap_or_default();
    if contents.contains_key("status") {
        match own_file(home) {
            Ok(()) => {}
            Err(NotOwn::NotOurs(_)) => {
                contents.remove("status");
            }
            Err(why @ NotOwn::CannotTell(_)) => {
                let path = keys_path(home);
                let refused = format!("{why}: {}", path.display());
                return Err(std::io::Error::other(refused));
            }
        }
    }
    for (field, value) in [
        ("keys", json!(prefs.keys.name())),
        ("theme", json!(prefs.theme.name())),
        ("motion", json!(prefs.motion)),
        ("sessions", json!(prefs.sessions)),
        ("side", json!(prefs.side)),
    ] {
        contents.insert(field.to_string(), value);
    }
    let contents = Value::Object(contents).to_string();
    gents_service::native_service::atomic_write(&keys_path(home), contents.as_bytes())
        .map_err(|error| std::io::Error::other(format!("{error:#}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_stored_under_another_spelling_is_not_the_home_s_own() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("Shell.json"), "{}").unwrap();

        assert!(matches!(own_file(home.path()), Err(NotOwn::NotOurs(_))));
    }
}
