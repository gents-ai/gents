use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{BufRead as _, BufReader};
use std::path::{Path, PathBuf};

use gents_protocol::output::MessageRole;
use rapidhash::RapidHashMap;
use serde::Deserialize;
use serde_json::Value;

use super::{
    cursor_prefix_len, cursor_stat_unchanged, derive_title, is_symlink, mtime_to_rfc3339,
    normalize_rfc3339, parallel_map, push_turn, push_workspace_root, read_config_text,
    record_secret_skip, repo_name_from_path, resolve_bounded_file, sanitize_tool_arg,
    scan_skills_dir, slugify, stat_safe_file, stream_safe_lines, strip_xml_blocks, truncate_chars,
    SafeFileStat, MAX_TOOL_OUTPUT_SNIPPET_CHARS,
};

#[derive(Deserialize)]
struct CodexPayloadPeek<'a> {
    #[serde(rename = "type")]
    kind: Option<&'a str>,
}

#[derive(Deserialize)]
struct CodexLinePeek<'a> {
    #[serde(rename = "type")]
    kind: Option<&'a str>,
    payload: Option<CodexPayloadPeek<'a>>,
}
use crate::external_import::filter::{
    classify_session_path, is_secret_path, EnvEntryKind, PathClass,
};
use crate::external_import::types::{
    DiscoveredBundle, DiscoveredEnvItem, DiscoveredSession, EnvPayload, ExternalSource,
    ImportOptions, ImportRoots, SkippedItem,
};
use crate::external_import::usage::CodexUsageAccumulator;
use crate::external_import::watermark::StoredCursor;

pub(crate) struct CodexAdapter;

impl super::ExternalSourceAdapter for CodexAdapter {
    fn source(&self) -> ExternalSource {
        ExternalSource::Codex
    }

    fn display_name(&self) -> &'static str {
        "Codex CLI"
    }

    fn default_relative_root(&self) -> &'static str {
        ".codex"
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
    let Some(codex_dir) = roots.codex_dir.as_deref() else {
        return;
    };
    if !codex_dir.is_dir() || is_symlink(codex_dir) {
        return;
    }
    if options.include_env {
        discover_env(node_did, codex_dir, bundle);
    }
    if options.include_history {
        let titles = load_session_index_titles(codex_dir);
        discover_sessions(
            codex_dir,
            &titles,
            options,
            cursors,
            cursors_by_session,
            bundle,
        );
    }
}

fn discover_env(node_did: &str, codex_dir: &Path, bundle: &mut DiscoveredBundle) {
    scan_skills_dir(
        node_did,
        ExternalSource::Codex,
        &codex_dir.join("skills"),
        bundle,
    );
    let config_toml = codex_dir.join("config.toml");
    if let Some(raw) = read_config_text(Some(codex_dir), &config_toml) {
        if let Ok(parsed) = raw.parse::<toml::Table>() {
            let source_path = config_toml.to_string_lossy().into_owned();
            if let Some(projects) = parsed.get("projects").and_then(toml::Value::as_table) {
                for (project_path, cfg) in projects {
                    let trust_level = cfg
                        .as_table()
                        .and_then(|table| table.get("trust_level"))
                        .and_then(toml::Value::as_str);
                    if trust_level == Some("trusted") {
                        push_workspace_root(
                            ExternalSource::Codex,
                            &source_path,
                            project_path,
                            bundle,
                        );
                    } else {
                        bundle.skipped.push(SkippedItem {
                            source: ExternalSource::Codex,
                            kind: "env".to_owned(),
                            path: project_path.clone(),
                            reason: "untrusted_project".to_owned(),
                        });
                    }
                }
            }
            if let Some(servers) = parsed.get("mcp_servers").and_then(toml::Value::as_table) {
                for (name, cfg) in servers {
                    if let Ok(json_cfg) = serde_json::to_value(cfg) {
                        super::push_mcp_server_json(
                            ExternalSource::Codex,
                            &source_path,
                            name,
                            &json_cfg,
                            bundle,
                        );
                    }
                }
            }
            if let Some(settings_summary) = render_codex_settings_summary(&parsed) {
                bundle.env_items.push(DiscoveredEnvItem {
                    source: ExternalSource::Codex,
                    path_class: PathClass::Normal,
                    entry_kind: EnvEntryKind::AgentConfig,
                    source_path,
                    payload: EnvPayload::AgentContext {
                        context_id: "imported-codex-settings".to_owned(),
                        display_name: "Codex Settings Profile".to_owned(),
                        description: Some(
                            "Imported preferences from ~/.codex/config.toml".to_owned(),
                        ),
                        system_prompt: settings_summary,
                    },
                });
            }
        }
    }
    let agents_md = codex_dir.join("AGENTS.md");
    if let Some(text) = read_config_text(Some(codex_dir), &agents_md) {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            bundle.env_items.push(DiscoveredEnvItem {
                source: ExternalSource::Codex,
                path_class: PathClass::Normal,
                entry_kind: EnvEntryKind::AgentConfig,
                source_path: agents_md.to_string_lossy().into_owned(),
                payload: EnvPayload::AgentContext {
                    context_id: "imported-codex-global-instructions".to_owned(),
                    display_name: "Codex Global Instructions".to_owned(),
                    description: Some("Imported from ~/.codex/AGENTS.md".to_owned()),
                    system_prompt: trimmed.to_owned(),
                },
            });
        }
    }
    let rules_dir = codex_dir.join("rules");
    if !is_symlink(&rules_dir) {
        if let Ok(entries) = fs::read_dir(&rules_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if is_secret_path(&path) {
                    record_secret_skip(ExternalSource::Codex, &path, bundle);
                    continue;
                }
                if is_symlink(&path) {
                    bundle.skipped.push(SkippedItem {
                        source: ExternalSource::Codex,
                        kind: "env".to_owned(),
                        path: path.to_string_lossy().into_owned(),
                        reason: "symlink_denied".to_owned(),
                    });
                    continue;
                }
                if let Some(text) = read_config_text(Some(codex_dir), &path) {
                    let trimmed = text.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let stem = path
                        .file_stem()
                        .and_then(|value| value.to_str())
                        .unwrap_or("rules");
                    bundle.env_items.push(DiscoveredEnvItem {
                        source: ExternalSource::Codex,
                        path_class: PathClass::Normal,
                        entry_kind: EnvEntryKind::AgentConfig,
                        source_path: path.to_string_lossy().into_owned(),
                        payload: EnvPayload::AgentContext {
                            context_id: format!("imported-codex-rules-{}", slugify(stem)),
                            display_name: format!("Codex Rules: {stem}"),
                            description: Some(format!("Imported from {}", path.display())),
                            system_prompt: trimmed.to_owned(),
                        },
                    });
                }
            }
        }
    }
}

fn render_codex_settings_summary(parsed: &toml::Table) -> Option<String> {
    let mut lines = Vec::new();
    for (key, label) in [
        ("model", "Default model"),
        ("model_reasoning_effort", "Reasoning effort"),
        ("service_tier", "Service tier"),
        ("personality", "Personality"),
        ("approval_policy", "Approval policy"),
        ("sandbox_mode", "Sandbox mode"),
    ] {
        if let Some(value) = parsed.get(key).and_then(toml::Value::as_str) {
            if !value.trim().is_empty() {
                lines.push(format!("- {label}: {value}"));
            }
        }
    }
    if lines.is_empty() {
        return None;
    }
    Some(format!(
        "Imported Codex CLI preferences (~/.codex/config.toml):\n{}",
        lines.join("\n")
    ))
}

fn load_session_index_titles(codex_dir: &Path) -> RapidHashMap<String, String> {
    let mut titles = RapidHashMap::default();
    let index_path = codex_dir.join("session_index.jsonl");
    let Some(raw) = read_config_text(Some(codex_dir), &index_path) else {
        return titles;
    };
    for line in raw.lines() {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let Some(id) = value.get("id").and_then(Value::as_str) else {
            continue;
        };
        if let Some(name) = value.get("thread_name").and_then(Value::as_str) {
            let trimmed = name.trim();
            if !trimmed.is_empty() {
                titles.insert(id.to_owned(), trimmed.to_owned());
            }
        }
    }
    titles
}

fn discover_sessions(
    codex_dir: &Path,
    titles: &RapidHashMap<String, String>,
    options: &ImportOptions,
    cursors: &BTreeMap<String, StoredCursor>,
    cursors_by_session: &RapidHashMap<String, StoredCursor>,
    bundle: &mut DiscoveredBundle,
) {
    let mut files = Vec::new();
    for subdir in ["sessions", "archived_sessions"] {
        let dir = codex_dir.join(subdir);
        if dir.is_dir() && !is_symlink(&dir) {
            collect_jsonls(&dir, &mut files);
        }
    }
    files.sort();

    let mut to_parse: Vec<PathBuf> = Vec::new();
    for path in files {
        let rel = path.strip_prefix(codex_dir).unwrap_or(&path);
        if is_secret_path(rel) {
            record_secret_skip(ExternalSource::Codex, &path, bundle);
            continue;
        }
        if is_symlink(&path) {
            bundle.skipped.push(SkippedItem {
                source: ExternalSource::Codex,
                kind: "session".to_owned(),
                path: path.to_string_lossy().into_owned(),
                reason: "symlink_denied".to_owned(),
            });
            continue;
        }
        let (mtime_ms, byte_len) = match stat_safe_file(Some(codex_dir), &path) {
            SafeFileStat::Ok { mtime_ms, byte_len } => (mtime_ms, byte_len),
            SafeFileStat::TooLarge => {
                bundle.skipped.push(SkippedItem {
                    source: ExternalSource::Codex,
                    kind: "session".to_owned(),
                    path: path.to_string_lossy().into_owned(),
                    reason: "file_too_large".to_owned(),
                });
                continue;
            }
            SafeFileStat::Unavailable => continue,
        };
        let cursor_key = format!("codex:{}", rel.to_string_lossy());
        if cursor_stat_unchanged(cursors, &cursor_key, mtime_ms, byte_len, options) {
            bundle.unchanged_cursors += 1;
            continue;
        }
        if let Some(skip_reason) = preflight_codex_skip(codex_dir, &path, rel, options) {
            bundle.skipped.push(SkippedItem {
                source: ExternalSource::Codex,
                kind: "session".to_owned(),
                path: path.to_string_lossy().into_owned(),
                reason: skip_reason.to_owned(),
            });
            continue;
        }
        to_parse.push(path);
    }

    let include_tool_outputs = options.include_tool_outputs;
    let parsed = parallel_map(to_parse, |path| {
        parse_codex_session(
            codex_dir,
            &path,
            titles,
            include_tool_outputs,
            cursors,
            cursors_by_session,
        )
    });
    bundle.sessions.extend(parsed);
}

fn preflight_codex_skip(
    codex_dir: &Path,
    path: &Path,
    rel: &Path,
    options: &ImportOptions,
) -> Option<&'static str> {
    if options.include_sidechains && options.include_tmp {
        return None;
    }
    let canonical = resolve_bounded_file(Some(codex_dir), path)?;
    let file = fs::File::open(canonical).ok()?;
    let mut reader = BufReader::new(file);
    let mut first_line = String::new();
    let _ = reader.read_line(&mut first_line).ok()?;
    let value: Value = serde_json::from_str(first_line.trim()).ok()?;
    if value.get("type").and_then(Value::as_str) != Some("session_meta") {
        return None;
    }
    let payload = value.get("payload").and_then(Value::as_object)?;
    let is_sidechain = payload
        .get("source")
        .and_then(Value::as_object)
        .and_then(|source| source.get("subagent"))
        .is_some();
    let cwd = payload
        .get("cwd")
        .and_then(Value::as_str)
        .filter(|cwd| !cwd.is_empty());
    match classify_session_path(rel, cwd, is_sidechain) {
        PathClass::Sidechain if !options.include_sidechains => Some("sidechain"),
        PathClass::EphemeralTmp if !options.include_tmp => Some("ephemeral_tmp"),
        _ => None,
    }
}

fn collect_jsonls(dir: &Path, out: &mut Vec<PathBuf>) {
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
            collect_jsonls(&path, out);
        } else if path.extension().and_then(|ext| ext.to_str()) == Some("jsonl") {
            out.push(path);
        }
    }
}

fn peek_codex_session_id(codex_dir: &Path, path: &Path) -> Option<String> {
    let canonical = resolve_bounded_file(Some(codex_dir), path)?;
    let file = fs::File::open(canonical).ok()?;
    let mut reader = BufReader::new(file);
    let mut first_line = String::new();
    let _ = reader.read_line(&mut first_line).ok()?;
    let value: Value = serde_json::from_str(first_line.trim()).ok()?;
    if value.get("type").and_then(Value::as_str) != Some("session_meta") {
        return None;
    }
    value
        .pointer("/payload/id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
}

pub(crate) fn parse_codex_session(
    codex_dir: &Path,
    path: &Path,
    titles: &RapidHashMap<String, String>,
    include_tool_outputs: bool,
    cursors: &BTreeMap<String, StoredCursor>,
    cursors_by_session: &RapidHashMap<String, StoredCursor>,
) -> Option<DiscoveredSession> {
    let rel = path.strip_prefix(codex_dir).unwrap_or(path);
    let rel_str = rel.to_string_lossy().into_owned();
    let cursor_key = format!("codex:{rel_str}");

    let prelim_sid = if cursors.contains_key(&cursor_key) || cursors_by_session.is_empty() {
        None
    } else {
        peek_codex_session_id(codex_dir, path).map(|id| format!("ext:codex:{id}"))
    };
    let prefix_len = cursor_prefix_len(
        &cursor_key,
        prelim_sid.as_deref(),
        cursors,
        cursors_by_session,
    );

    let mut native_id = path
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("unknown")
        .to_owned();
    let mut saw_session_meta = false;
    let mut is_sidechain = false;
    let mut is_forked = false;
    let mut saw_parent_turn_id = false;
    let mut fork_ts: Option<chrono::DateTime<chrono::FixedOffset>> = None;
    let mut in_inherited_fork_prefix = false;
    let mut parent_native_id: Option<String> = None;
    let mut project_path: Option<String> = None;
    let mut git_branch: Option<String> = None;
    let mut reasoning_effort: Option<String> = None;
    let mut service_tier: Option<String> = None;
    let mut approval_policy: Option<String> = None;
    let mut sandbox_mode: Option<String> = None;
    let mut cli_version: Option<String> = None;
    let mut originator: Option<String> = None;
    let mut models = BTreeSet::new();
    let mut current_model: Option<String> = None;
    let mut files_touched = BTreeSet::new();
    let mut turns = Vec::new();
    let mut usage_acc = CodexUsageAccumulator::default();
    let mut first_ts: Option<String> = None;
    let mut last_ts: Option<String> = None;

    let meta = stream_safe_lines(Some(codex_dir), path, prefix_len, |line_idx, line| {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return true;
        }
        if let Ok(peek) = serde_json::from_str::<CodexLinePeek<'_>>(trimmed) {
            match peek.kind {
                Some("session_meta" | "turn_context") => {}
                Some("event_msg") => {
                    if !matches!(
                        peek.payload.as_ref().and_then(|p| p.kind),
                        Some("token_count" | "task_started" | "turn_started")
                    ) {
                        return true;
                    }
                }
                Some("response_item") => {
                    let payload_kind = peek.payload.as_ref().and_then(|p| p.kind);
                    let keep = matches!(
                        payload_kind,
                        Some("message" | "function_call" | "custom_tool_call" | "web_search_call")
                    ) || (include_tool_outputs
                        && matches!(
                            payload_kind,
                            Some("function_call_output" | "custom_tool_call_output")
                        ));
                    if !keep {
                        return true;
                    }
                }
                _ => return true,
            }
        }
        let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
            return true;
        };
        let ts =
            normalize_rfc3339(value.get("timestamp").and_then(Value::as_str)).unwrap_or_default();
        match value.get("type").and_then(Value::as_str) {
            Some("session_meta") => {
                if let Some(payload) = value.get("payload").and_then(Value::as_object) {
                    if !saw_session_meta {
                        saw_session_meta = true;
                        if let Some(id) = payload.get("id").and_then(Value::as_str) {
                            if !id.is_empty() {
                                native_id = id.to_owned();
                            }
                        }
                        if let Some(subagent) = payload
                            .get("source")
                            .and_then(Value::as_object)
                            .and_then(|source| source.get("subagent"))
                        {
                            is_sidechain = true;
                            parent_native_id = subagent
                                .get("thread_spawn")
                                .and_then(|spawn| spawn.get("parent_thread_id"))
                                .and_then(Value::as_str)
                                .filter(|id| !id.is_empty())
                                .map(str::to_owned);
                        }
                        if payload
                            .get("forked_from_id")
                            .and_then(Value::as_str)
                            .is_some_and(|id| !id.is_empty())
                        {
                            is_forked = true;
                            in_inherited_fork_prefix = true;
                            fork_ts = chrono::DateTime::parse_from_rfc3339(&ts).ok();
                        }
                        if parent_native_id.is_none() {
                            parent_native_id = payload
                                .get("forked_from_id")
                                .and_then(Value::as_str)
                                .filter(|id| !id.is_empty())
                                .map(str::to_owned);
                        }
                        cli_version = payload
                            .get("cli_version")
                            .and_then(Value::as_str)
                            .filter(|v| !v.is_empty())
                            .map(str::to_owned);
                        originator = payload
                            .get("originator")
                            .and_then(Value::as_str)
                            .filter(|v| !v.is_empty())
                            .map(str::to_owned);
                    }
                    if project_path.is_none() {
                        project_path = payload
                            .get("cwd")
                            .and_then(Value::as_str)
                            .filter(|cwd| !cwd.is_empty())
                            .map(str::to_owned);
                    }
                    if git_branch.is_none() {
                        git_branch = payload
                            .get("git")
                            .and_then(|git| git.get("branch"))
                            .and_then(Value::as_str)
                            .filter(|branch| !branch.is_empty())
                            .map(str::to_owned);
                    }
                }
            }
            Some("turn_context") => {
                if let Some(payload) = value.get("payload").and_then(Value::as_object) {
                    if in_inherited_fork_prefix {
                        if let Some(tid) = payload.get("turn_id").and_then(Value::as_str) {
                            if is_codex_own_turn_id(tid, &native_id) {
                                in_inherited_fork_prefix = false;
                            } else if is_uuid_v7(tid) {
                                saw_parent_turn_id = true;
                            }
                        }
                    }
                    if project_path.is_none() {
                        project_path = payload
                            .get("cwd")
                            .and_then(Value::as_str)
                            .filter(|cwd| !cwd.is_empty())
                            .map(str::to_owned);
                    }
                    if let Some(model) = payload.get("model").and_then(Value::as_str) {
                        if !model.is_empty() {
                            models.insert(model.to_owned());
                            current_model = Some(model.to_owned());
                        }
                    }
                    if let Some(effort) = payload
                        .get("effort")
                        .and_then(Value::as_str)
                        .or_else(|| {
                            payload
                                .get("collaboration_mode")
                                .and_then(|cm| cm.pointer("/settings/reasoning_effort"))
                                .and_then(Value::as_str)
                        })
                        .filter(|v| !v.is_empty())
                    {
                        reasoning_effort = Some(effort.to_owned());
                    }
                    if let Some(tier) = payload
                        .get("service_tier")
                        .and_then(Value::as_str)
                        .filter(|v| !v.is_empty())
                    {
                        service_tier = Some(tier.to_owned());
                    }
                    if let Some(policy) = payload
                        .get("approval_policy")
                        .and_then(Value::as_str)
                        .filter(|v| !v.is_empty())
                    {
                        approval_policy = Some(policy.to_owned());
                    }
                    if let Some(sandbox) = payload
                        .get("sandbox_policy")
                        .and_then(|sp| sp.get("type"))
                        .and_then(Value::as_str)
                        .filter(|v| !v.is_empty())
                    {
                        sandbox_mode = Some(sandbox.to_owned());
                    }
                }
            }
            Some("event_msg") => {
                if let Some(payload) = value.get("payload").and_then(Value::as_object) {
                    match payload.get("type").and_then(Value::as_str) {
                        Some("task_started" | "turn_started") => {
                            if in_inherited_fork_prefix {
                                if let Some(tid) = payload.get("turn_id").and_then(Value::as_str) {
                                    if is_codex_own_turn_id(tid, &native_id) {
                                        in_inherited_fork_prefix = false;
                                    } else if is_uuid_v7(tid) {
                                        saw_parent_turn_id = true;
                                    }
                                }
                            }
                        }
                        Some("token_count") => {
                            if let Some(info) = payload.get("info").and_then(Value::as_object) {
                                if is_forked && in_inherited_fork_prefix && !saw_parent_turn_id {
                                    let past_copy_burst = fork_ts
                                        .zip(chrono::DateTime::parse_from_rfc3339(&ts).ok())
                                        .is_some_and(|(ft, et)| {
                                            et.signed_duration_since(ft).num_milliseconds() > 1000
                                        });
                                    if past_copy_burst {
                                        in_inherited_fork_prefix = false;
                                    }
                                }
                                if in_inherited_fork_prefix {
                                    usage_acc.seed_baseline(info);
                                } else {
                                    usage_acc.record(
                                        format!("line-{line_idx}"),
                                        current_model.as_deref(),
                                        &ts,
                                        info,
                                    );
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            Some("response_item") => {
                let Some(payload) = value.get("payload").and_then(Value::as_object) else {
                    return true;
                };
                if let Some((role, text)) =
                    render_codex_response_item(payload, include_tool_outputs, &mut files_touched)
                {
                    if !ts.is_empty() {
                        if first_ts.is_none() {
                            first_ts = Some(ts.clone());
                        }
                        last_ts = Some(ts.clone());
                    }
                    if !push_turn(&mut turns, role, format!("line-{line_idx}"), ts, text) {
                        return false;
                    }
                }
            }
            _ => {}
        }
        true
    })?;

    let fallback_ts = mtime_to_rfc3339(meta.mtime_ms);
    for turn in &mut turns {
        if turn.created_at.is_empty() {
            turn.created_at = fallback_ts.clone();
        }
    }

    let path_class = classify_session_path(rel, project_path.as_deref(), is_sidechain);
    let explicit_title = titles.get(&native_id).cloned();
    let first_user = turns
        .iter()
        .find(|turn| turn.role == MessageRole::User && !turn.text.starts_with("[tool_result:"))
        .map(|turn| turn.text.as_str());
    let title = derive_title(explicit_title, first_user);
    let started_at = first_ts.unwrap_or_else(|| fallback_ts.clone());
    let ended_at = last_ts.unwrap_or_else(|| started_at.clone());
    let repo_name = project_path.as_deref().and_then(repo_name_from_path);
    let session_id = format!("ext:codex:{native_id}");

    Some(DiscoveredSession {
        source: ExternalSource::Codex,
        session_id,
        native_id,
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
        parent_native_id,
        models: models.into_iter().collect(),
        reasoning_effort,
        service_tier,
        approval_policy,
        sandbox_mode,
        cli_version,
        originator,
        files_touched: files_touched.into_iter().collect(),
        started_at: started_at.clone(),
        ended_at,
        turns,
        inference_calls: usage_acc.finish(&started_at),
    })
}

fn is_uuid_v7(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 36
        && bytes[8] == b'-'
        && bytes[13] == b'-'
        && bytes[14] == b'7'
        && bytes[18] == b'-'
        && bytes[23] == b'-'
}

fn is_codex_own_turn_id(turn_id: &str, session_id: &str) -> bool {
    is_uuid_v7(turn_id) && is_uuid_v7(session_id) && turn_id >= session_id
}

fn render_codex_response_item(
    payload: &serde_json::Map<String, Value>,
    include_tool_outputs: bool,
    files_touched: &mut BTreeSet<String>,
) -> Option<(MessageRole, String)> {
    match payload.get("type").and_then(Value::as_str)? {
        "message" => {
            let role = match payload.get("role").and_then(Value::as_str)? {
                "user" => MessageRole::User,
                "assistant" => MessageRole::Assistant,
                _ => return None,
            };
            let raw_text = flatten_codex_content(payload.get("content"));
            let text = if role == MessageRole::User {
                strip_codex_user_boilerplate(&raw_text)
            } else {
                raw_text.trim().to_owned()
            };
            if text.is_empty() {
                return None;
            }
            Some((role, text))
        }
        "function_call" => {
            let name = payload
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("function");
            let args = payload
                .get("arguments")
                .and_then(Value::as_str)
                .unwrap_or("");
            let summary = extract_codex_tool_summary(name, args, files_touched);
            Some((MessageRole::Assistant, summary))
        }
        "custom_tool_call" => {
            let name = payload
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("custom_tool");
            let input = payload.get("input").and_then(Value::as_str).unwrap_or("");
            for line in input.lines() {
                if let Some(rest) = line
                    .strip_prefix("*** Update File: ")
                    .or_else(|| line.strip_prefix("*** Add File: "))
                    .or_else(|| line.strip_prefix("*** Delete File: "))
                {
                    let file = rest.trim();
                    if !file.is_empty() {
                        files_touched.insert(file.to_owned());
                    }
                }
            }
            Some((MessageRole::Assistant, format!("[tool: {name}]")))
        }
        "function_call_output" | "custom_tool_call_output" if include_tool_outputs => {
            let flattened = flatten_codex_content(payload.get("output"));
            let out = flattened.trim();
            if out.is_empty() {
                return None;
            }
            Some((
                MessageRole::User,
                format!(
                    "[tool_result: {}]",
                    truncate_chars(out, MAX_TOOL_OUTPUT_SNIPPET_CHARS)
                ),
            ))
        }
        "web_search_call" => {
            let query = payload.get("query").and_then(Value::as_str).unwrap_or("");
            let sanitized = sanitize_tool_arg(query);
            Some((
                MessageRole::Assistant,
                if sanitized.is_empty() {
                    "[tool: web_search]".to_owned()
                } else {
                    format!("[tool: web_search {sanitized}]")
                },
            ))
        }
        _ => None,
    }
}

fn strip_codex_user_boilerplate(raw: &str) -> String {
    let mut out = strip_xml_blocks(
        raw,
        &[
            ("<environment_context>", "</environment_context>"),
            ("<permissions instructions>", "</permissions instructions>"),
            ("<turn_aborted>", "</turn_aborted>"),
        ],
    );
    while let Some(start) = out.find("# AGENTS.md instructions for ") {
        if let Some(rel_end) = out[start..].find("</INSTRUCTIONS>") {
            let end = start + rel_end + "</INSTRUCTIONS>".len();
            out.replace_range(start..end, "");
        } else {
            out.truncate(start);
            break;
        }
    }
    out.trim().to_owned()
}

fn flatten_codex_content(content: Option<&Value>) -> String {
    let Some(content) = content else {
        return String::new();
    };
    match content {
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(|item| {
                item.get("text")
                    .and_then(Value::as_str)
                    .or_else(|| item.as_str())
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn extract_codex_tool_summary(
    name: &str,
    args_json: &str,
    files_touched: &mut BTreeSet<String>,
) -> String {
    if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(args_json) {
        for key in ["path", "file_path", "target_file"] {
            if let Some(path) = map.get(key).and_then(Value::as_str) {
                if !path.is_empty() {
                    files_touched.insert(path.to_owned());
                    return format!("[tool: {name} {path}]");
                }
            }
        }
        for key in ["cmd", "command", "query", "pattern"] {
            if let Some(val) = map.get(key).and_then(Value::as_str) {
                let sanitized = sanitize_tool_arg(val);
                if !sanitized.is_empty() {
                    return format!("[tool: {name} {sanitized}]");
                }
            }
        }
    }
    format!("[tool: {name}]")
}
