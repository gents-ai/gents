pub(crate) mod agy;
pub(crate) mod claude;
pub(crate) mod codex;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use chrono::{DateTime, SecondsFormat, Utc};
use gents_protocol::output::MessageRole;
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use super::filter::{is_ephemeral_project_path, is_secret_path, EnvEntryKind, PathClass};
use super::types::{
    DiscoveredBundle, DiscoveredEnvItem, DiscoveredSession, DiscoveredTurn, EnvPayload,
    ExternalSource, ImportOptions, ImportRoots, SkippedItem,
};
use super::watermark::{CursorStatus, StoredCursor};

const MAX_CONFIG_FILE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_SESSION_FILE_BYTES: u64 = 128 * 1024 * 1024;
pub(crate) const MAX_TOOL_OUTPUT_SNIPPET_CHARS: usize = 600;
const MAX_COALESCED_TURN_BYTES: usize = 32 * 1024;

pub(crate) fn discover_all(
    roots: &ImportRoots,
    options: &ImportOptions,
    cursors: &BTreeMap<String, StoredCursor>,
    parse_limit: Option<usize>,
) -> DiscoveredBundle {
    let mut bundle = DiscoveredBundle {
        env_items: Vec::new(),
        sessions: Vec::new(),
        skipped: Vec::new(),
        warnings: Vec::new(),
        unchanged_cursors: 0,
    };
    let selected: BTreeSet<ExternalSource> = options.sources.iter().copied().collect();
    if selected.contains(&ExternalSource::Claude) {
        claude::discover(roots, options, cursors, parse_limit, &mut bundle);
    }
    if selected.contains(&ExternalSource::Codex) {
        codex::discover(roots, options, cursors, parse_limit, &mut bundle);
    }
    if selected.contains(&ExternalSource::Agy) {
        agy::discover(roots, options, cursors, parse_limit, &mut bundle);
    }
    dedupe_env_items(&mut bundle.env_items);
    dedupe_sessions(&mut bundle.sessions, cursors, &mut bundle.skipped);
    bundle.sessions.sort_by(|left, right| {
        right
            .started_at
            .cmp(&left.started_at)
            .then_with(|| left.session_id.cmp(&right.session_id))
    });
    bundle
}

pub(crate) fn stat_safe_file(path: &Path) -> Option<(i64, i64)> {
    if is_secret_path(path) {
        return None;
    }
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_SESSION_FILE_BYTES {
        return None;
    }
    let mtime_ms = meta
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|dur| dur.as_millis() as i64)
        .unwrap_or(0);
    let byte_len = i64::try_from(meta.len()).unwrap_or(i64::MAX);
    Some((mtime_ms, byte_len))
}

pub(crate) fn cursor_unchanged(
    cursors: &BTreeMap<String, StoredCursor>,
    cursor_key: &str,
    mtime_ms: i64,
    byte_len: i64,
    options: &ImportOptions,
) -> bool {
    if options.force || options.project_filter.is_some() || options.since.is_some() {
        return false;
    }
    let Some(cursor) = cursors.get(cursor_key) else {
        return false;
    };
    cursor.status == CursorStatus::Imported
        && cursor.last_mtime_ms == mtime_ms
        && cursor.last_byte_offset == byte_len
}

pub(crate) fn parallel_map<T, R, F>(items: Vec<T>, worker: F) -> Vec<R>
where
    T: Send,
    R: Send,
    F: Fn(T) -> Option<R> + Sync,
{
    if items.len() <= 4 {
        return items.into_iter().filter_map(worker).collect();
    }
    let threads = std::thread::available_parallelism()
        .map(|count| count.get())
        .unwrap_or(4)
        .min(items.len())
        .max(1);
    let mut buckets: Vec<Vec<T>> = (0..threads).map(|_| Vec::new()).collect();
    for (idx, item) in items.into_iter().enumerate() {
        buckets[idx % threads].push(item);
    }
    std::thread::scope(|scope| {
        let handles: Vec<_> = buckets
            .into_iter()
            .map(|bucket| {
                let worker_ref = &worker;
                scope.spawn(move || {
                    bucket
                        .into_iter()
                        .filter_map(worker_ref)
                        .collect::<Vec<R>>()
                })
            })
            .collect();
        let mut out = Vec::new();
        for handle in handles {
            if let Ok(part) = handle.join() {
                out.extend(part);
            }
        }
        out
    })
}

pub(crate) fn push_turn(
    turns: &mut Vec<DiscoveredTurn>,
    role: MessageRole,
    native_id: String,
    created_at: String,
    text: String,
    coalesce_tool_only: bool,
) -> bool {
    if coalesce_tool_only && role == MessageRole::Assistant {
        if let Some(last) = turns.last_mut() {
            if last.role == MessageRole::Assistant
                && last.text.len() + text.len() < MAX_COALESCED_TURN_BYTES
            {
                last.text.push('\n');
                last.text.push_str(&text);
                return true;
            }
        }
    }
    let Ok(sequence) = u32::try_from(turns.len()) else {
        return false;
    };
    turns.push(DiscoveredTurn {
        sequence,
        role,
        native_id,
        created_at,
        text,
    });
    true
}

fn dedupe_sessions(
    sessions: &mut Vec<DiscoveredSession>,
    cursors: &BTreeMap<String, StoredCursor>,
    skipped: &mut Vec<SkippedItem>,
) {
    let mut imported_owner_by_session: BTreeMap<&str, &str> = BTreeMap::new();
    for cursor in cursors.values() {
        if cursor.status == CursorStatus::Imported {
            if let Some(sid) = cursor.session_id.as_deref() {
                imported_owner_by_session.insert(sid, cursor.cursor_key.as_str());
            }
        }
    }
    sessions.sort_by(|left, right| {
        left.session_id
            .cmp(&right.session_id)
            .then_with(|| right.byte_len.cmp(&left.byte_len))
            .then_with(|| right.mtime_ms.cmp(&left.mtime_ms))
            .then_with(|| left.cursor_key.cmp(&right.cursor_key))
    });
    let mut seen = BTreeSet::new();
    sessions.retain(|session| {
        if let Some(owner_key) = imported_owner_by_session.get(session.session_id.as_str()) {
            if *owner_key != session.cursor_key.as_str() {
                skipped.push(SkippedItem {
                    source: session.source,
                    kind: "session".to_owned(),
                    path: session.source_path.clone(),
                    reason: "duplicate_session_id".to_owned(),
                });
                return false;
            }
        }
        if seen.insert(session.session_id.clone()) {
            true
        } else {
            skipped.push(SkippedItem {
                source: session.source,
                kind: "session".to_owned(),
                path: session.source_path.clone(),
                reason: "duplicate_session_id".to_owned(),
            });
            false
        }
    });
}

fn dedupe_env_items(items: &mut Vec<DiscoveredEnvItem>) {
    let mut seen = BTreeSet::new();
    items.retain(|item| {
        let key = match &item.payload {
            EnvPayload::Skill { skill_id, .. } => format!("skill:{skill_id}"),
            EnvPayload::WorkspaceRoot { root_path, .. } => format!("root:{root_path}"),
            EnvPayload::McpService { service_id, .. } => format!("mcp:{service_id}"),
            EnvPayload::StdioMcpNotice { name, .. } => format!("stdio:{name}"),
            EnvPayload::AgentContext { context_id, .. } => format!("ctx:{context_id}"),
        };
        seen.insert(key)
    });
}

pub(crate) fn read_safe_text(path: &Path, max_bytes: u64) -> Option<String> {
    if is_secret_path(path) {
        return None;
    }
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > max_bytes {
        return None;
    }
    let file = fs::File::open(path).ok()?;
    let mut content = String::new();
    file.take(max_bytes + 1).read_to_string(&mut content).ok()?;
    Some(content)
}

pub(crate) fn read_safe_bytes(path: &Path) -> Option<(Vec<u8>, i64, i64)> {
    if is_secret_path(path) {
        return None;
    }
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_SESSION_FILE_BYTES {
        return None;
    }
    let mtime_ms = meta
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|dur| dur.as_millis() as i64)
        .unwrap_or(0);
    let byte_len = i64::try_from(meta.len()).unwrap_or(i64::MAX);
    let bytes = fs::read(path).ok()?;
    Some((bytes, mtime_ms, byte_len))
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

pub(crate) fn normalize_rfc3339(raw: Option<&str>) -> Option<String> {
    let raw = raw?.trim();
    if raw.is_empty() {
        return None;
    }
    DateTime::parse_from_rfc3339(raw)
        .map(|parsed| {
            parsed
                .with_timezone(&Utc)
                .to_rfc3339_opts(SecondsFormat::Secs, true)
        })
        .ok()
        .or_else(|| Some(raw.to_owned()))
}

pub(crate) fn mtime_to_rfc3339(mtime_ms: i64) -> String {
    DateTime::from_timestamp_millis(mtime_ms)
        .map(|dt| dt.to_rfc3339_opts(SecondsFormat::Secs, true))
        .unwrap_or_else(|| Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true))
}

pub(crate) fn slugify(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "item".to_owned()
    } else {
        out
    }
}

pub(crate) fn repo_name_from_path(path: &str) -> Option<String> {
    Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
}

pub(crate) fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut iter = text.chars();
    let collected: String = iter.by_ref().take(max_chars).collect();
    if iter.next().is_some() {
        format!("{collected}…")
    } else {
        collected
    }
}

pub(crate) fn derive_title(
    explicit: Option<String>,
    first_user_text: Option<&str>,
) -> Option<String> {
    if let Some(title) = explicit {
        let trimmed = title.trim();
        if !trimmed.is_empty() {
            return Some(truncate_chars(trimmed, 120));
        }
    }
    let first = first_user_text?.trim();
    if first.is_empty() {
        return None;
    }
    let first_line = first.lines().next().unwrap_or(first).trim();
    if first_line.is_empty() {
        None
    } else {
        Some(truncate_chars(first_line, 120))
    }
}

pub(crate) fn push_workspace_root(
    source: ExternalSource,
    source_path: &str,
    raw_root: &str,
    bundle: &mut DiscoveredBundle,
) {
    let trimmed = raw_root.trim();
    if trimmed.is_empty() {
        return;
    }
    let path = PathBuf::from(trimmed);
    let path_class = if is_secret_path(&path) {
        PathClass::Secret
    } else if is_ephemeral_project_path(trimmed) {
        PathClass::EphemeralTmp
    } else {
        PathClass::Normal
    };
    let exists = path.is_dir();
    let resolved = if exists {
        fs::canonicalize(&path)
            .unwrap_or(path)
            .to_string_lossy()
            .into_owned()
    } else {
        trimmed.to_owned()
    };
    let entry_kind = if exists {
        EnvEntryKind::WorkspaceRootExisting
    } else {
        EnvEntryKind::WorkspaceRootMissing
    };
    bundle.env_items.push(DiscoveredEnvItem {
        source,
        path_class,
        entry_kind,
        source_path: source_path.to_owned(),
        payload: EnvPayload::WorkspaceRoot {
            display_name: repo_name_from_path(&resolved),
            root_path: resolved,
        },
    });
}

pub(crate) fn scan_skills_dir(
    source: ExternalSource,
    skills_dir: &Path,
    bundle: &mut DiscoveredBundle,
) {
    if !skills_dir.is_dir() {
        return;
    }
    let mut stack = vec![skills_dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if is_secret_path(&dir) {
            continue;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if name_str.starts_with('.') || name_str == "synced" {
                continue;
            }
            if path.is_dir() {
                let skill_file = path.join("SKILL.md");
                if skill_file.is_file() {
                    let slug = slugify(&name_str);
                    let skill_id = format!("imported-{}-{slug}", source.as_str());
                    bundle.env_items.push(DiscoveredEnvItem {
                        source,
                        path_class: PathClass::Normal,
                        entry_kind: EnvEntryKind::Skill,
                        source_path: skill_file.to_string_lossy().into_owned(),
                        payload: EnvPayload::Skill {
                            skill_id,
                            source_path: path,
                            name: name_str.into_owned(),
                        },
                    });
                } else {
                    stack.push(path);
                }
            }
        }
    }
}

pub(crate) fn push_mcp_server_json(
    source: ExternalSource,
    source_path: &str,
    name: &str,
    config: &Value,
    bundle: &mut DiscoveredBundle,
) {
    let Some(obj) = config.as_object() else {
        return;
    };
    let url = obj
        .get("url")
        .or_else(|| obj.get("serverUrl"))
        .or_else(|| obj.get("httpUrl"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if let Some(endpoint) = url {
        let lower = endpoint.to_ascii_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") {
            let has_auth_headers = obj
                .get("headers")
                .and_then(Value::as_object)
                .is_some_and(|headers| !headers.is_empty());
            let service_id = format!("imported-{}-{}", source.as_str(), slugify(name));
            bundle.env_items.push(DiscoveredEnvItem {
                source,
                path_class: PathClass::Normal,
                entry_kind: EnvEntryKind::McpHttp,
                source_path: source_path.to_owned(),
                payload: EnvPayload::McpService {
                    service_id,
                    endpoint: endpoint.to_owned(),
                    display_name: Some(name.to_owned()),
                    has_auth_headers,
                },
            });
            return;
        }
    }
    let command = obj
        .get("command")
        .and_then(Value::as_str)
        .unwrap_or("stdio");
    bundle.env_items.push(DiscoveredEnvItem {
        source,
        path_class: PathClass::Normal,
        entry_kind: EnvEntryKind::McpStdio,
        source_path: source_path.to_owned(),
        payload: EnvPayload::StdioMcpNotice {
            name: name.to_owned(),
            command: command.to_owned(),
        },
    });
}

pub(crate) fn read_config_text(path: &Path) -> Option<String> {
    read_safe_text(path, MAX_CONFIG_FILE_BYTES)
}

pub(crate) fn record_secret_skip(
    source: ExternalSource,
    path: &Path,
    bundle: &mut DiscoveredBundle,
) {
    bundle.skipped.push(SkippedItem {
        source,
        kind: "file".to_owned(),
        path: path.to_string_lossy().into_owned(),
        reason: "secret_denied".to_owned(),
    });
}
