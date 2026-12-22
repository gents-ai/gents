//! A renderer is present only while the same installation of Desktop has
//! the local node selected. A leftover file after a crash means nothing.

use std::fs::{self, File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};

use super::file_lock::FileLock;
use super::home::UX_PREVIEW_DIR_NAME;

pub const MAX_REQUEST_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_REPLY_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_DIMENSION: u32 = 8192;

#[derive(Debug)]
pub struct Renderer {
    executable: PathBuf,
    marker: PathBuf,
}

impl Renderer {
    pub fn paired(home: &Path, cli: &Path) -> Option<Self> {
        if cli.file_name()? != "gents" {
            return None;
        }
        Self::new(home, cli.with_file_name("gents-desktop-tauri"))
    }

    fn new(home: &Path, executable: PathBuf) -> Option<Self> {
        if executable.file_name()? != "gents-desktop-tauri" {
            return None;
        }
        let metadata = executable.symlink_metadata().ok()?;
        if !metadata.is_file() {
            return None;
        }
        #[cfg(unix)]
        let key = {
            use std::os::unix::fs::MetadataExt;
            if metadata.mode() & 0o111 == 0 {
                return None;
            }
            format!("{}.{}", metadata.dev(), metadata.ino())
        };
        #[cfg(not(unix))]
        let key = "desktop";
        let marker = home
            .join(UX_PREVIEW_DIR_NAME)
            .join(format!(".renderer-{key}.lock"));
        Some(Self { executable, marker })
    }

    pub fn advertise(home: &Path) -> io::Result<FileLock> {
        Self::new(home, std::env::current_exe()?)
            .ok_or(io::ErrorKind::NotFound)?
            .hold()
    }

    fn hold(&self) -> io::Result<FileLock> {
        let directory = self.marker.parent().expect("marker in preview directory");
        match fs::create_dir(directory) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&self.marker)?;
        FileLock::try_exclusive(file).map_err(Into::into)
    }

    pub fn attached(self) -> Option<PathBuf> {
        let file = File::open(&self.marker).ok()?;
        matches!(FileLock::try_shared(file), Err(TryLockError::WouldBlock))
            .then_some(self.executable)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    #[test]
    fn only_the_active_desktop_for_this_home_and_binary_counts() {
        let install = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let home = root.path();
        let cli = install.path().join("gents");
        let app = install.path().join("gents-desktop-tauri");
        let attached = |dir| Renderer::paired(dir, &cli).and_then(Renderer::attached);
        assert!(attached(home).is_none());
        File::create(&app)
            .unwrap()
            .set_permissions(fs::Permissions::from_mode(0o700))
            .unwrap();
        let renderer = Renderer::new(home, app.clone()).unwrap();
        assert!(attached(home).is_none());
        let lease = renderer.hold().unwrap();
        assert_eq!(attached(home).as_deref(), Some(app.as_path()));
        assert!(attached(other.path()).is_none());
        drop(lease);
        assert!(attached(home).is_none());
        let _lease = renderer.hold().unwrap();
        let old = install.path().join("previous");
        fs::rename(&app, &old).unwrap();
        symlink(&old, &app).unwrap();
        assert!(attached(home).is_none());
        fs::remove_file(&app).unwrap();
        fs::copy(old, app).unwrap();
        assert!(attached(home).is_none());
    }
}
