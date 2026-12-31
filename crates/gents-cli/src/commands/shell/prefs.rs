use std::path::Path;
use std::time::Duration;

use gents_shell::draw::theme::Theme;
use gents_shell::keys::KeySet;
use gents_shell::source::Prefs;
use gents_store::local::home::SHELL_CONFIG_FILE_NAME;
use serde_json::{json, Map, Value};

use super::status::StatusCommand;

/// The target of this module's records, which the system log takes.
pub(super) const LOG_TARGET: &str = module_path!();

/// The shell's own client-local choices.
fn keys_path(home: &Path) -> std::path::PathBuf {
    home.join(SHELL_CONFIG_FILE_NAME)
}

fn read_file(home: &Path) -> Option<Value> {
    let bytes = std::fs::read(keys_path(home)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// The saved choices, each at its default when the file is missing, unreadable or invalid.
pub(super) fn read_prefs(home: &Path) -> Prefs {
    let saved = read_file(home);
    let saved = saved.as_ref();
    let keys = match saved.and_then(|saved| saved["keys"].as_str()) {
        Some("vim") => KeySet::Vim,
        Some("emacs") => KeySet::Emacs,
        _ => KeySet::Regular,
    };
    let theme = match saved.and_then(|saved| saved["theme"].as_str()) {
        Some("light") => Theme::Light,
        _ => Theme::Dark,
    };
    let motion = saved
        .and_then(|saved| saved["motion"].as_bool())
        .unwrap_or(true);
    let sessions = saved
        .and_then(|saved| saved["sessions"].as_bool())
        .unwrap_or(true);
    // The right panel's share of the window in thousandths; the layout keeps it in its bounds.
    let side = saved
        .and_then(|saved| saved["side"].as_u64())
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

/// Whether the file is `home`'s own: not a link, which can lead where nothing guards what it
/// reads, and stored under exactly its name, since a case-insensitive volume also opens one
/// stored as `Shell.json`, which nothing keeps an agent from writing.
fn is_own_file(home: &Path) -> bool {
    !keys_path(home).is_symlink()
        && std::fs::read_dir(home)
            .into_iter()
            .flatten()
            .flatten()
            .any(|entry| entry.file_name() == SHELL_CONFIG_FILE_NAME)
}

/// A link on the way to `home`, which whoever writes the folder holding it can repoint. One in the
/// filesystem root, as `/var` on macOS, is the system's.
fn linked_folder(home: &Path) -> Option<&Path> {
    home.ancestors()
        .filter(|folder| folder.parent().and_then(Path::parent).is_some())
        .find(|folder| folder.is_symlink())
}

/// The status command the file names, if any. Only `home`'s own file, reached through no link, may
/// name one. `configured` runs once the file names a command, before anything about it
/// is logged.
pub(super) fn read_status(home: &Path, configured: impl FnOnce()) -> Option<StatusCommand> {
    status_in(home, &read_file(home)?, configured)
}

/// [`read_status`] of what opening `shell.json` in `home` gave.
pub(super) fn status_in(
    home: &Path,
    saved: &Value,
    configured: impl FnOnce(),
) -> Option<StatusCommand> {
    let status = &saved["status"];
    let command = status["command"]
        .as_str()
        .filter(|command| !command.trim().is_empty())?;
    configured();
    if !is_own_file(home) {
        tracing::warn!("the status command is read only from a shell.json that is not a link");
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

/// Writes the choices over their own fields, keeping every other field of the file. A file that
/// is unreadable or not an object is replaced. A status command is kept only from `home`'s own
/// file: saving puts a plain file where a link was, which would name what the link led to.
pub(super) fn save_prefs(home: &Path, prefs: Prefs) -> std::io::Result<()> {
    save_over(home, read_file(home), prefs)
}

/// [`save_prefs`] over what opening `shell.json` in `home` gave.
pub(super) fn save_over(home: &Path, saved: Option<Value>, prefs: Prefs) -> std::io::Result<()> {
    let mut contents = match saved {
        Some(Value::Object(saved)) => saved,
        _ => Map::new(),
    };
    if contents.contains_key("status") && !is_own_file(home) {
        contents.remove("status");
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
