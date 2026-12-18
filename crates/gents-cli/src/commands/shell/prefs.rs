use std::path::Path;

use gents_shell::draw::theme::Theme;
use gents_shell::keys::KeySet;
use gents_shell::source::Prefs;
use serde_json::{json, Value};

/// The shell's own client-local choices.
fn keys_path(home: &Path) -> std::path::PathBuf {
    home.join(gents_store::local::home::SHELL_CONFIG_FILE_NAME)
}

/// The saved choices, each at its default when the file is missing, unreadable or invalid.
pub(super) fn read_prefs(home: &Path) -> Prefs {
    let saved = std::fs::read(keys_path(home))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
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
    // The right panel's share of the window in thousandths; the layout keeps it in its bounds.
    let side = saved
        .and_then(|saved| saved["side"].as_u64())
        .and_then(|side| u16::try_from(side).ok())
        .filter(|side| (1..=1000).contains(side));
    Prefs {
        keys,
        theme,
        motion,
        side,
    }
}

pub(super) fn save_prefs(home: &Path, prefs: Prefs) -> std::io::Result<()> {
    let contents = json!({
        "keys": prefs.keys.name(),
        "theme": prefs.theme.name(),
        "motion": prefs.motion,
        "side": prefs.side,
    })
    .to_string();
    gents_service::native_service::atomic_write(&keys_path(home), contents.as_bytes())
        .map_err(|error| std::io::Error::other(format!("{error:#}")))
}
