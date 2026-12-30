use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{BufRead as _, BufReader};
use std::path::Path;

use gents_protocol::output::MessageRole;
use rapidhash::RapidHashMap;
use serde_json::Value;

use super::{
    cursor_prefix_len, cursor_stat_unchanged, derive_title, is_symlink, mtime_to_rfc3339,
    normalize_rfc3339, parallel_map, push_mcp_server_json, push_turn, push_workspace_root,
    read_config_text, record_secret_skip, repo_name_from_path, resolve_bounded_file,
    sanitize_tool_arg, stat_safe_file, stream_safe_lines, truncate_chars, SafeFileStat,
    MAX_TOOL_OUTPUT_SNIPPET_CHARS,
};
use crate::external_import::filter::{classify_session_path, is_secret_path};
use crate::external_import::types::{
    DiscoveredBundle, DiscoveredSession, ExternalSource, ImportOptions, ImportRoots, SkippedItem,
};
use crate::external_import::usage::AgyUsageAccumulator;
use crate::external_import::watermark::StoredCursor;

const DISPLAY_PREFIX_CHARS: usize = 120;

pub(crate) struct AgyWorkspaceIndex {
    by_conversation_id: RapidHashMap<String, String>,
    by_display_prefix: RapidHashMap<String, String>,
    trusted_workspaces: Vec<String>,
}

impl AgyWorkspaceIndex {
    fn resolve(
        &self,
        native_id: &str,
        first_user: Option<&str>,
        files_touched: &BTreeSet<String>,
    ) -> Option<String> {
        if let Some(ws) = self.by_conversation_id.get(native_id) {
            return Some(ws.clone());
        }
        if let Some(user_text) = first_user {
            let prefix = display_prefix_key(user_text);
            if !prefix.is_empty() {
                if let Some(ws) = self.by_display_prefix.get(&prefix) {
                    return Some(ws.clone());
                }
            }
        }
        for workspace in &self.trusted_workspaces {
            let trimmed = workspace.trim_end_matches('/');
            if trimmed.is_empty() {
                continue;
            }
            if files_touched.iter().any(|file| {
                file == trimmed
                    || file
                        .strip_prefix(trimmed)
                        .is_some_and(|rest| rest.starts_with('/'))
            }) {
                return Some(trimmed.to_owned());
            }
        }
        None
    }
}

pub(crate) struct AgyAdapter;

impl super::ExternalSourceAdapter for AgyAdapter {
    fn source(&self) -> ExternalSource {
        ExternalSource::Agy
    }

    fn display_name(&self) -> &'static str {
        "Antigravity CLI"
    }

    fn default_relative_root(&self) -> &'static str {
        ".gemini/antigravity-cli"
    }

    fn discover(&self, ctx: &super::DiscoveryContext<'_>, bundle: &mut DiscoveredBundle) {
        discover(
            ctx.roots,
            ctx.options,
            ctx.cursors,
            ctx.cursors_by_session,
            bundle,
        );
    }
}

pub(crate) fn discover(
    roots: &ImportRoots,
    options: &ImportOptions,
    cursors: &BTreeMap<String, StoredCursor>,
    cursors_by_session: &RapidHashMap<String, StoredCursor>,
    bundle: &mut DiscoveredBundle,
) {
    if options.include_env {
        discover_env(roots, bundle);
    }
    if options.include_history {
        if let Some(agy_dir) = roots.agy_dir.as_deref() {
            if agy_dir.is_dir() && !is_symlink(agy_dir) {
                let workspaces = load_workspace_index(agy_dir);
                discover_sessions(
                    agy_dir,
                    &workspaces,
                    options,
                    cursors,
                    cursors_by_session,
                    bundle,
                );
            }
        }
    }
}

fn discover_env(roots: &ImportRoots, bundle: &mut DiscoveredBundle) {
    if let Some(agy_dir) = roots.agy_dir.as_deref() {
        let settings_path = agy_dir.join("settings.json");
        if let Some(raw) = read_config_text(Some(agy_dir), &settings_path) {
            if let Ok(value) = serde_json::from_str::<Value>(&raw) {
                let source_path = settings_path.to_string_lossy().into_owned();
                if let Some(workspaces) = value.get("trustedWorkspaces").and_then(Value::as_array) {
                    for entry in workspaces {
                        if let Some(path) = entry.as_str() {
                            push_workspace_root(ExternalSource::Agy, &source_path, path, bundle);
                        }
                    }
                }
            }
        }
    }
    if let Some(config_dir) = roots.gemini_config_dir.as_deref() {
        let mcp_path = config_dir.join("mcp_config.json");
        if let Some(raw) = read_config_text(Some(config_dir), &mcp_path) {
            if let Ok(value) = serde_json::from_str::<Value>(&raw) {
                let source_path = mcp_path.to_string_lossy().into_owned();
                if let Some(servers) = value.get("mcpServers").and_then(Value::as_object) {
                    for (name, cfg) in servers {
                        push_mcp_server_json(ExternalSource::Agy, &source_path, name, cfg, bundle);
                    }
                }
            }
        }
    }
}

fn display_prefix_key(raw: &str) -> String {
    raw.trim().chars().take(DISPLAY_PREFIX_CHARS).collect()
}

fn load_workspace_index(agy_dir: &Path) -> AgyWorkspaceIndex {
    let mut by_conversation_id = RapidHashMap::default();
    let mut by_display_prefix = RapidHashMap::default();
    let history_path = agy_dir.join("history.jsonl");
    if let Some(raw) = read_config_text(Some(agy_dir), &history_path) {
        for line in raw.lines() {
            let Ok(value) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            let Some(workspace) = value
                .get("workspace")
                .and_then(Value::as_str)
                .filter(|ws| !ws.is_empty())
            else {
                continue;
            };
            if let Some(conv_id) = value
                .get("conversationId")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
            {
                by_conversation_id.insert(conv_id.to_owned(), workspace.to_owned());
            }
            if let Some(display) = value.get("display").and_then(Value::as_str) {
                let prefix = display_prefix_key(display);
                if !prefix.is_empty() {
                    by_display_prefix.insert(prefix, workspace.to_owned());
                }
            }
        }
    }

    let mut trusted_workspaces = Vec::new();
    let settings_path = agy_dir.join("settings.json");
    if let Some(raw) = read_config_text(Some(agy_dir), &settings_path) {
        if let Ok(value) = serde_json::from_str::<Value>(&raw) {
            if let Some(workspaces) = value.get("trustedWorkspaces").and_then(Value::as_array) {
                for entry in workspaces {
                    if let Some(path) = entry.as_str().filter(|p| !p.is_empty()) {
                        trusted_workspaces.push(path.to_owned());
                    }
                }
            }
        }
    }
    trusted_workspaces
        .sort_by(|left, right| right.len().cmp(&left.len()).then_with(|| left.cmp(right)));

    AgyWorkspaceIndex {
        by_conversation_id,
        by_display_prefix,
        trusted_workspaces,
    }
}

fn load_agy_annotation_title(agy_dir: &Path, native_id: &str) -> Option<String> {
    let path = agy_dir
        .join("annotations")
        .join(format!("{native_id}.pbtxt"));
    let raw = read_config_text(Some(agy_dir), &path)?;
    parse_pbtxt_title(&raw)
}

fn parse_pbtxt_title(raw: &str) -> Option<String> {
    let idx = raw.find("title:")?;
    let rest = raw[idx + "title:".len()..].trim_start();
    if !rest.starts_with('"') {
        return None;
    }
    let mut escaped = false;
    let mut end_idx = None;
    for (offset, ch) in rest.char_indices().skip(1) {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            end_idx = Some(offset);
            break;
        }
    }
    let end = end_idx?;
    let literal = &rest[..=end];
    serde_json::from_str::<String>(literal)
        .ok()
        .map(|title| title.trim().to_owned())
        .filter(|title| !title.is_empty())
}

fn extract_agy_sender(content: &str) -> Option<String> {
    let idx = content.find("sender=")?;
    let rest = &content[idx + "sender=".len()..];
    let token = rest
        .split(|ch: char| ch.is_whitespace() || matches!(ch, ']' | ',' | ';'))
        .next()?
        .trim();
    if token.is_empty() || token.contains('/') {
        return None;
    }
    Some(token.to_owned())
}

fn preflight_agy_skip(
    agy_dir: &Path,
    transcript_path: &Path,
    options: &ImportOptions,
) -> Option<&'static str> {
    if options.include_sidechains {
        return None;
    }
    let canonical = resolve_bounded_file(Some(agy_dir), transcript_path)?;
    let file = fs::File::open(canonical).ok()?;
    let mut reader = BufReader::new(file);
    let mut line = String::new();
    loop {
        line.clear();
        let read = reader.read_line(&mut line).ok()?;
        if read == 0 {
            return None;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let value: Value = serde_json::from_str(trimmed).ok()?;
        let step_type = value.get("type").and_then(Value::as_str).unwrap_or("");
        let source = value.get("source").and_then(Value::as_str).unwrap_or("");
        let content = value.get("content").and_then(Value::as_str).unwrap_or("");
        if step_type == "SYSTEM_MESSAGE"
            && source == "SYSTEM"
            && extract_agy_sender(content).is_some()
        {
            return Some("sidechain");
        }
        return None;
    }
}

fn discover_sessions(
    agy_dir: &Path,
    workspaces: &AgyWorkspaceIndex,
    options: &ImportOptions,
    cursors: &BTreeMap<String, StoredCursor>,
    cursors_by_session: &RapidHashMap<String, StoredCursor>,
    bundle: &mut DiscoveredBundle,
) {
    let brain_dir = agy_dir.join("brain");
    if is_symlink(&brain_dir) {
        return;
    }
    let Ok(entries) = fs::read_dir(&brain_dir) else {
        return;
    };
    let mut dirs: Vec<_> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir() && !is_symlink(path))
        .collect();
    dirs.sort();

    let mut to_parse = Vec::new();
    for conv_dir in dirs {
        let transcript_path = conv_dir.join(".system_generated/logs/transcript.jsonl");
        if !transcript_path.exists() {
            continue;
        }
        if is_symlink(&transcript_path) {
            bundle.skipped.push(SkippedItem {
                source: ExternalSource::Agy,
                kind: "session".to_owned(),
                path: transcript_path.to_string_lossy().into_owned(),
                reason: "symlink_denied".to_owned(),
            });
            continue;
        }
        let rel = transcript_path
            .strip_prefix(agy_dir)
            .unwrap_or(&transcript_path);
        if is_secret_path(rel) {
            record_secret_skip(ExternalSource::Agy, &transcript_path, bundle);
            continue;
        }
        let (mtime_ms, byte_len) = match stat_safe_file(Some(agy_dir), &transcript_path) {
            SafeFileStat::Ok { mtime_ms, byte_len } => (mtime_ms, byte_len),
            SafeFileStat::TooLarge => {
                bundle.skipped.push(SkippedItem {
                    source: ExternalSource::Agy,
                    kind: "session".to_owned(),
                    path: transcript_path.to_string_lossy().into_owned(),
                    reason: "file_too_large".to_owned(),
                });
                continue;
            }
            SafeFileStat::Unavailable => continue,
        };
        let cursor_key = format!("agy:{}", rel.to_string_lossy());
        if cursor_stat_unchanged(cursors, &cursor_key, mtime_ms, byte_len, options) {
            bundle.unchanged_cursors += 1;
            continue;
        }
        if let Some(skip_reason) = preflight_agy_skip(agy_dir, &transcript_path, options) {
            bundle.skipped.push(SkippedItem {
                source: ExternalSource::Agy,
                kind: "session".to_owned(),
                path: transcript_path.to_string_lossy().into_owned(),
                reason: skip_reason.to_owned(),
            });
            continue;
        }
        to_parse.push((conv_dir, transcript_path));
    }

    let include_tool_outputs = options.include_tool_outputs;
    let parsed = parallel_map(to_parse, |(conv_dir, transcript_path)| {
        parse_agy_session(
            agy_dir,
            &conv_dir,
            &transcript_path,
            workspaces,
            include_tool_outputs,
            cursors,
            cursors_by_session,
        )
    });
    bundle.sessions.extend(parsed);
}

pub(crate) fn parse_agy_session(
    agy_dir: &Path,
    conv_dir: &Path,
    transcript_path: &Path,
    workspaces: &AgyWorkspaceIndex,
    include_tool_outputs: bool,
    cursors: &BTreeMap<String, StoredCursor>,
    cursors_by_session: &RapidHashMap<String, StoredCursor>,
) -> Option<DiscoveredSession> {
    let rel = transcript_path
        .strip_prefix(agy_dir)
        .unwrap_or(transcript_path);
    let rel_str = rel.to_string_lossy().into_owned();
    let cursor_key = format!("agy:{rel_str}");
    let native_id = conv_dir
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("unknown")
        .to_owned();
    let session_id = format!("ext:agy:{native_id}");
    let prefix_len = cursor_prefix_len(&cursor_key, Some(&session_id), cursors, cursors_by_session);

    let mut models = BTreeSet::new();
    let mut files_touched = BTreeSet::new();
    let mut turns = Vec::new();
    let mut usage_acc = AgyUsageAccumulator::default();
    let mut first_ts: Option<String> = None;
    let mut last_ts: Option<String> = None;
    let mut saw_user_input = false;
    let mut saw_parent_system_msg = false;
    let mut parent_native_id: Option<String> = None;

    let meta = stream_safe_lines(
        Some(agy_dir),
        transcript_path,
        prefix_len,
        |line_idx, line| {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                return true;
            }
            let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
                return true;
            };
            let ts = normalize_rfc3339(value.get("created_at").and_then(Value::as_str))
                .unwrap_or_default();
            if let Some(model) = value.get("model").and_then(Value::as_str) {
                if !model.is_empty() {
                    models.insert(model.to_owned());
                }
            }
            let step_type = value.get("type").and_then(Value::as_str).unwrap_or("");
            let (role, text) = match step_type {
                "USER_INPUT" => {
                    saw_user_input = true;
                    parent_native_id = None;
                    let raw_content = value.get("content").and_then(Value::as_str).unwrap_or("");
                    let cleaned = strip_agy_user_tags(raw_content);
                    if cleaned.is_empty() {
                        return true;
                    }
                    (MessageRole::User, cleaned)
                }
                "SYSTEM_MESSAGE" => {
                    if !saw_user_input && parent_native_id.is_none() {
                        let content = value.get("content").and_then(Value::as_str).unwrap_or("");
                        if let Some(sender) = extract_agy_sender(content) {
                            saw_parent_system_msg = true;
                            parent_native_id = Some(sender);
                        }
                    }
                    return true;
                }
                "PLANNER_RESPONSE" => {
                    let step_call_id = value
                        .get("step_index")
                        .and_then(Value::as_u64)
                        .map(|idx| format!("step-{idx}"))
                        .unwrap_or_else(|| format!("line-{line_idx}"));
                    usage_acc.record(
                        step_call_id,
                        value.get("model").and_then(Value::as_str),
                        &ts,
                        &value,
                    );
                    let mut parts = Vec::new();
                    if let Some(content) = value.get("content").and_then(Value::as_str) {
                        let trimmed = content.trim();
                        if !trimmed.is_empty() {
                            parts.push(trimmed.to_owned());
                        }
                    }
                    if let Some(calls) = value.get("tool_calls").and_then(Value::as_array) {
                        for call in calls {
                            if let Some(summary) = summarize_agy_tool_call(call, &mut files_touched)
                            {
                                parts.push(summary);
                            }
                        }
                    }
                    if parts.is_empty() {
                        return true;
                    }
                    (MessageRole::Assistant, parts.join("\n"))
                }
                "GENERIC"
                    if include_tool_outputs
                        && value.get("source").and_then(Value::as_str) == Some("MODEL") =>
                {
                    let out = value
                        .get("content")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .unwrap_or("");
                    if out.is_empty() {
                        return true;
                    }
                    (
                        MessageRole::User,
                        format!(
                            "[tool_result: {}]",
                            truncate_chars(out, MAX_TOOL_OUTPUT_SNIPPET_CHARS)
                        ),
                    )
                }
                _ => return true,
            };
            if !ts.is_empty() {
                if first_ts.is_none() {
                    first_ts = Some(ts.clone());
                }
                last_ts = Some(ts.clone());
            }
            let step_id = value
                .get("step_index")
                .and_then(Value::as_u64)
                .map(|idx| format!("step-{idx}"))
                .unwrap_or_else(|| format!("line-{line_idx}"));
            push_turn(&mut turns, role, step_id, ts, text)
        },
    )?;

    let fallback_ts = mtime_to_rfc3339(meta.mtime_ms);
    for turn in &mut turns {
        if turn.created_at.is_empty() {
            turn.created_at = fallback_ts.clone();
        }
    }

    let first_user = turns
        .iter()
        .find(|turn| turn.role == MessageRole::User && !turn.text.starts_with("[tool_result:"))
        .map(|turn| turn.text.as_str());
    let project_path = workspaces.resolve(&native_id, first_user, &files_touched);
    let is_sidechain = !saw_user_input && saw_parent_system_msg;
    let path_class = classify_session_path(rel, project_path.as_deref(), is_sidechain);
    let explicit_title = load_agy_annotation_title(agy_dir, &native_id);
    let title = derive_title(explicit_title, first_user);
    let started_at = first_ts.unwrap_or_else(|| fallback_ts.clone());
    let ended_at = last_ts.unwrap_or_else(|| started_at.clone());
    let repo_name = project_path.as_deref().and_then(repo_name_from_path);

    Some(DiscoveredSession {
        source: ExternalSource::Agy,
        session_id,
        native_id,
        cursor_key,
        source_path: transcript_path.to_string_lossy().into_owned(),
        mtime_ms: meta.mtime_ms,
        byte_len: meta.byte_len,
        content_hash: meta.content_hash,
        prefix_hash_at_cursor: meta.prefix_hash_at_cursor,
        whole_file_digest: meta.whole_file_digest,
        path_class,
        project_path,
        repo_name,
        git_branch: None,
        title,
        parent_native_id,
        models: models.into_iter().collect(),
        reasoning_effort: None,
        service_tier: None,
        approval_policy: None,
        sandbox_mode: None,
        cli_version: None,
        originator: Some("antigravity-cli".to_owned()),
        files_touched: files_touched.into_iter().collect(),
        started_at: started_at.clone(),
        ended_at,
        turns,
        inference_calls: usage_acc.finish(&started_at),
    })
}

fn strip_agy_user_tags(raw: &str) -> String {
    let mut body = raw;
    if let Some(start) = body.find("<USER_REQUEST>") {
        body = &body[start + "<USER_REQUEST>".len()..];
        if let Some(end) = body.find("</USER_REQUEST>") {
            body = &body[..end];
        }
    }
    body.trim().to_owned()
}

fn unquote_agy_arg(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        if let Ok(decoded) = serde_json::from_str::<String>(trimmed) {
            return decoded;
        }
    }
    trimmed.to_owned()
}

fn summarize_agy_tool_call(call: &Value, files_touched: &mut BTreeSet<String>) -> Option<String> {
    let obj = call.as_object()?;
    let name = obj
        .get("name")
        .or_else(|| obj.get("tool_name"))
        .and_then(Value::as_str)?;
    let args = obj.get("args").or_else(|| obj.get("arguments"));
    if let Some(arg_map) = args.and_then(Value::as_object) {
        for key in ["Path", "path", "file_path"] {
            if let Some(raw_path) = arg_map.get(key).and_then(Value::as_str) {
                let path = unquote_agy_arg(raw_path);
                if !path.is_empty() {
                    files_touched.insert(path.clone());
                    return Some(format!("[tool: {name} {path}]"));
                }
            }
        }
        for key in ["CommandLine", "query", "toolSummary"] {
            if let Some(raw_val) = arg_map.get(key).and_then(Value::as_str) {
                let unquoted = unquote_agy_arg(raw_val);
                let sanitized = sanitize_tool_arg(&unquoted);
                if !sanitized.is_empty() {
                    return Some(format!("[tool: {name} {sanitized}]"));
                }
            }
        }
    }
    Some(format!("[tool: {name}]"))
}
