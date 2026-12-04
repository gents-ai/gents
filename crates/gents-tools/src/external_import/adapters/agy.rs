use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use gents_protocol::output::MessageRole;
use rapidhash::RapidHashMap;
use serde_json::Value;

use super::{
    compute_prefix_hash, cursor_stat_unchanged, derive_title, is_symlink, mtime_to_rfc3339,
    normalize_rfc3339, parallel_map, push_mcp_server_json, push_turn, push_workspace_root,
    read_config_text, read_safe_bytes, record_secret_skip, repo_name_from_path, sanitize_tool_arg,
    sha256_hex, stat_safe_file,
};
use crate::external_import::filter::{classify_session_path, is_secret_path};
use crate::external_import::types::{
    DiscoveredBundle, DiscoveredSession, ExternalSource, ImportOptions, ImportRoots, SkippedItem,
};
use crate::external_import::watermark::StoredCursor;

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
                let workspaces = load_history_workspaces(agy_dir);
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

fn load_history_workspaces(agy_dir: &Path) -> RapidHashMap<String, String> {
    let mut map = RapidHashMap::default();
    let history_path = agy_dir.join("history.jsonl");
    let Some(raw) = read_config_text(Some(agy_dir), &history_path) else {
        return map;
    };
    for line in raw.lines() {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let Some(conv_id) = value.get("conversationId").and_then(Value::as_str) else {
            continue;
        };
        if let Some(workspace) = value.get("workspace").and_then(Value::as_str) {
            if !workspace.is_empty() {
                map.insert(conv_id.to_owned(), workspace.to_owned());
            }
        }
    }
    map
}

fn discover_sessions(
    agy_dir: &Path,
    workspaces: &RapidHashMap<String, String>,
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
        let Some((mtime_ms, byte_len)) = stat_safe_file(Some(agy_dir), &transcript_path) else {
            continue;
        };
        let cursor_key = format!("agy:{}", rel.to_string_lossy());
        if cursor_stat_unchanged(cursors, &cursor_key, mtime_ms, byte_len, options) {
            bundle.unchanged_cursors += 1;
            continue;
        }
        to_parse.push((conv_dir, transcript_path));
    }

    let parsed = parallel_map(to_parse, |(conv_dir, transcript_path)| {
        parse_agy_session(
            agy_dir,
            &conv_dir,
            &transcript_path,
            workspaces,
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
    workspaces: &RapidHashMap<String, String>,
    cursors: &BTreeMap<String, StoredCursor>,
    cursors_by_session: &RapidHashMap<String, StoredCursor>,
) -> Option<DiscoveredSession> {
    let (bytes, mtime_ms, byte_len) = read_safe_bytes(Some(agy_dir), transcript_path)?;
    let content_hash = sha256_hex(&bytes);
    let raw = String::from_utf8_lossy(&bytes);
    let rel = transcript_path
        .strip_prefix(agy_dir)
        .unwrap_or(transcript_path);
    let native_id = conv_dir
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("unknown")
        .to_owned();
    let project_path = workspaces.get(&native_id).cloned();

    let mut models = BTreeSet::new();
    let mut files_touched = BTreeSet::new();
    let mut turns = Vec::new();
    let mut first_ts: Option<String> = None;
    let mut last_ts: Option<String> = None;

    for (line_idx, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let ts = normalize_rfc3339(value.get("created_at").and_then(Value::as_str))
            .unwrap_or_else(|| mtime_to_rfc3339(mtime_ms));
        if let Some(model) = value.get("model").and_then(Value::as_str) {
            if !model.is_empty() {
                models.insert(model.to_owned());
            }
        }
        let step_type = value.get("type").and_then(Value::as_str).unwrap_or("");
        let (role, text) = match step_type {
            "USER_INPUT" => {
                let raw_content = value.get("content").and_then(Value::as_str).unwrap_or("");
                let cleaned = strip_agy_user_tags(raw_content);
                if cleaned.is_empty() {
                    continue;
                }
                (MessageRole::User, cleaned)
            }
            "PLANNER_RESPONSE" => {
                let mut parts = Vec::new();
                if let Some(content) = value.get("content").and_then(Value::as_str) {
                    let trimmed = content.trim();
                    if !trimmed.is_empty() {
                        parts.push(trimmed.to_owned());
                    }
                }
                if let Some(calls) = value.get("tool_calls").and_then(Value::as_array) {
                    for call in calls {
                        if let Some(summary) = summarize_agy_tool_call(call, &mut files_touched) {
                            parts.push(summary);
                        }
                    }
                }
                if parts.is_empty() {
                    continue;
                }
                (MessageRole::Assistant, parts.join("\n"))
            }
            _ => continue,
        };
        if first_ts.is_none() {
            first_ts = Some(ts.clone());
        }
        last_ts = Some(ts.clone());
        let step_id = value
            .get("step_index")
            .and_then(Value::as_u64)
            .map(|idx| format!("step-{idx}"))
            .unwrap_or_else(|| format!("line-{line_idx}"));
        if !push_turn(&mut turns, role, step_id, ts, text) {
            return None;
        }
    }

    let path_class = classify_session_path(rel, project_path.as_deref(), false);
    let first_user = turns
        .iter()
        .find(|turn| turn.role == MessageRole::User)
        .map(|turn| turn.text.as_str());
    let title = derive_title(None, first_user);
    let fallback_ts = mtime_to_rfc3339(mtime_ms);
    let started_at = first_ts.unwrap_or_else(|| fallback_ts.clone());
    let ended_at = last_ts.unwrap_or_else(|| started_at.clone());
    let repo_name = project_path.as_deref().and_then(repo_name_from_path);
    let rel_str = rel.to_string_lossy().into_owned();
    let cursor_key = format!("agy:{rel_str}");
    let session_id = format!("ext:agy:{native_id}");
    let prefix_hash_at_cursor = compute_prefix_hash(
        &bytes,
        &cursor_key,
        &session_id,
        cursors,
        cursors_by_session,
    );

    Some(DiscoveredSession {
        source: ExternalSource::Agy,
        session_id,
        native_id,
        cursor_key,
        source_path: transcript_path.to_string_lossy().into_owned(),
        mtime_ms,
        byte_len,
        content_hash,
        prefix_hash_at_cursor,
        path_class,
        project_path,
        repo_name,
        git_branch: None,
        title,
        parent_native_id: None,
        models: models.into_iter().collect(),
        reasoning_effort: None,
        service_tier: None,
        approval_policy: None,
        sandbox_mode: None,
        cli_version: None,
        originator: Some("antigravity-cli".to_owned()),
        files_touched: files_touched.into_iter().collect(),
        started_at,
        ended_at,
        turns,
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

fn summarize_agy_tool_call(call: &Value, files_touched: &mut BTreeSet<String>) -> Option<String> {
    let obj = call.as_object()?;
    let name = obj
        .get("name")
        .or_else(|| obj.get("tool_name"))
        .and_then(Value::as_str)?;
    let args = obj.get("args").or_else(|| obj.get("arguments"));
    if let Some(arg_map) = args.and_then(Value::as_object) {
        for key in ["Path", "path", "file_path"] {
            if let Some(path) = arg_map.get(key).and_then(Value::as_str) {
                if !path.is_empty() {
                    files_touched.insert(path.to_owned());
                    return Some(format!("[tool: {name} {path}]"));
                }
            }
        }
        for key in ["CommandLine", "query", "toolSummary"] {
            if let Some(val) = arg_map.get(key).and_then(Value::as_str) {
                let sanitized = sanitize_tool_arg(val);
                if !sanitized.is_empty() {
                    return Some(format!("[tool: {name} {sanitized}]"));
                }
            }
        }
    }
    Some(format!("[tool: {name}]"))
}
