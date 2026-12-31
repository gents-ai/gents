//! `!` commands from the shell's message box: each runs as the user, in the working folder and
//! outside the agent's tools, and its output is told as it comes. Only the box starts one.

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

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
const CHUNK: usize = 8 * 1024;
const NO_FOLDER: &str = "no working folder to run it in";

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
    };
    run_with(how, tree, id, command, stop, updates).await;
}

/// What a command runs under, and where its process group is recorded while it runs.
struct Shell<'a> {
    shell: &'a OsStr,
    flags: &'a [&'a str],
    groups: &'a Groups,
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
    let mut child = match spawn(shell, flags, tree, command) {
        Ok(child) => child,
        Err(error) => {
            let why = format!("could not start {}: {error}", shell.to_string_lossy());
            return tell(Some(tree), ShellEnd::Failed(why), started.elapsed());
        }
    };
    let mut group = Group::of(&child, groups);
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    let exited = CancellationToken::new();
    let waiting = async {
        let ended = wait(&mut child, &stop).await;
        exited.cancel();
        (ended, started.elapsed())
    };
    let reading = read_until_drained(stdout, stderr, id, updates, &exited);
    let ((ended, took), ()) = nuclei::join!(waiting, reading);
    group.reaped();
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
async fn wait(child: &mut Child, stop: &CancellationToken) -> ShellEnd {
    let exited = nuclei::select! {
        status = child.wait() => Some(status),
        () = stop.cancelled() => None,
    };
    if let Some(status) = exited {
        return ended(status, false);
    }
    interrupt(child);
    let status = match nuclei::time::timeout(STOP_GRACE, child.wait()).await {
        Ok(status) => status,
        Err(_) => {
            kill(child);
            child.wait().await
        }
    };
    ended(status, true)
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
pub(super) struct Groups(#[cfg_attr(not(unix), allow(dead_code))] Arc<Mutex<Vec<i32>>>);

impl Groups {
    #[cfg(unix)]
    fn running(&self) -> std::sync::MutexGuard<'_, Vec<i32>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Hangs up every command still running, as closing a terminal does, and kills the groups
    /// whose runs have not reaped them `HANGUP_GRACE` later.
    pub(super) async fn end_all(&self) {
        #[cfg(unix)]
        {
            let hung: Vec<i32> = self.running().clone();
            for &pgid in &hung {
                signal(pgid, libc::SIGHUP);
            }
            let deadline = Instant::now() + HANGUP_GRACE;
            while !self.running().is_empty() && Instant::now() < deadline {
                nuclei::time::sleep(Duration::from_millis(20)).await;
            }
            for pgid in self.running().clone() {
                signal(pgid, libc::SIGKILL);
            }
        }
    }
}

/// The command's process group, recorded in `Groups` until its leader is reaped. A dropped run
/// kills it whole: the shell's children with it.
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
        #[cfg(unix)]
        let pgid = i32::try_from(child.id()).ok();
        #[cfg(unix)]
        if let Some(pgid) = pgid {
            groups.running().push(pgid);
        }
        Group {
            #[cfg(unix)]
            pgid,
            #[cfg(unix)]
            groups: groups.clone(),
        }
    }

    /// The leader was reaped, so its id may be another's group soon.
    fn reaped(&mut self) {
        #[cfg(unix)]
        if let Some(pgid) = self.pgid.take() {
            self.groups.running().retain(|&running| running != pgid);
        }
    }
}

#[cfg(unix)]
impl Drop for Group {
    fn drop(&mut self) {
        if let Some(pgid) = self.pgid {
            signal(pgid, libc::SIGKILL);
            self.reaped();
        }
    }
}

#[cfg(unix)]
fn signal(pgid: i32, signal: i32) {
    // SAFETY: `kill` reads no memory; a group already gone answers ESRCH.
    let _ = unsafe { libc::kill(-pgid, signal) };
}

/// Interrupts the command's whole group, as ctrl-c in a terminal would.
fn interrupt(child: &mut Child) {
    #[cfg(unix)]
    if let Ok(pgid) = i32::try_from(child.id()) {
        signal(pgid, libc::SIGINT);
    }
    #[cfg(not(unix))]
    let _ = child.start_kill();
}

fn kill(child: &mut Child) {
    #[cfg(unix)]
    if let Ok(pgid) = i32::try_from(child.id()) {
        signal(pgid, libc::SIGKILL);
    }
    let _ = child.start_kill();
}

#[cfg(all(test, unix))]
mod tests {
    use std::sync::mpsc::{channel, Receiver};

    use super::*;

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
            let pgid = *groups.running().first().expect("recorded while it runs");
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
        assert!(groups.running().is_empty(), "forgotten once reaped");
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
