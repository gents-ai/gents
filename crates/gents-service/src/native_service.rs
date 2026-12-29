use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{bail, Context, Result};

mod environment;
mod holder;
#[cfg(all(
    any(test, feature = "test-home-guard"),
    not(all(feature = "native-e2e", debug_assertions))
))]
mod isolation;
#[cfg(test)]
mod status_tests;
mod systemd_status;
pub mod update;
pub use environment::{read_environment_file, DefinitionEnvValue};
pub use holder::{AnotherHomesService, ServiceHolder, ServiceRecord};

#[cfg(not(all(feature = "native-e2e", debug_assertions)))]
pub const SERVICE_LABEL: &str = "ai.gents.runtime";
#[cfg(all(feature = "native-e2e", debug_assertions))]
pub const SERVICE_LABEL: &str = "ai.gents.runtime.native-e2e";
#[cfg(not(all(feature = "native-e2e", debug_assertions)))]
pub const SYSTEMD_UNIT: &str = "gents-runtime.service";
#[cfg(all(feature = "native-e2e", debug_assertions))]
pub const SYSTEMD_UNIT: &str = "gents-runtime-native-e2e.service";
/// The trailing `gents server` argument every definition renders, so the
/// supervised runtime logs to the system log. A definition without it still
/// parses, and its refresh or a managed update renders it.
pub const SYSTEM_LOG_FLAG: &str = "--system-log";
/// The `gents server` argument that prevents macOS Keychain access dialogs: a
/// supervised start waits for the Keychain instead of prompting. A definition
/// without it still parses.
pub const NO_KEYCHAIN_PROMPTS_FLAG: &str = "--no-keychain-prompts";
/// The `gents server` argument a definition renders when the home records a
/// pack registry.
pub const REGISTRY_FLAG: &str = "--registry";
/// The `gents server` environment variable selecting its store memory preset;
/// a launchd definition the desktop app installs (one with an associated
/// bundle) selects [`DESKTOP_STORE_MEMORY`].
pub const STORE_MEMORY_ENV: &str = "GENTS_STORE_MEMORY";
pub const DESKTOP_STORE_MEMORY: &str = "desktop";
/// Exit status of `gents` when it refuses to open a store this build cannot
/// read (`gents_protocol::operations::install_repair::IncompatibleStore`). Supervisors and the
/// desktop read it from the exit record to tell that refusal apart from a
/// crash; systemd does not restart it. It is sysexits `EX_DATAERR`.
pub const INCOMPATIBLE_STORE_EXIT_CODE: i32 = 65;
/// Like [`INCOMPATIBLE_STORE_EXIT_CODE`], for a store another (possibly
/// newer) build extended rather than an older one (sysexits `EX_NOUSER`, an
/// otherwise unused status here).
pub const FOREIGN_STORE_EXIT_CODE: i32 = 67;
/// Like [`INCOMPATIBLE_STORE_EXIT_CODE`], for an identity key an older build
/// wrote with unsafe permissions (sysexits `EX_NOINPUT`).
pub const INSECURE_KEY_EXIT_CODE: i32 = 66;
/// The server's home directory is missing, or was deleted or replaced while it
/// ran (sysexits `EX_NOHOST`, otherwise unused here).
pub const HOME_GONE_EXIT_CODE: i32 = 68;
/// The store key exists but cannot be read now, for example behind a locked
/// Keychain (sysexits `EX_UNAVAILABLE`).
pub const STORE_KEY_UNAVAILABLE_EXIT_CODE: i32 = 69;
/// Like [`INCOMPATIBLE_STORE_EXIT_CODE`], for an encrypted store whose
/// recorded key is gone (`IncompatibleStoreKind::MissingStoreKey`).
pub const MISSING_STORE_KEY_EXIT_CODE: i32 = 72;
/// The home's store holds values of a custom field CRDT type this program does
/// not register. Restarting this program cannot fix that: the store is whole
/// and another binary reads it, so the supervisor must not retry
/// (`Proofs/Store/CustomCrdts.lean`, `CustomCrdts.this_refusal_never_offers_a_fresh_start`).
pub const UNREGISTERED_STORE_CRDT_EXIT_CODE: i32 = 73;
/// systemd's status for a unit whose `ExecStart` it could not execute: the
/// program is missing or not executable. Nothing in the unit can repair that,
/// so it is a refusal, not a crash, and the supervisor must not retry it.
pub const EXEC_FAILURE_EXIT_CODE: i32 = 203;
/// The status `/usr/bin/env` returns when the program it was asked to run is
/// missing. The runtime's `ExecStart` goes through `env` so a preserved
/// operator directive cannot replace the installer's PATH, so a removed
/// executable arrives here rather than as [`EXEC_FAILURE_EXIT_CODE`].
pub const MISSING_PROGRAM_EXIT_CODE: i32 = 127;
/// Like [`MISSING_PROGRAM_EXIT_CODE`], when the program exists without the
/// executable bit. `env` reports both; neither becomes startable on its own.
pub const INEXECUTABLE_PROGRAM_EXIT_CODE: i32 = 126;

pub fn incompatible_store_exit_code(
    kind: gents_protocol::operations::install_repair::IncompatibleStoreKind,
) -> i32 {
    use gents_protocol::operations::install_repair::IncompatibleStoreKind;
    match kind {
        IncompatibleStoreKind::InsecureKey => INSECURE_KEY_EXIT_CODE,
        IncompatibleStoreKind::ForeignVersion => FOREIGN_STORE_EXIT_CODE,
        IncompatibleStoreKind::MissingStoreKey => MISSING_STORE_KEY_EXIT_CODE,
        _ => INCOMPATIBLE_STORE_EXIT_CODE,
    }
}
pub const BACKGROUND_APPROVAL_REQUIRED: &str = "macOS has not allowed Gents to run in the background. Approve Gents in System Settings > General > Login Items & Extensions, then start it again.";

/// A start that macOS refused because the background item is not approved.
/// Callers wait for approval and start again instead of failing. `detail` is
/// launchd's refusal, when there was one.
#[derive(Debug)]
pub struct BackgroundApprovalPending {
    pub detail: String,
}

impl std::fmt::Display for BackgroundApprovalPending {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(BACKGROUND_APPROVAL_REQUIRED)
    }
}

impl std::error::Error for BackgroundApprovalPending {}

impl BackgroundApprovalPending {
    /// The pending approval a failed start carries, or the failure unchanged.
    pub fn take(error: anyhow::Error) -> std::result::Result<Self, anyhow::Error> {
        error.downcast::<Self>()
    }
}

/// How a start ended when it did not fail: the job started, or macOS withheld
/// it until the user approves Gents under Login Items. `detail` is launchd's
/// refusal, when there was one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartOutcome {
    Started,
    ApprovalPending { detail: Option<String> },
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum BackgroundItemStatus {
    #[default]
    Unavailable,
    NotRegistered,
    Enabled,
    RequiresApproval,
    NotFound,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NativeServicePlatform {
    Macos,
    Linux,
}

/// This host has no native service manager Gents can install into.
#[derive(Debug, thiserror::Error)]
#[error("native Gents services are supported only on macOS and Linux")]
pub struct UnsupportedNativeServicePlatform;

impl UnsupportedNativeServicePlatform {
    pub fn occurs_in(error: &(dyn std::error::Error + 'static)) -> bool {
        gents_protocol::error_chain::find_source::<Self>(error).is_some()
    }
}

impl NativeServicePlatform {
    pub fn current() -> Result<Self> {
        if cfg!(target_os = "macos") {
            Ok(Self::Macos)
        } else if cfg!(target_os = "linux") {
            Ok(Self::Linux)
        } else {
            Err(UnsupportedNativeServicePlatform.into())
        }
    }
}

#[derive(Clone, Debug)]
pub struct NativeServiceConfig {
    pub home: PathBuf,
    pub executable: PathBuf,
    pub user_home: PathBuf,
    pub service_config_dir: PathBuf,
    pub search_path: Option<OsString>,
    pub associated_bundle_id: Option<String>,
    /// Where the service manager appends the runtime's stderr. With the
    /// native log sink enabled that holds only what precedes or escapes
    /// tracing: argument errors, the exit error and panics.
    pub stderr_path: Option<PathBuf>,
}

/// The signed-in user's home, which holds the service definition, its logs
/// and the Keychain wait record.
pub fn user_home() -> Result<PathBuf> {
    std::env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .context("HOME is required to manage a per-user native service")
}

impl NativeServiceConfig {
    pub fn new(home: PathBuf, executable: PathBuf) -> Result<Self> {
        let user_home = user_home()?;
        let home = normalize_absolute(&home)?;
        if !executable.is_absolute() {
            bail!("native service executable must be an absolute path");
        }
        let executable = if executable.exists() {
            fs::canonicalize(&executable)
                .with_context(|| format!("resolving Gents executable {}", executable.display()))?
        } else {
            executable
        };
        let platform = NativeServicePlatform::current()?;
        let service_config_dir = match platform {
            NativeServicePlatform::Macos => user_home.join("Library/LaunchAgents"),
            NativeServicePlatform::Linux => std::env::var_os("XDG_CONFIG_HOME")
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| user_home.join(".config"))
                .join("systemd/user"),
        };
        let stderr_path = Some(runtime_error_log(&user_home));
        Ok(Self {
            home,
            executable,
            user_home,
            service_config_dir,
            search_path: forwarded_search_path(
                std::env::var_os("PATH").as_deref(),
                std::env::var_os("APPDIR").as_deref().map(Path::new),
                std::env::var_os("APPIMAGE").as_deref().map(Path::new),
            ),
            associated_bundle_id: None,
            stderr_path,
        })
    }

    pub fn definition_path(&self, platform: NativeServicePlatform) -> PathBuf {
        match platform {
            NativeServicePlatform::Macos => self
                .service_config_dir
                .join(format!("{SERVICE_LABEL}.plist")),
            NativeServicePlatform::Linux => self.service_config_dir.join(SYSTEMD_UNIT),
        }
    }
}

/// Both installers log the runtime's stderr here so one place holds why the
/// service failed to start.
pub fn runtime_error_log(user_home: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        user_home.join("Library/Logs/gents/runtime-errors.log")
    } else {
        user_home.join(".local/state/gents/runtime-errors.log")
    }
}

/// Probe with signal 0. A pid that is not a positive `i32` is never probed,
/// because `kill` would address a process group.
#[cfg(unix)]
pub fn process_exists(pid: u32) -> bool {
    let Some(pid) = i32::try_from(pid).ok().filter(|pid| *pid > 0) else {
        return false;
    };
    // SAFETY: signal 0 only probes for existence.
    if unsafe { libc::kill(pid, 0) } == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(not(unix))]
pub fn process_exists(_pid: u32) -> bool {
    true
}

/// Waits until `pid` no longer exists; true when it is gone within `timeout`.
/// A pid that is not a positive `i32` is never waited on, since `kill` would
/// address a process group.
#[cfg(unix)]
pub async fn wait_for_process_exit(pid: u32, timeout: Duration) -> bool {
    if i32::try_from(pid).ok().filter(|pid| *pid > 0).is_none() {
        return false;
    }
    let deadline = nuclei::time::Instant::now() + timeout;
    loop {
        if !process_exists(pid) {
            return true;
        }
        if nuclei::time::Instant::now() >= deadline {
            return false;
        }
        nuclei::time::sleep(Duration::from_millis(50)).await;
    }
}

/// A service definition must never record a path that lives inside a package
/// mount that exists only while the application that launched it runs, such
/// as an AppImage's mount.
pub fn inside_temporary_package(
    path: &Path,
    app_dir: Option<&Path>,
    app_image: Option<&Path>,
) -> bool {
    // An extracted AppRun also exports APPDIR. Only an active AppImage
    // launcher (APPIMAGE present) makes that directory temporary.
    if app_image.is_none() {
        return false;
    }
    app_dir.is_some_and(|root| path.starts_with(root))
        || path.components().any(|component| {
            component
                .as_os_str()
                .to_string_lossy()
                .starts_with(".mount_")
        })
}

/// The search path a service definition records. Entries inside a temporary
/// package mount are dropped: leaving one in a persistent definition also
/// lets a later process occupy the vacated name in a shared temporary
/// directory and be found ahead of the real tool.
fn forwarded_search_path(
    search_path: Option<&OsStr>,
    app_dir: Option<&Path>,
    app_image: Option<&Path>,
) -> Option<OsString> {
    let durable: Vec<PathBuf> = std::env::split_paths(search_path?)
        .filter(|entry| !inside_temporary_package(entry, app_dir, app_image))
        .collect();
    std::env::join_paths(durable)
        .ok()
        .filter(|value| !value.is_empty())
}

pub fn ensure_durable_service_executable(
    executable: &Path,
    app_dir: Option<&Path>,
    app_image: Option<&Path>,
) -> Result<()> {
    if inside_temporary_package(executable, app_dir, app_image) {
        bail!(
            "the Gents executable at {} is inside a temporary AppImage mount and cannot be recorded as a service executable. Open the desktop app so it can install a durable runtime, or pass --executable pointing at a .deb or extracted install.",
            executable.display()
        );
    }
    Ok(())
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NativeServiceStatus {
    pub installed: bool,
    pub running: bool,
    /// The native supervisor still owns an active or transitional job. On
    /// macOS this includes loaded jobs that exited and are awaiting respawn.
    pub job_loaded: bool,
    pub enabled: bool,
    /// macOS Background Task Management blocks the job until the user allows
    /// it under Login Items.
    pub requires_approval: bool,
    pub background_item: BackgroundItemStatus,
    /// The supervisor gave up on the job: a systemd unit in its terminal
    /// `failed` state. It is not loaded, and `last_exit` names the cause.
    pub failed: bool,
    pub detail: Option<String>,
}

/// `ServiceLifecycle.StatusDefinition`: what the definition under the asking
/// `HOME` serves.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum StatusDefinition {
    Absent,
    Here,
    Another,
}

impl NativeServiceStatus {
    pub fn is_active_or_transitioning(&self) -> bool {
        self.job_loaded
    }

    /// Whether macOS still withholds approval. After launchd refused a start
    /// with [`BackgroundApprovalPending`], a fresh item that Background Task
    /// Management has not registered (or cannot find) is pending too: it only
    /// reports `RequiresApproval` or `Enabled` once the user acts on it.
    pub fn approval_pending(&self, start_refused: bool) -> bool {
        self.requires_approval
            || (start_refused
                && !self.job_loaded
                && matches!(
                    self.background_item,
                    BackgroundItemStatus::NotRegistered | BackgroundItemStatus::NotFound
                ))
    }

    pub fn summary(&self) -> String {
        format!(
            "installed={} running={} job_loaded={} enabled={} requires_approval={} failed={} (native service state only; runtime health is not checked)",
            self.installed,
            self.running,
            self.job_loaded,
            self.enabled,
            self.requires_approval,
            self.failed
        )
    }
}

#[derive(Debug)]
pub struct CommandOutput {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

pub trait CommandRunner {
    fn run(&self, program: &OsStr, args: &[OsString]) -> Result<CommandOutput>;

    /// What the service manager records for the job it holds under the label.
    fn service_record(&self, platform: NativeServicePlatform) -> Result<Option<ServiceRecord>> {
        observe_record(self, platform)
    }

    fn background_item_status(&self, _definition: &Path) -> BackgroundItemStatus {
        BackgroundItemStatus::Unavailable
    }

    /// Let `delay` pass between supervisor probes and report what passed.
    /// launchd and systemd offer no unload notification, so the wait polls;
    /// this is the seam that lets a test elapse a virtual clock instead.
    #[expect(
        clippy::disallowed_methods,
        reason = "synchronous service-manager probe run off the runtime; launchd and systemd offer no unload notification"
    )]
    fn elapse(&self, delay: Duration) -> Duration {
        std::thread::sleep(delay);
        delay
    }
}

/// `InstallRepair.ManagerRecord` as the service manager reports it: launchd's
/// record of the loaded job, or systemd's record of the unit.
fn observe_record<R>(runner: &R, platform: NativeServicePlatform) -> Result<Option<ServiceRecord>>
where
    R: CommandRunner + ?Sized,
{
    match platform {
        NativeServicePlatform::Macos => {
            let uid = runner.run(OsStr::new("/usr/bin/id"), &["-u".into()])?;
            if !uid.success {
                bail!("could not resolve current user id: {}", output_detail(&uid));
            }
            let target = format!("gui/{}/{SERVICE_LABEL}", uid.stdout.trim());
            let print = runner
                .run(OsStr::new("launchctl"), &["print".into(), target.into()])
                .context("launchd user services are unavailable")?;
            ensure_launchd_result(&print, LaunchdOperation::Inspect)?;
            Ok(print.success.then(|| holder::launchd_record(&print.stdout)))
        }
        NativeServicePlatform::Linux => {
            let show = runner
                .run(
                    OsStr::new("systemctl"),
                    &[
                        "--user".into(),
                        "show".into(),
                        holder::SYSTEMD_RECORD_PROPERTIES.into(),
                        SYSTEMD_UNIT.into(),
                    ],
                )
                .context("systemd user services are unavailable; a user systemd session is required (Gents does not change linger or root settings)")?;
            if !show.success {
                bail!(
                    "systemctl could not report which home the Gents unit serves: {}",
                    output_detail(&show)
                );
            }
            Ok(holder::systemd_record(&show.stdout))
        }
    }
}

pub struct ProcessCommandRunner;

impl CommandRunner for ProcessCommandRunner {
    fn run(&self, program: &OsStr, args: &[OsString]) -> Result<CommandOutput> {
        use std::io::{Read as _, Seek as _, SeekFrom};

        #[cfg(all(
            any(test, feature = "test-home-guard"),
            not(all(feature = "native-e2e", debug_assertions))
        ))]
        if let Some(output) = isolation::answer(program, args) {
            return Ok(output);
        }

        let mut stdout = tempfile::tempfile().context("creating native command stdout capture")?;
        let mut stderr = tempfile::tempfile().context("creating native command stderr capture")?;
        let mut command = std::process::Command::new(program);
        crate::host_environment::prepare_host_command(&mut command);
        if program == OsStr::new("systemctl") {
            command.arg("--no-pager");
        }
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(stdout.try_clone()?)
            .stderr(stderr.try_clone()?);
        let mut child = gents_store::native_spawn::spawn_std(&mut command)
            .with_context(|| format!("executing {}", Path::new(program).display()))?;
        let timeout = command_timeout(program, args);
        let waited = match gents_store::native_spawn::wait_timeout(&mut child, timeout) {
            Ok(waited) => waited,
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error).context("waiting for native service command");
            }
        };
        let status = match waited {
            Some(status) => status,
            None => {
                let kill_error = child.kill().err();
                let wait_error = child.wait().err();
                bail!(
                    "native service command timed out after {} seconds{}{}",
                    timeout.as_secs(),
                    kill_error
                        .map(|error| format!("; kill failed: {error}"))
                        .unwrap_or_default(),
                    wait_error
                        .map(|error| format!("; reap failed: {error}"))
                        .unwrap_or_default()
                );
            }
        };
        fn read_capture(file: &mut fs::File) -> Result<String> {
            /// A service manager can produce arbitrary output; bound the text
            /// retained in the command result.
            const MAX_OUTPUT: u64 = 64 * 1024;
            file.seek(SeekFrom::Start(0))?;
            let mut bytes = Vec::new();
            file.take(MAX_OUTPUT).read_to_end(&mut bytes)?;
            Ok(String::from_utf8_lossy(&bytes).trim().to_owned())
        }
        Ok(CommandOutput {
            success: status.success(),
            stdout: read_capture(&mut stdout)?,
            stderr: read_capture(&mut stderr)?,
        })
    }

    #[cfg(target_os = "macos")]
    fn background_item_status(&self, definition: &Path) -> BackgroundItemStatus {
        macos_background::item_status(definition)
    }
}

pub fn open_background_approval_settings() -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        if macos_background::open_login_items() {
            return Ok(());
        }
        bail!("this version of macOS cannot open Login Items settings directly")
    }
    #[cfg(not(target_os = "macos"))]
    bail!("background item approval exists only on macOS")
}

#[cfg(target_os = "macos")]
mod macos_background {
    use std::path::Path;

    use super::BackgroundItemStatus;
    use objc2::rc::autoreleasepool;
    use objc2::runtime::{AnyClass, Bool};
    use objc2::{msg_send, sel};
    use objc2_foundation::{NSString, NSURL};

    #[link(name = "ServiceManagement", kind = "framework")]
    extern "C" {}

    fn service_class() -> Option<&'static AnyClass> {
        AnyClass::get(c"SMAppService")
    }

    fn responds(class: &AnyClass, selector: objc2::runtime::Sel) -> bool {
        let responds: Bool = unsafe { msg_send![class, respondsToSelector: selector] };
        responds.as_bool()
    }

    pub(super) fn item_status(definition: &Path) -> BackgroundItemStatus {
        let Some(class) = service_class() else {
            return BackgroundItemStatus::Unavailable;
        };
        if !responds(class, sel!(statusForLegacyURL:)) {
            return BackgroundItemStatus::Unavailable;
        }
        autoreleasepool(|_| {
            let path = NSString::from_str(&definition.to_string_lossy());
            let url = NSURL::fileURLWithPath(&path);
            let status: isize = unsafe { msg_send![class, statusForLegacyURL: &*url] };
            match status {
                0 => BackgroundItemStatus::NotRegistered,
                1 => BackgroundItemStatus::Enabled,
                2 => BackgroundItemStatus::RequiresApproval,
                3 => BackgroundItemStatus::NotFound,
                _ => BackgroundItemStatus::Unavailable,
            }
        })
    }

    pub(super) fn open_login_items() -> bool {
        let Some(class) = service_class() else {
            return false;
        };
        if !responds(class, sel!(openSystemSettingsLoginItems)) {
            return false;
        }
        autoreleasepool(|_| {
            let _: () = unsafe { msg_send![class, openSystemSettingsLoginItems] };
        });
        true
    }
}

/// A stop gets a longer window to allow runtime shutdown and store release.
/// It bounds both the supervisor's own stop command and the wait for the job
/// to leave the supervisor; launchd (no `ExitTimeOut`: 20 s) and systemd (no
/// `TimeoutStopSec`: `DefaultTimeoutStopSec`) force the job gone well inside
/// it, so reaching it means the job really is still loaded.
const STOP_TIMEOUT: Duration = Duration::from_secs(120);

fn command_timeout(program: &OsStr, args: &[OsString]) -> Duration {
    /// Bound waits on external service manager commands.
    const CONTROL_TIMEOUT: Duration = Duration::from_secs(10);

    let is_stop = (program == OsStr::new("systemctl")
        && args.iter().any(|arg| arg == OsStr::new("stop")))
        || (program == OsStr::new("launchctl")
            && args.first().is_some_and(|arg| arg == OsStr::new("bootout")));
    if is_stop {
        STOP_TIMEOUT
    } else {
        CONTROL_TIMEOUT
    }
}

pub struct NativeServiceManager<R = ProcessCommandRunner> {
    config: NativeServiceConfig,
    platform: NativeServicePlatform,
    runner: R,
}

impl NativeServiceManager<ProcessCommandRunner> {
    pub fn new(config: NativeServiceConfig) -> Result<Self> {
        Ok(Self {
            config,
            platform: NativeServicePlatform::current()?,
            runner: ProcessCommandRunner,
        })
    }
}

impl<R> NativeServiceManager<R>
where
    R: CommandRunner,
{
    pub fn with_runner(
        config: NativeServiceConfig,
        platform: NativeServicePlatform,
        runner: R,
    ) -> Self {
        Self {
            config,
            platform,
            runner,
        }
    }

    pub fn home(&self) -> &Path {
        &self.config.home
    }

    #[cfg(test)]
    pub(crate) fn runner(&self) -> &R {
        &self.runner
    }

    pub fn definition_path(&self) -> PathBuf {
        self.config.definition_path(self.platform)
    }

    /// `InstallRepair.holder`: whose the job the service manager holds under
    /// the label is, read from the manager's record of it, never from the
    /// definition path under this process's `HOME`.
    pub fn holder(&self) -> Result<ServiceHolder> {
        let record = self.runner.service_record(self.platform)?;
        Ok(ServiceHolder::of(
            record.as_ref(),
            &self.config.home,
            &self.definition_path(),
        ))
    }

    /// `InstallRepair.mayChange`: every request that changes the label goes
    /// through here and is refused while it holds another home's job.
    pub fn ensure_may_change(&self) -> Result<()> {
        match self.holder()? {
            ServiceHolder::Another { home, definition } => Err(AnotherHomesService {
                label: SERVICE_LABEL,
                home: self.config.home.display().to_string(),
                serving: home,
                definition,
            }
            .into()),
            _ => Ok(()),
        }
    }

    fn change(&self, program: &str, args: &[OsString]) -> Result<CommandOutput> {
        self.ensure_may_change()?;
        self.run_allow_failure(program, args)
    }

    fn change_checked(&self, program: &str, args: &[OsString]) -> Result<()> {
        self.ensure_may_change()?;
        self.run_checked(program, args)
    }

    pub fn install(&self) -> Result<()> {
        self.install_environment(None)
    }

    /// Explicit replacement of custom entries; an empty map clears them.
    /// Ordinary reinstalls and desktop updates preserve its custom entries.
    pub fn install_with_environment(
        &self,
        environment: &std::collections::BTreeMap<String, String>,
    ) -> Result<()> {
        self.install_environment(Some(environment))
    }

    /// Installs this home's service with the settings of `previous`, a
    /// definition read before it was removed: its executable, PATH, user home,
    /// bundle association and custom environment carry over, and it is enabled
    /// at login when `enabled`. The home and log path are this config's, and so
    /// is the executable when `replace_executable`.
    pub fn install_carrying(
        &self,
        previous: &[u8],
        replace_executable: bool,
        enabled: bool,
    ) -> Result<()> {
        let config = self.carried_config(previous, replace_executable)?;
        self.write_definition(&config, Some(previous), None)?;
        if enabled {
            self.set_enabled(true)?;
        }
        Ok(())
    }

    /// Fails where `install_carrying` would before it writes anything, so a
    /// caller can check before it removes the old definition.
    pub fn check_carrying(&self, previous: &[u8], replace_executable: bool) -> Result<()> {
        validate_installable(&self.carried_config(previous, replace_executable)?)
    }

    fn carried_config(
        &self,
        previous: &[u8],
        replace_executable: bool,
    ) -> Result<NativeServiceConfig> {
        let mut config = installed_config(self.platform, &self.config, previous)?;
        config.home = self.config.home.clone();
        if replace_executable {
            config.executable = self.config.executable.clone();
        }
        Ok(config)
    }

    pub fn installed_definition(&self) -> Result<Vec<u8>> {
        fs::read(self.config.definition_path(self.platform))
            .context("reading the installed native service")
    }

    fn install_environment(
        &self,
        replacement: Option<&std::collections::BTreeMap<String, String>>,
    ) -> Result<()> {
        self.write_definition(&self.config, None, replacement)
    }

    /// The directory inode survives replacement or rollback of the systemd unit.
    fn lock_linux_definition(&self) -> Result<Option<gents_store::local::file_lock::FileLock>> {
        if self.platform != NativeServicePlatform::Linux {
            return Ok(None);
        }
        let dir = &self.config.service_config_dir;
        let file = match fs::File::open(dir) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(self.not_installed())
            }
            Err(error) => return Err(error).with_context(|| format!("opening {}", dir.display())),
        };
        gents_store::local::file_lock::FileLock::exclusive(file)
            .map(Some)
            .with_context(|| format!("locking {}", dir.display()))
    }

    /// Renders `config` at this config's definition path. Custom environment
    /// comes from `replacement`, else the installed definition, else `carried`.
    fn write_definition(
        &self,
        config: &NativeServiceConfig,
        carried: Option<&[u8]>,
        replacement: Option<&std::collections::BTreeMap<String, String>>,
    ) -> Result<()> {
        validate_installable(config)?;
        let path = self.config.definition_path(self.platform);
        let parent = path
            .parent()
            .context("native service definition has no parent")?;
        fs::create_dir_all(parent)
            .with_context(|| format!("creating service directory {}", parent.display()))?;
        let _lock = self.lock_linux_definition()?;
        let installed = match fs::read(&path) {
            Ok(installed) => {
                self.ensure_owned_definition(&installed)?;
                Some(installed)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error).context("reading the installed native service"),
        };
        let rendered = render(self.platform, config)?;
        let rendered = if self.platform == NativeServicePlatform::Macos {
            preserve_launchd_arguments(
                rendered,
                installed.as_deref().or(carried),
                &config.executable,
                &config.home,
            )?
        } else {
            rendered
        };
        let contents = environment::apply(
            self.platform,
            rendered,
            installed.as_deref().or(carried),
            replacement,
        )?;
        self.prepare_stderr_log()?;
        if let Some(installed) = installed {
            if installed != contents.as_bytes() {
                let status = self.status()?;
                if status.running
                    || (self.platform == NativeServicePlatform::Linux
                        && status.is_active_or_transitioning())
                {
                    bail!(
                        "native service is running or transitioning; stop it before updating its executable or environment"
                    );
                }
                if self.platform == NativeServicePlatform::Macos {
                    let target = format!("gui/{}/{}", self.current_uid()?, SERVICE_LABEL);
                    let loaded =
                        self.run_allow_failure("launchctl", &["print".into(), target.into()])?;
                    ensure_launchd_result(&loaded, LaunchdOperation::Inspect)?;
                    if loaded.success {
                        self.stop(false)?;
                    }
                }
                atomic_write(&path, contents.as_bytes()).with_context(|| {
                    format!("updating native service definition {}", path.display())
                })?;
                if self.platform == NativeServicePlatform::Linux {
                    self.run_checked("systemctl", &["--user".into(), "daemon-reload".into()])?;
                }
            }
            return Ok(());
        }
        // A launchd disabled override is valid before the plist exists. Record
        // it first so a failed disable cannot leave a RunAtLoad artifact that
        // starts unexpectedly at the next login.
        if self.platform == NativeServicePlatform::Macos {
            self.set_macos_enabled(false)?;
        }
        if self.platform == NativeServicePlatform::Linux {
            self.ensure_may_change()?;
        }
        atomic_write(&path, contents.as_bytes())
            .with_context(|| format!("writing native service definition {}", path.display()))?;
        // Enablement remains OS-native state rather than a second Gents
        // preference file. Roll back the freshly written unit if systemd cannot
        // register it so a failed install leaves no orphaned definition behind.
        if self.platform == NativeServicePlatform::Linux {
            let reloaded =
                self.run_checked("systemctl", &["--user".into(), "daemon-reload".into()]);
            let failed = match reloaded {
                Ok(()) => self
                    .set_enabled_locked(false)
                    .err()
                    .map(|error| (true, error)),
                Err(error) => Some((false, error)),
            };
            if let Some((was_reloaded, error)) = failed {
                if let Err(remove_error) = fs::remove_file(&path) {
                    tracing::warn!(
                        path = %path.display(),
                        error = %remove_error,
                        "failed to remove Linux unit after failed install"
                    );
                } else if was_reloaded {
                    let _ = self
                        .run_allow_failure("systemctl", &["--user".into(), "daemon-reload".into()]);
                }
                return Err(error);
            }
        }
        Ok(())
    }

    /// Whether the service manager holds the Gents job, asked of the service
    /// manager itself: launchd keeps and restarts a loaded job after its
    /// definition file is deleted, so the file does not answer this.
    pub fn job_loaded(&self) -> Result<bool> {
        match self.platform {
            NativeServicePlatform::Macos => {
                let target = format!("gui/{}/{}", self.current_uid()?, SERVICE_LABEL);
                let print =
                    self.run_allow_failure("launchctl", &["print".into(), target.into()])?;
                ensure_launchd_result(&print, LaunchdOperation::Inspect)?;
                Ok(print.success)
            }
            NativeServicePlatform::Linux => {
                let active = self.run_allow_failure(
                    "systemctl",
                    &["--user".into(), "is-active".into(), SYSTEMD_UNIT.into()],
                )?;
                Ok(matches!(
                    active.stdout.as_str(),
                    "active" | "activating" | "deactivating" | "reloading"
                ))
            }
        }
    }

    /// The pid of the service's running job, if the service manager has one.
    pub fn job_pid(&self) -> Result<Option<u32>> {
        match self.platform {
            NativeServicePlatform::Macos => {
                let target = format!("gui/{}/{}", self.current_uid()?, SERVICE_LABEL);
                let print =
                    self.run_allow_failure("launchctl", &["print".into(), target.into()])?;
                ensure_launchd_result(&print, LaunchdOperation::Inspect)?;
                Ok(print.success.then(|| launchd_pid(&print.stdout)).flatten())
            }
            NativeServicePlatform::Linux => {
                let show = self.run_allow_failure(
                    "systemctl",
                    &[
                        "--user".into(),
                        "show".into(),
                        "-p".into(),
                        "MainPID".into(),
                        "--value".into(),
                        SYSTEMD_UNIT.into(),
                    ],
                )?;
                if !show.success {
                    bail!("systemctl show failed: {}", output_detail(&show));
                }
                Ok(show.stdout.trim().parse().ok().filter(|pid| *pid > 0))
            }
        }
    }

    /// The home the installed definition serves, including a foreign one.
    pub fn installed_home(&self) -> Result<Option<PathBuf>> {
        match fs::read(self.config.definition_path(self.platform)) {
            Ok(bytes) => Ok(Some(installed_home(self.platform, &bytes)?)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error).context("reading the installed native service"),
        }
    }

    pub fn config(&self) -> &NativeServiceConfig {
        &self.config
    }

    /// Whether the owned definition already logs to this config's log path;
    /// true when nothing is installed.
    pub fn definition_log_current(&self) -> Result<bool> {
        match self.refreshed_definition()? {
            None => Ok(true),
            Some((installed, contents)) => definition_matches(self.platform, &installed, &contents),
        }
    }

    /// Re-renders the owned definition with this config's log path, keeping the
    /// installed executable, home and custom environment. Touches no service
    /// manager; returns whether it wrote.
    pub fn refresh_definition_file(&self) -> Result<bool> {
        if !self.definition_path().try_exists()? {
            return Ok(false);
        }
        let _lock = self.lock_linux_definition()?;
        let Some((installed, contents)) = self.refreshed_definition()? else {
            return Ok(false);
        };
        if definition_matches(self.platform, &installed, &contents)? {
            return Ok(false);
        }
        let path = self.config.definition_path(self.platform);
        self.prepare_stderr_log()?;
        atomic_write(&path, contents.as_bytes())
            .with_context(|| format!("refreshing native service definition {}", path.display()))?;
        Ok(true)
    }

    /// The installed owned definition and its re-render with this config's log path.
    fn refreshed_definition(&self) -> Result<Option<(Vec<u8>, String)>> {
        let installed = match fs::read(self.config.definition_path(self.platform)) {
            Ok(installed) => installed,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).context("reading the installed native service"),
        };
        self.ensure_owned_definition(&installed)?;
        let mut config = installed_config(self.platform, &self.config, &installed)?;
        config.stderr_path = self.config.stderr_path.clone();
        let rendered = render(self.platform, &config)?;
        let rendered = if self.platform == NativeServicePlatform::Macos {
            preserve_launchd_arguments(
                rendered,
                Some(&installed),
                &config.executable,
                &config.home,
            )?
        } else {
            rendered
        };
        let contents = environment::apply(self.platform, rendered, Some(&installed), None)?;
        Ok(Some((installed, contents)))
    }

    /// Fails with [`BackgroundApprovalPending`] when macOS withholds the start.
    pub fn start(&self, enable_at_login: bool) -> Result<()> {
        match self.start_or_approval(enable_at_login)? {
            StartOutcome::Started => Ok(()),
            StartOutcome::ApprovalPending { detail } => Err(BackgroundApprovalPending {
                detail: detail.unwrap_or_default(),
            }
            .into()),
        }
    }

    pub fn start_or_approval(&self, enable_at_login: bool) -> Result<StartOutcome> {
        let _lock = self.lock_linux_definition()?;
        self.require_installed()?;
        self.prepare_stderr_log()?;
        if self.platform == NativeServicePlatform::Macos
            && self.background_item() == BackgroundItemStatus::RequiresApproval
        {
            return Ok(StartOutcome::ApprovalPending {
                detail: Some("Background Task Management requires approval".to_string()),
            });
        }
        let was_enabled = self.status()?.enabled;
        if enable_at_login {
            self.set_enabled_locked(true)?;
        }
        match self.platform {
            NativeServicePlatform::Macos => {
                // launchd refuses to bootstrap a disabled label. Temporarily
                // enable it for a one-shot start, then restore disabled state;
                // disabling an already loaded job does not stop that job.
                if !enable_at_login && !was_enabled {
                    self.set_enabled_locked(true)?;
                }
                let start_result = (|| -> Result<StartOutcome> {
                    let target = format!("gui/{}/{}", self.current_uid()?, SERVICE_LABEL);
                    let domain = format!("gui/{}", self.current_uid()?);
                    let path = self.config.definition_path(self.platform);
                    let bootstrap = self.change(
                        "launchctl",
                        &["bootstrap".into(), domain.into(), path.into_os_string()],
                    )?;
                    // bootstrap fails when already loaded; kickstart remains
                    // the idempotent operation for the loaded job.
                    self.ensure_may_change()?;
                    let kick = self.runner.run(
                        OsStr::new("launchctl"),
                        &["kickstart".into(), target.into()],
                    )?;
                    if !kick.success {
                        if launchd_refused_bootstrap(&bootstrap)
                            && matches!(
                                self.background_item(),
                                BackgroundItemStatus::NotRegistered
                                    | BackgroundItemStatus::NotFound
                            )
                        {
                            return Ok(StartOutcome::ApprovalPending {
                                detail: Some(output_detail(&bootstrap)),
                            });
                        }
                        bail!(
                            "launchctl could not start Gents: {} (bootstrap: {})",
                            output_detail(&kick),
                            output_detail(&bootstrap)
                        );
                    }
                    Ok(StartOutcome::Started)
                })();
                let restore_result = if !enable_at_login && !was_enabled {
                    self.set_enabled_locked(false)
                } else {
                    Ok(())
                };
                match (start_result, restore_result) {
                    (Ok(outcome), Ok(())) => Ok(outcome),
                    (Err(start), Ok(())) => Err(start),
                    (Ok(StartOutcome::ApprovalPending { .. }), Err(restore)) => bail!(
                        "Gents failed to start: {BACKGROUND_APPROVAL_REQUIRED}; restoring disabled-at-login state also failed, so enablement is uncertain: {restore:#}"
                    ),
                    (Ok(StartOutcome::Started), Err(restore)) => Err(restore).context(
                        "Gents started, but restoring disabled-at-login state failed; enablement is uncertain",
                    ),
                    (Err(start), Err(restore)) => bail!(
                        "Gents failed to start: {start:#}; restoring disabled-at-login state also failed, so enablement is uncertain: {restore:#}"
                    ),
                }
            }
            NativeServicePlatform::Linux => {
                self.run_checked("systemctl", &["--user".into(), "daemon-reload".into()])?;
                // A unit that hit its start limit refuses `start` until its
                // failed state is cleared. A unit that is not failed ignores this.
                self.change(
                    "systemctl",
                    &["--user".into(), "reset-failed".into(), SYSTEMD_UNIT.into()],
                )?;
                self.change_checked(
                    "systemctl",
                    &["--user".into(), "start".into(), SYSTEMD_UNIT.into()],
                )?;
                Ok(StartOutcome::Started)
            }
        }
    }

    pub fn stop(&self, disable_at_login: bool) -> Result<()> {
        if self.platform == NativeServicePlatform::Linux
            && !self.config.service_config_dir.try_exists()?
        {
            return Ok(());
        }
        let _lock = self.lock_linux_definition()?;
        self.stop_locked(disable_at_login)
    }

    fn stop_locked(&self, disable_at_login: bool) -> Result<()> {
        if self.config.definition_path(self.platform).is_file() {
            self.require_installed()?;
        } else if self.platform != NativeServicePlatform::Macos {
            return Ok(());
        }
        match self.platform {
            NativeServicePlatform::Macos => {
                let target = format!("gui/{}/{}", self.current_uid()?, SERVICE_LABEL);
                let loaded =
                    self.run_allow_failure("launchctl", &["print".into(), target.clone().into()])?;
                ensure_launchd_result(&loaded, LaunchdOperation::Inspect)?;
                if loaded.success {
                    let booted_out =
                        self.change("launchctl", &["bootout".into(), target.clone().into()])?;
                    ensure_launchd_result(&booted_out, LaunchdOperation::Stop)?;
                    self.wait_unloaded_or_inactive()?;
                }
            }
            NativeServicePlatform::Linux => {
                self.change_checked(
                    "systemctl",
                    &["--user".into(), "stop".into(), SYSTEMD_UNIT.into()],
                )?;
                self.wait_unloaded_or_inactive()?;
                // A unit that ends `failed` because of this stop was stopped
                // on purpose; clear it so status does not report a crash.
                self.change(
                    "systemctl",
                    &["--user".into(), "reset-failed".into(), SYSTEMD_UNIT.into()],
                )?;
            }
        }
        if disable_at_login && self.config.definition_path(self.platform).exists() {
            self.set_enabled_locked(false)?;
        }
        Ok(())
    }

    pub fn restart(&self) -> Result<()> {
        let enabled = self.status()?.enabled;
        self.stop(false)?;
        self.start(enabled)
    }

    pub fn set_enabled(&self, enabled: bool) -> Result<()> {
        let _lock = self.lock_linux_definition()?;
        self.set_enabled_locked(enabled)
    }

    fn set_enabled_locked(&self, enabled: bool) -> Result<()> {
        self.require_installed()?;
        match self.platform {
            NativeServicePlatform::Macos => self.set_macos_enabled(enabled),
            NativeServicePlatform::Linux => {
                let verb = if enabled { "enable" } else { "disable" };
                self.change_checked(
                    "systemctl",
                    &["--user".into(), verb.into(), SYSTEMD_UNIT.into()],
                )
            }
        }
    }

    /// `ServiceLifecycle.statusReport`: answered for every definition; another
    /// home's definition reports this home's service as absent and leaves the
    /// label's job unread.
    pub fn status(&self) -> Result<NativeServiceStatus> {
        let definition = self.status_definition()?;
        let installed = definition == StatusDefinition::Here;
        if !installed {
            let (job_loaded, running) = match (definition, self.platform) {
                (StatusDefinition::Absent, NativeServicePlatform::Macos) => {
                    let target = format!("gui/{}/{}", self.current_uid()?, SERVICE_LABEL);
                    let print =
                        self.run_allow_failure("launchctl", &["print".into(), target.into()])?;
                    ensure_launchd_result(&print, LaunchdOperation::Inspect)?;
                    (
                        print.success,
                        print.success && launchd_is_running(&print.stdout),
                    )
                }
                _ => (false, false),
            };
            return Ok(NativeServiceStatus {
                installed: false,
                running,
                job_loaded,
                enabled: false,
                requires_approval: false,
                background_item: BackgroundItemStatus::Unavailable,
                failed: false,
                detail: None,
            });
        }
        match self.platform {
            NativeServicePlatform::Macos => {
                let target = format!("gui/{}/{}", self.current_uid()?, SERVICE_LABEL);
                let print =
                    self.run_allow_failure("launchctl", &["print".into(), target.clone().into()])?;
                ensure_launchd_result(&print, LaunchdOperation::Inspect)?;
                let disabled = self.run_allow_failure(
                    "launchctl",
                    &[
                        "print-disabled".into(),
                        format!("gui/{}", self.current_uid()?).into(),
                    ],
                )?;
                if !disabled.success {
                    bail!(
                        "launchctl could not determine whether Gents is enabled: {}",
                        output_detail(&disabled)
                    );
                }
                let explicitly_disabled = launchd_is_disabled(&disabled.stdout)?;
                let background_item = self.background_item();
                Ok(NativeServiceStatus {
                    installed,
                    running: print.success && launchd_is_running(&print.stdout),
                    job_loaded: print.success,
                    enabled: !explicitly_disabled,
                    requires_approval: background_item == BackgroundItemStatus::RequiresApproval,
                    background_item,
                    failed: false,
                    detail: Some(output_detail(&print)),
                })
            }
            NativeServicePlatform::Linux => {
                let active = self.run_allow_failure(
                    "systemctl",
                    &["--user".into(), "is-active".into(), SYSTEMD_UNIT.into()],
                )?;
                let enabled = self.run_allow_failure(
                    "systemctl",
                    &["--user".into(), "is-enabled".into(), SYSTEMD_UNIT.into()],
                )?;
                if !matches!(
                    active.stdout.as_str(),
                    "active"
                        | "inactive"
                        | "failed"
                        | "unknown"
                        | "activating"
                        | "deactivating"
                        | "reloading"
                ) {
                    bail!(
                        "systemctl could not determine whether Gents is running: {}",
                        output_detail(&active)
                    );
                }
                if !enabled.success
                    && !matches!(
                        enabled.stdout.as_str(),
                        "disabled"
                            | "masked"
                            | "masked-runtime"
                            | "static"
                            | "indirect"
                            | "generated"
                    )
                {
                    bail!(
                        "systemctl could not determine whether Gents is enabled: {}",
                        output_detail(&enabled)
                    );
                }
                Ok(NativeServiceStatus {
                    installed,
                    running: active.success && active.stdout == "active",
                    job_loaded: matches!(
                        active.stdout.as_str(),
                        "active" | "activating" | "deactivating" | "reloading"
                    ),
                    enabled: systemd_status::is_enabled(enabled.success, &enabled.stdout),
                    requires_approval: false,
                    background_item: BackgroundItemStatus::Unavailable,
                    failed: active.stdout == "failed",
                    detail: Some(output_detail(&active)),
                })
            }
        }
    }

    /// The exit of this home's job; another home's job exits are not this home's.
    pub fn last_exit(&self) -> Result<Option<ServiceExit>> {
        if self.status_definition()? != StatusDefinition::Here {
            return Ok(None);
        }
        match self.platform {
            NativeServicePlatform::Macos => {
                let target = format!("gui/{}/{}", self.current_uid()?, SERVICE_LABEL);
                let print =
                    self.run_allow_failure("launchctl", &["print".into(), target.into()])?;
                ensure_launchd_result(&print, LaunchdOperation::Inspect)?;
                Ok(print
                    .success
                    .then(|| launchd_exit_failure(&print.stdout))
                    .flatten())
            }
            NativeServicePlatform::Linux => {
                let show = self.run_allow_failure(
                    "systemctl",
                    &[
                        "--user".into(),
                        "show".into(),
                        "--property=ActiveState,SubState,Result,ExecMainStatus,NRestarts".into(),
                        SYSTEMD_UNIT.into(),
                    ],
                )?;
                if !show.success {
                    bail!(
                        "systemctl could not report why Gents stopped: {}",
                        output_detail(&show)
                    );
                }
                Ok(systemd_exit_failure(&show.stdout))
            }
        }
    }

    pub fn installed_executable_matches(&self, executable: &Path) -> Result<bool> {
        let path = self.config.definition_path(self.platform);
        if !path.is_file() {
            return Ok(self.config.executable == executable);
        }
        let definition = fs::read(&path)
            .with_context(|| format!("reading native service definition {}", path.display()))?;
        self.ensure_owned_definition(&definition)?;
        let text =
            std::str::from_utf8(&definition).context("native service definition is not UTF-8")?;
        let installed = match self.platform {
            NativeServicePlatform::Macos => launchd_executable(text)?,
            NativeServicePlatform::Linux => systemd_executable(text)?,
        };
        Ok(Path::new(&installed) == executable)
    }

    pub fn installed_executable_differs(&self) -> Result<bool> {
        Ok(!self.installed_executable_matches(&self.config.executable)?)
    }

    pub fn uninstall(&self) -> Result<()> {
        let path = self.config.definition_path(self.platform);
        if !path.exists() {
            return Ok(());
        }
        let _lock = self.lock_linux_definition()?;
        if !path.try_exists()? {
            return Ok(());
        }
        self.stop_locked(true)?;
        if path.exists() {
            fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
        }
        if self.platform == NativeServicePlatform::Linux {
            self.run_checked("systemctl", &["--user".into(), "daemon-reload".into()])?;
        }
        Ok(())
    }

    /// Neither launchd nor systemd creates a missing log directory; systemd
    /// fails the unit instead. The log can hold paths and error details, so
    /// only the user can read it.
    fn prepare_stderr_log(&self) -> Result<()> {
        let Some(path) = self.config.stderr_path.as_deref() else {
            return Ok(());
        };
        let directory = path.parent().context("service log path has no parent")?;
        fs::create_dir_all(directory)
            .with_context(|| format!("creating service log directory {}", directory.display()))?;
        let file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .with_context(|| format!("creating service log {}", path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(directory, fs::Permissions::from_mode(0o700)).with_context(
                || format!("restricting service log directory {}", directory.display()),
            )?;
            file.set_permissions(fs::Permissions::from_mode(0o600))
                .with_context(|| format!("restricting service log {}", path.display()))?;
        }
        #[cfg(not(unix))]
        drop(file);
        Ok(())
    }

    fn not_installed(&self) -> anyhow::Error {
        anyhow::anyhow!(
            "native service is not installed at {}; run `gents runtime service install` first",
            self.definition_path().display()
        )
    }

    fn require_installed(&self) -> Result<()> {
        let path = self.definition_path();
        if !path.is_file() {
            return Err(self.not_installed());
        }
        let installed = fs::read(&path)
            .with_context(|| format!("reading native service definition {}", path.display()))?;
        self.ensure_owned_definition(&installed)?;
        Ok(())
    }

    /// `ServiceLifecycle.StatusDefinition` of the definition under this `HOME`.
    fn status_definition(&self) -> Result<StatusDefinition> {
        if !self.definition_path().is_file() {
            return Ok(StatusDefinition::Absent);
        }
        Ok(match self.another_homes_service()? {
            None => StatusDefinition::Here,
            Some(_) => StatusDefinition::Another,
        })
    }

    /// The refusal to change a definition serving another home, if it does.
    fn another_homes_definition(&self, definition: &[u8]) -> Result<Option<AnotherHomesService>> {
        let serving = installed_home(self.platform, definition)?;
        if normalize_absolute(&serving)? == normalize_absolute(&self.config.home)? {
            return Ok(None);
        }
        Ok(Some(AnotherHomesService {
            label: SERVICE_LABEL,
            home: self.config.home.display().to_string(),
            serving: Some(serving),
            definition: Some(self.definition_path()),
        }))
    }

    fn ensure_owned_definition(&self, definition: &[u8]) -> Result<()> {
        match self.another_homes_definition(definition)? {
            None => Ok(()),
            Some(refusal) => Err(refusal.into()),
        }
    }

    /// The refusal a definition serving another home answers a change with,
    /// for a client that names it instead of reporting this home's service.
    pub fn another_homes_service(&self) -> Result<Option<AnotherHomesService>> {
        let path = self.definition_path();
        if !path.is_file() {
            return Ok(None);
        }
        let installed = fs::read(&path)
            .with_context(|| format!("reading native service definition {}", path.display()))?;
        self.another_homes_definition(&installed)
    }

    /// Confirm the service-manager transition: launchd no longer has the job
    /// label loaded, or systemd reports the unit inactive. This does not claim
    /// an independent observation of the former child PID.
    fn wait_unloaded_or_inactive(&self) -> Result<()> {
        /// First gap after the stop command, so a job that is already gone is
        /// confirmed by the probe before it.
        const FIRST_DELAY: Duration = Duration::from_millis(50);
        /// Cap the gap so a long shutdown costs about a probe a second.
        const MAX_DELAY: Duration = Duration::from_secs(1);

        // The uid cannot change during a stop, and a probe a second must not
        // also spawn `id`.
        let target = match self.platform {
            NativeServicePlatform::Macos => {
                Some(format!("gui/{}/{}", self.current_uid()?, SERVICE_LABEL))
            }
            NativeServicePlatform::Linux => None,
        };
        let mut waited = Duration::ZERO;
        let mut delay = FIRST_DELAY;
        loop {
            if self.job_left_the_supervisor(target.as_deref())? {
                return Ok(());
            }
            if waited >= STOP_TIMEOUT {
                bail!(
                    "native supervisor did not confirm within {} seconds that the Gents job unloaded or became inactive",
                    STOP_TIMEOUT.as_secs()
                );
            }
            waited += self.runner.elapse(delay.min(STOP_TIMEOUT - waited));
            delay = (delay * 2).min(MAX_DELAY);
        }
    }

    /// One probe of the stop: `true` once launchd no longer has the job or
    /// systemd no longer runs the unit.
    fn job_left_the_supervisor(&self, target: Option<&str>) -> Result<bool> {
        match self.platform {
            NativeServicePlatform::Macos => {
                let target = target.context("launchd probe without a resolved job target")?;
                let output =
                    self.run_allow_failure("launchctl", &["print".into(), target.into()])?;
                ensure_launchd_result(&output, LaunchdOperation::Inspect)?;
                Ok(!output.success)
            }
            NativeServicePlatform::Linux => {
                let output = self.run_allow_failure(
                    "systemctl",
                    &["--user".into(), "is-active".into(), SYSTEMD_UNIT.into()],
                )?;
                match output.stdout.as_str() {
                    "inactive" | "failed" | "unknown" => Ok(true),
                    "active" | "activating" | "deactivating" | "reloading" => Ok(false),
                    _ => bail!(
                        "systemctl could not confirm that the Gents unit became inactive: {}",
                        output_detail(&output)
                    ),
                }
            }
        }
    }

    fn run_checked(&self, program: &str, args: &[OsString]) -> Result<()> {
        let output = self.runner.run(OsStr::new(program), args)?;
        if !output.success {
            bail!("{program} failed: {}", output_detail(&output));
        }
        Ok(())
    }

    fn current_uid(&self) -> Result<u32> {
        let output = self.runner.run(OsStr::new("/usr/bin/id"), &["-u".into()])?;
        if !output.success {
            bail!(
                "could not resolve current user id: {}",
                output_detail(&output)
            );
        }
        output
            .stdout
            .trim()
            .parse()
            .context("parsing current user id")
    }

    fn background_item(&self) -> BackgroundItemStatus {
        self.runner
            .background_item_status(&self.config.definition_path(self.platform))
    }

    fn set_macos_enabled(&self, enabled: bool) -> Result<()> {
        let target = format!("gui/{}/{}", self.current_uid()?, SERVICE_LABEL);
        let verb = if enabled { "enable" } else { "disable" };
        self.change_checked("launchctl", &[verb.into(), target.into()])
    }

    fn run_allow_failure(&self, program: &str, args: &[OsString]) -> Result<CommandOutput> {
        self.runner.run(OsStr::new(program), args).with_context(|| {
            if self.platform == NativeServicePlatform::Linux {
                "systemd user services are unavailable; a user systemd session is required (Gents does not change linger or root settings)"
            } else {
                "launchd user services are unavailable"
            }
        })
    }
}

/// A managed update re-serializes a LaunchAgent through `plist`, so its bytes
/// differ from the template render while its properties are the same; launchd
/// reads the properties.
fn definition_matches(
    platform: NativeServicePlatform,
    installed: &[u8],
    rendered: &str,
) -> Result<bool> {
    Ok(match platform {
        NativeServicePlatform::Macos => {
            plist::Value::from_reader_xml(installed)?
                == plist::Value::from_reader_xml(rendered.as_bytes())?
        }
        NativeServicePlatform::Linux => installed == rendered.as_bytes(),
    })
}

pub(crate) fn render(
    platform: NativeServicePlatform,
    config: &NativeServiceConfig,
) -> Result<String> {
    match platform {
        NativeServicePlatform::Macos => render_launchd(config),
        NativeServicePlatform::Linux => render_systemd(config),
    }
}

fn validate_installable(config: &NativeServiceConfig) -> Result<()> {
    validate_config(config)?;
    ensure_durable_service_executable(
        &config.executable,
        std::env::var_os("APPDIR").as_deref().map(Path::new),
        std::env::var_os("APPIMAGE").as_deref().map(Path::new),
    )
}

fn validate_config(config: &NativeServiceConfig) -> Result<()> {
    if !config.executable.is_absolute() {
        bail!("native service executable must be an absolute path");
    }
    if !config.home.is_absolute() {
        bail!("Gents service home must be an absolute path");
    }
    if !config.home.is_dir() {
        bail!(
            "Gents service home does not exist at {}",
            config.home.display()
        );
    }
    if !config.executable.is_file() {
        bail!(
            "Gents executable does not exist at {}",
            config.executable.display()
        );
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        if fs::metadata(&config.executable)?.permissions().mode() & 0o111 == 0 {
            bail!(
                "Gents executable is not executable at {}",
                config.executable.display()
            );
        }
    }
    Ok(())
}

fn normalize_absolute(path: &Path) -> Result<PathBuf> {
    if !path.is_absolute() {
        bail!("native service paths must be absolute");
    }
    let mut existing = path;
    let mut missing = Vec::new();
    while !existing.exists() {
        let name = existing
            .file_name()
            .context("absolute path has no existing ancestor")?;
        missing.push(name.to_owned());
        existing = existing
            .parent()
            .context("absolute path has no existing ancestor")?;
    }
    let mut normalized = fs::canonicalize(existing)
        .with_context(|| format!("canonicalizing path ancestor {}", existing.display()))?;
    for component in missing.into_iter().rev() {
        if component == OsStr::new(".") || component == OsStr::new("..") {
            bail!("native service path contains unresolved traversal");
        }
        normalized.push(component);
    }
    Ok(normalized)
}

pub fn atomic_write(path: &Path, contents: &[u8]) -> Result<()> {
    atomic_write_with_mode(path, contents, None)?;
    Ok(())
}

pub fn atomic_write_with_mode(
    path: &Path,
    contents: &[u8],
    mode: Option<u32>,
) -> std::io::Result<()> {
    let (Some(parent), Some(file_name)) = (path.parent(), path.file_name()) else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "path has no parent directory or file name",
        ));
    };
    let mut prefix = file_name.to_os_string();
    prefix.push(".incoming.");
    let mut temporary = tempfile::Builder::new()
        .prefix(&prefix)
        .tempfile_in(parent)?;
    use std::io::Write as _;
    temporary.write_all(contents)?;
    #[cfg(unix)]
    if let Some(mode) = mode {
        use std::os::unix::fs::PermissionsExt as _;
        temporary
            .as_file()
            .set_permissions(std::fs::Permissions::from_mode(mode))?;
    }
    #[cfg(not(unix))]
    let _ = mode;
    temporary.as_file().sync_all()?;
    temporary.persist(path).map_err(|error| error.error)?;
    #[cfg(unix)]
    if let Ok(dir) = std::fs::File::open(parent) {
        let _ = dir.sync_all();
    }
    Ok(())
}

/// The desktop depends on timely responses from this local runtime. Apple's
/// Adaptive classification follows XPC activity, while the desktop bridge uses
/// loopback HTTP, so it cannot reflect active requests; keep this service in
/// the Interactive class intended for jobs whose responsiveness is user-facing.
/// A successful child exit is not an operator Stop. Supervision ends when the
/// job is unloaded; repeated exits remain subject to launchd's restart throttle.
fn render_launchd(config: &NativeServiceConfig) -> Result<String> {
    let executable = xml_path(&config.executable, "executable")?;
    let home = xml_path(&config.home, "home")?;
    let registry = gents_store::local::home::recorded_registry(&config.home)
        .map(|url| -> Result<String> {
            Ok(format!(
                "<string>{REGISTRY_FLAG}</string><string>{}</string>",
                xml_escape(&url)?
            ))
        })
        .transpose()?
        .unwrap_or_default();
    let search_path = config
        .search_path
        .as_ref()
        .map(|value| -> Result<String> {
            let value = value.to_str().context("PATH is not valid UTF-8")?;
            Ok(format!(
                "<key>PATH</key><string>{}</string>",
                xml_escape(value)?
            ))
        })
        .transpose()?
        .unwrap_or_default();
    // launchd starts a LaunchAgent with the account's own HOME, not the one
    // the installing process ran with; the runtime resolves HOME-relative
    // state (the CLI client key, the remembered home) from it, so it must be
    // the installer's.
    let user_home = xml_path(&config.user_home, "user home")?;
    let store_memory = if config.associated_bundle_id.is_some() {
        format!("<key>{STORE_MEMORY_ENV}</key><string>{DESKTOP_STORE_MEMORY}</string>")
    } else {
        String::new()
    };
    let environment = format!(
        "\n  <key>EnvironmentVariables</key>\n  <dict><key>HOME</key><string>{user_home}</string>{search_path}{store_memory}</dict>"
    );
    let stderr = config
        .stderr_path
        .as_deref()
        .map(|path| -> Result<String> {
            Ok(format!(
                "\n  <key>StandardErrorPath</key><string>{}</string>",
                xml_path(path, "stderr log")?
            ))
        })
        .transpose()?
        .unwrap_or_default();
    let associated_bundle = config
        .associated_bundle_id
        .as_deref()
        .map(|bundle_id| -> Result<String> {
            Ok(format!(
                "\n  <key>AssociatedBundleIdentifiers</key><array><string>{}</string></array>",
                xml_escape(bundle_id)?
            ))
        })
        .transpose()?
        .unwrap_or_default();
    Ok(format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>Label</key><string>{SERVICE_LABEL}</string>
  <key>ProgramArguments</key><array>
    <string>{executable}</string><string>server</string><string>--home</string><string>{home}</string>{registry}<string>{SYSTEM_LOG_FLAG}</string>
  </array>{environment}{associated_bundle}{stderr}
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>ThrottleInterval</key><integer>10</integer>
  <key>ProcessType</key><string>Interactive</string>
</dict></plist>
"#
    ))
}

fn render_systemd(config: &NativeServiceConfig) -> Result<String> {
    let executable = systemd_arg(
        config
            .executable
            .to_str()
            .context("executable path is not valid UTF-8")?,
    )?;
    let home = systemd_arg(
        config
            .home
            .to_str()
            .context("home path is not valid UTF-8")?,
    )?;
    // systemd applies EnvironmentFile and UnsetEnvironment after Environment.
    // Set the installer-owned values in the executed process environment so
    // preserved operator directives cannot replace or remove them.
    let mut command = vec![systemd_arg("/usr/bin/env")?, "--".to_owned()];
    if let Some(path) = &config.search_path {
        command.push(systemd_arg(&format!("PATH={}", path.to_string_lossy()))?);
    }
    command.push(executable);
    command.push(systemd_arg("server")?);
    command.push(systemd_arg("--home")?);
    command.push(home);
    if let Some(registry) = gents_store::local::home::recorded_registry(&config.home) {
        command.push(systemd_arg(REGISTRY_FLAG)?);
        command.push(systemd_arg(&registry)?);
    }
    command.push(systemd_arg(SYSTEM_LOG_FLAG)?);
    let stderr = config
        .stderr_path
        .as_deref()
        .map(systemd_append_target)
        .transpose()?
        .unwrap_or_else(|| "journal".to_string());
    Ok(format!(
        "[Unit]\nDescription=Gents node runtime\nStartLimitIntervalSec=60\nStartLimitBurst=5\n\n[Service]\nType=simple\nExecStart={}\nStandardOutput=journal\nStandardError={stderr}\nRestart=always\nRestartPreventExitStatus={EXEC_FAILURE_EXIT_CODE} {INEXECUTABLE_PROGRAM_EXIT_CODE} {MISSING_PROGRAM_EXIT_CODE} {INCOMPATIBLE_STORE_EXIT_CODE} {INSECURE_KEY_EXIT_CODE} {FOREIGN_STORE_EXIT_CODE} {HOME_GONE_EXIT_CODE} {STORE_KEY_UNAVAILABLE_EXIT_CODE} {MISSING_STORE_KEY_EXIT_CODE} {UNREGISTERED_STORE_CRDT_EXIT_CODE}\nRestartSec=2\n\n[Install]\nWantedBy=default.target\n",
        command.join(" ")
    ))
}

/// `append:` takes the rest of the line as the path after specifier expansion.
fn systemd_append_target(path: &Path) -> Result<String> {
    let path = path
        .to_str()
        .context("stderr log path is not valid UTF-8")?;
    if path
        .chars()
        .any(|ch| ch == '\n' || ch == '\r' || ch == '\0')
    {
        bail!("stderr log path contains an unsupported control character");
    }
    Ok(format!("append:{}", path.replace('%', "%%")))
}

fn xml_path(path: &Path, name: &str) -> Result<String> {
    let value = path
        .to_str()
        .with_context(|| format!("{name} path is not valid UTF-8"))?;
    xml_escape(value)
}

fn xml_escape(value: &str) -> Result<String> {
    if value
        .chars()
        .any(|ch| matches!(ch, '\u{0}'..='\u{8}' | '\u{b}' | '\u{c}' | '\u{e}'..='\u{1f}'))
    {
        bail!("value contains a character forbidden by XML 1.0");
    }
    Ok(value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;"))
}

fn systemd_arg(value: &str) -> Result<String> {
    systemd_quote(value, true)
}

fn systemd_quote(value: &str, escape_dollar: bool) -> Result<String> {
    if value
        .chars()
        .any(|ch| ch == '\n' || ch == '\r' || ch == '\0')
    {
        bail!("service argument contains an unsupported control character");
    }
    let value = value
        .replace('%', "%%")
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    let value = if escape_dollar {
        value.replace('$', "$$")
    } else {
        value
    };
    Ok(format!("\"{value}\""))
}

fn systemd_environment(name: &str, value: &str) -> Result<String> {
    systemd_quote(&format!("{name}={value}"), false)
}

fn installed_home(platform: NativeServicePlatform, definition: &[u8]) -> Result<PathBuf> {
    let text = std::str::from_utf8(definition).context("native service definition is not UTF-8")?;
    let home = match platform {
        NativeServicePlatform::Macos => launchd_home(text)?,
        NativeServicePlatform::Linux => systemd_home(text)?,
    };
    Ok(PathBuf::from(home))
}

const INVALID_LAUNCHD_INVOCATION: &str =
    "launchd definition is not a Gents foreground server invocation";

pub(super) struct LaunchdInvocation {
    pub(super) arguments: Vec<String>,
    pub(super) executable: String,
    pub(super) home: String,
}

fn launchd_home(plist: &str) -> Result<String> {
    parse_launchd_invocation(plist).map(|invocation| invocation.home)
}

fn launchd_executable(plist: &str) -> Result<String> {
    parse_launchd_invocation(plist).map(|invocation| invocation.executable)
}

#[cfg(test)]
fn launchd_arguments(plist: &str) -> Result<Vec<String>> {
    parse_launchd_invocation(plist).map(|invocation| invocation.arguments)
}

fn is_valid_long_flag_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    matches!(
        (bytes.first(), bytes.last()),
        (Some(first), Some(last))
            if first.is_ascii_alphanumeric() && last.is_ascii_alphanumeric()
    ) && bytes
        .iter()
        .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'-')
        && !name.contains("--")
}

fn is_boolean_server_flag(name: &str) -> bool {
    matches!(
        name,
        "system-log"
            | "no-keychain-prompts"
            | "report-database-time"
            | "enable-lsp"
            | "enable-mcp"
            | "apply-prune"
    )
}

fn validate_known_server_flag_value(name: &str, value: &str) -> Result<()> {
    let invalid = match name {
        "tool-ceiling" => !matches!(value, "meta-only" | "readonly" | "readwrite"),
        "bash-mode" => !matches!(value, "off" | "workspace-write" | "unrestricted"),
        "p2p-transport" => crate::args::P2pTransportArg::parse_strict(value).is_err(),
        _ => false,
    };
    if invalid {
        bail!("{INVALID_LAUNCHD_INVOCATION}");
    }
    Ok(())
}

pub(super) fn parse_launchd_program_arguments(values: &[&str]) -> Result<LaunchdInvocation> {
    let Some(executable) = values.first().copied().filter(|path| !path.is_empty()) else {
        bail!("{INVALID_LAUNCHD_INVOCATION}");
    };
    let flags = match values.get(1..) {
        Some(["server", rest @ ..]) => rest,
        Some(["runtime", "server", rest @ ..]) => rest,
        _ => bail!("{INVALID_LAUNCHD_INVOCATION}"),
    };
    let mut home: Option<&str> = None;
    let mut index = 0usize;
    while index < flags.len() {
        let token = flags[index];
        let Some(flag_body) = token.strip_prefix("--") else {
            bail!("{INVALID_LAUNCHD_INVOCATION}");
        };
        if let Some((name, value)) = flag_body.split_once('=') {
            if !is_valid_long_flag_name(name) || is_boolean_server_flag(name) {
                bail!("{INVALID_LAUNCHD_INVOCATION}");
            }
            if name == "home" {
                if value.is_empty() || value.starts_with('-') || home.is_some() {
                    bail!("{INVALID_LAUNCHD_INVOCATION}");
                }
                home = Some(value);
            } else {
                validate_known_server_flag_value(name, value)?;
            }
            index += 1;
            continue;
        }
        if !is_valid_long_flag_name(flag_body) {
            bail!("{INVALID_LAUNCHD_INVOCATION}");
        }
        if flag_body == "home" {
            let Some(value) = flags.get(index + 1).copied() else {
                bail!("{INVALID_LAUNCHD_INVOCATION}");
            };
            if value.is_empty() || value.starts_with('-') || home.is_some() {
                bail!("{INVALID_LAUNCHD_INVOCATION}");
            }
            home = Some(value);
            index += 2;
            continue;
        }
        if is_boolean_server_flag(flag_body) {
            index += 1;
            continue;
        }
        index += 1;
        if let Some(next) = flags.get(index).copied() {
            if !next.starts_with("--") {
                validate_known_server_flag_value(flag_body, next)?;
                index += 1;
            }
        }
    }
    let Some(home) = home else {
        bail!("{INVALID_LAUNCHD_INVOCATION}");
    };
    Ok(LaunchdInvocation {
        arguments: values.iter().copied().map(str::to_owned).collect(),
        executable: executable.to_owned(),
        home: home.to_owned(),
    })
}

fn parse_launchd_invocation(plist: &str) -> Result<LaunchdInvocation> {
    let value = plist::Value::from_reader_xml(std::io::Cursor::new(plist.as_bytes()))
        .context("parsing launchd property list")?;
    let dictionary = value
        .as_dictionary()
        .context("launchd definition root is not a dictionary")?;
    if dictionary.get("Label").and_then(plist::Value::as_string) != Some(SERVICE_LABEL) {
        bail!("launchd definition does not have the Gents service label");
    }
    let arguments = dictionary
        .get("ProgramArguments")
        .and_then(plist::Value::as_array)
        .context("launchd definition has no ProgramArguments array")?;
    let values = arguments
        .iter()
        .map(|value| {
            value
                .as_string()
                .context("launchd argument is not a string")
        })
        .collect::<Result<Vec<_>>>()?;
    parse_launchd_program_arguments(&values)
}

fn preserve_launchd_arguments(
    rendered: String,
    previous: Option<&[u8]>,
    target_executable: &Path,
    target_home: &Path,
) -> Result<String> {
    let Some(previous) = previous else {
        return Ok(rendered);
    };
    let text = std::str::from_utf8(previous).context("native service definition is not UTF-8")?;
    let mut args = parse_launchd_invocation(text)?.arguments;
    let executable = target_executable
        .to_str()
        .context("executable path is not valid UTF-8")?
        .to_owned();
    let home = target_home
        .to_str()
        .context("home path is not valid UTF-8")?
        .to_owned();
    args[0] = executable;
    let mut index = 1usize;
    while index < args.len() {
        if args[index] == "--home" {
            if let Some(slot) = args.get_mut(index + 1) {
                *slot = home.clone();
            }
            break;
        }
        if args[index].starts_with("--home=") {
            args[index] = format!("--home={home}");
            break;
        }
        index += 1;
    }
    if !args.iter().any(|arg| arg == SYSTEM_LOG_FLAG) {
        args.push(SYSTEM_LOG_FLAG.to_owned());
    }
    if parse_launchd_invocation(&rendered)?.arguments == args {
        return Ok(rendered);
    }
    let mut value = plist::Value::from_reader_xml(std::io::Cursor::new(rendered.as_bytes()))
        .context("parsing rendered launchd property list")?;
    let dictionary = value
        .as_dictionary_mut()
        .context("rendered launchd definition root is not a dictionary")?;
    dictionary.insert(
        "ProgramArguments".to_owned(),
        plist::Value::Array(args.into_iter().map(plist::Value::String).collect()),
    );
    let mut out = Vec::new();
    value.to_writer_xml(&mut out)?;
    String::from_utf8(out).context("encoding launchd property list as UTF-8")
}

/// The installed definition's own settings, so a refresh by another installer
/// keeps its executable, PATH, user home and bundle association.
fn installed_config(
    platform: NativeServicePlatform,
    config: &NativeServiceConfig,
    definition: &[u8],
) -> Result<NativeServiceConfig> {
    let text = std::str::from_utf8(definition).context("native service definition is not UTF-8")?;
    let mut installed = config.clone();
    match platform {
        NativeServicePlatform::Macos => {
            let value = plist::Value::from_reader_xml(std::io::Cursor::new(text.as_bytes()))
                .context("parsing launchd property list")?;
            let invocation = parse_launchd_invocation(text)?;
            installed.executable = PathBuf::from(invocation.executable);
            installed.home = PathBuf::from(invocation.home);
            let dictionary = value
                .as_dictionary()
                .context("launchd definition root is not a dictionary")?;
            let environment = dictionary
                .get("EnvironmentVariables")
                .and_then(plist::Value::as_dictionary);
            let variable = |name| {
                environment
                    .and_then(|environment| environment.get(name))
                    .and_then(plist::Value::as_string)
            };
            installed.search_path = variable("PATH").map(OsString::from);
            if let Some(user_home) = variable("HOME") {
                installed.user_home = PathBuf::from(user_home);
            }
            installed.associated_bundle_id = dictionary
                .get("AssociatedBundleIdentifiers")
                .and_then(plist::Value::as_array)
                .and_then(|ids| ids.first())
                .and_then(plist::Value::as_string)
                .map(str::to_owned);
        }
        NativeServicePlatform::Linux => {
            installed.executable = PathBuf::from(systemd_executable(text)?);
            installed.home = PathBuf::from(systemd_home(text)?);
            installed.search_path = systemd_search_path(text)?.map(OsString::from);
        }
    }
    Ok(installed)
}

fn systemd_search_path(unit: &str) -> Result<Option<String>> {
    let Some(exec) = unit
        .lines()
        .find_map(|line| line.strip_prefix("ExecStart="))
    else {
        return Ok(None);
    };
    let Some(start) = exec.find("\"PATH=") else {
        return Ok(None);
    };
    let mut end = None;
    let mut escaped = false;
    for (offset, ch) in exec[start + 1..].char_indices() {
        match ch {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '"' => {
                end = Some(start + 1 + offset);
                break;
            }
            _ => {}
        }
    }
    let end = end.context("systemd PATH argument is not terminated")?;
    let argument = parse_systemd_quoted(&exec[start..=end])?;
    Ok(argument.strip_prefix("PATH=").map(str::to_owned))
}

fn systemd_home(unit: &str) -> Result<String> {
    let exec = unit
        .lines()
        .find_map(|line| line.strip_prefix("ExecStart="))
        .context("systemd definition has no ExecStart")?;
    let marker = " \"server\" \"--home\" ";
    let (_, rest) = exec
        .split_once(marker)
        .context("systemd definition is not a Gents foreground server invocation")?;
    let args = parse_systemd_server_args(rest)?;
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    if !matches!(
        refs.as_slice(),
        [_] | [_, SYSTEM_LOG_FLAG] | [_, REGISTRY_FLAG, _] | [_, REGISTRY_FLAG, _, SYSTEM_LOG_FLAG]
    ) {
        bail!("systemd definition is not a Gents foreground server invocation");
    }
    Ok(args
        .into_iter()
        .next()
        .expect("matched at least one argument"))
}

fn parse_systemd_server_args(rest: &str) -> Result<Vec<String>> {
    let mut args = Vec::new();
    let mut cursor = rest;
    loop {
        if !cursor.starts_with('"') {
            bail!("systemd home argument is not quoted");
        }
        let mut end = None;
        let mut escaped = false;
        for (offset, ch) in cursor[1..].char_indices() {
            match ch {
                _ if escaped => escaped = false,
                '\\' => escaped = true,
                '"' => {
                    end = Some(1 + offset);
                    break;
                }
                _ => {}
            }
        }
        let end = end.context("systemd argument is not terminated")?;
        args.push(parse_systemd_quoted(&cursor[..=end])?);
        let tail = &cursor[end + 1..];
        if tail.is_empty() {
            return Ok(args);
        }
        cursor = tail
            .strip_prefix(' ')
            .context("unexpected separator between systemd arguments")?;
    }
}

fn systemd_executable(unit: &str) -> Result<String> {
    let exec = unit
        .lines()
        .find_map(|line| line.strip_prefix("ExecStart="))
        .context("systemd definition has no ExecStart")?;
    let (prefix, _) = exec
        .split_once(" \"server\" \"--home\" ")
        .context("systemd definition is not a Gents foreground server invocation")?;
    match prefix.split_once(" -- ") {
        Some(("\"/usr/bin/env\"", _)) => {
            let start = prefix
                .rfind(" \"")
                .context("systemd environment wrapper has no executable argument")?;
            parse_systemd_quoted(&prefix[start + 1..])
        }
        _ => parse_systemd_quoted(prefix),
    }
}

fn parse_systemd_quoted(value: &str) -> Result<String> {
    let value = value
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
        .context("systemd home argument is not quoted")?;
    let mut decoded = String::new();
    let mut chars = value.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => match chars.next().context("trailing systemd escape")? {
                '\\' => decoded.push('\\'),
                '"' => decoded.push('"'),
                _ => bail!("unsupported escape in systemd home argument"),
            },
            '%' if chars.peek() == Some(&'%') => {
                chars.next();
                decoded.push('%');
            }
            '$' if chars.peek() == Some(&'$') => {
                chars.next();
                decoded.push('$');
            }
            '%' | '$' | '"' | '\n' | '\r' => {
                bail!("unescaped character in systemd home argument")
            }
            _ => decoded.push(ch),
        }
    }
    Ok(decoded)
}

fn output_detail(output: &CommandOutput) -> String {
    if !output.stderr.is_empty() {
        output.stderr.clone()
    } else if !output.stdout.is_empty() {
        output.stdout.clone()
    } else if output.success {
        "ok".into()
    } else {
        "command exited unsuccessfully".into()
    }
}

fn launchd_pid(output: &str) -> Option<u32> {
    output.lines().map(str::trim).find_map(|line| {
        line.strip_prefix("pid = ")
            .and_then(|pid| pid.parse::<u32>().ok())
            .filter(|pid| *pid > 0)
    })
}

fn launchd_is_running(output: &str) -> bool {
    let state_running = output
        .lines()
        .map(str::trim)
        .any(|line| line == "state = running");
    state_running && launchd_pid(output).is_some()
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ServiceExit {
    pub reason: String,
    pub restarts: u64,
    pub clean: bool,
    pub code: Option<i32>,
}

impl ServiceExit {
    pub fn refused_store(
        &self,
    ) -> Option<gents_protocol::operations::install_repair::IncompatibleStoreKind> {
        match self.code {
            Some(INCOMPATIBLE_STORE_EXIT_CODE) => Some(
                gents_protocol::operations::install_repair::IncompatibleStoreKind::UnknownLineage,
            ),
            Some(FOREIGN_STORE_EXIT_CODE) => Some(
                gents_protocol::operations::install_repair::IncompatibleStoreKind::ForeignVersion,
            ),
            Some(INSECURE_KEY_EXIT_CODE) => {
                Some(gents_protocol::operations::install_repair::IncompatibleStoreKind::InsecureKey)
            }
            Some(MISSING_STORE_KEY_EXIT_CODE) => Some(
                gents_protocol::operations::install_repair::IncompatibleStoreKind::MissingStoreKey,
            ),
            _ => None,
        }
    }

    pub fn refusal(&self) -> Option<ServiceRefusal> {
        if let Some(kind) = self.refused_store() {
            return Some(ServiceRefusal::Store(kind));
        }
        match self.code {
            Some(STORE_KEY_UNAVAILABLE_EXIT_CODE) => Some(ServiceRefusal::StoreKeyUnavailable),
            Some(UNREGISTERED_STORE_CRDT_EXIT_CODE) => Some(ServiceRefusal::UnregisteredStoredCrdt),
            Some(HOME_GONE_EXIT_CODE) => Some(ServiceRefusal::HomeGone),
            _ => None,
        }
    }
}

/// Why the server refused to run, read from its exit code alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceRefusal {
    Store(gents_protocol::operations::install_repair::IncompatibleStoreKind),
    /// The home's store holds a custom field CRDT type this program does not
    /// register: a refusal no restart of this program clears.
    UnregisteredStoredCrdt,
    StoreKeyUnavailable,
    HomeGone,
}

fn launchd_exit_failure(output: &str) -> Option<ServiceExit> {
    if launchd_is_running(output) {
        return None;
    }
    let field = |name: &str| {
        output
            .lines()
            .map(str::trim)
            .find_map(|line| line.strip_prefix(name))
            .map(str::trim)
    };
    let restarts = field("runs = ")
        .and_then(|runs| runs.parse::<u64>().ok())
        .unwrap_or_default()
        .saturating_sub(1);
    let (reason, clean, status) = if let Some(signal) = field("last terminating signal = ") {
        (format!("terminated by signal {signal}"), false, None)
    } else {
        let code = field("last exit code = ")?;
        if code.starts_with('(') {
            return None;
        }
        let status = code
            .split(':')
            .next()
            .and_then(|status| status.trim().parse::<i32>().ok());
        if status == Some(0) {
            ("exited normally".to_string(), true, status)
        } else {
            (format!("exited with code {code}"), false, status)
        }
    };
    Some(ServiceExit {
        reason,
        restarts,
        clean,
        code: status,
    })
}

fn systemd_exit_failure(output: &str) -> Option<ServiceExit> {
    let field = |name: &str| {
        output
            .lines()
            .find_map(|line| line.trim().strip_prefix(name)?.strip_prefix('='))
            .unwrap_or_default()
    };
    let (active, sub, result) = (field("ActiveState"), field("SubState"), field("Result"));
    if active == "active" && sub != "auto-restart" {
        return None;
    }
    if sub != "auto-restart" && (result.is_empty() || result == "success") {
        return None;
    }
    Some(ServiceExit {
        reason: format!("{result} (exit status {})", field("ExecMainStatus")),
        restarts: field("NRestarts").parse().unwrap_or_default(),
        clean: false,
        code: (result == "exit-code")
            .then(|| field("ExecMainStatus").parse().ok())
            .flatten(),
    })
}

/// launchd answers `bootstrap` of a background item that Background Task
/// Management withholds with error 5 (EIO). An already loaded job fails the
/// same way, so callers also require the job to be absent.
fn launchd_refused_bootstrap(output: &CommandOutput) -> bool {
    !output.success
        && [&output.stderr, &output.stdout]
            .iter()
            .any(|text| text.contains("Bootstrap failed: 5:"))
}

fn launchd_is_disabled(output: &str) -> Result<bool> {
    for line in output.lines() {
        let Some((label, value)) = line.split_once("=>") else {
            continue;
        };
        if label.trim().trim_matches('"') != SERVICE_LABEL {
            continue;
        }
        // launchctl uses enabled/disabled on current macOS; older versions
        // render the disabled override as a boolean. Absence means no override.
        return match value.trim() {
            "true" | "disabled" => Ok(true),
            "false" | "enabled" => Ok(false),
            value => bail!("launchctl returned an unknown Gents disabled override: {value}"),
        };
    }
    Ok(false)
}

enum LaunchdOperation {
    Stop,
    Inspect,
}

/// External premise: launchctl reports an accepted, pending boot-out with
/// EINPROGRESS text and an absent service with `Could not find service` text;
/// their exit statuses are also used for failures, so the output distinguishes
/// these two successful outcomes from a refusal.
fn ensure_launchd_result(output: &CommandOutput, operation: LaunchdOperation) -> Result<()> {
    let (accepted, failure) = match operation {
        LaunchdOperation::Stop => ("36: Operation now in progress", "launchctl failed"),
        LaunchdOperation::Inspect => (
            "Could not find service",
            "launchctl could not inspect Gents",
        ),
    };
    if output.success || output.stderr.contains(accepted) || output.stdout.contains(accepted) {
        Ok(())
    } else {
        bail!("{failure}: {}", output_detail(output))
    }
}
