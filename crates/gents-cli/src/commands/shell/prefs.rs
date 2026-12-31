use std::path::Path;

use gents_shell::draw::theme::Theme;
use gents_shell::keys::KeySet;
use gents_shell::source::Prefs;
use serde_json::{json, Map, Value};

/// The shell's own client-local choices.
fn keys_path(home: &Path) -> std::path::PathBuf {
    home.join(gents_store::local::home::SHELL_CONFIG_FILE_NAME)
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

/// Writes the choices over their own fields, keeping every other field of the file. A file that
/// is unreadable or not an object is replaced.
pub(super) fn save_prefs(home: &Path, prefs: Prefs) -> std::io::Result<()> {
    let mut contents = match read_file(home) {
        Some(Value::Object(saved)) => saved,
        _ => Map::new(),
    };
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
