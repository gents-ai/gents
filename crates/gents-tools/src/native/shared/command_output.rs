use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde::Serialize;

use super::{CommandExecutionMode, CommandNetworkMode};
use gents_loop::live_output::{CapturedShown, COMMAND_OUTPUT_META_PREFIX as OUTPUT_META_PREFIX};
use gents_loop::truncation::{truncate, TruncationLimits, TruncationMode};

#[derive(Serialize)]
pub(super) struct CommandOutput {
    pub(super) stdout: String,
    pub(super) stderr: String,
    #[serde(flatten)]
    pub(super) metadata: CommandMetadata,
}

#[derive(Serialize)]
pub(super) struct CommandMetadata {
    pub(super) ok: bool,
    pub(super) status: &'static str,
    pub(super) command: String,
    pub(super) argv: Vec<String>,
    pub(super) cwd: String,
    pub(super) exit_code: Option<i32>,
    pub(super) timed_out: bool,
    pub(super) duration_ms: u64,
    pub(super) timeout_ms: u64,
    pub(super) execution_mode: CommandExecutionMode,
    pub(super) network_mode: CommandNetworkMode,
    pub(super) sandbox: &'static str,
    pub(super) stdout_capture_incomplete: bool,
    pub(super) stderr_capture_incomplete: bool,
    pub(super) stdout_truncation: StreamTruncationMetadata,
    pub(super) stderr_truncation: StreamTruncationMetadata,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) hint: Option<String>,
}

pub(super) fn foreground_timeout_hint(duration_ms: u64) -> String {
    format!(
        "timed out after {:.1}s; stdout and stderr below were captured before it was stopped. For file discovery or search narrow the path/pattern (or use {} or {} when available); for long-running work use {} (argv: [\"spawn\", ...]) and read its output.",
        duration_ms as f64 / 1000.0,
        gents_protocol::tool_names::GLOB_TOOL_NAME,
        gents_protocol::tool_names::GREP_TOOL_NAME,
        gents_protocol::tool_names::PROCESS_TOOL_NAME,
    )
}

#[derive(Clone, Copy, Serialize)]
pub(super) struct StreamTruncationMetadata {
    returned_bytes: usize,
    total_bytes: usize,
    max_bytes: usize,
    truncated: bool,
}

pub(crate) struct TruncatedStream {
    pub(crate) content: String,
    pub(crate) shown: CapturedShown,
    pub(super) metadata: StreamTruncationMetadata,
}

pub(crate) fn truncate_stream(text: &str, max_bytes: usize) -> TruncatedStream {
    let limits = TruncationLimits {
        max_bytes,
        max_lines: usize::MAX,
    };
    let result = truncate(text, TruncationMode::HeadTail, &limits);
    let shown = if result.truncated {
        CapturedShown::HeadTail {
            head_end: result.head_end,
            tail_start: result.tail_start,
        }
    } else {
        CapturedShown::Single(0..result.returned_bytes)
    };
    TruncatedStream {
        content: result.text,
        shown,
        metadata: StreamTruncationMetadata {
            returned_bytes: result.returned_bytes,
            total_bytes: result.original_bytes,
            max_bytes,
            truncated: result.truncated,
        },
    }
}

pub(crate) fn stopped_stream(text: &str, max_bytes: usize) -> TruncatedStream {
    let tail = gents_session::session::output_render::terminal_output_tail(text, max_bytes);
    let start = text.len() - tail.len();
    let content = if start == 0 {
        text.to_owned()
    } else {
        format!(
            "{}{tail}",
            gents_loop::truncation::tail_bytes_notice(tail.len(), text.len())
        )
    };
    TruncatedStream {
        content,
        shown: CapturedShown::Single(start..text.len()),
        metadata: StreamTruncationMetadata {
            returned_bytes: tail.len(),
            total_bytes: text.len(),
            max_bytes,
            truncated: start > 0,
        },
    }
}

pub(crate) fn captured_channel<'a>(
    raw: &'a str,
    stream: &'a TruncatedStream,
) -> gents_loop::live_output::CapturedChannel<'a> {
    gents_loop::live_output::CapturedChannel {
        raw,
        rendered: &stream.content,
        shown: stream.shown.clone(),
    }
}

#[derive(Serialize)]
struct CompactCommandMetadata<'a> {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cwd: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    exit_code: Option<i32>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    timed_out: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    stdout_capture_incomplete: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    stderr_capture_incomplete: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    stdout_truncation: Option<StreamTruncationMetadata>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stderr_truncation: Option<StreamTruncationMetadata>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hint: Option<&'a str>,
}

impl<'a> CompactCommandMetadata<'a> {
    fn from_output(output: &'a CommandOutput) -> Self {
        let meta = &output.metadata;
        let ambiguous_stream_boundary =
            output.stdout.contains("\nstderr:\n") || output.stdout.ends_with("\nstderr:");
        Self {
            ok: meta.ok,
            status: (!meta.ok).then_some(meta.status),
            cwd: (meta.cwd != ".").then_some(meta.cwd.as_str()),
            exit_code: meta.exit_code,
            timed_out: meta.timed_out,
            stdout_capture_incomplete: meta.stdout_capture_incomplete,
            stderr_capture_incomplete: meta.stderr_capture_incomplete,
            // Retain both stream lengths whenever stdout embeds or ends with a
            // stderr marker so stream parsers can split from either end even if
            // stdout itself was truncated.
            stdout_truncation: (meta.stdout_truncation.truncated || ambiguous_stream_boundary)
                .then_some(meta.stdout_truncation),
            stderr_truncation: (meta.stderr_truncation.truncated || ambiguous_stream_boundary)
                .then_some(meta.stderr_truncation),
            hint: meta.hint.as_deref(),
        }
    }
}

pub(super) fn serialize_command_metadata(output: &CommandOutput, raw_json: bool) -> Result<String> {
    if raw_json {
        serde_json::to_string(&output.metadata).context("serializing command metadata")
    } else {
        serde_json::to_string(&CompactCommandMetadata::from_output(output))
            .context("serializing compact command metadata")
    }
}

pub(super) fn render_command_output(output: &CommandOutput, raw_json: bool) -> Result<String> {
    if raw_json {
        return serde_json::to_string(output).context("serializing command output");
    }

    let mut out = String::from(OUTPUT_META_PREFIX);
    out.push_str(&serialize_command_metadata(output, false)?);
    out.push_str("\nstdout:\n");
    out.push_str(if output.stdout.is_empty() {
        "(empty)"
    } else {
        &output.stdout
    });
    out.push_str("\nstderr:\n");
    out.push_str(if output.stderr.is_empty() {
        "(empty)"
    } else {
        &output.stderr
    });
    Ok(out)
}

pub(super) fn elapsed_ms(started: Instant) -> u64 {
    let millis = started.elapsed().as_millis();
    millis.min(u128::from(u64::MAX)) as u64
}

pub(super) fn millis(duration: Duration) -> u64 {
    let millis = duration.as_millis();
    millis.min(u128::from(u64::MAX)) as u64
}

pub(crate) use gents_session::command_policy::shell_join;
