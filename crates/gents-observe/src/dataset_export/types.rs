use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Lean `Observe.DatasetExport.ExportRowDecision`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportRowDecision {
    EmitClean,
    EmitRedacted,
    HoldBack,
    RefuseUnscanned,
}

impl ExportRowDecision {
    pub fn may_emit(self) -> bool {
        matches!(self, Self::EmitClean | Self::EmitRedacted)
    }
}

/// Lean `Observe.DatasetExport.SessionEligibility`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionEligibility {
    Eligible,
    SkipSourceMismatch,
    SkipArchived,
    SkipTooFewTurns,
    SkipUnverified,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportSource {
    Native,
    Claude,
    Codex,
    Agy,
    Grok,
    Omp,
}

impl ExportSource {
    pub const ALL: [ExportSource; 6] = [
        ExportSource::Native,
        ExportSource::Claude,
        ExportSource::Codex,
        ExportSource::Agy,
        ExportSource::Grok,
        ExportSource::Omp,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Agy => "agy",
            Self::Grok => "grok",
            Self::Omp => "omp",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, DatasetExportError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "native" | "gents" => Ok(Self::Native),
            "claude" | "claude-code" | "claude_code" => Ok(Self::Claude),
            "codex" => Ok(Self::Codex),
            "agy" | "antigravity" => Ok(Self::Agy),
            "grok" | "grok-cli" | "grok_cli" => Ok(Self::Grok),
            "omp" | "oh-my-pi" | "oh_my_pi" => Ok(Self::Omp),
            other => Err(DatasetExportError::InvalidSource(other.to_owned())),
        }
    }
}

#[derive(Debug, Clone)]
pub struct DatasetExportOptions {
    pub sources: Vec<ExportSource>,
    pub tags: Vec<String>,
    pub model: Option<String>,
    pub project: Option<String>,
    pub since: Option<String>,
    pub until: Option<String>,
    pub agent_did: Option<String>,
    pub min_turns: usize,
    pub only_verified: bool,
    pub include_archived: bool,
    pub include_reasoning: bool,
    pub include_tool_calls: bool,
    pub limit: Option<usize>,
    pub dry_run: bool,
}

impl Default for DatasetExportOptions {
    fn default() -> Self {
        Self {
            sources: Vec::new(),
            tags: Vec::new(),
            model: None,
            project: None,
            since: None,
            until: None,
            agent_did: None,
            min_turns: 1,
            only_verified: false,
            include_archived: true,
            include_reasoning: false,
            include_tool_calls: true,
            limit: None,
            dry_run: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatasetToolFunction {
    pub name: String,
    pub arguments: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatasetToolCall {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub function: DatasetToolFunction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatasetMessage {
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<DatasetToolCall>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatasetRowMetadata {
    pub session_id: String,
    pub agent_did: String,
    pub source: String,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git_branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    pub turns: usize,
    pub verified: bool,
    pub redacted: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub redaction_counts: BTreeMap<String, usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatasetRow {
    pub messages: Vec<DatasetMessage>,
    pub metadata: DatasetRowMetadata,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldBackSession {
    pub session_id: String,
    pub source: String,
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkipBreakdown {
    pub source_mismatch: usize,
    pub archived: usize,
    pub tag_mismatch: usize,
    pub model_mismatch: usize,
    pub project_mismatch: usize,
    pub time_range: usize,
    pub too_few_turns: usize,
    pub unverified: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatasetExportReport {
    pub dry_run: bool,
    pub sessions_scanned: usize,
    pub rows_emitted: usize,
    pub rows_clean: usize,
    pub rows_redacted: usize,
    pub rows_held_back: usize,
    pub messages_emitted: usize,
    pub by_source: BTreeMap<String, usize>,
    pub by_model: BTreeMap<String, usize>,
    pub redactions_by_kind: BTreeMap<String, usize>,
    pub skipped: SkipBreakdown,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub held_back: Vec<HeldBackSession>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dataset_card_path: Option<PathBuf>,
}

#[derive(Debug, Error)]
pub enum DatasetExportError {
    #[error("invalid export source {0:?}; expected native, claude, codex, agy, or grok")]
    InvalidSource(String),
    #[error("secret scanner unavailable; refusing to export unscanned dataset rows")]
    ScannerUnavailable,
    #[error("store query failed: {0}")]
    Store(#[from] anyhow::Error),
    #[error("I/O error writing dataset export: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),
}
