use std::collections::{BTreeMap, BTreeSet};

use gents_documents::{cluster_token, ClusterTokenKind, EvalCapture, EvalCase, EvalFixtures};
use gents_pack::pack::AGENT_SLOT_REFERENCE_PREFIX;
use gents_protocol::schemas::{AGENT_NAME, PAGE_NAME, TRIGGER_NAME};
use query::{DocumentMapping, Filter};
use serde_json::{json, Map, Value};

use super::load::{Loaded, Suite};
use super::{Area, Problems};
use crate::runner::harness::URL_TOKEN;

const TRIAL_TOKEN: &str = "$trial";
const OMITTED_WHEN_ON: [&str; 3] = [AGENT_NAME, TRIGGER_NAME, PAGE_NAME];
const ENABLED: &str = "enabled";

pub(super) fn check(suite: &Suite, loaded: &Loaded, problems: &mut Problems) {
    let definition = &loaded.definition;
    for case in &definition.cases {
        let at = suite.case_at(loaded, &case.case_id);
        for problem in until_problems(case, definition.fixtures.as_ref()) {
            problems.add(Area::Continuation, &at, problem);
        }
        for problem in enabled_problems(case) {
            problems.add(Area::Enabled, &at, problem);
        }
    }
}

/// A stage's continuation prods until its `until` capture holds a row on the node that capture reads, reading its filter with only `$trial`, `$fixture_url` and the case's cluster tokens bound, so the filter must match no fixture document that node installs and hold no other binding token.
fn until_problems(case: &EvalCase, shared: Option<&EvalFixtures>) -> BTreeSet<String> {
    let mut problems = BTreeSet::new();
    for stage in &case.stages {
        let Some(continuation) = &stage.continuation else {
            continue;
        };
        let at = format!("stage {} until {}", stage.stage_id, continuation.until);
        let until = stage.capture.iter().find_map(|capture| match capture {
            EvalCapture::Documents {
                name,
                collection,
                filter,
                node,
                ..
            } if name == &continuation.until => Some((collection, filter, node.or(stage.node))),
            _ => None,
        });
        let Some((collection, filter, node)) = until else {
            problems.insert(format!(
                "{at}: names no documents capture of the stage, so the stage is never prodded"
            ));
            continue;
        };
        let mut tokens = BTreeSet::new();
        unbound_tokens(filter, case.node_count(), &mut tokens);
        if !tokens.is_empty() {
            problems.insert(format!(
                "{at}: its filter holds {tokens:?}, which a continuation does not bind"
            ));
            continue;
        }
        let documents = shared
            .into_iter()
            .chain(&case.fixtures)
            .flat_map(|fixtures| &fixtures.documents)
            .filter(|fixture| &fixture.collection == collection)
            .filter(|fixture| fixture.node.is_none_or(|held| held == node.unwrap_or(0)))
            .map(|fixture| &fixture.document);
        problems.extend(
            replay(filter, documents)
                .into_iter()
                .map(|problem| format!("{at}: its {collection} filter {filter} {problem}")),
        );
    }
    problems
}

fn replay<'a, I>(filter: &Value, documents: I) -> Vec<String>
where
    I: Iterator<Item = &'a Value>,
{
    let mut problems = Vec::new();
    let mut met = Vec::new();
    for document in documents {
        match matches(filter, document) {
            Ok(true) => met.push(document),
            Ok(false) => {}
            Err(error) => problems.push(format!(
                "cannot be replayed against the fixture {document}: {error}"
            )),
        }
    }
    if let Some(first) = met.first() {
        problems.push(format!(
            "already matches {} fixture documents, the first {first}",
            met.len()
        ));
    }
    problems
}

fn unbound_tokens(value: &Value, nodes: usize, tokens: &mut BTreeSet<String>) {
    match value {
        Value::String(text) if unbound(text, nodes) => {
            tokens.insert(text.clone());
        }
        Value::Array(values) => {
            for value in values {
                unbound_tokens(value, nodes, tokens);
            }
        }
        Value::Object(fields) => {
            for (key, value) in fields {
                if key.starts_with('$') {
                    tokens.insert(key.clone());
                } else {
                    unbound_tokens(value, nodes, tokens);
                }
            }
        }
        _ => {}
    }
}

fn unbound(text: &str, nodes: usize) -> bool {
    text.starts_with(AGENT_SLOT_REFERENCE_PREFIX)
        || (text.starts_with('$')
            && !text.starts_with(TRIAL_TOKEN)
            && !text.starts_with(URL_TOKEN)
            && !names_a_node(text, nodes))
}

fn names_a_node(text: &str, nodes: usize) -> bool {
    ClusterTokenKind::ALL
        .iter()
        .any(|kind| (0..nodes).any(|node| text.starts_with(&cluster_token(node, *kind))))
}

fn matches(filter: &Value, document: &Value) -> Result<bool, String> {
    let conditions = match filter {
        Value::Null => Map::new(),
        Value::Object(conditions) => conditions.clone(),
        other => return Err(format!("a filter is an object, not {other}")),
    };
    let filter = Filter::from_conditions(conditions);
    let names: BTreeSet<String> = document
        .as_object()
        .into_iter()
        .flat_map(|fields| fields.keys().cloned())
        .chain(filter.referenced_fields())
        .collect();
    let mut mapping = DocumentMapping::new();
    let mut fields = Vec::with_capacity(names.len());
    for (index, name) in names.into_iter().enumerate() {
        fields.push(document.get(&name).cloned());
        mapping.add(index, name);
    }
    filter
        .matches(&fields, &mapping)
        .map_err(|error| error.to_string())
}

/// An Agent, Trigger or Page that is on stores no `enabled` field, so a capture filter accepts it with `{"enabled": {"_ne": false}}` and an expectation with a `matches` pattern that admits null, never by requiring true.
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
            if captures.get(name.as_str()).copied().unwrap_or(false) {
                match required_true(filter) {
                    Ok(0) => {}
                    Ok(required) => {
                        problems.insert(format!(
                            "{at} capture {name}: its {collection} filter requires {ENABLED} to equal true {required} times"
                        ));
                    }
                    Err(error) => {
                        problems.insert(format!(
                            "{at} capture {name}: its {collection} filter's {ENABLED} condition cannot be replayed: {error}"
                        ));
                    }
                }
            }
            let expected: usize = [Some(filter), signed_by.as_ref()]
                .into_iter()
                .flatten()
                .map(|reference| expected_true(reference, &captures, false))
                .sum();
            if expected > 0 {
                problems.insert(format!(
                    "{at} capture {name}: {expected} of its capture references expect {ENABLED} to equal true"
                ));
            }
        }
        for (index, check) in stage.checks.iter().enumerate() {
            let expected = expected_true(&check.params, &captures, false);
            if expected > 0 {
                problems.insert(format!(
                    "{at} check {index} {}: {expected} of its expectations expect {ENABLED} to equal true",
                    check.check
                ));
            }
        }
    }
    problems
}

fn required_true(filter: &Value) -> Result<usize, String> {
    match filter {
        Value::Object(fields) => {
            let mut required = 0;
            for (key, value) in fields {
                if key == ENABLED && requires_true(value)? {
                    required += 1;
                }
                required += required_true(value)?;
            }
            Ok(required)
        }
        Value::Array(values) => values.iter().map(required_true).sum(),
        _ => Ok(0),
    }
}

fn requires_true(condition: &Value) -> Result<bool, String> {
    let holds = |document: Value| matches(&json!({ ENABLED: condition }), &document);
    Ok(holds(json!({ ENABLED: true }))? && !holds(json!({}))?)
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
                && fields.get("field").and_then(Value::as_str) == Some(ENABLED)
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
