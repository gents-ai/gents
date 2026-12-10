//! Whether Gents starts when the person signs in. The system's own login entry
//! (a LaunchAgent on macOS, an autostart entry on Linux, the Run key on
//! Windows) is the only record of the choice. Only the shipped app may make
//! one: a development, test or renamed build would otherwise leave an entry
//! that starts itself, or replaces the shipped app's, at every sign-in.
use std::ffi::OsStr;
use std::path::Path;

use tauri::plugin::TauriPlugin;
use tauri::{AppHandle, Manager, Runtime};
use tauri_plugin_autostart::AutoLaunchManager;

/// Passed by the login entry, so a launch can tell it was not asked for.
const LAUNCHED_AT_LOGIN: &str = "--launched-at-login";
const SHIPPED_IDENTIFIER: &str = "com.source-inc.gents";
const SHIPPED_BUNDLE: &str = "Gents.app";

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
    let builder = tauri_plugin_autostart::Builder::new().arg(LAUNCHED_AT_LOGIN);
    // The LaunchAgent's file and label take the app's identifier rather than
    // its name, which another app may share.
    #[cfg(target_os = "macos")]
    let builder = builder
        .macos_launcher(tauri_plugin_autostart::MacosLauncher::LaunchAgent)
        .app_name(SHIPPED_IDENTIFIER);
    Some(builder.build())
}

/// Writes an existing entry again, so it names where the app is now: an
/// AppImage or app bundle can have moved since it was made.
pub(super) fn refresh<R>(app: &AppHandle<R>)
where
    R: Runtime,
{
    let Some(entry) = app.try_state::<AutoLaunchManager>() else {
        return;
    };
    if let Err(error) = entry
        .is_enabled()
        .and_then(|on| if on { entry.enable() } else { Ok(()) })
    {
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
            for identifier in [
                "com.source-inc.gents.local-e2e",
                "com.source-inc.gents.main-test",
                "",
            ] {
                assert!(
                    !may_register(mac, RELEASE, !E2E, identifier, Some("Gents.app")),
                    "{identifier}"
                );
            }
        }
    }

    #[test]
    fn on_macos_only_the_bundle_named_gents_makes_one() {
        for bundle in [None, Some("Gents Main Test.app"), Some("gents.app")] {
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
            bundle_of(Path::new(
                "/repo/target/main-test-app/Gents Main Test.app/Contents/MacOS/gents-desktop-tauri"
            )),
            Some("Gents Main Test.app")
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
