use std::collections::{BTreeMap, BTreeSet};

use gents_documents::{EvalCapture, EvalCase};
use gents_protocol::schemas::{AGENT_NAME, PAGE_NAME, TRIGGER_NAME};
use serde_json::{json, Value};

use super::continuations::matches;
use super::registry::{case_paths, definition, suites};
use super::shrinking::{Found, Open};

const OMITTED_WHEN_ON: [&str; 3] = [AGENT_NAME, TRIGGER_NAME, PAGE_NAME];
const FIELD: &str = "enabled";

#[rustfmt::skip]
const REQUIRES_ENABLED_TRUE: &[(&str, usize)] = &[];

#[test]
fn no_capture_or_expectation_requires_enabled_true_of_a_document_that_omits_it_when_on() {
    let mut found = Found::new();
    for suite in suites() {
        let paths = case_paths(&suite.dir);
        for case in &definition(&suite.dir).cases {
            let problems = enabled_problems(case);
            if !problems.is_empty() {
                found.insert(paths[&case.case_id].clone(), problems);
            }
        }
    }
    Open {
        list: "REQUIRES_ENABLED_TRUE",
        file: file!(),
        rule: "an Agent, Trigger or Page that is on stores no enabled field, so a capture filter accepts it with {\"enabled\": {\"_ne\": false}} and an expectation with a matches pattern that admits null, never by requiring true",
        cases: REQUIRES_ENABLED_TRUE,
    }
    .assert_only_shrinks(&found);
}

fn enabled_problems(case: &EvalCase) -> BTreeSet<String> {
    let mut problems = BTreeSet::new();
    for stage in &case.stages {
        let at = format!("stage {}", stage.stage_id);
        let captures: BTreeMap<&str, bool> = stage
            .capture
            .iter()
            .filter_map(|capture| match capture {
                EvalCapture::Documents {
                    name, collection, ..
                } => Some((
                    name.as_str(),
                    OMITTED_WHEN_ON.contains(&collection.as_str()),
                )),
                _ => None,
            })
            .collect();
        for capture in &stage.capture {
            let EvalCapture::Documents {
                name,
                collection,
                filter,
                signed_by,
                ..
            } = capture
            else {
                continue;
            };
            let required = if captures[name.as_str()] {
                required_true(filter)
            } else {
                0
            };
            if required > 0 {
                problems.insert(format!(
                    "{at} capture {name}: its {collection} filter requires {FIELD} to equal true {required} times"
                ));
            }
            let expected: usize = [Some(filter), signed_by.as_ref()]
                .into_iter()
                .flatten()
                .map(|reference| expected_true(reference, &captures, false))
                .sum();
            if expected > 0 {
                problems.insert(format!(
                    "{at} capture {name}: {expected} of its capture references expect {FIELD} to equal true"
                ));
            }
        }
        for (index, check) in stage.checks.iter().enumerate() {
            let expected = expected_true(&check.params, &captures, false);
            if expected > 0 {
                problems.insert(format!(
                    "{at} check {index} {}: {expected} of its expectations expect {FIELD} to equal true",
                    check.check
                ));
            }
        }
    }
    problems
}

fn required_true(filter: &Value) -> usize {
    match filter {
        Value::Object(fields) => fields
            .iter()
            .map(|(key, value)| {
                usize::from(key == FIELD && requires_true(value)) + required_true(value)
            })
            .sum(),
        Value::Array(values) => values.iter().map(required_true).sum(),
        _ => 0,
    }
}

fn requires_true(condition: &Value) -> bool {
    let holds = |document: Value| {
        matches(&json!({ FIELD: condition }), &document)
            .unwrap_or_else(|error| panic!("{FIELD} condition {condition}: {error}"))
    };
    holds(json!({ FIELD: true })) && !holds(json!({}))
}

fn expected_true(value: &Value, captures: &BTreeMap<&str, bool>, reads_omitting: bool) -> usize {
    match value {
        Value::Object(fields) => {
            let reads_omitting = reads_omitting
                || fields
                    .values()
                    .filter_map(Value::as_str)
                    .any(|name| captures.get(name).copied().unwrap_or(false));
            let expects = reads_omitting
                && fields.get("field").and_then(Value::as_str) == Some(FIELD)
                && fields.get("equals") == Some(&Value::Bool(true));
            usize::from(expects)
                + fields
                    .values()
                    .map(|value| expected_true(value, captures, reads_omitting))
                    .sum::<usize>()
        }
        Value::Array(values) => values
            .iter()
            .map(|value| expected_true(value, captures, reads_omitting))
            .sum(),
        _ => 0,
    }
}
