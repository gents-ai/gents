use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gents::eval::{CaseTrialScore, OutcomeKind, SCORE_BP_MAX};
use gents_documents::{EvalCapture, EvalCase, EvalStage, EvalTier};
use gents_eval::checks::captured_files_match::{text_paths, CapturedFilesMatch};
use gents_eval::checks::{verdict_detail, Check, CheckRegistry};
use gents_eval::runner::embedded::observe::{MessageEvidence, ToolCallEvidence};
use gents_eval::runner::{
    grade, trial_score, CaptureResult, FileRef, ScriptedExecutor, StageEvidence, TrialEvidence,
    VerdictRow,
};
use gents_store::config_client::ConfigAccess;
use gents_store::schema::catalog::is_runtime_collection;
use serde::Deserialize;
use serde_json::Value;

use super::registry::{case_paths, definition, engineer_subject, fixtures, json, suites, OWNER};

#[rustfmt::skip]
const UNVECTORED: &[(&str, usize)] = &[
    ("agent_config", 7),
    ("agent_delegation", 10),
    ("automation_graphs", 7),
    ("composite_apps", 16),
    ("datastore_and_acp", 17),
    ("hygiene_smoke", 22),
    ("inference_config", 5),
    ("native_packs", 2),
    ("packs", 4),
    ("plugin_authoring", 9),
    ("sessions_smoke", 5),
    ("skills_smoke", 3),
    ("workflows", 8),
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VectorFile {
    case_id: String,
    vectors: Vec<Vector>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Vector {
    name: String,
    kind: Kind,
    #[serde(default)]
    base: Option<String>,
    #[serde(default)]
    fails: BTreeSet<String>,
    stages: BTreeMap<String, StageVector>,
}

#[derive(Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
enum Kind {
    NoOp,
    Canary,
    Valid,
}

#[derive(Deserialize, Clone, Default)]
#[serde(deny_unknown_fields)]
struct StageVector {
    #[serde(default)]
    documents: BTreeMap<String, Vec<Value>>,
    #[serde(default)]
    files: BTreeMap<String, BTreeMap<String, String>>,
    #[serde(default)]
    schema: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    policies: BTreeMap<String, BTreeMap<String, schema::PolicyDescription>>,
    #[serde(default)]
    absent: BTreeSet<String>,
    #[serde(default)]
    final_message: Option<String>,
    #[serde(default)]
    tool_calls: Option<Vec<ToolCallEvidence>>,
    #[serde(default)]
    prods: Option<u32>,
}

impl StageVector {
    fn captures(&self) -> impl Iterator<Item = &String> {
        self.documents
            .keys()
            .chain(self.files.keys())
            .chain(self.schema.keys())
            .chain(&self.absent)
    }

    fn sections(&self, capture: &str) -> Vec<&'static str> {
        [
            ("documents", self.documents.contains_key(capture)),
            ("files", self.files.contains_key(capture)),
            ("schema", self.schema.contains_key(capture)),
            ("absent", self.absent.contains(capture)),
        ]
        .into_iter()
        .filter_map(|(section, given)| given.then_some(section))
        .collect()
    }

    fn overlay(&mut self, over: &StageVector) {
        for name in over.captures() {
            self.documents.remove(name);
            self.files.remove(name);
            self.schema.remove(name);
            if !over.schema.contains_key(name) {
                self.policies.remove(name);
            }
            self.absent.remove(name);
        }
        self.documents.extend(over.documents.clone());
        self.files.extend(over.files.clone());
        self.schema.extend(over.schema.clone());
        self.policies.extend(over.policies.clone());
        self.absent.extend(over.absent.iter().cloned());
        if let Some(message) = &over.final_message {
            self.final_message = Some(message.clone());
        }
        if let Some(calls) = &over.tool_calls {
            self.tool_calls = Some(calls.clone());
        }
        self.prods = over.prods.or(self.prods);
    }
}

struct Vectored {
    path: PathBuf,
    case: EvalCase,
    declared: Declared,
    raw: Value,
    file: VectorFile,
}

type Declared = BTreeMap<String, BTreeSet<String>>;

#[derive(Default)]
struct Scan {
    vectored: Vec<Vectored>,
    expected: BTreeSet<PathBuf>,
    unvectored: BTreeMap<String, usize>,
}

type Schemas = BTreeMap<(Vec<String>, Vec<String>), Vec<Value>>;

#[tokio::test]
async fn every_grader_vector_scores_as_its_kind_requires() {
    let registry = CheckRegistry::builtin();
    let mut schemas = Schemas::new();
    let mut misscored = Vec::new();
    for vectored in scan().vectored {
        for vector in &vectored.file.vectors {
            let evidence = evidence(&vectored, vector, &mut schemas).await;
            let rows = grade(&vectored.case, &evidence, &registry);
            if let Some(problem) = misscore(&vectored.case, vector, &rows) {
                misscored.push(format!(
                    "{} / {}: {problem}",
                    vectored.path.display(),
                    vector.name
                ));
            }
        }
    }
    assert!(
        misscored.is_empty(),
        "these grader vectors score other than their kind requires: a no_op and a canary score 0, a canary fails exactly the acceptance checks its fails names, a valid vector scores {SCORE_BP_MAX}, and no check of any tier ends in a grader outcome.\n\n{}",
        misscored.join("\n\n")
    );
}

#[test]
fn cases_without_grader_vectors_only_shrink() {
    let scan = scan();
    let mut problems: Vec<String> = scan.vectored.iter().flat_map(file_problems).collect();
    problems.extend(orphans(&scan.expected));
    assert!(
        problems.is_empty(),
        "grader vector files must follow the format {} reads:\n{}",
        file!(),
        problems.join("\n")
    );
    let open: BTreeMap<String, usize> = UNVECTORED
        .iter()
        .map(|(suite, count)| ((*suite).to_owned(), *count))
        .collect();
    assert_eq!(
        open.len(),
        UNVECTORED.len(),
        "UNVECTORED lists a suite twice"
    );
    let grown: Vec<String> = scan
        .unvectored
        .iter()
        .filter(|(suite, count)| **count > open.get(*suite).copied().unwrap_or(0))
        .map(|(suite, count)| format!("  {suite}: {count} cases without one"))
        .collect();
    assert!(
        grown.is_empty(),
        "every new case gets a grader vector file at {}/<suite dir>/<case file name>; these suites have more cases without one than UNVECTORED in {} allows:\n{}",
        vectors_dir().display(),
        file!(),
        grown.join("\n")
    );
    assert!(
        scan.unvectored == open,
        "cases without grader vectors only shrink; replace UNVECTORED in {} with:\n\n{}",
        file!(),
        render(&scan.unvectored)
    );
}

#[test]
fn every_acceptance_check_of_a_vectored_case_is_failed_by_a_canary() {
    let registry = CheckRegistry::builtin();
    let mut unproven = Vec::new();
    for vectored in scan().vectored {
        let rows = grade(&vectored.case, &trial_evidence(Vec::new()), &registry);
        let failed: BTreeSet<&String> = vectored
            .file
            .vectors
            .iter()
            .filter(|vector| vector.kind == Kind::Canary)
            .flat_map(|vector| &vector.fails)
            .collect();
        let never: Vec<String> = row_names(&rows, counted)
            .into_iter()
            .filter(|name| !failed.contains(name))
            .collect();
        if !never.is_empty() {
            unproven.push(format!("{}: {never:?}", vectored.path.display()));
        }
    }
    assert!(
        unproven.is_empty(),
        "a canary shows an acceptance check can fail; these weighted acceptance checks, named <stage>/<check>, are in no canary's fails, so add a canary that fails each:\n{}",
        unproven.join("\n")
    );
}

#[tokio::test]
async fn a_vector_states_a_bound_policy_and_each_rows_signers() {
    let stage: EvalStage = serde_json::from_value(serde_json::json!({
        "stage_id": "build",
        "prompt": "Keep tickets private to whoever files them.",
        "capture": [
            {"kind": "schema", "name": "live", "collections": ["Ticket"]},
            {"kind": "documents", "name": "tickets", "collection": "Ticket", "filter": {},
             "fields": ["title"], "signer": true},
            {"kind": "documents", "name": "helper_tickets", "collection": "Ticket", "filter": {},
             "fields": ["title"],
             "signed_by": {"$capture": {"capture": "agents",
                 "source_match": {"field": "display_name", "equals": "Helper"},
                 "field": "agent_did"}}}
        ],
        "checks": [
            {"check": "schema_matches", "tier": "acceptance", "params": {
                "name": "live", "sdl": "type Ticket { title: String }",
                "policy": {"Ticket": {"resource": "ticket"}}}},
            {"check": "captured_fields_match", "tier": "acceptance", "params": {
                "name": "tickets",
                "expect": [{"field": "_signer.created", "equals": "gents:agent-slot:engineer"}]}}
        ]
    }))
    .unwrap();
    let vector = |policy: &str, creator: &str| -> StageVector {
        serde_json::from_value(serde_json::json!({
            "schema": {"live": ["type Ticket { title: String }"]},
            "policies": {"live": {"Ticket": {"ID": "policy-1", "ResourceName": policy}}},
            "documents": {"tickets": [{"_docID": "bae-1", "title": "Leak", "_signer": {
                "created": creator, "latest": creator, "writers": [creator], "unsigned": false}}]},
            "absent": ["helper_tickets"]
        }))
        .unwrap()
    };
    let registry = CheckRegistry::builtin();
    let mut schemas = Schemas::new();
    for (policy, creator, passing) in [
        ("ticket", "did:key:test-engineer", [true, true]),
        ("other", "did:key:someone-else", [false, false]),
    ] {
        let given = vector(policy, creator);
        assert_eq!(
            capture_problems(&stage, &given, &Declared::new()),
            Vec::<String>::new()
        );
        let evidence = stage_evidence(&stage, &given, &mut schemas).await;
        let passed: Vec<bool> = stage
            .checks
            .iter()
            .map(|check| {
                registry
                    .evaluate_bound(&check.check, &check.params, &evidence)
                    .unwrap()
                    .kind
                    == OutcomeKind::Passed
            })
            .collect();
        assert_eq!(passed, passing, "{policy} {creator}");
    }
    let unbound: StageVector = serde_json::from_value(serde_json::json!({
        "policies": {"live": {"Ticket": {"ID": "policy-1", "ResourceName": "ticket"}}}
    }))
    .unwrap();
    assert!(capture_problems(&stage, &unbound, &Declared::new())
        .contains(&"policies names live, which is not given under schema".to_owned()));
}

fn vectors_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/onboarding_evals/vectors")
}

fn scan() -> Scan {
    let mut scan = Scan::default();
    for suite in suites() {
        let suite_dir = suite.dir.strip_prefix(fixtures()).unwrap().to_owned();
        let definition = definition(&suite.dir);
        let cases = &definition.cases;
        for (case_id, case_path) in case_paths(&suite.dir) {
            let path = vectors_dir()
                .join(&suite_dir)
                .join(Path::new(&case_path).file_name().unwrap());
            scan.expected.insert(path.clone());
            if !path.exists() {
                *scan
                    .unvectored
                    .entry(suite_dir.to_string_lossy().replace('\\', "/"))
                    .or_default() += 1;
                continue;
            }
            let case = cases
                .iter()
                .find(|case| case.case_id == case_id)
                .unwrap()
                .clone();
            let declared = declared(
                definition
                    .fixtures
                    .iter()
                    .chain(&case.fixtures)
                    .flat_map(|fixtures| &fixtures.schemas),
            );
            let raw = json(&path);
            let file: VectorFile = serde_json::from_value(raw.clone())
                .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
            scan.vectored.push(Vectored {
                path,
                case,
                declared,
                raw,
                file,
            });
        }
    }
    scan
}

fn declared<'a, I>(schemas: I) -> Declared
where
    I: Iterator<Item = &'a String>,
{
    let mut types = Declared::new();
    for sdl in schemas {
        let parsed =
            query::parse_sdl(sdl).unwrap_or_else(|error| panic!("fixture schema {sdl:?}: {error}"));
        for collection in parsed {
            types
                .entry(collection.name)
                .or_default()
                .extend(collection.fields.into_iter().map(|field| field.name));
        }
    }
    types
}

fn orphans(expected: &BTreeSet<PathBuf>) -> Vec<String> {
    let root = vectors_dir();
    let mut pending: Vec<PathBuf> = root.exists().then_some(root).into_iter().collect();
    let mut found = Vec::new();
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else if !expected.contains(&path) {
                found.push(format!(
                    "{}: mirrors no case; a vector file sits at <suite dir>/<case file name>",
                    path.display()
                ));
            }
        }
    }
    found
}

fn file_problems(vectored: &Vectored) -> Vec<String> {
    let file = &vectored.file;
    let mut problems = naming_problems(file);
    if problems.is_empty() {
        for vector in &file.vectors {
            problems.extend(
                vector_problems(vectored, vector)
                    .into_iter()
                    .map(|problem| format!("{}: {problem}", vector.name)),
            );
        }
    }
    if file.case_id != vectored.case.case_id {
        problems.push(format!(
            "names case {:?}; the file mirrors case {:?}",
            file.case_id, vectored.case.case_id
        ));
    }
    for (kind, name) in [
        (Kind::NoOp, "no_op"),
        (Kind::Canary, "canary"),
        (Kind::Valid, "valid"),
    ] {
        if !file.vectors.iter().any(|vector| vector.kind == kind) {
            problems.push(format!("has no {name} vector"));
        }
    }
    problems.extend(float_problems(&vectored.raw, "$"));
    problems
        .into_iter()
        .map(|problem| format!("{}: {problem}", vectored.path.display()))
        .collect()
}

fn naming_problems(file: &VectorFile) -> Vec<String> {
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    let mut problems = Vec::new();
    for vector in &file.vectors {
        if let Some(base) = vector.base.as_deref().filter(|base| !seen.contains(base)) {
            problems.push(format!(
                "{}: base {base:?} names no earlier vector",
                vector.name
            ));
        }
        if !seen.insert(vector.name.as_str()) {
            problems.push(format!("{}: two vectors share this name", vector.name));
        }
    }
    problems
}

fn vector_problems(vectored: &Vectored, vector: &Vector) -> Vec<String> {
    let (case, file) = (&vectored.case, &vectored.file);
    let mut problems = Vec::new();
    if vector.kind != Kind::Canary && !vector.fails.is_empty() {
        problems.push("only a canary names the checks it fails".to_owned());
    }
    let stages = resolve(file, &vector.name);
    let declared: BTreeSet<&str> = case
        .stages
        .iter()
        .map(|stage| stage.stage_id.as_str())
        .collect();
    let covered: BTreeSet<&str> = stages.keys().map(String::as_str).collect();
    if covered != declared {
        problems.push(format!(
            "covers stages {covered:?}; the case has {declared:?}"
        ));
    }
    for stage in &case.stages {
        if let Some(given) = stages.get(&stage.stage_id) {
            problems.extend(
                capture_problems(stage, given, &vectored.declared)
                    .into_iter()
                    .map(|problem| format!("{}: {problem}", stage.stage_id)),
            );
        }
    }
    problems
}

fn capture_problems(stage: &EvalStage, given: &StageVector, declared: &Declared) -> Vec<String> {
    let mut problems: Vec<String> = given
        .captures()
        .filter(|name| {
            !stage
                .capture
                .iter()
                .any(|capture| capture.name() == name.as_str())
        })
        .map(|name| format!("{name} is no capture of the stage"))
        .collect();
    problems.extend(
        given
            .policies
            .keys()
            .filter(|name| !given.schema.contains_key(*name))
            .map(|name| format!("policies names {name}, which is not given under schema")),
    );
    for capture in &stage.capture {
        let sections = given.sections(capture.name());
        let expected = section(capture);
        let droppable = droppable(capture, declared);
        if !matches!(sections.as_slice(), [only] if *only == expected || (droppable && *only == "absent"))
        {
            problems.push(format!(
                "capture {} is given under {sections:?}; give it once under {expected}{}",
                capture.name(),
                if droppable { " or absent" } else { "" }
            ));
        }
    }
    problems
}

fn section(capture: &EvalCapture) -> &'static str {
    match capture {
        EvalCapture::Documents { .. } | EvalCapture::Runs { .. } => "documents",
        EvalCapture::File { .. } => "files",
        EvalCapture::Schema { .. } => "schema",
    }
}

fn droppable(capture: &EvalCapture, declared: &Declared) -> bool {
    let EvalCapture::Documents {
        collection,
        filter,
        fields,
        signed_by,
        ..
    } = capture
    else {
        return false;
    };
    if gents_eval::runner::harness::reserved(collection) {
        return false;
    }
    names_capture(filter)
        || signed_by.as_ref().is_some_and(names_capture)
        || (!is_runtime_collection(collection)
            && declared.get(collection).is_none_or(|known| {
                fields
                    .iter()
                    .any(|field| !field.starts_with('_') && !known.contains(field))
            }))
}

fn names_capture(value: &Value) -> bool {
    match value {
        Value::Object(fields) => {
            fields.contains_key("$capture") || fields.values().any(names_capture)
        }
        Value::Array(values) => values.iter().any(names_capture),
        _ => false,
    }
}

fn float_problems(value: &Value, at: &str) -> Vec<String> {
    match value {
        Value::Number(number)
            if number.is_f64() && number.as_f64().is_some_and(|float| float.fract() == 0.0) =>
        {
            vec![format!(
                "{at} is {number}; write a whole number without a fraction"
            )]
        }
        Value::Array(values) => values
            .iter()
            .enumerate()
            .flat_map(|(index, value)| float_problems(value, &format!("{at}[{index}]")))
            .collect(),
        Value::Object(fields) => fields
            .iter()
            .flat_map(|(key, value)| float_problems(value, &format!("{at}.{key}")))
            .collect(),
        _ => Vec::new(),
    }
}

fn render(unvectored: &BTreeMap<String, usize>) -> String {
    let lines: Vec<String> = unvectored
        .iter()
        .map(|(suite, count)| format!("    ({suite:?}, {count}),"))
        .collect();
    if lines.is_empty() {
        "#[rustfmt::skip]\nconst UNVECTORED: &[(&str, usize)] = &[];".to_owned()
    } else {
        format!(
            "#[rustfmt::skip]\nconst UNVECTORED: &[(&str, usize)] = &[\n{}\n];",
            lines.join("\n")
        )
    }
}

fn resolve(file: &VectorFile, name: &str) -> BTreeMap<String, StageVector> {
    resolve_among(&file.vectors, name, &file.case_id)
}

fn resolve_among(vectors: &[Vector], name: &str, case_id: &str) -> BTreeMap<String, StageVector> {
    let index = vectors
        .iter()
        .position(|vector| vector.name == name)
        .unwrap_or_else(|| panic!("{case_id}: no earlier vector is named {name:?}"));
    let vector = &vectors[index];
    let mut stages = vector.base.as_deref().map_or_else(BTreeMap::new, |base| {
        resolve_among(&vectors[..index], base, case_id)
    });
    for (stage_id, given) in &vector.stages {
        stages.entry(stage_id.clone()).or_default().overlay(given);
    }
    stages
}

async fn evidence(vectored: &Vectored, vector: &Vector, schemas: &mut Schemas) -> TrialEvidence {
    let stages = resolve(&vectored.file, &vector.name);
    let mut observed = Vec::new();
    for stage in &vectored.case.stages {
        if let Some(given) = stages.get(&stage.stage_id) {
            observed.push(stage_evidence(stage, given, schemas).await);
        }
    }
    trial_evidence(observed)
}

fn trial_evidence(stages: Vec<StageEvidence>) -> TrialEvidence {
    let template = ScriptedExecutor::passed_evidence(OWNER, "unused", "unused", Vec::new());
    TrialEvidence::new(template.locator, stages, template.usage, template.anchor)
}

async fn stage_evidence(
    stage: &EvalStage,
    given: &StageVector,
    schemas: &mut Schemas,
) -> StageEvidence {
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
        let mut versions = schema_capture(stage, name, sdl, schemas).await;
        for (collection, policy) in given.policies.get(name).into_iter().flatten() {
            let version = versions
                .iter_mut()
                .find(|version| version["Name"] == collection.as_str())
                .unwrap_or_else(|| {
                    panic!(
                        "{}: policies binds {collection}, which capture {name} does not hold",
                        stage.stage_id
                    )
                });
            version["Policy"] = serde_json::to_value(policy).unwrap();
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
    evidence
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

async fn schema_capture(
    stage: &EvalStage,
    name: &str,
    sdl: &[String],
    schemas: &mut Schemas,
) -> Vec<Value> {
    let Some(EvalCapture::Schema { collections, .. }) =
        stage.capture.iter().find(|capture| capture.name() == name)
    else {
        panic!("{}: {name} is no schema capture", stage.stage_id);
    };
    match schemas.entry((sdl.to_vec(), collections.clone())) {
        Entry::Occupied(known) => known.get().clone(),
        Entry::Vacant(slot) => slot.insert(applied(sdl, collections).await).clone(),
    }
}

async fn applied(sdl: &[String], collections: &[String]) -> Vec<Value> {
    let node = Arc::new(gents::defra_node::Node::builder().build().await.unwrap());
    let access = ConfigAccess::local(node.clone());
    for definition in sdl {
        access
            .add_collection(definition)
            .await
            .unwrap_or_else(|error| panic!("applying {definition:?}: {error:#}"));
    }
    let mut versions = Vec::new();
    for collection in collections {
        versions.extend(access.collection_version(collection).await.unwrap());
    }
    node.shutdown().await.expect("node shutdown");
    versions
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

fn counted(row: &VerdictRow) -> bool {
    row.tier == EvalTier::Acceptance && row.weight > 0
}

fn row_names<F>(rows: &[VerdictRow], keep: F) -> BTreeSet<String>
where
    F: Fn(&VerdictRow) -> bool,
{
    rows.iter()
        .filter(|&row| keep(row))
        .map(|row| format!("{}/{}", row.stage_id, row.check))
        .collect()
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
