use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServedTarget {
    pub backend_id: String,
    pub model_name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SwitchReasonKind {
    UsageLimit,
    TargetChanged,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwitchReason {
    pub kind: SwitchReasonKind,
    pub backend_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServedTurn {
    pub request_id: String,
    pub backend_id: String,
    pub model_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub switched_from: Option<ServedTarget>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub switch_reason: Option<SwitchReason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
}
