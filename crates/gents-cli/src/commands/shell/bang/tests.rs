use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};

use futures_util::FutureExt;
use gents_store::test_support::STALL_CEILING;

use super::*;

pub(in crate::commands::shell) const FORKING: &str = "n=0; while [ $n -lt 64 ]; do \
    sleep 1009 & n=$((n+1)); [ $n = 1 ] && echo go >&3; done; wait";

/// How often a command is ended while it forks. On macOS one signal left a process behind in
/// most such runs.
pub(in crate::commands::shell) const RUNS: usize = 16;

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

    pub(in crate::commands::shell) async fn line(self) -> (Option<String>, Self) {
        nuclei::task::spawn_blocking(move || match self.lines.recv_timeout(STALL_CEILING) {
            Ok(line) => (Some(line), self),
            Err(RecvTimeoutError::Disconnected) => (None, self),
            Err(RecvTimeoutError::Timeout) => panic!("a process still holds the pipe"),
        })
        .await
    }

    async fn rest(mut self) -> Vec<String> {
        let mut lines = Vec::new();
        loop {
            let (line, held) = self.line().await;
            let Some(line) = line else { return lines };
            lines.push(line);
            self = held;
        }
    }

    pub(in crate::commands::shell) async fn forking(self) -> Self {
        let (started, held) = self.line().await;
        assert!(started.is_some(), "the command opened the pipe");
        let (go, held) = held.line().await;
        assert_eq!(go.as_deref(), Some("go"));
        held
    }

    pub(in crate::commands::shell) async fn gone(self) {
        assert_eq!(self.line().await.0, None);
    }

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
        let (ready, inputs) = nuclei::task::spawn_blocking(move || (inputs.recv(), inputs)).await;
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

/// Runs `command` `RUNS` times at once and, as each says it is forking, ends it with
/// `ending`. Returns how each run ended.
async fn ended_while_forking<F>(
    command: &str,
    ending: impl Fn(Groups, CancellationToken) -> F,
) -> Vec<ShellEnd>
where
    F: std::future::Future<Output = ()>,
{
    let ending = &ending;
    futures_util::future::join_all((0..RUNS).map(|_| async move {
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
            Update::ShellEnded { end, .. } => end,
            other => panic!("{other:?}"),
        }
    }))
    .await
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
        Closing::let_go(input.stage, input.stop, input.lives)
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
    // Forks for as long as it lives, so the kill after the grace finds it forking.
    let command = "trap '' HUP; exec 2>/dev/null; echo go >&3; \
                   while :; do sleep 1009 & kill -9 $!; wait $!; done";
    ended_while_forking(command, |groups, _| async move {
        groups.end_all().await;
    })
    .await;
}

#[nuclei::test]
async fn a_stop_ends_what_the_leader_leaves_running_once_its_grace_is_spent() {
    let held = Held::new();
    // A job of a shell without job control ignores the interrupt.
    let command = held.by("sleep 1009 & echo go >&3; wait");
    let folder = tempfile::tempdir().unwrap();
    let groups = Groups::default();
    let stop = CancellationToken::new();
    let (updates, inputs) = channel();
    let running = run_with(
        sh_shell(&groups),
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
    let ((), held) = nuclei::join!(running, stopping);
    assert!(groups.recorded().idle(), "forgotten once ended");
    held.gone().await;
    let (_, end) = output_and_end(told(&inputs));
    let Update::ShellEnded { end, .. } = end else {
        panic!("{end:?}");
    };
    assert_eq!(end, ShellEnd::Stopped);
}

#[nuclei::test]
async fn a_stopped_command_that_leaves_nothing_ends_before_its_grace_is_spent() {
    let held = Held::new();
    let command = held.by("echo go >&3; exec sleep 1009");
    let folder = tempfile::tempdir().unwrap();
    let groups = Groups::default();
    let stop = CancellationToken::new();
    let (updates, _inputs) = channel();
    let how = Shell {
        stop_grace: STALL_CEILING * 2,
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
        .expect("the run ends without waiting out the grace");
    held.gone().await;
}

/// A leader that exits on the signal named once its child has heeded it. The child says each
/// time it hears it and once the leader is gone, and goes on until `release` is written to.
const CLEANING: &str = r#"
    my ($name, $release) = @ARGV;
    $| = 1;
    pipe my $heard, my $heed or die;
    pipe my $orphaned, my $leader or die;
    $SIG{$name} = sub {};
    if (!fork) {
        $SIG{$name} = sub { print "heard\n"; syswrite $heed, "x" };
        # Open for both ways, so that no signal can interrupt the open and lose the writer.
        open my $done, "+<", $release or die;
        print "go\n";
        close $leader;
        1 until defined sysread $orphaned, my $end, 1;
        print "orphaned\n";
        <$done>;
        print "released\n";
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

#[nuclei::test]
async fn a_stopped_command_s_run_ends_once_the_job_it_left_has_cleaned_up() {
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
        let mut held = held.forking().await;
        stop.cancel();
        for said in ["heard", "orphaned"] {
            let (line, still) = held.line().await;
            assert_eq!(line.as_deref(), Some(said));
            held = still;
        }
        nuclei::task::spawn_blocking(move || std::fs::write(release, "\n"))
            .await
            .unwrap();
        held
    };
    let both = async { nuclei::join!(running, stopping) };
    let ((), held) = nuclei::time::timeout(STALL_CEILING, both)
        .await
        .expect("the run ends once the job has");
    assert_eq!(held.rest().await, ["released"]);
}

#[nuclei::test]
async fn closing_the_shell_kills_what_a_stopped_command_left_running() {
    let held = Held::new();
    let (command, _never) = cleaning(&held, "INT");
    let command = format!("trap '' HUP; {command}");
    let folder = tempfile::tempdir().unwrap();
    let groups = Groups::default();
    let stop = CancellationToken::new();
    let (updates, _inputs) = channel();
    let how = Shell {
        stop_grace: STALL_CEILING * 2,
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
    let closing = async {
        let mut held = held.forking().await;
        stop.cancel();
        for said in ["heard", "orphaned"] {
            let (line, still) = held.line().await;
            assert_eq!(line.as_deref(), Some(said));
            held = still;
        }
        groups.end_all().await;
        held
    };
    let both = async { nuclei::join!(running, closing) };
    let ((), held) = nuclei::time::timeout(STALL_CEILING, both)
        .await
        .expect("the close ends the run");
    // The job is held through the grace of the hang-up, so a second interrupt would be heard.
    assert_eq!(held.rest().await, Vec::<String>::new());
}

#[nuclei::test]
async fn a_command_cleaning_up_after_its_hang_up_gets_no_second_signal() {
    let held = Held::new();
    let (command, _never) = cleaning(&held, "HUP");
    let folder = tempfile::tempdir().unwrap();
    let groups = Groups::default();
    let (updates, _inputs) = channel();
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
        groups.end_all().await;
        held
    };
    let both = async { nuclei::join!(running, closing) };
    let ((), held) = nuclei::time::timeout(STALL_CEILING, both)
        .await
        .expect("the close ends the run");
    // Not exactly once: the kill ends a job the machine did not run within the grace before
    // it heard anything. The tests above this one show that the close hangs a command up.
    let said = held.rest().await;
    let heard_once = ["heard", "orphaned"].iter().take(said.len());
    assert!(said.iter().eq(heard_once), "{said:?}");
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
        groups.end_all().await;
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
        assert!(groups.end_all().now_or_never().is_none(), "it waits");
        Ok(child)
    });
    assert!(started.await.unwrap().is_none(), "ended, not run");
    assert!(groups.recorded().idle(), "forgotten once ended");
    held.gone().await;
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
