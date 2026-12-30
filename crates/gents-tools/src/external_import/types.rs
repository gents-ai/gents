use std::collections::BTreeMap;
use std::path::PathBuf;

use gents_protocol::output::MessageRole;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::filter::{AdmissionDecision, EnvEntryKind, PathClass};
use super::watermark::SyncAction;

#[derive(Debug, Clone, thiserror::Error)]
pub enum ExternalImportError {
    #[error("{message}")]
    Refused { message: String },
    #[error("external import store operation failed: {message}")]
    Store { message: String },
    #[error("external import failed: {message}")]
    Failed { message: String },
}

impl ExternalImportError {
    pub fn refused(message: impl Into<String>) -> Self {
        Self::Refused {
            message: message.into(),
        }
    }

    pub fn store(error: &anyhow::Error) -> Self {
        Self::Store {
            message: format!("{error:#}"),
        }
    }

    pub fn failed(error: &anyhow::Error) -> Self {
        Self::Failed {
            message: format!("{error:#}"),
        }
    }
}

impl From<anyhow::Error> for ExternalImportError {
    fn from(error: anyhow::Error) -> Self {
        let cause: &(dyn std::error::Error + 'static) = error.as_ref();
        if let Some(import_err) = gents_protocol::error_chain::find_map_source(cause, |cause| {
            cause.downcast_ref::<ExternalImportError>()
        }) {
            return import_err.clone();
        }
        if gents_store::config_client::access_error(cause).is_some() {
            return Self::store(&error);
        }
        Self::failed(&error)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalSource {
    Claude,
    Codex,
    Agy,
    Grok,
    Omp,
}

impl ExternalSource {
    pub const ALL: [Self; 5] = [Self::Claude, Self::Codex, Self::Agy, Self::Grok, Self::Omp];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Agy => "agy",
            Self::Grok => "grok",
            Self::Omp => "omp",
        }
    }

    pub fn parse(value: &str) -> Result<Self, ExternalImportError> {
        match value.trim().to_ascii_lowercase().as_str() {
            "claude" | "claude-code" | "claude_code" => Ok(Self::Claude),
            "codex" => Ok(Self::Codex),
            "agy" | "antigravity" | "gemini" => Ok(Self::Agy),
            "grok" | "grok-cli" | "grok_cli" => Ok(Self::Grok),
            "omp" | "oh-my-pi" | "oh_my_pi" => Ok(Self::Omp),
            other => Err(ExternalImportError::refused(format!(
                "unknown external source '{other}'; expected one of: claude, codex, agy, grok, omp"
            ))),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ImportRoots {
    pub claude_dir: Option<PathBuf>,
    pub claude_json: Option<PathBuf>,
    pub codex_dir: Option<PathBuf>,
    pub agy_dir: Option<PathBuf>,
    pub gemini_config_dir: Option<PathBuf>,
    pub grok_dir: Option<PathBuf>,
    pub omp_dir: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra_roots: BTreeMap<String, PathBuf>,
}

impl ImportRoots {
    pub fn from_user_home() -> Self {
        let home = dirs::home_dir();
        let join = |rel: &str| home.as_ref().map(|base| base.join(rel));
        Self {
            claude_dir: join(".claude"),
            claude_json: join(".claude.json"),
            codex_dir: join(".codex"),
            agy_dir: join(".gemini/antigravity-cli"),
            gemini_config_dir: join(".gemini/config"),
            grok_dir: join(".grok"),
            omp_dir: join(".omp/agent"),
            extra_roots: BTreeMap::new(),
        }
    }

    pub fn root_for(&self, source: ExternalSource) -> Option<&std::path::Path> {
        match source {
            ExternalSource::Claude => self.claude_dir.as_deref(),
            ExternalSource::Codex => self.codex_dir.as_deref(),
            ExternalSource::Agy => self.agy_dir.as_deref(),
            ExternalSource::Grok => self.grok_dir.as_deref(),
            ExternalSource::Omp => self.omp_dir.as_deref(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportOptions {
    pub sources: Vec<ExternalSource>,
    pub include_env: bool,
    pub include_history: bool,
    pub include_tmp: bool,
    pub include_sidechains: bool,
    pub include_empty: bool,
    pub include_agents: bool,
    pub include_missing_roots: bool,
    pub include_tool_outputs: bool,
    pub archive_imported: bool,
    #[serde(default)]
    pub share_with_archive_workers: bool,
    pub force: bool,
    pub project_filter: Option<String>,
    pub since: Option<String>,
    pub max_sessions: Option<usize>,
}

impl Default for ImportOptions {
    fn default() -> Self {
        Self {
            sources: ExternalSource::ALL.to_vec(),
            include_env: true,
            include_history: true,
            include_tmp: false,
            include_sidechains: false,
            include_empty: false,
            include_agents: false,
            include_missing_roots: false,
            include_tool_outputs: false,
            archive_imported: true,
            share_with_archive_workers: false,
            force: false,
            project_filter: None,
            since: None,
            max_sessions: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredTurn {
    pub sequence: u32,
    pub role: MessageRole,
    pub native_id: String,
    pub created_at: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredInferenceCall {
    pub call_seq: u32,
    pub native_call_id: String,
    pub model_name: Option<String>,
    pub timestamp: String,
    pub usage: gents_protocol::usage::TokenUsage,
}

/// A source's digests: over all of it, and over it up to the stored cursor.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceDigest {
    pub content_hash: String,
    pub prefix_hash_at_cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredSession {
    pub source: ExternalSource,
    pub native_id: String,
    pub session_id: String,
    pub cursor_key: String,
    pub source_path: String,
    pub mtime_ms: i64,
    pub byte_len: i64,
    pub content_hash: String,
    pub prefix_hash_at_cursor: Option<String>,
    /// Set when the digests above leave out a slot the source rewrites in
    /// place: a cursor stored before they did holds these.
    #[serde(default)]
    pub whole_file_digest: Option<SourceDigest>,
    pub path_class: PathClass,
    pub project_path: Option<String>,
    pub repo_name: Option<String>,
    pub git_branch: Option<String>,
    pub title: Option<String>,
    pub parent_native_id: Option<String>,
    pub models: Vec<String>,
    pub reasoning_effort: Option<String>,
    pub service_tier: Option<String>,
    pub approval_policy: Option<String>,
    pub sandbox_mode: Option<String>,
    pub cli_version: Option<String>,
    pub originator: Option<String>,
    pub files_touched: Vec<String>,
    pub started_at: String,
    pub ended_at: String,
    pub turns: Vec<DiscoveredTurn>,
    #[serde(default)]
    pub inference_calls: Vec<DiscoveredInferenceCall>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EnvPayload {
    Skill {
        skill_id: String,
        name: String,
        document: Box<gents_documents::SkillDocument>,
    },
    WorkspaceRoot {
        root_path: String,
        display_name: Option<String>,
    },
    McpService {
        service_id: String,
        endpoint: String,
        display_name: Option<String>,
        has_auth_headers: bool,
    },
    StdioMcpNotice {
        name: String,
        command: String,
    },
    AgentContext {
        context_id: String,
        display_name: String,
        description: Option<String>,
        system_prompt: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredEnvItem {
    pub source: ExternalSource,
    pub path_class: PathClass,
    pub entry_kind: EnvEntryKind,
    pub source_path: String,
    pub payload: EnvPayload,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkippedItem {
    pub source: ExternalSource,
    pub kind: String,
    pub path: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlannedSession {
    pub source: ExternalSource,
    pub session_id: String,
    pub cursor_key: String,
    pub title: Option<String>,
    pub project_path: Option<String>,
    pub turn_count: usize,
    pub sync_action: SyncAction,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlannedEnvSummary {
    pub source: ExternalSource,
    pub kind: String,
    pub target_id: String,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportPreview {
    pub digest: String,
    pub sources_scanned: Vec<ExternalSource>,
    pub env_to_apply: Vec<PlannedEnvSummary>,
    pub sessions_to_import: usize,
    pub sessions_to_append: usize,
    pub sessions_to_reindex: usize,
    pub sessions_unchanged: usize,
    pub sample_sessions: Vec<PlannedSession>,
    pub skipped_counts: BTreeMap<String, usize>,
    pub skipped_samples: Vec<SkippedItem>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportApplyReport {
    pub digest: String,
    pub skills_imported: usize,
    pub workspace_roots_imported: usize,
    pub mcp_services_imported: usize,
    pub agent_contexts_imported: usize,
    pub sessions_imported: usize,
    pub sessions_appended: usize,
    pub sessions_reindexed: usize,
    pub sessions_unchanged: usize,
    pub messages_written: usize,
    pub inference_calls_written: usize,
    pub chunks_indexed: usize,
    pub skipped_counts: BTreeMap<String, usize>,
    pub warnings: Vec<String>,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncStatusReport {
    pub total_cursors: usize,
    pub by_source: BTreeMap<String, usize>,
    pub by_status: BTreeMap<String, usize>,
    pub latest_imported_at: Option<String>,
}

pub struct DiscoveredBundle {
    pub env_items: Vec<DiscoveredEnvItem>,
    pub sessions: Vec<DiscoveredSession>,
    pub skipped: Vec<SkippedItem>,
    pub warnings: Vec<String>,
    pub unchanged_cursors: usize,
}

pub(crate) fn decision_reason(decision: AdmissionDecision) -> &'static str {
    match decision {
        AdmissionDecision::Admit => "admit",
        AdmissionDecision::SkipEphemeral => "ephemeral_tmp",
        AdmissionDecision::SkipSidechain => "sidechain",
        AdmissionDecision::SkipEmpty => "empty",
        AdmissionDecision::SkipAgentOptIn => "agent_opt_in_required",
        AdmissionDecision::SkipMissingRoot => "missing_workspace_root",
        AdmissionDecision::SkipUnsupportedStdioMcp => "unsupported_stdio_mcp",
        AdmissionDecision::DenySecret => "secret_denied",
    }
}

pub(crate) fn env_summary(item: &DiscoveredEnvItem) -> PlannedEnvSummary {
    let (kind, target_id, note) = match &item.payload {
        EnvPayload::Skill { skill_id, name, .. } => (
            "skill".to_owned(),
            skill_id.clone(),
            Some(format!("skill '{name}'")),
        ),
        EnvPayload::WorkspaceRoot { root_path, .. } => {
            ("workspace_root".to_owned(), root_path.clone(), None)
        }
        EnvPayload::McpService {
            service_id,
            endpoint,
            has_auth_headers,
            ..
        } => {
            (
                "mcp_service".to_owned(),
                service_id.clone(),
                Some(if *has_auth_headers {
                    format!("{endpoint} (inline auth headers omitted; configure credentials separately)")
                } else {
                    endpoint.clone()
                }),
            )
        }
        EnvPayload::StdioMcpNotice { name, command } => (
            "stdio_mcp".to_owned(),
            name.clone(),
            Some(format!("stdio command '{command}' not supported in core")),
        ),
        EnvPayload::AgentContext {
            context_id,
            display_name,
            ..
        } => (
            "agent_context".to_owned(),
            context_id.clone(),
            Some(display_name.clone()),
        ),
    };
    PlannedEnvSummary {
        source: item.source,
        kind,
        target_id,
        note,
    }
}

pub(crate) fn preview_plan_digest(
    env: &[DiscoveredEnvItem],
    sessions: &[(&DiscoveredSession, SyncAction)],
    options: &ImportOptions,
) -> String {
    use sha2::{Digest as _, Sha256};
    let session_payloads: Vec<Value> = sessions
        .iter()
        .map(|(session, action)| {
            serde_json::json!({
                "source": session.source,
                "session_id": session.session_id,
                "cursor_key": session.cursor_key,
                "content_hash": session.content_hash,
                "sync_action": action,
                "project_path": session.project_path,
                "title": session.title,
            })
        })
        .collect();
    let canonical = serde_json::json!({
        "options": options,
        "env": env,
        "sessions": session_payloads,
    });
    let bytes = serde_json::to_vec(&canonical).unwrap_or_default();
    let digest = Sha256::digest(&bytes);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

pub(crate) fn to_value<T>(value: &T) -> Result<Value, ExternalImportError>
where
    T: Serialize,
{
    serde_json::to_value(value).map_err(|error| ExternalImportError::failed(&error.into()))
}
