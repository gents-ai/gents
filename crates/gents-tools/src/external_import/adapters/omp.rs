use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use gents_protocol::output::MessageRole;
use rapidhash::RapidHashMap;
use serde::Deserialize;
use serde_json::{Map, Value};

use super::{
    cursor_prefix_len, cursor_stat_unchanged, derive_title, is_symlink, mtime_to_rfc3339,
    normalize_rfc3339, parallel_map, push_turn, record_secret_skip, repo_name_from_path,
    resolve_bounded_dir, sanitize_tool_arg, scan_skills_dir, stat_safe_file,
    stream_lines_outside_slot, truncate_chars, DiscoveryContext, ExternalSourceAdapter,
    SafeFileStat, MAX_TOOL_OUTPUT_SNIPPET_CHARS,
};
use crate::external_import::filter::{classify_session_path, is_secret_path};
use crate::external_import::types::{
    DiscoveredBundle, DiscoveredSession, DiscoveredTurn, ExternalSource, ImportOptions, SkippedItem,
};
use crate::external_import::usage::{ClaudeUsageAccumulator, UncachedInputCounts};
use crate::external_import::watermark::StoredCursor;

/// Oh My Pi (`omp`) agent home, normally `~/.omp/agent`.
///
/// External premise: sessions are JSONL files under
/// `sessions/<encoded-cwd>/<timestamp>_<id>.jsonl`, led by an optional fixed-width
/// `title` slot and a `session` header, followed by append-only entries whose
/// `message` payloads use camelCase roles (`user`, `assistant`, `toolResult`).
/// Subagent transcripts are nested below a session's bucket.
pub(crate) struct OmpAdapter;

const MAX_SESSION_SCAN_DEPTH: usize = 4;

impl ExternalSourceAdapter for OmpAdapter {
    fn source(&self) -> ExternalSource {
        ExternalSource::Omp
    }

    fn display_name(&self) -> &'static str {
        "Oh My Pi"
    }

    fn default_relative_root(&self) -> &'static str {
        ".omp/agent"
    }

    fn discover(&self, ctx: &DiscoveryContext<'_>, bundle: &mut DiscoveredBundle) {
        let Some(omp_dir) = ctx.roots.omp_dir.as_deref() else {
            return;
        };
        if !omp_dir.is_dir() || is_symlink(omp_dir) {
            return;
        }
        if ctx.options.include_env {
            scan_skills_dir(
                ctx.node_did,
                ExternalSource::Omp,
                &omp_dir.join("skills"),
                bundle,
            );
        }
        if ctx.options.include_history {
            discover_sessions(
                omp_dir,
                ctx.options,
                ctx.cursors,
                ctx.cursors_by_session,
                bundle,
            );
        }
    }
}

struct OmpSessionFile {
    path: PathBuf,
    nested: bool,
}

fn discover_sessions(
    omp_dir: &Path,
    options: &ImportOptions,
    cursors: &BTreeMap<String, StoredCursor>,
    cursors_by_session: &RapidHashMap<String, StoredCursor>,
    bundle: &mut DiscoveredBundle,
) {
    let Some(sessions_root) = resolve_bounded_dir(omp_dir, &omp_dir.join("sessions")) else {
        return;
    };
    let Ok(buckets) = fs::read_dir(&sessions_root) else {
        return;
    };
    let mut files = Vec::new();
    for bucket in buckets.flatten() {
        let Some(bounded_bucket) = resolve_bounded_dir(&sessions_root, &bucket.path()) else {
            continue;
        };
        collect_session_files(&bounded_bucket, 0, &mut files, bundle);
    }
    files.sort_by(|left, right| left.path.cmp(&right.path));

    let mut work = Vec::new();
    for file in files {
        let source_path = file.path.to_string_lossy().into_owned();
        let cursor_key = format!("omp:{source_path}");
        match stat_safe_file(Some(omp_dir), &file.path) {
            SafeFileStat::Ok { mtime_ms, byte_len } => {
                if cursor_stat_unchanged(cursors, &cursor_key, mtime_ms, byte_len, options) {
                    bundle.unchanged_cursors += 1;
                    continue;
                }
                work.push((file, source_path, cursor_key));
            }
            SafeFileStat::TooLarge => bundle.skipped.push(SkippedItem {
                source: ExternalSource::Omp,
                kind: "session".to_owned(),
                path: source_path,
                reason: "file_too_large".to_owned(),
            }),
            SafeFileStat::Unavailable => {}
        }
    }

    let parsed = parallel_map(work, |(file, source_path, cursor_key)| {
        parse_omp_session(
            omp_dir,
            &file,
            source_path,
            cursor_key,
            options,
            cursors,
            cursors_by_session,
        )
    });
    bundle.sessions.extend(parsed);
}

fn collect_session_files(
    dir: &Path,
    depth: usize,
    out: &mut Vec<OmpSessionFile>,
    bundle: &mut DiscoveredBundle,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        if is_secret_path(&path) || is_symlink(&path) {
            if path.extension().is_some_and(|ext| ext == "jsonl") {
                record_secret_skip(ExternalSource::Omp, &path, bundle);
            }
            continue;
        }
        if path.is_dir() {
            if depth < MAX_SESSION_SCAN_DEPTH {
                if let Some(bounded) = resolve_bounded_dir(dir, &path) {
                    collect_session_files(&bounded, depth + 1, out, bundle);
                }
            }
        } else if path.extension().is_some_and(|ext| ext == "jsonl") {
            out.push(OmpSessionFile {
                path,
                nested: depth > 0,
            });
        }
    }
}

#[derive(Default)]
struct OmpSessionState {
    native_id: Option<String>,
    project_path: Option<String>,
    title: Option<String>,
    parent_session: Option<String>,
    fork_trigger: Option<String>,
    started_at: Option<String>,
    last_entry_at: Option<String>,
    models: BTreeSet<String>,
    reasoning_effort: Option<String>,
    files_touched: BTreeSet<String>,
    first_user_text: Option<String>,
    usage: ClaudeUsageAccumulator,
}

/// omp keeps the session title in a fixed-width first line and rewrites it in
/// place, so that line is no part of the history the cursor's digest covers.
fn is_title_slot(line: &[u8]) -> bool {
    #[derive(Deserialize)]
    struct Entry<'a> {
        #[serde(rename = "type")]
        kind: Option<&'a str>,
    }
    line.ends_with(b"\n")
        && serde_json::from_slice::<Entry<'_>>(line).is_ok_and(|entry| entry.kind == Some("title"))
}

fn parse_omp_session(
    omp_dir: &Path,
    file: &OmpSessionFile,
    source_path: String,
    cursor_key: String,
    options: &ImportOptions,
    cursors: &BTreeMap<String, StoredCursor>,
    cursors_by_session: &RapidHashMap<String, StoredCursor>,
) -> Option<DiscoveredSession> {
    let prefix_len = cursor_prefix_len(&cursor_key, None, cursors, cursors_by_session);
    let mut state = OmpSessionState::default();
    let mut turns = Vec::new();
    let mut header_seen = false;

    let meta = stream_lines_outside_slot(
        Some(omp_dir),
        &file.path,
        prefix_len,
        is_title_slot,
        |line_idx, line| {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                return true;
            }
            let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
                return true;
            };
            let Some(kind) = value.get("type").and_then(Value::as_str) else {
                return true;
            };
            match kind {
                "title" => {
                    if let Some(title) = non_empty_str(&value, "title") {
                        state.title = Some(title.to_owned());
                    }
                }
                "session" if !header_seen => {
                    header_seen = true;
                    read_header(&value, &mut state);
                }
                _ if !header_seen => return false,
                _ => read_entry(kind, &value, line_idx, options, &mut state, &mut turns),
            }
            true
        },
    )?;
    let native_id = state.native_id?;
    let session_id = format!("ext:omp:{native_id}");

    let mtime_rfc = mtime_to_rfc3339(meta.mtime_ms);
    let started_at = state.started_at.unwrap_or_else(|| mtime_rfc.clone());
    let ended_at = state.last_entry_at.unwrap_or(mtime_rfc);
    for turn in &mut turns {
        if turn.created_at.is_empty() {
            turn.created_at = started_at.clone();
        }
    }

    let is_sidechain = file.nested || state.fork_trigger.as_deref() == Some("task");
    let rel_path = file.path.strip_prefix(omp_dir).unwrap_or(&file.path);
    let path_class = classify_session_path(rel_path, state.project_path.as_deref(), is_sidechain);
    let repo_name = state.project_path.as_deref().and_then(repo_name_from_path);
    if file.nested && state.title.is_none() {
        state.title = file
            .path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .map(str::to_owned);
    }
    let title = derive_title(state.title, state.first_user_text.as_deref());
    let parent_native_id = state
        .parent_session
        .filter(|parent| !parent.contains(['/', '\\']) && !parent.ends_with(".jsonl"));

    Some(DiscoveredSession {
        source: ExternalSource::Omp,
        native_id,
        session_id,
        cursor_key,
        source_path,
        mtime_ms: meta.mtime_ms,
        byte_len: meta.byte_len,
        content_hash: meta.content_hash,
        prefix_hash_at_cursor: meta.prefix_hash_at_cursor,
        path_class,
        project_path: state.project_path,
        repo_name,
        git_branch: None,
        title,
        parent_native_id,
        models: state.models.into_iter().collect(),
        reasoning_effort: state.reasoning_effort,
        service_tier: None,
        approval_policy: None,
        sandbox_mode: None,
        cli_version: None,
        originator: Some("omp".to_owned()),
        files_touched: state.files_touched.into_iter().collect(),
        inference_calls: state.usage.finish(&started_at),
        started_at,
        ended_at,
        turns,
    })
}

fn read_header(value: &Value, state: &mut OmpSessionState) {
    state.native_id = non_empty_str(value, "id").map(str::to_owned);
    state.project_path = non_empty_str(value, "cwd")
        .map(|cwd| cwd.trim_end_matches(['/', '\\']).to_owned())
        .filter(|cwd| !cwd.is_empty());
    if let Some(title) = non_empty_str(value, "title") {
        state.title.get_or_insert_with(|| title.to_owned());
    }
    state.parent_session = non_empty_str(value, "parentSession").map(str::to_owned);
    state.fork_trigger = non_empty_str(value, "forkTrigger").map(str::to_owned);
    state.started_at = normalize_rfc3339(value.get("timestamp").and_then(Value::as_str));
}

fn read_entry(
    kind: &str,
    value: &Value,
    line_idx: usize,
    options: &ImportOptions,
    state: &mut OmpSessionState,
    turns: &mut Vec<DiscoveredTurn>,
) {
    let entry_id = non_empty_str(value, "id")
        .map(str::to_owned)
        .unwrap_or_else(|| format!("line-{line_idx}"));
    let timestamp =
        normalize_rfc3339(value.get("timestamp").and_then(Value::as_str)).unwrap_or_default();
    if !timestamp.is_empty() {
        state.last_entry_at = Some(timestamp.clone());
    }
    match kind {
        "message" => {
            if let Some(message) = value.get("message") {
                read_message(message, &entry_id, &timestamp, options, state, turns);
            }
        }
        "model_usage" => record_usage(value, &entry_id, &timestamp, state),
        "model_change" => {
            if let Some(selector) = non_empty_str(value, "model") {
                let model = selector
                    .split_once('/')
                    .map_or(selector, |(_, model)| model);
                state.models.insert(model.to_owned());
            }
        }
        "thinking_level_change" => {
            if let Some(level) = non_empty_str(value, "thinkingLevel") {
                state.reasoning_effort = Some(level.to_owned());
            }
        }
        "title_change" => {
            if let Some(title) = non_empty_str(value, "title") {
                state.title = Some(title.to_owned());
            }
        }
        _ => {}
    }
}

fn read_message(
    message: &Value,
    entry_id: &str,
    timestamp: &str,
    options: &ImportOptions,
    state: &mut OmpSessionState,
    turns: &mut Vec<DiscoveredTurn>,
) {
    let native_id = format!("omp-{entry_id}");
    match message.get("role").and_then(Value::as_str) {
        Some("user") => {
            if message.get("synthetic").and_then(Value::as_bool) == Some(true) {
                return;
            }
            let text = content_text(message.get("content"));
            if text.is_empty() {
                return;
            }
            state.first_user_text.get_or_insert_with(|| text.clone());
            push_turn(
                turns,
                MessageRole::User,
                native_id,
                timestamp.to_owned(),
                text,
            );
        }
        Some("assistant") => {
            record_usage(message, entry_id, timestamp, state);
            let text = assistant_text(message.get("content"), &mut state.files_touched);
            if !text.is_empty() {
                push_turn(
                    turns,
                    MessageRole::Assistant,
                    native_id,
                    timestamp.to_owned(),
                    text,
                );
            }
        }
        Some("toolResult") if options.include_tool_outputs => {
            let text = content_text(message.get("content"));
            if text.is_empty() {
                return;
            }
            let snippet = truncate_chars(&text, MAX_TOOL_OUTPUT_SNIPPET_CHARS);
            push_turn(
                turns,
                MessageRole::User,
                native_id,
                timestamp.to_owned(),
                format!("[tool_result]\n{snippet}"),
            );
        }
        _ => {}
    }
}

/// Records an assistant message or `model_usage` entry. `pi-ai` `Usage.input`
/// excludes `cacheRead` and `cacheWrite`.
fn record_usage(value: &Value, entry_id: &str, timestamp: &str, state: &mut OmpSessionState) {
    let Some(usage) = value.get("usage").and_then(Value::as_object) else {
        return;
    };
    let model = non_empty_str(value, "model");
    if let Some(model) = model {
        state.models.insert(model.to_owned());
    }
    let count = |key: &str| usage.get(key).and_then(Value::as_u64);
    state.usage.record_counts(
        entry_id.to_owned(),
        model,
        timestamp,
        UncachedInputCounts {
            raw_input: count("input"),
            cache_read: count("cacheRead"),
            cache_write: count("cacheWrite"),
            output: count("output"),
        },
    );
}

fn assistant_text(content: Option<&Value>, files_touched: &mut BTreeSet<String>) -> String {
    let Some(blocks) = content.and_then(Value::as_array) else {
        return content_text(content);
    };
    let mut parts = Vec::new();
    for block in blocks {
        match block.get("type").and_then(Value::as_str) {
            Some("text") => {
                if let Some(text) = block.get("text").and_then(Value::as_str) {
                    let trimmed = text.trim();
                    if !trimmed.is_empty() {
                        parts.push(trimmed.to_owned());
                    }
                }
            }
            Some("toolCall") => {
                let name = block.get("name").and_then(Value::as_str).unwrap_or("tool");
                let args = block.get("arguments").and_then(Value::as_object);
                parts.push(tool_call_line(name, args, files_touched));
            }
            _ => {}
        }
    }
    parts.join("\n").trim().to_owned()
}

fn tool_call_line(
    name: &str,
    args: Option<&Map<String, Value>>,
    files_touched: &mut BTreeSet<String>,
) -> String {
    let Some(args) = args else {
        return format!("[tool: {name}]");
    };
    for key in ["path", "file_path", "file"] {
        if let Some(path) = args.get(key).and_then(Value::as_str).map(str::trim) {
            if !path.is_empty() {
                files_touched.insert(path.to_owned());
            }
        }
    }
    let hint = ["path", "file_path", "command", "query", "pattern"]
        .into_iter()
        .find_map(|key| args.get(key).and_then(Value::as_str))
        .map(|raw| truncate_chars(&sanitize_tool_arg(raw), 100))
        .unwrap_or_default();
    if hint.is_empty() {
        format!("[tool: {name}]")
    } else {
        format!("[tool: {name} {hint}]")
    }
}

fn content_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(text)) => text.trim().to_owned(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn non_empty_str<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::external_import::adapters::discover_all;
    use crate::external_import::filter::PathClass;
    use crate::external_import::types::{EnvPayload, ImportRoots};
    use serde_json::json;

    fn jsonl(lines: &[Value]) -> String {
        lines.iter().map(|line| format!("{line}\n")).collect()
    }

    #[test]
    fn omp_adapter_discovers_skills_transcript_usage_and_subagents() {
        let temp = tempfile::tempdir().expect("tempdir");
        let omp_dir = temp.path().join(".omp/agent");
        let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let repo_str = repo.to_string_lossy().into_owned();

        let skill_dir = omp_dir.join("skills/omp-release");
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: omp-release\ndescription: Release checks\n---\nTag and publish.\n",
        )
        .unwrap();
        fs::write(omp_dir.join(".env"), "ANTHROPIC_API_KEY=never-read\n").unwrap();

        let bucket = omp_dir.join("sessions/-work-repo");
        fs::create_dir_all(bucket.join("2026-12-01T10-00-00-000Z_0198a1/subagents")).unwrap();
        let title_slot = format!(
            "{:<255}\n",
            json!({"type": "title", "title": "Fix the release script", "titleSource": "user"})
        );
        let main = jsonl(&[
            json!({"type": "session", "version": 3, "id": "0198a1", "timestamp": "2026-12-01T10:00:00.000Z", "cwd": repo_str}),
            json!({"type": "model_change", "id": "e0", "parentId": null, "timestamp": "2026-12-01T10:00:01.000Z", "model": "anthropic/claude-sonnet-4-5"}),
            json!({"type": "thinking_level_change", "id": "e1", "parentId": "e0", "timestamp": "2026-12-01T10:00:02.000Z", "thinkingLevel": "high"}),
            json!({"type": "message", "id": "e2", "parentId": "e1", "timestamp": "2026-12-01T10:00:03.000Z",
                   "message": {"role": "user", "content": "Auto-continue", "synthetic": true}}),
            json!({"type": "message", "id": "e3", "parentId": "e2", "timestamp": "2026-12-01T10:00:04.000Z",
                   "message": {"role": "user", "content": [{"type": "text", "text": "Make release.sh idempotent"}]}}),
            json!({"type": "message", "id": "e4", "parentId": "e3", "timestamp": "2026-12-01T10:00:05.000Z",
                   "message": {"role": "assistant", "provider": "anthropic", "model": "claude-sonnet-4-5",
                               "content": [
                                   {"type": "thinking", "thinking": "private reasoning"},
                                   {"type": "text", "text": "Reading the script."},
                                   {"type": "toolCall", "id": "t1", "name": "read", "arguments": {"path": "scripts/release.sh"}}
                               ],
                               "usage": {"input": 100, "output": 20, "cacheRead": 900, "cacheWrite": 50, "totalTokens": 1070}}}),
            json!({"type": "message", "id": "e5", "parentId": "e4", "timestamp": "2026-12-01T10:00:06.000Z",
                   "message": {"role": "toolResult", "toolCallId": "t1", "toolName": "read", "isError": false,
                               "content": [{"type": "text", "text": "#!/bin/sh"}]}}),
            json!({"type": "model_usage", "id": "e6", "parentId": "e5", "timestamp": "2026-12-01T10:00:07.000Z",
                   "purpose": "title", "provider": "anthropic", "model": "claude-haiku-4-5",
                   "usage": {"input": 40, "output": 8, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 48}}),
        ]);
        fs::write(
            bucket.join("2026-12-01T10-00-00-000Z_0198a1.jsonl"),
            format!("{title_slot}{main}"),
        )
        .unwrap();
        fs::write(
            bucket.join("2026-12-01T10-00-00-000Z_0198a1/subagents/explore.jsonl"),
            jsonl(&[
                json!({"type": "session", "version": 3, "id": "0198b2", "timestamp": "2026-12-01T10:01:00.000Z", "cwd": repo_str, "parentSession": "0198a1", "forkTrigger": "task"}),
                json!({"type": "message", "id": "s1", "parentId": null, "timestamp": "2026-12-01T10:01:01.000Z",
                       "message": {"role": "user", "content": "Complete assignment thoroughly:\nFind callers of release.sh"}}),
            ]),
        )
        .unwrap();

        let roots = ImportRoots {
            omp_dir: Some(omp_dir),
            ..Default::default()
        };
        let options = ImportOptions {
            sources: vec![ExternalSource::Omp],
            include_tool_outputs: false,
            ..Default::default()
        };
        let bundle = discover_all("did:key:zNode", &roots, &options, &BTreeMap::new());

        assert!(bundle.env_items.iter().any(
            |item| matches!(&item.payload, EnvPayload::Skill { name, .. } if name == "omp-release")
        ));
        assert_eq!(bundle.sessions.len(), 2);
        let main = bundle
            .sessions
            .iter()
            .find(|session| session.session_id == "ext:omp:0198a1")
            .expect("main session");
        assert_eq!(main.path_class, PathClass::Normal);
        assert_eq!(main.title.as_deref(), Some("Fix the release script"));
        assert_eq!(main.project_path.as_deref(), Some(repo_str.as_str()));
        assert_eq!(main.reasoning_effort.as_deref(), Some("high"));
        assert_eq!(main.started_at, "2026-12-01T10:00:00Z");
        assert_eq!(
            main.models,
            vec![
                "claude-haiku-4-5".to_owned(),
                "claude-sonnet-4-5".to_owned()
            ]
        );
        assert_eq!(main.files_touched, vec!["scripts/release.sh".to_owned()]);
        let texts: Vec<&str> = main.turns.iter().map(|turn| turn.text.as_str()).collect();
        assert_eq!(
            texts,
            vec![
                "Make release.sh idempotent",
                "Reading the script.\n[tool: read scripts/release.sh]",
            ]
        );
        assert_eq!(main.turns[1].created_at, "2026-12-01T10:00:05Z");

        assert_eq!(main.inference_calls.len(), 2);
        let turn_call = &main.inference_calls[0];
        assert_eq!(turn_call.native_call_id, "e4");
        assert_eq!(turn_call.usage.input_tokens, Some(1050));
        assert_eq!(turn_call.usage.cached_input_tokens, Some(900));
        assert_eq!(turn_call.usage.cache_creation_input_tokens, Some(50));
        assert_eq!(turn_call.usage.output_tokens, Some(20));
        assert_eq!(main.inference_calls[1].native_call_id, "e6");
        assert_eq!(
            main.inference_calls[1].model_name.as_deref(),
            Some("claude-haiku-4-5")
        );

        let sub = bundle
            .sessions
            .iter()
            .find(|session| session.session_id == "ext:omp:0198b2")
            .expect("subagent session");
        assert_eq!(sub.path_class, PathClass::Sidechain);
        assert_eq!(sub.parent_native_id.as_deref(), Some("0198a1"));
        assert_eq!(sub.title.as_deref(), Some("explore"));
    }

    #[test]
    fn a_title_slot_is_known_by_its_type_whatever_the_key_order() {
        assert!(is_title_slot(b"{\"type\":\"title\",\"title\":\"a\"}\n"));
        assert!(is_title_slot(b"{\"title\":\"a\", \"type\":\"title\"}   \n"));
        assert!(!is_title_slot(b"{\"type\":\"session\",\"title\":\"a\"}\n"));
        assert!(!is_title_slot(b"{\"type\":\"title\",\"title\":\"a\"}"));
    }

    #[test]
    fn omp_file_without_a_session_header_is_not_a_session() {
        let temp = tempfile::tempdir().expect("tempdir");
        let omp_dir = temp.path().join("agent");
        let bucket = omp_dir.join("sessions/-work-repo");
        fs::create_dir_all(&bucket).unwrap();
        fs::write(
            bucket.join("stray.jsonl"),
            jsonl(&[json!({"type": "message", "id": "m1",
                           "message": {"role": "user", "content": "orphan"}})]),
        )
        .unwrap();
        let roots = ImportRoots {
            omp_dir: Some(omp_dir),
            ..Default::default()
        };
        let options = ImportOptions {
            sources: vec![ExternalSource::Omp],
            ..Default::default()
        };
        let bundle = discover_all("did:key:zNode", &roots, &options, &BTreeMap::new());
        assert!(bundle.sessions.is_empty());
    }
}
