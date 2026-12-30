#[cfg(unix)]
use std::os::fd::{AsRawFd, OwnedFd};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::pin::Pin;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::Arc;
use std::task::{ready, Context, Poll};
use std::time::Duration;

use anyhow::{bail, Context as _, Result};
use gents_desktop_bridge::client_runtime::{ClientRuntime, ClientRuntimeOptions};
use gents_desktop_bridge::host::{local, ClientHost};
use gents_store::client_journal::paths::DesktopPaths;
use nuclei::io::unix::AsyncFd;
use nuclei::io::{AsyncRead, AsyncWrite, AsyncWriteExt, Interest};
use nuclei::sync::CancellationToken;

/// A private bootstrap has no attachment owner until the core reports ready.
/// Dropping its parent must also dismiss an outstanding system authentication
/// request; after readiness the installation owns its ordinary idle lifetime.
/// Holds `std::process::Child` rather than `nuclei::process::Child` because
/// `nuclei` 0.5.10's macOS kqueue exit watcher recurses unboundedly between
/// `Shard::watch` and `Shard::exit_came` if `EVFILT_PROC` returns `ESRCH`
/// while a `SIGKILL`-ed child is still in `proc_exit()` (`waitpid` returns 0).
struct StartupChild {
    process: Child,
    ready: bool,
}

impl Drop for StartupChild {
    fn drop(&mut self) {
        if !self.ready {
            let _ = self.process.kill();
            let _ = self.process.wait();
        }
    }
}

struct AsyncPipe(AsyncFd<std::fs::File>);

impl AsyncPipe {
    fn readable(pipe: ChildStdout) -> std::io::Result<Self> {
        Self::new(OwnedFd::from(pipe), Interest::READABLE)
    }

    fn writable(pipe: ChildStdin) -> std::io::Result<Self> {
        Self::new(OwnedFd::from(pipe), Interest::WRITABLE)
    }

    fn new(fd: OwnedFd, interest: Interest) -> std::io::Result<Self> {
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
            interest,
        )?))
    }
}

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

impl AsyncWrite for AsyncPipe {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        use std::io::Write as _;
        loop {
            let mut guard = ready!(self.0.poll_write_ready(cx))?;
            match guard.try_io(|inner| inner.get_ref().write(buf)) {
                Ok(Err(error)) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Ok(result) => return Poll::Ready(result),
                Err(_) => continue,
            }
        }
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_close(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

/// Automatic editor startup performs no system interaction. The editor spawns
/// this helper without a user gesture, so a credential dialog raised here would
/// appear with nothing on screen to explain or dismiss it, and on macOS a
/// missing login keychain turns an ordinary lookup into a destructive system
/// dialog. The prohibition is therefore a property of the process, not of each
/// credential call site: anything this installation reaches for later fails
/// with a status that the editor renders as the explicit unlock action.
/// `--allow-keychain-prompts` is the only lift, and the editor passes it only
/// for the local-history unlock the user asked for.
fn automatic_startup_prevents_system_interaction(editor_store: bool, interactive: bool) -> bool {
    editor_store && !interactive
}

/// The returned guard must live as long as the process serves or attaches; the
/// policy it installs is process-wide, so dropping it early would re-admit
/// dialogs for every later credential access.
fn prevent_startup_system_interaction(
    editor_store: bool,
    interactive: bool,
) -> Result<Option<gents_service::process_resources::KeychainPromptProhibition>> {
    automatic_startup_prevents_system_interaction(editor_store, interactive)
        .then(gents_service::process_resources::prevent_keychain_prompts_guard)
        .transpose()
}

pub async fn serve(
    paths: DesktopPaths,
    editor_store: bool,
    interactive: bool,
    edge: edge::Edge,
) -> Result<()> {
    let _system_interaction = prevent_startup_system_interaction(editor_store, interactive)?;
    let build = installation_build().await?;
    let provider = editor_store.then(|| {
        Arc::new(crate::editor_store::Provider::new(
            paths.root().to_owned(),
            interactive,
            gents_desktop_bridge::host::framing::JoinStream::new(
                nuclei::io::stdin(),
                nuclei::io::stdout(),
            ),
        ))
    });
    let options = match &provider {
        Some(provider) => ClientRuntimeOptions {
            store_key_provider: Some(provider.clone()),
            edge: Some(edge),
            ..Default::default()
        },
        None => ClientRuntimeOptions {
            edge: Some(edge),
            ..Default::default()
        },
    };
    let core = match ClientRuntime::start_with_paths_and_options(paths, options).await {
        Ok(core) => Arc::new(core),
        Err(error) => {
            tracing::error!(error = %format!("{error:#}"), "native client startup failed");
            if let Some(provider) = &provider {
                let _ = provider.failed(&error).await;
            }
            return Err(error);
        }
    };
    let listener = match local::LocalListener::bind(core.paths()).await {
        Ok(listener) => listener,
        Err(error) => {
            core.shutdown().await?;
            return Err(error.into());
        }
    };
    if let Some(provider) = &provider {
        if let Err(error) = provider.ready().await {
            core.shutdown().await?;
            return Err(error);
        }
    }
    drop(provider);
    let stop = CancellationToken::new();
    let interrupt = stop.clone();
    let signal = nuclei::spawn(async move {
        if nuclei::signal::ctrl_c().await.is_ok() {
            interrupt.cancel();
        }
    });
    let host = Arc::new(ClientHost::for_installation(core, build));
    let result = listener.serve_until_idle(host.clone(), stop).await;
    signal.abort();
    let _ = signal.join().await;
    // Only an installation whose store is released answers the retirement
    // that stopped it (Lean `ClientInstallation` `close`, then `acknowledge`).
    let closed = host.close_and_acknowledge_retirement().await;
    result.and(closed)
}

pub async fn attach(paths: DesktopPaths, editor_store: bool, interactive: bool) -> Result<()> {
    let _system_interaction = prevent_startup_system_interaction(editor_store, interactive)?;
    use nuclei::signal::unix::{signal, SignalKind};
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    nuclei::select! {
        result = attach_inner(paths, editor_store, interactive) => result,
        _ = terminate.recv() => Ok(()),
        _ = interrupt.recv() => Ok(()),
    }
}

/// Editors keep attachment stdin open until the helper exits, so host socket
/// EOF must end the attachment even when no more editor input is available.
/// The installation/connect deadline also bounds waiting for a child that
/// remains alive without opening its socket.
async fn attach_inner(paths: DesktopPaths, editor_store: bool, interactive: bool) -> Result<()> {
    let mut bootstrap = editor_store.then(|| {
        crate::editor_store::frames(gents_desktop_bridge::host::framing::JoinStream::new(
            nuclei::io::stdin(),
            nuclei::io::stdout(),
        ))
    });
    let mut bootstrap_finished = false;
    let connection = nuclei::time::timeout(Duration::from_secs(90), async {
        if matches!(inspect_installation(&paths).await?, Installation::Current) {
            let connection = local::connect(&paths).await?;
            if let Some(bootstrap) = &mut bootstrap {
                crate::editor_store::send(bootstrap, &crate::editor_store::Message::Ready).await?;
                bootstrap_finished = true;
            }
            return Ok(connection);
        }
        let _startup = local::startup_lock(&paths).await?;
        let observed = inspect_installation(&paths).await?;
        if matches!(observed, Installation::Current) {
            let connection = local::connect(&paths).await?;
            if let Some(bootstrap) = &mut bootstrap {
                crate::editor_store::send(bootstrap, &crate::editor_store::Message::Ready).await?;
                bootstrap_finished = true;
            }
            return Ok(connection);
        }
        if let Installation::Outdated { build: previous, control } = observed {
            if control != u64::from(gents_desktop_bridge::host::protocol::INSTALLATION_CONTROL_VERSION) {
                let message = "The application serving this history does not support automatic updates. Close the application serving this history, or close all its clients and allow up to three minutes for its shared process to stop, then reconnect. Your history is unchanged.";
                if let Some(bootstrap) = &mut bootstrap {
                    crate::editor_store::send(bootstrap, &crate::editor_store::Message::Error {
                        error: gents_store::client_error::BridgeError::new(
                            gents_store::client_error::BridgeErrorCode::Unsupported, message),
                    }).await?;
                    bootstrap_finished = true;
                }
                bail!(message);
            }
            retire_installation(&paths, &previous).await?;
            gents_store::local::home::wait_for_store_release(paths.root(), paths.node_data_dir()).await?;
            gents_protocol::client_installation::State {
                phase: gents_protocol::client_installation::Phase::Closed,
                attachments: 0,
            }.step(gents_protocol::client_installation::Action::Replace { startup_reserved: true })
                .context("client installation replacement was refused")?;
        }
        let mut command = Command::new(std::env::current_exe()?);
        command
            .arg("--serve")
            .arg("--home")
            .arg(paths.root())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());
        if editor_store {
            command.arg("--editor-store").stdin(Stdio::piped()).stdout(Stdio::piped());
            if interactive { command.arg("--allow-keychain-prompts"); }
        }
        command.process_group(0);
        let mut child = StartupChild {
            process: command.spawn().context("starting the native client installation")?,
            ready: !editor_store,
        };
        if let Some(bootstrap) = &mut bootstrap {
            let input = AsyncPipe::writable(
                child.process.stdin.take().context("missing private store input")?,
            )?;
            let output = AsyncPipe::readable(
                child.process.stdout.take().context("missing private store output")?,
            )?;
            let mut private = crate::editor_store::frames(
                gents_desktop_bridge::host::framing::JoinStream::new(output, input),
            );
            loop {
                let frame = crate::editor_store::receive(&mut private).await?;
                let message: crate::editor_store::Message = serde_json::from_slice(&frame)
                    .context("invalid store bootstrap message")?;
                let ready = matches!(message, crate::editor_store::Message::Ready);
                let failed = matches!(message, crate::editor_store::Message::Error { .. });
                if ready { child.ready = true; }
                bootstrap.send(frame.freeze()).await?;
                if failed || ready { bootstrap_finished = true; }
                if failed { bail!("local history needs attention in the editor"); }
                if ready { break; }
                let reply = crate::editor_store::receive(bootstrap).await?;
                private.send(reply.freeze()).await?;
            }
        }
        loop {
            if let Ok(connection) = local::connect(&paths).await {
                return Ok(connection);
            }
            if let Some(status) = child.process.try_wait()? {
                bail!("client host exited with {status}; inspect the Gents output for the startup error");
            }
            nuclei::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .context("waiting for the native client installation")
    .and_then(std::convert::identity);
    let connection = match connection {
        Ok(connection) => connection,
        Err(error) => {
            if !bootstrap_finished {
                if let Some(bootstrap) = &mut bootstrap {
                    let _ = crate::editor_store::send(bootstrap, &crate::editor_store::Message::Error {
                        error: gents_store::client_error::BridgeError::new(
                            gents_store::client_error::BridgeErrorCode::ClientStartFailed,
                            "The shared history process could not be initialized. Reconnect. If this repeats, close the application serving this history, wait up to three minutes, then reconnect. Your chats are unchanged.",
                        ),
                    }).await;
                }
            }
            return Err(error);
        }
    };
    drop(bootstrap);
    let (mut reader, mut writer) = nuclei::io::split(connection);
    let input = async {
        nuclei::io::copy(&mut nuclei::io::stdin(), &mut writer).await?;
        writer.shutdown().await
    };
    let output = async {
        nuclei::io::copy(&mut reader, &mut nuclei::io::stdout()).await?;
        Result::<(), std::io::Error>::Ok(())
    };
    // If editor stdin ends first, finish sending its bytes and drain the
    // host's final replies before returning.
    let mut input = std::pin::pin!(input);
    let mut output = std::pin::pin!(output);
    nuclei::select! {
        result = &mut output => result?,
        result = &mut input => {
            result?;
            output.await?;
        }
    }
    Ok(())
}

#[derive(Debug)]
enum Installation {
    Missing,
    Current,
    Outdated { build: String, control: u64 },
}

async fn installation_build() -> Result<String> {
    nuclei::task::spawn_blocking(|| {
        let file = std::fs::File::open(std::env::current_exe()?)?;
        let mut hasher = blake3::Hasher::new();
        hasher.update_reader(file)?;
        Ok::<_, anyhow::Error>(hasher.finalize().to_hex().to_string())
    })
    .await
    .context("reading client installation build identity")
}

async fn inspect_installation(paths: &DesktopPaths) -> Result<Installation> {
    let Ok(connection) = local::connect(paths).await else {
        return Ok(Installation::Missing);
    };
    inspect_connection(connection).await
}

async fn inspect_connection<S>(connection: S) -> Result<Installation>
where
    S: nuclei::io::AsyncRead + nuclei::io::AsyncWrite + Unpin,
{
    use bytes::Bytes;
    use gents_desktop_bridge::host::framing::FrameStream;
    use gents_desktop_bridge::host::protocol::{MAX_FRAME_BYTES, PROTOCOL_VERSION};
    let mut frames = FrameStream::new(connection, MAX_FRAME_BYTES);
    frames
        .send(Bytes::from(serde_json::to_vec(&serde_json::json!({
            "kind":"hello", "version":PROTOCOL_VERSION
        }))?))
        .await?;
    let frame = frames.next().await.context("the shared client closed before initialization; reconnect and inspect its output if this repeats")??;
    let hello: serde_json::Value = serde_json::from_slice(&frame)?;
    anyhow::ensure!(
        hello["kind"] == "hello"
            && hello["version"].as_u64().is_some_and(|version| u32::try_from(version).is_ok())
            && hello["maxFrameBytes"].as_u64().is_some()
            && hello["commands"].as_array().is_some_and(|commands| commands.iter().all(serde_json::Value::is_string)),
        "the shared client returned invalid initialization metadata; reconnect and inspect its output if this repeats"
    );
    let required_commands = gents_desktop_bridge::host::protocol::ClientCommand::NAMES
        .iter()
        .map(|name| (*name).to_owned())
        .collect::<Vec<_>>();
    let available_commands = hello["commands"]
        .as_array()
        .expect("validated command inventory")
        .iter()
        .map(|command| command.as_str().expect("validated command name").to_owned())
        .collect::<Vec<_>>();
    let current = gents_protocol::client_installation::can_reuse(
        hello["version"] == PROTOCOL_VERSION,
        hello["maxFrameBytes"] == MAX_FRAME_BYTES,
        &required_commands,
        &available_commands,
    );
    if current {
        Ok(Installation::Current)
    } else {
        Ok(Installation::Outdated {
            build: hello["installationBuild"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            control: hello["installationControlVersion"]
                .as_u64()
                .unwrap_or_default(),
        })
    }
}

async fn retire_installation(paths: &DesktopPaths, expected: &str) -> Result<()> {
    use bytes::Bytes;
    use gents_desktop_bridge::host::framing::FrameStream;
    use gents_desktop_bridge::host::protocol::{MAX_FRAME_BYTES, PROTOCOL_VERSION};
    let mut frames = FrameStream::new(local::connect(paths).await?, MAX_FRAME_BYTES);
    frames
        .send(Bytes::from(serde_json::to_vec(&serde_json::json!({
            "kind":"hello", "version":PROTOCOL_VERSION
        }))?))
        .await?;
    let hello = frames
        .next()
        .await
        .context("shared client closed before update")??;
    let hello: serde_json::Value = serde_json::from_slice(&hello)?;
    anyhow::ensure!(
        hello["installationBuild"] == expected,
        "The shared client changed before the update. Retry the update."
    );
    frames
        .send(Bytes::from(serde_json::to_vec(&serde_json::json!({
            "kind":"retire", "id":1, "expectedBuild":expected
        }))?))
        .await?;
    let mut acknowledged = false;
    while let Some(frame) = frames.next().await {
        let message: serde_json::Value = serde_json::from_slice(&frame?)?;
        if message["kind"] == "response" && message["id"] == 1 {
            anyhow::ensure!(
                message["error"].is_null(),
                "shared client refused the update"
            );
            acknowledged = true;
        }
    }
    anyhow::ensure!(acknowledged, "shared client update was not confirmed");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use gents_desktop_bridge::host::framing::FrameStream;
    use gents_desktop_bridge::host::protocol::{ClientCommand, MAX_FRAME_BYTES, PROTOCOL_VERSION};
    use serde_json::{json, Value};

    #[nuclei::test]
    async fn the_running_handshake_distinguishes_current_embedded_legacy_and_outdated_hosts() {
        for (metadata, usable) in [
            (
                json!({ "installationBuild": "expected", "installationControlVersion": 1 }),
                true,
            ),
            (
                json!({ "installationBuild": null, "installationControlVersion": 0 }),
                true,
            ),
            (json!({}), true),
            (
                json!({ "installationBuild": "different-compatible-build", "installationControlVersion": 1 }),
                true,
            ),
            (
                json!({ "installationBuild": "different-incompatible-build", "installationControlVersion": 1 }),
                false,
            ),
        ] {
            let (client, server) = nuclei::io::duplex(64 * 1024);
            let mut commands = ClientCommand::NAMES.to_vec();
            if metadata["installationBuild"] == "different-incompatible-build" {
                commands.retain(|name| *name != ClientCommand::NAMES[0]);
            }
            let mut hello = json!({ "kind": "hello", "version": PROTOCOL_VERSION,
                "commands": commands, "maxFrameBytes": MAX_FRAME_BYTES });
            hello
                .as_object_mut()
                .unwrap()
                .extend(metadata.as_object().unwrap().clone());
            let serve = async {
                let mut server = FrameStream::new(server, MAX_FRAME_BYTES);
                let request: Value =
                    serde_json::from_slice(&server.next().await.unwrap().unwrap()).unwrap();
                assert_eq!(
                    request,
                    json!({ "kind": "hello", "version": PROTOCOL_VERSION })
                );
                server
                    .send(Bytes::from(serde_json::to_vec(&hello).unwrap()))
                    .await
                    .unwrap();
            };
            let (observed, ()) = nuclei::join!(inspect_connection(client), serve);
            assert_eq!(
                matches!(observed.unwrap(), Installation::Current),
                usable,
                "{hello}"
            );
        }
    }

    #[nuclei::test]
    async fn missing_or_invalid_initialization_does_not_claim_a_known_outdated_host() {
        for reply in [None, Some(json!({ "kind": "updated", "sequence": 1 }))] {
            let (client, server) = nuclei::io::duplex(64 * 1024);
            let serve = async {
                let mut server = FrameStream::new(server, MAX_FRAME_BYTES);
                server.next().await.unwrap().unwrap();
                if let Some(reply) = reply {
                    server
                        .send(Bytes::from(serde_json::to_vec(&reply).unwrap()))
                        .await
                        .unwrap();
                }
            };
            let (observed, ()) = nuclei::join!(inspect_connection(client), serve);
            assert!(
                observed.is_err(),
                "an unidentified host must not be selected for retirement"
            );
        }
    }

    #[nuclei::test]
    async fn unready_startup_child_pipes_exchange_data_and_drop_reaps_the_child() {
        use nuclei::io::{AsyncReadExt, AsyncWriteExt};

        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", "read line; printf '%s\\n' \"$line\"; exec sleep 60"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = StartupChild {
            process: command.spawn().unwrap(),
            ready: false,
        };
        let pid = child.process.id() as libc::pid_t;
        let mut input = AsyncPipe::writable(child.process.stdin.take().unwrap()).unwrap();
        let mut output = AsyncPipe::readable(child.process.stdout.take().unwrap()).unwrap();
        input.write_all(b"ping\n").await.unwrap();
        input.flush().await.unwrap();
        let mut reply = [0u8; 5];
        output.read_exact(&mut reply).await.unwrap();
        assert_eq!(&reply, b"ping\n");
        drop(input);
        drop(output);
        drop(child);
        // SAFETY: signal 0 only checks whether `pid` still exists (including as a zombie).
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::ESRCH)
        );
    }

    #[test]
    fn only_an_editor_store_startup_without_an_unlock_prohibits_system_interaction() {
        for (editor_store, interactive, expected) in [
            (true, false, true),
            (true, true, false),
            (false, false, false),
            (false, true, false),
        ] {
            assert_eq!(
                automatic_startup_prevents_system_interaction(editor_store, interactive),
                expected,
                "editor_store={editor_store} interactive={interactive}"
            );
        }
    }

    /// Reads and writes only the process-global interaction policy, which opens
    /// no Keychain and can raise no dialog. It runs in a re-executed child so
    /// the policy change cannot reach this test process or a concurrent test.
    #[cfg(target_os = "macos")]
    #[test]
    fn an_automatic_editor_startup_cannot_raise_a_system_dialog() {
        const CHILD: &str = "GENTS_CLIENT_HOST_STARTUP_UI_POLICY_TEST_CHILD";
        if std::env::var_os(CHILD).is_some() {
            use security_framework::os::macos::keychain::SecKeychain;

            assert!(SecKeychain::user_interaction_allowed().unwrap());
            let prohibition = prevent_startup_system_interaction(true, false).unwrap();
            assert!(prohibition.is_some());
            assert!(!SecKeychain::user_interaction_allowed().unwrap());
            drop(prohibition);
            assert!(SecKeychain::user_interaction_allowed().unwrap());
            for (editor_store, interactive) in [(true, true), (false, false), (false, true)] {
                let lifted = prevent_startup_system_interaction(editor_store, interactive).unwrap();
                assert!(lifted.is_none());
                assert!(SecKeychain::user_interaction_allowed().unwrap());
                drop(lifted);
            }
            return;
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "native::tests::an_automatic_editor_startup_cannot_raise_a_system_dialog",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
