use std::net::{TcpListener, UdpSocket};
#[cfg(unix)]
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::pin::Pin;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
#[cfg(unix)]
use std::task::{ready, Context, Poll};
use std::time::Duration;

use futures::future::BoxFuture;
use gents_store::database_timing::DatabaseTimingReport;
use gents_store::local::document_acp::DocumentAcp;
use gents_store::local::home::{write_init_config, StoredInitConfig, EVAL_DIR_NAME};
use gents_store::local::store_key::{home_key_file, StoreEncryption};
#[cfg(unix)]
use nuclei::io::unix::AsyncFd;
#[cfg(unix)]
use nuclei::io::{AsyncBufReadExt, AsyncRead, AsyncWriteExt, BufReader, Interest};
use nuclei::sync::{oneshot, watch};
use serde_json::Value;

use super::{ClusterError, NodeControl};
use crate::runner::embedded::home::RUNTIME_READY_TIMEOUT;

const MAX_SPAWN_ATTEMPTS: usize = 3;
const GRACEFUL_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(15);
const STDERR_TAIL_LIMIT: usize = 8192;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChildBashMode {
    Off,
    WorkspaceWrite,
    Unrestricted,
}

impl ChildBashMode {
    fn as_cli_arg(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::WorkspaceWrite => "workspace-write",
            Self::Unrestricted => "unrestricted",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContainerSpec {
    pub image_id: String,
    pub require_ux_preview: bool,
    pub relay_dir: PathBuf,
    pub relay_script: PathBuf,
    pub model_port: u16,
    pub cpus: String,
    pub memory: String,
    pub pids: u32,
    pub disk: String,
    pub run_name: String,
    pub slot_id: String,
}

impl ContainerSpec {
    fn launch_script(
        &self,
        bash_mode: ChildBashMode,
        p2p_flag: &str,
        container_port: u16,
    ) -> String {
        let mut preview_probe = String::new();
        let mut preview_args = String::new();
        if self.require_ux_preview {
            const ASSETS: &str = "/opt/gents/ux-preview";
            let probe = include_str!("../../../../../scripts/evals/container/preview-probe.sh");
            preview_probe = format!("(\nset -- {ASSETS}\n{probe}\n)\n");
            preview_args = format!(" --ux-preview-assets {ASSETS}");
        }
        format!(
            "{preview_probe}python3 -B /launcher/relay.py forward --port {model_port} --socket /relay/model.sock & \
             python3 -B /launcher/relay.py bridge --socket /control/g.sock --port {container_port} & \
             exec /opt/gents/bin/gents runtime server \
               --home /eval/home --key-path /eval/home/node.key --http-port {container_port} \
               --report-database-time --no-keychain-prompts --tool-ceiling readwrite --tool-root /workspace \
               --bash-mode {bash_mode} --store-memory eval {p2p_flag}{preview_args}",
            model_port = self.model_port,
            bash_mode = bash_mode.as_cli_arg(),
        )
    }
}

#[derive(Clone, Debug)]
pub struct ChildProcessConfig {
    pub binary: PathBuf,
    pub home_dir: PathBuf,
    pub workspace: PathBuf,
    pub node_did: String,
    pub bash_mode: ChildBashMode,
    pub denied_read_paths: Vec<PathBuf>,
    pub p2p_enabled: bool,
    pub ready_timeout: Duration,
    pub container: Option<ContainerSpec>,
    pub oauth_broker_file: Option<PathBuf>,
}

impl ChildProcessConfig {
    pub fn new(
        binary: PathBuf,
        home_dir: PathBuf,
        workspace: PathBuf,
        node_did: String,
        bash_mode: ChildBashMode,
    ) -> Self {
        Self {
            binary,
            home_dir,
            workspace,
            node_did,
            bash_mode,
            denied_read_paths: Vec::new(),
            p2p_enabled: false,
            ready_timeout: RUNTIME_READY_TIMEOUT,
            container: None,
            oauth_broker_file: None,
        }
    }
}

/// Bridges an `EmbeddedHome`-created directory (which keeps `node.key`,
/// `store.key`, and `store-custody.json`) so `gents runtime server --home`
/// opens the exact same encrypted store and DID identity while leaving the
/// retained layout readable by `EmbeddedHome::open_retained`.
pub fn prepare_home_for_server(
    home_dir: &Path,
    node_did: &str,
    workspace: &Path,
) -> Result<(), ClusterError> {
    prepare_home_for_server_with_mount_paths(home_dir, node_did, home_dir, workspace)
}

fn embedded_home_node_key(root: &Path) -> PathBuf {
    root.join("node.key")
}

/// Variant of [`prepare_home_for_server`] allowing the paths recorded inside
/// `init.json` to match container mount points (`/eval/home`, `/workspace`).
pub fn prepare_home_for_server_with_mount_paths(
    host_home_dir: &Path,
    node_did: &str,
    runtime_home_dir: &Path,
    runtime_workspace: &Path,
) -> Result<(), ClusterError> {
    let store_key_src = host_home_dir.join("store.key");
    let store_custody_path = host_home_dir.join("store-custody.json");
    let custody_bytes = std::fs::read(&store_custody_path)?;
    let encryption: StoreEncryption =
        serde_json::from_slice(&custody_bytes).map_err(|error| ClusterError::Control {
            node_did: node_did.to_owned(),
            detail: format!("decoding store-custody.json: {error}"),
        })?;
    let key_dst = home_key_file(host_home_dir);
    if let Some(parent) = key_dst.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::copy(&store_key_src, &key_dst)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&key_dst, std::fs::Permissions::from_mode(0o600))?;
    }
    let key_path = embedded_home_node_key(runtime_home_dir);
    let init = StoredInitConfig::<String, String> {
        home: runtime_home_dir.to_string_lossy().into_owned(),
        node_name: "eval-node".to_owned(),
        node_did: node_did.to_owned(),
        key_path: Some(key_path.to_string_lossy().into_owned()),
        identity_backend: Some("file".to_owned()),
        keychain_label: None,
        secure_enclave_label: None,
        tool_package: None,
        tool_ceiling: "Readwrite".to_owned(),
        tool_root: Some(runtime_workspace.to_string_lossy().into_owned()),
        store_encryption: Some(encryption),
        document_acp: DocumentAcp::Local,
        client_identity: None,
        registry: None,
    };
    write_init_config(host_home_dir, &init).map_err(|error| ClusterError::Control {
        node_did: node_did.to_owned(),
        detail: format!("writing init.json: {error}"),
    })?;
    Ok(())
}

#[derive(Clone, Copy)]
enum KillMode {
    Graceful,
    SigKill,
}

#[cfg(unix)]
struct AsyncPipe(AsyncFd<std::fs::File>);

#[cfg(unix)]
impl AsyncPipe {
    fn from_fd(fd: OwnedFd) -> std::io::Result<Self> {
        let raw = fd.as_raw_fd();
        // SAFETY: `raw` is a live pipe descriptor owned by `fd`; `F_GETFL` and
        // `F_SETFL` touch only this open file description's status flags.
        unsafe {
            let flags = libc::fcntl(raw, libc::F_GETFL);
            if flags < 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::fcntl(raw, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
                return Err(std::io::Error::last_os_error());
            }
        }
        Ok(Self(AsyncFd::with_interest(
            std::fs::File::from(fd),
            Interest::READABLE,
        )?))
    }
}

#[cfg(unix)]
impl AsyncRead for AsyncPipe {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut [u8],
    ) -> Poll<std::io::Result<usize>> {
        use std::io::Read as _;
        loop {
            let mut guard = ready!(self.0.poll_read_ready(cx))?;
            match guard.try_io(|inner| inner.get_ref().read(buf)) {
                Ok(Err(error)) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Ok(result) => return Poll::Ready(result),
                Err(_) => continue,
            }
        }
    }
}

/// Manages a `std::process::Child` without `nuclei::process::Child` so macOS
/// never enters `nuclei` 0.5.10's kqueue `EVFILT_PROC` exit-watch recursion.
/// Signals are sent only while holding `child` before it is reaped, preventing
/// PID-reuse races.
struct SharedChild {
    #[cfg(unix)]
    pid: u32,
    child: Mutex<Option<Child>>,
}

impl SharedChild {
    fn new(child: Child) -> Arc<Self> {
        Arc::new(Self {
            #[cfg(unix)]
            pid: child.id(),
            child: Mutex::new(Some(child)),
        })
    }

    fn signal_term(&self) {
        #[cfg(unix)]
        {
            let guard = self
                .child
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(child) = guard.as_ref() {
                // SAFETY: holding `guard` guarantees this direct child has not
                // yet been reaped, so its PID cannot have been reused.
                unsafe {
                    libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
                }
            }
        }
        #[cfg(not(unix))]
        {
            self.signal_kill();
        }
    }

    fn signal_kill(&self) {
        let mut guard = self
            .child
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(child) = guard.as_mut() {
            let _ = child.kill();
        }
    }

    fn reap_with_try_wait(&self) {
        loop {
            let done = {
                let mut guard = self
                    .child
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                match guard.as_mut() {
                    Some(child) => match child.try_wait() {
                        Ok(Some(_)) | Err(_) => {
                            *guard = None;
                            true
                        }
                        Ok(None) => false,
                    },
                    None => true,
                }
            };
            if done {
                return;
            }
            std::thread::park_timeout(Duration::from_millis(10));
        }
    }

    fn wait_and_reap(&self) {
        #[cfg(unix)]
        {
            let waitid_ok = loop {
                // SAFETY: plain POSIX struct filled by the kernel.
                let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
                // SAFETY: `WNOWAIT` observes child exit without reaping, so
                // `self.pid` remains reserved until `child.wait()` below runs
                // under `self.child`.
                let rc = unsafe {
                    libc::waitid(
                        libc::P_PID,
                        self.pid as libc::id_t,
                        &mut info,
                        libc::WEXITED | libc::WNOWAIT,
                    )
                };
                if rc == 0 {
                    break true;
                }
                if std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
                    break false;
                }
            };
            if waitid_ok {
                let mut guard = self
                    .child
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(child) = guard.as_mut() {
                    let _ = child.wait();
                }
                *guard = None;
            } else {
                self.reap_with_try_wait();
            }
        }
        #[cfg(not(unix))]
        {
            self.reap_with_try_wait();
        }
    }
}

struct KillOnDropGuard(Arc<SharedChild>);

impl Drop for KillOnDropGuard {
    fn drop(&mut self) {
        self.0.signal_kill();
    }
}

struct SupervisedChild {
    shared_child: Arc<SharedChild>,
    stdout: Option<std::process::ChildStdout>,
    stderr: Option<std::process::ChildStderr>,
    kill_tx: oneshot::Sender<KillMode>,
    exited_rx: watch::Receiver<bool>,
    #[cfg(test)]
    reaped_rx: watch::Receiver<bool>,
    supervisor: nuclei::Task<()>,
}

impl SupervisedChild {
    fn spawn(
        mut cmd: Command,
        graceful_timeout: Duration,
        on_exit: Option<(Arc<AtomicU32>, Arc<AtomicBool>)>,
    ) -> std::io::Result<Self> {
        let mut child = cmd.spawn()?;
        let pid = child.id();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let shared_child = SharedChild::new(child);
        if let Some((pid_cell, running_cell)) = &on_exit {
            pid_cell.store(pid, Ordering::Release);
            running_cell.store(true, Ordering::Release);
        }

        let (reaped_tx, mut reaped_rx) = watch::channel(false);
        #[cfg(test)]
        let test_reaped_rx = reaped_rx.clone();
        let waiter_child = Arc::clone(&shared_child);
        if let Err(err) = std::thread::Builder::new()
            .name("eval-child-reap".to_owned())
            .spawn(move || {
                waiter_child.wait_and_reap();
                let _ = reaped_tx.send(true);
            })
        {
            shared_child.signal_kill();
            shared_child.reap_with_try_wait();
            if let Some((pid_cell, running_cell)) = on_exit {
                pid_cell.store(0, Ordering::Release);
                running_cell.store(false, Ordering::Release);
            }
            return Err(err);
        }

        let (exited_tx, exited_rx) = watch::channel(false);
        let (kill_tx, mut kill_rx) = oneshot::channel::<KillMode>();
        let sup_child = Arc::clone(&shared_child);
        let kill_on_drop = KillOnDropGuard(Arc::clone(&shared_child));
        let supervisor = nuclei::spawn(async move {
            let _kill_on_drop = kill_on_drop;
            let wait_reaped = async |rx: &mut watch::Receiver<bool>| {
                let _ = rx.wait_for(|reaped| *reaped).await;
            };
            nuclei::select! {
                () = wait_reaped(&mut reaped_rx) => {}
                mode = &mut kill_rx => {
                    match mode {
                        Ok(KillMode::Graceful) => {
                            sup_child.signal_term();
                            if nuclei::time::timeout(
                                graceful_timeout,
                                wait_reaped(&mut reaped_rx),
                            )
                            .await
                            .is_err()
                            {
                                sup_child.signal_kill();
                                wait_reaped(&mut reaped_rx).await;
                            }
                        }
                        Ok(KillMode::SigKill) | Err(_) => {
                            sup_child.signal_kill();
                            wait_reaped(&mut reaped_rx).await;
                        }
                    }
                }
            }
            if let Some((pid_cell, running_cell)) = on_exit {
                pid_cell.store(0, Ordering::Release);
                running_cell.store(false, Ordering::Release);
            }
            let _ = exited_tx.send(true);
        });

        Ok(Self {
            shared_child,
            stdout,
            stderr,
            kill_tx,
            exited_rx,
            #[cfg(test)]
            reaped_rx: test_reaped_rx,
            supervisor,
        })
    }
}

async fn run_docker_command(args: Vec<String>) {
    let _ = nuclei::spawn_blocking(move || {
        let _ = Command::new("docker")
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    })
    .join()
    .await;
}

fn spawn_stderr_pump(
    stderr: std::process::ChildStderr,
    eval_dir: PathBuf,
    stderr_log: PathBuf,
    tail: Arc<Mutex<String>>,
) {
    #[cfg(unix)]
    {
        if let Ok(pipe) = AsyncPipe::from_fd(OwnedFd::from(stderr)) {
            nuclei::spawn(async move {
                let mut reader = BufReader::new(pipe).lines();
                let _ = nuclei::fs::create_dir_all(&eval_dir).await;
                let mut file = nuclei::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&stderr_log)
                    .await
                    .ok();
                while let Ok(Some(line)) = reader.next_line().await {
                    if let Some(f) = file.as_mut() {
                        let _ = f.write_all(line.as_bytes()).await;
                        let _ = f.write_all(b"\n").await;
                    }
                    push_tail(&tail, &line);
                }
            })
            .detach();
        }
    }
    #[cfg(not(unix))]
    {
        nuclei::spawn_blocking(move || {
            use std::io::{BufRead as _, Write as _};
            let _ = std::fs::create_dir_all(&eval_dir);
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&stderr_log)
                .ok();
            let reader = std::io::BufReader::new(stderr);
            for line in reader.lines().map_while(Result::ok) {
                if let Some(f) = file.as_mut() {
                    let _ = f.write_all(line.as_bytes());
                    let _ = f.write_all(b"\n");
                }
                push_tail(&tail, &line);
            }
        })
        .detach();
    }
}

fn spawn_stdout_pump(
    stdout: std::process::ChildStdout,
    eval_dir: PathBuf,
    stdout_log: PathBuf,
    tail: Arc<Mutex<String>>,
    ready_tx: oneshot::Sender<ReadinessInfo>,
) -> nuclei::Task<Option<u64>> {
    #[cfg(unix)]
    {
        match AsyncPipe::from_fd(OwnedFd::from(stdout)) {
            Ok(pipe) => nuclei::spawn(async move {
                let mut ready_tx = Some(ready_tx);
                let mut reader = BufReader::new(pipe).lines();
                let _ = nuclei::fs::create_dir_all(&eval_dir).await;
                let mut file = nuclei::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&stdout_log)
                    .await
                    .ok();
                let mut accumulated = String::new();

                while let Ok(Some(line)) = reader.next_line().await {
                    if let Some(f) = file.as_mut() {
                        let _ = f.write_all(line.as_bytes()).await;
                        let _ = f.write_all(b"\n").await;
                    }
                    push_tail(&tail, &line);
                    if ready_tx.is_some() {
                        accumulated.push_str(&line);
                        accumulated.push('\n');
                        if let Some(info) = parse_readiness_json(&accumulated) {
                            if let Some(tx) = ready_tx.take() {
                                let _ = tx.send(info);
                            }
                            accumulated.clear();
                        }
                    }
                }
                parse_database_time(&read_tail(&tail))
            }),
            Err(_) => nuclei::spawn(async move {
                drop(ready_tx);
                None
            }),
        }
    }
    #[cfg(not(unix))]
    {
        nuclei::spawn_blocking(move || {
            use std::io::{BufRead as _, Write as _};
            let mut ready_tx = Some(ready_tx);
            let _ = std::fs::create_dir_all(&eval_dir);
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&stdout_log)
                .ok();
            let mut accumulated = String::new();
            let reader = std::io::BufReader::new(stdout);
            for line in reader.lines().map_while(Result::ok) {
                if let Some(f) = file.as_mut() {
                    let _ = f.write_all(line.as_bytes());
                    let _ = f.write_all(b"\n");
                }
                push_tail(&tail, &line);
                if ready_tx.is_some() {
                    accumulated.push_str(&line);
                    accumulated.push('\n');
                    if let Some(info) = parse_readiness_json(&accumulated) {
                        if let Some(tx) = ready_tx.take() {
                            let _ = tx.send(info);
                        }
                        accumulated.clear();
                    }
                }
            }
            parse_database_time(&read_tail(&tail))
        })
    }
}

fn push_tail(tail: &Arc<Mutex<String>>, line: &str) {
    let mut buf = tail
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    buf.push_str(line);
    buf.push('\n');
    if buf.len() > STDERR_TAIL_LIMIT {
        let drop_to = buf.len() - STDERR_TAIL_LIMIT;
        let boundary = buf
            .char_indices()
            .find(|(idx, _)| *idx >= drop_to)
            .map_or(buf.len(), |(idx, _)| idx);
        buf.drain(..boundary);
    }
}

#[derive(Clone, Debug)]
struct ReadinessInfo {
    graphql_url: String,
    node_did: String,
    p2p_peer_id: Option<String>,
    p2p_listen_addresses: Vec<String>,
    event_sources_reconciled: bool,
    event_sources_error: Option<String>,
}

struct SharedChildState {
    graphql_url: String,
    p2p_peer_id: Option<String>,
    p2p_listen_addresses: Vec<String>,
    event_sources_reconciled: bool,
    event_sources_error: Option<String>,
    exited_rx: watch::Receiver<bool>,
    database_ms: Option<u64>,
    restarted: bool,
}

struct LiveChild {
    kill_tx: Option<oneshot::Sender<KillMode>>,
    supervisor: nuclei::Task<()>,
    stdout: Option<nuclei::Task<Option<u64>>>,
    bridge: Option<nuclei::Task<()>>,
    container_name: Option<String>,
    _control_dir: Option<tempfile::TempDir>,
}

struct ContainerLaunch {
    cmd: Command,
    container_name: String,
    bridge_url: String,
    bridge_task: nuclei::Task<()>,
    control_dir: tempfile::TempDir,
}

/// Default [`NodeControl`] backed by a served `gents runtime server` child OS process.
/// Supports `SIGKILL` crash injection, clean restarts on the retained home, and
/// drop-time cleanup guaranteeing zero orphan child processes.
pub struct ChildProcessNodeControl {
    config: ChildProcessConfig,
    pinned_p2p_port: Option<u16>,
    pid: Arc<AtomicU32>,
    active_child: Arc<Mutex<Option<Arc<SharedChild>>>>,
    active_container: Arc<Mutex<Option<String>>>,
    running: Arc<AtomicBool>,
    shared: Mutex<SharedChildState>,
    live: nuclei::sync::Mutex<Option<LiveChild>>,
}

impl ChildProcessNodeControl {
    pub async fn spawn(config: ChildProcessConfig) -> Result<Self, ClusterError> {
        let pinned_p2p_port = if config.p2p_enabled {
            Some(allocate_udp_port()?)
        } else {
            None
        };
        let (_, exited_rx) = watch::channel(false);
        let control = Self {
            config,
            pinned_p2p_port,
            pid: Arc::new(AtomicU32::new(0)),
            active_child: Arc::new(Mutex::new(None)),
            active_container: Arc::new(Mutex::new(None)),
            running: Arc::new(AtomicBool::new(false)),
            shared: Mutex::new(SharedChildState {
                graphql_url: String::new(),
                p2p_peer_id: None,
                p2p_listen_addresses: Vec::new(),
                event_sources_reconciled: false,
                event_sources_error: None,
                exited_rx,
                database_ms: None,
                restarted: false,
            }),
            live: nuclei::sync::Mutex::new(None),
        };
        control.spawn_inner().await?;
        Ok(control)
    }

    async fn spawn_inner(&self) -> Result<String, ClusterError> {
        let mut last_error = None;
        for attempt in 0..MAX_SPAWN_ATTEMPTS {
            let http_port = allocate_tcp_port()?;
            match self.spawn_once(http_port).await {
                Ok(info) => {
                    if !info.node_did.is_empty() && info.node_did != self.config.node_did {
                        self.force_terminate_live().await;
                        return Err(ClusterError::Readiness {
                            home: self.config.home_dir.clone(),
                            detail: format!(
                                "server booted with node_did {}, expected {}",
                                info.node_did, self.config.node_did
                            ),
                        });
                    }
                    let url = info.graphql_url.clone();
                    let mut shared = self.shared();
                    shared.graphql_url = info.graphql_url;
                    shared.p2p_peer_id = info.p2p_peer_id;
                    shared.p2p_listen_addresses = info.p2p_listen_addresses;
                    shared.event_sources_reconciled = info.event_sources_reconciled;
                    shared.event_sources_error = info.event_sources_error;
                    return Ok(url);
                }
                Err(error) => {
                    // Retry port allocation on premature startup exit without
                    // inspecting third-party error text outside an adapter classifier.
                    let retryable = attempt + 1 < MAX_SPAWN_ATTEMPTS
                        && matches!(&error, ClusterError::PrematureExit { .. });
                    last_error = Some(error);
                    if !retryable {
                        break;
                    }
                }
            }
        }
        Err(last_error.unwrap_or_else(|| ClusterError::Readiness {
            home: self.config.home_dir.clone(),
            detail: "runtime server failed to start".to_owned(),
        }))
    }

    async fn spawn_once(&self, http_port: u16) -> Result<ReadinessInfo, ClusterError> {
        let (mut cmd, container_name, host_bridge, control_dir) = match &self.config.container {
            Some(container) => {
                let launch = self.build_container_command(container).await?;
                (
                    launch.cmd,
                    Some(launch.container_name),
                    Some((launch.bridge_url, launch.bridge_task)),
                    Some(launch.control_dir),
                )
            }
            None => (self.build_direct_command(http_port), None, None, None),
        };
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        if let Some(name) = &container_name {
            *self
                .active_container
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(name.clone());
        }

        let supervised = SupervisedChild::spawn(
            cmd,
            GRACEFUL_SHUTDOWN_TIMEOUT,
            Some((self.pid.clone(), self.running.clone())),
        )
        .map_err(|source| ClusterError::Spawn {
            home: self.config.home_dir.clone(),
            source,
        })?;
        *self
            .active_child
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some(Arc::clone(&supervised.shared_child));

        let eval_dir = self.config.home_dir.join(EVAL_DIR_NAME);
        let stderr_tail = Arc::new(Mutex::new(String::new()));
        let stderr_log = eval_dir.join("server.stderr.log");
        if let Some(stderr) = supervised.stderr {
            spawn_stderr_pump(stderr, eval_dir.clone(), stderr_log, stderr_tail.clone());
        }

        let (ready_tx, ready_rx) = oneshot::channel::<ReadinessInfo>();
        let stdout_tail = Arc::new(Mutex::new(String::new()));
        let stdout_log = eval_dir.join("server.stdout.log");
        let stdout = supervised.stdout.map(|stdout| {
            spawn_stdout_pump(stdout, eval_dir, stdout_log, stdout_tail.clone(), ready_tx)
        });

        let exited_rx = supervised.exited_rx;
        let kill_tx = supervised.kill_tx;
        let supervisor = supervised.supervisor;
        {
            self.shared().exited_rx = exited_rx.clone();
        }

        let (bridge_url, bridge_task) = match host_bridge {
            Some((url, task)) => (Some(url), Some(task)),
            None => (None, None),
        };
        *self.live.lock().await = Some(LiveChild {
            kill_tx: Some(kill_tx),
            supervisor,
            stdout,
            bridge: bridge_task,
            container_name,
            _control_dir: control_dir,
        });

        let mut exited_watch = exited_rx;
        let ready = match nuclei::time::timeout(self.config.ready_timeout, async {
            nuclei::select! {
                biased;
                info = ready_rx => match info {
                    Ok(mut info) => {
                        if let Some(url) = bridge_url {
                            info.graphql_url = url;
                        }
                        Ok(info)
                    }
                    Err(_) => Err(ClusterError::PrematureExit {
                        home: self.config.home_dir.clone(),
                        detail: read_tail(&stderr_tail),
                    }),
                },
                _ = exited_watch.wait_for(|exited| *exited) => Err(ClusterError::PrematureExit {
                    home: self.config.home_dir.clone(),
                    detail: read_tail(&stderr_tail),
                }),
            }
        })
        .await
        {
            Ok(result) => result,
            Err(_) => Err(ClusterError::Readiness {
                home: self.config.home_dir.clone(),
                detail: format!(
                    "timed out after {:?}; stdout:\n{}\nstderr:\n{}",
                    self.config.ready_timeout,
                    read_tail(&stdout_tail),
                    read_tail(&stderr_tail)
                ),
            }),
        };
        if ready.is_err() {
            self.force_terminate_live().await;
        }
        ready
    }

    fn build_direct_command(&self, http_port: u16) -> Command {
        let key_path = embedded_home_node_key(&self.config.home_dir);
        let mut cmd = Command::new(&self.config.binary);
        cmd.arg("runtime")
            .arg("server")
            .arg("--home")
            .arg(&self.config.home_dir)
            .arg("--key-path")
            .arg(&key_path)
            .arg("--http-port")
            .arg(http_port.to_string())
            .arg("--report-database-time")
            .arg("--no-keychain-prompts")
            .arg("--tool-ceiling")
            .arg("readwrite")
            .arg("--tool-root")
            .arg(&self.config.workspace)
            .arg("--bash-mode")
            .arg(self.config.bash_mode.as_cli_arg())
            .arg("--store-memory")
            .arg("eval");
        for denied in &self.config.denied_read_paths {
            cmd.arg("--deny-read-path").arg(denied);
        }
        if let Some(broker_file) = &self.config.oauth_broker_file {
            cmd.arg("--oauth-broker-file").arg(broker_file);
        }
        if let Some(p2p_port) = self.pinned_p2p_port {
            cmd.args([
                "--p2p-transport",
                "pinc",
                "--p2p-bind-addr",
                "127.0.0.1",
                "--p2p-port",
            ])
            .arg(p2p_port.to_string());
        } else {
            cmd.args(["--p2p-transport", "none"]);
        }
        cmd.current_dir(&self.config.workspace);
        cmd
    }

    async fn build_container_command(
        &self,
        container: &ContainerSpec,
    ) -> Result<ContainerLaunch, ClusterError> {
        // Use a short host-only tempdir under /tmp so the Unix socket path stays
        // well below Linux's 107-byte sun_path limit and outside `/eval/home`.
        let control_dir = tempfile::Builder::new().prefix("ge-").tempdir_in("/tmp")?;
        let control_sock = control_dir.path().join("g.sock");
        let (bridge_url, bridge_task) = spawn_tcp_to_unix_bridge(control_sock).await?;
        let container_name = format!(
            "gents-eval-{}",
            &uuid::Uuid::new_v4().simple().to_string()[..12]
        );
        #[cfg(unix)]
        let (uid, gid) = {
            // SAFETY: getuid/getgid are pure POSIX queries with no invariants.
            unsafe { (libc::getuid(), libc::getgid()) }
        };
        #[cfg(not(unix))]
        let (uid, gid) = (1000u32, 1000u32);
        let container_port = 9494u16;
        let p2p_flag = if let Some(p2p_port) = self.pinned_p2p_port {
            format!("--p2p-transport pinc --p2p-bind-addr 127.0.0.1 --p2p-port {p2p_port}")
        } else {
            "--p2p-transport none".to_owned()
        };
        let script = container.launch_script(self.config.bash_mode, &p2p_flag, container_port);
        let mut cmd = Command::new("docker");
        cmd.args([
            "run",
            "--rm",
            "--pull=never",
            "--name",
            &container_name,
            "--label",
            &format!("gents-eval-run={}", container.run_name),
            "--label",
            &format!("gents-eval-slot={}", container.slot_id),
            "--runtime",
            "runc",
            "--network",
            "none",
            "--hostname",
            "workstation",
            "--user",
            &format!("{uid}:{gid}"),
            "--read-only",
            "--tmpfs",
            &format!("/home/user:rw,nosuid,nodev,size=256m,uid={uid},gid={gid},mode=0700"),
            "--tmpfs",
            "/tmp:rw,exec,nosuid,nodev,size=1g,mode=1777",
            "--cap-drop",
            "ALL",
            "--security-opt",
            "no-new-privileges",
            "--cpus",
            &container.cpus,
            "--memory",
            &container.memory,
            "--memory-swap",
            &container.memory,
            "--pids-limit",
            &container.pids.to_string(),
            "--ulimit",
            "nofile=65536:65536",
            "--env",
            "HOME=/home/user",
            "--env",
            "NVIDIA_VISIBLE_DEVICES=void",
            "--mount",
            &format!(
                "type=bind,src={},dst=/eval/home",
                self.config.home_dir.display()
            ),
            "--mount",
            &format!(
                "type=bind,src={},dst=/workspace",
                self.config.workspace.display()
            ),
            "--mount",
            &format!(
                "type=bind,src={},dst=/relay,readonly",
                container.relay_dir.display()
            ),
            "--mount",
            &format!(
                "type=bind,src={},dst=/launcher/relay.py,readonly",
                container.relay_script.display()
            ),
            "--mount",
            &format!(
                "type=bind,src={},dst=/control",
                control_dir.path().display()
            ),
            &container.image_id,
            "bash",
            "-euo",
            "pipefail",
            "-c",
            &script,
        ]);
        Ok(ContainerLaunch {
            cmd,
            container_name,
            bridge_url,
            bridge_task,
            control_dir,
        })
    }

    async fn terminate_live(&self, mode: KillMode) {
        let live = self.live.lock().await.take();
        if let Some(mut live) = live {
            if let Some(container_name) = live.container_name.take() {
                if matches!(mode, KillMode::Graceful) {
                    run_docker_command(vec![
                        "kill".to_owned(),
                        "--signal=SIGTERM".to_owned(),
                        container_name.clone(),
                    ])
                    .await;
                    if let Some(tx) = live.kill_tx.take() {
                        let _ = tx.send(KillMode::Graceful);
                    }
                    let _ = nuclei::time::timeout(GRACEFUL_SHUTDOWN_TIMEOUT, &mut live.supervisor)
                        .await;
                }
                run_docker_command(vec!["rm".to_owned(), "-f".to_owned(), container_name]).await;
                *self
                    .active_container
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
            }
            if let Some(tx) = live.kill_tx.take() {
                let _ = tx.send(mode);
            }
            let _ = live.supervisor.join().await;
            if let Some(stdout) = live.stdout.take() {
                let report = nuclei::time::timeout(GRACEFUL_SHUTDOWN_TIMEOUT, stdout.join()).await;
                self.shared().database_ms = report.ok().and_then(Result::ok).flatten();
            }
            if let Some(bridge) = live.bridge.take() {
                bridge.abort();
                let _ = bridge.join().await;
            }
        }
        *self
            .active_child
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        self.pid.store(0, Ordering::Release);
        self.running.store(false, Ordering::Release);
    }

    async fn force_terminate_live(&self) {
        self.terminate_live(KillMode::SigKill).await;
    }

    fn shared(&self) -> std::sync::MutexGuard<'_, SharedChildState> {
        self.shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl Drop for ChildProcessNodeControl {
    fn drop(&mut self) {
        let container_name = self
            .active_container
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(name) = container_name {
            let _ = std::thread::Builder::new()
                .name("eval-docker-rm".to_owned())
                .spawn(move || {
                    let _ = Command::new("docker")
                        .args(["rm", "-f", &name])
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status();
                });
        }
        self.pid.store(0, Ordering::Release);
        self.running.store(false, Ordering::Release);
        if let Some(child) = self
            .active_child
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            child.signal_kill();
        }
    }
}

impl NodeControl for ChildProcessNodeControl {
    fn graphql_url(&self) -> String {
        self.shared().graphql_url.clone()
    }

    fn node_did(&self) -> &str {
        &self.config.node_did
    }

    fn p2p_peer_id(&self) -> Option<String> {
        self.shared().p2p_peer_id.clone()
    }

    fn p2p_listen_addresses(&self) -> Vec<String> {
        self.shared().p2p_listen_addresses.clone()
    }

    fn pid(&self) -> Option<u32> {
        let pid = self.pid.load(Ordering::Acquire);
        (pid != 0).then_some(pid)
    }

    fn database_ms(&self) -> Option<u64> {
        let shared = self.shared();
        if shared.restarted {
            return None;
        }
        shared.database_ms
    }

    fn is_running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }

    fn wait_exited<'a>(&'a self) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let mut rx = self.shared().exited_rx.clone();
            let _ = rx.wait_for(|exited| *exited).await;
        })
    }

    fn wait_event_sources_ready<'a>(
        &'a self,
        _timeout: Duration,
    ) -> BoxFuture<'a, Result<(), ClusterError>> {
        Box::pin(async move {
            if !self.is_running() {
                return Err(ClusterError::EventSources {
                    node_did: self.config.node_did.clone(),
                    detail: "child runtime server is not running".to_owned(),
                });
            }
            let shared = self.shared();
            if let Some(error) = &shared.event_sources_error {
                return Err(ClusterError::EventSources {
                    node_did: self.config.node_did.clone(),
                    detail: error.clone(),
                });
            }
            if !shared.event_sources_reconciled {
                return Err(ClusterError::EventSources {
                    node_did: self.config.node_did.clone(),
                    detail: "child runtime server did not report event sources reconciled"
                        .to_owned(),
                });
            }
            Ok(())
        })
    }

    fn kill<'a>(&'a self) -> BoxFuture<'a, Result<(), ClusterError>> {
        Box::pin(async move {
            self.force_terminate_live().await;
            Ok(())
        })
    }

    fn restart<'a>(&'a self) -> BoxFuture<'a, Result<String, ClusterError>> {
        Box::pin(async move {
            self.shared().restarted = true;
            self.force_terminate_live().await;
            self.spawn_inner().await
        })
    }

    fn shutdown<'a>(&'a self) -> BoxFuture<'a, Result<(), ClusterError>> {
        Box::pin(async move {
            self.terminate_live(KillMode::Graceful).await;
            Ok(())
        })
    }
}

fn read_tail(tail: &Arc<Mutex<String>>) -> String {
    tail.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

#[cfg(unix)]
async fn spawn_tcp_to_unix_bridge(
    socket_path: PathBuf,
) -> Result<(String, nuclei::Task<()>), ClusterError> {
    let listener = nuclei::net::TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let url = format!("http://127.0.0.1:{port}/api/v0/graphql");
    let task = nuclei::spawn(async move {
        while let Ok((mut tcp, _)) = listener.accept().await {
            let path = socket_path.clone();
            nuclei::spawn(async move {
                if let Ok(mut unix) = nuclei::net::UnixStream::connect(&path).await {
                    let _ = nuclei::io::copy_bidirectional(&mut tcp, &mut unix).await;
                }
            })
            .detach();
        }
    });
    Ok((url, task))
}

#[cfg(not(unix))]
async fn spawn_tcp_to_unix_bridge(
    _socket_path: PathBuf,
) -> Result<(String, nuclei::Task<()>), ClusterError> {
    Err(ClusterError::Control {
        node_did: String::new(),
        detail: "containerized runtime server bridge is only supported on Unix".to_owned(),
    })
}

fn allocate_tcp_port() -> Result<u16, ClusterError> {
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    Ok(listener.local_addr()?.port())
}

fn allocate_udp_port() -> Result<u16, ClusterError> {
    let socket = UdpSocket::bind(("127.0.0.1", 0))?;
    Ok(socket.local_addr()?.port())
}

fn parse_database_time(stdout: &str) -> Option<u64> {
    stdout.match_indices('{').find_map(|(index, _)| {
        serde_json::Deserializer::from_str(&stdout[index..])
            .into_iter::<DatabaseTimingReport>()
            .next()?
            .ok()
            .map(|DatabaseTimingReport::DatabaseTiming { database_ms }| database_ms)
    })
}

fn parse_readiness_json(stdout: &str) -> Option<ReadinessInfo> {
    let mut offset = 0;
    while let Some(brace) = stdout[offset..].find('{') {
        let start = offset + brace;
        let mut stream = serde_json::Deserializer::from_str(&stdout[start..]).into_iter::<Value>();
        if let Some(Ok(value)) = stream.next() {
            if value.get("status").and_then(Value::as_str) == Some("serving") {
                let graphql_url = value.get("graphql")?.as_str()?.to_owned();
                let node_did = value
                    .get("node_did")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let p2p_peer_id = value
                    .get("p2p_peer_id")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let p2p_listen_addresses = value
                    .get("p2p_listen_addresses")
                    .and_then(Value::as_array)
                    .map(|rows| {
                        rows.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                let event_sources_reconciled = value
                    .get("event_sources_reconciled")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let event_sources_error = value
                    .get("event_sources_error")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                return Some(ReadinessInfo {
                    graphql_url,
                    node_did,
                    p2p_peer_id,
                    p2p_listen_addresses,
                    event_sources_reconciled,
                    event_sources_error,
                });
            }
        }
        offset = start + 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn container_spec_requires_a_known_preview_choice_and_launches_it_before_the_server() {
        let mut wire = serde_json::json!({
            "image_id": "sha256:example",
            "relay_dir": "/relay",
            "relay_script": "/launcher/relay.py",
            "model_port": 18781,
            "cpus": "4",
            "memory": "8g",
            "pids": 4096,
            "disk": "1g",
            "run_name": "run",
            "slot_id": "slot",
        });
        assert!(serde_json::from_value::<ContainerSpec>(wire.clone()).is_err());
        for required in [false, true] {
            wire["require_ux_preview"] = required.into();
            let spec: ContainerSpec = serde_json::from_value(wire.clone()).unwrap();
            let script =
                spec.launch_script(ChildBashMode::Unrestricted, "--p2p-transport none", 9494);
            let (startup, server) = script
                .split_once("exec /opt/gents/bin/gents runtime server")
                .unwrap();
            assert_eq!(startup.contains("chromium --headless=new"), required);
            assert_eq!(server.contains("--ux-preview-assets"), required);
            if required {
                assert!(server.contains("--ux-preview-assets /opt/gents/ux-preview"));
            }
        }
        wire["require_ux_preveiw"] = true.into();
        assert!(serde_json::from_value::<ContainerSpec>(wire).is_err());
    }

    #[test]
    fn database_time_is_read_from_the_shutdown_report() {
        let report = DatabaseTimingReport::DatabaseTiming { database_ms: 72 };
        let output = format!(
            "message\n{}\n",
            serde_json::to_string_pretty(&report).unwrap()
        );
        assert_eq!(parse_database_time(&output), Some(72));
        assert_eq!(parse_database_time("message\n"), None);
        assert_eq!(
            parse_database_time(r#"{"event":"log","database_ms":99}"#),
            None
        );
    }

    #[test]
    fn parse_readiness_json_extracts_graphql_and_pinc_metadata() {
        let output = "booting...\n{\n  \"status\": \"serving\",\n  \"node_did\": \"did:key:z123\",\n  \"graphql\": \"http://127.0.0.1:41234/api/v0/graphql\",\n  \"p2p_peer_id\": \"peer-1\",\n  \"p2p_listen_addresses\": [\"peer-1@127.0.0.1:50001\"]\n}\n";
        let info = parse_readiness_json(output).expect("parsed readiness");
        assert_eq!(info.node_did, "did:key:z123");
        assert_eq!(info.graphql_url, "http://127.0.0.1:41234/api/v0/graphql");
        assert_eq!(info.p2p_peer_id.as_deref(), Some("peer-1"));
        assert_eq!(info.p2p_listen_addresses, vec!["peer-1@127.0.0.1:50001"]);
    }

    #[cfg(unix)]
    fn assert_reaped(pid: u32) {
        let mut status = 0;
        // SAFETY: non-blocking probe checking our former child is no longer a zombie.
        let rc = unsafe { libc::waitpid(pid as libc::pid_t, &mut status, libc::WNOHANG) };
        assert_eq!(
            rc, -1,
            "child {pid} must already be reaped (waitpid returned {rc})"
        );
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::ECHILD),
            "expected ECHILD for already-reaped child {pid}"
        );
    }

    #[cfg(unix)]
    #[nuclei::test]
    async fn supervised_child_rapid_lifecycle_stress_has_no_crashes_or_zombies() {
        const ITERATIONS: usize = 48;
        let mut tasks = Vec::with_capacity(ITERATIONS);
        for index in 0..ITERATIONS {
            tasks.push(nuclei::spawn(async move {
                let mode = index % 5;
                let mut cmd = Command::new("/bin/sh");
                cmd.stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped());
                match mode {
                    0 => {
                        cmd.args(["-c", "echo fast-exit"]);
                    }
                    1 => {
                        cmd.args([
                            "-c",
                            "trap 'kill $child 2>/dev/null; exit 0' TERM; echo ready; sleep 30 & child=$!; wait $child",
                        ]);
                    }
                    2 => {
                        cmd.args([
                            "-c",
                            "trap '' TERM; echo stubborn; while :; do sleep 0.05; done",
                        ]);
                    }
                    3 => {
                        cmd.args(["-c", "echo kill-me; exec sleep 30"]);
                    }
                    _ => {
                        cmd.args(["-c", "echo drop-me; exec sleep 30"]);
                    }
                }
                let graceful_timeout = Duration::from_millis(80);
                let mut child =
                    SupervisedChild::spawn(cmd, graceful_timeout, None).expect("spawn child");
                let pid = child.shared_child.pid;
                if let Some(stdout) = child.stdout.take() {
                    let pipe = AsyncPipe::from_fd(OwnedFd::from(stdout)).expect("async stdout");
                    let mut lines = BufReader::new(pipe).lines();
                    let line = nuclei::time::timeout(Duration::from_secs(5), lines.next_line())
                        .await
                        .expect("timed out waiting for readiness line")
                        .expect("failed to read readiness line");
                    assert!(
                        line.is_some(),
                        "expected readiness line from child mode {mode}"
                    );
                }
                match mode {
                    0 => {
                        let _ = child.exited_rx.wait_for(|exited| *exited).await;
                        let _ = child.supervisor.join().await;
                    }
                    1 | 2 => {
                        let _ = child.kill_tx.send(KillMode::Graceful);
                        let _ = child.supervisor.join().await;
                    }
                    3 => {
                        let _ = child.kill_tx.send(KillMode::SigKill);
                        let _ = child.supervisor.join().await;
                    }
                    _ => {
                        drop(child.kill_tx);
                        let _ = child.supervisor.join().await;
                    }
                }
                assert_reaped(pid);
            }));
        }
        for task in tasks {
            task.join().await.expect("stress task completed cleanly");
        }
    }

    #[cfg(unix)]
    #[nuclei::test]
    async fn supervised_child_aborting_supervisor_kills_and_reaps_child() {
        let mut cmd = Command::new("/bin/sh");
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .args(["-c", "echo alive; exec sleep 30"]);
        let child = SupervisedChild::spawn(cmd, Duration::from_secs(5), None).expect("spawn child");
        let pid = child.shared_child.pid;
        let mut reaped_rx = child.reaped_rx.clone();
        child.supervisor.abort();
        drop(child);

        nuclei::time::timeout(Duration::from_secs(5), reaped_rx.wait_for(|reaped| *reaped))
            .await
            .expect("aborted supervisor must kill and reap child within timeout")
            .expect("reaper watch must report child reaped");
        assert_reaped(pid);
    }
}
