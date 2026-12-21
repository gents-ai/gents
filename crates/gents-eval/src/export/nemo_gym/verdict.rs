use gents::eval::{classify, EvidenceClass, OutcomeKind, ProviderReason};
use gents_documents::EvalTier;
use gents_observe::observe::adapter_projection::ProjectionRedactionMode;
use serde_json::{json, Value};

use crate::export::{ExportRecord, ExportStage, ExportVerdict};
use crate::report::SlotClass;

/// Binary reward aligned with `SlotClass`; continuous `score_bp` stays only in
/// `test_results` because AutoFA treats `reward >= 0.5` as `is_correct`.
pub(super) fn binary_reward(class: SlotClass) -> Option<f64> {
    match class {
        SlotClass::Pass => Some(1.0),
        SlotClass::Fail => Some(0.0),
        SlotClass::NotEvidence | SlotClass::Unknown | SlotClass::Abandoned | SlotClass::Planned => {
            None
        }
    }
}

pub(super) fn evaluation_completed(class: SlotClass) -> bool {
    matches!(class, SlotClass::Pass | SlotClass::Fail)
}

pub(super) fn error_kind(record: &ExportRecord) -> Option<String> {
    if binary_reward(record.class).is_some() {
        return None;
    }
    let acceptance_verdicts = record.stages.iter().flat_map(|stage| {
        stage.verdicts.iter().filter(|verdict| {
            verdict.summary.tier == EvalTier::Acceptance && verdict.summary.weight > 0
        })
    });
    for target in [EvidenceClass::NotEvidence, EvidenceClass::Unknown] {
        if let Some(verdict) = acceptance_verdicts.clone().find(|verdict| {
            classify(verdict.summary.kind, verdict.summary.provider_reason) == target
        }) {
            return Some(format_outcome_kind(
                verdict.summary.kind,
                verdict.summary.provider_reason,
            ));
        }
    }
    for target in [EvidenceClass::NotEvidence, EvidenceClass::Unknown] {
        if let Some((kind, reason)) = record.stages.iter().find_map(|stage| {
            let kind = stage.completion.failure_kind?;
            (classify(kind, stage.completion.provider_reason) == target)
                .then_some((kind, stage.completion.provider_reason))
        }) {
            return Some(format_outcome_kind(kind, reason));
        }
    }
    Some(slot_class_slug(record.class).to_owned())
}

pub(super) fn slot_class_slug(class: SlotClass) -> &'static str {
    match class {
        SlotClass::Pass => "pass",
        SlotClass::Fail => "fail",
        SlotClass::Unknown => "unknown",
        SlotClass::NotEvidence => "not_evidence",
        SlotClass::Abandoned => "abandoned",
        SlotClass::Planned => "planned",
    }
}

pub(super) fn format_test_output(record: &ExportRecord) -> String {
    let redacted = record.redaction != ProjectionRedactionMode::Full;
    let mut lines = Vec::new();
    let score_label = record
        .score_bp
        .map(|bp| bp.to_string())
        .unwrap_or_else(|| "none".to_owned());
    lines.push(format!(
        "class={} score_bp={}",
        slot_class_slug(record.class),
        score_label
    ));
    for stage in &record.stages {
        lines.push(stage_header(stage));
        for verdict in &stage.verdicts {
            append_verdict_lines(verdict, redacted, &mut lines);
        }
    }
    if let Some(error) = record.transcript_error.as_deref() {
        if redacted {
            lines.push("transcript_error: [redacted]".to_owned());
        } else {
            lines.push(format!("transcript_error: {error}"));
        }
    }
    lines.join("\n")
}

pub(super) fn build_test_results(record: &ExportRecord) -> Value {
    let redacted = record.redaction != ProjectionRedactionMode::Full;
    let stages: Vec<Value> = record
        .stages
        .iter()
        .map(|stage| {
            let verdicts: Vec<Value> = stage
                .verdicts
                .iter()
                .map(|verdict| {
                    let mut entry = serde_json::Map::new();
                    entry.insert("verdict_id".to_owned(), json!(verdict.summary.verdict_id));
                    entry.insert("check".to_owned(), json!(verdict.summary.check));
                    entry.insert("tier".to_owned(), json!(verdict.summary.tier));
                    entry.insert("kind".to_owned(), json!(verdict.summary.kind.as_str()));
                    if let Some(reason) = verdict.summary.provider_reason {
                        entry.insert("provider_reason".to_owned(), json!(reason.as_str()));
                    }
                    entry.insert("score_bp".to_owned(), json!(verdict.summary.score_bp));
                    entry.insert("weight".to_owned(), json!(verdict.summary.weight));
                    if let Some(code) = verdict.summary.reason_code.as_deref() {
                        entry.insert("reason_code".to_owned(), json!(code));
                    }
                    if !redacted {
                        if let Some(detail) = verdict.summary.detail.as_deref() {
                            entry.insert("detail".to_owned(), json!(detail));
                        }
                        if !verdict.raw.is_null() {
                            entry.insert("raw".to_owned(), verdict.raw.clone());
                        }
                        if let Some(feedback) = verdict.feedback.as_deref() {
                            entry.insert("feedback".to_owned(), json!(feedback));
                        }
                    }
                    Value::Object(entry)
                })
                .collect();
            json!({
                "stage_id": stage.completion.stage_id,
                "terminal_state": stage.completion.terminal_state.map(|state| state.as_str()),
                "failure_kind": stage.completion.failure_kind.map(OutcomeKind::as_str),
                "provider_reason": stage.completion.provider_reason.map(ProviderReason::as_str),
                "verdicts": verdicts,
            })
        })
        .collect();
    json!({
        "class": slot_class_slug(record.class),
        "score_bp": record.score_bp,
        "stages": stages,
    })
}

fn format_outcome_kind(kind: OutcomeKind, provider_reason: Option<ProviderReason>) -> String {
    match provider_reason {
        Some(reason) => format!("{}:{}", kind.as_str(), reason.as_str()),
        None => kind.as_str().to_owned(),
    }
}

fn stage_header(stage: &ExportStage) -> String {
    let mut parts = vec![format!("stage {}", stage.completion.stage_id)];
    if let Some(state) = stage.completion.terminal_state {
        parts.push(format!("state={}", state.as_str()));
    }
    if let Some(kind) = stage.completion.failure_kind {
        parts.push(format!(
            "failure={}",
            format_outcome_kind(kind, stage.completion.provider_reason)
        ));
    }
    parts.join(" ")
}

fn append_verdict_lines(verdict: &ExportVerdict, redacted: bool, lines: &mut Vec<String>) {
    let mut header = format!(
        "  - {} [{}]",
        verdict.summary.check,
        verdict.summary.kind.as_str()
    );
    if let Some(bp) = verdict.summary.score_bp {
        header.push_str(&format!(" score_bp={bp}"));
    }
    if let Some(code) = verdict.summary.reason_code.as_deref() {
        header.push_str(&format!(" reason={code}"));
    }
    if !redacted {
        if let Some(detail) = verdict.summary.detail.as_deref() {
            header.push_str(&format!(" detail={detail}"));
        }
    }
    lines.push(header);
    if redacted {
        return;
    }
    if let Some(unmet) = verdict.raw.get("unmet").and_then(Value::as_array) {
        for item in unmet {
            let text = match item {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            };
            lines.push(format!("    unmet: {text}"));
        }
    }
    if let Some(feedback) = verdict
        .feedback
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
    {
        lines.push(format!("    feedback: {feedback}"));
    }
}
