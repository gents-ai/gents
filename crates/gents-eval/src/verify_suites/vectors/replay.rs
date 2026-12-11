use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use gents_documents::{EvalCapture, EvalCase, EvalStage};
use gents_store::config_client::ConfigAccess;
use serde_json::Value;

use super::format::{Kind, StageVector, Vector};
use super::{counted, row_names, Vectored};
use crate::checks::captured_files_match::{text_paths, CapturedFilesMatch};
use crate::checks::{verdict_detail, Check, CheckRegistry};
use crate::runner::embedded::observe::MessageEvidence;
use crate::runner::{
    grade, trial_score, CaptureResult, FileRef, ScriptedExecutor, StageEvidence, TrialEvidence,
    VerdictRow,
};
use crate::verify_suites::definition::engineer_subject;
use crate::verify_suites::load::OWNER;
use crate::verify_suites::{Area, Problems, VerifySuitesError};
use crate::{CaseTrialScore, OutcomeKind, SCORE_BP_MAX};

/// The collection versions a store reports once a vector's SDL is applied, by SDL and collections read.
#[derive(Default)]
pub(in crate::verify_suites) struct Scratch(BTreeMap<(Vec<String>, Vec<String>), Vec<Value>>);

pub(super) async fn check(
    vectored: &Vectored<'_>,
    registry: &CheckRegistry,
    scratch: &mut Scratch,
    problems: &mut Problems,
) -> Result<(), VerifySuitesError> {
    for (index, vector) in vectored.file.vectors.iter().enumerate() {
        let stages = vectored.file.resolve(index);
        let mut observed = Vec::new();
        let mut unbuilt = Vec::new();
        for stage in &vectored.case.stages {
            if let Some(given) = stages.get(&stage.stage_id) {
                match stage_evidence(stage, given, scratch).await? {
                    Ok(evidence) => observed.push(evidence),
                    Err(problem) => unbuilt.push(format!("{}: {problem}", stage.stage_id)),
                }
            }
        }
        if !unbuilt.is_empty() {
            for problem in unbuilt {
                problems.add(
                    Area::Vector,
                    &vectored.at,
                    format!("{}: {problem}", vector.name),
                );
            }
            continue;
        }
        let rows = grade(vectored.case, &trial_evidence(observed), registry);
        if let Some(problem) = misscore(vectored.case, vector, &rows) {
            problems.add(
                Area::Vector,
                &vectored.at,
                format!("{}: {problem}", vector.name),
            );
        }
    }
    Ok(())
}

pub(super) fn trial_evidence(stages: Vec<StageEvidence>) -> TrialEvidence {
    let template = ScriptedExecutor::passed_evidence(OWNER, "unused", "unused", Vec::new());
    TrialEvidence::new(template.locator, stages, template.usage, template.anchor)
}

async fn stage_evidence(
    stage: &EvalStage,
    given: &StageVector,
    scratch: &mut Scratch,
) -> Result<Result<StageEvidence, String>, VerifySuitesError> {
    let mut evidence =
        ScriptedExecutor::passed_evidence(OWNER, &stage.stage_id, "unused", Vec::new())
            .stages
            .remove(0);
    evidence.captures.clear();
    evidence.subject_agent = Some(engineer_subject());
    for (name, rows) in &given.documents {
        evidence.captures.insert(
            name.clone(),
            CaptureResult::Documents { rows: rows.clone() },
        );
    }
    let kept = kept_text(stage);
    for (name, files) in &given.files {
        evidence
            .captures
            .insert(name.clone(), files_capture(files, kept.get(name)));
    }
    for (name, sdl) in &given.schema {
        let Some(EvalCapture::Schema { collections, .. }) =
            stage.capture.iter().find(|capture| capture.name() == name)
        else {
            return Ok(Err(format!("{name} is no schema capture")));
        };
        let mut versions = match scratch.versions(sdl, collections).await? {
            Ok(versions) => versions,
            Err(problem) => return Ok(Err(problem)),
        };
        if let Err(problem) = attach_schema_overlays(name, given, &mut versions)? {
            return Ok(Err(problem));
        }
        evidence.captures.insert(
            name.clone(),
            CaptureResult::Schema {
                collections: versions,
            },
        );
    }
    if let Some(message) = &given.final_message {
        evidence.messages = vec![MessageEvidence {
            role: "assistant".into(),
            content: message.clone(),
            created_at: None,
        }];
    }
    if let Some(calls) = &given.tool_calls {
        evidence.tool_calls = calls.clone();
    }
    evidence.prods = given.prods.unwrap_or(0);
    Ok(Ok(evidence))
}

fn find_version<'v>(
    versions: &'v mut [Value],
    capture: &str,
    section: &str,
    collection: &str,
) -> Result<&'v mut Value, String> {
    versions
        .iter_mut()
        .find(|version| version["Name"] == collection)
        .ok_or_else(|| {
            format!("{section} binds {collection}, which capture {capture} does not hold")
        })
}

fn attach_schema_overlays(
    capture: &str,
    given: &StageVector,
    versions: &mut [Value],
) -> Result<Result<(), String>, VerifySuitesError> {
    for (collection, policy) in given.policies.get(capture).into_iter().flatten() {
        let version = match find_version(versions, capture, "policies", collection) {
            Ok(version) => version,
            Err(problem) => return Ok(Err(problem)),
        };
        version["Policy"] = serde_json::to_value(policy)
            .map_err(|error| VerifySuitesError::ScratchStore(error.to_string()))?;
    }
    for (collection, view) in given.views.get(capture).into_iter().flatten() {
        let version = match find_version(versions, capture, "views", collection) {
            Ok(version) => version,
            Err(problem) => return Ok(Err(problem)),
        };
        version["IsMaterialized"] = Value::Bool(view.materialized);
        version["Query"] = serde_json::json!({
            "Query": { "Name": view.source_collection },
            "Transform": view.transform,
        });
        if let Some(policy) = &view.policy {
            version["Policy"] = serde_json::to_value(policy)
                .map_err(|error| VerifySuitesError::ScratchStore(error.to_string()))?;
        }
    }
    for (collection, migration) in given.migrations.get(capture).into_iter().flatten() {
        let version = match find_version(versions, capture, "migrations", collection) {
            Ok(version) => version,
            Err(problem) => return Ok(Err(problem)),
        };
        version["PreviousVersion"] = serde_json::json!({
            "SourceCollectionID": migration.source_collection_id.as_deref().unwrap_or("v0"),
            "Transform": migration.transform,
        });
    }
    Ok(Ok(()))
}

fn kept_text(stage: &EvalStage) -> BTreeMap<String, BTreeSet<String>> {
    let mut kept: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (capture, paths) in stage
        .checks
        .iter()
        .filter(|check| check.check == CapturedFilesMatch.name())
        .filter_map(|check| text_paths(&check.params))
    {
        kept.entry(capture).or_default().extend(paths);
    }
    kept
}

fn files_capture(
    files: &BTreeMap<String, String>,
    kept: Option<&BTreeSet<String>>,
) -> CaptureResult {
    CaptureResult::Files {
        files: files
            .iter()
            .map(|(path, text)| {
                FileRef::new(
                    path.clone(),
                    text.clone().into_bytes(),
                    kept.is_some_and(|kept| kept.contains(path)),
                )
            })
            .collect(),
        outside_workspace: Vec::new(),
        non_files: Vec::new(),
    }
}

impl Scratch {
    async fn versions(
        &mut self,
        sdl: &[String],
        collections: &[String],
    ) -> Result<Result<Vec<Value>, String>, VerifySuitesError> {
        let key = (sdl.to_vec(), collections.to_vec());
        if let Some(known) = self.0.get(&key) {
            return Ok(Ok(known.clone()));
        }
        let applied = applied(sdl, collections).await?;
        if let Ok(versions) = &applied {
            self.0.insert(key, versions.clone());
        }
        Ok(applied)
    }
}

async fn applied(
    sdl: &[String],
    collections: &[String],
) -> Result<Result<Vec<Value>, String>, VerifySuitesError> {
    let failed = |error: &dyn std::fmt::Display| VerifySuitesError::ScratchStore(error.to_string());
    let node = Arc::new(
        gents::defra_node::Node::builder()
            .build()
            .await
            .map_err(|error| failed(&error))?,
    );
    let access = ConfigAccess::local(node.clone());
    let mut versions = Ok(Vec::new());
    for definition in sdl {
        if let Err(error) = access.add_collection(definition).await {
            versions = Err(format!("applying {definition:?}: {error:#}"));
            break;
        }
    }
    if let Ok(versions) = &mut versions {
        for collection in collections {
            versions.extend(
                access
                    .collection_version(collection)
                    .await
                    .map_err(|error| failed(&format!("{error:#}")))?,
            );
        }
    }
    drop(access);
    node.shutdown().await.map_err(|error| failed(&error))?;
    Ok(versions)
}

fn misscore(case: &EvalCase, vector: &Vector, rows: &[VerdictRow]) -> Option<String> {
    let score = trial_score(case, rows);
    let required = match vector.kind {
        Kind::Valid => CaseTrialScore::Scored(SCORE_BP_MAX),
        Kind::NoOp | Kind::Canary => CaseTrialScore::Scored(0),
    };
    let failing = row_names(rows, |row| counted(row) && row.kind != OutcomeKind::Passed);
    let misgraded = row_names(rows, |row| row.kind == OutcomeKind::Grader);
    let wrong_fails = vector.kind == Kind::Canary && failing != vector.fails;
    (score != required || wrong_fails || !misgraded.is_empty()).then(|| {
        format!(
            "a {:?} vector scored {score:?} and needs {required:?}; it fails {failing:?} and names {:?}; grader outcomes {misgraded:?}\n{}",
            vector.kind,
            vector.fails,
            describe(rows)
        )
    })
}

fn describe(rows: &[VerdictRow]) -> String {
    rows.iter()
        .map(|row| {
            format!(
                "  {}/{} {:?} {:?} {:?}: {}{}",
                row.stage_id,
                row.check,
                row.tier,
                row.kind,
                row.score_bp,
                verdict_detail(&row.raw).unwrap_or_else(|| row.raw.to_string()),
                row.feedback
                    .as_deref()
                    .map(|feedback| format!("\n    feedback: {feedback}"))
                    .unwrap_or_default()
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}
