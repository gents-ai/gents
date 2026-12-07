use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use gents_protocol::output::MessageRole;
use rapidhash::RapidHashMap;
use serde_json::Value;

use super::{
    cursor_prefix_len, cursor_stat_unchanged, derive_title, is_symlink, mtime_to_rfc3339,
    normalize_rfc3339, parallel_map, push_turn, push_workspace_root, read_config_text,
    record_secret_skip, repo_name_from_path, resolve_bounded_dir, sanitize_tool_arg,
    scan_skills_dir, stat_safe_file, stream_safe_lines, truncate_chars, DiscoveryContext,
    ExternalSourceAdapter, SafeFileStat, MAX_TOOL_OUTPUT_SNIPPET_CHARS,
};
use crate::external_import::filter::{classify_session_path, is_secret_path};
use crate::external_import::types::{
    DiscoveredBundle, DiscoveredInferenceCall, DiscoveredSession, ExternalSource, ImportOptions,
    ImportRoots, SkippedItem,
};
use crate::external_import::usage::GrokUsageAccumulator;
use crate::external_import::watermark::StoredCursor;

pub(crate) struct GrokAdapter;

impl ExternalSourceAdapter for GrokAdapter {
    fn source(&self) -> ExternalSource {
        ExternalSource::Grok
    }

    fn display_name(&self) -> &'static str {
        "Grok CLI"
    }

    fn default_relative_root(&self) -> &'static str {
        ".grok"
    }

    fn discover(&self, ctx: &DiscoveryContext<'_>, bundle: &mut DiscoveredBundle) {
        discover(
            ctx.node_did,
            ctx.roots,
            ctx.options,
            ctx.cursors,
            ctx.cursors_by_session,
            bundle,
        );
    }
}

pub(crate) fn discover(
    node_did: &str,
    roots: &ImportRoots,
    options: &ImportOptions,
    cursors: &BTreeMap<String, StoredCursor>,
    cursors_by_session: &RapidHashMap<String, StoredCursor>,
    bundle: &mut DiscoveredBundle,
) {
    let Some(grok_dir) = roots.grok_dir.as_deref() else {
        return;
    };
    if !grok_dir.is_dir() || is_symlink(grok_dir) {
        return;
    }

    if options.include_env {
        discover_env(node_did, grok_dir, bundle);
    }
    if options.include_history {
        discover_sessions(grok_dir, options, cursors, cursors_by_session, bundle);
    }
}

fn discover_env(node_did: &str, grok_dir: &Path, bundle: &mut DiscoveredBundle) {
    let trusted_path = grok_dir.join("trusted_folders.toml");
    if let Some(raw) = read_config_text(Some(grok_dir), &trusted_path) {
        if let Ok(parsed) = toml::from_str::<toml::Value>(&raw) {
            let source_path = trusted_path.to_string_lossy().into_owned();
            if let Some(folders) = parsed.get("folders").and_then(toml::Value::as_table) {
                for (folder_path, entry) in folders {
                    let trusted = entry
                        .get("trusted")
                        .and_then(toml::Value::as_bool)
                        .unwrap_or(false);
                    if trusted {
                        push_workspace_root(
                            ExternalSource::Grok,
                            &source_path,
                            folder_path,
                            bundle,
                        );
                    }
                }
            }
        }
    }

    scan_skills_dir(
        node_did,
        ExternalSource::Grok,
        &grok_dir.join("skills"),
        bundle,
    );
}

struct GrokSessionCandidate {
    project_dir_encoded: String,
    session_dir: PathBuf,
    chat_path: PathBuf,
    summary_path: PathBuf,
    updates_path: PathBuf,
    usage_path: PathBuf,
}

fn discover_sessions(
    grok_dir: &Path,
    options: &ImportOptions,
    cursors: &BTreeMap<String, StoredCursor>,
    cursors_by_session: &RapidHashMap<String, StoredCursor>,
    bundle: &mut DiscoveredBundle,
) {
    let Some(sessions_root) = resolve_bounded_dir(grok_dir, &grok_dir.join("sessions")) else {
        return;
    };
    let Ok(project_entries) = fs::read_dir(&sessions_root) else {
        return;
    };

    let mut candidates = Vec::new();
    for project_entry in project_entries.flatten() {
        let project_path = project_entry.path();
        let Some(bounded_project) = resolve_bounded_dir(&sessions_root, &project_path) else {
            continue;
        };
        let encoded_name = project_entry.file_name().to_string_lossy().into_owned();
        let Ok(session_entries) = fs::read_dir(&bounded_project) else {
            continue;
        };
        for session_entry in session_entries.flatten() {
            let session_dir = session_entry.path();
            let Some(bounded_session) = resolve_bounded_dir(&bounded_project, &session_dir) else {
                continue;
            };
            let chat_path = bounded_session.join("chat_history.jsonl");
            if !chat_path.is_file() {
                continue;
            }
            if is_secret_path(&chat_path) || is_symlink(&chat_path) {
                record_secret_skip(ExternalSource::Grok, &chat_path, bundle);
                continue;
            }
            candidates.push(GrokSessionCandidate {
                project_dir_encoded: encoded_name.clone(),
                summary_path: bounded_session.join("summary.json"),
                updates_path: bounded_session.join("updates.jsonl"),
                usage_path: bounded_session.join("usage.json"),
                session_dir: bounded_session,
                chat_path,
            });
        }
    }

    let mut work = Vec::new();
    for candidate in candidates {
        let source_path = candidate.chat_path.to_string_lossy().into_owned();
        let cursor_key = format!("grok:{source_path}");
        match stat_safe_file(Some(grok_dir), &candidate.chat_path) {
            SafeFileStat::Ok { mtime_ms, byte_len } => {
                let effective_mtime_ms = grok_effective_mtime_ms(grok_dir, &candidate, mtime_ms);
                if cursor_stat_unchanged(
                    cursors,
                    &cursor_key,
                    effective_mtime_ms,
                    byte_len,
                    options,
                ) {
                    bundle.unchanged_cursors += 1;
                    continue;
                }
                work.push((candidate, source_path, cursor_key));
            }
            SafeFileStat::TooLarge => {
                bundle.skipped.push(SkippedItem {
                    source: ExternalSource::Grok,
                    kind: "session".to_owned(),
                    path: source_path,
                    reason: "file_too_large".to_owned(),
                });
            }
            SafeFileStat::Unavailable => {}
        }
    }

    let parsed = parallel_map(work, |(candidate, source_path, cursor_key)| {
        parse_grok_session(
            grok_dir,
            &candidate,
            source_path,
            cursor_key,
            options,
            cursors,
            cursors_by_session,
        )
    });
    bundle.sessions.extend(parsed);
}

fn grok_effective_mtime_ms(
    grok_dir: &Path,
    candidate: &GrokSessionCandidate,
    chat_mtime_ms: i64,
) -> i64 {
    let mut mtime = chat_mtime_ms;
    for path in [&candidate.updates_path, &candidate.usage_path] {
        if let SafeFileStat::Ok { mtime_ms, .. } = stat_safe_file(Some(grok_dir), path) {
            mtime = mtime.max(mtime_ms);
        }
    }
    mtime
}

fn parse_grok_session(
    grok_dir: &Path,
    candidate: &GrokSessionCandidate,
    source_path: String,
    cursor_key: String,
    options: &ImportOptions,
    cursors: &BTreeMap<String, StoredCursor>,
    cursors_by_session: &RapidHashMap<String, StoredCursor>,
) -> Option<DiscoveredSession> {
    let summary: Option<Value> = read_config_text(Some(grok_dir), &candidate.summary_path)
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok());

    let native_id = summary
        .as_ref()
        .and_then(|s| s.pointer("/info/id").and_then(Value::as_str))
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            candidate
                .session_dir
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })?;
    let session_id = format!("ext:grok:{native_id}");

    let project_path = summary
        .as_ref()
        .and_then(|s| {
            s.pointer("/info/cwd")
                .and_then(Value::as_str)
                .or_else(|| s.get("git_root_dir").and_then(Value::as_str))
        })
        .map(|s| s.trim_end_matches('/').to_owned())
        .filter(|s| !s.is_empty())
        .or_else(|| percent_decode_path(&candidate.project_dir_encoded));

    let title = summary
        .as_ref()
        .and_then(|s| {
            s.get("generated_title")
                .and_then(Value::as_str)
                .or_else(|| s.get("session_summary").and_then(Value::as_str))
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| truncate_chars(s, 140));

    let git_branch = summary
        .as_ref()
        .and_then(|s| s.get("head_branch").and_then(Value::as_str))
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let sandbox_mode = summary
        .as_ref()
        .and_then(|s| s.get("sandbox_profile").and_then(Value::as_str))
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let mut reasoning_effort = summary
        .as_ref()
        .and_then(|s| s.get("reasoning_effort").and_then(Value::as_str))
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let mut models = BTreeSet::new();
    if let Some(model) = summary
        .as_ref()
        .and_then(|s| s.get("current_model_id").and_then(Value::as_str))
        .filter(|s| !s.is_empty())
    {
        models.insert(model.to_owned());
    }

    let summary_started = normalize_rfc3339(
        summary
            .as_ref()
            .and_then(|s| s.get("created_at").and_then(Value::as_str)),
    );
    let summary_ended = normalize_rfc3339(summary.as_ref().and_then(|s| {
        s.get("updated_at")
            .and_then(Value::as_str)
            .or_else(|| s.get("last_active_at").and_then(Value::as_str))
    }));

    let prefix_len = cursor_prefix_len(&cursor_key, Some(&session_id), cursors, cursors_by_session);
    let mut turns = Vec::new();
    let mut files_touched = BTreeSet::new();
    let mut first_user_text: Option<String> = None;

    let fallback_ts = summary_started.clone().unwrap_or_default();
    let meta = stream_safe_lines(
        Some(grok_dir),
        &candidate.chat_path,
        prefix_len,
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
                "user" => {
                    if let Some(reason) = value.get("synthetic_reason").and_then(Value::as_str) {
                        if !reason.is_empty() && reason != "interjection" {
                            return true;
                        }
                    }
                    let text = extract_grok_content(value.get("content"));
                    if !text.is_empty() {
                        if first_user_text.is_none() {
                            first_user_text = Some(text.clone());
                        }
                        push_turn(
                            &mut turns,
                            MessageRole::User,
                            format!("grok-line-{line_idx}"),
                            fallback_ts.clone(),
                            text,
                        );
                    }
                }
                "assistant" => {
                    if let Some(model) = value
                        .get("model_id")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        models.insert(model.to_owned());
                    }
                    if reasoning_effort.is_none() {
                        reasoning_effort = value
                            .get("reasoning_effort")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned);
                    }
                    let mut parts = Vec::new();
                    let text = extract_grok_content(value.get("content"));
                    if !text.is_empty() {
                        parts.push(text);
                    }
                    if let Some(calls) = value.get("tool_calls").and_then(Value::as_array) {
                        for call in calls {
                            let name = call.get("name").and_then(Value::as_str).unwrap_or("tool");
                            let raw_args =
                                call.get("arguments").and_then(Value::as_str).unwrap_or("");
                            let parsed_args = serde_json::from_str::<Value>(raw_args).ok();
                            if let Some(args_obj) = parsed_args.as_ref().and_then(Value::as_object)
                            {
                                for key in ["path", "file_path", "file", "target_file"] {
                                    if let Some(path) = args_obj.get(key).and_then(Value::as_str) {
                                        let trimmed_path = path.trim();
                                        if !trimmed_path.is_empty() {
                                            files_touched.insert(trimmed_path.to_owned());
                                        }
                                    }
                                }
                            }
                            let arg_hint = parsed_args
                                .as_ref()
                                .and_then(Value::as_object)
                                .and_then(|obj| {
                                    ["path", "file_path", "command", "query", "pattern"]
                                        .into_iter()
                                        .find_map(|k| obj.get(k).and_then(Value::as_str))
                                })
                                .map(|val| truncate_chars(&sanitize_tool_arg(val), 100))
                                .unwrap_or_default();
                            if arg_hint.is_empty() {
                                parts.push(format!("[tool: {name}]"));
                            } else {
                                parts.push(format!("[tool: {name} {arg_hint}]"));
                            }
                        }
                    }
                    let combined = parts.join("\n").trim().to_owned();
                    if !combined.is_empty() {
                        push_turn(
                            &mut turns,
                            MessageRole::Assistant,
                            format!("grok-line-{line_idx}"),
                            fallback_ts.clone(),
                            combined,
                        );
                    }
                }
                "tool_result" if options.include_tool_outputs => {
                    let text = extract_grok_content(value.get("content"));
                    if !text.is_empty() {
                        let snippet = truncate_chars(&text, MAX_TOOL_OUTPUT_SNIPPET_CHARS);
                        push_turn(
                            &mut turns,
                            MessageRole::User,
                            format!("grok-tool-{line_idx}"),
                            fallback_ts.clone(),
                            format!("[tool_result]\n{snippet}"),
                        );
                    }
                }
                _ => {}
            }
            true
        },
    )?;

    let mtime_rfc = mtime_to_rfc3339(meta.mtime_ms);
    let started_at = summary_started.unwrap_or_else(|| mtime_rfc.clone());
    let ended_at = summary_ended.unwrap_or(mtime_rfc);
    for turn in &mut turns {
        if turn.created_at.is_empty() {
            turn.created_at = started_at.clone();
        }
    }

    let title = derive_title(title, first_user_text.as_deref());

    let rel_path = candidate
        .chat_path
        .strip_prefix(grok_dir)
        .unwrap_or(&candidate.chat_path);
    let path_class = classify_session_path(rel_path, project_path.as_deref(), false);
    let repo_name = project_path.as_deref().and_then(repo_name_from_path);

    let default_model = summary
        .as_ref()
        .and_then(|s| s.get("current_model_id").and_then(Value::as_str))
        .filter(|s| !s.is_empty())
        .or_else(|| models.iter().next().map(String::as_str));
    let inference_calls = parse_grok_usage(grok_dir, candidate, default_model, &started_at);

    Some(DiscoveredSession {
        source: ExternalSource::Grok,
        native_id,
        session_id,
        cursor_key,
        source_path,
        mtime_ms: grok_effective_mtime_ms(grok_dir, candidate, meta.mtime_ms),
        byte_len: meta.byte_len,
        content_hash: meta.content_hash,
        prefix_hash_at_cursor: meta.prefix_hash_at_cursor,
        path_class,
        project_path,
        repo_name,
        git_branch,
        title,
        parent_native_id: None,
        models: models.into_iter().collect(),
        reasoning_effort,
        service_tier: None,
        approval_policy: None,
        sandbox_mode,
        cli_version: None,
        originator: Some("grok-cli".to_owned()),
        files_touched: files_touched.into_iter().collect(),
        started_at,
        ended_at,
        turns,
        inference_calls,
    })
}

fn parse_grok_usage(
    grok_dir: &Path,
    candidate: &GrokSessionCandidate,
    default_model: Option<&str>,
    fallback_ts: &str,
) -> Vec<DiscoveredInferenceCall> {
    let mut acc = GrokUsageAccumulator::default();
    if candidate.updates_path.is_file() && !is_symlink(&candidate.updates_path) {
        let _ = stream_safe_lines(
            Some(grok_dir),
            &candidate.updates_path,
            None,
            |line_idx, line| {
                if !line.contains("\"turn_completed\"") {
                    return true;
                }
                let Ok(value) = serde_json::from_str::<Value>(line.trim()) else {
                    return true;
                };
                let Some(update) = value.pointer("/params/update").and_then(Value::as_object)
                else {
                    return true;
                };
                if update.get("sessionUpdate").and_then(Value::as_str) != Some("turn_completed") {
                    return true;
                }
                let Some(usage_obj) = update.get("usage").and_then(Value::as_object) else {
                    return true;
                };
                let prompt_id = update
                    .get("prompt_id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("turn-{line_idx}"));
                let ts = normalize_rfc3339(value.get("timestamp").and_then(Value::as_str))
                    .unwrap_or_default();
                let model = update
                    .get("model_id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .or(default_model);
                acc.record_usage_object(prompt_id, model, &ts, usage_obj);
                true
            },
        );
    }
    if acc.is_empty() && candidate.usage_path.is_file() && !is_symlink(&candidate.usage_path) {
        if let Some(raw) = read_config_text(Some(grok_dir), &candidate.usage_path) {
            if let Ok(parsed) = serde_json::from_str::<Value>(&raw) {
                let ts = normalize_rfc3339(parsed.get("updatedAt").and_then(Value::as_str))
                    .unwrap_or_default();
                if let Some(session_obj) = parsed.get("session").and_then(Value::as_object) {
                    if let Some(by_model) = session_obj.get("modelUsage").and_then(Value::as_object)
                    {
                        for (model_id, usage_val) in by_model {
                            if let Some(usage_obj) = usage_val.as_object() {
                                acc.record_usage_object(
                                    format!("summary-{model_id}"),
                                    Some(model_id.as_str()),
                                    &ts,
                                    usage_obj,
                                );
                            }
                        }
                    }
                    if acc.is_empty() {
                        let model = session_obj
                            .get("primaryModelId")
                            .and_then(Value::as_str)
                            .or(default_model);
                        acc.record_usage_object("summary".to_owned(), model, &ts, session_obj);
                    }
                }
            }
        }
    }
    acc.finish(fallback_ts)
}

fn extract_grok_content(value: Option<&Value>) -> String {
    let Some(val) = value else {
        return String::new();
    };
    if let Some(s) = val.as_str() {
        return s.trim().to_owned();
    }
    if let Some(arr) = val.as_array() {
        let mut parts = Vec::new();
        for item in arr {
            if let Some(s) = item.as_str() {
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    parts.push(trimmed.to_owned());
                }
            } else if let Some(text) = item.get("text").and_then(Value::as_str) {
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    parts.push(trimmed.to_owned());
                }
            }
        }
        return parts.join("\n").trim().to_owned();
    }
    String::new()
}

fn percent_decode_path(encoded: &str) -> Option<String> {
    let bytes = encoded.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    let decoded = String::from_utf8(out).ok()?;
    let trimmed = decoded.trim_end_matches('/');
    (!trimmed.is_empty() && trimmed.starts_with('/')).then(|| trimmed.to_owned())
}

fn hex_val(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::external_import::adapters::{discover_all, registered_adapters};
    use crate::external_import::types::EnvPayload;
    use serde_json::json;

    #[test]
    fn registered_adapters_cover_every_external_source() {
        let registered: BTreeSet<ExternalSource> =
            registered_adapters().iter().map(|a| a.source()).collect();
        let all: BTreeSet<ExternalSource> = ExternalSource::ALL.into_iter().collect();
        assert_eq!(registered, all);
    }

    #[test]
    fn grok_adapter_discovers_trusted_folders_skills_and_filtered_chat_history() {
        let temp = tempfile::tempdir().expect("tempdir");
        let grok_dir = temp.path().join(".grok");
        let real_repo = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let real_repo_str = real_repo.to_string_lossy().into_owned();

        fs::create_dir_all(&grok_dir).unwrap();
        fs::write(
            grok_dir.join("auth.json"),
            r#"{"token":"secret-never-read"}"#,
        )
        .unwrap();
        fs::write(
            grok_dir.join("trusted_folders.toml"),
            format!(
                "[folders.\"{real_repo_str}\"]\ntrusted = true\n[folders.\"/untrusted/path\"]\ntrusted = false\n"
            ),
        )
        .unwrap();

        let skill_dir = grok_dir.join("skills/grok-deploy");
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: grok-deploy\ndescription: Deploy checks\n---\nVerify health checks.\n",
        )
        .unwrap();

        let session_dir =
            grok_dir.join("sessions/%2FUsers%2Fdev%2Frepo/01a038ff-48d5-7df0-a85f-da6a12d5b914");
        fs::create_dir_all(&session_dir).unwrap();
        fs::write(
            session_dir.join("summary.json"),
            json!({
                "info": {
                    "id": "01a038ff-48d5-7df0-a85f-da6a12d5b914",
                    "cwd": real_repo_str,
                },
                "generated_title": "Grafana Service Health Check",
                "created_at": "2026-08-25T12:57:29Z",
                "updated_at": "2026-08-25T13:02:12Z",
                "current_model_id": "grok-4.6",
                "head_branch": "main",
                "sandbox_profile": "off",
                "reasoning_effort": "high"
            })
            .to_string(),
        )
        .unwrap();

        let lines = [
            json!({"type": "system", "content": "Hidden system prompt"}).to_string(),
            json!({"type": "user", "content": [{"type": "text", "text": "Synthetic reminder"}], "synthetic_reason": "system_reminder"}).to_string(),
            json!({"type": "user", "content": [{"type": "text", "text": "Check Grafana health on studio-1"}]}).to_string(),
            json!({"type": "reasoning", "encrypted_content": "ENCRYPTED_BLOB"}).to_string(),
            json!({
                "type": "assistant",
                "content": "Checking Grafana service status now.",
                "model_id": "grok-4.7-build-fast",
                "tool_calls": [
                    {"id": "tc-1", "name": "read_file", "arguments": r#"{"path":"infra/grafana.yaml"}"#}
                ]
            })
            .to_string(),
            json!({"type": "tool_result", "tool_call_id": "tc-1", "content": "grafana: ok"}).to_string(),
        ];
        fs::write(
            session_dir.join("chat_history.jsonl"),
            format!("{}\n", lines.join("\n")),
        )
        .unwrap();

        let roots = ImportRoots {
            grok_dir: Some(grok_dir),
            ..Default::default()
        };
        let options = ImportOptions {
            sources: vec![ExternalSource::Grok],
            include_env: true,
            include_history: true,
            include_tool_outputs: false,
            ..Default::default()
        };
        let bundle = discover_all("did:key:zNode", &roots, &options, &BTreeMap::new());

        assert!(bundle
            .env_items
            .iter()
            .any(|item| matches!(&item.payload, EnvPayload::WorkspaceRoot { root_path, .. } if root_path == &real_repo_str)));
        assert!(!bundle
            .env_items
            .iter()
            .any(|item| matches!(&item.payload, EnvPayload::WorkspaceRoot { root_path, .. } if root_path == "/untrusted/path")));
        assert!(bundle.env_items.iter().any(
            |item| matches!(&item.payload, EnvPayload::Skill { name, .. } if name == "grok-deploy")
        ));

        assert_eq!(bundle.sessions.len(), 1);
        let session = &bundle.sessions[0];
        assert_eq!(
            session.session_id,
            "ext:grok:01a038ff-48d5-7df0-a85f-da6a12d5b914"
        );
        assert_eq!(
            session.title.as_deref(),
            Some("Grafana Service Health Check")
        );
        assert_eq!(session.git_branch.as_deref(), Some("main"));
        assert_eq!(session.sandbox_mode.as_deref(), Some("off"));
        assert_eq!(session.reasoning_effort.as_deref(), Some("high"));
        assert!(session.models.contains(&"grok-4.6".to_owned()));
        assert!(session.models.contains(&"grok-4.7-build-fast".to_owned()));
        assert!(session
            .files_touched
            .contains(&"infra/grafana.yaml".to_owned()));
        // Only the real user turn + assistant turn (system, synthetic_reminder, encrypted reasoning, and tool_result skipped).
        assert_eq!(session.turns.len(), 2);
        assert_eq!(session.turns[0].text, "Check Grafana health on studio-1");
        assert!(session.turns[1]
            .text
            .contains("Checking Grafana service status now."));
        assert!(session.turns[1]
            .text
            .contains("[tool: read_file infra/grafana.yaml]"));
    }
}
