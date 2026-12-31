//! The status command of `shell.json`: the person's own, run as them and outside any agent's
//! tools.

use std::future::Future;
use std::io;
use std::process::{ExitStatus, Stdio};
use std::sync::mpsc::Sender;
use std::time::Duration;

use anyhow::{bail, ensure, Context};
use futures_util::FutureExt;
use gents_desktop_core::ansi::strip_ansi;
use gents_shell::source::{Input, Update};
use nuclei::io::{AsyncRead, AsyncReadExt};
use nuclei::process::Child;
use nuclei::sync::CancellationToken;

use super::bang::{Group, Groups};
#[cfg(unix)]
use crate::commands::chat::signal::signal_is_ignored;

/// The target of this module's records, which the system log takes.
pub(super) const LOG_TARGET: &str = module_path!();

/// How long a run has before it and all it started are ended.
pub(super) const TIMEOUT: Duration = Duration::from_secs(10);
/// How long the line is still read once the command ended, from what left its process group.
const DRAIN_GRACE: Duration = Duration::from_millis(200);
/// How much of the first line is kept: the bar shows far less, and escapes take the rest.
const LINE_BYTES: usize = 4096;

/// The command `shell.json` names for the status bar, and how long after a run ends the next
/// starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct StatusCommand {
    pub(super) command: String,
    pub(super) every: Duration,
}

/// Runs `status` now and again `every` after each run ends, telling what each run shows, until
/// `stop` is cancelled. A signal that ends the shell ends a running command first.
pub(super) async fn follow(
    status: StatusCommand,
    timeout: Duration,
    stop: CancellationToken,
    updates: Sender<Input>,
) {
    let mut ending = std::pin::pin!(ending_signal());
    let running = async {
        loop {
            let line = run(&status.command, timeout)
                .await
                .map_err(|error| {
                    tracing::warn!(
                        error = %format!("{error:#}"),
                        "the status command shows nothing"
                    );
                })
                .ok();
            let told = Input::Runtime(Update::CommandStatus(line));
            if updates.send(told).is_err() {
                return;
            }
            nuclei::time::sleep(status.every).await;
        }
    };
    nuclei::select! {
        () = running => {}
        () = stop.cancelled() => {}
        signal = &mut ending => return end_by(signal),
    }
    stop_heeding();
    // One delivered before the defaults were back.
    if let Some(signal) = ending.now_or_never() {
        end_by(signal);
    }
}

/// The first line `command` prints, without escapes, if it succeeds within `timeout`. A dropped
/// run kills everything the command started.
async fn run(command: &str, timeout: Duration) -> anyhow::Result<String> {
    let mut child = spawn(command).context("starting it")?;
    let group = Group::of(&child, &Groups::default());
    let mut line = Vec::new();
    let ran = nuclei::time::timeout(timeout, finish(&mut child, group, &mut line)).await;
    let Ok(status) = ran else {
        // The timeout dropped the run, which killed the group; this reaps its leader.
        let _ = child.wait().await;
        bail!("it ran past {timeout:?}");
    };
    let status = status.context("waiting for it")?;
    ensure!(status.success(), "it ended with {status}");
    shown(&line).context("it printed nothing")
}

fn spawn(command: &str) -> io::Result<Child> {
    #[cfg(not(windows))]
    let (shell, flag) = ("/bin/sh", "-c");
    #[cfg(windows)]
    let (shell, flag) = ("cmd", "/C");
    let mut spawned = nuclei::process::Command::new(shell);
    spawned
        .args([flag, command])
        // The shell's own folder is the agent's tree: nothing there may choose what runs.
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // A session of its own is a process group to end whole, with no terminal through which a
        // prompt could draw over the shell.
        // SAFETY: the closure only calls `setsid`, which is async-signal-safe.
        unsafe {
            spawned.as_std_mut().pre_exec(|| match libc::setsid() {
                -1 => Err(io::Error::last_os_error()),
                _ => Ok(()),
            });
        }
    }
    gents_store::native_spawn::spawn_nuclei(&mut spawned)
}

/// Waits for the command and ends what it left running, keeping its first line meanwhile.
async fn finish(child: &mut Child, group: Group, line: &mut Vec<u8>) -> io::Result<ExitStatus> {
    let stdout = child.stdout.take();
    let exited = CancellationToken::new();
    let waiting = async {
        let status = child.wait().await;
        drop(group);
        exited.cancel();
        status
    };
    let reading = async {
        let Some(mut stdout) = stdout else {
            return;
        };
        let drained = async {
            exited.cancelled().await;
            nuclei::time::sleep(DRAIN_GRACE).await;
        };
        nuclei::select! {
            () = first_line(&mut stdout, line) => {}
            () = drained => {}
        }
    };
    let (status, ()) = nuclei::join!(waiting, reading);
    status
}

/// Reads `stream` to its end, so its writer never blocks, keeping the start of its first line.
async fn first_line(stream: &mut (impl AsyncRead + Unpin), line: &mut Vec<u8>) {
    let mut buf = [0; 1024];
    let mut whole = false;
    while let Ok(read @ 1..) = stream.read(&mut buf).await {
        if whole {
            continue;
        }
        let end = buf[..read].iter().position(|byte| *byte == b'\n');
        let part = &buf[..end.unwrap_or(read)];
        line.extend_from_slice(&part[..part.len().min(LINE_BYTES - line.len())]);
        whole = end.is_some() || line.len() == LINE_BYTES;
    }
}

/// `line` as the bar shows it, if anything is left to show.
fn shown(line: &[u8]) -> Option<String> {
    let text = strip_ansi(&String::from_utf8_lossy(line)).replace('\t', " ");
    let text: String = text.chars().filter(|c| !c.is_control()).collect();
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// Resolves with the signal about to end the shell: its terminal hanging up, or a request to
/// terminate. It listens from the call on.
#[cfg(unix)]
fn ending_signal() -> impl Future<Output = i32> {
    use nuclei::signal::unix::{signal, Signal, SignalKind};

    let listen = |number: i32, kind: SignalKind| {
        let heeded = !signal_is_ignored(number);
        let listening = heeded.then(|| signal(kind).ok()).flatten();
        (number, listening)
    };
    let hangup = listen(libc::SIGHUP, SignalKind::hangup());
    let terminate = listen(libc::SIGTERM, SignalKind::terminate());
    async fn received((number, listening): (i32, Option<Signal>)) -> i32 {
        if let Some(mut listening) = listening {
            if listening.recv().await.is_some() {
                return number;
            }
        }
        std::future::pending().await
    }
    async move {
        nuclei::select! {
            number = received(hangup) => number,
            number = received(terminate) => number,
        }
    }
}

#[cfg(not(unix))]
fn ending_signal() -> impl Future<Output = i32> {
    std::future::pending()
}

/// Gives the ending signals their defaults back. nuclei's handler for a signal stays installed
/// for the life of the process and, with nobody listening, would swallow it.
fn stop_heeding() {
    #[cfg(unix)]
    for signal in [libc::SIGHUP, libc::SIGTERM] {
        if !signal_is_ignored(signal) {
            restore_default(signal);
        }
    }
}

#[cfg(unix)]
fn restore_default(signal: i32) {
    // SAFETY: restoring a signal's default reads no memory.
    unsafe {
        libc::signal(signal, libc::SIG_DFL);
    }
}

/// Ends the shell as `signal` would have, had nothing listened for it.
fn end_by(signal: i32) {
    #[cfg(unix)]
    {
        restore_default(signal);
        // SAFETY: raising a signal reads no memory.
        unsafe {
            libc::raise(signal);
        }
    }
    #[cfg(not(unix))]
    let _ = signal;
}

#[cfg(all(test, unix))]
mod tests {
    use std::io::{BufRead, BufReader};
    use std::os::unix::process::ExitStatusExt;
    use std::path::{Path, PathBuf};
    use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
    use std::sync::{Arc, Mutex};

    use gents_shell::app::App;
    use gents_shell::keys::KeySet;
    use gents_shell::source::{Connection, Intent};
    use gents_store::test_support::STALL_CEILING;
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use serde_json::json;

    use super::*;
    use crate::commands::shell::{prefs, SYSTEM_LOG_TARGETS};

    /// A wait between runs, or a timeout, that no test reaches.
    const NEVER: Duration = Duration::from_secs(3600);

    fn read_status(home: &Path) -> Option<StatusCommand> {
        prefs::read_status(home, || {})
    }

    fn app() -> (App, Receiver<Intent>) {
        let (intents, intended) = channel();
        let mut app = App::connected(KeySet::Vim, 132, 36, intents);
        app.apply(Update::Connection(Connection::Ready));
        (app, intended)
    }

    /// The status bar as drawn.
    fn bar(app: &App) -> String {
        let area = Rect::new(0, 0, 132, 1);
        let mut row = Buffer::empty(area);
        gents_shell::draw::status::draw(app, area, &mut row);
        row.content().iter().map(|cell| cell.symbol()).collect()
    }

    fn every(command: &str, every: Duration) -> StatusCommand {
        StatusCommand {
            command: command.to_string(),
            every,
        }
    }

    /// What the next run to end tells.
    async fn next(inputs: Receiver<Input>) -> (Option<String>, Receiver<Input>) {
        let (told, inputs) =
            nuclei::task::spawn_blocking(move || (inputs.recv_timeout(STALL_CEILING), inputs))
                .await;
        match told.expect("a run ends") {
            Input::Runtime(Update::CommandStatus(line)) => (line, inputs),
            other => panic!("{other:?}"),
        }
    }

    /// What `command`'s first run tells.
    async fn first_run(command: &str, timeout: Duration) -> Option<String> {
        let (updates, inputs) = channel();
        let stop = CancellationToken::new();
        let watching = async {
            let (line, _inputs) = next(inputs).await;
            stop.cancel();
            line
        };
        let following = follow(every(command, NEVER), timeout, stop.clone(), updates);
        let ((), line) = nuclei::join!(following, watching);
        line
    }

    /// A named pipe that a command and all it starts hold open as they inherit it.
    struct Held {
        _folder: tempfile::TempDir,
        path: PathBuf,
        lines: Receiver<String>,
    }

    impl Held {
        /// Read on a thread of its own, which stays behind if a process never lets go.
        fn new() -> Self {
            let folder = tempfile::tempdir().unwrap();
            let path = folder.path().join("held");
            let name = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
            // SAFETY: `name` is a C string that outlives the call.
            assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
            let (read, lines) = channel();
            let pipe = path.clone();
            std::thread::spawn(move || {
                let pipe = BufReader::new(std::fs::File::open(pipe).unwrap());
                for line in pipe.lines() {
                    let _ = read.send(line.unwrap());
                }
            });
            Held {
                _folder: folder,
                path,
                lines,
            }
        }

        /// A command that opens the pipe, writes `$$` to it, then runs `rest`.
        fn by(&self, rest: &str) -> String {
            format!("exec 3>'{}'; echo $$ >&3; {rest}", self.path.display())
        }

        /// A command that writes `$$` once all it starts is running, then waits. A group kill
        /// can miss a process being forked, so a test that ends the run on the line asks this.
        fn running(pipe: &Path) -> String {
            format!(
                "exec 3>'{}'; sleep 1009 & sleep 1009 & echo $$ >&3; wait",
                pipe.display()
            )
        }

        /// The next line written, or `None` once every process holding the pipe is gone.
        async fn line(self) -> (Option<String>, Self) {
            nuclei::task::spawn_blocking(move || match self.lines.recv_timeout(STALL_CEILING) {
                Ok(line) => (Some(line), self),
                Err(RecvTimeoutError::Disconnected) => (None, self),
                Err(RecvTimeoutError::Timeout) => panic!("a process still holds the pipe"),
            })
            .await
        }

        /// Checks that the command ran, and that nothing it started is left.
        async fn all_gone(self) {
            let (started, held) = self.line().await;
            assert!(started.is_some(), "the command opened the pipe");
            assert_eq!(held.line().await.0, None);
        }
    }

    #[test]
    fn the_command_is_read_from_shell_json() {
        let home = tempfile::tempdir().unwrap();
        let file = home.path().join("shell.json");
        assert_eq!(read_status(home.path()), None, "no file");
        for (contents, read) in [
            (json!({"status": {"command": "df -h"}}), Some(("df -h", 60))),
            (
                json!({"keys": "vim", "status": {"command": "df -h", "every_secs": 30}}),
                Some(("df -h", 30)),
            ),
            (
                json!({"status": {"command": "a", "every_secs": 1}}),
                Some(("a", 5)),
            ),
            (
                json!({"status": {"command": "a", "every_secs": "30"}}),
                Some(("a", 60)),
            ),
            (
                json!({"status": {"command": "a", "every_secs": -30}}),
                Some(("a", 60)),
            ),
            (json!({"status": {"command": "  "}}), None),
            (json!({"status": {"command": 7}}), None),
            (json!({"status": "df -h"}), None),
            (json!({"keys": "vim"}), None),
            (json!([1]), None),
        ] {
            std::fs::write(&file, contents.to_string()).unwrap();
            let read = read.map(|(command, secs)| every(command, Duration::from_secs(secs)));
            assert_eq!(read_status(home.path()), read, "{contents}");
        }
        std::fs::write(&file, "not json").unwrap();
        assert_eq!(read_status(home.path()), None);

        std::fs::write(&file, json!({"status": {"command": "a"}}).to_string()).unwrap();
        std::fs::rename(&file, home.path().join("Shell.json")).unwrap();
        // What a case-insensitive volume opens as `shell.json`.
        let opened = json!({"status": {"command": "a"}});
        assert_eq!(
            prefs::status_in(home.path(), &opened, || {}),
            None,
            "only `shell.json` names one"
        );
    }

    #[nuclei::test]
    async fn each_run_s_first_line_takes_the_bar_until_the_next() {
        let home = tempfile::tempdir().unwrap();
        let runs = home.path().join("runs");
        let command = format!(
            "echo x >> '{runs}'; printf '\\033[31mrun %s\\033(B\\033[0m\\tof\\r many\\nsecond\\n' \
             $(grep -c x '{runs}')",
            runs = runs.display()
        );
        let saved = json!({"status": {"command": command}});
        std::fs::write(home.path().join("shell.json"), saved.to_string()).unwrap();
        let status = StatusCommand {
            every: Duration::from_millis(1),
            ..read_status(home.path()).unwrap()
        };
        let (updates, inputs) = channel();
        let stop = CancellationToken::new();
        let watching = async {
            let (mut app, _intended) = app();
            let (first, inputs) = next(inputs).await;
            app.apply(Update::CommandStatus(first));
            let shown = bar(&app);
            assert!(shown.contains("run 1 of many · runtime ready"), "{shown}");
            let (second, _inputs) = next(inputs).await;
            app.apply(Update::CommandStatus(second));
            let shown = bar(&app);
            assert!(shown.contains("run 2 of many · runtime ready"), "{shown}");
            assert!(
                !shown.contains("run 1") && !shown.contains("second"),
                "{shown}"
            );
            stop.cancel();
        };
        nuclei::join!(follow(status, TIMEOUT, stop.clone(), updates), watching);
    }

    #[nuclei::test]
    async fn a_run_that_fails_or_prints_nothing_leaves_the_bar_as_without_the_command() {
        let (mut app, _intended) = app();
        let without = bar(&app);
        for command in [
            "echo partial; exit 3",
            "true",
            "printf '\\033[0m \\t \\n'; echo second",
        ] {
            app.apply(Update::CommandStatus(Some("before".to_string())));
            app.apply(Update::CommandStatus(first_run(command, TIMEOUT).await));
            assert_eq!(bar(&app), without, "{command}");
        }
    }

    #[nuclei::test]
    async fn a_run_keeps_a_bounded_first_line_and_starts_in_no_agent_folder() {
        let long = "head -c 100000 /dev/zero | tr '\\0' x; echo; echo more";
        assert_eq!(first_run(long, TIMEOUT).await, Some("x".repeat(LINE_BYTES)));
        assert_eq!(first_run("pwd", TIMEOUT).await.as_deref(), Some("/"));
    }

    #[nuclei::test]
    async fn a_hung_run_is_ended_with_everything_it_started() {
        let held = Held::new();
        let command = held.by("echo partial; sleep 1009 & sleep 1009");
        assert_eq!(first_run(&command, Duration::from_secs(2)).await, None);
        held.all_gone().await;
    }

    #[nuclei::test]
    async fn what_a_finished_run_left_running_is_ended() {
        let held = Held::new();
        let command = held.by("sleep 1009 & echo done");
        assert_eq!(first_run(&command, TIMEOUT).await.as_deref(), Some("done"));
        held.all_gone().await;
    }

    #[nuclei::test]
    async fn closing_the_shell_ends_a_running_command_which_had_no_terminal() {
        let held = Held::new();
        let status = every(&Held::running(&held.path), NEVER);
        let (updates, _inputs) = channel();
        let stop = CancellationToken::new();
        let closing = async {
            let (leader, held) = held.line().await;
            let leader: i32 = leader.unwrap().parse().unwrap();
            // SAFETY: `getsid` reads no memory.
            assert_eq!(unsafe { libc::getsid(leader) }, leader, "its own session");
            stop.cancel();
            held
        };
        let following = follow(status, NEVER, stop.clone(), updates);
        let both = async { nuclei::join!(following, closing) };
        let ((), held) = nuclei::time::timeout(STALL_CEILING, both)
            .await
            .expect("closing ends the run");
        assert_eq!(held.line().await.0, None);
    }

    #[nuclei::test]
    async fn a_hangup_ends_a_running_command_before_it_ends_the_shell() {
        const PIPE: &str = "GENTS_TEST_STATUS_HANGUP_PIPE";
        // The test binary run again stands for the shell the terminal hangs up.
        if let Some(pipe) = std::env::var_os(PIPE) {
            let command = Held::running(Path::new(&pipe));
            let (updates, _inputs) = channel();
            let stop = CancellationToken::new();
            follow(every(&command, NEVER), NEVER, stop, updates).await;
            return;
        }
        let held = Held::new();
        let mut shell = run_again("a_hangup_ends_a_running_command_before_it_ends_the_shell");
        shell.env(PIPE, &held.path);
        let mut shell = gents_store::native_spawn::spawn_nuclei(&mut shell).unwrap();
        let (started, held) = held.line().await;
        assert!(started.is_some(), "the command runs");
        let pid = i32::try_from(shell.id()).unwrap();
        // SAFETY: signalling the child spawned above, which is not reaped yet.
        assert_eq!(unsafe { libc::kill(pid, libc::SIGHUP) }, 0);
        let ended = nuclei::time::timeout(STALL_CEILING, shell.wait())
            .await
            .expect("the hangup ends the shell")
            .unwrap();
        assert_eq!(ended.signal(), Some(libc::SIGHUP), "{ended:?}");
        assert_eq!(held.line().await.0, None);
    }

    /// The test binary run again as `test`, for what only a process of its own shows.
    fn run_again(test: &str) -> nuclei::process::Command {
        let module = module_path!().split_once("::").unwrap().1;
        let mut shell = nuclei::process::Command::new(std::env::current_exe().unwrap());
        shell
            .args(["--exact", &format!("{module}::{test}")])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        shell
    }

    /// The targets of the warnings and errors this crate logs.
    #[derive(Clone, Default)]
    struct Warned(Arc<Mutex<Vec<&'static str>>>);

    impl tracing::Subscriber for Warned {
        fn enabled(&self, record: &tracing::Metadata<'_>) -> bool {
            *record.level() <= tracing::Level::WARN
                && record.target().starts_with(env!("CARGO_CRATE_NAME"))
        }
        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            self.0.lock().unwrap().push(event.metadata().target());
        }
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }

    #[nuclei::test]
    async fn the_system_log_is_given_the_targets_the_status_warnings_carry() {
        const CHILD: &str = "GENTS_TEST_STATUS_LOG_CHILD";
        /// The exit of a run that got through its assertions.
        const PASSED: i32 = 7;
        // A process of its own, whose one subscriber no other test's records reach.
        if std::env::var_os(CHILD).is_some() {
            let warned = Warned::default();
            tracing::subscriber::set_global_default(warned.clone()).unwrap();
            assert_eq!(first_run("exit 3", TIMEOUT).await, None);
            let home = tempfile::tempdir().unwrap();
            let opened = json!({"status": {"command": "a"}});
            assert_eq!(prefs::status_in(home.path(), &opened, || {}), None);
            assert_eq!(*warned.0.lock().unwrap(), SYSTEM_LOG_TARGETS);
            std::process::exit(PASSED);
        }
        let mut shell = run_again("the_system_log_is_given_the_targets_the_status_warnings_carry");
        shell.env(CHILD, "1");
        let mut shell = gents_store::native_spawn::spawn_nuclei(&mut shell).unwrap();
        let ended = nuclei::time::timeout(STALL_CEILING, shell.wait())
            .await
            .expect("the run ends")
            .unwrap();
        assert_eq!(ended.code(), Some(PASSED), "{ended:?}");
    }

    #[nuclei::test]
    async fn a_shell_done_following_ends_on_the_signals_it_would_have_without_a_command() {
        const IGNORED: &str = "GENTS_TEST_STATUS_IGNORED_SIGNAL";
        if let Ok(ignored) = std::env::var(IGNORED) {
            let ignored: i32 = ignored.parse().unwrap();
            for signal in [libc::SIGHUP, libc::SIGTERM] {
                let at_start = if signal == ignored {
                    libc::SIG_IGN
                } else {
                    libc::SIG_DFL
                };
                // SAFETY: setting a disposition reads no memory.
                unsafe { libc::signal(signal, at_start) };
            }
            let (updates, _inputs) = channel();
            let stop = CancellationToken::new();
            stop.cancel();
            follow(every("true", NEVER), NEVER, stop, updates).await;
            for signal in [libc::SIGHUP, libc::SIGTERM] {
                // SAFETY: raising a signal reads no memory.
                unsafe { libc::raise(signal) };
            }
            return;
        }
        for (ignored, ends) in [(0, libc::SIGHUP), (libc::SIGHUP, libc::SIGTERM)] {
            let mut shell = run_again(
                "a_shell_done_following_ends_on_the_signals_it_would_have_without_a_command",
            );
            shell.env(IGNORED, ignored.to_string());
            let mut shell = gents_store::native_spawn::spawn_nuclei(&mut shell).unwrap();
            let ended = nuclei::time::timeout(STALL_CEILING, shell.wait())
                .await
                .expect("the shell ends")
                .unwrap();
            assert_eq!(ended.signal(), Some(ends), "ignoring {ignored}: {ended:?}");
        }
    }
}
