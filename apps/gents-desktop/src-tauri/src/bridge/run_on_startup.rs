//! Whether Gents starts when the person signs in. The system's own login entry
//! (a LaunchAgent on macOS, an autostart entry on Linux, the Run key on
//! Windows) is the only record of the choice. Only the shipped app may make
//! one: a development, test or renamed build would otherwise leave an entry
//! that starts itself, or replaces the shipped app's, at every sign-in.
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use tauri::plugin::TauriPlugin;
use tauri::{AppHandle, Manager, Runtime};
use tauri_plugin_autostart::AutoLaunchManager;

/// Passed by the login entry, so a launch can tell it was not asked for.
const LAUNCHED_AT_LOGIN: &str = "--launched-at-login";
const SHIPPED_IDENTIFIER: &str = "com.source-inc.gents";
const SHIPPED_BUNDLE: &str = "Gents.app";
/// The entry's file and label: on macOS the app's identifier rather than its
/// name, which another app may share.
#[cfg(target_os = "macos")]
const ENTRY_NAME: &str = SHIPPED_IDENTIFIER;
#[cfg(not(target_os = "macos"))]
const ENTRY_NAME: &str = "Gents";

pub(super) fn launched_at_login<I>(args: I) -> bool
where
    I: IntoIterator,
    I::Item: AsRef<OsStr>,
{
    args.into_iter()
        .any(|arg| arg.as_ref() == OsStr::new(LAUNCHED_AT_LOGIN))
}

/// `bundle`: on macOS, the name of the app bundle the executable runs from.
fn may_register(
    mac: bool,
    release: bool,
    e2e: bool,
    identifier: &str,
    bundle: Option<&str>,
) -> bool {
    release && !e2e && identifier == SHIPPED_IDENTIFIER && (!mac || bundle == Some(SHIPPED_BUNDLE))
}

/// `Name.app` for an executable at `Name.app/Contents/MacOS/<executable>`.
fn bundle_of(executable: &Path) -> Option<&str> {
    let macos = executable.parent()?;
    let contents = macos.parent()?;
    let bundle = contents.parent()?;
    (macos.file_name()? == "MacOS"
        && contents.file_name()? == "Contents"
        && bundle.extension()? == "app")
        .then(|| bundle.file_name()?.to_str())
        .flatten()
}

/// The login-entry owner, for the shipped app only: any other build never
/// adds it, so it can neither read nor change an entry.
pub(super) fn plugin<R>(context: &tauri::Context<R>) -> Option<TauriPlugin<R>>
where
    R: Runtime,
{
    let executable = std::env::current_exe().and_then(|path| path.canonicalize());
    let bundle = executable.as_deref().ok().and_then(bundle_of);
    if !may_register(
        cfg!(target_os = "macos"),
        !cfg!(debug_assertions),
        cfg!(feature = "native-e2e"),
        &context.config().identifier,
        bundle,
    ) {
        return None;
    }
    let builder = tauri_plugin_autostart::Builder::new()
        .arg(LAUNCHED_AT_LOGIN)
        .app_name(ENTRY_NAME);
    #[cfg(target_os = "macos")]
    let builder = builder.macos_launcher(tauri_plugin_autostart::MacosLauncher::LaunchAgent);
    Some(builder.build())
}

/// The file the plugin writes the entry to.
#[cfg(target_os = "macos")]
fn entry_file(home: &Path) -> Option<PathBuf> {
    Some(home.join(format!("Library/LaunchAgents/{ENTRY_NAME}.plist")))
}

#[cfg(target_os = "linux")]
fn entry_file(home: &Path) -> Option<PathBuf> {
    Some(home.join(format!(".config/autostart/{ENTRY_NAME}.desktop")))
}

/// Windows keeps the entry in the registry, and its installers keep the app
/// where it was, so the entry is never refreshed there.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn entry_file(_home: &Path) -> Option<PathBuf> {
    None
}

/// What an entry in the plugin's shape starts: the first program argument
/// of a LaunchAgent, or the program of an autostart entry the desktop has
/// not switched off.
fn entry_target(entry: &str) -> Option<&str> {
    if let Some((_, arguments)) = entry.split_once("<key>ProgramArguments</key>") {
        let (_, first) = arguments.split_once("<string>")?;
        return first.split_once("</string>").map(|(program, _)| program);
    }
    let switched_off = entry.lines().map(str::trim).any(|line| {
        line.eq_ignore_ascii_case("Hidden=true")
            || line.eq_ignore_ascii_case("X-GNOME-Autostart-enabled=false")
    });
    if switched_off {
        return None;
    }
    entry
        .lines()
        .find_map(|line| line.trim().strip_prefix("Exec="))?
        .strip_suffix(LAUNCHED_AT_LOGIN)?
        .strip_suffix(' ')
}

/// Whether to write the entry again for this copy of the app: only when what
/// it starts is gone, as an AppImage replaced by a newer one or an app bundle
/// moved since. An entry starting another copy that is still there stays
/// that copy's, and one the desktop switched off stays off.
fn starts_a_missing_app<F>(entry: &str, exists: F) -> bool
where
    F: Fn(&Path) -> bool,
{
    entry_target(entry).is_some_and(|program| !exists(Path::new(program)))
}

pub(super) fn refresh<R>(app: &AppHandle<R>)
where
    R: Runtime,
{
    let Some(entry) = app.try_state::<AutoLaunchManager>() else {
        return;
    };
    let Some(file) = app
        .path()
        .home_dir()
        .ok()
        .and_then(|home| entry_file(&home))
    else {
        return;
    };
    let Ok(text) = std::fs::read_to_string(file) else {
        return;
    };
    if !starts_a_missing_app(&text, Path::exists) {
        return;
    }
    if let Err(error) = entry.enable() {
        tracing::warn!(%error, "login entry not refreshed");
    }
}

/// `None` where this build cannot start at sign-in, so it offers no choice.
#[tauri::command]
pub fn desktop_run_on_startup<R>(app: AppHandle<R>) -> Result<Option<bool>, String>
where
    R: Runtime,
{
    app.try_state::<AutoLaunchManager>()
        .map(|entry| entry.is_enabled())
        .transpose()
        .map_err(|error| format!("could not read the login entry: {error}"))
}

#[tauri::command]
pub fn desktop_set_run_on_startup<R>(app: AppHandle<R>, on: bool) -> Result<(), String>
where
    R: Runtime,
{
    let entry = app
        .try_state::<AutoLaunchManager>()
        .ok_or("this build does not start at sign-in")?;
    // Windows refuses to remove a Run entry that is not there.
    let changed = if on {
        entry.enable()
    } else {
        entry
            .is_enabled()
            .and_then(|enabled| if enabled { entry.disable() } else { Ok(()) })
    };
    changed.map_err(|error| format!("could not change the login entry: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const RELEASE: bool = true;
    const E2E: bool = true;

    #[test]
    fn only_the_shipped_app_makes_a_login_entry() {
        for mac in [true, false] {
            assert!(may_register(
                mac,
                RELEASE,
                !E2E,
                "com.source-inc.gents",
                Some("Gents.app")
            ));
            assert!(!may_register(
                mac,
                !RELEASE,
                !E2E,
                "com.source-inc.gents",
                Some("Gents.app")
            ));
            assert!(!may_register(
                mac,
                RELEASE,
                E2E,
                "com.source-inc.gents",
                Some("Gents.app")
            ));
            for identifier in ["com.source-inc.gents.local-e2e", "com.example.other", ""] {
                assert!(
                    !may_register(mac, RELEASE, !E2E, identifier, Some("Gents.app")),
                    "{identifier}"
                );
            }
        }
    }

    #[test]
    fn on_macos_only_the_bundle_named_gents_makes_one() {
        for bundle in [None, Some("Other.app"), Some("gents.app")] {
            assert!(
                !may_register(true, RELEASE, !E2E, "com.source-inc.gents", bundle),
                "{bundle:?}"
            );
        }
        /* Linux and Windows builds have no bundle to name */
        assert!(may_register(
            false,
            RELEASE,
            !E2E,
            "com.source-inc.gents",
            None
        ));
    }

    #[test]
    fn the_bundle_is_read_from_where_the_executable_runs() {
        assert_eq!(
            bundle_of(Path::new(
                "/Applications/Gents.app/Contents/MacOS/gents-desktop-tauri"
            )),
            Some("Gents.app")
        );
        assert_eq!(
            bundle_of(Path::new("/Users/someone/Other.app/Contents/MacOS/other")),
            Some("Other.app")
        );
        for executable in [
            "/repo/target/release/gents-desktop-tauri",
            "/Applications/Gents.app/Contents/Resources/gents",
            "gents-desktop-tauri",
            "/",
        ] {
            assert_eq!(bundle_of(Path::new(executable)), None, "{executable}");
        }
    }

    const APP: &str = "/Applications/Gents.app/Contents/MacOS/gents-desktop-tauri";
    const APPIMAGE: &str = "/home/someone/Apps/Gents_1.0.0_amd64.AppImage";

    /// The LaunchAgent as the plugin writes it.
    fn launch_agent(program: &str) -> String {
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <plist version=\"1.0\">\n  <dict>\n  <key>Label</key>\n  \
             <string>com.source-inc.gents</string>\n  <key>ProgramArguments</key>\n  \
             <array><string>{program}</string><string>--launched-at-login</string></array>\n  \
             <key>RunAtLoad</key>\n  <true/>\n  </dict>\n</plist>"
        )
    }

    /// The autostart entry as the plugin writes it, with `extra` lines a
    /// desktop may add.
    fn autostart(program: &str, extra: &str) -> String {
        format!(
            "[Desktop Entry]\nType=Application\nVersion=1.0\nName=Gents\n\
             Comment=Gentsstartup script\nExec={program} --launched-at-login\n\
             StartupNotify=false\nTerminal=false{extra}"
        )
    }

    #[test]
    fn an_entry_is_read_for_the_program_it_starts() {
        assert_eq!(entry_target(&launch_agent(APP)), Some(APP));
        assert_eq!(entry_target(&autostart(APPIMAGE, "")), Some(APPIMAGE));
        assert_eq!(
            entry_target(&autostart("/opt/My Apps/Gents.AppImage", "")),
            Some("/opt/My Apps/Gents.AppImage")
        );
        assert_eq!(entry_target("not an entry"), None);
        assert_eq!(entry_target("Exec=/usr/bin/gents"), None);
    }

    #[test]
    fn an_entry_is_written_again_only_when_its_app_is_gone() {
        let only = |present: &'static str| move |path: &Path| path == Path::new(present);
        for entry in [launch_agent(APP), autostart(APPIMAGE, "")] {
            /* it starts this copy, or another one still there */
            assert!(!starts_a_missing_app(&entry, |_| true));
            /* what it starts was moved or replaced */
            assert!(starts_a_missing_app(&entry, |_| false));
        }
        assert!(!starts_a_missing_app(&launch_agent(APP), only(APP)));
        assert!(starts_a_missing_app(
            &autostart(APPIMAGE, ""),
            only("/home/someone/Apps/Gents_1.1.0_amd64.AppImage")
        ));
    }

    #[test]
    fn an_entry_the_desktop_switched_off_stays_off() {
        for switched_off in ["\nHidden=true", "\nX-GNOME-Autostart-enabled=false"] {
            assert!(!starts_a_missing_app(
                &autostart(APPIMAGE, switched_off),
                |_| false
            ));
        }
        assert!(starts_a_missing_app(
            &autostart(APPIMAGE, "\nHidden=false"),
            |_| false
        ));
    }

    #[test]
    fn an_entry_in_another_shape_is_left_alone() {
        assert!(!starts_a_missing_app("[Desktop Entry]\nName=Gents", |_| {
            false
        }));
        assert!(!starts_a_missing_app("", |_| false));
    }

    #[test]
    fn a_launch_by_the_login_entry_is_told_apart() {
        assert!(launched_at_login([
            "/Applications/Gents.app/Contents/MacOS/gents-desktop-tauri",
            "--launched-at-login",
        ]));
        assert!(launched_at_login([
            "gents",
            "--console-log",
            "--launched-at-login"
        ]));
        assert!(!launched_at_login([
            "/Applications/Gents.app/Contents/MacOS/gents-desktop-tauri"
        ]));
        assert!(!launched_at_login(["gents", "--launched-at-login=false"]));
        assert!(!launched_at_login(Vec::<String>::new()));
    }
}
