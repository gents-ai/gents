//! The browser under a preview: a system Chrome, Chromium or Edge, headless,
//! driven over the DevTools protocol via `--remote-debugging-pipe` on Unix (so
//! no loopback DevTools TCP port is exposed to other local processes).

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
#[cfg(not(unix))]
use futures::{SinkExt, StreamExt};
#[cfg(not(unix))]
use gents_store::ws::Message;
#[cfg(unix)]
use nuclei::io::AsyncWriteExt;
use nuclei::io::{AsyncBufReadExt, BufReader};
use nuclei::process::{Child, Command};
use nuclei::sync::{mpsc, oneshot};
use rapidhash::{HashMapExt, RapidHashMap};
use serde_json::{json, Value};

const COMMAND_DEADLINE: Duration = Duration::from_secs(45);
#[cfg(not(unix))]
const LAUNCH_DEADLINE: Duration = Duration::from_secs(20);
const CLOSE_DEADLINE: Duration = Duration::from_secs(5);
#[cfg(not(unix))]
const LISTENING_PREFIX: &str = "DevTools listening on ";

#[cfg(target_os = "macos")]
const BROWSER_APPS: &[&str] = &[
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    "/Applications/Chromium.app/Contents/MacOS/Chromium",
    "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
];
#[cfg(not(target_os = "macos"))]
const BROWSER_APPS: &[&str] = &[];
const BROWSER_COMMANDS: &[&str] = &[
    "google-chrome",
    "google-chrome-stable",
    "chromium",
    "chromium-browser",
    "microsoft-edge",
    "microsoft-edge-stable",
    "chrome",
    "msedge",
];

/// The first system browser this machine has.
pub(super) fn find() -> Result<PathBuf> {
    let on_path = std::env::var_os("PATH").into_iter().flat_map(|path| {
        std::env::split_paths(&path)
            .flat_map(|dir| BROWSER_COMMANDS.iter().map(move |name| dir.join(name)))
            .collect::<Vec<_>>()
    });
    let search_locations = if BROWSER_APPS.is_empty() {
        format!("on PATH for {}", BROWSER_COMMANDS.join(", "))
    } else {
        format!(
            "in /Applications and on PATH for {}",
            BROWSER_COMMANDS.join(", ")
        )
    };
    BROWSER_APPS
        .iter()
        .map(PathBuf::from)
        .chain(on_path)
        .find(|path| path.is_file())
        .with_context(|| {
            format!(
                "ux preview needs a system browser and found none; install Google Chrome, Chromium or Microsoft Edge (looked {search_locations})"
            )
        })
}

/// One DevTools event, with the session it came from.
pub(super) struct Event {
    pub method: String,
    pub params: Value,
}

type Pending = Arc<Mutex<RapidHashMap<u64, oneshot::Sender<Value>>>>;

/// A DevTools connection: commands and their replies. Events arrive on the
/// receiver [`Self::connect`] returns, in order, while commands run.
pub(super) struct Cdp {
    commands: mpsc::UnboundedSender<String>,
    pending: Pending,
    next_id: AtomicU64,
}

impl Cdp {
    #[cfg(not(unix))]
    async fn connect(url: &str) -> Result<(Self, mpsc::UnboundedReceiver<Event>)> {
        let (socket, _) = gents_store::ws::connect(url)
            .await
            .context("connecting to the browser's DevTools socket")?;
        let (mut sink, mut stream) = socket.split();
        let (commands, mut outbound) = mpsc::unbounded_channel::<String>();
        nuclei::spawn(async move {
            while let Some(text) = outbound.recv().await {
                if sink.send(Message::Text(text.into())).await.is_err() {
                    break;
                }
            }
        })
        .detach();
        let pending: Pending = Arc::new(Mutex::new(RapidHashMap::new()));
        let replies = pending.clone();
        let (events, received) = mpsc::unbounded_channel();
        nuclei::spawn(async move {
            while let Some(Ok(message)) = stream.next().await {
                let Message::Text(text) = message else {
                    continue;
                };
                Self::dispatch_frame(&text, &replies, &events);
            }
            replies
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clear();
        })
        .detach();
        Ok((
            Self {
                commands,
                pending,
                next_id: AtomicU64::new(1),
            },
            received,
        ))
    }

    #[cfg(unix)]
    fn connect_pipe(
        mut writer: nuclei::net::unix::pipe::Sender,
        reader: nuclei::net::unix::pipe::Receiver,
    ) -> (Self, mpsc::UnboundedReceiver<Event>) {
        let (commands, mut outbound) = mpsc::unbounded_channel::<String>();
        nuclei::spawn(async move {
            while let Some(mut text) = outbound.recv().await {
                text.push('\0');
                if writer.write_all(text.as_bytes()).await.is_err() {
                    break;
                }
            }
        })
        .detach();
        let pending: Pending = Arc::new(Mutex::new(RapidHashMap::new()));
        let replies = pending.clone();
        let (events, received) = mpsc::unbounded_channel();
        nuclei::spawn(async move {
            const MAX_CDP_FRAME_BYTES: usize = 16 * 1024 * 1024;
            let mut reader = BufReader::new(reader);
            let mut buf = Vec::new();
            loop {
                buf.clear();
                let mut frame_too_large = false;
                loop {
                    let available = match reader.fill_buf().await {
                        Ok([]) => {
                            buf.clear();
                            break;
                        }
                        Ok(chunk) => chunk,
                        Err(_) => {
                            buf.clear();
                            break;
                        }
                    };
                    if let Some(pos) = available.iter().position(|&b| b == 0) {
                        if buf.len().saturating_add(pos) > MAX_CDP_FRAME_BYTES {
                            frame_too_large = true;
                        } else {
                            buf.extend_from_slice(&available[..pos]);
                        }
                        reader.consume(pos + 1);
                        break;
                    }
                    let len = available.len();
                    if buf.len().saturating_add(len) > MAX_CDP_FRAME_BYTES {
                        frame_too_large = true;
                        buf.clear();
                    } else if !frame_too_large {
                        buf.extend_from_slice(available);
                    }
                    reader.consume(len);
                }
                if frame_too_large {
                    break;
                }
                if buf.is_empty() {
                    break;
                }
                if let Ok(text) = std::str::from_utf8(&buf) {
                    Self::dispatch_frame(text, &replies, &events);
                }
            }
            replies
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clear();
        })
        .detach();
        (
            Self {
                commands,
                pending,
                next_id: AtomicU64::new(1),
            },
            received,
        )
    }

    fn dispatch_frame(text: &str, replies: &Pending, events: &mpsc::UnboundedSender<Event>) {
        let Ok(value) = serde_json::from_str::<Value>(text) else {
            return;
        };
        if let Some(id) = value.get("id").and_then(Value::as_u64) {
            let waiter = replies
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&id);
            if let Some(waiter) = waiter {
                let _ = waiter.send(value);
            }
        } else if let Some(method) = value.get("method").and_then(Value::as_str) {
            let _ = events.send(Event {
                method: method.to_owned(),
                params: value.get("params").cloned().unwrap_or(Value::Null),
            });
        }
    }

    /// Runs one command, on `session` when given, and answers its result.
    pub(super) async fn send(
        &self,
        session: Option<&str>,
        method: &str,
        params: Value,
    ) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (waiter, reply) = oneshot::channel();
        self.pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id, waiter);
        let mut message = json!({ "id": id, "method": method, "params": params });
        if let Some(session) = session {
            message["sessionId"] = json!(session);
        }
        self.commands
            .send(message.to_string())
            .map_err(|_| anyhow!("{method}: the browser connection closed"))?;
        let reply = nuclei::time::timeout(COMMAND_DEADLINE, reply)
            .await
            .map_err(|_| anyhow!("{method}: the browser did not answer"))?
            .map_err(|_| anyhow!("{method}: the browser connection closed"))?;
        if let Some(error) = reply.get("error") {
            bail!(
                "{method}: {}",
                error["message"].as_str().unwrap_or("failed")
            );
        }
        Ok(reply.get("result").cloned().unwrap_or(Value::Null))
    }
}

/// A launched browser with its profile; dropping it kills the process.
pub(super) struct Browser {
    pub(super) cdp: Arc<Cdp>,
    pub(super) events: Option<mpsc::UnboundedReceiver<Event>>,
    child: Child,
    _profile: tempfile::TempDir,
}

const CHROME_BASE_ARGS: &[&str] = &[
    "--headless=new",
    "--no-first-run",
    "--no-default-browser-check",
    "--disable-extensions",
    "--disable-background-networking",
    "--disable-component-update",
    "--disable-sync",
    "--hide-scrollbars",
    // keeps the sandboxed frame in a process of its own, the path
    // the frame's DevTools session (`Target.setAutoAttach`) rides
    "--enable-features=IsolateSandboxedIframes",
    "about:blank",
];

impl Browser {
    #[cfg(unix)]
    pub(super) async fn launch(path: &Path) -> Result<Self> {
        use std::os::unix::io::{IntoRawFd, OwnedFd};
        use std::os::unix::process::CommandExt as _;

        fn make_pipe() -> Result<(OwnedFd, OwnedFd)> {
            let (reader, writer) = std::io::pipe().context("creating DevTools pipe")?;
            Ok((OwnedFd::from(reader), OwnedFd::from(writer)))
        }

        let profile = tempfile::tempdir().context("creating the browser profile")?;
        let (child_read, parent_write) = make_pipe()?;
        let (parent_read, child_write) = make_pipe()?;
        let child_read_raw = child_read.into_raw_fd();
        let child_write_raw = child_write.into_raw_fd();

        let mut command = Command::new(path);
        command
            .args(CHROME_BASE_ARGS)
            .arg("--remote-debugging-pipe")
            .arg(format!("--user-data-dir={}", profile.path().display()))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        // SAFETY: only async-signal-safe `dup2`/`close`/`fcntl` calls run in `pre_exec`.
        unsafe {
            command.as_std_mut().pre_exec(move || {
                // Handle overlap if child_write_raw happens to be fd 3.
                let cr = child_read_raw;
                let mut cw = child_write_raw;
                if cw == 3 {
                    let moved = libc::fcntl(cw, libc::F_DUPFD_CLOEXEC, 5);
                    if moved < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    libc::close(cw);
                    cw = moved;
                }
                if cr != 3 {
                    if libc::dup2(cr, 3) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    libc::close(cr);
                } else if libc::fcntl(3, libc::F_SETFD, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if cw != 4 {
                    if libc::dup2(cw, 4) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    libc::close(cw);
                } else if libc::fcntl(4, libc::F_SETFD, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let spawned = command
            .spawn()
            .with_context(|| format!("launching {}", path.display()));
        // SAFETY: close the child pipe ends in the parent regardless of spawn outcome.
        unsafe {
            libc::close(child_read_raw);
            libc::close(child_write_raw);
        }
        let mut child = spawned?;
        if let Some(stderr) = child.stderr.take() {
            let mut lines = BufReader::new(stderr).lines();
            nuclei::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} })
                .detach();
        }
        let writer = nuclei::io::Handle::new(std::io::PipeWriter::from(parent_write))
            .context("wrapping DevTools write pipe")?;
        let reader = nuclei::io::Handle::new(std::io::PipeReader::from(parent_read))
            .context("wrapping DevTools read pipe")?;
        let (cdp, events) = Cdp::connect_pipe(writer, reader);
        Ok(Self {
            cdp: Arc::new(cdp),
            events: Some(events),
            child,
            _profile: profile,
        })
    }

    #[cfg(not(unix))]
    pub(super) async fn launch(path: &Path) -> Result<Self> {
        let profile = tempfile::tempdir().context("creating the browser profile")?;
        let mut child = Command::new(path)
            .args(CHROME_BASE_ARGS)
            .arg("--remote-debugging-port=0")
            .arg(format!("--user-data-dir={}", profile.path().display()))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("launching {}", path.display()))?;
        let mut lines = BufReader::new(child.stderr.take().context("browser stderr")?).lines();
        let endpoint = nuclei::time::timeout(LAUNCH_DEADLINE, async {
            while let Some(line) = lines.next_line().await? {
                if let Some(url) = line.strip_prefix(LISTENING_PREFIX) {
                    return Ok(url.trim().to_owned());
                }
            }
            bail!("the browser exited before opening DevTools")
        })
        .await
        .context("the browser did not open DevTools in time")??;
        // A browser blocks once its stderr pipe fills; keep it drained.
        nuclei::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} }).detach();
        let (cdp, events) = Cdp::connect(&endpoint).await?;
        Ok(Self {
            cdp: Arc::new(cdp),
            events: Some(events),
            child,
            _profile: profile,
        })
    }

    /// Asks the browser to quit and waits for it; a browser that refuses is
    /// killed when this value drops.
    pub(super) async fn close(mut self) {
        let _ = self.cdp.send(None, "Browser.close", json!({})).await;
        let _ = nuclei::time::timeout(CLOSE_DEADLINE, self.child.wait()).await;
    }
}
