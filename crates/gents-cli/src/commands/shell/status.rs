use std::future::Future;
use std::io;
use std::process::{ExitStatus, Stdio};
use std::sync::mpsc::Sender;
use std::time::Duration;

use anyhow::{anyhow, Context};
use futures_util::FutureExt;
use gents_shell::source::{Input, Update};
use nuclei::process::Child;
use nuclei::sync::CancellationToken;

use self::signals::{end_by, ending_signal, stop_heeding};
use self::text::{first_line, shown};
use super::bang::{Group, Groups};

mod signals;
#[cfg(all(test, unix))]
mod tests;
mod text;

pub(super) const LOG_TARGET: &str = module_path!();

pub(super) const TIMEOUT: Duration = Duration::from_secs(10);
/// What left the command's process group can hold its output open.
const DRAIN_GRACE: Duration = Duration::from_millis(200);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct StatusCommand {
    pub(super) command: String,
    pub(super) every: Duration,
}

pub(super) async fn follow(
    status: StatusCommand,
    timeout: Duration,
    stop: CancellationToken,
    updates: Sender<Input>,
) {
    let mut ending = std::pin::pin!(ending_signal());
    let close = stop.child_token();
    let once = || run(&status.command, ran_past(timeout), &close);
    let mut running = std::pin::pin!(repeat(once, status.every, &close, &updates));
    let signalled = nuclei::select! {
        () = &mut running => None,
        signal = &mut ending => Some(signal),
    };
    if let Some(signal) = signalled {
        close.cancel();
        running.await;
        return end_by(signal);
    }
    stop_heeding();
    // One delivered before the defaults were back.
    if let Some(signal) = ending.now_or_never() {
        end_by(signal);
    }
}

/// External premise: a process in uninterruptible sleep, as `df` on a dead network mount, does
/// not die of its kill. Ordering: no other run starts while such a leader lives.
async fn repeat<R, L>(
    mut run: impl FnMut() -> R,
    every: Duration,
    close: &CancellationToken,
    updates: &Sender<Input>,
) where
    R: Future<Output = (anyhow::Result<String>, Option<L>)>,
    L: Future<Output = ()>,
{
    while !close.is_cancelled() {
        let (ran, reap) = run().await;
        if close.is_cancelled() {
            return;
        }
        let line = ran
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
        if let Some(reap) = reap {
            let _ = close.run_until_cancelled(reap).await;
        }
        let _ = close.run_until_cancelled(nuclei::time::sleep(every)).await;
    }
}

async fn ran_past(timeout: Duration) -> anyhow::Error {
    nuclei::time::sleep(timeout).await;
    anyhow!("it ran past {timeout:?}")
}

async fn within<T>(
    limit: impl Future<Output = anyhow::Error>,
    finishing: impl Future<Output = T>,
) -> anyhow::Result<T> {
    // `limit` is looked at first: a command that never stops printing spends the task's whole
    // budget in `finishing`, and a spent budget refuses a timer that has fired.
    nuclei::select! {
        biased;
        why = limit => Err(why),
        done = finishing => Ok(done),
    }
}

/// The returned reap may be dropped unawaited: that leaves the reap to nuclei.
async fn run(
    command: &str,
    limit: impl Future<Output = anyhow::Error>,
    close: &CancellationToken,
) -> (anyhow::Result<String>, Option<impl Future<Output = ()>>) {
    let mut child = match spawn(command) {
        Ok(child) => child,
        Err(error) => {
            return (Err(anyhow::Error::new(error).context("starting it")), None);
        }
    };
    let mut group = Group::of(&child, &Groups::default());
    let mut line = Vec::new();
    let finishing = finish(&mut child, &mut group, &mut line);
    let ran = close.run_until_cancelled(within(limit, finishing)).await;
    let why = match ran {
        Some(Ok(Ok(status))) if status.success() => {
            return (shown(&line).context("it printed nothing"), None);
        }
        Some(Ok(Ok(status))) => return (Err(anyhow!("it ended with {status}")), None),
        Some(Ok(Err(error))) => anyhow::Error::new(error).context("waiting for it"),
        Some(Err(why)) => why,
        None => anyhow!("the shell closed while it ran"),
    };
    group.end(&mut child).await;
    group.release(None).await;
    let reap = async move {
        let _ = child.wait().await;
    };
    (Err(why), Some(reap))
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
        // A session of its own: a process group to end whole, with no terminal, so no prompt
        // draws over the shell and the terminal's hang-up does not reach the command.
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

async fn finish(
    child: &mut Child,
    group: &mut Group,
    line: &mut Vec<u8>,
) -> io::Result<ExitStatus> {
    let stdout = child.stdout.take();
    let exited = CancellationToken::new();
    let waiting = async {
        let status = match group.leader_exit(child).await {
            Ok(()) => {
                group.end(child).await;
                group.release(None).await;
                child.wait().await
            }
            Err(error) => Err(error),
        };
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
