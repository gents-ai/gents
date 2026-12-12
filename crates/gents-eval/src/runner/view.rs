use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::report::EvalReport;
use crate::runner::goal::GoalEntry;
use crate::runner::progress::LiveSnapshot;
use crate::Anchor;

use super::files::write_json_atomically;

pub const EVIDENCE_FILE: &str = "evidence.json";
pub const REPORT_FILE: &str = "report.json";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceRecord {
    pub evidence_digest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_agent: Option<super::subject_binding::SubjectAgent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evaluator_did: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_backend_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_profile_id: Option<String>,
    pub anchor: Anchor,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live: Option<LiveSnapshot>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub goal: Vec<GoalEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trial_scope: Option<super::executor::TrialScopeRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pooled: Option<super::cluster::PooledProvenance>,
}

pub fn read_evidence_record(trial_dir: &Path) -> Option<EvidenceRecord> {
    let bytes = std::fs::read(trial_dir.join(EVIDENCE_FILE)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub(crate) fn write_evidence_record(trial_dir: &Path, record: &EvidenceRecord) -> Result<()> {
    std::fs::create_dir_all(trial_dir)
        .with_context(|| format!("creating {}", trial_dir.display()))?;
    write_json_atomically(&trial_dir.join(EVIDENCE_FILE), record)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunView {
    pub written_at: String,
    pub pid: u32,
    pub report: EvalReport,
    pub trials: BTreeMap<String, EvidenceRecord>,
}

pub fn run_view(report: EvalReport, run_dir: &Path) -> RunView {
    let trials = report
        .cells
        .iter()
        .flat_map(|cell| &cell.slots)
        .filter_map(|slot| slot.latest.as_ref())
        .filter_map(|latest| {
            read_evidence_record(&run_dir.join("trials").join(&latest.trial_id))
                .map(|record| (latest.trial_id.clone(), record))
        })
        .collect();
    RunView {
        written_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        pid: std::process::id(),
        report,
        trials,
    }
}

pub fn read_run_view(run_dir: &Path) -> Option<RunView> {
    let bytes = std::fs::read(run_dir.join(REPORT_FILE)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub(crate) fn write_run_view(run_dir: &Path, view: &RunView) -> Result<()> {
    write_json_atomically(&run_dir.join(REPORT_FILE), view)
}
