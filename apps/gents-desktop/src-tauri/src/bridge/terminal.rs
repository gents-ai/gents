//! A shell for the person at this computer, shown in the app's Terminal
//! panel. An experiment ahead of the node's own terminal: it runs a shell on
//! this computer only, never on another computer's node, and no agent can
//! reach it.
//!
//! Only the main view may call these commands (`capabilities/terminal.json`),
//! and no shell starts until the person has answered a system dialog, which
//! script in the view can't do. It asks as the feature is switched on, and the
//! answer is kept here until the view next starts with the feature off.
//!
//! A shell leads a session of its own. Closing it, or quitting the app, ends
//! every process of theirs still in that session; one that moved to a session
//! of its own (a daemon) is left alone.

use std::ffi::{OsStr, OsString};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use portable_pty::{CommandBuilder, MasterPty, PtySize};
use rapidhash::RapidHashMap;
use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::Manager as _;
use tauri_plugin_dialog::{DialogExt as _, MessageDialogButtons};

/// Output sent to the view and not yet drawn, past which the shell waits.
const UNDRAWN_LIMIT: usize = 512 * 1024;
/// How long a closed shell's processes have to end on their own.
const GRACE: Duration = Duration::from_millis(500);
const MOST_SHELLS: usize = 16;

/// The only variables a shell takes from the app: what a login shell expects
/// to find, and nothing the app or its runtime keeps in its environment.
const KEPT_ENV: [&str; 10] = [
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "PATH",
    "TMPDIR",
    "LANG",
    "LC_ALL",
    "SSH_AUTH_SOCK",
    "__CF_USER_TEXT_ENCODING",
];

fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

fn shell_env(from: impl IntoIterator<Item = (OsString, OsString)>) -> Vec<(OsString, OsString)> {
    let mut env: Vec<_> = from
        .into_iter()
        .filter(|(name, _)| KEPT_ENV.iter().any(|kept| OsStr::new(kept) == name))
        .collect();
    // An app opened from the Finder has no locale, and a shell without one
    // garbles anything beyond ASCII.
    if !env
        .iter()
        .any(|(name, _)| name == "LANG" || name == "LC_ALL")
    {
        env.push(("LANG".into(), "en_US.UTF-8".into()));
    }
    env.extend([
        ("TERM".into(), "xterm-256color".into()),
        ("COLORTERM".into(), "truecolor".into()),
        ("TERM_PROGRAM".into(), "Gents".into()),
    ]);
    env
}

/// The folder asked for if it is there, else the home folder. The view shows
/// the one used.
fn start_folder(asked: Option<&str>, home: PathBuf) -> PathBuf {
    asked
        .map(PathBuf::from)
        .filter(|path| path.is_absolute() && path.is_dir())
        .unwrap_or(home)
}

/// Holds the shell's output back while the view has too much left to draw.
#[derive(Default)]
struct Flow {
    state: Mutex<FlowState>,
    changed: Condvar,
}

#[derive(Default)]
struct FlowState {
    undrawn: usize,
    closed: bool,
}

impl Flow {
    /// Counts output just sent, and waits until the view has caught up.
    fn sent(&self, bytes: usize) {
        let mut state = held(&self.state);
        state.undrawn += bytes;
        self.changed.notify_all();
        while state.undrawn > UNDRAWN_LIMIT && !state.closed {
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn drawn(&self, bytes: usize) {
        let mut state = held(&self.state);
        state.undrawn = state.undrawn.saturating_sub(bytes);
        self.changed.notify_all();
    }

    fn close(&self) {
        held(&self.state).closed = true;
        self.changed.notify_all();
    }

    fn closed(&self) -> bool {
        held(&self.state).closed
    }
}

enum ShellEvent {
    Output(Vec<u8>),
    Exit(u32),
}

struct Shell {
    /// the shell's process, which is also its session's id
    session: libc::pid_t,
    input: mpsc::Sender<Vec<u8>>,
    master: Mutex<Box<dyn MasterPty + Send>>,
    flow: Arc<Flow>,
}

impl Shell {
    fn start(
        command: CommandBuilder,
        size: PtySize,
        send: impl Fn(ShellEvent) + Send + Sync + 'static,
    ) -> anyhow::Result<Self> {
        let pair = portable_pty::native_pty_system().openpty(size)?;
        let mut reader = pair.master.try_clone_reader()?;
        let mut writer = pair.master.take_writer()?;
        let mut child = pair.slave.spawn_command(command)?;
        // The reader reaches the end only once nothing holds this side open.
        drop(pair.slave);
        let session = child
            .process_id()
            .and_then(|pid| libc::pid_t::try_from(pid).ok())
            .ok_or_else(|| anyhow::anyhow!("the shell has no process id"))?;

        let send = Arc::new(send);
        let flow = Arc::new(Flow::default());
        let (input, typed) = mpsc::channel::<Vec<u8>>();
        // Writing blocks while a program leaves its input unread.
        std::thread::spawn(move || {
            for bytes in typed {
                if writer.write_all(&bytes).is_err() {
                    break;
                }
            }
        });
        let (read_all, reading) = mpsc::channel::<()>();
        std::thread::spawn({
            let (send, flow) = (send.clone(), flow.clone());
            move || {
                let mut buffer = [0; 16 * 1024];
                while let Ok(read @ 1..) = reader.read(&mut buffer) {
                    // Read on after a close, so nothing blocks on its output
                    // while it ends.
                    if !flow.closed() {
                        send(ShellEvent::Output(buffer[..read].to_vec()));
                        flow.sent(read);
                    }
                }
                drop(read_all);
            }
        });
        std::thread::spawn(move || {
            let code = child.wait().map_or(1, |status| status.exit_code());
            end_session(session);
            // Its last output comes first. A daemon may hold the terminal
            // open for good, so this doesn't wait for the end itself.
            let _ = reading.recv_timeout(Duration::from_secs(1));
            send(ShellEvent::Exit(code));
        });
        Ok(Self {
            session,
            input,
            master: Mutex::new(pair.master),
            flow,
        })
    }

    fn write(&self, bytes: Vec<u8>) {
        // A shell that has ended reads nothing more, and says so itself.
        let _ = self.input.send(bytes);
    }

    fn resize(&self, size: PtySize) -> anyhow::Result<()> {
        held(&self.master).resize(size)
    }

    /// What runs in front, and the folder the shell is in now.
    fn now(&self) -> Now {
        let front = held(&self.master).process_group_leader();
        Now {
            // Another user's program, as under sudo, may not give its name.
            program: front
                .and_then(program_name)
                .or_else(|| program_name(self.session)),
            cwd: folder_of(self.session),
        }
    }

    fn close(&self) {
        self.flow.close();
        end_session(self.session);
    }
}

#[derive(Default, serde::Serialize)]
pub struct Now {
    program: Option<String>,
    cwd: Option<String>,
}

fn program_name(pid: libc::pid_t) -> Option<String> {
    let mut name = [0_u8; 64];
    let size = u32::try_from(name.len()).ok()?;
    // SAFETY: `size` is the buffer's length in bytes.
    let read = unsafe { libc::proc_name(pid, name.as_mut_ptr().cast(), size) };
    let name = name.get(..usize::try_from(read).ok()?)?;
    (!name.is_empty()).then(|| String::from_utf8_lossy(name).into_owned())
}

fn folder_of(pid: libc::pid_t) -> Option<String> {
    let mut info = std::mem::MaybeUninit::<libc::proc_vnodepathinfo>::zeroed();
    let size = libc::c_int::try_from(std::mem::size_of_val(&info)).ok()?;
    // SAFETY: `size` is the struct's length in bytes, and all zeroes is a
    // valid value of it.
    let path = unsafe {
        let read = libc::proc_pidinfo(
            pid,
            libc::PROC_PIDVNODEPATHINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        );
        if read != size {
            return None;
        }
        info.assume_init().pvi_cdir.vip_path
    };
    let bytes: Vec<u8> = path
        .iter()
        .flatten()
        .map(|&byte| byte.to_ne_bytes()[0])
        .take_while(|&byte| byte != 0)
        .collect();
    (!bytes.is_empty()).then(|| String::from_utf8_lossy(&bytes).into_owned())
}

/// The processes in `session`.
fn members(session: libc::pid_t) -> Vec<libc::pid_t> {
    // SAFETY: with no buffer the call only returns how many processes run.
    let running = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    // Room for some that start in between.
    let mut pids = vec![0; usize::try_from(running).unwrap_or(0) + 64];
    let size = libc::c_int::try_from(std::mem::size_of_val(pids.as_slice())).unwrap_or(0);
    // SAFETY: `size` is the buffer's length in bytes.
    let listed = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), size) };
    pids.truncate(usize::try_from(listed).unwrap_or(0));
    // SAFETY: getsid only reads; a process that has ended gives -1.
    pids.retain(|&pid| pid > 0 && unsafe { libc::getsid(pid) } == session);
    pids
}

fn signal(pids: &[libc::pid_t], signal: libc::c_int) {
    for &pid in pids {
        // SAFETY: kill takes no memory; a process that has ended is an error
        // this ignores.
        unsafe { libc::kill(pid, signal) };
    }
}

/// Ends every process in `session`: a hangup, as closing a terminal sends,
/// then a kill for what is left. Blocks for up to `GRACE`.
fn end_session(session: libc::pid_t) {
    let open = members(session);
    if open.is_empty() {
        return;
    }
    signal(&open, libc::SIGHUP);
    // A stopped job acts on the hangup only once it runs again.
    signal(&open, libc::SIGCONT);
    let until = Instant::now() + GRACE;
    while Instant::now() < until {
        pause(Duration::from_millis(10));
        if members(session).is_empty() {
            return;
        }
    }
    // More than once, for a process that forks while it is being ended.
    for _ in 0..5 {
        let left = members(session);
        if left.is_empty() {
            return;
        }
        signal(&left, libc::SIGKILL);
        pause(Duration::from_millis(10));
    }
}

#[expect(
    clippy::disallowed_methods,
    reason = "runs on a shell's own thread, a blocking task or the exiting main thread"
)]
fn pause(time: Duration) {
    std::thread::sleep(time);
}

/// The person's yes to a terminal, kept as a file in the app's configuration
/// folder.
struct Consent {
    path: PathBuf,
    given: AtomicBool,
}

impl Consent {
    const YES: &[u8] = b"true";

    /// Anything but a saved yes is a no.
    fn new(path: PathBuf) -> Self {
        let given = std::fs::read(&path).is_ok_and(|bytes| bytes == Self::YES);
        Self {
            path,
            given: given.into(),
        }
    }

    fn given(&self) -> bool {
        self.given.load(Ordering::SeqCst)
    }

    fn give(&self) {
        self.given.store(true, Ordering::SeqCst);
        let saved = self
            .path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(&self.path, Self::YES));
        if let Err(error) = saved {
            tracing::warn!(%error, "terminal permission not saved; the next launch asks again");
        }
    }

    fn take_back(&self) -> std::io::Result<()> {
        self.given.store(false, Ordering::SeqCst);
        match std::fs::remove_file(&self.path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }
}

/// The open shells, by the id the view gave each.
pub(super) struct Terminals {
    open: Mutex<RapidHashMap<String, Arc<Shell>>>,
    consent: Consent,
    /// held while the person is asked, so they are asked once
    asking: tokio::sync::Mutex<()>,
}

impl Terminals {
    pub(super) fn new(consent: PathBuf) -> Self {
        Self {
            open: Mutex::default(),
            consent: Consent::new(consent),
            asking: tokio::sync::Mutex::default(),
        }
    }

    fn find(&self, id: &str) -> Option<Arc<Shell>> {
        held(&self.open).get(id).cloned()
    }

    fn take(&self, id: &str) -> Option<Arc<Shell>> {
        held(&self.open).remove(id)
    }

    fn close_all(&self) {
        let shells: Vec<_> = held(&self.open).drain().map(|(_, shell)| shell).collect();
        std::thread::scope(|scope| {
            for shell in &shells {
                scope.spawn(|| shell.close());
            }
        });
    }
}

/// Ends every shell; for the app's exit.
pub(super) fn end_all(app: &tauri::AppHandle) {
    if let Some(terminals) = app.try_state::<Terminals>() {
        terminals.close_all();
    }
}

/// Whether the person lets this app run a terminal, asking them if they
/// haven't said so. Their answer lasts until the feature is switched off.
async fn allow(app: &tauri::AppHandle, window: &tauri::WebviewWindow) -> bool {
    let terminals = app.state::<Terminals>();
    let _asking = terminals.asking.lock().await;
    if terminals.consent.given() {
        return true;
    }
    let (answer, answered) = tokio::sync::oneshot::channel();
    app.dialog()
        .message(
            "What you type in it runs on this computer as you. \
             You can turn it off again in Settings.",
        )
        .title("Allow a terminal in Gents?")
        .buttons(MessageDialogButtons::OkCancelCustom(
            "Allow".into(),
            "Cancel".into(),
        ))
        .parent(window)
        .show(move |yes| {
            let _ = answer.send(yes);
        });
    let yes = answered.await.unwrap_or(false);
    if yes {
        terminals.consent.give();
    }
    yes
}

/// Asks for the terminal as its feature is switched on.
#[tauri::command]
pub async fn terminal_allow(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
) -> Result<bool, String> {
    Ok(allow(&app, &window).await)
}

/// Takes the person's answer back and ends every shell; the view calls it
/// when it starts with the feature off.
#[tauri::command]
pub async fn terminal_disallow(app: tauri::AppHandle) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let taken = app.state::<Terminals>().consent.take_back();
        end_all(&app);
        taken.map_err(|error| format!("could not forget the terminal's permission: {error}"))
    })
    .await
    .map_err(|error| error.to_string())?
}

const fn size(cols: u16, rows: u16) -> PtySize {
    PtySize {
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
    }
}

/// Starts a shell. Its output arrives on `events` as bytes, and its end as
/// `{"exit": code}`.
#[tauri::command]
pub async fn terminal_open(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    id: String,
    cwd: Option<String>,
    cols: u16,
    rows: u16,
    events: Channel<InvokeResponseBody>,
) -> Result<Now, String> {
    if !allow(&app, &window).await {
        return Err("The terminal wasn't allowed.".into());
    }
    let home = app.path().home_dir().map_err(|error| error.to_string())?;
    tauri::async_runtime::spawn_blocking(move || {
        let folder = start_folder(cwd.as_deref(), home);
        let mut command = CommandBuilder::new_default_prog();
        command.env_clear();
        for (name, value) in shell_env(std::env::vars_os()) {
            command.env(name, value);
        }
        command.cwd(&folder);
        let shell = open_shell(&app, id, command, size(cols, rows), events)?;
        Ok(Now {
            cwd: Some(shown(&folder)),
            ..shell.now()
        })
    })
    .await
    .map_err(|error| error.to_string())?
}

fn shown(folder: &Path) -> String {
    folder.display().to_string()
}

fn open_shell(
    app: &tauri::AppHandle,
    id: String,
    command: CommandBuilder,
    size: PtySize,
    events: Channel<InvokeResponseBody>,
) -> Result<Arc<Shell>, String> {
    let terminals = app.state::<Terminals>();
    // Held until the shell is listed, so one that ends at once is taken off
    // the list after it was put there.
    let mut open = held(&terminals.open);
    if open.contains_key(&id) {
        return Err("That terminal is already open.".into());
    }
    if open.len() >= MOST_SHELLS {
        return Err(format!(
            "{MOST_SHELLS} terminals are open. Close one first."
        ));
    }
    let shell = Shell::start(command, size, {
        let (app, id) = (app.clone(), id.clone());
        move |event| {
            let body = match event {
                ShellEvent::Output(bytes) => InvokeResponseBody::Raw(bytes),
                ShellEvent::Exit(code) => {
                    app.state::<Terminals>().take(&id);
                    InvokeResponseBody::Json(serde_json::json!({ "exit": code }).to_string())
                }
            };
            let _ = events.send(body);
        }
    })
    .map_err(|error| format!("The shell couldn't start: {error}"))?;
    let shell = Arc::new(shell);
    open.insert(id, shell.clone());
    Ok(shell)
}

/// What a shell is doing, for the panel's header.
#[tauri::command]
pub async fn terminal_now(
    terminals: tauri::State<'_, Terminals>,
    id: String,
) -> Result<Now, String> {
    Ok(terminals
        .find(&id)
        .map_or_else(Now::default, |shell| shell.now()))
}

#[tauri::command]
pub async fn terminal_input(
    terminals: tauri::State<'_, Terminals>,
    id: String,
    data: String,
) -> Result<(), String> {
    if let Some(shell) = terminals.find(&id) {
        shell.write(data.into_bytes());
    }
    Ok(())
}

/// The view has drawn this many bytes of the shell's output.
#[tauri::command]
pub async fn terminal_drawn(
    terminals: tauri::State<'_, Terminals>,
    id: String,
    bytes: usize,
) -> Result<(), String> {
    if let Some(shell) = terminals.find(&id) {
        shell.flow.drawn(bytes);
    }
    Ok(())
}

#[tauri::command]
pub async fn terminal_resize(
    terminals: tauri::State<'_, Terminals>,
    id: String,
    cols: u16,
    rows: u16,
) -> Result<(), String> {
    match terminals.find(&id) {
        Some(shell) => shell
            .resize(size(cols, rows))
            .map_err(|error| error.to_string()),
        None => Ok(()),
    }
}

/// Ends a shell and everything still running in it.
#[tauri::command]
pub async fn terminal_close(
    terminals: tauri::State<'_, Terminals>,
    id: String,
) -> Result<(), String> {
    let Some(shell) = terminals.take(&id) else {
        return Ok(());
    };
    tauri::async_runtime::spawn_blocking(move || shell.close())
        .await
        .map_err(|error| error.to_string())
}

/// Ends shells a reloaded view left behind; the view calls it as it starts.
#[tauri::command]
pub async fn terminal_reset(app: tauri::AppHandle) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || end_all(&app))
        .await
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const WAIT: Duration = Duration::from_secs(10);

    impl Flow {
        /// Returns once output is held back, with all of it sent by then.
        fn wait_until_held(&self) {
            let (_state, timeout) = self
                .changed
                .wait_timeout_while(held(&self.state), WAIT, |state| {
                    state.undrawn <= UNDRAWN_LIMIT
                })
                .unwrap();
            assert!(!timeout.timed_out(), "never held back");
        }
    }

    struct Run {
        shell: Shell,
        events: mpsc::Receiver<ShellEvent>,
        seen: String,
    }

    impl Run {
        fn start(folder: &Path) -> Self {
            let mut command = CommandBuilder::new("/bin/sh");
            command.cwd(folder);
            let (send, events) = mpsc::channel();
            let shell = Shell::start(command, size(80, 24), move |event| {
                let _ = send.send(event);
            })
            .unwrap();
            Self {
                shell,
                events,
                seen: String::new(),
            }
        }

        fn line(&self, text: &str) {
            self.shell.write(format!("{text}\n").into_bytes());
        }

        /// What follows `mark` on its line, once the shell has printed it.
        fn after(&mut self, mark: &str) -> String {
            loop {
                if let Some((value, _)) = self
                    .seen
                    .split_once(mark)
                    .and_then(|(_, rest)| rest.split_once('\r'))
                {
                    return value.to_owned();
                }
                match self.events.recv_timeout(WAIT).expect("output") {
                    ShellEvent::Output(bytes) => {
                        self.shell.flow.drawn(bytes.len());
                        self.seen.push_str(&String::from_utf8_lossy(&bytes));
                    }
                    ShellEvent::Exit(code) => panic!("ended with {code}: {}", self.seen),
                }
            }
        }

        fn exit(&self) -> u32 {
            loop {
                if let ShellEvent::Exit(code) = self.events.recv_timeout(WAIT).expect("an end") {
                    return code;
                }
            }
        }
    }

    fn alive(pid: libc::pid_t) -> bool {
        // SAFETY: signal 0 only asks whether the process is there.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    #[test]
    fn a_shell_runs_in_its_folder_takes_a_new_size_and_reports_its_end() {
        let folder = tempfile::tempdir().unwrap();
        let folder = folder.path().canonicalize().unwrap();
        let mut run = Run::start(&folder);
        // The mark is split where it is typed, so the echo doesn't match.
        run.line("echo at'='$(pwd -P)");
        assert_eq!(run.after("at="), shown(&folder));
        run.shell.resize(size(101, 33)).unwrap();
        run.line("echo size'='$(stty size)");
        assert_eq!(run.after("size="), "33 101");
        run.line("exit 7");
        assert_eq!(run.exit(), 7);
    }

    #[test]
    fn a_shell_tells_what_runs_in_front_and_where_it_is() {
        let folder = tempfile::tempdir().unwrap();
        let folder = folder.path().canonicalize().unwrap();
        std::fs::create_dir(folder.join("inner")).unwrap();
        let mut run = Run::start(&folder);
        run.line("set -m; cd inner; echo at'='here");
        run.after("at=");
        let now = run.shell.now();
        assert_eq!(now.cwd, Some(shown(&folder.join("inner"))));
        assert!(now.program.is_some());
        // It prints once it runs in front, then waits for input.
        run.line(r#"awk 'BEGIN { print "up" "=" "yes" } { }'"#);
        assert_eq!(run.after("up="), "yes");
        assert_eq!(run.shell.now().program.as_deref(), Some("awk"));
        run.shell.close();
        assert_eq!(run.shell.now().cwd, None);
    }

    #[test]
    fn closing_a_shell_ends_a_job_that_ignores_the_hangup() {
        let folder = tempfile::tempdir().unwrap();
        let mut run = Run::start(folder.path());
        // Job control gives the job a process group apart from the shell's.
        run.line("set -m; (trap '' HUP; while :; do sleep 1; done) & echo job'='$!");
        let job: libc::pid_t = run.after("job=").parse().unwrap();
        assert!(alive(job));
        run.shell.close();
        assert!(members(run.shell.session).is_empty());
        assert!(!alive(job));
    }

    #[test]
    fn output_waits_for_the_view_to_draw_it() {
        let folder = tempfile::tempdir().unwrap();
        let run = Run::start(folder.path());
        run.line("yes");
        run.shell.flow.wait_until_held();
        let sent: usize = run
            .events
            .try_iter()
            .map(|event| match event {
                ShellEvent::Output(bytes) => bytes.len(),
                ShellEvent::Exit(code) => panic!("ended with {code}"),
            })
            .sum();
        assert!(sent > UNDRAWN_LIMIT, "stopped early, at {sent}");
        assert!(sent <= UNDRAWN_LIMIT + 16 * 1024, "ran on to {sent}");
        run.shell.flow.drawn(sent);
        assert!(run.events.recv_timeout(WAIT).is_ok());
        run.shell.close();
    }

    #[test]
    fn a_shell_gets_none_of_the_apps_own_variables() {
        let env = shell_env(
            [
                ("HOME", "/home"),
                ("GENTS_TOKEN", "x"),
                ("OSC7577_TOKEN", "y"),
            ]
            .map(|(name, value)| (name.into(), value.into())),
        );
        let names: Vec<_> = env.iter().filter_map(|(name, _)| name.to_str()).collect();
        assert_eq!(names, ["HOME", "LANG", "TERM", "COLORTERM", "TERM_PROGRAM"]);
    }

    #[test]
    fn a_yes_lasts_across_launches_until_it_is_taken_back() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("config").join("terminal-allowed");
        let launch = || Consent::new(path.clone());
        assert!(!launch().given());
        launch().take_back().unwrap();
        launch().give();
        let consent = launch();
        assert!(consent.given());
        consent.take_back().unwrap();
        assert!(!consent.given());
        assert!(!launch().given());
        std::fs::write(&path, "garbled").unwrap();
        assert!(!launch().given());
    }

    #[test]
    fn a_folder_that_is_gone_gives_the_home_folder() {
        let folder = tempfile::tempdir().unwrap();
        let there = folder.path().to_str().unwrap();
        let home = || PathBuf::from("/home");
        assert_eq!(start_folder(Some(there), home()), folder.path());
        for asked in [None, Some("/no/such/folder"), Some("relative")] {
            assert_eq!(start_folder(asked, home()), home());
        }
    }
}
