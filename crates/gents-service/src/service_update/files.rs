use super::*;
use sha2::{Digest as _, Sha256};
use std::fs::{self, File};
use std::io::Read as _;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt as _;

pub(super) fn lock(path: &Path) -> Result<File> {
    try_lock(path)?.context("another updater owns this operation")
}
pub(super) fn try_lock(path: &Path) -> std::io::Result<Option<File>> {
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(fs::TryLockError::WouldBlock) => Ok(None),
        Err(fs::TryLockError::Error(error)) => Err(error),
    }
}
pub(super) fn submission_lock(path: &Path) -> Result<File> {
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?;
    file.lock()?;
    Ok(file)
}
pub(super) fn read_json<T>(path: &Path) -> Result<T>
where
    T: serde::de::DeserializeOwned,
{
    serde_json::from_slice(&fs::read(path)?).with_context(|| format!("reading {}", path.display()))
}
pub(super) async fn read_json_async<T>(path: &Path) -> Result<T>
where
    T: serde::de::DeserializeOwned,
{
    serde_json::from_slice(&nuclei::fs::read(path).await?)
        .with_context(|| format!("reading {}", path.display()))
}
pub(super) fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    crate::native_service::atomic_write(path, &serde_json::to_vec_pretty(value)?)?;
    File::open(path.parent().context("receipt directory")?)?.sync_all()?;
    Ok(())
}
pub(super) fn digest(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
    }
    Ok(gents_protocol::digest::lower_hex(hash.finalize()))
}
/// Creates only the last component: a missing parent (a deleted home) is an
/// error, never recreated.
pub(super) fn private_dir(path: &Path) -> Result<()> {
    match fs::DirBuilder::new().recursive(false).create(path) {
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists && path.is_dir() => {}
        result => result?,
    }
    #[cfg(unix)]
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}
/// Copies an executable that is exec'd afterwards, here or by the service
/// manager. The updater never opens `target` for writing: Linux execve refuses
/// a file any process holds open for writing (ETXTBSY), and a spawn on another
/// thread copies this process's descriptors into its child until that child
/// execs, even with O_CLOEXEC. A `/bin/cp` child this call reaps writes it
/// instead (`tla/ExecutableStaging.tla`); `target` must not be held open by
/// the caller either.
pub(super) fn copy_executable(source: &Path, target: &Path) -> Result<()> {
    copy_in_child(source, target)?;
    #[cfg(unix)]
    fs::set_permissions(target, fs::Permissions::from_mode(0o700))?;
    File::open(target)?.sync_all()?;
    Ok(())
}

pub(crate) fn is_safe_bundle_executable_name(name: &str) -> bool {
    !name.is_empty()
        && !matches!(name, "." | "..")
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains('\0')
}

fn bundle_main_executable_name(info_plist: &Path) -> Option<String> {
    let meta = fs::symlink_metadata(info_plist).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    let value = plist::Value::from_file(info_plist).ok()?;
    let exec = value
        .as_dictionary()?
        .get("CFBundleExecutable")?
        .as_string()?;
    is_safe_bundle_executable_name(exec).then(|| exec.to_owned())
}

/// Returns `(app_bundle_dir, executable_name)` when `executable` resolves to
/// the main `CFBundleExecutable` inside a macOS `<Name>.app/Contents/MacOS/`
/// bundle. Sidecar binaries inside a desktop app (e.g. `Gents.app/Contents/MacOS/gents`
/// whose `CFBundleExecutable` is `gents-desktop-tauri`) return `None`.
#[cfg(target_os = "macos")]
pub(super) fn enclosing_macos_app(executable: &Path) -> Option<(PathBuf, String)> {
    let canonical = fs::canonicalize(executable).ok()?;
    let exec_name = canonical.file_name()?.to_str()?;
    if !is_safe_bundle_executable_name(exec_name) {
        return None;
    }
    let macos_dir = canonical.parent()?;
    if macos_dir.file_name()?.to_str()? != "MacOS" {
        return None;
    }
    let contents_dir = macos_dir.parent()?;
    if contents_dir.file_name()?.to_str()? != "Contents" {
        return None;
    }
    let app_dir = contents_dir.parent()?;
    if app_dir.extension()?.to_str()? != "app" {
        return None;
    }
    let info_plist = contents_dir.join("Info.plist");
    let declared = bundle_main_executable_name(&info_plist)?;
    (declared == exec_name).then(|| (app_dir.to_path_buf(), declared))
}

#[cfg(not(target_os = "macos"))]
pub(super) fn enclosing_macos_app(_executable: &Path) -> Option<(PathBuf, String)> {
    None
}

#[cfg(target_os = "macos")]
fn copy_bundle_in_child(source_app: &Path, target_app: &Path) -> Result<()> {
    anyhow::ensure!(
        fs::symlink_metadata(target_app).is_err(),
        "bundle staging destination already exists: {}",
        target_app.display()
    );
    let mut command = std::process::Command::new("/bin/cp");
    command
        .arg("-RPNpX")
        .arg("--")
        .arg(source_app)
        .arg(target_app)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());
    let output = gents_store::native_spawn::output_std(&mut command)
        .context("starting /bin/cp to stage a macOS app bundle")?;
    anyhow::ensure!(
        output.status.success(),
        "copying app bundle {} to {} failed ({}): {}",
        source_app.display(),
        target_app.display(),
        output.status,
        gents_protocol::failure_text::bounded_text(&String::from_utf8_lossy(&output.stderr))
    );
    Ok(())
}

fn verify_bundle_dir_entries(
    canonical_root: &Path,
    dir: &Path,
    normalize_and_sync: bool,
) -> Result<()> {
    if normalize_and_sync {
        #[cfg(unix)]
        {
            let mode = fs::symlink_metadata(dir)?.permissions().mode();
            let normalized = (mode | 0o700) & !0o022;
            if normalized != mode {
                fs::set_permissions(dir, fs::Permissions::from_mode(normalized))?;
            }
        }
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            let resolved = fs::canonicalize(&path).with_context(|| {
                format!("resolving symlink inside staged bundle {}", path.display())
            })?;
            anyhow::ensure!(
                resolved.starts_with(canonical_root),
                "staged app bundle symlink escapes bundle root: {}",
                path.display()
            );
        } else if meta.file_type().is_dir() {
            verify_bundle_dir_entries(canonical_root, &path, normalize_and_sync)?;
        } else if meta.file_type().is_file() {
            if normalize_and_sync {
                #[cfg(unix)]
                {
                    let mode = meta.permissions().mode();
                    let normalized = (mode | 0o600) & !0o022;
                    if normalized != mode {
                        fs::set_permissions(&path, fs::Permissions::from_mode(normalized))?;
                    }
                }
                File::open(&path)?.sync_all()?;
            }
        } else {
            anyhow::bail!(
                "staged app bundle contains unsupported special file {}",
                path.display()
            );
        }
    }
    if normalize_and_sync {
        #[cfg(unix)]
        File::open(dir)?.sync_all()?;
    }
    Ok(())
}

pub(super) fn verify_staged_bundle(
    app_root: &Path,
    expected_exec: Option<&str>,
    normalize_and_sync: bool,
) -> Result<PathBuf> {
    let root_meta = fs::symlink_metadata(app_root)
        .with_context(|| format!("reading staged app bundle {}", app_root.display()))?;
    anyhow::ensure!(
        root_meta.file_type().is_dir(),
        "staged app bundle root is not a real directory: {}",
        app_root.display()
    );
    let contents = app_root.join("Contents");
    anyhow::ensure!(
        fs::symlink_metadata(&contents)
            .map(|meta| meta.file_type().is_dir())
            .unwrap_or(false),
        "staged app bundle is missing real Contents directory: {}",
        app_root.display()
    );
    let macos = contents.join("MacOS");
    anyhow::ensure!(
        fs::symlink_metadata(&macos)
            .map(|meta| meta.file_type().is_dir())
            .unwrap_or(false),
        "staged app bundle is missing real Contents/MacOS directory: {}",
        app_root.display()
    );
    let canonical_root = fs::canonicalize(app_root)?;
    verify_bundle_dir_entries(&canonical_root, app_root, normalize_and_sync)?;

    let info_plist = contents.join("Info.plist");
    let declared = bundle_main_executable_name(&info_plist)
        .with_context(|| format!("reading CFBundleExecutable from {}", info_plist.display()))?;
    if let Some(expected) = expected_exec {
        anyhow::ensure!(
            declared == expected,
            "staged app bundle CFBundleExecutable `{declared}` changed from `{expected}`"
        );
    }
    let staged_exec = macos.join(&declared);
    let exec_meta = fs::symlink_metadata(&staged_exec)
        .with_context(|| format!("reading staged bundle executable {}", staged_exec.display()))?;
    anyhow::ensure!(
        exec_meta.file_type().is_file(),
        "staged bundle executable is not a regular file: {}",
        staged_exec.display()
    );
    Ok(staged_exec)
}

#[cfg(target_os = "macos")]
pub(super) fn stage_bundle(
    source_app: &Path,
    exec_name: &str,
    slot_dir: &Path,
    slot_name: &str,
) -> Result<PathBuf> {
    let target_app = slot_dir.join(format!("{slot_name}.app"));
    anyhow::ensure!(
        fs::symlink_metadata(&target_app).is_err(),
        "staged bundle target already exists: {}",
        target_app.display()
    );
    let staging = tempfile::Builder::new()
        .prefix(".bundle-stage-")
        .tempdir_in(slot_dir)?;
    let staged_app = staging.path().join(format!("{slot_name}.app"));
    copy_bundle_in_child(source_app, &staged_app)?;
    let staged_exec = verify_staged_bundle(&staged_app, Some(exec_name), true)?;
    #[cfg(unix)]
    fs::set_permissions(&staged_exec, fs::Permissions::from_mode(0o700))?;
    File::open(&staged_exec)?.sync_all()?;
    fs::rename(&staged_app, &target_app)?;
    #[cfg(unix)]
    File::open(slot_dir)?.sync_all()?;
    let final_exec = target_app.join("Contents").join("MacOS").join(exec_name);
    anyhow::ensure!(
        staged_executable_path(slot_dir, slot_name)? == final_exec,
        "staged bundle executable resolution mismatch"
    );
    Ok(final_exec)
}

#[cfg(not(target_os = "macos"))]
pub(super) fn stage_bundle(
    _source_app: &Path,
    _exec_name: &str,
    _slot_dir: &Path,
    _slot_name: &str,
) -> Result<PathBuf> {
    anyhow::bail!("macOS app bundle staging is only supported on macOS")
}

/// Stages an executable into `slot_dir`. On macOS, when `source` is the main
/// executable of a `.app` bundle (such as `GentsRuntime.app/Contents/MacOS/gents`),
/// copies the entire bundle to `<slot_dir>/<slot_name>.app` so embedded
/// provisioning profiles, `Info.plist`, and `_CodeSignature/CodeResources` stay
/// intact for AMFI and `codesign`.
pub(super) fn stage_executable(source: &Path, slot_dir: &Path, slot_name: &str) -> Result<PathBuf> {
    if let Some((source_app, exec_name)) = enclosing_macos_app(source) {
        return stage_bundle(&source_app, &exec_name, slot_dir, slot_name);
    }
    let target = slot_dir.join(slot_name);
    copy_executable(source, &target)?;
    Ok(target)
}

/// Resolves the staged executable for `slot_name` in `directory`: returns
/// `<directory>/<slot_name>.app/Contents/MacOS/<CFBundleExecutable>` when a
/// staged `.app` bundle is present (failing closed if that bundle is malformed),
/// otherwise `<directory>/<slot_name>`.
pub(crate) fn staged_executable_path(directory: &Path, slot_name: &str) -> Result<PathBuf> {
    let app_dir = directory.join(format!("{slot_name}.app"));
    match fs::symlink_metadata(&app_dir) {
        Ok(meta) => {
            anyhow::ensure!(
                meta.file_type().is_dir(),
                "staged app bundle path is not a real directory: {}",
                app_dir.display()
            );
            let contents = app_dir.join("Contents");
            let macos = contents.join("MacOS");
            anyhow::ensure!(
                fs::symlink_metadata(&contents)
                    .map(|m| m.file_type().is_dir())
                    .unwrap_or(false)
                    && fs::symlink_metadata(&macos)
                        .map(|m| m.file_type().is_dir())
                        .unwrap_or(false),
                "staged app bundle has invalid Contents/MacOS layout: {}",
                app_dir.display()
            );
            let info_plist = contents.join("Info.plist");
            let exec_name = bundle_main_executable_name(&info_plist).with_context(|| {
                format!("reading CFBundleExecutable from {}", info_plist.display())
            })?;
            let staged_exec = macos.join(&exec_name);
            let exec_meta = fs::symlink_metadata(&staged_exec).with_context(|| {
                format!("reading staged bundle executable {}", staged_exec.display())
            })?;
            anyhow::ensure!(
                exec_meta.file_type().is_file(),
                "staged bundle executable is not a regular file: {}",
                staged_exec.display()
            );
            Ok(staged_exec)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(directory.join(slot_name)),
        Err(error) => Err(error.into()),
    }
}

#[cfg(unix)]
fn copy_in_child(source: &Path, target: &Path) -> Result<()> {
    let mut command = std::process::Command::new("/bin/cp");
    command
        .arg("--")
        .arg(source)
        .arg(target)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());
    let output = gents_store::native_spawn::output_std(&mut command)
        .context("starting /bin/cp to stage an executable")?;
    anyhow::ensure!(
        output.status.success(),
        "copying {} to {} failed ({}): {}",
        source.display(),
        target.display(),
        output.status,
        gents_protocol::failure_text::bounded_text(&String::from_utf8_lossy(&output.stderr))
    );
    Ok(())
}

#[cfg(not(unix))]
fn copy_in_child(source: &Path, target: &Path) -> Result<()> {
    fs::copy(source, target)?;
    Ok(())
}

/// Copies the existing owned home inventory only, while the caller holds the
/// real store lock. Symlinks are retained as links, never followed into other
/// homes; key permissions remain unchanged. The private snapshot retains
/// device-local voter seeds for restoration of this same device, because its
/// certified voter key cannot be regenerated or moved to a paired device.
/// Runtime locks and updater receipts are excluded by the existing home inventory owner.
pub(super) fn cold_backup(plan: &Plan, directory: &Path) -> Result<()> {
    backup_snapshot(
        &plan.home,
        &plan.prior_definition,
        &plan.prior_network,
        directory,
        "backup",
    )
}

pub(super) fn backup_snapshot(
    home: &Path,
    definition: &[u8],
    network: &NetworkSettings,
    directory: &Path,
    slot: &str,
) -> Result<()> {
    if directory.join(slot).is_dir() {
        return Ok(());
    }
    let temp = tempfile::Builder::new()
        .prefix("backup-")
        .tempdir_in(directory)?;
    private_dir(temp.path())?;
    for path in backup_inventory(home)? {
        // The claimed store may live on another volume via a data-directory
        // symlink. Back up its bytes, not only the pointer to the live store.
        let source = if path == gents_store::local::home::default_data_dir(home) {
            fs::canonicalize(&path)?
        } else {
            path.clone()
        };
        copy_backup_tree(
            &source,
            &temp
                .path()
                .join(path.file_name().context("owned filename")?),
            path == home.join(gents_store::local::home::PLUGIN_SERVICES_DIR_NAME),
        )?;
    }
    fs::write(temp.path().join("service-definition"), definition)?;
    write_json(&temp.path().join("network.json"), network)?;
    File::open(temp.path())?.sync_all()?;
    fs::rename(temp.keep(), directory.join(slot))?;
    File::open(directory)?.sync_all()?;
    Ok(())
}
#[cfg(test)]
pub(super) fn copy_tree(source: &Path, target: &Path) -> Result<()> {
    copy_backup_tree(source, target, false)
}

fn transient_worker(entry: &fs::DirEntry) -> Result<bool> {
    Ok(entry.file_type()?.is_dir() && entry.file_name().to_string_lossy().starts_with("run-"))
}

fn copy_backup_tree(source: &Path, target: &Path, workers: bool) -> Result<()> {
    let meta = fs::symlink_metadata(source)?;
    if meta.file_type().is_symlink() {
        #[cfg(unix)]
        std::os::unix::fs::symlink(fs::read_link(source)?, target)?;
        #[cfg(not(unix))]
        anyhow::bail!("managed backups require macOS or Linux");
    } else if meta.is_dir() {
        fs::create_dir(target)?;
        fs::set_permissions(target, meta.permissions())?;
        for entry in fs::read_dir(source)? {
            let entry = entry?;
            if workers && transient_worker(&entry)? {
                continue;
            }
            let path = entry.path();
            copy_backup_tree(
                &path,
                &target.join(path.file_name().context("backup entry")?),
                false,
            )?;
        }
        File::open(target)?.sync_all()?;
    } else if meta.is_file() {
        fs::copy(source, target)?;
        fs::set_permissions(target, meta.permissions())?;
        File::open(target)?.sync_all()?;
    } else {
        anyhow::bail!("cannot back up special file {}", source.display());
    }
    Ok(())
}

/// Reject shell scripts and foreign executable formats before any candidate
/// code runs. The authenticated digest establishes provenance; the executable's
/// read-only probe additionally checks its architecture and handoff protocol.
pub(super) fn validate_native_executable(path: &Path) -> Result<()> {
    let mut header = [0u8; 20];
    File::open(path)?.read_exact(&mut header)?;
    let native = match std::env::consts::OS {
        "macos" => matches!(
            &header[..4],
            [0xcf, 0xfa, 0xed, 0xfe] | [0xca, 0xfe, 0xba, 0xbe] | [0xca, 0xfe, 0xba, 0xbf]
        ),
        "linux" => {
            &header[..4] == b"\x7fELF"
                && header[4] == 2
                && header[5] == 1
                && match std::env::consts::ARCH {
                    "aarch64" => u16::from_le_bytes([header[18], header[19]]) == 183,
                    "x86_64" => u16::from_le_bytes([header[18], header[19]]) == 62,
                    _ => false,
                }
        }
        _ => false,
    };
    anyhow::ensure!(
        native,
        "candidate is not a native Gents executable for this platform"
    );
    Ok(())
}

pub(super) fn backup_inventory(home: &Path) -> Result<Vec<PathBuf>> {
    let owned: Vec<PathBuf> = gents_store::local::home::home_entries(home, &[])?
        .owned
        .into_iter()
        .filter(|path| {
            !path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    gents_store::local::home::COLD_BACKUP_EXCLUDED_ENTRIES.contains(&name)
                })
        })
        .collect();
    let data = gents_store::local::home::default_data_dir(home);
    anyhow::ensure!(data.is_dir() && owned.contains(&data), "managed cold backup requires an exclusively owned default data directory; use external maintenance for shared or missing stores");
    Ok(owned)
}

/// Native file notifications avoid polling shared receipts while the runtime
/// and independently supervised helper exchange acknowledgements.
pub(super) struct Changes {
    _watcher: notify::RecommendedWatcher,
    receive: nuclei::sync::mpsc::Receiver<notify::Result<notify::Event>>,
}
impl Changes {
    pub(super) async fn watch(path: &Path) -> Result<Self> {
        use notify::Watcher as _;
        let path = path.to_owned();
        nuclei::task::spawn_blocking(move || -> Result<Self> {
            let (send, receive) = nuclei::sync::mpsc::channel(1);
            let mut watcher =
                notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                    if event
                        .as_ref()
                        .is_ok_and(|event| matches!(event.kind, notify::EventKind::Access(_)))
                    {
                        return;
                    }
                    let _ = send.try_send(event);
                })?;
            watcher.watch(&path, notify::RecursiveMode::NonRecursive)?;
            Ok(Self {
                _watcher: watcher,
                receive,
            })
        })
        .await
    }
    pub(super) async fn changed(&mut self) -> Result<()> {
        self.receive
            .recv()
            .await
            .context("operation file watcher stopped")??;
        Ok(())
    }
}

pub(super) fn check_backup_capacity(home: &Path, destination: &Path) -> Result<()> {
    fn size(path: &Path, workers: bool) -> Result<u64> {
        let meta = fs::symlink_metadata(path)?;
        if meta.is_dir() {
            fs::read_dir(path)?.try_fold(0u64, |sum, entry| {
                let entry = entry?;
                if workers && transient_worker(&entry)? {
                    return Ok(sum);
                }
                sum.checked_add(size(&entry.path(), false)?)
                    .context("backup size overflow")
            })
        } else if meta.is_file() || meta.file_type().is_symlink() {
            Ok(meta.len())
        } else {
            anyhow::bail!("cannot back up special file {}", path.display())
        }
    }
    let mut bytes = 0u64;
    for path in backup_inventory(home)? {
        let source = if path == gents_store::local::home::default_data_dir(home) {
            fs::canonicalize(path)?
        } else {
            path
        };
        bytes = bytes
            .checked_add(size(
                &source,
                source == home.join(gents_store::local::home::PLUGIN_SERVICES_DIR_NAME),
            )?)
            .context("backup size overflow")?;
    }
    #[cfg(not(unix))]
    let _ = (bytes, destination);
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        let path = std::ffi::CString::new(destination.as_os_str().as_bytes())?;
        let mut stats = std::mem::MaybeUninit::<libc::statvfs>::uninit();
        // SAFETY: the path is NUL terminated and statvfs initializes stats on success.
        anyhow::ensure!(
            unsafe { libc::statvfs(path.as_ptr(), stats.as_mut_ptr()) } == 0,
            "backup capacity check failed: {}",
            std::io::Error::last_os_error()
        );
        // SAFETY: statvfs succeeded and initialized stats.
        let stats = unsafe { stats.assume_init() };
        let available = u128::from(stats.f_bavail) * u128::from(stats.f_frsize);
        let required = u128::from(bytes) * 2 + 64 * 1024 * 1024;
        anyhow::ensure!(available >= required, "insufficient space for cold backup: need {required} bytes, available {available}; runtime unchanged");
    }
    Ok(())
}
