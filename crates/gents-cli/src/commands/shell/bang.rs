//! `!` commands from the shell's message box: each runs as the user, in the working folder and
//! outside the agent's tools, and its output is told as it comes. Only the box starts one.

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::sync::mpsc::Sender;
#[cfg(unix)]
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

#[cfg(unix)]
use gents_session::exec::ownership::group_has_live_member;
use gents_shell::source::{Input, ShellEnd, Update};
use nuclei::io::{AsyncRead, AsyncReadExt};
use nuclei::process::Child;
use nuclei::sync::CancellationToken;

/// How long a stopped command has after its interrupt before it is killed.
const STOP_GRACE: Duration = Duration::from_secs(3);
/// How long output still arrives once the command exited, from what it left running with its
/// output open.
const DRAIN_GRACE: Duration = Duration::from_millis(200);
/// How long the commands still running have to end after the shell closes and hangs them up.
const HANGUP_GRACE: Duration = Duration::from_secs(1);
/// How long a group is killed for before what is left of it is given up on.
#[cfg(unix)]
const KILL_BOUND: Duration = Duration::from_secs(1);
/// The pause between two kills of a group, for what the first one reached to exit.
#[cfg(unix)]
const KILL_PAUSE: Duration = Duration::from_millis(2);
/// The pause between two looks at whether a group is still held.
#[cfg(unix)]
const HELD_PAUSE: Duration = Duration::from_millis(20);
/// How long a killed leader has to die before its run stops waiting to reap it.
const REAP_BOUND: Duration = Duration::from_secs(1);
const CHUNK: usize = 8 * 1024;
const NO_FOLDER: &str = "no working folder to run it in";
const OUTLIVED: &str = "it outlived its kill";
const CLOSING: &str = "the shell is closing";

/// The target of this module's records, which the system log takes: they name process ids, never
/// a command or its output.
pub(super) const LOG_TARGET: &str = module_path!();

/// The user's shell, with the flags that run a script after their login setup.
fn user_shell() -> (OsString, &'static [&'static str]) {
    #[cfg(windows)]
    return (OsString::from("cmd"), &["/C"]);
    #[cfg(not(windows))]
    {
        let shell = std::env::var_os("SHELL").filter(|shell| !shell.is_empty());
        (shell.unwrap_or_else(|| OsString::from("/bin/sh")), &["-lc"])
    }
}

/// Runs `command` as the user in `tree`, telling its output and then how it ended as run `id`,
/// until it ends or `stop` is cancelled.
pub(super) async fn run(
    tree: Option<&Path>,
    id: u64,
    command: &str,
    stop: CancellationToken,
    groups: &Groups,
    updates: &Sender<Input>,
) {
    let (shell, flags) = user_shell();
    let how = Shell {
        shell: &shell,
        flags,
        groups,
        stop_grace: STOP_GRACE,
    };
    run_with(how, tree, id, command, stop, updates).await;
}

/// What a command runs under, and where its process group is recorded while it runs.
struct Shell<'a> {
    shell: &'a OsStr,
    flags: &'a [&'a str],
    groups: &'a Groups,
    /// How long a stopped command has after its interrupt before it is killed.
    stop_grace: Duration,
}

async fn run_with(
    how: Shell<'_>,
    tree: Option<&Path>,
    id: u64,
    command: &str,
    stop: CancellationToken,
    updates: &Sender<Input>,
) {
    let Shell {
        shell,
        flags,
        groups,
        stop_grace,
    } = how;
    let started = Instant::now();
    let tell = |cwd: Option<&Path>, end: ShellEnd, took: Duration| {
        let update = Update::ShellEnded {
            id,
            cwd: cwd.map(|cwd| cwd.display().to_string()),
            end,
            duration_ms: u64::try_from(took.as_millis()).unwrap_or(u64::MAX),
        };
        let _ = updates.send(Input::Runtime(update));
    };
    let Some(tree) = tree else {
        return tell(
            None,
            ShellEnd::Failed(NO_FOLDER.to_string()),
            Duration::ZERO,
        );
    };
    // `group` is bound after `child`, so dropped before it: a run given up on signals its group
    // while the leader is unreaped.
    let (mut child, mut group) = match groups.start(|| spawn(shell, flags, tree, command)).await {
        Ok(Some(started)) => started,
        Ok(None) => {
            let why = ShellEnd::Failed(CLOSING.to_string());
            return tell(Some(tree), why, Duration::ZERO);
        }
        Err(error) => {
            let why = format!("could not start {}: {error}", shell.to_string_lossy());
            return tell(Some(tree), ShellEnd::Failed(why), started.elapsed());
        }
    };
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    let exited = CancellationToken::new();
    let waiting = async {
        let ended = nuclei::select! {
            ended = wait(&mut child, &mut group, &stop, stop_grace) => ended,
            () = groups.given_up.cancelled() => ShellEnd::Failed(OUTLIVED.to_string()),
        };
        exited.cancel();
        (ended, started.elapsed())
    };
    let reading = read_until_drained(stdout, stderr, id, updates, &exited);
    let ((ended, took), ()) = nuclei::join!(waiting, reading);
    tell(Some(tree), ended, took);
}

fn spawn(shell: &OsStr, flags: &[&str], tree: &Path, command: &str) -> io::Result<Child> {
    let mut spawned = nuclei::process::Command::new(shell);
    spawned
        .args(flags)
        .arg(command)
        .current_dir(tree)
        .env("GENTS_SHELL", "1")
        .env("PAGER", "cat")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        spawned.as_std_mut().process_group(0);
    }
    gents_store::native_spawn::spawn_nuclei(&mut spawned)
}

/// How the command ended: by itself, or once stopped, after its interrupt or else its kill.
async fn wait(
    child: &mut Child,
    group: &mut Group,
    stop: &CancellationToken,
    stop_grace: Duration,
) -> ShellEnd {
    let watched = nuclei::select! {
        watched = group.leader_exit(child) => Some(watched),
        () = stop.cancelled() => None,
    };
    let stopped = watched.is_none();
    match watched {
        Some(Ok(())) => {}
        Some(Err(error)) => {
            end_running(child, group).await;
            return ShellEnd::Failed(format!("waiting for it failed: {error}"));
        }
        None => {
            group.interrupt(child);
            let left = nuclei::time::timeout(stop_grace, group.leader_exit(child)).await;
            if !matches!(left, Ok(Ok(()))) {
                end_running(child, group).await;
                return ShellEnd::Stopped;
            }
        }
    }
    group.release().await;
    ended(child.wait().await, stopped)
}

/// Ends the group of a leader that may still run, and reaps the leader.
async fn end_running(child: &mut Child, group: &mut Group) {
    group.end(child).await;
    group.release().await;
    reap_within(child, REAP_BOUND).await;
}

/// Reaps a killed leader, waiting at most `bound`: one in uninterruptible sleep, as `df` on a
/// dead network mount, does not die of its kill. Dropping `child` leaves its reap to nuclei,
/// which reaps it once it dies.
async fn reap_within(child: &mut Child, bound: Duration) {
    if nuclei::time::timeout(bound, child.wait()).await.is_err() {
        tracing::warn!(pid = child.id(), "a command outlived its kill");
    }
}

fn ended(status: io::Result<ExitStatus>, stopped: bool) -> ShellEnd {
    match status {
        _ if stopped => ShellEnd::Stopped,
        Ok(status) => ShellEnd::Exited(status.code()),
        Err(error) => ShellEnd::Failed(format!("waiting for it failed: {error}")),
    }
}

/// Tells stdout and stderr as they come, until both close or the drain after the exit passes.
async fn read_until_drained<O, E>(
    stdout: Option<O>,
    stderr: Option<E>,
    id: u64,
    updates: &Sender<Input>,
    exited: &CancellationToken,
) where
    O: AsyncRead + Unpin,
    E: AsyncRead + Unpin,
{
    let both = async {
        nuclei::join!(pump(stdout, id, updates), pump(stderr, id, updates));
    };
    let drained = async {
        exited.cancelled().await;
        nuclei::time::sleep(DRAIN_GRACE).await;
    };
    nuclei::select! {
        () = both => {},
        () = drained => {},
    }
}

async fn pump<R>(stream: Option<R>, id: u64, updates: &Sender<Input>)
where
    R: AsyncRead + Unpin,
{
    let Some(mut stream) = stream else {
        return;
    };
    let mut buf = vec![0; CHUNK];
    while let Ok(read @ 1..) = stream.read(&mut buf).await {
        let bytes = buf[..read].to_vec();
        let _ = updates.send(Input::Runtime(Update::ShellOutput { id, bytes }));
    }
}

/// The process groups of the `!` commands running, shared by every source a shell opens: when
/// the shell closes, the runtime would wait for their runs, and their children would outlive it.
#[derive(Clone, Default)]
pub(super) struct Groups {
    #[cfg(unix)]
    recorded: Arc<Mutex<Recorded>>,
    /// Cancelled once `end_all` has killed a group and its run still has not let it go: its
    /// leader outlives the kill, and the run is not to wait for it.
    given_up: CancellationToken,
}

#[cfg(unix)]
#[derive(Default)]
struct Recorded {
    pgids: Vec<i32>,
    /// The spawns under way, whose groups are not in `pgids` yet.
    spawning: usize,
    closing: Closing,
}

#[cfg(unix)]
impl Recorded {
    fn record(&mut self, child: &Child) -> Option<i32> {
        let pgid = i32::try_from(child.id()).ok();
        self.pgids.extend(pgid);
        pgid
    }

    fn forget(&mut self, pgid: i32) {
        self.pgids.retain(|&running| running != pgid);
    }

    /// Whether no command runs or is being spawned.
    fn idle(&self) -> bool {
        self.pgids.is_empty() && self.spawning == 0
    }

    /// Decides and forgets under one lock, so the close decided on is the close at the forget.
    fn let_go(&mut self, pgid: i32, lives: bool) -> LetGo {
        let decided = self.closing.let_go(lives);
        if decided == LetGo::Forgotten {
            self.forget(pgid);
        }
        decided
    }
}

/// Lean `ClientShell.CommandGroup.Closing`.
#[cfg(unix)]
#[derive(Default, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    test,
    derive(Debug, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
enum Closing {
    #[default]
    No,
    HungUp,
    Killing,
}

#[cfg(unix)]
impl Closing {
    /// Lean `ClientShell.CommandGroup.admits`.
    fn admits(self) -> bool {
        self == Closing::No
    }

    /// Lean `ClientShell.CommandGroup.letGo`.
    fn let_go(self, lives: bool) -> LetGo {
        match self {
            Closing::No => LetGo::Forgotten,
            Closing::HungUp if lives => LetGo::Held,
            Closing::HungUp => LetGo::Forgotten,
            Closing::Killing => LetGo::Kill,
        }
    }
}

/// Lean `ClientShell.CommandGroup.LetGo`.
#[cfg(unix)]
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    test,
    derive(Debug, serde::Serialize),
    serde(rename_all = "snake_case")
)]
enum LetGo {
    Forgotten,
    Held,
    Kill,
}

impl Groups {
    #[cfg(unix)]
    fn recorded(&self) -> std::sync::MutexGuard<'_, Recorded> {
        self.recorded.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Spawns a command and records its group, or does neither once `end_all` has begun. The
    /// spawn runs unlocked, as one from a dead mount blocks, and `end_all` waits for it: a group
    /// recorded after `end_all` began is ended whole here.
    async fn start(
        &self,
        spawn: impl FnOnce() -> io::Result<Child>,
    ) -> io::Result<Option<(Child, Group)>> {
        #[cfg(unix)]
        {
            let mut recorded = self.recorded();
            if !recorded.closing.admits() {
                return Ok(None);
            }
            recorded.spawning += 1;
        }
        let spawned = spawn();
        #[cfg(unix)]
        let (mut child, mut group, late) = {
            let mut recorded = self.recorded();
            recorded.spawning -= 1;
            let child = spawned?;
            let pgid = recorded.record(&child);
            let late = !recorded.closing.admits();
            // Under the lock, so the group is signalled even if its run goes no further.
            if let Some(pgid) = pgid.filter(|_| late) {
                signal(pgid, libc::SIGKILL);
            }
            let group = Group {
                pgid,
                groups: self.clone(),
            };
            (child, group, late)
        };
        #[cfg(unix)]
        if late {
            end_running(&mut child, &mut group).await;
            return Ok(None);
        }
        #[cfg(not(unix))]
        let (child, group) = (spawned?, Group {});
        Ok(Some((child, group)))
    }

    /// Hangs up every command still running, once, as closing a terminal does. Kills the groups
    /// with a process still running `HANGUP_GRACE` later, their leader or not, and gives up on
    /// the runs that still have not let their group go twice `KILL_BOUND` after that. A command
    /// being spawned is waited for within the same bounds, and ended by its run.
    pub(super) async fn end_all(&self) {
        self.end_all_within(HANGUP_GRACE).await;
    }

    async fn end_all_within(&self, grace: Duration) {
        #[cfg(unix)]
        {
            self.signal_all(Closing::HungUp, libc::SIGHUP);
            self.emptied(grace).await;
            self.signal_all(Closing::Killing, libc::SIGKILL);
            // A run sees its leader exit, then ends its group whole, for up to `KILL_BOUND`,
            // before it forgets it.
            self.emptied(KILL_BOUND * 2).await;
            if !self.recorded().pgids.is_empty() {
                self.given_up.cancel();
            }
        }
        #[cfg(not(unix))]
        let _ = grace;
    }

    /// Signals every group recorded, under the lock its run forgets it under, so none is reaped.
    #[cfg(unix)]
    fn signal_all(&self, closing: Closing, number: i32) {
        let mut recorded = self.recorded();
        recorded.closing = closing;
        for &pgid in &recorded.pgids {
            signal(pgid, number);
        }
    }

    #[cfg(unix)]
    async fn emptied(&self, bound: Duration) {
        let deadline = Instant::now() + bound;
        while !self.recorded().idle() && Instant::now() < deadline {
            nuclei::time::sleep(HELD_PAUSE).await;
        }
    }

    /// Forgets `pgid`, unless the close holds it or is killing. `vacated` reads the whole process
    /// list, so it runs unlocked and off the runtime threads: only this group's run reaps its
    /// leader, so the id stays this group's meanwhile.
    #[cfg(unix)]
    async fn let_go(&self, pgid: i32, vacated: impl FnOnce(i32) -> bool + Send + 'static) -> LetGo {
        // Taken to live, so that only a group a live process would hold is looked at.
        let decided = self.recorded().let_go(pgid, true);
        if decided != LetGo::Held {
            return decided;
        }
        // `vacated` reads the whole process list, so it runs unlocked and off the runtime
        // threads: only this group's run reaps its leader, so the id stays this group's meanwhile.
        let lives = !nuclei::task::spawn_blocking(move || vacated(pgid)).await;
        self.recorded().let_go(pgid, lives)
    }

    #[cfg(unix)]
    fn forget(&self, pgid: i32) {
        self.recorded().forget(pgid);
    }
}

/// Whether no process of the group runs, exited ones aside. Read twice: a member may fork and
/// exit between a read's list of the group and its look at that member.
#[cfg(unix)]
fn vacated(pgid: i32) -> bool {
    (0..2).all(|_| group_has_live_member(pgid) == Some(false))
}

/// The command's process group, recorded in `Groups` while its leader is unreaped: until then
/// the id is this group's and no other's, so `release` comes before the reap. A run dropped
/// without it kills the group once, which a process being forked at that moment outlives.
pub(super) struct Group {
    #[cfg(unix)]
    pgid: Option<i32>,
    #[cfg(unix)]
    groups: Groups,
}

impl Group {
    pub(super) fn of(child: &Child, groups: &Groups) -> Group {
        #[cfg(not(unix))]
        let _ = (child, groups);
        Group {
            #[cfg(unix)]
            pgid: groups.recorded().record(child),
            #[cfg(unix)]
            groups: groups.clone(),
        }
    }

    /// Resolves once the leader has exited. On unix it is left unreaped, where `Child::wait`
    /// would reap it and free its id.
    pub(super) async fn leader_exit(&self, child: &mut Child) -> io::Result<()> {
        #[cfg(unix)]
        {
            use nuclei::signal::unix::{signal, SignalKind};

            // Listening before the first look: an exit after a look raises `SIGCHLD`.
            let mut exits = signal(SignalKind::child())?;
            let pid = child.id();
            while !has_exited(pid)? {
                exits.recv().await;
            }
            Ok(())
        }
        #[cfg(not(unix))]
        child.wait().await.map(drop)
    }

    /// Interrupts the whole group, as ctrl-c in a terminal would.
    fn interrupt(&self, child: &mut Child) {
        #[cfg(unix)]
        {
            let _ = child;
            if let Some(pgid) = self.pgid {
                signal(pgid, libc::SIGINT);
            }
        }
        #[cfg(not(unix))]
        let _ = child.start_kill();
    }

    /// Kills the group until no process of it is left, and the leader with it.
    pub(super) async fn end(&self, child: &mut Child) {
        #[cfg(unix)]
        if let Some(pgid) = self.pgid {
            kill_whole(pgid).await;
        }
        let _ = child.start_kill();
    }

    /// Forgets the group, which is not signalled after: call it once the leader has exited or
    /// the group was ended, and before reaping the leader. While the shell closes, what the
    /// leader left running holds the group until it ends or `end_all` kills.
    pub(super) async fn release(&mut self) {
        #[cfg(unix)]
        self.release_with(vacated).await;
    }

    /// `release`, looking at a held group with `vacated`.
    #[cfg(unix)]
    async fn release_with(&mut self, vacated: impl Fn(i32) -> bool + Clone + Send + 'static) {
        if let Some(pgid) = self.pgid {
            loop {
                match self.groups.let_go(pgid, vacated.clone()).await {
                    LetGo::Forgotten => break,
                    LetGo::Held => nuclei::time::sleep(HELD_PAUSE).await,
                    LetGo::Kill => {
                        kill_whole(pgid).await;
                        self.groups.forget(pgid);
                        break;
                    }
                }
            }
            self.pgid = None;
        }
    }
}

#[cfg(unix)]
impl Drop for Group {
    fn drop(&mut self) {
        if let Some(pgid) = self.pgid.take() {
            signal(pgid, libc::SIGKILL);
            self.groups.forget(pgid);
        }
    }
}

/// True if a process of the group was there to take `signal`.
#[cfg(unix)]
fn signal(pgid: i32, signal: i32) -> bool {
    // SAFETY: `kill` reads no memory; a group already gone answers ESRCH.
    unsafe { libc::kill(-pgid, signal) == 0 }
}

/// Kills the group until no process of it is left, or `KILL_BOUND` passes. Its leader must be
/// unreaped throughout. `proofs/tla/ProcessGroupEnd.tla` models it.
///
/// External premise: on macOS a group's signal can miss a child a member is forking, and `kill`
/// fails once no member is left to take it, unreaped exited ones not counting. Linux fails the
/// fork of a signalled process or signals its child too, so one kill reaches all.
#[cfg(unix)]
async fn kill_whole(pgid: i32) {
    let reached = signal(pgid, libc::SIGKILL);
    if !cfg!(target_os = "macos") {
        return;
    }
    // A member reached forks no more, so a child that missed one kill is there for a later one.
    // One kill that reaches nobody may still have listed the members before such a fork ended.
    let mut quiet = u8::from(!reached);
    let deadline = Instant::now() + KILL_BOUND;
    while quiet < 2 {
        if Instant::now() >= deadline {
            tracing::warn!(pgid, "processes of a command outlived its kill");
            return;
        }
        nuclei::time::sleep(KILL_PAUSE).await;
        quiet = if signal(pgid, libc::SIGKILL) {
            0
        } else {
            quiet + 1
        };
    }
}

/// Whether the child `pid` has exited, leaving it unreaped.
#[cfg(unix)]
fn has_exited(pid: u32) -> io::Result<bool> {
    // SAFETY: plain data, which the kernel fills.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let options = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
    // SAFETY: `waitid` writes only to `info`.
    if unsafe { libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, options) } == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `waitid` filled the child's fields, or left them zero.
    Ok(unsafe { info.si_pid() } != 0)
}

#[cfg(all(test, unix))]
pub(super) mod tests {
    use std::io::{BufRead, BufReader};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};

    use futures_util::FutureExt;
    use gents_store::test_support::STALL_CEILING;

    use super::*;

    /// Says `go` to the held pipe after the first of the 64 processes it forks, which all stay.
    pub(in crate::commands::shell) const FORKING: &str = "n=0; while [ $n -lt 64 ]; do \
        sleep 1009 & n=$((n+1)); [ $n = 1 ] && echo go >&3; done; wait";

    /// How often a command is ended while it forks. On macOS one signal left a process behind in
    /// most such runs.
    pub(in crate::commands::shell) const RUNS: usize = 16;

    /// A perl script that writes its id and then `go` to the held pipe its argument names, and
    /// after that the name of the interrupt or hang-up that ends it.
    pub(in crate::commands::shell) const TELLS_ITS_SIGNAL: &str = r#"
        open my $out, ">", shift or die;
        $SIG{INT} = $SIG{HUP} = sub { syswrite $out, "$_[0]\n"; exit };
        syswrite $out, "$$\ngo\n";
        my $end = time + 1009;
        select(undef, undef, undef, 0.01) while time < $end;
    "#;

    /// A named pipe that a command and all it starts hold open as they inherit it.
    pub(in crate::commands::shell) struct Held {
        _folder: tempfile::TempDir,
        pub(in crate::commands::shell) path: PathBuf,
        lines: Receiver<String>,
    }

    impl Held {
        /// Read on a thread of its own, which stays behind if a process never lets go.
        pub(in crate::commands::shell) fn new() -> Self {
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
        pub(in crate::commands::shell) fn by(&self, rest: &str) -> String {
            format!("exec 3>'{}'; echo $$ >&3; {rest}", self.path.display())
        }

        /// A command that writes `$$` once all it starts is running, then waits. A group kill
        /// can miss a process being forked, so a test that ends the run on the line asks this.
        pub(in crate::commands::shell) fn running(pipe: &Path) -> String {
            format!(
                "exec 3>'{}'; sleep 1009 & sleep 1009 & echo $$ >&3; wait",
                pipe.display()
            )
        }

        /// The next line written, or `None` once every process holding the pipe is gone.
        pub(in crate::commands::shell) async fn line(self) -> (Option<String>, Self) {
            nuclei::task::spawn_blocking(move || match self.lines.recv_timeout(STALL_CEILING) {
                Ok(line) => (Some(line), self),
                Err(RecvTimeoutError::Disconnected) => (None, self),
                Err(RecvTimeoutError::Timeout) => panic!("a process still holds the pipe"),
            })
            .await
        }

        /// Waits until the command says it is forking.
        pub(in crate::commands::shell) async fn forking(self) -> Self {
            let (started, held) = self.line().await;
            assert!(started.is_some(), "the command opened the pipe");
            let (go, held) = held.line().await;
            assert_eq!(go.as_deref(), Some("go"));
            held
        }

        /// Checks that nothing holds the pipe any more.
        pub(in crate::commands::shell) async fn gone(self) {
            assert_eq!(self.line().await.0, None);
        }

        /// Checks that the command ran, and that nothing it started is left.
        pub(in crate::commands::shell) async fn all_gone(self) {
            let (started, held) = self.line().await;
            assert!(started.is_some(), "the command opened the pipe");
            held.gone().await;
        }
    }

    fn told(inputs: &Receiver<Input>) -> Vec<Update> {
        let told = inputs.try_iter().map(|input| match input {
            Input::Runtime(update) => update,
            other => panic!("{other:?}"),
        });
        told.collect()
    }

    /// The output told, joined, and the end.
    fn output_and_end(updates: Vec<Update>) -> (String, Update) {
        let mut output = Vec::new();
        let mut updates = updates.into_iter();
        let end = updates.next_back().expect("an end");
        for update in updates {
            match update {
                Update::ShellOutput { id: 7, bytes } => output.extend(bytes),
                other => panic!("{other:?}"),
            }
        }
        (String::from_utf8(output).unwrap(), end)
    }

    fn sh_shell(groups: &Groups) -> Shell<'_> {
        Shell {
            shell: OsStr::new("/bin/sh"),
            flags: &["-c"],
            groups,
            stop_grace: STOP_GRACE,
        }
    }

    async fn sh(tree: Option<&Path>, command: &str, stop: CancellationToken) -> Vec<Update> {
        let (updates, inputs) = channel();
        run_with(
            sh_shell(&Groups::default()),
            tree,
            7,
            command,
            stop,
            &updates,
        )
        .await;
        told(&inputs)
    }

    #[nuclei::test]
    async fn a_command_runs_in_the_tree_and_tells_its_output_and_exit() {
        let folder = tempfile::tempdir().unwrap();
        let tree = folder.path().canonicalize().unwrap();
        let script = "printf 'one\\n'; printf 'two\\n' >&2; pwd -P; \
                      echo \"$GENTS_SHELL $PAGER $GIT_TERMINAL_PROMPT\"; read line; echo \"[$line]\"; exit 3";
        let updates = sh(Some(&tree), script, CancellationToken::new()).await;
        let (output, end) = output_and_end(updates);
        let mut lines: Vec<&str> = output.lines().collect();
        lines.sort_unstable();
        let mut expected = vec!["one", "two", tree.to_str().unwrap(), "1 cat 0", "[]"];
        expected.sort_unstable();
        assert_eq!(lines, expected, "stdin is empty, stderr is told too");
        let Update::ShellEnded { id, cwd, end, .. } = end else {
            panic!("{end:?}");
        };
        assert_eq!(id, 7);
        assert_eq!(cwd.as_deref(), tree.to_str());
        assert_eq!(end, ShellEnd::Exited(Some(3)));
    }

    #[nuclei::test]
    async fn a_stopped_command_ends_as_stopped() {
        let folder = tempfile::tempdir().unwrap();
        let (updates, inputs) = channel();
        let stop = CancellationToken::new();
        let script = "echo ready; sleep 30; echo late";
        let groups = Groups::default();
        let running = run_with(
            sh_shell(&groups),
            Some(folder.path()),
            7,
            script,
            stop.clone(),
            &updates,
        );
        let stopping = async {
            let ready = nuclei::task::spawn_blocking(move || (inputs.recv(), inputs)).await;
            stop.cancel();
            ready
        };
        let ((), (ready, inputs)) = nuclei::join!(running, stopping);
        let Ok(Input::Runtime(Update::ShellOutput { bytes, .. })) = ready else {
            panic!("{ready:?}");
        };
        assert_eq!(bytes, b"ready\n");
        let (output, end) = output_and_end(told(&inputs));
        assert_eq!(output, "", "the sleep never finished");
        assert!(
            matches!(
                end,
                Update::ShellEnded {
                    end: ShellEnd::Stopped,
                    ..
                }
            ),
            "{end:?}"
        );
    }

    #[nuclei::test]
    async fn closing_the_shell_hangs_up_a_running_command_and_its_children() {
        let folder = tempfile::tempdir().unwrap();
        let (updates, inputs) = channel();
        let groups = Groups::default();
        let script = "sleep 30 & echo ready; wait";
        let running = run_with(
            sh_shell(&groups),
            Some(folder.path()),
            7,
            script,
            CancellationToken::new(),
            &updates,
        );
        let closing = async {
            let (ready, inputs) =
                nuclei::task::spawn_blocking(move || (inputs.recv(), inputs)).await;
            let pgid = *groups
                .recorded()
                .pgids
                .first()
                .expect("recorded while it runs");
            let started = Instant::now();
            groups.end_all().await;
            (ready, inputs, pgid, started.elapsed())
        };
        let ((), (ready, inputs, pgid, took)) = nuclei::join!(running, closing);
        assert!(matches!(
            ready,
            Ok(Input::Runtime(Update::ShellOutput { .. }))
        ));
        assert!(took < HANGUP_GRACE, "ended by the hangup, took {took:?}");
        assert!(groups.recorded().pgids.is_empty(), "forgotten once reaped");
        // SAFETY: `kill` with signal 0 only checks that the group exists.
        let left = unsafe { libc::kill(-pgid, 0) };
        assert_eq!(left, -1, "no process of the group is left");
        let (_, end) = output_and_end(told(&inputs));
        assert!(
            matches!(
                end,
                Update::ShellEnded {
                    end: ShellEnd::Exited(None),
                    ..
                }
            ),
            "{end:?}"
        );
    }

    /// Runs `command` and, once it says it is forking, ends it with `ending`, `RUNS` times over.
    /// Returns how each run ended.
    async fn ended_while_forking<F>(
        command: &str,
        ending: impl Fn(Groups, CancellationToken) -> F,
    ) -> Vec<ShellEnd>
    where
        F: std::future::Future<Output = ()>,
    {
        let mut ends = Vec::new();
        for _ in 0..RUNS {
            let held = Held::new();
            let command = held.by(command);
            let folder = tempfile::tempdir().unwrap();
            let groups = Groups::default();
            let stop = CancellationToken::new();
            let (updates, inputs) = channel();
            let how = Shell {
                stop_grace: Duration::ZERO,
                ..sh_shell(&groups)
            };
            let running = run_with(
                how,
                Some(folder.path()),
                7,
                &command,
                stop.clone(),
                &updates,
            );
            let cutting = async {
                let held = held.forking().await;
                ending(groups.clone(), stop.clone()).await;
                held
            };
            let ((), held) = nuclei::join!(running, cutting);
            held.gone().await;
            match output_and_end(told(&inputs)).1 {
                Update::ShellEnded { end, .. } => ends.push(end),
                other => panic!("{other:?}"),
            }
        }
        ends
    }

    #[nuclei::test]
    async fn a_stopped_command_killed_while_it_is_forking_leaves_nothing() {
        let command = format!("trap '' INT; {FORKING}");
        let ends = ended_while_forking(&command, |_, stop| async move {
            stop.cancel();
        })
        .await;
        assert_eq!(ends, vec![ShellEnd::Stopped; RUNS]);
    }

    #[test]
    fn letting_a_group_go_conforms_to_the_model() {
        gents_lean_vocab::families::client_shell_command_group_let_go::replay(|input| {
            Closing::let_go(input.stage, input.lives)
        });
    }

    #[test]
    fn admitting_a_command_conforms_to_the_model() {
        gents_lean_vocab::families::client_shell_command_group_admits::replay(|input| {
            Closing::admits(input.stage)
        });
    }

    #[nuclei::test]
    async fn closing_the_shell_kills_a_command_that_ignores_the_hangup_while_it_is_forking() {
        let command = format!("trap '' HUP; {FORKING}");
        ended_while_forking(&command, |groups, _| async move {
            groups.end_all_within(Duration::ZERO).await;
        })
        .await;
    }

    /// A leader that exits at once on the signal named, once its child has heeded it and is
    /// cleaning up. The child says how often it was signalled once `release` is written to.
    const CLEANING: &str = r#"
        my ($name, $release) = @ARGV;
        $| = 1;
        pipe my $heard, my $heed or die;
        $SIG{$name} = sub {};
        if (!fork) {
            my $count = 0;
            $SIG{$name} = sub { unless ($count++) { syswrite $heed, "x"; print "heard\n" } };
            # Open for both ways, so that no signal can interrupt the open and lose the writer.
            open my $done, "+<", $release or die;
            print "go\n";
            <$done>;
            print "$count\n";
            exit;
        }
        my $byte;
        1 until defined sysread $heard, $byte, 1;
    "#;

    /// `CLEANING` for the signal `name`, as a command that holds `held`, and the pipe that
    /// releases its job.
    fn cleaning(held: &Held, name: &str) -> (String, PathBuf) {
        let release = held.path.with_extension("release");
        let command = held.by(&format!(
            "mkfifo '{0}'; exec perl -e '{CLEANING}' {name} '{0}' >&3",
            release.display()
        ));
        (command, release)
    }

    async fn release_job(release: PathBuf) {
        nuclei::task::spawn_blocking(move || std::fs::write(release, "\n"))
            .await
            .unwrap();
    }

    /// Checks that the released job was signalled once, and that nothing is left.
    async fn signalled_once(held: Held) {
        let (count, held) = held.line().await;
        assert_eq!(count.as_deref(), Some("1"));
        held.gone().await;
    }

    #[nuclei::test]
    async fn a_command_cleaning_up_after_its_stop_gets_no_second_signal() {
        let held = Held::new();
        let (command, release) = cleaning(&held, "INT");
        let folder = tempfile::tempdir().unwrap();
        let groups = Groups::default();
        let stop = CancellationToken::new();
        let (updates, _inputs) = channel();
        let how = Shell {
            stop_grace: STALL_CEILING,
            ..sh_shell(&groups)
        };
        let running = run_with(
            how,
            Some(folder.path()),
            7,
            &command,
            stop.clone(),
            &updates,
        );
        let stopping = async {
            let held = held.forking().await;
            stop.cancel();
            held
        };
        let both = async { nuclei::join!(running, stopping) };
        let ((), held) = nuclei::time::timeout(STALL_CEILING, both)
            .await
            .expect("the run ends once the command has");
        // The run has sent every signal it sends.
        let (heard, held) = held.line().await;
        assert_eq!(heard.as_deref(), Some("heard"));
        release_job(release).await;
        signalled_once(held).await;
    }

    #[nuclei::test]
    async fn a_command_cleaning_up_after_its_hang_up_gets_no_second_signal() {
        let held = Held::new();
        let (command, release) = cleaning(&held, "HUP");
        let folder = tempfile::tempdir().unwrap();
        let groups = Groups::default();
        // The run's part is played here, to see it look at the group it holds.
        let (mut child, mut group) = groups
            .start(|| spawn(OsStr::new("/bin/sh"), &["-c"], folder.path(), &command))
            .await
            .unwrap()
            .expect("started");
        let looked_again = CancellationToken::new();
        let look = {
            let (looks, looked_again) = (Arc::new(AtomicUsize::new(0)), looked_again.clone());
            move |pgid| {
                if looks.fetch_add(1, Ordering::Relaxed) == 1 {
                    looked_again.cancel();
                }
                vacated(pgid)
            }
        };
        let running = async {
            group.leader_exit(&mut child).await.unwrap();
            group.release_with(look).await;
            child.wait().await.unwrap();
        };
        let closing = async {
            let held = held.forking().await;
            // Released at the second look: what the run sends on holding the group is pending
            // on the job by then, which perl handles before the print that follows its read.
            let cleaned = async {
                let (heard, held) = held.line().await;
                assert_eq!(heard.as_deref(), Some("heard"));
                looked_again.cancelled().await;
                release_job(release).await;
                held
            };
            let ((), held) = nuclei::join!(groups.end_all_within(STALL_CEILING * 2), cleaned);
            held
        };
        let both = async { nuclei::join!(running, closing) };
        let ((), held) = nuclei::time::timeout(STALL_CEILING, both)
            .await
            .expect("the run ends once the command has");
        signalled_once(held).await;
    }

    #[nuclei::test]
    async fn no_command_starts_once_the_shell_closes() {
        let folder = tempfile::tempdir().unwrap();
        let groups = Groups::default();
        groups.end_all().await;
        let (updates, inputs) = channel();
        run_with(
            sh_shell(&groups),
            Some(folder.path()),
            7,
            "echo > ran",
            CancellationToken::new(),
            &updates,
        )
        .await;
        let (_, end) = output_and_end(told(&inputs));
        let Update::ShellEnded { end, .. } = end else {
            panic!("{end:?}");
        };
        assert_eq!(end, ShellEnd::Failed(CLOSING.to_string()));
        assert!(!folder.path().join("ran").exists());
    }

    #[nuclei::test]
    async fn closing_the_shell_gives_up_on_a_command_whose_leader_outlives_its_kill() {
        let held = Held::new();
        // SAFETY: `getpgrp` reads no memory.
        let ours = unsafe { libc::getpgrp() };
        // A leader gone to another group takes no signal of the close, as one in uninterruptible
        // sleep, which no test can make, takes none.
        let command = held.by(&format!(
            "exec perl -MPOSIX -e '$| = 1; setpgid(0, {ours}) or die; print \"go\\n\"; \
             sleep 1009' >&3"
        ));
        let folder = tempfile::tempdir().unwrap();
        let groups = Groups::default();
        let (updates, inputs) = channel();
        let running = run_with(
            sh_shell(&groups),
            Some(folder.path()),
            7,
            &command,
            CancellationToken::new(),
            &updates,
        );
        let closing = async {
            let held = held.forking().await;
            groups.end_all_within(Duration::ZERO).await;
            held
        };
        let both = async { nuclei::join!(running, closing) };
        let ((), held) = nuclei::time::timeout(STALL_CEILING, both)
            .await
            .expect("closing gives up on the run");
        assert!(groups.recorded().pgids.is_empty(), "forgotten unreaped");
        held.gone().await;
        let (_, end) = output_and_end(told(&inputs));
        let Update::ShellEnded { end, .. } = end else {
            panic!("{end:?}");
        };
        assert_eq!(end, ShellEnd::Failed(OUTLIVED.to_string()));
    }

    /// Warns as a run does whose killed leader lives on: one nothing killed stands for one in
    /// uninterruptible sleep.
    pub(in crate::commands::shell) async fn outlive_the_reap_bound() {
        let root = Path::new("/");
        let mut child = spawn(OsStr::new("/bin/sh"), &["-c"], root, "exec sleep 1009").unwrap();
        nuclei::time::timeout(STALL_CEILING, reap_within(&mut child, Duration::ZERO))
            .await
            .expect("the wait is bounded");
    }

    #[nuclei::test]
    async fn a_killed_leader_that_does_not_die_is_waited_for_no_longer_than_the_bound() {
        outlive_the_reap_bound().await;
    }

    #[nuclei::test]
    async fn a_command_spawned_as_the_shell_closes_is_ended_whole() {
        let held = Held::new();
        let command = held.by("sleep 1009 & echo go >&3; wait");
        let groups = Groups::default();
        let started = groups.start(|| {
            let child = spawn(OsStr::new("/bin/sh"), &["-c"], Path::new("/"), &command)?;
            for _ in ["its id", "go"] {
                held.lines.recv_timeout(STALL_CEILING).expect("it runs");
            }
            assert!(groups.recorded.try_lock().is_ok(), "spawned unlocked");
            // Closing begins while the spawn is still out, and is not done until it is back.
            assert!(groups.end_all().now_or_never().is_none(), "it waits");
            Ok(child)
        });
        assert!(started.await.unwrap().is_none(), "ended, not run");
        assert!(groups.recorded().idle(), "forgotten once ended");
        held.gone().await;
    }

    #[nuclei::test]
    async fn a_hung_up_group_is_looked_at_unlocked_off_the_runtime_threads() {
        // No process: nothing here signals the id.
        const PGID: i32 = i32::MAX;
        let groups = Groups::default();
        {
            let mut recorded = groups.recorded();
            recorded.pgids.push(PGID);
            recorded.closing = Closing::HungUp;
        }
        let (looking, here) = (groups.clone(), std::thread::current().id());
        let let_go = groups.let_go(PGID, move |_| {
            assert_ne!(std::thread::current().id(), here, "off the runtime thread");
            // The close starts killing while the process list is looked at.
            let mut recorded = looking.recorded.try_lock().expect("looked at unlocked");
            recorded.closing = Closing::Killing;
            true
        });
        assert!(matches!(let_go.await, LetGo::Kill), "asked again");
        assert_eq!(groups.recorded().pgids, [PGID], "held for its kill");
    }

    #[nuclei::test]
    async fn closing_hangs_a_command_up_while_the_status_run_is_still_ending() {
        let held = Held::new();
        let folder = tempfile::tempdir().unwrap();
        let groups = Groups::default();
        let (updates, _inputs) = channel();
        let command = format!(
            "exec perl -e '{TELLS_ITS_SIGNAL}' '{}'",
            held.path.display()
        );
        let running = run_with(
            sh_shell(&groups),
            Some(folder.path()),
            7,
            &command,
            CancellationToken::new(),
            &updates,
        );
        let closing = async {
            let held = held.forking().await;
            let mut heard = None;
            // A status run that ends only once the command has been hung up.
            let status = async { heard = Some(held.line().await) };
            crate::commands::shell::end_commands(status, &groups).await;
            heard.expect("the status run ended")
        };
        let ((), (signal, held)) = nuclei::join!(running, closing);
        assert_eq!(signal.as_deref(), Some("HUP"));
        held.gone().await;
    }

    #[nuclei::test]
    async fn without_a_working_folder_the_run_fails() {
        let updates = sh(None, "true", CancellationToken::new()).await;
        assert_eq!(
            updates,
            vec![Update::ShellEnded {
                id: 7,
                cwd: None,
                end: ShellEnd::Failed(NO_FOLDER.to_string()),
                duration_ms: 0,
            }]
        );
    }
}
