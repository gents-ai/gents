//! Whether the Gents icon shows in the menu bar. The shell keeps this setting
//! in the app's configuration folder rather than the views' preferences, since
//! the icon is made before any view loads; the menu bar owner
//! (`tray::show_icon`) shows or hides it.
use std::path::PathBuf;

use tauri::{AppHandle, Runtime, State};

const SHOWN: &[u8] = b"true";
const HIDDEN: &[u8] = b"false";

pub struct MenuBarSetting {
    path: PathBuf,
}

impl MenuBarSetting {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    /// Shown unless the person hid it: a missing or unreadable file keeps
    /// the icon, so a lost setting never leaves the app without it.
    pub fn shown(&self) -> bool {
        !std::fs::read(&self.path).is_ok_and(|bytes| bytes == HIDDEN)
    }

    fn set_shown(&self, shown: bool) -> std::io::Result<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&self.path, if shown { SHOWN } else { HIDDEN })
    }
}

#[tauri::command]
pub fn desktop_menu_bar_shown(setting: State<'_, MenuBarSetting>) -> bool {
    setting.shown()
}

// Synchronous, so it runs on the main thread, where the icon is shown or
// hidden. Saved first, so a change that can't be kept is not applied, and
// one that can't be applied is not kept.
#[tauri::command]
pub fn desktop_set_menu_bar_shown<R>(
    app: AppHandle<R>,
    setting: State<'_, MenuBarSetting>,
    shown: bool,
) -> Result<(), String>
where
    R: Runtime,
{
    let before = setting.shown();
    setting
        .set_shown(shown)
        .map_err(|error| format!("could not save the menu bar setting: {error}"))?;
    super::tray::show_icon(&app, shown).inspect_err(|_| {
        if let Err(error) = setting.set_shown(before) {
            tracing::warn!(%error, "menu bar setting left as chosen but not applied");
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_icon_shows_until_the_person_hides_it() {
        let directory = tempfile::tempdir().unwrap();
        let setting = MenuBarSetting::new(directory.path().join("show-in-menu-bar"));
        assert!(setting.shown());
    }

    #[test]
    fn the_choice_lasts_across_launches() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config").join("show-in-menu-bar");
        MenuBarSetting::new(path.clone()).set_shown(false).unwrap();
        assert!(!MenuBarSetting::new(path.clone()).shown());
        MenuBarSetting::new(path.clone()).set_shown(true).unwrap();
        assert!(MenuBarSetting::new(path).shown());
    }

    #[test]
    fn a_setting_that_cannot_be_read_shows_the_icon() {
        let directory = tempfile::tempdir().unwrap();
        let unreadable = directory.path().join("show-in-menu-bar");
        std::fs::create_dir(&unreadable).unwrap();
        assert!(MenuBarSetting::new(unreadable).shown());
        let garbled = directory.path().join("garbled");
        std::fs::write(&garbled, b"no").unwrap();
        assert!(MenuBarSetting::new(garbled).shown());
    }

    #[test]
    fn a_choice_that_cannot_be_saved_is_an_error() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("show-in-menu-bar");
        std::fs::create_dir(&path).unwrap();
        assert!(MenuBarSetting::new(path).set_shown(false).is_err());
    }
}
