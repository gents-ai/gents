pub(crate) mod agy;
pub(crate) mod claude;
pub(crate) mod codex;
pub(crate) mod grok;
pub(crate) mod omp;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{BufRead as _, BufReader, Read as _};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use chrono::{DateTime, SecondsFormat, Utc};
use gents_documents::skills::import::load_skill_source;
use gents_fs_runner::beneath::{Intent, Located};
use gents_protocol::output::MessageRole;
use rapidhash::RapidHashMap;
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use super::filter::{is_ephemeral_project_path, is_secret_path, EnvEntryKind, PathClass};
use super::types::{
    DiscoveredBundle, DiscoveredEnvItem, DiscoveredSession, DiscoveredTurn, EnvPayload,
    ExternalSource, ImportOptions, ImportRoots, SkippedItem, SourceDigest,
};
use super::watermark::{stat_may_skip, CursorStatus, StoredCursor};

/// Shared read-only context handed to every [`ExternalSourceAdapter`] during discovery.
pub struct DiscoveryContext<'a> {
    pub node_did: &'a str,
    pub roots: &'a ImportRoots,
    pub options: &'a ImportOptions,
    pub cursors: &'a BTreeMap<String, StoredCursor>,
    pub cursors_by_session: &'a RapidHashMap<String, StoredCursor>,
}

/// Extension seam for local external agent homes (`~/.claude`, `~/.codex`,
/// `~/.gemini/antigravity-cli`, `~/.grok`, `~/.omp/agent`).
///
/// Implementations must be pure local filesystem readers that never touch
/// secret files, never follow symlinks outside their root, and push discovered
/// environment items / sessions into `bundle`.
pub trait ExternalSourceAdapter: Send + Sync {
    /// Canonical source identifier handled by this adapter.
    fn source(&self) -> ExternalSource;

    /// Human-readable tool name for diagnostics and previews.
    fn display_name(&self) -> &'static str;

    /// Default path relative to the user's home directory (e.g. `".grok"`).
    fn default_relative_root(&self) -> &'static str;

    /// Discover environment configuration and session transcripts into `bundle`.
    fn discover(&self, ctx: &DiscoveryContext<'_>, bundle: &mut DiscoveredBundle);
}

static CLAUDE_ADAPTER: claude::ClaudeAdapter = claude::ClaudeAdapter;
static CODEX_ADAPTER: codex::CodexAdapter = codex::CodexAdapter;
static AGY_ADAPTER: agy::AgyAdapter = agy::AgyAdapter;
static GROK_ADAPTER: grok::GrokAdapter = grok::GrokAdapter;
static OMP_ADAPTER: omp::OmpAdapter = omp::OmpAdapter;

static REGISTERED_ADAPTERS: [&dyn ExternalSourceAdapter; 5] = [
    &CLAUDE_ADAPTER,
    &CODEX_ADAPTER,
    &AGY_ADAPTER,
    &GROK_ADAPTER,
    &OMP_ADAPTER,
];

/// All built-in external source adapters in deterministic registration order.
pub fn registered_adapters() -> &'static [&'static dyn ExternalSourceAdapter] {
    &REGISTERED_ADAPTERS
}

const MAX_CONFIG_FILE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_SESSION_FILE_BYTES: u64 = 2 * 1024 * 1024 * 1024;
pub(crate) const MAX_TOOL_OUTPUT_SNIPPET_CHARS: usize = 600;

const CREDENTIAL_QUERY_KEYS: &[&str] = &[
    "key",
    "api_key",
    "apikey",
    "token",
    "access_token",
    "auth",
    "secret",
    "password",
    "passwd",
    "sig",
    "signature",
    "bearer",
    "client_secret",
    "credential",
    "pat",
    "jwt",
];

pub(crate) fn discover_all(
    node_did: &str,
    roots: &ImportRoots,
    options: &ImportOptions,
    cursors: &BTreeMap<String, StoredCursor>,
) -> DiscoveredBundle {
    discover_with_adapters(registered_adapters(), node_did, roots, options, cursors)
}

/// Run discovery using an explicit slice of [`ExternalSourceAdapter`]s.
pub fn discover_with_adapters(
    adapters: &[&dyn ExternalSourceAdapter],
    node_did: &str,
    roots: &ImportRoots,
    options: &ImportOptions,
    cursors: &BTreeMap<String, StoredCursor>,
) -> DiscoveredBundle {
    let mut bundle = DiscoveredBundle {
        env_items: Vec::new(),
        sessions: Vec::new(),
        skipped: Vec::new(),
        warnings: Vec::new(),
        unchanged_cursors: 0,
    };
    let cursors_by_session = index_cursors_by_session(cursors);
    let selected: BTreeSet<ExternalSource> = options.sources.iter().copied().collect();
    let ctx = DiscoveryContext {
        node_did,
        roots,
        options,
        cursors,
        cursors_by_session: &cursors_by_session,
    };
    for adapter in adapters {
        if selected.contains(&adapter.source()) {
            adapter.discover(&ctx, &mut bundle);
        }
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

pub(crate) fn index_cursors_by_session(
    cursors: &BTreeMap<String, StoredCursor>,
) -> RapidHashMap<String, StoredCursor> {
    let mut map = RapidHashMap::default();
    for cursor in cursors.values() {
        if let Some(sid) = cursor.session_id.as_deref() {
            map.insert(sid.to_owned(), cursor.clone());
        }
    }
    map
}

pub(crate) fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|meta| meta.file_type().is_symlink())
        .unwrap_or(false)
}

pub(crate) fn resolve_bounded_file(root: Option<&Path>, path: &Path) -> Option<PathBuf> {
    if is_secret_path(path) || is_symlink(path) {
        return None;
    }
    let canonical = fs::canonicalize(path).ok()?;
    if is_secret_path(&canonical) {
        return None;
    }
    if let Some(root_dir) = root {
        let canonical_root = fs::canonicalize(root_dir).ok()?;
        if !canonical.starts_with(&canonical_root) {
            return None;
        }
    }
    Some(canonical)
}

pub(crate) fn resolve_bounded_dir(root: &Path, dir: &Path) -> Option<PathBuf> {
    if is_secret_path(dir) || is_symlink(dir) {
        return None;
    }
    let canonical = fs::canonicalize(dir).ok()?;
    if is_secret_path(&canonical) {
        return None;
    }
    let canonical_root = fs::canonicalize(root).ok()?;
    if !canonical.starts_with(&canonical_root) {
        return None;
    }
    canonical.is_dir().then_some(canonical)
}

pub(crate) enum SafeFileStat {
    Ok { mtime_ms: i64, byte_len: i64 },
    TooLarge,
    Unavailable,
}

pub(crate) fn stat_safe_file(root: Option<&Path>, path: &Path) -> SafeFileStat {
    let Some(canonical) = resolve_bounded_file(root, path) else {
        return SafeFileStat::Unavailable;
    };
    let Ok(meta) = fs::metadata(&canonical) else {
        return SafeFileStat::Unavailable;
    };
    if !meta.is_file() {
        return SafeFileStat::Unavailable;
    }
    if meta.len() > MAX_SESSION_FILE_BYTES {
        return SafeFileStat::TooLarge;
    }
    let mtime_ms = meta
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|dur| dur.as_millis() as i64)
        .unwrap_or(0);
    let byte_len = i64::try_from(meta.len()).unwrap_or(i64::MAX);
    SafeFileStat::Ok { mtime_ms, byte_len }
}

pub(crate) struct StreamedSessionMeta {
    pub mtime_ms: i64,
    pub byte_len: i64,
    pub content_hash: String,
    pub prefix_hash_at_cursor: Option<String>,
    pub whole_file_digest: Option<SourceDigest>,
}

pub(crate) fn cursor_prefix_len(
    cursor_key: &str,
    session_id: Option<&str>,
    cursors: &BTreeMap<String, StoredCursor>,
    cursors_by_session: &RapidHashMap<String, StoredCursor>,
) -> Option<usize> {
    let cursor = cursors
        .get(cursor_key)
        .or_else(|| session_id.and_then(|sid| cursors_by_session.get(sid)))?;
    let stored_len = usize::try_from(cursor.last_byte_offset).ok()?;
    (stored_len > 0).then_some(stored_len)
}

pub(crate) fn stream_safe_lines<F>(
    root: Option<&Path>,
    path: &Path,
    prefix_len: Option<usize>,
    on_line: F,
) -> Option<StreamedSessionMeta>
where
    F: FnMut(usize, &str) -> bool,
{
    stream_lines_outside_slot(root, path, prefix_len, |_| false, on_line)
}

/// [`stream_safe_lines`] for a source that rewrites a first line in place: when
/// `is_slot` names that line, the content digests leave it out, and a source a
/// cursor already covers also reports the digests of every byte.
pub(crate) fn stream_lines_outside_slot<F>(
    root: Option<&Path>,
    path: &Path,
    prefix_len: Option<usize>,
    is_slot: fn(&[u8]) -> bool,
    mut on_line: F,
) -> Option<StreamedSessionMeta>
where
    F: FnMut(usize, &str) -> bool,
{
    let canonical = resolve_bounded_file(root, path)?;
    let meta = fs::metadata(&canonical).ok()?;
    if !meta.is_file() || meta.len() > MAX_SESSION_FILE_BYTES {
        return None;
    }
    let mtime_ms = meta
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|dur| dur.as_millis() as i64)
        .unwrap_or(0);
    let file = fs::File::open(&canonical).ok()?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut full_hasher = Sha256::new();
    let mut prefix_hash: Option<String> = None;
    let mut whole_hasher: Option<Sha256> = None;
    let mut whole_prefix_hash: Option<String> = None;
    let mut bytes_read: usize = 0;
    let mut line_idx: usize = 0;
    let mut buf = Vec::with_capacity(8 * 1024);

    loop {
        buf.clear();
        let read = reader.read_until(b'\n', &mut buf).ok()?;
        if read == 0 {
            break;
        }
        if bytes_read.saturating_add(read) as u64 > MAX_SESSION_FILE_BYTES {
            return None;
        }
        let slot = line_idx == 0 && is_slot(&buf);
        if slot && prefix_len.is_some() {
            whole_hasher = Some(Sha256::new());
        }
        if let Some(target_len) = prefix_len {
            if prefix_hash.is_none() && bytes_read < target_len {
                let remaining = target_len - bytes_read;
                if remaining <= read {
                    let head = &buf[..remaining];
                    let content_head = if slot { &[][..] } else { head };
                    prefix_hash = Some(digest_with(full_hasher.clone(), content_head));
                    whole_prefix_hash =
                        whole_hasher.clone().map(|hasher| digest_with(hasher, head));
                }
            }
        }
        if !slot {
            full_hasher.update(&buf);
        }
        if let Some(hasher) = &mut whole_hasher {
            hasher.update(&buf);
        }
        bytes_read += read;

        let line = String::from_utf8_lossy(&buf);
        if !on_line(line_idx, &line) {
            return None;
        }
        line_idx += 1;
    }

    let content_hash = digest_to_hex(&full_hasher.finalize());
    let within = prefix_len.is_some_and(|target| target > 0 && target < bytes_read);
    let whole_file_digest = whole_hasher.map(|hasher| SourceDigest {
        content_hash: digest_to_hex(&hasher.finalize()),
        prefix_hash_at_cursor: whole_prefix_hash.filter(|_| within),
    });
    let byte_len = i64::try_from(bytes_read).unwrap_or(i64::MAX);
    Some(StreamedSessionMeta {
        mtime_ms,
        byte_len,
        content_hash,
        prefix_hash_at_cursor: prefix_hash.filter(|_| within),
        whole_file_digest,
    })
}

fn digest_with(mut hasher: Sha256, tail: &[u8]) -> String {
    hasher.update(tail);
    digest_to_hex(&hasher.finalize())
}

fn digest_to_hex(digest: &[u8]) -> String {
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

pub(crate) fn cursor_stat_unchanged(
    cursors: &BTreeMap<String, StoredCursor>,
    cursor_key: &str,
    mtime_ms: i64,
    byte_len: i64,
    options: &ImportOptions,
) -> bool {
    if options.project_filter.is_some() || options.since.is_some() {
        return false;
    }
    let Some(cursor) = cursors.get(cursor_key) else {
        return false;
    };
    stat_may_skip(
        cursor.status,
        cursor.last_mtime_ms == mtime_ms,
        cursor.last_byte_offset == byte_len,
        cursor.include_tool_outputs != options.include_tool_outputs,
        options.force,
    )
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
) -> bool {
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
    let mut imported_owner_by_session: BTreeMap<&str, &StoredCursor> = BTreeMap::new();
    for cursor in cursors.values() {
        if cursor.status == CursorStatus::Imported {
            if let Some(sid) = cursor.session_id.as_deref() {
                imported_owner_by_session.insert(sid, cursor);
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
    let mut kept = Vec::with_capacity(sessions.len());
    for mut session in sessions.drain(..) {
        if let Some(owner) = imported_owner_by_session.get(session.session_id.as_str()) {
            if owner.cursor_key != session.cursor_key {
                if Path::new(&owner.source_path).exists() {
                    skipped.push(SkippedItem {
                        source: session.source,
                        kind: "session".to_owned(),
                        path: session.source_path,
                        reason: "duplicate_session_id".to_owned(),
                    });
                    continue;
                }
                session.cursor_key = owner.cursor_key.clone();
            }
        }
        if seen.insert(session.session_id.clone()) {
            kept.push(session);
        } else {
            skipped.push(SkippedItem {
                source: session.source,
                kind: "session".to_owned(),
                path: session.source_path,
                reason: "duplicate_session_id".to_owned(),
            });
        }
    }
    *sessions = kept;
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

pub(crate) fn read_safe_text(root: Option<&Path>, path: &Path, max_bytes: u64) -> Option<String> {
    let canonical = resolve_bounded_file(root, path)?;
    let meta = fs::metadata(&canonical).ok()?;
    if !meta.is_file() || meta.len() > max_bytes {
        return None;
    }
    let file = fs::File::open(&canonical).ok()?;
    let mut content = String::new();
    file.take(max_bytes + 1).read_to_string(&mut content).ok()?;
    Some(content)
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

pub(crate) fn strip_xml_blocks(raw: &str, tags: &[(&str, &str)]) -> String {
    let mut out = raw.to_owned();
    for (open, close) in tags {
        while let Some(start) = out.find(open) {
            if let Some(rel_end) = out[start..].find(close) {
                let end = start + rel_end + close.len();
                out.replace_range(start..end, "");
            } else {
                out.truncate(start);
                break;
            }
        }
    }
    out
}

pub(crate) fn unwrap_xml_tag(raw: &str, tag_name: &str) -> String {
    let open_prefix = format!("<{tag_name}");
    let close_tag = format!("</{tag_name}>");
    let mut out = raw.to_owned();
    let mut search_from = 0usize;
    while let Some(rel_start) = out[search_from..].find(&open_prefix) {
        let start = search_from + rel_start;
        let after_prefix = start + open_prefix.len();
        let next_byte = out.as_bytes().get(after_prefix).copied();
        let is_tag_boundary = matches!(next_byte, Some(b'>' | b' ' | b'\t' | b'\n' | b'\r'));
        if !is_tag_boundary {
            search_from = after_prefix;
            continue;
        }
        let Some(rel_gt) = out[after_prefix..].find('>') else {
            break;
        };
        let open_end = after_prefix + rel_gt + 1;
        out.replace_range(start..open_end, "");
        search_from = start;
    }
    out = out.replace(&close_tag, "");
    out
}

pub(crate) fn sanitize_tool_arg(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Ok(parsed) = url::Url::parse(trimmed) {
        if matches!(parsed.scheme(), "http" | "https") {
            let host = parsed.host_str().unwrap_or("");
            let path = parsed.path();
            return truncate_chars(&format!("{}://{host}{path}", parsed.scheme()), 120);
        }
    }
    let mut tokens: Vec<String> = Vec::new();
    let mut redact_next = false;
    let mut allow_auth_scheme = false;
    for token in trimmed.split_whitespace() {
        let stripped = token.trim_matches(|ch| matches!(ch, '\'' | '"'));
        let lower = stripped.to_ascii_lowercase();
        if redact_next {
            if allow_auth_scheme
                && matches!(
                    lower.as_str(),
                    "basic" | "bearer" | "digest" | "token" | "apikey" | "aws4-hmac-sha256"
                )
            {
                tokens.push(stripped.to_owned());
                allow_auth_scheme = false;
                continue;
            }
            tokens.push("[redacted]".to_owned());
            redact_next = false;
            allow_auth_scheme = false;
            continue;
        }
        if let Some((header, rest)) = stripped.split_once(':') {
            let header_lower = header.trim().to_ascii_lowercase();
            if matches!(
                header_lower.as_str(),
                "authorization" | "proxy-authorization" | "x-api-key" | "x-auth-token"
            ) {
                tokens.push(format!("{header}:"));
                let rest_trimmed = rest.trim();
                if rest_trimmed.is_empty() {
                    redact_next = true;
                    allow_auth_scheme = header_lower.contains("authorization");
                } else {
                    let rest_lower = rest_trimmed.to_ascii_lowercase();
                    if header_lower.contains("authorization")
                        && matches!(
                            rest_lower.as_str(),
                            "basic" | "bearer" | "digest" | "token" | "apikey"
                        )
                    {
                        tokens.push(rest_trimmed.to_owned());
                        redact_next = true;
                        allow_auth_scheme = false;
                    } else {
                        tokens.push("[redacted]".to_owned());
                    }
                }
                continue;
            }
        }
        if matches!(
            lower.as_str(),
            "bearer"
                | "basic"
                | "--token"
                | "--api-key"
                | "--password"
                | "--secret"
                | "-p"
                | "--authorization"
        ) {
            tokens.push(token.to_owned());
            redact_next = true;
            allow_auth_scheme = lower == "--authorization";
            continue;
        }
        if let Some((key, _)) = stripped.split_once('=') {
            let key_lower = key.to_ascii_lowercase();
            if key_lower.contains("token")
                || key_lower.contains("secret")
                || key_lower.contains("key")
                || key_lower.contains("pass")
                || key_lower.contains("auth")
            {
                tokens.push("[redacted]".to_owned());
                continue;
            }
        }
        if stripped.starts_with("sk-")
            || stripped.starts_with("ghp_")
            || stripped.starts_with("gho_")
            || stripped.starts_with("xoxb-")
            || stripped.starts_with("xoxp-")
            || stripped.starts_with("AIza")
            || (stripped.contains("://") && stripped.contains('@'))
        {
            tokens.push("[redacted]".to_owned());
            continue;
        }
        tokens.push(token.to_owned());
    }
    truncate_chars(&tokens.join(" "), 120)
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
    let exists = path.is_dir();
    let canonical = if exists {
        fs::canonicalize(&path).unwrap_or_else(|_| path.clone())
    } else {
        path.clone()
    };
    let resolved = canonical.to_string_lossy().into_owned();
    let path_class = if is_secret_path(&path) || is_secret_path(&canonical) {
        PathClass::Secret
    } else if is_ephemeral_project_path(trimmed) || is_ephemeral_project_path(&resolved) {
        PathClass::EphemeralTmp
    } else {
        PathClass::Normal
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
    node_did: &str,
    source: ExternalSource,
    skills_dir: &Path,
    bundle: &mut DiscoveredBundle,
) {
    if !skills_dir.is_dir() || is_symlink(skills_dir) {
        return;
    }
    let Ok(canonical_root) = fs::canonicalize(skills_dir) else {
        return;
    };
    let mut stack = vec![canonical_root.clone()];
    while let Some(dir) = stack.pop() {
        if is_secret_path(&dir) {
            record_secret_skip(source, &dir, bundle);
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
            if is_secret_path(&path) {
                record_secret_skip(source, &path, bundle);
                continue;
            }
            if is_symlink(&path) {
                bundle.skipped.push(SkippedItem {
                    source,
                    kind: "env".to_owned(),
                    path: path.to_string_lossy().into_owned(),
                    reason: "symlink_denied".to_owned(),
                });
                continue;
            }
            let Some(canonical_child) = resolve_bounded_dir(&canonical_root, &path) else {
                continue;
            };
            let skill_file = canonical_child.join("SKILL.md");
            if skill_file.exists() {
                if resolve_bounded_file(Some(&canonical_root), &skill_file).is_none() {
                    record_secret_skip(source, &skill_file, bundle);
                    continue;
                }
                let slug = slugify(&name_str);
                let skill_id = format!("imported-{}-{slug}", source.as_str());
                match load_skill_source(&canonical_child, &skill_id, node_did, |p| {
                    let located = Located::at(p, Intent::Existing)?;
                    let resolved = located.path();
                    anyhow::ensure!(
                        !is_secret_path(&resolved) && resolved.starts_with(&canonical_root),
                        "skill path escaped skills directory"
                    );
                    Ok(located)
                }) {
                    Ok(document) => {
                        bundle.env_items.push(DiscoveredEnvItem {
                            source,
                            path_class: PathClass::Normal,
                            entry_kind: EnvEntryKind::Skill,
                            source_path: skill_file.to_string_lossy().into_owned(),
                            payload: EnvPayload::Skill {
                                skill_id,
                                name: name_str.into_owned(),
                                document: Box::new(document),
                            },
                        });
                    }
                    Err(error) => {
                        bundle.warnings.push(format!(
                            "skipped skill '{}' ({}): {error:#}",
                            name_str,
                            skill_file.display()
                        ));
                    }
                }
            } else {
                stack.push(canonical_child);
            }
        }
    }
}

fn url_carries_credentials(url: &url::Url) -> bool {
    if !url.username().is_empty() || url.password().is_some() {
        return true;
    }
    url.query_pairs().any(|(key, _)| {
        let lower = key.to_ascii_lowercase();
        CREDENTIAL_QUERY_KEYS
            .iter()
            .any(|pattern| lower == *pattern || lower.ends_with(&format!("_{pattern}")))
    })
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
        if let Ok(parsed) = url::Url::parse(endpoint) {
            if matches!(parsed.scheme(), "http" | "https") {
                let service_id = format!("imported-{}-{}", source.as_str(), slugify(name));
                if url_carries_credentials(&parsed) {
                    let host = parsed.host_str().unwrap_or("<redacted>");
                    bundle.warnings.push(format!(
                        "skipped MCP '{name}' ({}://{host}): endpoint URL carries embedded credentials",
                        parsed.scheme()
                    ));
                    bundle.env_items.push(DiscoveredEnvItem {
                        source,
                        path_class: PathClass::Secret,
                        entry_kind: EnvEntryKind::McpHttp,
                        source_path: source_path.to_owned(),
                        payload: EnvPayload::McpService {
                            service_id,
                            endpoint: format!("{}://{host}", parsed.scheme()),
                            display_name: Some(name.to_owned()),
                            has_auth_headers: true,
                        },
                    });
                    return;
                }
                let has_auth_headers = obj
                    .get("headers")
                    .and_then(Value::as_object)
                    .is_some_and(|headers| !headers.is_empty());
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

pub(crate) fn read_config_text(root: Option<&Path>, path: &Path) -> Option<String> {
    read_safe_text(root, path, MAX_CONFIG_FILE_BYTES)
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
