use std::collections::{BTreeMap, BTreeSet};

use gents_documents::{EvalCapture, EvalCase, EvalFixtures, EvalStage};
use gents_pack::pack::core_packs::{enabled_wiring, init_wiring, StarterBundle};

use super::load::{Loaded, Suite, OWNER};
use super::suite_file::ENGINEER_SLOT;
use super::{Area, Problems, VerifySuitesOptions};
use crate::authoring::validate::case_catalog_conformance;
use crate::checks::CheckRegistry;
use crate::runner::harness::case_problems;
use crate::runner::subject_binding::SubjectAgent;
use crate::runner::{CaptureResult, ScriptedExecutor, StageEvidence};
use crate::OutcomeKind;

const OUTCOME_COLLECTION: &str = "FireOutcome";
const HANDOFF_FIELD: &str = "handoff_id";

pub(super) fn engineer_subject() -> SubjectAgent {
    SubjectAgent {
        slot: ENGINEER_SLOT.into(),
        agent_did: "did:key:test-engineer".into(),
    }
}

pub(super) async fn check(
    suite: &Suite,
    loaded: &Loaded,
    registry: &CheckRegistry,
    canon: &Canon,
    options: &VerifySuitesOptions<'_>,
    problems: &mut Problems,
) {
    let definition = &loaded.definition;
    if let Err(error) = definition.validate() {
        problems.add(Area::Definition, &suite.path, format!("{error:#}"));
    }
    if options.check_core_packs {
        core_pack_problems(suite, loaded, problems);
    }
    for case in &definition.cases {
        let at = suite.case_at(loaded, &case.case_id);
        let mut found = case_problems(case, definition.fixtures.as_ref());
        found.extend(case_catalog_conformance(case, registry));
        for stage in &case.stages {
            found.extend(unobserved_problems(stage, registry));
            found.extend(capture_field_problems(stage, canon).await);
            found.extend(seeded_outcome_problems(
                definition.fixtures.as_ref(),
                case,
                stage,
                canon,
            ));
        }
        for problem in found {
            problems.add(Area::Definition, &at, problem);
        }
    }
}

/// Every suite runs the Engineer `gents init --engineer` makes, so every definition installs every core pack init installs, in init's order; a suite may turn on one init leaves off, and nothing else.
fn core_pack_problems(suite: &Suite, loaded: &Loaded, problems: &mut Problems) {
    let bundle = StarterBundle::embedded();
    let subject = &loaded.definition.subject;
    let expected = bundle.coordinates();
    if subject.core_packs != expected {
        problems.add(
            Area::CorePacks,
            &suite.path,
            format!(
                "subject.core_packs is {:?}; init installs {expected:?}, in that order",
                subject.core_packs
            ),
        );
    }
    for coordinate in &subject.enabled_core_packs {
        match bundle.by_coordinate(coordinate) {
            None => problems.add(
                Area::CorePacks,
                &suite.path,
                format!("enabled_core_packs names {coordinate}, which is no core pack"),
            ),
            Some(pack) if init_wiring(pack.profile) == enabled_wiring(pack.profile) => problems
                .add(
                    Area::CorePacks,
                    &suite.path,
                    format!("{coordinate} is already on as init leaves it"),
                ),
            Some(_) => {}
        }
    }
}

fn unobserved(stage: &EvalStage) -> StageEvidence {
    let mut evidence =
        ScriptedExecutor::passed_evidence(OWNER, &stage.stage_id, "unused", Vec::new())
            .stages
            .remove(0);
    evidence.subject_agent = Some(engineer_subject());
    evidence.captures.clear();
    for capture in &stage.capture {
        let nothing = match capture {
            EvalCapture::Documents { .. } | EvalCapture::Runs { .. } => {
                CaptureResult::Documents { rows: Vec::new() }
            }
            EvalCapture::Schema { .. } => CaptureResult::Schema {
                collections: Vec::new(),
            },
            EvalCapture::File { .. } => CaptureResult::Files {
                files: Vec::new(),
                outside_workspace: Vec::new(),
                non_files: Vec::new(),
            },
        };
        evidence.captures.insert(capture.name().into(), nothing);
    }
    evidence
}

fn unobserved_problems(stage: &EvalStage, registry: &CheckRegistry) -> Vec<String> {
    let evidence = unobserved(stage);
    let mut problems = Vec::new();
    for check in &stage.checks {
        let Some(verdict) = registry.evaluate_bound(&check.check, &check.params, &evidence) else {
            continue;
        };
        let at = format!("stage {} check {}", stage.stage_id, check.check);
        if verdict.kind == OutcomeKind::Grader {
            problems.push(format!(
                "{at}: grading a stage that captured nothing ends in a grader outcome: {}",
                verdict.raw
            ));
        } else if check.check == "schema_matches" && verdict.kind == OutcomeKind::Passed {
            problems.push(format!("{at}: passes when no schema was captured"));
        }
    }
    problems
}

/// What the definition checks read of the canonical schemas, built once per verification.
pub(super) struct Canon {
    fields: BTreeMap<String, BTreeSet<String>>,
    provider: query::StaticCollectionProvider,
    types: regex::Regex,
    handoff: regex::Regex,
}

impl Canon {
    pub(super) fn new() -> Self {
        let mut fields = BTreeMap::new();
        let mut seen = BTreeSet::new();
        let sdl: Vec<&str> = gents_protocol::schemas::ALL
            .iter()
            .chain(gents_protocol::schemas::RUNTIME_ALL)
            .copied()
            .filter(|sdl| seen.insert(*sdl))
            .collect();
        let parsed = query::parse_sdl(&sdl.join("\n")).expect("canonical collection schemas parse");
        for collection in &parsed {
            let mut known: BTreeSet<String> = collection
                .fields
                .iter()
                .map(|field| field.name.clone())
                .collect();
            known.insert("_docID".to_owned());
            fields.insert(collection.name.clone(), known);
        }
        Self {
            fields,
            provider: query::StaticCollectionProvider::new(parsed),
            types: regex::Regex::new(r"type\s+(\w+)[^{]*\{([^}]+)\}").expect("a literal pattern"),
            handoff: regex::Regex::new(r"\bhandoff_id\s*:\s*String\b").expect("a literal pattern"),
        }
    }

    async fn validate_filter(
        &self,
        collection: &str,
        filter: &serde_json::Value,
        fields: &[String],
    ) -> Result<(), String> {
        match filter {
            serde_json::Value::Null => return Ok(()),
            serde_json::Value::Object(map) if map.is_empty() => return Ok(()),
            serde_json::Value::Object(_) => {}
            other => return Err(format!("expected an object, got {other}")),
        }
        let substituted = crate::runner::embedded::executor::substitute_capture_references(filter)
            .map_err(|error| format!("{error:#}"))?;
        let graphql = crate::runner::embedded::executor::documents_capture_query(
            collection,
            &substituted,
            fields,
            "did:key:trial",
        )
        .map_err(|error| format!("{error:#}"))?;
        let operation =
            query::query_parse::parse_request(&graphql).map_err(|error| error.to_string())?;
        query::query_parse::validate_operation(&operation, &self.provider, true, true)
            .await
            .map_err(|error| error.to_string())
    }
}

async fn capture_field_problems(stage: &EvalStage, canon: &Canon) -> Vec<String> {
    let mut problems = Vec::new();
    for capture in &stage.capture {
        let EvalCapture::Documents {
            name,
            collection,
            filter,
            fields,
            ..
        } = capture
        else {
            continue;
        };
        let Some(known) = canon.fields.get(collection) else {
            continue;
        };
        let at = format!("stage {} capture {name}", stage.stage_id);
        for field in fields.iter().filter(|field| !known.contains(*field)) {
            problems.push(format!(
                "{at}: {collection}.{field} is not in the canonical schema"
            ));
        }
        if let Err(error) = canon.validate_filter(collection, filter, fields).await {
            problems.push(format!("{at}: invalid {collection} filter: {error}"));
        }
    }
    problems
}

/// A seed whose outcome the stage captures is the source of a handoff, so it carries the handoff contract its trigger reads.
fn seeded_outcome_problems(
    shared: Option<&EvalFixtures>,
    case: &EvalCase,
    stage: &EvalStage,
    canon: &Canon,
) -> Vec<String> {
    let Some(seed) = &stage.seed else {
        return Vec::new();
    };
    let captures_outcome = stage.capture.iter().any(|capture| {
        matches!(capture, EvalCapture::Documents { collection, .. } if collection == OUTCOME_COLLECTION)
    });
    if !captures_outcome {
        return Vec::new();
    }
    let mut problems = Vec::new();
    let named = seed
        .document
        .get(HANDOFF_FIELD)
        .and_then(serde_json::Value::as_str)
        .is_some_and(|id| !id.is_empty());
    if !named {
        problems.push(format!(
            "stage {}: its outcome is captured, so its seed needs a nonempty {HANDOFF_FIELD}",
            stage.stage_id
        ));
    }
    let declared = shared
        .into_iter()
        .chain(&case.fixtures)
        .flat_map(|fixtures| &fixtures.schemas)
        .any(|sdl| {
            canon
                .types
                .captures_iter(sdl)
                .any(|schema| schema[1] == seed.collection && canon.handoff.is_match(&schema[2]))
        });
    if !declared {
        problems.push(format!(
            "stage {}: its outcome is captured, so the fixture schemas of the case or its definition must declare {}.{HANDOFF_FIELD} as String",
            stage.stage_id, seed.collection
        ));
    }
    problems
}
