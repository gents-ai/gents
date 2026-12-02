use gents_protocol::tool_names::{
    agent_verb_from_value, process_verb_from_value, AgentVerb, ProcessVerb, AGENT_TOOL_NAMES,
    PROCESS_TOOL_NAMES,
};
use serde_json::{Map, Value};

use super::super::types::{ToolCallView, ToolDiffLineKind, ToolDiffLineView, ToolPresentationView};

const COMMAND_TOOLS: &[&str] = &["bash", "gents_exec", "exec_command"];
const FILE_READ_TOOLS: &[&str] = &["read", "grep", "glob", "list_files"];
const FILE_EDIT_TOOLS: &[&str] = &["write", "edit"];

pub(super) fn project_tool_presentation(tool: &ToolCallView) -> ToolPresentationView {
    let name = normalized_tool_name(tool.tool_name.as_deref().unwrap_or("tool"));
    if COMMAND_TOOLS.contains(&name) {
        return project_command(tool);
    }
    if FILE_READ_TOOLS.contains(&name) {
        return project_file_read(tool, name);
    }
    if FILE_EDIT_TOOLS.contains(&name) {
        return project_file_edit(tool, name);
    }
    if AGENT_TOOL_NAMES.contains(&name) {
        return project_agent(tool);
    }
    if PROCESS_TOOL_NAMES.contains(&name) {
        return project_process(tool);
    }
    if name == "call_tool" {
        return project_mcp(tool);
    }
    project_generic(tool)
}

fn normalized_tool_name(name: &str) -> &str {
    name.trim()
        .rsplit_once('.')
        .map(|(_, tail)| tail)
        .unwrap_or(name.trim())
}

fn json_object(value: Option<&str>) -> Option<Map<String, Value>> {
    serde_json::from_str::<Value>(value?)
        .ok()?
        .as_object()
        .cloned()
}

fn string_field(map: Option<&Map<String, Value>>, key: &str) -> Option<String> {
    map?.get(key)?.as_str().map(str::to_string)
}

fn i64_field(map: Option<&Map<String, Value>>, key: &str) -> Option<i64> {
    map?.get(key)?.as_i64()
}

fn bool_field(map: Option<&Map<String, Value>>, key: &str) -> Option<bool> {
    map?.get(key)?.as_bool()
}

fn json_field(map: Option<&Map<String, Value>>, key: &str) -> Option<String> {
    let value = map?.get(key)?;
    match value {
        Value::Null => None,
        Value::String(value) => Some(value.clone()),
        _ => serde_json::to_string_pretty(value).ok(),
    }
}

fn clean_text(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn split_envelope<'a>(value: &'a str, prefix: &str) -> (Option<Map<String, Value>>, &'a str) {
    let Some(head) = value.strip_prefix(prefix) else {
        return (None, value);
    };
    let Some(newline) = head.find('\n') else {
        return (json_object(Some(head)), "");
    };
    (json_object(Some(&head[..newline])), &head[newline + 1..])
}

fn bare_result_object(value: &str) -> Option<Map<String, Value>> {
    let map = json_object(Some(value))?;
    (map.get("status").is_some() || map.get("ok").is_some()).then_some(map)
}

#[derive(Default)]
struct Streams {
    stdout: String,
    stderr: String,
}

fn split_command_streams(body: &str, meta: Option<&Map<String, Value>>) -> Streams {
    let streams = gents_tools::rendering::command_streams(body, meta);
    Streams {
        stdout: normalize_stream(streams.stdout),
        stderr: normalize_stream(streams.stderr),
    }
}

fn normalize_stream(value: &str) -> String {
    let stripped = gents_desktop_core::ansi::strip_ansi(value)
        .trim_end()
        .to_string();
    if stripped == "(empty)" {
        String::new()
    } else {
        stripped
    }
}

fn project_command(tool: &ToolCallView) -> ToolPresentationView {
    let args = json_object(tool.args.as_deref());
    let raw_result = tool.result.as_deref().unwrap_or_default();
    let (envelope_meta, body) = split_envelope(raw_result, "gents_exec: ");
    let meta = envelope_meta.or_else(|| bare_result_object(raw_result));
    let streams = if raw_result.starts_with("gents_exec: ") {
        split_command_streams(body, meta.as_ref())
    } else if meta.is_some() {
        Streams {
            stdout: normalize_stream(&string_field(meta.as_ref(), "stdout").unwrap_or_default()),
            stderr: normalize_stream(&string_field(meta.as_ref(), "stderr").unwrap_or_default()),
        }
    } else {
        Streams::default()
    };
    let status = string_field(meta.as_ref(), "status");
    let exit_code = i64_field(meta.as_ref(), "exit_code");
    let timed_out = bool_field(meta.as_ref(), "timed_out") == Some(true)
        || status.as_deref() == Some("timeout");
    let failed = tool_status_is_error(tool)
        || bool_field(meta.as_ref(), "ok") == Some(false)
        || timed_out
        || status.as_deref() == Some("exit_nonzero")
        || exit_code.is_some_and(|code| code != 0);
    let parsed_output = raw_result.is_empty() || meta.is_some();
    ToolPresentationView::Command {
        command: string_field(meta.as_ref(), "command")
            .or_else(|| string_field(args.as_ref(), "command"))
            .unwrap_or_else(|| {
                tool.tool_name
                    .clone()
                    .unwrap_or_else(|| "command".to_string())
            }),
        exit_code,
        timed_out,
        failed,
        duration_ms: i64_field(meta.as_ref(), "duration_ms"),
        cwd: string_field(meta.as_ref(), "cwd").or_else(|| string_field(args.as_ref(), "cwd")),
        execution_mode: string_field(meta.as_ref(), "execution_mode"),
        network_mode: string_field(meta.as_ref(), "network_mode"),
        stdout: streams.stdout,
        stderr: streams.stderr,
        fallback_output: (!parsed_output).then(|| raw_result.to_string()),
    }
}

fn project_file_read(tool: &ToolCallView, operation: &str) -> ToolPresentationView {
    let args = json_object(tool.args.as_deref());
    let raw_result = tool.result.as_deref().unwrap_or_default();
    let (meta, body) = split_envelope(raw_result, "gents_fs: ");
    ToolPresentationView::FileRead {
        operation: operation.to_string(),
        target: string_field(meta.as_ref(), "path")
            .or_else(|| string_field(args.as_ref(), "path"))
            .or_else(|| string_field(args.as_ref(), "pattern")),
        returned_count: i64_field(meta.as_ref(), "returned_count"),
        total_count: i64_field(meta.as_ref(), "total_count"),
        truncated: bool_field(meta.as_ref(), "truncated") == Some(true),
        body: meta
            .as_ref()
            .map(|_| body.trim_end().to_string())
            .unwrap_or_default(),
        fallback_output: (meta.is_none())
            .then(|| raw_result.to_string())
            .filter(|v| !v.is_empty()),
    }
}

fn diff_line(kind: ToolDiffLineKind, text: &str) -> ToolDiffLineView {
    ToolDiffLineView {
        kind,
        text: text.trim_end_matches('\r').to_string(),
        line_number: None,
        hunk_start: None,
    }
}

fn text_lines(value: &str) -> Vec<&str> {
    let value = value.trim_end_matches(['\r', '\n']);
    if value.is_empty() {
        return Vec::new();
    }
    value.split('\n').collect()
}

fn applied_diff(body: &str) -> Vec<ToolDiffLineView> {
    let mut hunk_start = false;
    let mut lines: Vec<ToolDiffLineView> = body
        .lines()
        .filter_map(|line| {
            if line.starts_with("@@ line ") {
                hunk_start = true;
                return None;
            }
            let kind = match line.as_bytes().first()? {
                b'+' => ToolDiffLineKind::Added,
                b'-' => ToolDiffLineKind::Removed,
                b' ' => ToolDiffLineKind::Context,
                _ => return None,
            };
            let (number, text) = line[1..].split_once(" |")?;
            let number = number.trim_start();
            if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let mut line = diff_line(kind, text.strip_prefix(' ').unwrap_or(text));
            line.line_number = number.parse().ok();
            line.hunk_start = std::mem::take(&mut hunk_start).then_some(true);
            Some(line)
        })
        .collect();
    while lines
        .last()
        .is_some_and(|line| line.kind == ToolDiffLineKind::Context && line.text.is_empty())
    {
        lines.pop();
    }
    lines
}

fn requested_diff(old: &str, new: &str) -> Vec<ToolDiffLineView> {
    let old = text_lines(old);
    let new = text_lines(new);
    let prefix = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let lines = |kind, lines: &[&str]| {
        lines
            .iter()
            .map(|line| diff_line(kind, line))
            .collect::<Vec<_>>()
    };
    let mut diff = [
        lines(ToolDiffLineKind::Context, &old[..prefix]),
        lines(ToolDiffLineKind::Removed, &old[prefix..old.len() - suffix]),
        lines(ToolDiffLineKind::Added, &new[prefix..new.len() - suffix]),
        lines(ToolDiffLineKind::Context, &old[old.len() - suffix..]),
    ]
    .concat();
    if let Some(first) = diff.first_mut() {
        first.hunk_start = Some(true);
    }
    diff
}

fn project_file_edit(tool: &ToolCallView, operation: &str) -> ToolPresentationView {
    let args = json_object(tool.args.as_deref());
    let raw_result = tool.result.as_deref().unwrap_or_default();
    let (envelope_meta, body) = split_envelope(raw_result, "gents_fs: ");
    let applied_body = envelope_meta.as_ref().map(|_| body.to_string());
    let meta = envelope_meta.or_else(|| bare_result_object(raw_result));
    let applied = applied_body
        .or_else(|| string_field(meta.as_ref(), "diff"))
        .map(|body| applied_diff(&body))
        .unwrap_or_default();
    let diff = if operation == "write" {
        string_field(args.as_ref(), "content")
            .map(|content| {
                text_lines(&content)
                    .into_iter()
                    .map(|line| diff_line(ToolDiffLineKind::Added, line))
                    .collect()
            })
            .unwrap_or_default()
    } else if !applied.is_empty() {
        applied
    } else {
        args.as_ref()
            .and_then(|args| args.get("edits"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|edit| {
                let old = edit.get("old_text")?.as_str()?;
                let new = edit.get("new_text")?.as_str()?;
                Some(requested_diff(old, new))
            })
            .flatten()
            .collect()
    };
    ToolPresentationView::FileEdit {
        operation: operation.to_string(),
        path: string_field(args.as_ref(), "path").or_else(|| string_field(meta.as_ref(), "path")),
        applied: meta.as_ref().map(|meta| {
            bool_field(Some(meta), "ok") == Some(true)
                && string_field(Some(meta), "status").as_deref() == Some("success")
                && string_field(Some(meta), "tool").as_deref() == Some(operation)
                && bool_field(Some(meta), "dry_run") != Some(true)
                && matches!(tool.lifecycle_state.as_deref(), Some("completed"))
        }),
        reveal_path: string_field(meta.as_ref(), "resolved_path"),
        created: bool_field(meta.as_ref(), "created"),
        replacements_applied: i64_field(meta.as_ref(), "replacements_applied"),
        diff,
        fallback_output: (meta.is_none())
            .then(|| raw_result.to_string())
            .filter(|v| !v.is_empty()),
    }
}

fn argv_word(args: Option<&Map<String, Value>>, index: usize) -> Option<String> {
    args.and_then(|map| map.get("argv"))
        .and_then(Value::as_array)
        .and_then(|arr| arr.get(index))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn options_map(args: Option<&Map<String, Value>>) -> Option<&Map<String, Value>> {
    args.and_then(|map| map.get("options"))
        .and_then(Value::as_object)
}

fn project_agent(tool: &ToolCallView) -> ToolPresentationView {
    let args = json_object(tool.args.as_deref());
    let options = options_map(args.as_ref());
    let result = json_object(tool.result.as_deref());
    let verb = args
        .as_ref()
        .map(|map| agent_verb_from_value(&Value::Object(map.clone())))
        .unwrap_or(AgentVerb::Unknown);
    let positional = argv_word(args.as_ref(), 1);
    let session_id = match verb {
        AgentVerb::Message
        | AgentVerb::Read
        | AgentVerb::Interrupt
        | AgentVerb::Stop
        | AgentVerb::Resume => positional
            .clone()
            .or_else(|| string_field(options, "session_id"))
            .or_else(|| string_field(result.as_ref(), "session_id")),
        _ => string_field(options, "session_id")
            .or_else(|| string_field(result.as_ref(), "session_id")),
    };
    let name = match verb {
        AgentVerb::New => positional.or_else(|| string_field(options, "agent")),
        _ => string_field(options, "agent"),
    };
    let description = match verb {
        AgentVerb::New => {
            string_field(options, "prompt").or_else(|| string_field(options, "message"))
        }
        _ => string_field(options, "message"),
    }
    .or_else(|| {
        options
            .and_then(|opts| opts.get("task"))
            .and_then(Value::as_object)
            .and_then(|task| task.get("task_id"))
            .and_then(Value::as_str)
            .map(|task_id| format!("task {task_id}"))
    });
    let action = match verb {
        AgentVerb::New => "start",
        AgentVerb::Message => "message",
        AgentVerb::Interrupt => "interrupt",
        AgentVerb::Stop => "stop",
        AgentVerb::Resume => "resume",
        AgentVerb::List => "list",
        AgentVerb::Sessions => "sessions",
        AgentVerb::Read => "read",
        AgentVerb::Help => "help",
        AgentVerb::Unknown => "agent",
    };
    ToolPresentationView::Agent {
        action: action.to_string(),
        name,
        session_id,
        description,
        output: clean_text(tool.result.as_deref()),
    }
}

fn project_process(tool: &ToolCallView) -> ToolPresentationView {
    let args = json_object(tool.args.as_deref());
    let options = options_map(args.as_ref());
    let result = json_object(tool.result.as_deref());
    let verb = args
        .as_ref()
        .map(|map| process_verb_from_value(&Value::Object(map.clone())))
        .unwrap_or(ProcessVerb::Unknown);
    let positional = argv_word(args.as_ref(), 1);
    let target = match verb {
        ProcessVerb::Spawn => positional
            .or_else(|| string_field(options, "tool"))
            .or_else(|| string_field(result.as_ref(), "tool_call_id")),
        ProcessVerb::Wait | ProcessVerb::Read | ProcessVerb::Cancel => positional
            .or_else(|| string_field(options, "handle"))
            .or_else(|| string_field(result.as_ref(), "tool_call_id")),
        _ => string_field(result.as_ref(), "tool_call_id"),
    };
    let description = json_field(options, "arguments").or_else(|| string_field(options, "reason"));
    let action = match verb {
        ProcessVerb::Spawn => "spawn",
        ProcessVerb::Wait => "wait",
        ProcessVerb::Read => "read",
        ProcessVerb::List => "list",
        ProcessVerb::Cancel => "cancel",
        ProcessVerb::Help => "help",
        ProcessVerb::Unknown => "process",
    };
    ToolPresentationView::Process {
        action: action.to_string(),
        target,
        description,
        output: clean_text(tool.result.as_deref()),
    }
}

fn project_mcp(tool: &ToolCallView) -> ToolPresentationView {
    let args = json_object(tool.args.as_deref());
    ToolPresentationView::Mcp {
        service_id: string_field(args.as_ref(), "service_id"),
        selected_tool_name: string_field(args.as_ref(), "tool_name"),
        arguments: json_field(args.as_ref(), "arguments"),
        output: clean_text(tool.result.as_deref()),
    }
}

fn project_generic(tool: &ToolCallView) -> ToolPresentationView {
    let args = json_object(tool.args.as_deref());
    let summary = [
        "path",
        "file_path",
        "directory",
        "cwd",
        "pattern",
        "query",
        "command",
    ]
    .into_iter()
    .find_map(|key| string_field(args.as_ref(), key));
    ToolPresentationView::Generic {
        summary,
        input: clean_text(tool.args.as_deref()),
        output: clean_text(tool.result.as_deref()),
    }
}

fn tool_status_is_error(tool: &ToolCallView) -> bool {
    matches!(
        tool.lifecycle_state
            .as_deref()
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str(),
        "failed" | "error" | "cancelled" | "timedout"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(name: &str, args: &str, result: &str, state: &str) -> ToolCallView {
        ToolCallView {
            node_did: None,
            request_turn: None,
            background_available: None,
            tool_call_doc_id: None,
            tool_call_key: "tool-1".into(),
            request_id: Some("request-1".into()),
            message_sequence: Some(2),
            tool_name: Some(name.into()),
            tool_call_id: Some("tool-1".into()),
            args: Some(args.into()),
            partial_output_tail: None,
            result: Some(result.into()),
            reconstruction: crate::types::MessageReconstructionView {
                state: crate::types::ReconstructionState::Ready,
                error: None,
                denied_dependency_doc_id: None,
            },
            status: Some(state.into()),
            lifecycle_state: Some(state.into()),
            await_mode: None,
            started_at: None,
            deadline_at: None,
            completed_at: None,
            denial: None,
            cancel_cause: None,
            job_progress: None,
            job_handle: None,
            job_state: None,
            job_origin: None,
            job_outcome: None,
            job_next_calls: Vec::new(),
        }
    }

    #[test]
    fn file_reveal_uses_resolved_result_path_without_changing_display_path() {
        for result in [
            r#"gents_fs: {"ok":true,"status":"success","tool":"write","path":"file.txt","resolved_path":"/root/work/file.txt","returned_count":0,"total_count":0,"truncated":false,"bytes_written":4,"created":true,"content_hash":"hash"}
write: wrote 4 bytes to file.txt"#,
            r#"{"ok":true,"status":"success","tool":"write","path":"file.txt","resolved_path":"/root/work/file.txt","returned_count":0,"total_count":0,"truncated":false,"bytes_written":4,"created":true,"content_hash":"hash"}"#,
        ] {
            let projected = project_file_edit(
                &tool(
                    "write",
                    r#"{"path":"file.txt","resolved_path":"/wrong"}"#,
                    result,
                    "completed",
                ),
                "write",
            );
            let ToolPresentationView::FileEdit {
                path, reveal_path, ..
            } = projected
            else {
                panic!("expected file edit");
            };
            assert_eq!(path.as_deref(), Some("file.txt"));
            assert_eq!(
                reveal_path.as_deref(),
                Some("/root/work/file.txt"),
                "native file result: {result}"
            );
        }
    }

    #[test]
    fn file_reveal_does_not_infer_a_resolved_path_from_arguments() {
        let projected = project_file_edit(
            &tool(
                "write",
                r#"{"path":"file.txt","resolved_path":"/wrong"}"#,
                "write failed",
                "failed",
            ),
            "write",
        );
        let ToolPresentationView::FileEdit { reveal_path, .. } = projected else {
            panic!("expected file edit");
        };
        assert_eq!(reveal_path, None);
    }

    #[test]
    fn file_edit_observation_requires_a_completed_native_mutation() {
        for (state, result, expected) in [
            (
                "completed",
                r#"{"ok":true,"status":"success","tool":"edit","dry_run":false}"#,
                Some(true),
            ),
            (
                "completed",
                r#"{"ok":true,"status":"success","tool":"edit","dry_run":true}"#,
                Some(false),
            ),
            (
                "completed",
                r#"{"ok":false,"status":"failed","tool":"edit"}"#,
                Some(false),
            ),
            (
                "completed",
                r#"{"ok":true,"status":"success","tool":"read"}"#,
                Some(false),
            ),
            (
                "failed",
                r#"{"ok":true,"status":"success","tool":"edit"}"#,
                Some(false),
            ),
            (
                "running",
                r#"{"ok":true,"status":"success","tool":"edit"}"#,
                Some(false),
            ),
            ("completed", "edited file.txt", None),
        ] {
            let ToolPresentationView::FileEdit { applied, .. } = project_file_edit(
                &tool(
                    "edit",
                    r#"{"path":"file.txt","edits":[{"old_text":"old","new_text":"new"}]}"#,
                    result,
                    state,
                ),
                "edit",
            ) else {
                panic!("expected file edit");
            };
            assert_eq!(applied, expected, "{state}: {result}");
        }
    }

    #[test]
    fn applied_diff_retains_reported_numbers_without_numbering_requested_text() {
        let lines = applied_diff("@@ line 41\n    41 | before\n-   42 | old\n+   42 | new\n+   43 | extra\n    43 | after");
        assert_eq!(
            lines
                .iter()
                .map(|line| line.line_number)
                .collect::<Vec<_>>(),
            vec![Some(41), Some(42), Some(42), Some(43), Some(43)]
        );
        assert_eq!(lines[1].kind, ToolDiffLineKind::Removed);
        assert_eq!(lines[2].text, "new");
        assert!(requested_diff("old", "new")
            .iter()
            .all(|line| line.line_number.is_none()));
    }

    #[test]
    fn file_edit_preview_retains_every_requested_and_applied_hunk() {
        let args = r#"{"path":"file.txt","edits":[{"old_text":"old","new_text":"new"},{"old_text":"late","new_text":"later"}]}"#;
        let result = r#"{"ok":true,"status":"success","tool":"edit","diff":"@@ line 1 1\n-    1 | old\n+    1 | new\n@@ line 10 12\n-   10 | late\n+   12 | later\n"}"#;
        for (state, output, line_number) in [("running", "", None), ("completed", result, Some(12))]
        {
            let ToolPresentationView::FileEdit { diff, .. } =
                project_file_edit(&tool("edit", args, output, state), "edit")
            else {
                panic!("expected file edit");
            };
            assert_eq!(diff.len(), 4);
            assert_eq!(diff[0].text, "old");
            assert_eq!(diff[3].text, "later");
            assert_eq!(diff[3].line_number, line_number);
            assert_eq!(
                diff.iter().map(|line| line.hunk_start).collect::<Vec<_>>(),
                [Some(true), None, Some(true), None],
            );
        }
    }

    #[test]
    fn command_projection_is_stable_across_terminal_states() {
        let projected = project_tool_presentation(&tool(
            "bash",
            r#"{"command":"cargo test"}"#,
            "gents_exec: {\"ok\":false,\"status\":\"exit_nonzero\",\"command\":\"cargo test\",\"exit_code\":1}\nstdout:\nran tests\nstderr:\nfailed",
            "failed",
        ));
        assert!(matches!(
            projected,
            ToolPresentationView::Command {
                failed: true,
                exit_code: Some(1),
                ref stdout,
                ref stderr,
                ..
            } if stdout == "ran tests" && stderr == "failed"
        ));
    }
}
