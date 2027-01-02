use std::cell::Cell;
use std::fmt::Write as _;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};

use gents_shell::app::App;
use gents_shell::keys::KeySet;
use gents_shell::source::{Connection, Intent};
use gents_store::test_support::{STALL_CEILING, UNREACHED_DEADLINE};
use nuclei::io::AsyncReadExt;
use nuclei::task::coop::BUDGET;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use serde_json::json;

use super::signals::restore_default;
use super::text::LINE_BYTES;
use super::*;
use crate::commands::shell::bang::tests::{outlive_the_reap_bound, Held, FORKING, RUNS};
use crate::commands::shell::{prefs, SYSTEM_LOG_TARGETS};

fn read_status(home: &Path) -> Option<StatusCommand> {
    prefs::read_status(home, || {})
}

fn app() -> (App, Receiver<Intent>) {
    let (intents, intended) = channel();
    let mut app = App::connected(KeySet::Vim, 132, 36, intents);
    app.apply(Update::Connection(Connection::Ready));
    (app, intended)
}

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

async fn next(inputs: Receiver<Input>) -> (Option<String>, Receiver<Input>) {
    let (told, inputs) =
        nuclei::task::spawn_blocking(move || (inputs.recv_timeout(STALL_CEILING), inputs)).await;
    match told.expect("a run ends") {
        Input::Runtime(Update::CommandStatus(line)) => (line, inputs),
        other => panic!("{other:?}"),
    }
}

async fn first_run(command: &str) -> Option<String> {
    let (updates, inputs) = channel();
    let stop = CancellationToken::new();
    let watching = async {
        let (line, _inputs) = next(inputs).await;
        stop.cancel();
        line
    };
    let following = follow(
        every(command, UNREACHED_DEADLINE),
        UNREACHED_DEADLINE,
        stop.clone(),
        updates,
    );
    let ((), line) = nuclei::join!(following, watching);
    line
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
    // External premise: only a case-insensitive volume opens `Shell.json` as `shell.json`; on
    // any other this holds without the check.
    assert_eq!(
        read_status(home.path()),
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
    let following = follow(status, UNREACHED_DEADLINE, stop.clone(), updates);
    nuclei::join!(following, watching);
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
        app.apply(Update::CommandStatus(first_run(command).await));
        assert_eq!(bar(&app), without, "{command}");
    }
}

#[nuclei::test]
async fn a_run_keeps_a_bounded_first_line_and_starts_in_no_agent_folder() {
    let long = "head -c 100000 /dev/zero | tr '\\0' x; echo; echo more";
    assert_eq!(first_run(long).await, Some("x".repeat(LINE_BYTES)));
    assert_eq!(first_run("pwd").await.as_deref(), Some("/"));
}

#[nuclei::test]
async fn a_hung_run_is_ended_with_everything_it_started() {
    let held = Held::new();
    let command = format!("echo partial; {}", Held::running(&held.path));
    let (out_of_time, close) = (CancellationToken::new(), CancellationToken::new());
    let limit = async {
        out_of_time.cancelled().await;
        anyhow!("its time ran out")
    };
    let running_out = async {
        let (started, held) = held.line().await;
        assert!(started.is_some(), "the command opened the pipe");
        out_of_time.cancel();
        held
    };
    let ((ran, _), held) = nuclei::join!(run(&command, limit, &close), running_out);
    assert_eq!(ran.unwrap_err().to_string(), "its time ran out");
    held.gone().await;
}

#[nuclei::test]
async fn the_limit_is_looked_at_before_the_output() {
    // Unbiased, `select!` looks at the output first on both polls one time in four.
    for _ in 0..64 {
        // External premise: each poll has a budget of its own, so each check starts on a whole one.
        nuclei::task::yield_now().await;
        // `first_line` reads 1024 bytes at a time, so this is one read more than a poll's budget:
        // looked at second, the limit is refused and the output ends on the next poll.
        let mut flood = nuclei::io::repeat(b'x').take((u64::from(BUDGET) + 1) * 1024);
        let mut line = Vec::new();
        let finishing = first_line(&mut flood, &mut line);
        // A timer of no length has fired by its first poll.
        let ran = within(ran_past(Duration::ZERO), finishing).await;
        assert_eq!(ran.unwrap_err().to_string(), "it ran past 0ns");
    }
}

#[nuclei::test]
async fn a_run_that_never_stops_printing_is_ended_at_its_limit() {
    let held = Held::new();
    // Several writers, so that the reader seldom waits. `head` ends once all but a pipe's worth
    // of its bytes were read, so the run is reading the flood when the command says `go`.
    let command = held.by("for writer in 1 2 3; do cat /dev/zero & done; \
                           head -c 1000000 /dev/zero; echo go >&3; cat /dev/zero");
    let (out_of_time, close) = (CancellationToken::new(), CancellationToken::new());
    let limit = async {
        out_of_time.cancelled().await;
        ran_past(Duration::ZERO).await
    };
    let running_out = async {
        let held = held.forking().await;
        out_of_time.cancel();
        held
    };
    // Ordering: the ceiling is looked at first, as the run's own limit is, so a flood cannot
    // starve it.
    let ((ran, _), held) = nuclei::select! {
        biased;
        why = ran_past(STALL_CEILING) => panic!("{why}"),
        ended = async { nuclei::join!(run(&command, limit, &close), running_out) } => ended,
    };
    assert_eq!(ran.unwrap_err().to_string(), "it ran past 0ns");
    held.gone().await;
}

#[nuclei::test]
async fn what_a_finished_run_left_running_is_ended() {
    let held = Held::new();
    let command = held.by("sleep 1009 & echo done");
    assert_eq!(first_run(&command).await.as_deref(), Some("done"));
    held.all_gone().await;
}

#[nuclei::test]
async fn a_run_cut_while_it_is_forking_leaves_nothing() {
    // One of the eight loops is forking whenever the run is cut. A loop left behind forks on past
    // `STALL_CEILING`, so the test fails, and still ends.
    let churn = "for loop in 1 2 3 4 5 6 7 8; do i=0; \
                 while [ $i -lt 4000000 ]; do sleep 1009 & kill $!; wait $!; \
                 [ $loop$i = 80 ] && echo go >&3; i=$((i+1)); done & done; wait";
    for _ in 0..RUNS / 2 {
        let held = Held::new();
        let command = held.by(churn);
        let close = CancellationToken::new();
        let cutting = async {
            let held = held.forking().await;
            close.cancel();
            held
        };
        let limit = ran_past(UNREACHED_DEADLINE);
        let ((ran, _), held) = nuclei::join!(run(&command, limit, &close), cutting);
        assert!(ran.is_err(), "{ran:?}");
        held.gone().await;
    }
}

/// The run of a command already out of time, whose reap also waits for `reaped`: no test can
/// make a process that outlives its kill.
async fn run_with_held_reap<'a>(
    close: &'a CancellationToken,
    reaped: &'a CancellationToken,
) -> (
    anyhow::Result<String>,
    Option<impl Future<Output = ()> + 'a>,
) {
    let (ran, reap) = run("sleep 1009", ran_past(Duration::ZERO), close).await;
    let reap = reap.map(|reap| async move {
        reap.await;
        reaped.cancelled().await;
    });
    (ran, reap)
}

#[nuclei::test]
async fn a_cut_run_shows_nothing_while_its_leader_lives_and_closing_does_not_wait() {
    let (updates, inputs) = channel();
    let close = CancellationToken::new();
    let never = CancellationToken::new();
    let run = || run_with_held_reap(&close, &never);
    let closing = async {
        let (line, _inputs) = next(inputs).await;
        assert_eq!(line, None);
        close.cancel();
    };
    let repeating = repeat(run, UNREACHED_DEADLINE, &close, &updates);
    let both = async { nuclei::join!(repeating, closing) };
    nuclei::time::timeout(STALL_CEILING, both)
        .await
        .expect("closing does not wait for the leader");
}

#[nuclei::test]
async fn the_next_run_starts_only_once_a_cut_run_s_leader_is_reaped() {
    let (updates, inputs) = channel();
    let close = CancellationToken::new();
    let reaped = CancellationToken::new();
    let runs = Cell::new(0);
    let run = || {
        runs.set(runs.get() + 1);
        if runs.get() == 2 {
            assert!(
                reaped.is_cancelled(),
                "a run started while the leader lives"
            );
            close.cancel();
        }
        run_with_held_reap(&close, &reaped)
    };
    let releasing = async {
        let (_, _inputs) = next(inputs).await;
        reaped.cancel();
    };
    // A pause of no length has fired by its first poll, so only the reap can hold a run back.
    let repeating = repeat(run, Duration::ZERO, &close, &updates);
    let both = async { nuclei::join!(repeating, releasing) };
    nuclei::time::timeout(STALL_CEILING, both)
        .await
        .expect("the reaped leader lets the next run start");
    assert_eq!(runs.get(), 2);
}

#[nuclei::test]
async fn what_a_finished_run_was_still_forking_is_ended() {
    for _ in 0..RUNS {
        let held = Held::new();
        // The command ends once what it left behind says it is forking.
        let command = held.by(&format!(
            "mkfifo '{left}'; exec 5<>'{left}'; \
             ( n=0; while [ $n -lt 64 ]; do sleep 1009 & n=$((n+1)); \
             [ $n = 1 ] && echo go >&5; done; wait ) & read go <&5; echo done",
            left = held.path.with_extension("left").display()
        ));
        let line = first_run(&command).await;
        assert_eq!(line.as_deref(), Some("done"));
        held.all_gone().await;
    }
}

#[nuclei::test]
async fn closing_the_shell_while_the_command_is_forking_leaves_nothing() {
    for _ in 0..RUNS {
        let held = Held::new();
        let status = every(&held.by(FORKING), UNREACHED_DEADLINE);
        let (updates, _inputs) = channel();
        let stop = CancellationToken::new();
        let closing = async {
            let held = held.forking().await;
            stop.cancel();
            held
        };
        let following = follow(status, UNREACHED_DEADLINE, stop.clone(), updates);
        let ((), held) = nuclei::join!(following, closing);
        held.gone().await;
    }
}

#[nuclei::test]
async fn closing_the_shell_ends_a_running_command_which_had_no_terminal() {
    let held = Held::new();
    let status = every(&Held::running(&held.path), UNREACHED_DEADLINE);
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
    let following = follow(status, UNREACHED_DEADLINE, stop.clone(), updates);
    let both = async { nuclei::join!(following, closing) };
    let ((), held) = nuclei::time::timeout(STALL_CEILING, both)
        .await
        .expect("closing ends the run");
    assert_eq!(held.line().await.0, None);
}

#[nuclei::test]
async fn a_hangup_ends_a_running_command_before_it_ends_the_shell() {
    const PIPE: &str = "GENTS_TEST_STATUS_HANGUP_PIPE";
    if let Some(pipe) = std::env::var_os(PIPE) {
        // It starts ignoring both, as under `nohup`, and the run listens for neither then.
        for signal in [libc::SIGHUP, libc::SIGTERM] {
            restore_default(signal);
        }
        let command = format!(
            "exec 3>'{}'; echo $$ >&3; {FORKING}",
            pipe.to_str().unwrap()
        );
        let (updates, _inputs) = channel();
        let stop = CancellationToken::new();
        let status = every(&command, UNREACHED_DEADLINE);
        follow(status, UNREACHED_DEADLINE, stop, updates).await;
        return;
    }
    for ending in [libc::SIGHUP, libc::SIGTERM].into_iter().cycle().take(RUNS) {
        let held = Held::new();
        let mut shell = run_again("a_hangup_ends_a_running_command_before_it_ends_the_shell");
        shell.env(PIPE, &held.path);
        // SAFETY: the closure only calls `signal`, which is async-signal-safe.
        unsafe {
            use std::os::unix::process::CommandExt;
            shell.as_std_mut().pre_exec(|| {
                for signal in [libc::SIGHUP, libc::SIGTERM] {
                    libc::signal(signal, libc::SIG_IGN);
                }
                Ok(())
            });
        }
        let mut shell = gents_store::native_spawn::spawn_nuclei(&mut shell).unwrap();
        let held = held.forking().await;
        let pid = i32::try_from(shell.id()).unwrap();
        // SAFETY: signalling the child spawned above, which is not reaped yet.
        assert_eq!(unsafe { libc::kill(pid, ending) }, 0);
        let ended = nuclei::time::timeout(STALL_CEILING, shell.wait())
            .await
            .expect("the signal ends the shell")
            .unwrap();
        assert_eq!(ended.signal(), Some(ending), "{ended:?}");
        held.gone().await;
    }
}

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

#[derive(Clone, Default)]
struct Warned(Arc<Mutex<Vec<(&'static str, String)>>>);

impl Warned {
    fn take(&self) -> Vec<(&'static str, String)> {
        std::mem::take(&mut self.0.lock().unwrap())
    }
}

struct Text(String);

impl tracing::field::Visit for Text {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        let _ = write!(self.0, "{field}={value:?} ");
    }
}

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
        let mut text = Text(String::new());
        event.record(&mut text);
        let heard = (event.metadata().target(), text.0);
        self.0.lock().unwrap().push(heard);
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

/// External premise: a filter that matches no test exits 0.
const PASSED: i32 = 7;

/// Runs `test` again as a process of its own, whose one subscriber no other test's records reach.
/// There it returns what collects them, and the test exits with [`PASSED`].
async fn alone(test: &str) -> Option<Warned> {
    const CHILD: &str = "GENTS_TEST_STATUS_LOG_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let warned = Warned::default();
        tracing::subscriber::set_global_default(warned.clone()).unwrap();
        return Some(warned);
    }
    let mut shell = run_again(test);
    shell.env(CHILD, "1");
    let mut shell = gents_store::native_spawn::spawn_nuclei(&mut shell).unwrap();
    let ended = nuclei::time::timeout(STALL_CEILING, shell.wait())
        .await
        .expect("the run ends")
        .unwrap();
    assert_eq!(ended.code(), Some(PASSED), "{ended:?}");
    None
}

#[nuclei::test]
async fn the_system_log_is_given_the_targets_the_status_warnings_carry() {
    let test = "the_system_log_is_given_the_targets_the_status_warnings_carry";
    let Some(warned) = alone(test).await else {
        return;
    };
    assert_eq!(first_run("exit 3").await, None);
    {
        let home = tempfile::tempdir().unwrap();
        let real = home.path().join("real.json");
        std::fs::write(&real, json!({"status": {"command": "a"}}).to_string()).unwrap();
        std::os::unix::fs::symlink(&real, home.path().join("shell.json")).unwrap();
        assert_eq!(read_status(home.path()), None);
    }
    outlive_the_reap_bound().await;
    let targets: Vec<_> = warned
        .take()
        .into_iter()
        .map(|(target, _)| target)
        .collect();
    assert_eq!(targets, SYSTEM_LOG_TARGETS);
    std::process::exit(PASSED);
}

#[nuclei::test]
async fn a_shell_json_that_is_not_taken_is_warned_about_once_with_its_place() {
    let test = "a_shell_json_that_is_not_taken_is_warned_about_once_with_its_place";
    let Some(warned) = alone(test).await else {
        return;
    };
    {
        let home = tempfile::tempdir().unwrap();
        let file = home.path().join("shell.json");
        std::fs::write(&file, "{\"status\":\n{\"command\":\"s3cret\"},}").unwrap();
        let mut logging = false;
        assert_eq!(prefs::read_status(home.path(), || logging = true), None);
        assert!(logging, "the system log is set up with no command to run");
        let heard = warned.take();
        let [(target, text)] = heard.as_slice() else {
            panic!("{heard:?}");
        };
        assert_eq!(*target, prefs::LOG_TARGET);
        assert!(text.contains(&file.display().to_string()), "{text}");
        assert!(text.contains("at line 2 column "), "{text}");
        assert!(!text.contains("s3cret"), "{text}");
    }
    std::process::exit(PASSED);
}

#[test]
fn the_system_log_is_set_up_for_a_shell_with_no_status_command() {
    let home = tempfile::tempdir().unwrap();
    for contents in [None, Some(json!({"keys": "vim"}))] {
        if let Some(contents) = &contents {
            std::fs::write(home.path().join("shell.json"), contents.to_string()).unwrap();
        }
        let mut logging = false;
        assert_eq!(prefs::read_status(home.path(), || logging = true), None);
        assert!(
            logging,
            "{contents:?}: a `!` command's warnings have no log"
        );
    }
}

#[nuclei::test]
async fn a_refused_status_command_is_warned_about_by_what_refused_it() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let test = "a_refused_status_command_is_warned_about_by_what_refused_it";
    let Some(warned) = alone(test).await else {
        return;
    };
    let refused = |home: &Path, why: &str| {
        assert_eq!(read_status(home), None, "{why}");
        let heard = warned.take();
        let [(_, text)] = heard.as_slice() else {
            panic!("{why}: {heard:?}");
        };
        assert!(text.contains(why), "{text}");
    };
    {
        let folder = tempfile::tempdir().unwrap();
        let home = folder.path();
        let file = home.join("shell.json");
        let saved = json!({"status": {"command": "a"}}).to_string();
        let real = home.join("real.json");
        std::fs::write(&real, &saved).unwrap();
        symlink(&real, &file).unwrap();
        refused(home, "shell.json is a link");

        std::fs::remove_file(&file).unwrap();
        let spelled = home.join("Shell.json");
        std::fs::write(&spelled, &saved).unwrap();
        // External premise: only a case-insensitive volume opens `Shell.json` as `shell.json`.
        if file.exists() {
            refused(home, "another spelling");
        }

        std::fs::remove_file(&spelled).unwrap();
        std::fs::write(&file, &saved).unwrap();
        let mode = |mode| std::fs::set_permissions(home, std::fs::Permissions::from_mode(mode));
        mode(0o300).unwrap();
        // External premise: root lists a folder whatever its mode says.
        if std::fs::read_dir(home).is_err() {
            refused(home, "cannot be listed");
        }
        mode(0o700).unwrap();
    }
    std::process::exit(PASSED);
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
        let status = every("true", UNREACHED_DEADLINE);
        follow(status, UNREACHED_DEADLINE, stop, updates).await;
        for signal in [libc::SIGHUP, libc::SIGTERM] {
            // SAFETY: raising a signal reads no memory.
            unsafe { libc::raise(signal) };
        }
        return;
    }
    for (ignored, ends) in [(0, libc::SIGHUP), (libc::SIGHUP, libc::SIGTERM)] {
        let mut shell =
            run_again("a_shell_done_following_ends_on_the_signals_it_would_have_without_a_command");
        shell.env(IGNORED, ignored.to_string());
        let mut shell = gents_store::native_spawn::spawn_nuclei(&mut shell).unwrap();
        let ended = nuclei::time::timeout(STALL_CEILING, shell.wait())
            .await
            .expect("the shell ends")
            .unwrap();
        assert_eq!(ended.signal(), Some(ends), "ignoring {ignored}: {ended:?}");
    }
}
