//! `!` commands run as the user, outside the agent's tools: only the message box may start one.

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

const STOP_GRACE: Duration = Duration::from_secs(3);
/// What a command leaves running may hold its output open for ever.
const DRAIN_GRACE: Duration = Duration::from_millis(200);
const HANGUP_GRACE: Duration = Duration::from_secs(1);
#[cfg(unix)]
const KILL_BOUND: Duration = Duration::from_secs(1);
#[cfg(unix)]
const KILL_PAUSE: Duration = Duration::from_millis(2);
#[cfg(unix)]
const HELD_PAUSE: Duration = Duration::from_millis(20);
const REAP_BOUND: Duration = Duration::from_secs(1);
const CHUNK: usize = 8 * 1024;
const NO_FOLDER: &str = "no working folder to run it in";
const OUTLIVED: &str = "it outlived its kill";
const CLOSING: &str = "the shell is closing";

/// The system log takes these records: they name process ids, never a command or its output.
pub(super) const LOG_TARGET: &str = module_path!();

fn user_shell() -> (OsString, &'static [&'static str]) {
    #[cfg(windows)]
    return (OsString::from("cmd"), &["/C"]);
    #[cfg(not(windows))]
    {
        let shell = std::env::var_os("SHELL").filter(|shell| !shell.is_empty());
        (shell.unwrap_or_else(|| OsString::from("/bin/sh")), &["-lc"])
    }
}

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

struct Shell<'a> {
    shell: &'a OsStr,
    flags: &'a [&'a str],
    groups: &'a Groups,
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
    let mut stop_ends = None;
    match watched {
        Some(Ok(())) => {}
        Some(Err(error)) => {
            end_running(child, group).await;
            return ShellEnd::Failed(format!("waiting for it failed: {error}"));
        }
        None => {
            group.interrupt(child);
            stop_ends = Some(Instant::now() + stop_grace);
            let left = nuclei::time::timeout(stop_grace, group.leader_exit(child)).await;
            if !matches!(left, Ok(Ok(()))) {
                end_running(child, group).await;
                return ShellEnd::Stopped;
            }
        }
    }
    group.release(stop_ends).await;
    ended(child.wait().await, stopped)
}

async fn end_running(child: &mut Child, group: &mut Group) {
    group.end(child).await;
    group.release(None).await;
    reap_within(child, REAP_BOUND).await;
}

/// A leader in uninterruptible sleep, as `df` on a dead network mount, does not die of its kill.
/// Dropping `child` leaves its reap to nuclei, which reaps it once it dies.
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

/// The process groups of the `!` commands running. Closing the shell has to end them: the runtime
/// would wait for their runs, and their children would outlive it.
#[derive(Clone, Default)]
pub(super) struct Groups {
    #[cfg(unix)]
    recorded: Arc<Mutex<Recorded>>,
    given_up: CancellationToken,
}

#[cfg(unix)]
#[derive(Default)]
struct Recorded {
    pgids: Vec<i32>,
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

    fn idle(&self) -> bool {
        self.pgids.is_empty() && self.spawning == 0
    }

    /// Decides and forgets under one lock, so the close decided on is the close at the forget.
    fn let_go(&mut self, pgid: i32, stop: Stop, lives: bool) -> LetGo {
        let decided = self.closing.let_go(stop, lives);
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
    fn let_go(self, stop: Stop, lives: bool) -> LetGo {
        match (self, stop) {
            (Closing::Killing, _) => LetGo::Kill,
            _ if !lives => LetGo::Forgotten,
            (_, Stop::Spent) => LetGo::Kill,
            (_, Stop::Pending) | (Closing::HungUp, Stop::No) => LetGo::Held,
            (Closing::No, Stop::No) => LetGo::Forgotten,
        }
    }
}

/// Lean `ClientShell.CommandGroup.Stop`.
#[cfg(unix)]
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    test,
    derive(Debug, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
enum Stop {
    No,
    Pending,
    Spent,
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

    /// The spawn runs unlocked, as one from a dead mount blocks; `end_all` waits for it.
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

    pub(super) async fn end_all(&self) {
        #[cfg(unix)]
        {
            self.signal_all(Closing::HungUp, libc::SIGHUP);
            self.emptied(HANGUP_GRACE).await;
            self.signal_all(Closing::Killing, libc::SIGKILL);
            // A run sees its leader exit, then ends its group whole, for up to `KILL_BOUND`,
            // before it forgets it.
            self.emptied(KILL_BOUND * 2).await;
            if !self.recorded().pgids.is_empty() {
                self.given_up.cancel();
            }
        }
    }

    /// Signals under the lock a run forgets its group under, so none signalled is reaped.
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

    #[cfg(unix)]
    async fn let_go(&self, pgid: i32, stop: Stop) -> LetGo {
        // Taken to live, so that only a group a live process would hold is looked at.
        let decided = self.recorded().let_go(pgid, stop, true);
        if decided != LetGo::Held {
            return decided;
        }
        // `vacated` reads the whole process list, so it runs unlocked and off the runtime
        // threads: only this group's run reaps its leader, so the id stays this group's meanwhile.
        let lives = !nuclei::task::spawn_blocking(move || vacated(pgid)).await;
        self.recorded().let_go(pgid, stop, lives)
    }

    #[cfg(unix)]
    fn forget(&self, pgid: i32) {
        self.recorded().forget(pgid);
    }
}

/// Read twice: a member may fork and exit between a read's list of the group and its look at
/// that member.
#[cfg(unix)]
fn vacated(pgid: i32) -> bool {
    (0..2).all(|_| group_has_live_member(pgid) == Some(false))
}

/// The command's process group, recorded in `Groups` while its leader is unreaped: until then
/// the id is this group's and no other's. A run dropped without `release` kills the group once,
/// which a process being forked at that moment outlives.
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

    /// On unix the leader is left unreaped, where `Child::wait` would reap it and free its id.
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

    pub(super) async fn end(&self, child: &mut Child) {
        #[cfg(unix)]
        if let Some(pgid) = self.pgid {
            kill_whole(pgid).await;
        }
        let _ = child.start_kill();
    }

    /// Call once the leader has exited or the group was ended, and before reaping the leader.
    /// `stop_ends` is when the grace of a stop runs out, for a leader that exited within it.
    pub(super) async fn release(&mut self, stop_ends: Option<Instant>) {
        #[cfg(not(unix))]
        let _ = stop_ends;
        #[cfg(unix)]
        {
            let Some(pgid) = self.pgid else { return };
            loop {
                let stop = match stop_ends {
                    None => Stop::No,
                    Some(ends) if Instant::now() < ends => Stop::Pending,
                    Some(_) => Stop::Spent,
                };
                match self.groups.let_go(pgid, stop).await {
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

#[cfg(unix)]
fn signal(pgid: i32, signal: i32) -> bool {
    // SAFETY: `kill` reads no memory; a group already gone answers ESRCH.
    unsafe { libc::kill(-pgid, signal) == 0 }
}

/// The leader must be unreaped throughout.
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
pub(super) mod tests;
