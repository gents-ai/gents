use std::collections::BTreeSet;

use gents_documents::{EvalCapture, EvalCase, EvalFixtures};
use gents_eval::runner::harness::URL_TOKEN;
use gents_pack::pack::AGENT_SLOT_REFERENCE_PREFIX;
use query::{DocumentMapping, Filter};
use serde_json::{Map, Value};

use super::registry::{case_paths, definition, suites};
use super::shrinking::{Found, Open};

const TRIAL_TOKEN: &str = "$trial";

#[rustfmt::skip]
const UNTIL_NEVER_WAITS: &[(&str, usize)] = &[];

#[test]
fn no_continuation_until_is_met_by_the_fixtures_or_names_an_unbound_token() {
    let mut found = Found::new();
    for suite in suites() {
        let definition = definition(&suite.dir);
        let paths = case_paths(&suite.dir);
        for case in &definition.cases {
            let problems = until_problems(case, definition.fixtures.as_ref());
            if !problems.is_empty() {
                found.insert(paths[&case.case_id].clone(), problems);
            }
        }
    }
    Open {
        list: "UNTIL_NEVER_WAITS",
        file: file!(),
        rule: "a stage's continuation prods until its until capture holds a row, reading that capture's filter with only $trial and $fixture_url bound, so the filter must match no fixture document of the case and hold no other binding token",
        cases: UNTIL_NEVER_WAITS,
    }
    .assert_only_shrinks(&found);
}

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
                ..
            } if name == &continuation.until => Some((collection, filter)),
            _ => None,
        });
        let Some((collection, filter)) = until else {
            problems.insert(format!(
                "{at}: names no documents capture of the stage, so the stage is never prodded"
            ));
            continue;
        };
        let mut tokens = BTreeSet::new();
        unbound_tokens(filter, &mut tokens);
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

fn unbound_tokens(value: &Value, tokens: &mut BTreeSet<String>) {
    match value {
        Value::String(text) if unbound(text) => {
            tokens.insert(text.clone());
        }
        Value::Array(values) => {
            for value in values {
                unbound_tokens(value, tokens);
            }
        }
        Value::Object(fields) => {
            for (key, value) in fields {
                if key.starts_with('$') {
                    tokens.insert(key.clone());
                } else {
                    unbound_tokens(value, tokens);
                }
            }
        }
        _ => {}
    }
}

fn unbound(text: &str) -> bool {
    text.starts_with(AGENT_SLOT_REFERENCE_PREFIX)
        || (text.starts_with('$') && !text.starts_with(TRIAL_TOKEN) && !text.starts_with(URL_TOKEN))
}

pub(super) fn matches(filter: &Value, document: &Value) -> Result<bool, String> {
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
