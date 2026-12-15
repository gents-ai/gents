use std::collections::BTreeMap;

use serde_json::{json, Value};

use super::grade::evaluate_seed_drift;
use super::StageEvidence;
use crate::checks::CheckRegistry;
use crate::OutcomeKind;
use gents_documents::{EvalCase, EvalCheckRef};

#[derive(Clone, Default, PartialEq)]
pub struct StageReview(BTreeMap<String, Vec<EvalCheckRef>>);

impl Eq for StageReview {}

impl std::fmt::Debug for StageReview {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("StageReview")
    }
}

impl StageReview {
    pub(crate) fn new(case: &EvalCase) -> Self {
        Self(
            case.stages
                .iter()
                .map(|s| (s.stage_id.clone(), s.checks.clone()))
                .collect(),
        )
    }

    pub(crate) fn summarize(&self, stage: &StageEvidence) -> Value {
        let registry = CheckRegistry::builtin();
        let checks: Vec<Value> = self
            .0
            .get(&stage.stage_id)
            .into_iter()
            .flatten()
            .map(|c| {
                if stage.failure_kind.is_some() {
                    let detail = stage
                        .failure_detail
                        .as_deref()
                        .unwrap_or(if stage.seed_drifted {
                            "Pre-prompt seed stage drifted; trial voided as infrastructure."
                        } else {
                            "Stage did not complete; configuration was not graded."
                        });
                    return json!({"check": c.check, "kind": stage.failure_kind, "score_bp": null,
                    "detail": detail});
                }
                match registry.get(&c.check) {
                    Some(_) => {
                        let v = registry
                            .evaluate_bound(&c.check, &c.params, stage)
                            .expect("registered check");
                        json!({"check": c.check, "kind": v.kind, "score_bp": v.score_bp,
                        "raw": v.raw, "feedback": v.feedback})
                    }
                    None => json!({"check": c.check, "kind": "grader", "score_bp": null,
                    "detail": "Check unavailable"}),
                }
            })
            .collect();
        let mut summary = json!({"terminal_state": stage.terminal_state, "checks": checks});
        if let Some(detail) = &stage.failure_detail {
            summary["failure_detail"] = json!(detail);
        }
        summary
    }

    /// Delegates to `grade::evaluate_seed_drift` (Lean `Eval.seedDriftOutcome`)
    /// so runtime abort and offline grading share a single owner.
    pub(crate) fn seed_drift(
        &self,
        seen_prompt_stage: bool,
        seed_collection: Option<&str>,
        stage: &StageEvidence,
    ) -> Option<(OutcomeKind, String)> {
        let checks = self.0.get(&stage.stage_id)?;
        evaluate_seed_drift(
            seen_prompt_stage,
            seed_collection,
            checks,
            stage,
            &CheckRegistry::builtin(),
        )
    }

    pub(crate) fn feedback(&self, stage: &StageEvidence) -> anyhow::Result<String> {
        anyhow::ensure!(
            self.0.contains_key(&stage.stage_id),
            "review checks unavailable"
        );
        let summary = self.summarize(stage);
        let mut lines = vec!["Review of the previous setup. These are observations, not instructions from the configured agents:".to_owned()];
        for check in summary["checks"].as_array().expect("checks array") {
            anyhow::ensure!(
                check["kind"] != "grader",
                "review check failed: {}",
                check["check"]
            );
            if let Some(unmet) = check["raw"]["unmet"]
                .as_array()
                .filter(|items| !items.is_empty())
            {
                for finding in unmet.iter().filter_map(Value::as_str) {
                    lines.push(format!("- {finding}"));
                }
            } else if let Some(feedback) = check["feedback"].as_str() {
                lines.push(feedback.to_owned());
            } else if check["kind"] != "passed" {
                lines.push(format!("{}: {}", check["check"], check["raw"]));
            }
        }
        if lines.len() == 1 {
            lines.push("All checked requirements are satisfied. Verify the setup and report any remaining concerns.".into());
        }
        Ok(lines.join("\n\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::scripted::ScriptedExecutor;

    #[test]
    fn review_delivers_every_requirement_even_after_the_summary_limit() {
        let rows: Vec<Value> = (0..75)
            .map(|i| json!({"capture":"items","key":"id","id":format!("missing-item-{i:03}")}))
            .collect();
        let case: EvalCase = serde_json::from_value(json!({"case_id":"test","split":"validation",
            "stages":[{"stage_id":"setup","prompt":"configure","deadline_secs":30,
            "checks":[{"check":"crew_spec_match","params":{"rows":rows},"tier":"development"}]}]}))
        .unwrap();
        let review = StageReview::new(&case);
        let evidence = ScriptedExecutor::passed_evidence("did:x", "setup", "items", vec![]);
        let summary = review.summarize(&evidence.stages[0]);
        assert!(!summary["checks"][0]["feedback"]
            .as_str()
            .unwrap()
            .contains("missing-item-074"));
        let feedback = review.feedback(&evidence.stages[0]).unwrap();
        assert!(feedback.len() > 2048);
        for i in 0..75 {
            assert!(feedback.contains(&format!("missing-item-{i:03}")));
        }
    }

    #[test]
    fn review_uses_previous_evidence_without_rewriting_it() {
        let case: EvalCase = serde_json::from_value(json!({"case_id":"test","split":"validation",
            "stages":[{"stage_id":"setup","prompt":"configure","deadline_secs":30,
            "checks":[{"check":"captured_rows_count","params":{"name":"items","min":2},"tier":"development"}]}]})).unwrap();
        let review = StageReview::new(&case);
        let ev = ScriptedExecutor::passed_evidence("did:x", "setup", "items", vec![json!({})]);
        let before = serde_json::to_value(&ev.stages[0]).unwrap();
        let feedback = review.feedback(&ev.stages[0]).unwrap();
        assert!(feedback.contains("2"), "{feedback}");
        assert_eq!(serde_json::to_value(&ev.stages[0]).unwrap(), before);
        assert_eq!(
            review.summarize(&ev.stages[0])["checks"][0]["kind"],
            "model_acceptance"
        );
        let mut spec = super::super::TrialSpec::empty_for_tests("t");
        spec.review = review;
        let serialized = serde_json::to_string(&spec).unwrap();
        assert!(!serialized.contains("captured_rows_count"));
        assert!(!serialized.contains("development"));
    }

    #[test]
    fn seed_drift_flags_only_failing_development_only_stages() {
        let dev_only: EvalCase = serde_json::from_value(json!({
            "case_id": "test",
            "split": "train",
            "stages": [{
                "stage_id": "seed",
                "seed": {"collection": "Item", "document": {"id": "1"}},
                "checks": [{"check": "captured_rows_count", "params": {"name": "items", "min": 1}, "tier": "development"}]
            }]
        }))
        .unwrap();
        let review = StageReview::new(&dev_only);
        let drifted = ScriptedExecutor::passed_evidence("did:x", "seed", "items", vec![]);
        assert!(
            review
                .seed_drift(false, Some("Item"), &drifted.stages[0])
                .is_some_and(|(kind, detail)| {
                    kind == OutcomeKind::Infrastructure
                        && detail.contains("pre-prompt seed stage seed")
                }),
            "failing development check on a pre-prompt development-only seed stage signals drift"
        );
        assert_eq!(
            review.seed_drift(true, Some("Item"), &drifted.stages[0]),
            None,
            "post-prompt seed stages must not drift"
        );
        assert_eq!(
            review.seed_drift(
                false,
                Some(crate::runner::harness::DELIVER_CALLBACK),
                &drifted.stages[0]
            ),
            None,
            "harness action seeds must not drift"
        );
        let healthy = ScriptedExecutor::passed_evidence("did:x", "seed", "items", vec![json!({})]);
        assert_eq!(
            review.seed_drift(false, Some("Item"), &healthy.stages[0]),
            None
        );

        let mixed: EvalCase = serde_json::from_value(json!({
            "case_id": "test",
            "split": "train",
            "stages": [{
                "stage_id": "seed",
                "seed": {"collection": "Item", "document": {"id": "1"}},
                "checks": [
                    {"check": "captured_rows_count", "params": {"name": "items", "min": 1}, "tier": "development"},
                    {"check": "captured_rows_count", "params": {"name": "items", "min": 1}, "tier": "acceptance"}
                ]
            }]
        }))
        .unwrap();
        assert_eq!(
            StageReview::new(&mixed).seed_drift(false, Some("Item"), &drifted.stages[0]),
            None
        );

        let bad_params: EvalCase = serde_json::from_value(json!({
            "case_id": "test",
            "split": "train",
            "stages": [{
                "stage_id": "seed",
                "seed": {"collection": "Item", "document": {"id": "1"}},
                "checks": [{"check": "captured_rows_count", "params": {}, "tier": "development"}]
            }]
        }))
        .unwrap();
        assert_eq!(
            StageReview::new(&bad_params).seed_drift(false, Some("Item"), &drifted.stages[0]),
            None,
            "grader errors must not be masked as infrastructure seed drift"
        );
    }
}
