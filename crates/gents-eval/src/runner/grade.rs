use serde_json::{json, Value};

use crate::checks::{failure_feedback, CheckRegistry};
use crate::runner::executor::{StageEvidence, TrialEvidence};
use crate::{
    case_trial_score, classify, latest_verdicts, CaseTrialScore, EvidenceClass, OutcomeKind,
    ProviderReason, VerdictView,
};
use gents_documents::{EvalCase, EvalCheckRef, EvalStage, EvalTier};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerdictRow {
    pub stage_id: String,
    pub check: String,
    pub check_version: String,
    pub tier: EvalTier,
    pub kind: OutcomeKind,
    pub provider_reason: Option<ProviderReason>,
    pub score_bp: Option<u32>,
    pub weight: u32,
    pub raw: Value,
    pub feedback: Option<String>,
}

/// Lean `Eval.SeedDriftInput`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SeedDriftInput {
    pub(crate) seen_prompt_stage: bool,
    pub(crate) has_seed: bool,
    pub(crate) is_harness_action: bool,
    pub(crate) has_acceptance_check: bool,
    pub(crate) has_development_check: bool,
    pub(crate) stage_failed: bool,
    pub(crate) development_failed: bool,
}

/// Lean `Eval.seedDriftOutcome`.
pub(crate) fn seed_drift_outcome(input: SeedDriftInput) -> Option<OutcomeKind> {
    if !input.seen_prompt_stage
        && input.has_seed
        && !input.is_harness_action
        && !input.has_acceptance_check
        && input.has_development_check
        && !input.stage_failed
        && input.development_failed
    {
        Some(OutcomeKind::Infrastructure)
    } else {
        None
    }
}

/// Lean `Eval.unrunStageOutcome`.
pub(crate) fn unrun_stage_outcome(
    observed_nothing: bool,
    prior_unscored_not_evidence: Option<OutcomeKind>,
) -> OutcomeKind {
    if observed_nothing {
        OutcomeKind::Infrastructure
    } else {
        prior_unscored_not_evidence.unwrap_or(OutcomeKind::SkippedPrerequisite)
    }
}

/// Single owner for detecting pre-prompt fixture-seed drift from evaluated
/// verdicts (used by both live `StageReview` and offline `grade`).
pub(crate) fn evaluate_seed_drift(
    seen_prompt_stage: bool,
    seed_collection: Option<&str>,
    checks: &[EvalCheckRef],
    stage: &StageEvidence,
    registry: &CheckRegistry,
) -> Option<(OutcomeKind, String)> {
    let has_seed = seed_collection.is_some();
    let is_harness_action = seed_collection.is_some_and(crate::runner::harness::reserved);
    let has_acceptance_check = checks
        .iter()
        .any(|check| check.tier == EvalTier::Acceptance && check.weight > 0);
    let has_development_check = checks
        .iter()
        .any(|check| check.tier == EvalTier::Development);
    let base = SeedDriftInput {
        seen_prompt_stage,
        has_seed,
        is_harness_action,
        has_acceptance_check,
        has_development_check,
        stage_failed: stage.failure_kind.is_some(),
        development_failed: true,
    };
    seed_drift_outcome(base)?;
    for check in checks {
        let Some(verdict) = registry.evaluate_bound(&check.check, &check.params, stage) else {
            continue;
        };
        if classify(verdict.kind, None) == EvidenceClass::Fail {
            let kind = seed_drift_outcome(base)?;
            let detail = verdict
                .raw
                .get("detail")
                .and_then(Value::as_str)
                .or(verdict.feedback.as_deref())
                .unwrap_or(verdict.kind.as_str());
            return Some((
                kind,
                format!(
                    "pre-prompt seed stage {} failed development check {}: {detail}",
                    stage.stage_id, check.check
                ),
            ));
        }
    }
    None
}

/// One row per (stage, check) of `case`, in case order; whether `feedback` may
/// be written to a verdict is the caller's decision (`documents::append_verdict`
/// refuses it off the train split).
pub fn grade(
    case: &EvalCase,
    evidence: &TrialEvidence,
    registry: &CheckRegistry,
) -> Vec<VerdictRow> {
    let observed_nothing = evidence.stages.is_empty();
    let mut rows = Vec::new();
    let mut seen_prompt_stage = false;
    let mut prior_unscored_not_evidence: Option<(
        OutcomeKind,
        Option<ProviderReason>,
        &'static str,
        Option<String>,
    )> = None;
    for stage in &case.stages {
        let observed = evidence
            .stages
            .iter()
            .find(|candidate| candidate.stage_id == stage.stage_id);
        let stage_has_scored_acceptance = stage
            .checks
            .iter()
            .any(|check| check.tier == EvalTier::Acceptance && check.weight > 0);
        let stage_seen_prompt = seen_prompt_stage;
        seen_prompt_stage |= stage.seed.is_none();
        if let Some((kind, provider_reason, reason_code, ref detail)) = prior_unscored_not_evidence
        {
            let outcome = unrun_stage_outcome(observed_nothing, Some(kind));
            for check in &stage.checks {
                let mut row = synthetic(stage, check, outcome, provider_reason, None, reason_code);
                if let Some(detail) = detail {
                    row.raw["detail"] = json!(detail);
                }
                rows.push(row);
            }
            continue;
        }
        let feedback_row = stage
            .checks
            .iter()
            .position(|check| check.tier == EvalTier::Acceptance);
        let mut stage_rows = Vec::with_capacity(stage.checks.len());
        for (index, check) in stage.checks.iter().enumerate() {
            stage_rows.push(match observed {
                None => {
                    let outcome = unrun_stage_outcome(observed_nothing, None);
                    let (score_bp, reason_code) = match outcome {
                        OutcomeKind::Infrastructure => (None, "no_evidence"),
                        _ => (Some(0), "skipped_prerequisite"),
                    };
                    synthetic(stage, check, outcome, None, score_bp, reason_code)
                }
                Some(observed) => match observed.failure_kind {
                    Some(kind) => failed(stage, check, kind, observed, Some(index) == feedback_row),
                    None => checked(stage, check, observed, registry),
                },
            });
        }
        if let Some(observed) = observed {
            if let Some(kind) = observed.failure_kind {
                if !stage_has_scored_acceptance
                    && classify(kind, observed.provider_reason) == EvidenceClass::NotEvidence
                {
                    let reason_code = if observed.seed_drifted {
                        "seed_drift"
                    } else {
                        "prior_not_evidence"
                    };
                    prior_unscored_not_evidence = Some((
                        kind,
                        observed.provider_reason,
                        reason_code,
                        observed.failure_detail.clone(),
                    ));
                }
            } else if let Some((kind, detail)) = evaluate_seed_drift(
                stage_seen_prompt,
                stage.seed.as_ref().map(|seed| seed.collection.as_str()),
                &stage.checks,
                observed,
                registry,
            ) {
                prior_unscored_not_evidence = Some((kind, None, "seed_drift", Some(detail)));
            }
        }
        rows.extend(stage_rows);
    }
    rows
}

/// What a trial graded into `rows` scores on `case`, as its report counts it.
pub fn trial_score(case: &EvalCase, rows: &[VerdictRow]) -> CaseTrialScore {
    let views = rows
        .iter()
        .enumerate()
        .filter_map(|(index, row)| {
            Some(VerdictView {
                verdict_id: index.to_string(),
                stage_index: case
                    .stages
                    .iter()
                    .position(|stage| stage.stage_id == row.stage_id)?,
                check: row.check.clone(),
                tier: row.tier,
                kind: row.kind,
                provider_reason: row.provider_reason,
                score_bp: row.score_bp,
                weight: row.weight,
                regrade_of: None,
            })
        })
        .collect();
    case_trial_score(case.reducer, &latest_verdicts(views))
}

/// A stage that ended in `kind` must not read as a pass: a passing class with
/// no score is floored at full credit, so a `Provider` failure without a reason
/// and a `failure_kind` that classifies as passing (malformed evidence) are
/// recorded as [`OutcomeKind::Unknown`].
fn failed(
    stage: &EvalStage,
    check: &EvalCheckRef,
    kind: OutcomeKind,
    observed: &StageEvidence,
    names_failure: bool,
) -> VerdictRow {
    let provider_reason = observed.provider_reason;
    if classify(kind, provider_reason) == EvidenceClass::Pass {
        return synthetic(
            stage,
            check,
            OutcomeKind::Unknown,
            None,
            None,
            "malformed_failure_kind",
        );
    }
    if kind == OutcomeKind::Provider && provider_reason.is_none() {
        return synthetic(
            stage,
            check,
            OutcomeKind::Unknown,
            None,
            None,
            "provider_without_reason",
        );
    }
    let score_bp = (classify(kind, provider_reason) == EvidenceClass::Fail).then_some(0);
    let mut row = synthetic(
        stage,
        check,
        kind,
        provider_reason,
        score_bp,
        "stage_failed",
    );
    if let Some(detail) = &observed.failure_detail {
        row.raw["detail"] = json!(detail);
    }
    VerdictRow {
        feedback: names_failure.then(|| failure_feedback(observed)),
        ..row
    }
}

fn checked(
    stage: &EvalStage,
    check: &EvalCheckRef,
    observed: &StageEvidence,
    registry: &CheckRegistry,
) -> VerdictRow {
    let Some(implementation) = registry.get(&check.check) else {
        return synthetic(
            stage,
            check,
            OutcomeKind::Grader,
            None,
            None,
            "unknown_check",
        );
    };
    let verdict = registry
        .evaluate_bound(&check.check, &check.params, observed)
        .expect("registered check");
    VerdictRow {
        stage_id: stage.stage_id.clone(),
        check: check.check.clone(),
        check_version: implementation.version().to_string(),
        tier: check.tier,
        kind: verdict.kind,
        provider_reason: None,
        score_bp: verdict.score_bp,
        weight: check.weight,
        raw: verdict.raw,
        feedback: verdict.feedback,
    }
}

fn synthetic(
    stage: &EvalStage,
    check: &EvalCheckRef,
    kind: OutcomeKind,
    provider_reason: Option<ProviderReason>,
    score_bp: Option<u32>,
    reason_code: &str,
) -> VerdictRow {
    VerdictRow {
        stage_id: stage.stage_id.clone(),
        check: check.check.clone(),
        check_version: "0".to_string(),
        tier: check.tier,
        kind,
        provider_reason,
        score_bp,
        weight: check.weight,
        raw: json!({ "reason_code": reason_code }),
        feedback: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::attempt_retryable;
    use crate::runner::projection::completion;
    use crate::runner::scripted::ScriptedExecutor;
    use crate::{classify, CaseTrialScore, EvidenceClass, OutcomeKind, ProviderReason};
    use gents_documents::{EvalReducer, EvalSplit};

    fn case(stages: &[(&str, &[(&str, Value)])]) -> EvalCase {
        EvalCase {
            case_id: "k".into(),
            split: EvalSplit::Train,
            reducer: EvalReducer::WeightedMean,
            fixtures: None,
            nodes: None,
            stages: stages
                .iter()
                .map(|(id, checks)| EvalStage {
                    stage_id: id.to_string(),
                    prompt: "p".into(),
                    seed: None,
                    expect_fire: true,
                    deadline_secs: None,
                    settle: false,
                    node: None,
                    continuation: None,
                    review_previous: false,
                    capture: vec![],
                    checks: checks
                        .iter()
                        .map(|(name, params)| EvalCheckRef {
                            check: name.to_string(),
                            params: params.clone(),
                            tier: EvalTier::Acceptance,
                            weight: 2,
                        })
                        .collect(),
                })
                .collect(),
            goal: Default::default(),
        }
    }

    #[test]
    fn a_completed_stage_runs_its_checks_and_copies_weight_and_version() {
        let ev =
            ScriptedExecutor::passed_evidence("did:x", "s1", "items", vec![json!({}), json!({})]);
        let rows = grade(
            &case(&[(
                "s1",
                &[("captured_rows_count", json!({"name":"items","min":2}))],
            )]),
            &ev,
            &CheckRegistry::builtin(),
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(
            (
                rows[0].kind,
                rows[0].score_bp,
                rows[0].weight,
                rows[0].check_version.as_str()
            ),
            (OutcomeKind::Passed, Some(10000), 2, "2")
        );
    }

    #[test]
    fn a_stage_that_never_ran_yields_skipped_prerequisite_rows_for_every_check() {
        let ev = ScriptedExecutor::failed_evidence("did:x", "s1", OutcomeKind::Deadline, None);
        let rows = grade(
            &case(&[
                (
                    "s1",
                    &[("captured_rows_count", json!({"name":"items","min":1}))],
                ),
                (
                    "s2",
                    &[
                        ("captured_rows_count", json!({"name":"items","min":1})),
                        ("captured_rows_count", json!({"name":"other","min":1})),
                    ],
                ),
            ]),
            &ev,
            &CheckRegistry::builtin(),
        );
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].kind, OutcomeKind::Deadline);
        assert!(rows[1..]
            .iter()
            .all(|r| r.kind == OutcomeKind::SkippedPrerequisite && r.score_bp == Some(0)));
    }

    #[test]
    fn a_failed_stage_row_carries_feedback_naming_the_failure() {
        let ev = ScriptedExecutor::failed_evidence("did:x", "s1", OutcomeKind::Deadline, None);
        let rows = grade(
            &case(&[(
                "s1",
                &[("captured_rows_count", json!({"name":"items","min":1}))],
            )]),
            &ev,
            &CheckRegistry::builtin(),
        );
        assert_eq!(
            (rows[0].kind, rows[0].score_bp, rows[0].tier),
            (OutcomeKind::Deadline, Some(0), EvalTier::Acceptance)
        );
        assert_eq!(rows[0].raw["reason_code"], "stage_failed");
        let feedback = rows[0].feedback.as_deref().unwrap_or_default();
        assert!(feedback.contains("failure_kind deadline"), "{feedback}");
    }

    #[test]
    fn a_failed_stage_names_its_failure_on_one_acceptance_row_only() {
        let ev = ScriptedExecutor::failed_evidence("did:x", "s1", OutcomeKind::Deadline, None);
        let mut case = case(&[(
            "s1",
            &[
                ("captured_rows_count", json!({"name":"items","min":1})),
                ("captured_rows_count", json!({"name":"other","min":1})),
            ],
        )]);
        let with_feedback = |case: &EvalCase| -> Vec<bool> {
            grade(case, &ev, &CheckRegistry::builtin())
                .iter()
                .map(|row| {
                    assert_eq!(row.raw["reason_code"], "stage_failed");
                    row.feedback.is_some()
                })
                .collect()
        };
        assert_eq!(with_feedback(&case), [true, false]);
        case.stages[0].checks[0].tier = EvalTier::Development;
        assert_eq!(with_feedback(&case), [false, true]);
        case.stages[0].checks[1].tier = EvalTier::Development;
        assert_eq!(with_feedback(&case), [false, false]);
    }

    #[test]
    fn a_provider_failure_without_a_reason_is_downgraded_to_unknown() {
        let ev = ScriptedExecutor::failed_evidence("did:x", "s1", OutcomeKind::Provider, None);
        let rows = grade(
            &case(&[(
                "s1",
                &[("captured_rows_count", json!({"name":"items","min":1}))],
            )]),
            &ev,
            &CheckRegistry::builtin(),
        );
        assert_eq!(rows[0].kind, OutcomeKind::Unknown);
        assert_eq!(rows[0].raw["reason_code"], "provider_without_reason");
        let ev = ScriptedExecutor::failed_evidence(
            "did:x",
            "s1",
            OutcomeKind::Provider,
            Some(ProviderReason::Unavailable),
        );
        let rows = grade(
            &case(&[(
                "s1",
                &[("captured_rows_count", json!({"name":"items","min":1}))],
            )]),
            &ev,
            &CheckRegistry::builtin(),
        );
        assert_eq!(
            (rows[0].kind, rows[0].provider_reason, rows[0].score_bp),
            (
                OutcomeKind::Provider,
                Some(ProviderReason::Unavailable),
                None
            )
        );
        assert_eq!(
            classify(rows[0].kind, rows[0].provider_reason),
            EvidenceClass::NotEvidence
        );
    }

    #[test]
    fn a_trial_with_no_evidence_is_infrastructure_and_neither_scores_nor_counts() {
        let case = case(&[
            (
                "s1",
                &[("captured_rows_count", json!({"name":"items","min":1}))],
            ),
            (
                "s2",
                &[("captured_rows_count", json!({"name":"items","min":1}))],
            ),
        ]);
        let evidence = ScriptedExecutor::not_evidence("did:x");
        let rows = grade(&case, &evidence, &CheckRegistry::builtin());

        assert_eq!(rows.len(), 2);
        for row in &rows {
            assert_eq!(
                (row.kind, row.score_bp, row.check_version.as_str()),
                (OutcomeKind::Infrastructure, None, "0"),
                "{row:?}"
            );
            assert_eq!(row.raw["reason_code"], "no_evidence");
            assert_eq!(row.feedback, None);
        }
        assert_eq!(trial_score(&case, &rows), CaseTrialScore::NotEvidence);
        assert!(attempt_retryable(&completion(&case, &evidence)));
    }

    #[test]
    fn a_failure_kind_that_does_not_classify_as_a_failure_is_malformed() {
        let evidence = ScriptedExecutor::failed_evidence("did:x", "s1", OutcomeKind::Passed, None);
        let rows = grade(
            &case(&[(
                "s1",
                &[("captured_rows_count", json!({"name":"items","min":1}))],
            )]),
            &evidence,
            &CheckRegistry::builtin(),
        );
        assert_eq!(
            (rows[0].kind, rows[0].score_bp, rows[0].provider_reason),
            (OutcomeKind::Unknown, None, None)
        );
        assert_eq!(rows[0].raw["reason_code"], "malformed_failure_kind");
    }

    #[test]
    fn an_unknown_check_name_is_a_grader_outcome_not_a_panic() {
        let ev = ScriptedExecutor::passed_evidence("did:x", "s1", "items", vec![]);
        let rows = grade(
            &case(&[("s1", &[("no_such_check", json!({}))])]),
            &ev,
            &CheckRegistry::builtin(),
        );
        assert_eq!(
            (rows[0].kind, rows[0].score_bp),
            (OutcomeKind::Grader, None)
        );
        assert_eq!(rows[0].raw["reason_code"], "unknown_check");
    }

    #[test]
    fn pre_prompt_seed_drift_voids_trial_as_not_evidence_while_prompt_dev_failure_does_not() {
        use gents_documents::EvalFixtureDocument;

        let mut seeded_case = case(&[
            (
                "seed_1",
                &[("captured_rows_count", json!({"name":"items","min":1}))],
            ),
            (
                "diagnose",
                &[("captured_rows_count", json!({"name":"items","min":1}))],
            ),
        ]);
        seeded_case.stages[0].seed = Some(EvalFixtureDocument {
            collection: "Item".into(),
            document: json!({"id": "1"}),
            session_readers: vec![],
            session_agent_owned: false,
            expired_client_request: false,
            node: None,
        });
        seeded_case.stages[0].prompt.clear();
        seeded_case.stages[0].checks[0].tier = EvalTier::Development;

        // 1. Runner aborts on pre-prompt seed drift with Infrastructure + typed seed_drifted flag.
        let mut aborted =
            ScriptedExecutor::failed_evidence("did:x", "seed_1", OutcomeKind::Infrastructure, None);
        aborted.stages[0].seed_drifted = true;
        aborted.stages[0].failure_detail = Some(
            "pre-prompt seed stage seed_1 failed development check captured_rows_count".into(),
        );
        let rows = grade(&seeded_case, &aborted, &CheckRegistry::builtin());
        assert_eq!(rows.len(), 2);
        assert_eq!(
            (rows[1].kind, rows[1].score_bp),
            (OutcomeKind::Infrastructure, None)
        );
        assert_eq!(rows[1].raw["reason_code"], "seed_drift");
        assert_eq!(
            trial_score(&seeded_case, &rows),
            CaseTrialScore::NotEvidence
        );
        assert!(attempt_retryable(&completion(&seeded_case, &aborted)));

        // 2. Offline / regrade evidence where both stages ran but pre-prompt seed drifted.
        let mut both_ran = ScriptedExecutor::passed_evidence("did:x", "seed_1", "items", vec![]);
        let diagnose_stage =
            ScriptedExecutor::passed_evidence("did:x", "diagnose", "items", vec![])
                .stages
                .remove(0);
        both_ran.stages.push(diagnose_stage);
        let rows = grade(&seeded_case, &both_ran, &CheckRegistry::builtin());
        assert_eq!(rows[0].kind, OutcomeKind::ModelAcceptance);
        assert_eq!(
            (rows[1].kind, rows[1].score_bp),
            (OutcomeKind::Infrastructure, None)
        );
        assert_eq!(rows[1].raw["reason_code"], "seed_drift");
        assert_eq!(
            trial_score(&seeded_case, &rows),
            CaseTrialScore::NotEvidence
        );

        // 2b. Harness action seed ($deliver_callback) does NOT trigger seed_drift.
        let mut harness_case = seeded_case.clone();
        harness_case.stages[0].seed.as_mut().unwrap().collection =
            crate::runner::harness::DELIVER_CALLBACK.into();
        let rows = grade(&harness_case, &both_ran, &CheckRegistry::builtin());
        assert_eq!(rows[1].kind, OutcomeKind::ModelAcceptance);
        assert_eq!(trial_score(&harness_case, &rows), CaseTrialScore::Scored(0));

        // 3. Prompt stage with development check failing does NOT void the trial.
        let mut prompt_dev_case = seeded_case.clone();
        prompt_dev_case.stages[0].seed = None;
        prompt_dev_case.stages[0].prompt = "setup".into();
        let rows = grade(&prompt_dev_case, &both_ran, &CheckRegistry::builtin());
        assert_eq!(rows[1].kind, OutcomeKind::ModelAcceptance);
        assert_eq!(
            trial_score(&prompt_dev_case, &rows),
            CaseTrialScore::Scored(0)
        );

        // 4. Post-prompt seed stage with development check failing does NOT void the trial.
        let mut post_prompt_case = case(&[
            (
                "build",
                &[("captured_rows_count", json!({"name":"items","min":0}))],
            ),
            (
                "seed_after_build",
                &[("captured_rows_count", json!({"name":"items","min":1}))],
            ),
            (
                "verify",
                &[("captured_rows_count", json!({"name":"items","min":1}))],
            ),
        ]);
        post_prompt_case.stages[1].seed = Some(EvalFixtureDocument {
            collection: "Item".into(),
            document: json!({"id": "2"}),
            session_readers: vec![],
            session_agent_owned: false,
            expired_client_request: false,
            node: None,
        });
        post_prompt_case.stages[1].prompt.clear();
        post_prompt_case.stages[1].checks[0].tier = EvalTier::Development;
        let mut post_evidence =
            ScriptedExecutor::passed_evidence("did:x", "build", "items", vec![]);
        post_evidence.stages.push(
            ScriptedExecutor::passed_evidence("did:x", "seed_after_build", "items", vec![])
                .stages
                .remove(0),
        );
        post_evidence.stages.push(
            ScriptedExecutor::passed_evidence("did:x", "verify", "items", vec![])
                .stages
                .remove(0),
        );
        let rows = grade(&post_prompt_case, &post_evidence, &CheckRegistry::builtin());
        assert_eq!(rows[2].kind, OutcomeKind::ModelAcceptance);
        assert_eq!(
            trial_score(&post_prompt_case, &rows),
            CaseTrialScore::Scored(5_000)
        );
    }

    #[test]
    fn generated_seed_drift_matches_lean() {
        gents_lean_vocab::families::eval_seed_drift::replay::<OutcomeKind>(|input| {
            seed_drift_outcome(SeedDriftInput {
                seen_prompt_stage: input.seen_prompt_stage,
                has_seed: input.has_seed,
                is_harness_action: input.is_harness_action,
                has_acceptance_check: input.has_acceptance_check,
                has_development_check: input.has_development_check,
                stage_failed: input.stage_failed,
                development_failed: input.development_failed,
            })
        });
    }

    #[test]
    fn generated_unrun_stage_matches_lean() {
        gents_lean_vocab::families::eval_unrun_stage::replay::<OutcomeKind>(|input| {
            unrun_stage_outcome(input.observed_nothing, input.prior_unscored_not_evidence)
        });
    }
}
