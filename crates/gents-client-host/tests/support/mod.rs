use anyhow::{ensure, Context, Result};
use bytes::Bytes;
use futures::{SinkExt, StreamExt};
use gents_desktop_bridge::host::protocol;
use gents_store::client_error::BridgeError;
use gents_store::client_journal::paths::DesktopPaths;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio_util::codec::{FramedRead, FramedWrite, LengthDelimitedCodec};

pub mod homes;

pub struct Attachment {
    child: Child,
    pub(super) installation_build: Option<String>,
    input: Option<FramedWrite<ChildStdin, LengthDelimitedCodec>>,
    output: FramedRead<ChildStdout, LengthDelimitedCodec>,
    saw_update: bool,
}

pub fn native_binary(name: &str) -> Result<PathBuf> {
    let directory = match std::env::var_os("GENTS_NATIVE_TEST_BIN_DIR") {
        Some(directory) => PathBuf::from(directory),
        None => Path::new(env!("CARGO_BIN_EXE_gents-client-host"))
            .parent()
            .context("native binary directory")?
            .to_owned(),
    };
    ensure!(
        directory.is_absolute(),
        "GENTS_NATIVE_TEST_BIN_DIR must be absolute"
    );
    let binary = directory.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    ensure!(
        binary.is_file(),
        "native test binary is missing: {}",
        binary.display()
    );
    Ok(binary)
}

impl Attachment {
    pub async fn start(paths: &DesktopPaths) -> Self {
        Self::start_with_binary(paths, &native_binary("gents-client-host").unwrap()).await
    }

    pub async fn start_with_binary(paths: &DesktopPaths, binary: &Path) -> Self {
        let home_root = paths
            .root()
            .parent()
            .expect("client home parent")
            .to_owned();
        let homes = tokio::task::spawn_blocking(move || homes::ProcessHomes::under(&home_root))
            .await
            .expect("native process homes");
        let mut child = Command::new(binary)
            .arg("--stdio")
            .arg("--home")
            .arg(paths.root())
            .envs(homes.env())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let input = FramedWrite::new(child.stdin.take().unwrap(), LengthDelimitedCodec::new());
        let output = FramedRead::new(child.stdout.take().unwrap(), LengthDelimitedCodec::new());
        let mut attachment = Self {
            child,
            installation_build: None,
            input: Some(input),
            output,
            saw_update: false,
        };
        attachment
            .send(json!({"kind":"hello", "version":protocol::PROTOCOL_VERSION}))
            .await;
        let hello = attachment.next().await;
        assert_eq!(hello["kind"], "hello");
        assert_eq!(hello["version"], protocol::PROTOCOL_VERSION);
        attachment.installation_build = hello["installationBuild"].as_str().map(str::to_owned);
        attachment
    }

    pub async fn send(&mut self, message: Value) {
        self.input
            .as_mut()
            .expect("open attachment input")
            .send(Bytes::from(serde_json::to_vec(&message).unwrap()))
            .await
            .unwrap();
    }

    pub async fn next(&mut self) -> Value {
        self.next_before(tokio::time::Instant::now() + Duration::from_secs(30))
            .await
    }

    async fn next_before(&mut self, deadline: tokio::time::Instant) -> Value {
        let bytes = tokio::time::timeout_at(deadline, self.output.next())
            .await
            .expect("native reply deadline")
            .expect("native output closed")
            .unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        if value["kind"] == "updated" {
            self.saw_update = true;
        }
        value
    }

    #[cfg_attr(not(feature = "runtime-e2e"), allow(dead_code))]
    pub async fn wait_for_update(&mut self) -> Result<()> {
        if std::mem::take(&mut self.saw_update) {
            return Ok(());
        }
        while let Some(frame) = self.output.next().await {
            let value: Value = serde_json::from_slice(&frame?)?;
            if value["kind"] == "updated" {
                self.saw_update = false;
                return Ok(());
            }
        }
        anyhow::bail!("native output closed before an update arrived")
    }

    pub async fn call(&mut self, id: u32, name: &str, args: Value) -> Value {
        self.try_call(id, name, args)
            .await
            .unwrap_or_else(|error| panic!("{name}: {error}"))
    }

    pub async fn try_call(
        &mut self,
        id: u32,
        name: &str,
        args: Value,
    ) -> Result<Value, BridgeError> {
        self.try_call_with_timeout(id, name, args, Duration::from_secs(30))
            .await
    }

    pub async fn try_call_with_timeout(
        &mut self,
        id: u32,
        name: &str,
        args: Value,
        timeout: Duration,
    ) -> Result<Value, BridgeError> {
        let deadline = tokio::time::Instant::now() + timeout;
        self.send(json!({"kind":"call", "id":id, "command":{"name":name, "args":args}}))
            .await;
        loop {
            let response = self.next_before(deadline).await;
            if response["kind"] == "response" {
                assert_eq!(response["id"], id);
                if !response["error"].is_null() {
                    return Err(serde_json::from_value(response["error"].clone())
                        .expect("typed bridge error"));
                }
                return Ok(response["result"].clone());
            }
        }
    }

    pub async fn snapshot(&mut self, id: u32) -> Value {
        self.call(id, "desktop_client_snapshot", json!({})).await
    }

    pub async fn wait_for_output_eof(&mut self) {
        tokio::time::timeout(Duration::from_secs(10), async {
            while let Some(frame) = self.output.next().await {
                frame.expect("complete native frame before EOF");
            }
        })
        .await
        .expect("native attachment output EOF deadline");
    }

    pub async fn wait_for_exit(&mut self) -> std::process::ExitStatus {
        tokio::time::timeout(Duration::from_secs(10), self.child.wait())
            .await
            .expect("native attachment process exit deadline")
            .unwrap()
    }

    pub async fn close(mut self) {
        <tokio_util::codec::FramedWrite<
            tokio::process::ChildStdin,
            tokio_util::codec::LengthDelimitedCodec,
        > as futures_util::SinkExt<bytes::Bytes>>::close(self.input.as_mut().unwrap())
        .await
        .unwrap();
        drop(self.input.take());
        self.wait_for_output_eof().await;
        let status = self.wait_for_exit().await;
        assert!(status.success());
    }
}

#[cfg_attr(not(feature = "runtime-e2e"), allow(dead_code))]
pub async fn wait_for_file(path: &Path) -> Result<()> {
    use notify::{EventKind, RecursiveMode, Watcher as _};
    let parent = path
        .parent()
        .context("watched file must have a parent directory")?;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        if let Ok(event) = event {
            if !matches!(event.kind, EventKind::Access(_)) {
                let _ = tx.send(());
            }
        }
    })?;
    watcher.watch(parent, RecursiveMode::NonRecursive)?;
    while !path.is_file() {
        rx.recv()
            .await
            .context("file watcher closed unexpectedly")?;
    }
    Ok(())
}

/// Cross-process IPC readiness (`local::connect`) has no universal OS
/// notification seam: Unix long paths create `/tmp/gents-client-<uid>/` on
/// bind and Windows uses named pipes, so callers share this single wait helper.
pub async fn wait_for_listener(
    paths: &DesktopPaths,
    mut check_alive: impl FnMut() -> Result<()>,
) -> Result<()> {
    loop {
        if gents_desktop_bridge::host::local::connect(paths)
            .await
            .is_ok()
        {
            return Ok(());
        }
        check_alive()?;
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

const FIXTURE_LOGS: [&str; 7] = [
    "init.stdout",
    "init.stderr",
    "runtime.log",
    "runtime.err",
    "client-host.log",
    "client-host-restart.log",
    "editor.log",
];

pub fn fixture_logs(root: &Path, extra: &[&str]) -> String {
    let mut seen = rapidhash::RapidHashSet::default();
    FIXTURE_LOGS
        .iter()
        .copied()
        .chain(extra.iter().copied())
        .filter(|name| seen.insert(*name))
        .map(|name| match std::fs::read_to_string(root.join(name)) {
            Ok(contents) if contents.is_empty() => format!("{name}: <empty>"),
            Ok(contents) => format!("{name}:\n{contents}"),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                format!("{name}: <absent>")
            }
            Err(error) => format!("{name}: <unreadable: {error}>"),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub async fn retain_journal_input(core: &gents_desktop_bridge::client_runtime::ClientRuntime) {
    gents_store::client_journal::outbox::reserve(
        &core.node_arc(),
        core.node_identity().did(),
        &gents_protocol::authored_submission::AuthoredSubmission::Chat(Box::new(
            gents_protocol::operations::request::MessageSendInput {
                node_did: "did:key:retained-runtime".into(),
                request_id: Some("retained-request".into()),
                session_id: Some("retained-session".into()),
                content: "Retain this authored input".into(),
                ..Default::default()
            },
        )),
    )
    .await
    .unwrap();
}

pub async fn assert_retained_journal_input(
    core: &gents_desktop_bridge::client_runtime::ClientRuntime,
) {
    let rows = gents_store::client_journal::outbox::pending(
        &core.node_arc(),
        core.node_identity().did(),
        "did:key:retained-runtime",
    )
    .await
    .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].submission_id, "retained-request");
    let gents_protocol::authored_submission::AuthoredSubmission::Chat(input) =
        rows[0].authored().unwrap()
    else {
        panic!("retained submission changed kind");
    };
    assert_eq!(input.session_id.as_deref(), Some("retained-session"));
    assert_eq!(input.content, "Retain this authored input");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixture_logs_separate_absent_empty_and_captured_sections() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(
            root.path().join("init.stdout"),
            br#"{"status":"initialized"}"#,
        )
        .unwrap();
        std::fs::write(root.path().join("init.stderr"), b"").unwrap();
        std::fs::write(root.path().join("runtime-replacement.err"), b"replaced").unwrap();
        let report = fixture_logs(
            root.path(),
            &[
                "runtime-replacement.err",
                "editor.log",
                "runtime-replacement.err",
            ],
        );
        assert!(
            report.contains("init.stdout:\n{\"status\":\"initialized\"}"),
            "{report}"
        );
        assert!(report.contains("init.stderr: <empty>"), "{report}");
        assert!(report.contains("runtime.log: <absent>"), "{report}");
        assert!(
            report.contains("runtime-replacement.err:\nreplaced"),
            "{report}"
        );
        assert_eq!(report.matches("editor.log:").count(), 1, "{report}");
        assert_eq!(
            report.matches("runtime-replacement.err:").count(),
            1,
            "{report}"
        );
    }
}
