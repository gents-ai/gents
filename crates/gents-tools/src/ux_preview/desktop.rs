//! The installed desktop renders in an isolated instance of its own system
//! webview. The inherited pipes carry no principal, only preview door messages.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{ensure, Context, Result};
use gents_store::local::preview::{Renderer, MAX_DIMENSION, MAX_REPLY_BYTES, MAX_REQUEST_BYTES};
use nuclei::io::{AsyncReadExt, AsyncWriteExt};
use nuclei::process::Command;
use serde::Deserialize;
use serde_json::Value;

use super::{Audit, Capture, ConsoleEntry, Door, PageStatus, ThemeReport, Viewport};

pub(super) fn renderer(home: &Path) -> Option<PathBuf> {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return None;
    }
    #[cfg(target_os = "linux")]
    if !["DISPLAY", "WAYLAND_DISPLAY"]
        .iter()
        .any(|key| std::env::var_os(key).is_some_and(|value| !value.is_empty()))
    {
        return None;
    }
    Renderer::paired(home, &std::env::current_exe().ok()?)?.attached()
}

#[derive(Deserialize)]
struct Message {
    verb: String,
    body: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Finished {
    status: PageStatus,
    audit: Option<Audit>,
    audit_error: Option<String>,
    console: Vec<ConsoleEntry>,
}

pub(super) async fn render(
    desktop: &Path,
    viewport: Viewport,
    theme: &str,
    door: &Door,
) -> Result<ThemeReport> {
    ensure!(
        (1..=MAX_DIMENSION).contains(&viewport.width)
            && (1..=MAX_DIMENSION).contains(&viewport.height),
        "desktop preview requires dimensions between 1 and {MAX_DIMENSION}"
    );
    let mut child = Command::new(desktop)
        .args([
            "__ux-preview",
            theme,
            &viewport.width.to_string(),
            &viewport.height.to_string(),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .context("starting the desktop preview renderer")?;
    let mut input = child.stdin.take().context("desktop preview input")?;
    let mut output = child.stdout.take().context("desktop preview output")?;
    let finished: Finished = loop {
        let mut prefix = [0; 4];
        output
            .read_exact(&mut prefix)
            .await
            .context("desktop closed before returning a report")?;
        let len = u32::from_be_bytes(prefix) as usize;
        ensure!(
            len <= MAX_REQUEST_BYTES,
            "oversized desktop preview message"
        );
        let mut bytes = vec![0; len];
        output.read_exact(&mut bytes).await?;
        let Message { verb, body } = serde_json::from_slice(&bytes)?;
        if verb == "finished" {
            break serde_json::from_value(body).context("reading the desktop preview report")?;
        }
        let mut reply = serde_json::to_vec(&door.answer(&verb, &body.to_string()).await)?;
        if reply.len() > MAX_REPLY_BYTES {
            reply = br#"{"error":"desktop preview reply too large"}"#.to_vec();
        }
        let size = u32::try_from(reply.len())?;
        input.write_all(&size.to_be_bytes()).await?;
        input.write_all(&reply).await?;
        input.flush().await?;
    };
    drop(input);
    ensure!(
        child.wait().await?.success(),
        "desktop preview renderer failed"
    );
    let mut capture = Capture::default();
    for entry in finished.console {
        capture.console(&entry.level, entry.text);
    }
    Ok(door.theme_report(
        theme,
        None,
        finished.status,
        finished.audit,
        finished.audit_error,
        capture,
    ))
}
