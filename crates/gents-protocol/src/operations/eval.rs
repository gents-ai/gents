use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const EVAL_CATALOG_PATH: &str = "/eval/catalog";
pub const EVAL_CASE_DETAIL_PATH: &str = "/eval/definitions/{definition_id}/cases/{case_id}";
pub const EVAL_LAUNCH_PATH: &str = "/eval/launch";
pub const EVAL_LAUNCH_BATCH_PATH: &str = "/eval/launch-batch";
pub const EVAL_CANCEL_PATH: &str = "/eval/cancel";
pub const EVAL_RUNS_PATH: &str = "/eval/runs";
pub const EVAL_RUN_DETAIL_PATH: &str = "/eval/runs/{run_id}";
pub const EVAL_RUN_STREAM_PATH: &str = "/eval/runs/{run_id}/stream";
pub const EVAL_TRIAL_DETAIL_PATH: &str = "/eval/runs/{run_id}/trials/{trial_id}";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub enum EvalSplitParam {
    Train,
    Validation,
    HeldOut,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub enum EvalLaunchScope {
    #[default]
    Auto,
    Pooled,
    Isolated,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(tag = "kind", rename_all = "snake_case"))]
pub enum EvalExecutionClass {
    Pooled,
    Isolated,
    MultiNode { nodes: u32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub enum EvalRunStatus {
    Running,
    Completed,
    Cancelled,
    Failed,
    Invalidated,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct EvalSplitCount {
    pub split: String,
    pub count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct EvalStagePreview {
    pub stage_id: String,
    pub kind: String,
    pub preview: String,
    pub acceptance_check_count: u32,
    pub development_check_count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct EvalCatalogCasePreview {
    pub case_id: String,
    pub split: String,
    pub execution_class: EvalExecutionClass,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub execution_class_reason: Option<String>,
    pub stage_count: u32,
    pub stage_previews: Vec<EvalStagePreview>,
    pub acceptance_check_count: u32,
    pub development_check_count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct EvalCatalogDefinitionSummary {
    pub definition_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub title: Option<String>,
    pub comparability_version: i64,
    pub tags: Vec<String>,
    pub host_bash: bool,
    pub case_count: u32,
    pub held_out_case_count: u32,
    pub splits: Vec<EvalSplitCount>,
    pub execution_class: EvalExecutionClass,
    pub cases: Vec<EvalCatalogCasePreview>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct EvalProfileOption {
    pub profile_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub display_name: Option<String>,
    pub backend_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub backend_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub provider_kind: Option<String>,
    pub model_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub auth_kind: Option<String>,
    pub uses_node_oauth: bool,
    pub oauth_accounts_ready: u32,
    pub enabled: bool,
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct EvalCatalogResponse {
    pub node_did: String,
    pub definitions: Vec<EvalCatalogDefinitionSummary>,
    pub profiles: Vec<EvalProfileOption>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct EvalCaseSeedDetail {
    pub collection: String,
    #[cfg_attr(feature = "typescript", ts(type = "unknown"))]
    pub document: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct EvalCaseCheckDetail {
    pub check: String,
    pub tier: String,
    pub weight: u32,
    #[cfg_attr(feature = "typescript", ts(type = "unknown"))]
    pub params: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct EvalCaseContinuationDetail {
    pub prompt: String,
    pub max: u32,
    pub until: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct EvalCaseStageDetail {
    pub stage_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub seed: Option<EvalCaseSeedDetail>,
    pub expect_fire: bool,
    pub settle: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub deadline_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub continuation: Option<EvalCaseContinuationDetail>,
    pub review_previous: bool,
    pub checks: Vec<EvalCaseCheckDetail>,
    #[cfg_attr(feature = "typescript", ts(type = "Array<unknown>"))]
    pub captures: Vec<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct EvalCaseDetailResponse {
    pub definition_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub definition_title: Option<String>,
    pub case_id: String,
    pub split: String,
    pub reducer: String,
    pub execution_class: EvalExecutionClass,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub execution_class_reason: Option<String>,
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(type = "unknown", optional = nullable))]
    pub definition_fixtures: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(type = "unknown", optional = nullable))]
    pub case_fixtures: Option<serde_json::Value>,
    pub goal: BTreeMap<String, u64>,
    pub stages: Vec<EvalCaseStageDetail>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct EvalLaunchCellRequest {
    pub cell_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub label: Option<String>,
    pub inference_profile_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub agent_slot: Option<String>,
}

fn default_trials_per_case() -> u32 {
    1
}

fn default_concurrency() -> u32 {
    1
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct EvalLaunchRequest {
    pub node_did: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub run_id: Option<String>,
    pub definition_id: String,
    pub split: EvalSplitParam,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub case_ids: Option<Vec<String>>,
    pub cells: Vec<EvalLaunchCellRequest>,
    #[serde(default)]
    pub scope: EvalLaunchScope,
    #[serde(default = "default_trials_per_case")]
    pub trials_per_case: u32,
    #[serde(default = "default_concurrency")]
    pub concurrency: u32,
    #[serde(default)]
    pub seed_base: i64,
    #[serde(default)]
    pub allow_node_oauth: bool,
    #[serde(default)]
    pub allow_host_bash: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct EvalLaunchReceipt {
    pub run_id: String,
    pub node_did: String,
    pub definition_id: String,
    pub status: EvalRunStatus,
    pub planned_slots: u32,
    pub scope: EvalLaunchScope,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct EvalBatchLaunchRequest {
    pub batch_id: String,
    pub runs: Vec<EvalLaunchRequest>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct EvalBatchLaunchReceipt {
    pub batch_id: String,
    pub runs: Vec<EvalLaunchReceipt>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct EvalCancelRequest {
    pub node_did: String,
    pub run_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct EvalCancelReceipt {
    pub run_id: String,
    pub node_did: String,
    pub cancelled: bool,
    pub was_active: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct EvalSlotCountsWire {
    pub planned: u32,
    pub scored: u32,
    pub passed: u32,
    pub failed: u32,
    pub not_evidence: u32,
    pub open: u32,
    pub abandoned: u32,
    pub unknown: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct EvalRunCellSummary {
    pub cell_id: String,
    pub label: String,
    pub inference_profile_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub model_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub headline_bp: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub output_tokens: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct EvalDivergenceWire {
    pub kind: String,
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub cell_id: Option<String>,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct EvalRunListItem {
    pub run_id: String,
    pub definition_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub definition_title: Option<String>,
    pub comparability_version: i64,
    pub split: String,
    pub created_at: String,
    pub status: EvalRunStatus,
    pub active: bool,
    pub slots: EvalSlotCountsWire,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub headline_bp: Option<u32>,
    pub cells: Vec<EvalRunCellSummary>,
    pub divergences: Vec<EvalDivergenceWire>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct EvalRunsListResponse {
    pub node_did: String,
    pub runs: Vec<EvalRunListItem>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct EvalRunDetailResponse {
    pub run_id: String,
    pub node_did: String,
    pub status: EvalRunStatus,
    pub active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(type = "unknown", optional = nullable))]
    pub view: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(type = "unknown", optional = nullable))]
    pub progress: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct EvalTrialVerdictWire {
    pub verdict_id: String,
    pub stage_id: String,
    pub check: String,
    pub tier: String,
    pub weight: u32,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub score_bp: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub provider_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct EvalTrialDetailResponse {
    pub run_id: String,
    pub trial_id: String,
    pub cell_id: String,
    pub case_id: String,
    pub trial_index: u32,
    pub attempt: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub outcome_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub score_bp: Option<u32>,
    pub verdicts: Vec<EvalTrialVerdictWire>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(type = "unknown", optional = nullable))]
    pub evidence: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(type = "unknown", optional = nullable))]
    pub transcript: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub transcript_unavailable_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub trial_home: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct EvalErrorBody {
    pub code: String,
    pub error: String,
}

#[derive(Debug, Error)]
pub enum EvalOperationError {
    #[error("{0}")]
    Unauthorized(String),
    #[error("request node_did {actual:?} does not match this runtime {expected:?}")]
    NodeMismatch { expected: String, actual: String },
    #[error("{0}")]
    RuntimeNotReady(String),
    #[error("host_bash is unconditionally refused over HTTP; run contained evals from the CLI")]
    HostBashRefused,
    #[error("{0}")]
    NodeOAuthRefused(String),
    #[error("case {case_id:?} in eval definition {definition_id:?} belongs to the held_out split and is refused by default")]
    HeldOutRefused {
        definition_id: String,
        case_id: String,
    },
    #[error("eval run {run_id:?} is already active")]
    DuplicateRunId { run_id: String },
    #[error("active eval run capacity reached ({active}/{max})")]
    CapacityExceeded { active: usize, max: usize },
    #[error("{0}")]
    InvalidRequest(String),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    FreezeRefused(String),
    #[error("{0}")]
    Internal(String),
}

impl EvalOperationError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Unauthorized(_) => "unauthorized",
            Self::NodeMismatch { .. } => "node_mismatch",
            Self::RuntimeNotReady(_) => "runtime_not_ready",
            Self::HostBashRefused => "host_bash_refused",
            Self::NodeOAuthRefused(_) => "node_oauth_refused",
            Self::HeldOutRefused { .. } => "held_out_refused",
            Self::DuplicateRunId { .. } => "duplicate_run_id",
            Self::CapacityExceeded { .. } => "capacity_exceeded",
            Self::InvalidRequest(_) => "invalid_request",
            Self::NotFound(_) => "not_found",
            Self::FreezeRefused(_) => "freeze_refused",
            Self::Internal(_) => "internal",
        }
    }

    pub fn body(&self) -> EvalErrorBody {
        EvalErrorBody {
            code: self.code().to_owned(),
            error: self.to_string(),
        }
    }
}
