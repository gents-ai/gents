//! What a case declares for the trial harness itself. `EvalCase` is closed, so
//! a declaration rides in the fields a case already has, under names that
//! begin with `$` and so can never name a collection.

pub mod server;

use std::collections::BTreeSet;

use gents_documents::{EvalCapture, EvalCase, EvalFixtures, EvalStage};
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::runner::embedded::executor::SETTLE_QUIET;
use crate::runner::executor::{Capture, FixtureDocument, TrialSpec};

/// A fixture document of this collection declares the trial's fixture server.
pub const SERVER_COLLECTION: &str = "$fixture_server";
/// A documents capture of this collection reads what the fixture server received.
pub const REQUESTS_COLLECTION: &str = "$fixture_requests";
/// A stage seed of this collection makes one schedule fire now.
pub const FIRE_SCHEDULE: &str = "$fire_schedule";
/// A stage seed of this collection delivers one document to a callback binding.
pub const DELIVER_CALLBACK: &str = "$deliver_callback";
/// Replaced by the fixture server's address wherever a case's text holds it.
pub const URL_TOKEN: &str = "$fixture_url";

const RESERVED: [&str; 4] = [
    SERVER_COLLECTION,
    REQUESTS_COLLECTION,
    FIRE_SCHEDULE,
    DELIVER_CALLBACK,
];

#[derive(Debug, thiserror::Error)]
pub enum HarnessError {
    #[error("{what} is not a valid declaration: {source}")]
    Declaration {
        what: &'static str,
        #[source]
        source: serde_json::Error,
    },
    #[error("{0}")]
    Refused(String),
    #[error("the fixture server could not listen on loopback: {0}")]
    Listen(#[source] std::io::Error),
}

type Result<T, E = HarnessError> = std::result::Result<T, E>;

fn refused<T>(reason: impl Into<String>) -> Result<T> {
    Err(HarnessError::Refused(reason.into()))
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerFixture {
    #[serde(default)]
    pub routes: Vec<Route>,
    #[serde(default)]
    pub mcp: Option<McpFixture>,
}

/// One fixed HTTP response. Of the routes of a path, the one whose
/// `from_stage` began most recently answers; a route without one answers from
/// the first stage.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Route {
    pub path: String,
    #[serde(default)]
    pub method: Option<String>,
    #[serde(default = "ok")]
    pub status: u16,
    #[serde(default)]
    pub content_type: Option<String>,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub json: Option<Value>,
    #[serde(default)]
    pub from_stage: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpFixture {
    #[serde(default = "mcp_path")]
    pub path: String,
    pub tools: Vec<McpTool>,
}

/// One MCP tool with a fixed result: text when `result` is a string,
/// structured content otherwise.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpTool {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "any_object")]
    pub input_schema: Map<String, Value>,
    pub result: Value,
    #[serde(default)]
    pub is_error: bool,
    #[serde(default)]
    pub from_stage: Option<String>,
}

fn ok() -> u16 {
    200
}

fn mcp_path() -> String {
    "/mcp".to_owned()
}

fn any_object() -> Map<String, Value> {
    let mut schema = Map::new();
    schema.insert("type".to_owned(), Value::String("object".to_owned()));
    schema
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScheduleSelector {
    #[serde(default)]
    pub schedule_id: Option<String>,
    #[serde(default)]
    pub trigger_id: Option<String>,
    #[serde(default)]
    pub task_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CallbackDelivery {
    pub binding_id: String,
    pub document: Value,
}

#[derive(Clone, Debug, PartialEq)]
pub enum StageAction {
    FireSchedule(ScheduleSelector),
    DeliverCallback(CallbackDelivery),
}

impl StageAction {
    /// The action a stage seed names, or none for a seed that is a document.
    pub fn of_seed(collection: &str, document: &Value) -> Result<Option<Self>> {
        match collection {
            FIRE_SCHEDULE => declared("a $fire_schedule seed", document)
                .map(|selector| Some(Self::FireSchedule(selector))),
            DELIVER_CALLBACK => {
                let delivery: CallbackDelivery = declared("a $deliver_callback seed", document)?;
                if delivery.binding_id.trim().is_empty() || !delivery.document.is_object() {
                    return refused(
                        "a $deliver_callback seed names a binding_id and a document object",
                    );
                }
                Ok(Some(Self::DeliverCallback(delivery)))
            }
            other if other.starts_with('$') => {
                refused(format!("{other:?} is no stage seed the harness knows"))
            }
            _ => Ok(None),
        }
    }
}

fn declared<T>(what: &'static str, document: &Value) -> Result<T>
where
    T: serde::de::DeserializeOwned,
{
    T::deserialize(document).map_err(|source| HarnessError::Declaration { what, source })
}

/// The fixture server `documents` declare: every `$fixture_server` document
/// adds its routes, and at most one of them declares the MCP service.
pub fn server_fixture<'a, I>(documents: I, stages: &[&str]) -> Result<Option<ServerFixture>>
where
    I: IntoIterator<Item = (&'a str, &'a Value)>,
{
    let mut merged: Option<ServerFixture> = None;
    for (collection, document) in documents {
        if collection != SERVER_COLLECTION {
            continue;
        }
        let one: ServerFixture = declared("a $fixture_server document", document)?;
        let server = merged.get_or_insert_with(ServerFixture::default);
        server.routes.extend(one.routes);
        if let Some(mcp) = one.mcp {
            if server.mcp.replace(mcp).is_some() {
                return refused("two $fixture_server documents declare an MCP service");
            }
        }
    }
    if let Some(server) = &merged {
        well_formed(server, stages)?;
    }
    Ok(merged)
}

fn well_formed(server: &ServerFixture, stages: &[&str]) -> Result<()> {
    let known =
        |stage: &Option<String>| stage.as_deref().is_none_or(|stage| stages.contains(&stage));
    let rooted = |path: &str| {
        path.starts_with('/')
            && !path.contains(['?', '#', ' ', '{', '}', '*'])
            && !path.contains("//")
    };
    for route in &server.routes {
        let path = &route.path;
        if !rooted(path) {
            return refused(format!(
                "route path {path:?} must begin with / and carry no query"
            ));
        }
        if !(100..=599).contains(&route.status) {
            return refused(format!(
                "route {path} status {} is no HTTP status",
                route.status
            ));
        }
        if route.body.is_some() && route.json.is_some() {
            return refused(format!("route {path} gives both body and json"));
        }
        if !known(&route.from_stage) {
            return refused(format!(
                "route {path} from_stage names no stage of the case"
            ));
        }
    }
    let Some(mcp) = &server.mcp else {
        return Ok(());
    };
    if !rooted(&mcp.path) || mcp.path == "/" || mcp.path.ends_with('/') {
        return refused(format!("MCP path {:?} must be a path below /", mcp.path));
    }
    let below = format!("{}/", mcp.path);
    if server
        .routes
        .iter()
        .any(|route| route.path == mcp.path || route.path.starts_with(&below))
    {
        return refused(format!("a route sits under the MCP path {}", mcp.path));
    }
    for tool in &mcp.tools {
        if tool.name.trim().is_empty() {
            return refused("an MCP tool has no name");
        }
        if !known(&tool.from_stage) {
            return refused(format!(
                "MCP tool {} from_stage names no stage of the case",
                tool.name
            ));
        }
    }
    Ok(())
}

/// `spec` as its trial runs it: without its harness declarations, and with
/// `url` wherever its text holds [`URL_TOKEN`].
pub fn bound(spec: &TrialSpec, url: Option<&str>) -> TrialSpec {
    let mut spec = spec.clone();
    spec.fixtures
        .documents
        .retain(|document| document.collection != SERVER_COLLECTION);
    let Some(url) = url else {
        return spec;
    };
    for document in &mut spec.fixtures.documents {
        bind_value(&mut document.document, url);
    }
    for file in &mut spec.fixtures.files {
        if let Ok(text) = std::str::from_utf8(&file.contents) {
            if text.contains(URL_TOKEN) {
                file.contents = text.replace(URL_TOKEN, url).into_bytes();
            }
        }
    }
    for stage in &mut spec.stages {
        stage.prompt = stage.prompt.replace(URL_TOKEN, url);
        if let Some(continuation) = &mut stage.continuation {
            continuation.prompt = continuation.prompt.replace(URL_TOKEN, url);
        }
        if let Some(seed) = &mut stage.seed {
            bind_value(&mut seed.document, url);
        }
        for capture in &mut stage.captures {
            if let Capture::Documents { filter, .. } = capture {
                bind_value(filter, url);
            }
        }
    }
    spec
}

fn bind_value(value: &mut Value, url: &str) {
    match value {
        Value::String(text) if text.contains(URL_TOKEN) => *text = text.replace(URL_TOKEN, url),
        Value::Array(values) => values.iter_mut().for_each(|value| bind_value(value, url)),
        Value::Object(fields) => fields.values_mut().for_each(|value| bind_value(value, url)),
        _ => {}
    }
}

fn holds_token(value: &Value) -> bool {
    match value {
        Value::String(text) => text.contains(URL_TOKEN),
        Value::Array(values) => values.iter().any(holds_token),
        Value::Object(fields) => fields.values().any(holds_token),
        _ => false,
    }
}

/// The fixture server a trial's fixtures declare.
pub fn trial_server(spec: &TrialSpec) -> Result<Option<ServerFixture>> {
    let stages: Vec<&str> = spec
        .stages
        .iter()
        .map(|stage| stage.stage_id.as_str())
        .collect();
    server_fixture(pairs(&spec.fixtures.documents), &stages)
}

fn pairs(documents: &[FixtureDocument]) -> impl Iterator<Item = (&str, &Value)> {
    documents
        .iter()
        .map(|document| (document.collection.as_str(), &document.document))
}

/// The rows of `requests` a `$fixture_requests` capture keeps: those whose
/// fields equal every `{field: {_eq: value}}` of `filter`, cut to `fields`
/// when any are named.
pub fn select_requests(
    requests: &[Value],
    filter: &Value,
    fields: &[String],
) -> Result<Vec<Value>> {
    let wanted = equalities(filter)?;
    Ok(requests
        .iter()
        .filter(|row| {
            wanted
                .iter()
                .all(|(field, value)| row.get(field.as_str()).unwrap_or(&Value::Null) == *value)
        })
        .map(|row| {
            if fields.is_empty() {
                return row.clone();
            }
            Value::Object(
                fields
                    .iter()
                    .map(|field| {
                        (
                            field.clone(),
                            row.get(field).cloned().unwrap_or(Value::Null),
                        )
                    })
                    .collect(),
            )
        })
        .collect())
}

fn equalities(filter: &Value) -> Result<Vec<(&String, &Value)>> {
    let Some(fields) = filter.as_object() else {
        return if filter.is_null() {
            Ok(Vec::new())
        } else {
            unsupported()
        };
    };
    fields
        .iter()
        .map(|(field, test)| match test.as_object() {
            Some(test) if test.len() == 1 => test
                .get("_eq")
                .map_or_else(unsupported, |value| Ok((field, value))),
            _ => unsupported(),
        })
        .collect()
}

fn unsupported<T>() -> Result<T> {
    refused("a $fixture_requests filter is an object of {field: {\"_eq\": value}}")
}

/// Every way `case` misuses the harness names, for a suite's tests and the
/// run's freeze to refuse before a trial runs.
pub fn case_problems(case: &EvalCase, shared: Option<&EvalFixtures>) -> Vec<String> {
    let mut problems = Vec::new();
    let stages: Vec<&str> = case
        .stages
        .iter()
        .map(|stage| stage.stage_id.as_str())
        .collect();
    let fixtures: Vec<&EvalFixtures> = shared.into_iter().chain(&case.fixtures).collect();
    let documents = fixtures
        .iter()
        .flat_map(|fixtures| &fixtures.documents)
        .map(|document| (document.collection.as_str(), &document.document));
    let server = match server_fixture(documents.clone(), &stages) {
        Ok(server) => server.is_some(),
        Err(error) => {
            problems.push(error.to_string());
            true
        }
    };
    for (collection, _) in documents.clone() {
        if collection.starts_with('$') && collection != SERVER_COLLECTION {
            problems.push(format!(
                "fixture document collection {collection:?} is no fixture the harness knows"
            ));
        }
    }
    let mut tokens = documents.clone().any(|(_, document)| holds_token(document))
        || fixtures
            .iter()
            .flat_map(|fixtures| &fixtures.files)
            .any(|file| file.contents.contains(URL_TOKEN));
    for stage in &case.stages {
        let found = stage_problems(stage, server);
        tokens |= found.tokens;
        problems.extend(
            found
                .problems
                .into_iter()
                .map(|problem| format!("stage {}: {problem}", stage.stage_id)),
        );
    }
    if tokens && !server {
        problems.push(format!(
            "{URL_TOKEN} is used and no $fixture_server document declares a server"
        ));
    }
    problems.extend(case.topology_problems(shared));
    problems
}

#[derive(Default)]
struct StageProblems {
    tokens: bool,
    problems: Vec<String>,
}

fn stage_problems(stage: &EvalStage, server: bool) -> StageProblems {
    let mut found = StageProblems {
        tokens: stage.prompt.contains(URL_TOKEN)
            || stage
                .continuation
                .as_ref()
                .is_some_and(|continuation| continuation.prompt.contains(URL_TOKEN)),
        problems: Vec::new(),
    };
    let mut action = None;
    if let Some(seed) = &stage.seed {
        found.tokens |= holds_token(&seed.document);
        match StageAction::of_seed(&seed.collection, &seed.document) {
            Ok(named) => action = named,
            Err(error) => found.problems.push(error.to_string()),
        }
    }
    if action.is_some() && !stage.expect_fire {
        found.problems.push(
            "a harness seed always expects its automation to run; drop expect_fire".to_owned(),
        );
    } else if stage.seed.is_some()
        && !stage.expect_fire
        && stage
            .deadline_secs
            .is_some_and(|secs| secs <= SETTLE_QUIET.as_secs())
    {
        found.problems.push(format!(
            "expect_fire: false needs deadline_secs > {} (the quiet window), or none",
            SETTLE_QUIET.as_secs()
        ));
    }
    let mut request_captures = BTreeSet::new();
    for capture in &stage.capture {
        let name = capture.name();
        match capture {
            EvalCapture::Documents {
                collection,
                filter,
                signer,
                signed_by,
                ..
            } if collection == REQUESTS_COLLECTION => {
                request_captures.insert(name);
                if !server {
                    found.problems.push(format!(
                        "capture {name}: no $fixture_server document declares a server"
                    ));
                }
                if *signer || signed_by.is_some() {
                    found.problems.push(format!(
                        "capture {name}: $fixture_requests has no DefraDB document signers"
                    ));
                }
                if let Err(error) = equalities(filter) {
                    found.problems.push(format!("capture {name}: {error}"));
                }
            }
            EvalCapture::Documents {
                collection, filter, ..
            } => {
                found.tokens |= holds_token(filter);
                if collection.starts_with('$') {
                    found.problems.push(format!(
                        "capture {name}: {collection:?} is no capture the harness knows"
                    ));
                }
            }
            EvalCapture::Runs { of_seed: true, .. }
                if matches!(action, Some(StageAction::FireSchedule(_))) =>
            {
                found.problems.push(format!(
                    "capture {name}: a schedule fire has no seed document; select its runs by trigger_id"
                ));
            }
            _ => {}
        }
    }
    if stage
        .continuation
        .as_ref()
        .is_some_and(|continuation| request_captures.contains(continuation.until.as_str()))
    {
        found.problems.push(
            "continuation until must name a capture of a collection, not $fixture_requests"
                .to_owned(),
        );
    }
    found
}

/// Whether `collection` is a harness name rather than a collection.
pub fn reserved(collection: &str) -> bool {
    RESERVED.contains(&collection)
}

#[cfg(test)]
mod tests;
