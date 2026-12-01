use std::collections::BTreeSet;

use crate::checks::CheckRegistry;
use gents_documents::{EvalCapture, EvalCase, EvalDefinition, EvalSplit};
use serde_json::{json, Value};

use super::dossier::{runtime_collections, Dossier};
use super::draft::Draft;

#[derive(Clone, Debug)]
pub struct Assembled {
    pub definition: EvalDefinition,
}

pub struct Floors {
    pub validation_min: usize,
}

pub fn assemble(
    draft: &Draft,
    definition_id_flag: Option<&str>,
    owner: &str,
    slot: &str,
) -> Result<Assembled, Vec<String>> {
    let definition_id = definition_id_flag
        .map(str::to_owned)
        .or_else(|| draft.definition_id.clone())
        .ok_or_else(|| {
            vec!["the draft names no definition.definition_id and none was given with --definition-id".to_owned()]
        })?;
    let mut value = json!({
        "definition_id": definition_id,
        "node_did": owner,
        "comparability_version": 1,
        "subject": {"kind": "agent", "inference_slots": [slot]},
        "cases": draft.cases,
    });
    if let Some(title) = &draft.title {
        value["title"] = Value::String(title.clone());
    }
    serde_json::from_value(value)
        .map(|definition| Assembled { definition })
        .map_err(|error| vec![format!("the draft is not an eval definition: {error}")])
}

pub fn validate(
    assembled: &Assembled,
    registry: &CheckRegistry,
    dossier: &Dossier,
    floors: &Floors,
) -> Result<(), Vec<String>> {
    let definition = &assembled.definition;
    definition
        .validate()
        .map_err(|error| vec![format!("{error:#}")])?;
    for step in [
        catalog_conformance(definition, registry),
        capture_conformance(definition, dossier),
        harness_conformance(definition),
        split_shape(definition, floors),
    ] {
        if !step.is_empty() {
            return Err(step.into_iter().collect());
        }
    }
    Ok(())
}

fn harness_conformance(definition: &EvalDefinition) -> BTreeSet<String> {
    definition
        .cases
        .iter()
        .flat_map(|case| crate::runner::harness::case_problems(case, definition.fixtures.as_ref()))
        .collect()
}

fn catalog_conformance(definition: &EvalDefinition, registry: &CheckRegistry) -> BTreeSet<String> {
    definition
        .cases
        .iter()
        .flat_map(|case| case_catalog_conformance(case, registry))
        .collect()
}

pub fn case_catalog_conformance(case: &EvalCase, registry: &CheckRegistry) -> BTreeSet<String> {
    let mut messages = BTreeSet::new();
    for stage in &case.stages {
        let at = format!("case {} stage {}", case.case_id, stage.stage_id);
        for check in &stage.checks {
            let Some(registered) = registry.get(&check.check) else {
                messages.insert(format!(
                    "{at}: unknown check {:?}; draft only checks from the catalog",
                    check.check
                ));
                continue;
            };
            let schema = registered.describe().params_schema;
            match jsonschema::validator_for(&schema) {
                Ok(validator) => {
                    let mut problems: Vec<String> = validator
                        .iter_errors(&check.params)
                        .map(|error| error.to_string())
                        .collect();
                    if problems.is_empty() {
                        problems = registered.conformance(&check.params, stage);
                    }
                    for problem in problems {
                        messages.insert(format!("{at} check {} params: {problem}", check.check));
                    }
                }
                Err(error) => {
                    messages.insert(format!(
                        "{at} check {}: its params schema does not compile: {error}",
                        check.check
                    ));
                }
            }
        }
    }
    messages
}

fn capture_conformance(definition: &EvalDefinition, dossier: &Dossier) -> BTreeSet<String> {
    let mut messages = BTreeSet::new();
    for case in &definition.cases {
        for stage in &case.stages {
            if let Some(seed) = &stage.seed {
                if !crate::runner::harness::reserved(&seed.collection)
                    && !dossier.collections.contains_key(&seed.collection)
                {
                    messages.insert(format!(
                        "case {} stage {} seed: collection {:?} is not one the subject shows (known: {})",
                        case.case_id,
                        stage.stage_id,
                        seed.collection,
                        known_collections(dossier)
                    ));
                }
            }
            for capture in &stage.capture {
                let at = format!(
                    "case {} stage {} capture {}",
                    case.case_id,
                    stage.stage_id,
                    capture.name()
                );
                match capture {
                    EvalCapture::Schema { .. } => {}
                    EvalCapture::Documents { collection, .. }
                        if crate::runner::harness::reserved(collection) => {}
                    EvalCapture::Documents { collection, .. }
                        if gents_protocol::schemas::is_credential_collection(collection) =>
                    {
                        messages.insert(format!(
                            "{at}: credential collection {collection:?} cannot be retained as capture evidence"
                        ));
                    }
                    EvalCapture::Documents {
                        collection,
                        fields,
                        filter,
                        ..
                    } => match runtime_collections()
                        .get(collection)
                        .or_else(|| dossier.collections.get(collection))
                    {
                        None => {
                            messages.insert(format!(
                                "{at}: collection {collection:?} is neither a runtime collection nor one the subject shows (subject collections: {})",
                                known_collections(dossier)
                            ));
                        }
                        Some(known) => {
                            for field in fields.iter().filter(|field| {
                                field.as_str() != "_docID" && !known.contains(*field)
                            }) {
                                messages.insert(format!(
                                    "{at}: collection {collection} has no field {field:?} (known: {})",
                                    known.iter().map(String::as_str).collect::<Vec<_>>().join(", ")
                                ));
                            }
                            let mut keys = BTreeSet::new();
                            filter_fields(filter, &mut keys);
                            for key in keys.into_iter().filter(|key| !known.contains(*key)) {
                                messages.insert(format!(
                                    "{at}: filter key {key:?} is not a field of collection {collection}"
                                ));
                            }
                        }
                    },
                    EvalCapture::Runs {
                        source_collection: Some(collection),
                        ..
                    } if runtime_collections().get(collection).is_none()
                        && !dossier.collections.contains_key(collection) =>
                    {
                        messages.insert(format!(
                            "{at}: source_collection {collection:?} is neither a runtime collection nor one the subject shows (subject collections: {})",
                            known_collections(dossier)
                        ));
                    }
                    EvalCapture::Runs { .. } => {}
                    EvalCapture::File { glob, .. } => {
                        if glob.starts_with('/')
                            || glob.starts_with('\\')
                            || glob.split(['/', '\\']).any(|part| part == "..")
                        {
                            messages.insert(format!(
                                "{at}: file glob {glob:?} must be relative to the trial workspace, without .."
                            ));
                        }
                    }
                }
            }
        }
    }
    messages
}

fn known_collections(dossier: &Dossier) -> String {
    let known: Vec<&str> = dossier.collections.keys().map(String::as_str).collect();
    if known.is_empty() {
        "none".to_owned()
    } else {
        known.join(", ")
    }
}

fn filter_fields<'a>(filter: &'a Value, keys: &mut BTreeSet<&'a str>) {
    let Some(object) = filter.as_object() else {
        return;
    };
    for (key, value) in object {
        match key.as_str() {
            "_and" | "_or" => value
                .as_array()
                .into_iter()
                .flatten()
                .for_each(|filter| filter_fields(filter, keys)),
            "_not" => filter_fields(value, keys),
            "_docID" => {}
            field => {
                keys.insert(field);
            }
        }
    }
}

fn split_shape(definition: &EvalDefinition, floors: &Floors) -> BTreeSet<String> {
    let mut messages = BTreeSet::new();
    let count = |split: EvalSplit| {
        definition
            .cases
            .iter()
            .filter(|case| case.split == split)
            .count()
    };
    let missing: Vec<&str> = [
        (EvalSplit::Train, "train"),
        (EvalSplit::Validation, "validation"),
        (EvalSplit::HeldOut, "held_out"),
    ]
    .into_iter()
    .filter(|(split, _)| count(*split) == 0)
    .map(|(_, name)| name)
    .collect();
    if !missing.is_empty() {
        messages.insert(format!(
            "the draft has no {} cases; all three splits must be populated",
            missing.join(", ")
        ));
    }
    let validation = count(EvalSplit::Validation);
    if validation < floors.validation_min {
        messages.insert(format!(
            "the draft has {validation} validation cases; the floor is {}",
            floors.validation_min
        ));
    }
    let unique: BTreeSet<&str> = definition
        .cases
        .iter()
        .map(|case| case.case_id.as_str())
        .collect();
    if unique.len() != definition.cases.len() {
        messages.insert("the draft repeats a case_id".to_owned());
    }
    for case_id in unique {
        if !gents_documents::pack_spec::is_valid_pack_name(&case_id.replace('-', "_")) {
            messages.insert(format!(
                "case_id {case_id:?} cannot name a case file: with `-` read as `_`, it must be a lowercase letter followed by lowercase letters, digits and underscores"
            ));
        }
    }
    messages
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::super::draft::parse_reply;
    use super::super::fixtures::{case, dossier, good, OWNER, SLOT};
    use super::*;

    const FLOOR_ONE: Floors = Floors { validation_min: 1 };

    fn check(draft: &Draft, floors: &Floors) -> Result<(), Vec<String>> {
        let assembled = assemble(draft, None, OWNER, SLOT)?;
        validate(&assembled, &CheckRegistry::builtin(), &dossier(), floors)
    }

    fn only_message(draft: &Draft, floors: &Floors) -> String {
        let messages = check(draft, floors).unwrap_err();
        assert_eq!(messages.len(), 1, "{messages:?}");
        messages.into_iter().next().unwrap()
    }

    fn first_stage(draft: &mut Draft) -> &mut Value {
        &mut draft.cases[0]["stages"][0]
    }

    #[test]
    fn a_good_draft_validates_and_assembly_owns_subject_and_version() {
        assert_eq!(check(&good(), &FLOOR_ONE), Ok(()));

        let reply = format!(
            "```json\n{}\n```",
            json!({
                "definition": {
                    "definition_id": "canary-quality",
                    "title": "Canary quality",
                    "comparability_version": 7,
                    "subject": {"kind": "agent", "inference_slots": ["other"]},
                },
                "cases": good().cases,
            })
        );
        let draft = parse_reply(&reply).unwrap().unwrap();
        let assembled = assemble(&draft, Some("from-flag"), OWNER, SLOT).unwrap();
        let definition = &assembled.definition;
        assert_eq!(definition.definition_id, "from-flag");
        assert_eq!(definition.node_did, OWNER);
        assert_eq!(definition.comparability_version, 1);
        assert_eq!(definition.subject.inference_slots, vec![SLOT.to_owned()]);
        assert_eq!(definition.title.as_deref(), Some("Canary quality"));
        assert_eq!(definition.cases.len(), 3);
    }

    #[test]
    fn a_missing_definition_id_is_refused() {
        let mut draft = good();
        draft.definition_id = None;
        let messages = assemble(&draft, None, OWNER, SLOT).unwrap_err();
        assert!(messages[0].contains("--definition-id"), "{messages:?}");
    }

    #[test]
    fn an_unknown_check_names_the_case_and_stage() {
        let mut draft = good();
        first_stage(&mut draft)["checks"][0]["check"] = json!("no_such");
        let message = only_message(&draft, &FLOOR_ONE);
        assert!(message.contains("unknown check \"no_such\""), "{message}");
        assert!(message.contains("case train-a stage answer"), "{message}");
    }

    #[test]
    fn params_that_violate_the_schema_are_refused() {
        let mut draft = good();
        first_stage(&mut draft)["checks"][0]["params"] = json!({"name": "items"});
        let message = only_message(&draft, &FLOOR_ONE);
        assert!(message.contains("params"), "{message}");
        assert!(message.contains("min"), "{message}");
        assert!(
            message.contains("case train-a stage answer check captured_rows_count"),
            "{message}"
        );
    }

    #[test]
    fn schema_valid_params_are_held_to_their_check_against_the_stage() {
        let files_check = |path: &str| {
            let mut draft = good();
            let stage = first_stage(&mut draft);
            stage["capture"] = json!([{"kind": "file", "name": "files", "glob": "out/*.md"}]);
            stage["checks"][0] = json!({
                "check": "captured_files_match",
                "params": {"name": "files", "expect": [{"path": path, "exists": false}]},
                "tier": "acceptance",
            });
            draft
        };
        assert_eq!(check(&files_check("out/draft.md"), &FLOOR_ONE), Ok(()));
        let message = only_message(&files_check("notes/draft.md"), &FLOOR_ONE);
        assert_eq!(
            message,
            "case train-a stage answer check captured_files_match params: expect[0] \"notes/draft.md\" is outside capture files's glob \"out/*.md\", so the capture never holds it"
        );
    }

    #[test]
    fn a_capture_outside_the_subject_is_refused() {
        let mut draft = good();
        first_stage(&mut draft)["capture"][0]["collection"] = json!("Mailbox");
        let message = only_message(&draft, &FLOOR_ONE);
        assert!(message.contains("Mailbox"), "{message}");

        let mut draft = good();
        first_stage(&mut draft)["capture"][0]["fields"] = json!(["item_id", "colour"]);
        let message = only_message(&draft, &FLOOR_ONE);
        assert!(message.contains("colour"), "{message}");
    }

    #[test]
    fn runtime_captures_use_canonical_fields_without_becoming_subject_seeds() {
        for (collection, fields) in [
            (
                "AgentRequest",
                vec!["_docID", "request_id", "lifecycle_state", "input"],
            ),
            ("Tools", vec!["tools_id", "host", "datastore"]),
            (
                "TriggerFire",
                vec!["fire_key", "request_id", "source_doc_id"],
            ),
            ("FireOutcome", vec!["fire_key", "request_id"]),
        ] {
            let mut draft = good();
            let capture = &mut first_stage(&mut draft)["capture"][0];
            capture["collection"] = json!(collection);
            capture["fields"] = json!(fields);
            assert_eq!(check(&draft, &FLOOR_ONE), Ok(()), "{collection}");

            let stage = first_stage(&mut draft);
            stage["prompt"] = json!("");
            stage["seed"] = json!({"collection": collection, "document": {}});
            let message = only_message(&draft, &FLOOR_ONE);
            assert!(message.contains("seed: collection"), "{message}");
        }
    }

    #[test]
    fn unknown_runtime_fields_and_filters_are_rejected() {
        let mut draft = good();
        let capture = &mut first_stage(&mut draft)["capture"][0];
        capture["collection"] = json!("AgentRequest");
        capture["fields"] = json!(["request_id", "missing_field"]);
        let message = only_message(&draft, &FLOOR_ONE);
        assert!(message.contains("missing_field"), "{message}");
        assert!(message.contains("known:"), "{message}");

        let capture = &mut first_stage(&mut draft)["capture"][0];
        capture["fields"] = json!(["_docID", "request_id"]);
        capture["filter"] = json!({"_and": [
            {"node_did": {"_eq": OWNER}},
            {"_not": {"missing_field": {"_eq": "value"}}}
        ]});
        let message = only_message(&draft, &FLOOR_ONE);
        assert!(
            message.contains("filter key \"missing_field\""),
            "{message}"
        );
    }

    #[test]
    fn runtime_captures_reject_credential_backend_collection() {
        let mut draft = good();
        let capture = &mut first_stage(&mut draft)["capture"][0];
        capture["collection"] = json!("InferenceBackend");
        capture["fields"] = json!(["backend_id", "auth"]);
        let message = only_message(&draft, &FLOOR_ONE);
        assert!(message.contains("InferenceBackend"), "{message}");
        assert!(message.contains("credential collection"), "{message}");
    }

    #[test]
    fn subject_declarations_cannot_replace_canonical_runtime_fields() {
        let mut subject = dossier();
        subject
            .collections
            .insert("Tools".into(), BTreeSet::from(["invented".into()]));
        let mut draft = good();
        let capture = &mut first_stage(&mut draft)["capture"][0];
        capture["collection"] = json!("Tools");
        capture["fields"] = json!(["invented"]);
        let definition = assemble(&draft, None, OWNER, SLOT).unwrap().definition;
        let messages = capture_conformance(&definition, &subject);
        assert_eq!(messages.len(), 1, "{messages:?}");
        assert!(messages
            .first()
            .unwrap()
            .contains("has no field \"invented\""));
    }

    #[test]
    fn credential_collections_cannot_be_captured_through_subject_declarations() {
        for collection in gents_protocol::schemas::CREDENTIAL_COLLECTION_NAMES {
            let mut subject = dossier();
            subject
                .collections
                .insert((*collection).into(), BTreeSet::from(["credential".into()]));
            let mut draft = good();
            let capture = &mut first_stage(&mut draft)["capture"][0];
            capture["collection"] = json!(collection);
            capture["fields"] = json!(["credential"]);
            let definition = assemble(&draft, None, OWNER, SLOT).unwrap().definition;
            let messages = capture_conformance(&definition, &subject);
            assert_eq!(messages.len(), 1, "{messages:?}");
            assert!(messages.first().unwrap().contains("credential collection"));
        }
    }

    #[test]
    fn a_seed_outside_the_subject_is_refused() {
        let seed = |collection: &str| {
            let mut draft = good();
            let stage = first_stage(&mut draft);
            stage["prompt"] = json!("");
            stage["seed"] = json!({"collection": collection, "document": {"item_id": "a"}});
            draft
        };
        let message = only_message(&seed("Mailbox"), &FLOOR_ONE);
        assert!(
            message.contains("case train-a stage answer seed"),
            "{message}"
        );
        assert!(message.contains("Mailbox"), "{message}");

        assert_eq!(check(&seed("CanaryItem"), &FLOOR_ONE), Ok(()));
    }

    #[test]
    fn a_capture_filter_tests_only_fields_of_its_collection() {
        let mut draft = good();
        first_stage(&mut draft)["capture"][0]["filter"] = json!({
            "label": {"_eq": "one"},
            "_docID": {"_eq": "bae-1"},
            "_or": [{"item_id": {"_eq": "a"}}, {"_not": {"colour": {"_eq": "red"}}}],
        });
        let message = only_message(&draft, &FLOOR_ONE);
        assert!(
            message.contains("case train-a stage answer capture items"),
            "{message}"
        );
        assert!(message.contains("CanaryItem"), "{message}");
        assert!(message.contains("\"colour\""), "{message}");

        let mut draft = good();
        first_stage(&mut draft)["capture"][0]["filter"] =
            json!({"_and": [{"label": {"_eq": "one"}}, {"item_id": {"_in": ["a"]}}]});
        assert_eq!(check(&draft, &FLOOR_ONE), Ok(()));
    }

    #[test]
    fn a_file_capture_must_stay_in_the_workspace() {
        for glob in ["/etc/passwd", "../outside/*.txt"] {
            let mut draft = good();
            first_stage(&mut draft)["capture"] =
                json!([{"kind": "file", "name": "items", "glob": glob}]);
            let message = only_message(&draft, &FLOOR_ONE);
            assert!(message.contains(glob), "{message}");
        }
        let mut draft = good();
        first_stage(&mut draft)["capture"] =
            json!([{"kind": "file", "name": "items", "glob": "out/**/*.md"}]);
        assert_eq!(check(&draft, &FLOOR_ONE), Ok(()));
    }

    #[test]
    fn every_split_is_populated_and_validation_meets_its_floor() {
        let mut draft = good();
        draft.cases = vec![case("val-a", "validation")];
        let message = only_message(&draft, &FLOOR_ONE);
        assert!(message.contains("train, held_out"), "{message}");

        let mut draft = good();
        draft
            .cases
            .extend((0..4).map(|i| case(&format!("val-{i}"), "validation")));
        let message = only_message(&draft, &Floors { validation_min: 6 });
        assert!(message.contains("5 validation cases"), "{message}");
        assert!(message.contains('6'), "{message}");
    }

    #[test]
    fn a_case_id_that_cannot_name_a_case_file_is_refused() {
        for case_id in ["../../escape", "Train-A", "a/b", "train.a"] {
            let mut draft = good();
            draft.cases[0]["case_id"] = json!(case_id);
            let message = only_message(&draft, &FLOOR_ONE);
            assert!(
                message.contains(&format!("{case_id:?}")) && message.contains("case file"),
                "{message}"
            );
        }
    }

    #[test]
    fn the_definition_rules_run_before_catalog_captures_and_splits() {
        let mut draft = good();
        draft.cases[1]["case_id"] = json!("train-a");
        first_stage(&mut draft)["checks"][0]["check"] = json!("no_such");
        let message = only_message(&draft, &Floors { validation_min: 6 });
        assert!(message.contains("duplicate case_id train-a"), "{message}");
    }
}
