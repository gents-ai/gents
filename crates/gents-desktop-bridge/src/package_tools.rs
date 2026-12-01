//! Tool lookup inside a packaged build.
//!
//! An AppImage launcher prepends the mounted `usr/bin` to `PATH` and search
//! lists, so the package's tools shadow the host's. Those copies come from the
//! distribution the package was built on and can be silently wrong on a newer
//! host (e.g. Debian `xdg-open` matches Plasma 4/5 only: on Plasma 6 it opens
//! nothing yet exits 0). Package entries keep their place on `PATH` — a host
//! without `xdg-open` needs a fallback — but stop coming first.
//!
//! The rest of the launcher's environment is undone by
//! [`gents_service::host_environment::prepare_host_command`], which every host
//! program this package starts uses.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

pub fn prefer_host_tools() {
    let Some(reordered) = host_first_search_path(
        std::env::var_os("PATH").as_deref(),
        std::env::var_os("APPDIR").as_deref().map(Path::new),
        std::env::var_os("APPIMAGE").as_deref().map(Path::new),
    ) else {
        return;
    };
    tracing::info!("host tools now resolve ahead of the ones inside the application package");
    std::env::set_var("PATH", reordered);
}

fn host_first_search_path(
    search: Option<&OsStr>,
    app_dir: Option<&Path>,
    app_image: Option<&Path>,
) -> Option<OsString> {
    let entries: Vec<PathBuf> = std::env::split_paths(search?).collect();
    let (packaged, host): (Vec<PathBuf>, Vec<PathBuf>) =
        entries.iter().cloned().partition(|entry| {
            gents_service::native_service::inside_temporary_package(entry, app_dir, app_image)
        });
    if packaged.is_empty() {
        return None;
    }
    let reordered: Vec<PathBuf> = host.into_iter().chain(packaged).collect();
    if reordered == entries {
        return None;
    }
    std::env::join_paths(reordered).ok()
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

    #[test]
    fn host_tools_resolve_ahead_of_the_packages() {
        let reordered = host_first_search_path(
            Some(OsStr::new(
                "/tmp/.mount_gents123/usr/bin/:/usr/local/bin:/usr/bin",
            )),
            mount(),
            app_image(),
        );
        assert_eq!(
            reordered.as_deref(),
            Some(OsStr::new(
                "/usr/local/bin:/usr/bin:/tmp/.mount_gents123/usr/bin/"
            )),
            "the package's tools stay reachable, behind the host's"
        );
    }

    #[test]
    fn an_ordinary_install_keeps_its_search_path() {
        assert_eq!(
            host_first_search_path(Some(OsStr::new("/usr/local/bin:/usr/bin")), None, None),
            None
        );
    }
}
