use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use gents_protocol::output::MessageRole;
use rapidhash::RapidHashMap;
use serde::Deserialize;
use serde_json::Value;

use super::{
    cursor_prefix_len, cursor_stat_unchanged, derive_title, is_symlink, mtime_to_rfc3339,
    normalize_rfc3339, parallel_map, push_mcp_server_json, push_turn, push_workspace_root,
    read_config_text, record_secret_skip, repo_name_from_path, sanitize_tool_arg, scan_skills_dir,
    slugify, stat_safe_file, stream_safe_lines, strip_xml_blocks, truncate_chars, unwrap_xml_tag,
    SafeFileStat, MAX_TOOL_OUTPUT_SNIPPET_CHARS,
};
use crate::external_import::filter::{
    classify_session_path, is_secret_path, EnvEntryKind, PathClass,
};
use crate::external_import::types::{
    DiscoveredBundle, DiscoveredEnvItem, DiscoveredSession, EnvPayload, ExternalSource,
    ImportOptions, ImportRoots, SkippedItem,
};
use crate::external_import::usage::ClaudeUsageAccumulator;
use crate::external_import::watermark::StoredCursor;

#[derive(Deserialize)]
struct ClaudeLinePeek<'a> {
    #[serde(rename = "type")]
    kind: Option<&'a str>,
    #[serde(rename = "isMeta")]
    is_meta: Option<bool>,
}

pub(crate) struct ClaudeAdapter;

impl super::ExternalSourceAdapter for ClaudeAdapter {
    fn source(&self) -> ExternalSource {
        ExternalSource::Claude
    }

    fn display_name(&self) -> &'static str {
        "Claude Code"
    }

    fn default_relative_root(&self) -> &'static str {
        ".claude"
    }

    fn discover(&self, ctx: &super::DiscoveryContext<'_>, bundle: &mut DiscoveredBundle) {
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
    if options.include_env {
        discover_env(node_did, roots, bundle);
    }
    if options.include_history {
        if let Some(claude_dir) = roots.claude_dir.as_deref() {
            discover_sessions(claude_dir, options, cursors, cursors_by_session, bundle);
        }
    }
}

fn discover_env(node_did: &str, roots: &ImportRoots, bundle: &mut DiscoveredBundle) {
    if let Some(claude_dir) = roots.claude_dir.as_deref() {
        scan_skills_dir(
            node_did,
            ExternalSource::Claude,
            &claude_dir.join("skills"),
            bundle,
        );
        scan_agents_dir(claude_dir, &claude_dir.join("agents"), bundle);
        let claude_md = claude_dir.join("CLAUDE.md");
        if let Some(text) = read_config_text(Some(claude_dir), &claude_md) {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                bundle.env_items.push(DiscoveredEnvItem {
                    source: ExternalSource::Claude,
                    path_class: PathClass::Normal,
                    entry_kind: EnvEntryKind::AgentConfig,
                    source_path: claude_md.to_string_lossy().into_owned(),
                    payload: EnvPayload::AgentContext {
                        context_id: "imported-claude-global-instructions".to_owned(),
                        display_name: "Claude Global Instructions".to_owned(),
                        description: Some("Imported from ~/.claude/CLAUDE.md".to_owned()),
                        system_prompt: trimmed.to_owned(),
                    },
                });
            }
        }
        let settings_path = claude_dir.join("settings.json");
        if let Some(raw) = read_config_text(Some(claude_dir), &settings_path) {
            if let Ok(parsed) = serde_json::from_str::<Value>(&raw) {
                if let Some(summary) = render_claude_settings_summary(&parsed) {
                    bundle.env_items.push(DiscoveredEnvItem {
                        source: ExternalSource::Claude,
                        path_class: PathClass::Normal,
                        entry_kind: EnvEntryKind::AgentConfig,
                        source_path: settings_path.to_string_lossy().into_owned(),
                        payload: EnvPayload::AgentContext {
                            context_id: "imported-claude-settings".to_owned(),
                            display_name: "Claude Settings Profile".to_owned(),
                            description: Some(
                                "Imported preferences from ~/.claude/settings.json".to_owned(),
                            ),
                            system_prompt: summary,
                        },
                    });
                }
            }
        }
    }
    if let Some(claude_json) = roots.claude_json.as_deref() {
        if let Some(raw) = read_config_text(None, claude_json) {
            if let Ok(value) = serde_json::from_str::<Value>(&raw) {
                let source_path = claude_json.to_string_lossy().into_owned();
                if let Some(servers) = value.get("mcpServers").and_then(Value::as_object) {
                    for (name, cfg) in servers {
                        push_mcp_server_json(
                            ExternalSource::Claude,
                            &source_path,
                            name,
                            cfg,
                            bundle,
                        );
                    }
                }
                if let Some(projects) = value.get("projects").and_then(Value::as_object) {
                    for (project_path, cfg) in projects {
                        let trusted = cfg
                            .get("hasTrustDialogAccepted")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        if trusted {
                            push_workspace_root(
                                ExternalSource::Claude,
                                &source_path,
                                project_path,
                                bundle,
                            );
                        } else {
                            bundle.skipped.push(SkippedItem {
                                source: ExternalSource::Claude,
                                kind: "env".to_owned(),
                                path: project_path.clone(),
                                reason: "untrusted_project".to_owned(),
                            });
                        }
                        if let Some(servers) = cfg.get("mcpServers").and_then(Value::as_object) {
                            for (name, server_cfg) in servers {
                                push_mcp_server_json(
                                    ExternalSource::Claude,
                                    &source_path,
                                    name,
                                    server_cfg,
                                    bundle,
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}

fn render_claude_settings_summary(parsed: &Value) -> Option<String> {
    let mut lines = Vec::new();
    for (key, label) in [("model", "Default model"), ("effortLevel", "Effort level")] {
        if let Some(val) = parsed.get(key).and_then(Value::as_str) {
            if !val.trim().is_empty() {
                lines.push(format!("- {label}: {val}"));
            }
        }
    }
    if let Some(thinking) = parsed.get("alwaysThinkingEnabled").and_then(Value::as_bool) {
        lines.push(format!("- Always thinking: {thinking}"));
    }
    if let Some(skip) = parsed
        .get("skipDangerousModePermissionPrompt")
        .and_then(Value::as_bool)
    {
        if skip {
            lines.push("- Permission mode: bypass/danger-skip enabled".to_owned());
        }
    }
    if let Some(plugins) = parsed.get("enabledPlugins").and_then(Value::as_object) {
        let enabled: Vec<&str> = plugins
            .iter()
            .filter_map(|(k, v)| (v.as_bool() == Some(true)).then_some(k.as_str()))
            .collect();
        if !enabled.is_empty() {
            lines.push(format!("- Enabled plugins: {}", enabled.join(", ")));
        }
    }
    if lines.is_empty() {
        return None;
    }
    Some(format!(
        "Imported Claude Code preferences (~/.claude/settings.json):\n{}",
        lines.join("\n")
    ))
}

fn scan_agents_dir(claude_dir: &Path, agents_dir: &Path, bundle: &mut DiscoveredBundle) {
    if is_symlink(agents_dir) {
        return;
    }
    let Ok(entries) = fs::read_dir(agents_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if is_secret_path(&path) {
            record_secret_skip(ExternalSource::Claude, &path, bundle);
            continue;
        }
        if is_symlink(&path) {
            bundle.skipped.push(SkippedItem {
                source: ExternalSource::Claude,
                kind: "env".to_owned(),
                path: path.to_string_lossy().into_owned(),
                reason: "symlink_denied".to_owned(),
            });
            continue;
        }
        if path.extension().and_then(|ext| ext.to_str()) != Some("md") {
            continue;
        }
        let Some(content) = read_config_text(Some(claude_dir), &path) else {
            continue;
        };
        let trimmed = content.trim();
        if trimmed.is_empty() {
            continue;
        }
        let stem = path
            .file_stem()
            .and_then(|value| value.to_str())
            .unwrap_or("agent");
        let slug = slugify(stem);
        bundle.env_items.push(DiscoveredEnvItem {
            source: ExternalSource::Claude,
            path_class: PathClass::Normal,
            entry_kind: EnvEntryKind::AgentConfig,
            source_path: path.to_string_lossy().into_owned(),
            payload: EnvPayload::AgentContext {
                context_id: format!("imported-claude-agent-{slug}"),
                display_name: format!("Claude Agent: {stem}"),
                description: Some(format!("Imported from {}", path.display())),
                system_prompt: trimmed.to_owned(),
            },
        });
    }
}

fn discover_sessions(
    claude_dir: &Path,
    options: &ImportOptions,
    cursors: &BTreeMap<String, StoredCursor>,
    cursors_by_session: &RapidHashMap<String, StoredCursor>,
    bundle: &mut DiscoveredBundle,
) {
    let projects_dir = claude_dir.join("projects");
    if !projects_dir.is_dir() || is_symlink(&projects_dir) {
        return;
    }
    let mut jsonl_files = Vec::new();
    collect_claude_jsonls(&projects_dir, &mut jsonl_files);
    jsonl_files.sort();

    let mut to_parse: Vec<PathBuf> = Vec::new();
    for path in jsonl_files {
        let rel = path.strip_prefix(claude_dir).unwrap_or(&path);
        if is_secret_path(rel) {
            record_secret_skip(ExternalSource::Claude, &path, bundle);
            continue;
        }
        if is_symlink(&path) {
            bundle.skipped.push(SkippedItem {
                source: ExternalSource::Claude,
                kind: "session".to_owned(),
                path: path.to_string_lossy().into_owned(),
                reason: "symlink_denied".to_owned(),
            });
            continue;
        }
        let prelim_class = classify_session_path(rel, None, false);
        if matches!(prelim_class, PathClass::EphemeralTmp) && !options.include_tmp {
            bundle.skipped.push(SkippedItem {
                source: ExternalSource::Claude,
                kind: "session".to_owned(),
                path: path.to_string_lossy().into_owned(),
                reason: "ephemeral_tmp".to_owned(),
            });
            continue;
        }
        if matches!(prelim_class, PathClass::Sidechain) && !options.include_sidechains {
            bundle.skipped.push(SkippedItem {
                source: ExternalSource::Claude,
                kind: "session".to_owned(),
                path: path.to_string_lossy().into_owned(),
                reason: "sidechain".to_owned(),
            });
            continue;
        }
        let (mtime_ms, byte_len) = match stat_safe_file(Some(claude_dir), &path) {
            SafeFileStat::Ok { mtime_ms, byte_len } => (mtime_ms, byte_len),
            SafeFileStat::TooLarge => {
                bundle.skipped.push(SkippedItem {
                    source: ExternalSource::Claude,
                    kind: "session".to_owned(),
                    path: path.to_string_lossy().into_owned(),
                    reason: "file_too_large".to_owned(),
                });
                continue;
            }
            SafeFileStat::Unavailable => continue,
        };
        let cursor_key = format!("claude:{}", rel.to_string_lossy());
        if cursor_stat_unchanged(cursors, &cursor_key, mtime_ms, byte_len, options) {
            bundle.unchanged_cursors += 1;
            continue;
        }
        to_parse.push(path);
    }

    let include_tool_outputs = options.include_tool_outputs;
    let parsed = parallel_map(to_parse, |path| {
        parse_claude_session(
            claude_dir,
            &path,
            include_tool_outputs,
            cursors,
            cursors_by_session,
        )
    });
    bundle.sessions.extend(parsed);
}

fn collect_claude_jsonls(dir: &Path, out: &mut Vec<PathBuf>) {
    if is_symlink(dir) {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if is_symlink(&path) {
            continue;
        }
        if path.is_dir() {
            collect_claude_jsonls(&path, out);
        } else if path.extension().and_then(|ext| ext.to_str()) == Some("jsonl") {
            out.push(path);
        }
    }
}

pub(crate) fn parse_claude_session(
    claude_dir: &Path,
    path: &Path,
    include_tool_outputs: bool,
    cursors: &BTreeMap<String, StoredCursor>,
    cursors_by_session: &RapidHashMap<String, StoredCursor>,
) -> Option<DiscoveredSession> {
    let rel = path.strip_prefix(claude_dir).unwrap_or(path);
    let rel_str = rel.to_string_lossy().into_owned();
    let cursor_key = format!("claude:{rel_str}");

    let mut native_id = path
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("unknown")
        .to_owned();
    let prelim_sid = format!("ext:claude:{native_id}");
    let prefix_len = cursor_prefix_len(&cursor_key, Some(&prelim_sid), cursors, cursors_by_session);
    let mut project_path: Option<String> = None;
    let mut git_branch: Option<String> = None;
    let mut explicit_title: Option<String> = None;
    let mut is_sidechain = false;
    let mut approval_policy: Option<String> = None;
    let mut service_tier: Option<String> = None;
    let mut cli_version: Option<String> = None;
    let mut models = BTreeSet::new();
    let mut files_touched = BTreeSet::new();
    let mut turns = Vec::new();
    let mut usage_acc = ClaudeUsageAccumulator::default();
    let mut first_ts: Option<String> = None;
    let mut last_ts: Option<String> = None;

    let meta = stream_safe_lines(Some(claude_dir), path, prefix_len, |line_idx, line| {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return true;
        }
        if let Ok(peek) = serde_json::from_str::<ClaudeLinePeek<'_>>(trimmed) {
            if peek.is_meta == Some(true)
                || matches!(
                    peek.kind,
                    Some(
                        "api-request-blob"
                            | "api-request-shape"
                            | "file-history-snapshot"
                            | "progress"
                    )
                )
            {
                return true;
            }
        }
        let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
            return true;
        };
        if let Some(id) = value.get("sessionId").and_then(Value::as_str) {
            if !id.is_empty() {
                native_id = id.to_owned();
            }
        }
        if value.get("isSidechain").and_then(Value::as_bool) == Some(true) {
            is_sidechain = true;
        }
        if project_path.is_none() {
            project_path = value
                .get("cwd")
                .and_then(Value::as_str)
                .filter(|cwd| !cwd.is_empty())
                .map(str::to_owned);
        }
        if git_branch.is_none() {
            git_branch = value
                .get("gitBranch")
                .and_then(Value::as_str)
                .filter(|branch| !branch.is_empty())
                .map(str::to_owned);
        }
        if cli_version.is_none() {
            cli_version = value
                .get("version")
                .and_then(Value::as_str)
                .filter(|v| !v.is_empty())
                .map(str::to_owned);
        }
        if let Some(perm) = value
            .get("permissionMode")
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
        {
            approval_policy = Some(perm.to_owned());
        }
        match value.get("type").and_then(Value::as_str) {
            Some("ai-title") => {
                if let Some(title) = value.get("aiTitle").and_then(Value::as_str) {
                    explicit_title = Some(title.to_owned());
                }
                return true;
            }
            Some("user" | "assistant") => {}
            _ => return true,
        }
        if value.get("isMeta").and_then(Value::as_bool) == Some(true) {
            return true;
        }
        let Some(message) = value.get("message").and_then(Value::as_object) else {
            return true;
        };
        let role = match message.get("role").and_then(Value::as_str) {
            Some("user") => MessageRole::User,
            Some("assistant") => MessageRole::Assistant,
            _ => return true,
        };
        let model = message
            .get("model")
            .and_then(Value::as_str)
            .filter(|m| !m.is_empty());
        let is_synthetic_model = model == Some("<synthetic>");
        if let Some(model) = model.filter(|_| !is_synthetic_model) {
            models.insert(model.to_owned());
        }
        let ts =
            normalize_rfc3339(value.get("timestamp").and_then(Value::as_str)).unwrap_or_default();
        if !ts.is_empty() {
            if first_ts.is_none() {
                first_ts = Some(ts.clone());
            }
            last_ts = Some(ts.clone());
        }
        if let Some(usage_obj) = message.get("usage").and_then(Value::as_object) {
            if let Some(tier) = usage_obj
                .get("service_tier")
                .and_then(Value::as_str)
                .filter(|v| !v.is_empty())
            {
                service_tier = Some(tier.to_owned());
            }
            if role == MessageRole::Assistant && !is_synthetic_model {
                let call_key = message
                    .get("id")
                    .and_then(Value::as_str)
                    .or_else(|| value.get("requestId").and_then(Value::as_str))
                    .filter(|id| !id.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("line-{line_idx}"));
                usage_acc.record(call_key, model, &ts, usage_obj);
            }
        }

        let raw_text = render_claude_content(
            message.get("content").unwrap_or(&Value::Null),
            include_tool_outputs,
            &mut files_touched,
        );
        let text = if role == MessageRole::User {
            strip_claude_system_noise(&raw_text)
        } else {
            raw_text
        };
        if text.trim().is_empty() {
            return true;
        }
        let turn_native_id = value
            .get("uuid")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("line-{line_idx}"));
        push_turn(&mut turns, role, turn_native_id, ts, text)
    })?;

    let fallback_ts = mtime_to_rfc3339(meta.mtime_ms);
    for turn in &mut turns {
        if turn.created_at.is_empty() {
            turn.created_at = fallback_ts.clone();
        }
    }

    let path_class = classify_session_path(rel, project_path.as_deref(), is_sidechain);
    let first_user = turns
        .iter()
        .find(|turn| turn.role == MessageRole::User && !turn.text.starts_with("[tool_result:"))
        .map(|turn| turn.text.as_str());
    let title = derive_title(explicit_title, first_user);
    let started_at = first_ts.unwrap_or_else(|| fallback_ts.clone());
    let ended_at = last_ts.unwrap_or_else(|| started_at.clone());
    let repo_name = project_path.as_deref().and_then(repo_name_from_path);
    let session_id = if matches!(path_class, PathClass::Sidechain) {
        let stem = path
            .file_stem()
            .and_then(|value| value.to_str())
            .unwrap_or(&native_id);
        format!("ext:claude:{native_id}:sub:{stem}")
    } else {
        format!("ext:claude:{native_id}")
    };

    Some(DiscoveredSession {
        source: ExternalSource::Claude,
        native_id,
        session_id,
        cursor_key,
        source_path: path.to_string_lossy().into_owned(),
        mtime_ms: meta.mtime_ms,
        byte_len: meta.byte_len,
        content_hash: meta.content_hash,
        prefix_hash_at_cursor: meta.prefix_hash_at_cursor,
        whole_file_digest: meta.whole_file_digest,
        path_class,
        project_path,
        repo_name,
        git_branch,
        title,
        parent_native_id: None,
        models: models.into_iter().collect(),
        reasoning_effort: None,
        service_tier,
        approval_policy,
        sandbox_mode: None,
        cli_version,
        originator: Some("claude-code".to_owned()),
        files_touched: files_touched.into_iter().collect(),
        started_at: started_at.clone(),
        ended_at,
        turns,
        inference_calls: usage_acc.finish(&started_at),
    })
}

fn strip_claude_system_noise(raw: &str) -> String {
    let stripped = strip_xml_blocks(
        raw,
        &[
            ("<system-reminder>", "</system-reminder>"),
            ("<task-notification>", "</task-notification>"),
            ("<local-command-stdout>", "</local-command-stdout>"),
            ("<local-command-caveat>", "</local-command-caveat>"),
            ("<command-name>", "</command-name>"),
            ("<command-message>", "</command-message>"),
            ("<command-args>", "</command-args>"),
        ],
    );
    unwrap_xml_tag(&stripped, "pasted_content")
        .trim()
        .to_owned()
}

fn render_claude_content(
    content: &Value,
    include_tool_outputs: bool,
    files_touched: &mut BTreeSet<String>,
) -> String {
    match content {
        Value::String(text) => text.trim().to_owned(),
        Value::Array(blocks) => {
            let mut parts = Vec::new();
            for block in blocks {
                let Some(obj) = block.as_object() else {
                    if let Some(text) = block.as_str() {
                        if !text.trim().is_empty() {
                            parts.push(text.trim().to_owned());
                        }
                    }
                    continue;
                };
                match obj.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        if let Some(text) = obj.get("text").and_then(Value::as_str) {
                            let trimmed = text.trim();
                            if !trimmed.is_empty() {
                                parts.push(trimmed.to_owned());
                            }
                        }
                    }
                    Some("tool_use") => {
                        let name = obj.get("name").and_then(Value::as_str).unwrap_or("tool");
                        let target = extract_claude_tool_target(obj.get("input"), files_touched);
                        match target {
                            Some(target) => parts.push(format!("[tool: {name} {target}]")),
                            None => parts.push(format!("[tool: {name}]")),
                        }
                    }
                    Some("tool_result") if include_tool_outputs => {
                        if let Some(text) = flatten_tool_result_text(obj.get("content")) {
                            let snippet =
                                truncate_chars(text.trim(), MAX_TOOL_OUTPUT_SNIPPET_CHARS);
                            if !snippet.is_empty() {
                                parts.push(format!("[tool_result: {snippet}]"));
                            }
                        }
                    }
                    _ => {}
                }
            }
            parts.join("\n")
        }
        _ => String::new(),
    }
}

fn extract_claude_tool_target(
    input: Option<&Value>,
    files_touched: &mut BTreeSet<String>,
) -> Option<String> {
    let obj = input?.as_object()?;
    for key in ["file_path", "path", "notebook_path"] {
        if let Some(path) = obj.get(key).and_then(Value::as_str) {
            if !path.is_empty() {
                files_touched.insert(path.to_owned());
                return Some(path.to_owned());
            }
        }
    }
    for key in ["command", "pattern", "query", "url"] {
        if let Some(val) = obj.get(key).and_then(Value::as_str) {
            let sanitized = sanitize_tool_arg(val);
            if !sanitized.is_empty() {
                return Some(sanitized);
            }
        }
    }
    None
}

fn flatten_tool_result_text(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(text) => Some(text.clone()),
        Value::Array(items) => {
            let text: Vec<&str> = items
                .iter()
                .filter_map(|item| item.get("text").and_then(Value::as_str))
                .collect();
            (!text.is_empty()).then(|| text.join("\n"))
        }
        _ => None,
    }
}
