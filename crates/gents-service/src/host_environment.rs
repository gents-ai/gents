//! The environment a host program gets when it is started from inside an
//! application package.
//!
//! An AppImage launcher puts the mounted `usr/bin`, `usr/lib` and `usr/share`
//! at the front of their search lists, and the copies there are the ones its
//! build image carried. A host program started from that environment loads
//! them in place of its own: a host `systemctl` then cannot import the symbol
//! versions its own systemd library needs, `cut` and the gio modules fail the
//! same way. Every program that is not part of the package therefore runs with
//! the launcher's contributions removed. The launcher's behavior is external:
//! it is read from `APPDIR` and `APPIMAGE`, and nothing here changes it.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

/// A host program must not search these: it would load the package's
/// libraries, plugins and data in place of its own.
const PACKAGE_SEARCH_LISTS: &[&str] = &[
    "PATH",
    "LD_LIBRARY_PATH",
    "XDG_DATA_DIRS",
    "XDG_CONFIG_DIRS",
    "PYTHONPATH",
    "PERLLIB",
    "PERL5LIB",
    "QT_PLUGIN_PATH",
    "GST_PLUGIN_SYSTEM_PATH",
    "GST_PLUGIN_SYSTEM_PATH_1_0",
    "GTK_PATH",
    "GSETTINGS_SCHEMA_DIR",
    "GIO_EXTRA_MODULES",
];

const PACKAGE_LOCATIONS: &[&str] = &[
    "GTK_EXE_PREFIX",
    "GTK_DATA_PREFIX",
    "GTK_IM_MODULE_FILE",
    "GDK_PIXBUF_MODULE_FILE",
    "LD_PRELOAD",
    "APPDIR",
    "APPIMAGE",
    "ARGV0",
    "OWD",
];

/// The launcher forces these; the original is not recoverable, so a host
/// program picks the session's own display backend and theme rather than the
/// package's.
const LAUNCHER_OVERRIDES: &[&str] = &["GDK_BACKEND", "GTK_THEME", "APPIMAGE_GTK_THEME"];

/// Give `command` the environment a program would have had if it were not
/// launched from inside this package. Only for programs that are not ours:
/// this package's own helpers are built against the libraries it carries and
/// must keep the launcher's environment.
pub fn prepare_host_command(command: &mut Command) {
    for (name, value) in changes(
        |name| std::env::var_os(name),
        std::env::var_os("APPDIR").as_deref().map(Path::new),
        std::env::var_os("APPIMAGE").as_deref().map(Path::new),
    ) {
        match value {
            Some(value) => command.env(name, value),
            None => command.env_remove(name),
        };
    }
}

fn changes(
    read: impl Fn(&str) -> Option<OsString>,
    app_dir: Option<&Path>,
    app_image: Option<&Path>,
) -> Vec<(&'static str, Option<OsString>)> {
    if app_image.is_none() {
        return Vec::new();
    }
    let packaged =
        |path: &Path| crate::native_service::inside_temporary_package(path, app_dir, app_image);
    let mut changes = Vec::new();
    for name in PACKAGE_SEARCH_LISTS {
        let Some(value) = read(name) else {
            continue;
        };
        let entries: Vec<PathBuf> = std::env::split_paths(&value).collect();
        let kept: Vec<PathBuf> = entries
            .iter()
            .filter(|entry| !packaged(entry))
            .cloned()
            .collect();
        if kept.len() == entries.len() {
            continue;
        }
        // A list emptied of the package's entries is removed, never set to
        // "": an empty entry reads as the working directory to most loaders.
        changes.push((
            *name,
            std::env::join_paths(kept)
                .ok()
                .filter(|value| !value.is_empty()),
        ));
    }
    for name in PACKAGE_LOCATIONS {
        if matches!(*name, "APPDIR" | "APPIMAGE" | "ARGV0" | "OWD") {
            if read(name).is_some() {
                changes.push((*name, None));
            }
        } else if read(name).is_some_and(|value| packaged(Path::new(&value))) {
            changes.push((*name, None));
        }
    }
    for name in LAUNCHER_OVERRIDES {
        if read(name).is_some() {
            changes.push((*name, None));
        }
    }
    changes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app_image() -> Option<&'static Path> {
        Some(Path::new("/home/user/.local/bin/Gents.AppImage"))
    }

    fn mount() -> Option<&'static Path> {
        Some(Path::new("/tmp/.mount_gents123"))
    }

    /// A released AppImage's launch environment, read from a running build on
    /// a Plasma 6 Wayland session.
    fn measured_launch_environment() -> Vec<(&'static str, &'static str)> {
        vec![
            (
                "PATH",
                "/tmp/.mount_gents123/usr/bin/:/usr/local/bin:/usr/bin",
            ),
            (
                "LD_LIBRARY_PATH",
                "/tmp/.mount_gents123/usr/lib/:/tmp/.mount_gents123/usr/lib/x86_64-linux-gnu/",
            ),
            (
                "XDG_DATA_DIRS",
                "/tmp/.mount_gents123/usr/share/:/usr/share:/usr/local/share",
            ),
            ("GDK_BACKEND", "x11"),
            ("GTK_THEME", "Adwaita:light"),
            ("GTK_EXE_PREFIX", "/tmp/.mount_gents123//usr"),
            (
                "GDK_PIXBUF_MODULE_FILE",
                "/tmp/.mount_gents123//usr/lib/gdk-pixbuf-2.0/2.10.0/loaders.cache",
            ),
            (
                "QT_PLUGIN_PATH",
                "/tmp/.mount_gents123/usr/lib/qt4/plugins/",
            ),
            ("APPDIR", "/tmp/.mount_gents123"),
            ("APPIMAGE", "/home/user/.local/bin/Gents.AppImage"),
            ("HOME", "/home/user"),
            ("WAYLAND_DISPLAY", "wayland-0"),
        ]
    }

    fn changes_for(
        environment: &[(&'static str, &'static str)],
    ) -> std::collections::BTreeMap<&'static str, Option<String>> {
        changes(
            |name| {
                environment
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| OsString::from(*value))
            },
            mount(),
            app_image(),
        )
        .into_iter()
        .map(|(name, value)| (name, value.map(|v| v.to_string_lossy().into_owned())))
        .collect()
    }

    #[test]
    fn a_host_program_loses_every_one_of_the_packages_contributions() {
        let changes = changes_for(&measured_launch_environment());

        assert_eq!(
            changes["LD_LIBRARY_PATH"], None,
            "wholly inside the package"
        );
        assert_eq!(changes["QT_PLUGIN_PATH"], None);
        assert_eq!(changes["GTK_EXE_PREFIX"], None);
        assert_eq!(changes["GDK_PIXBUF_MODULE_FILE"], None);
        assert_eq!(changes["PATH"].as_deref(), Some("/usr/local/bin:/usr/bin"));
        assert_eq!(
            changes["XDG_DATA_DIRS"].as_deref(),
            Some("/usr/share:/usr/local/share"),
            "handler lookup must not search the package's applications first"
        );
        assert_eq!(
            changes["GDK_BACKEND"], None,
            "Wayland sessions keep Wayland"
        );
        assert_eq!(changes["GTK_THEME"], None);
        assert_eq!(changes["APPDIR"], None);
        assert_eq!(changes["APPIMAGE"], None);
        assert!(!changes.contains_key("HOME"));
        assert!(!changes.contains_key("WAYLAND_DISPLAY"));
    }

    #[test]
    fn an_ordinary_install_spawns_with_the_environment_it_has() {
        let changes = changes(
            |name| {
                measured_launch_environment()
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| OsString::from(*value))
            },
            None,
            None,
        );
        assert!(
            changes.is_empty(),
            "no launcher means nothing to undo: {changes:?}"
        );
    }
}
