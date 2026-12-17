pub mod nemo_gym;

use gents::eval::{StageCompletion, TrialUsage, VerdictRecord};
use gents_documents::EvalSplit;
use gents_observe::observe::adapter_projection::ProjectionRedactionMode;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::report::{SlotClass, SlotScore, SlotVerdict};
use crate::runner::embedded::{StageTranscript, TokenUsage};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExportVerdict {
    #[serde(flatten)]
    pub summary: SlotVerdict,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub raw: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feedback: Option<String>,
}

impl ExportVerdict {
    pub fn from_slot_and_record(summary: SlotVerdict, record: Option<&VerdictRecord>) -> Self {
        Self {
            summary,
            raw: record.map(|item| item.raw.clone()).unwrap_or(Value::Null),
            feedback: record.and_then(|item| item.feedback.clone()),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ExportStage {
    #[serde(flatten)]
    pub completion: StageCompletion,
    pub verdicts: Vec<ExportVerdict>,
    pub transcript: Option<StageTranscript>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ExportRecord {
    pub run_id: String,
    pub definition_id: String,
    pub comparability_version: i64,
    pub split: EvalSplit,
    pub cell_id: String,
    pub case_id: String,
    pub trial_index: u32,
    pub trial_id: String,
    pub attempt: u32,
    pub class: SlotClass,
    pub score_bp: Option<u32>,
    pub counted: SlotScore,
    pub usage: TrialUsage,
    pub transcript_usage: Option<TokenUsage>,
    pub redaction: ProjectionRedactionMode,
    pub stages: Vec<ExportStage>,
    pub transcript_error: Option<String>,
}
