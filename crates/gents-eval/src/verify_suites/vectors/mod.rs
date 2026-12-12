mod format;
mod replay;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use gents_documents::{EvalCapture, EvalCase, EvalStage, EvalTier};
use gents_store::schema::catalog::is_runtime_collection;
use serde_json::Value;

use self::format::{Kind, StageVector, Vector, VectorFile};
use super::load::{entries, hidden, read, relative, Loaded, Suite};
use super::{Area, Problems, VerifySuitesError};
use crate::checks::CheckRegistry;
use crate::runner::{grade, VerdictRow};

pub(super) use replay::Scratch;

pub(super) const VECTORS_DIR: &str = "vectors";

type Declared = BTreeMap<String, BTreeSet<String>>;

#[derive(Default)]
pub(super) struct Replayed {
    pub(super) cases: usize,
    pub(super) vectors: usize,
    /// The vector file of each case, present or not.
    pub(super) expected: BTreeSet<PathBuf>,
}

pub(super) struct Dirs<'a> {
    pub(super) suites: &'a Path,
    /// Where the suite's vector files are.
    pub(super) vectors: PathBuf,
}

impl Dirs<'_> {
    fn shown(&self, path: &Path) -> String {
        match path.strip_prefix(self.suites) {
            Ok(_) => relative(self.suites, path),
            Err(_) => path.display().to_string(),
        }
    }
}

struct Vectored<'a> {
    at: String,
    case: &'a EvalCase,
    declared: Declared,
    file: VectorFile,
}

pub(super) async fn check(
    suite: &Suite,
    loaded: &Loaded,
    dirs: &Dirs<'_>,
    registry: &CheckRegistry,
    scratch: &mut Scratch,
    problems: &mut Problems,
) -> Result<Replayed, VerifySuitesError> {
    let mut replayed = Replayed::default();
    let mut missing = Vec::new();
    for case in &loaded.definition.cases {
        let Some(name) = loaded
            .case_files
            .get(&case.case_id)
            .and_then(|file| Path::new(file).file_name())
        else {
            problems.add(
                Area::Vector,
                &suite.path,
                format!(
                    "case {} is in the loaded definition but is none of the case files pack_config.json lists, so no vector file mirrors it",
                    case.case_id
                ),
            );
            continue;
        };
        let path = dirs.vectors.join(name);
        replayed.expected.insert(path.clone());
        if !path.is_file() {
            missing.push(name.to_string_lossy().into_owned());
            continue;
        }
        let at = dirs.shown(&path);
        let raw: Value = match serde_json::from_slice(&read(&path)?) {
            Ok(raw) => raw,
            Err(error) => {
                problems.add(Area::Vector, at, error.to_string());
                continue;
            }
        };
        for problem in float_problems(&raw, "$") {
            problems.add(Area::Vector, &at, problem);
        }
        let file: VectorFile = match serde_json::from_value(raw) {
            Ok(file) => file,
            Err(error) => {
                problems.add(Area::Vector, at, error.to_string());
                continue;
            }
        };
        let declared = match declared(
            loaded
                .definition
                .fixtures
                .iter()
                .chain(&case.fixtures)
                .flat_map(|fixtures| &fixtures.schemas),
        ) {
            Ok(declared) => declared,
            Err(problem) => {
                problems.add(Area::Vector, at, problem);
                continue;
            }
        };
        let vectored = Vectored {
            at,
            case,
            declared,
            file,
        };
        replayed.cases += 1;
        replayed.vectors += vectored.file.vectors.len();
        let resolvable = file_problems(&vectored, problems);
        uncovered_problems(&vectored, registry, problems);
        if resolvable {
            replay::check(&vectored, registry, scratch, problems).await?;
        }
    }
    ratchet_problems(suite, &missing, problems);
    Ok(replayed)
}

/// A suite's `unvectored_cases` is exactly the number of its cases without a vector file, so the count only shrinks.
fn ratchet_problems(suite: &Suite, missing: &[String], problems: &mut Problems) {
    let allowed = suite.unvectored_cases;
    match missing.len().cmp(&allowed) {
        std::cmp::Ordering::Equal => {}
        std::cmp::Ordering::Greater => problems.add(
            Area::Vector,
            suite.file_at(),
            format!(
                "{} cases have no vector file and unvectored_cases allows {allowed}; write vectors for {missing:?}",
                missing.len()
            ),
        ),
        std::cmp::Ordering::Less => problems.add(
            Area::Vector,
            suite.file_at(),
            format!(
                "unvectored_cases is {allowed} and {} cases have no vector file; ratchet unvectored_cases down to {}",
                missing.len(),
                missing.len()
            ),
        ),
    }
}

/// Every `.json` file under `dir` is the vector file of a case; hidden entries and other files are no vectors.
pub(super) fn orphan_problems(
    dirs: &Dirs<'_>,
    dir: &Path,
    expected: &BTreeSet<PathBuf>,
    problems: &mut Problems,
) -> Result<(), VerifySuitesError> {
    let mut pending: Vec<PathBuf> = dir.is_dir().then(|| dir.to_owned()).into_iter().collect();
    while let Some(dir) = pending.pop() {
        for path in entries(&dir)? {
            if hidden(&path) {
                continue;
            }
            if path.is_dir() {
                pending.push(path);
            } else if path
                .extension()
                .is_some_and(|extension| extension == "json")
                && !expected.contains(&path)
            {
                problems.add(
                    Area::Vector,
                    dirs.shown(&path),
                    "mirrors no case; a vector file is named as its case's file",
                );
            }
        }
    }
    Ok(())
}

fn declared<'a, I>(schemas: I) -> Result<Declared, String>
where
    I: Iterator<Item = &'a String>,
{
    let mut types = Declared::new();
    for sdl in schemas {
        let parsed =
            query::parse_sdl(sdl).map_err(|error| format!("fixture schema {sdl:?}: {error}"))?;
        for collection in parsed {
            types
                .entry(collection.name)
                .or_default()
                .extend(collection.fields.into_iter().map(|field| field.name));
        }
    }
    Ok(types)
}

/// Whether the file's vectors resolve, so they can be replayed.
fn file_problems(vectored: &Vectored<'_>, problems: &mut Problems) -> bool {
    let file = &vectored.file;
    let mut found = file.naming_problems();
    let resolvable = found.is_empty();
    if resolvable {
        for (index, vector) in file.vectors.iter().enumerate() {
            found.extend(
                vector_problems(vectored, index, vector)
                    .into_iter()
                    .map(|problem| format!("{}: {problem}", vector.name)),
            );
        }
    }
    if file.case_id != vectored.case.case_id {
        found.push(format!(
            "names case {:?}; the file mirrors case {:?}",
            file.case_id, vectored.case.case_id
        ));
    }
    for (kind, name) in Kind::ALL {
        if !file.vectors.iter().any(|vector| vector.kind == kind) {
            found.push(format!("has no {name} vector"));
        }
    }
    for problem in found {
        problems.add(Area::Vector, &vectored.at, problem);
    }
    resolvable
}

fn vector_problems(vectored: &Vectored<'_>, index: usize, vector: &Vector) -> Vec<String> {
    let case = vectored.case;
    let mut problems = Vec::new();
    if vector.kind != Kind::Canary && !vector.fails.is_empty() {
        problems.push("only a canary names the checks it fails".to_owned());
    }
    let stages = vectored.file.resolve(index);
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
    for (section, keys) in [
        ("policies", given.policies.keys().collect::<Vec<_>>()),
        ("views", given.views.keys().collect::<Vec<_>>()),
        ("migrations", given.migrations.keys().collect::<Vec<_>>()),
    ] {
        problems.extend(
            keys.into_iter()
                .filter(|name| !given.schema.contains_key(*name))
                .map(|name| format!("{section} names {name}, which is not given under schema")),
        );
    }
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
    if crate::runner::harness::reserved(collection) {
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

/// A canary shows an acceptance check can fail, so every weighted acceptance check of a vectored case is in some canary's `fails`.
fn uncovered_problems(vectored: &Vectored<'_>, registry: &CheckRegistry, problems: &mut Problems) {
    let rows = grade(vectored.case, &replay::trial_evidence(Vec::new()), registry);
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
        problems.add(
            Area::Vector,
            &vectored.at,
            format!(
                "these weighted acceptance checks, named <stage>/<check>, are in no canary's fails, so add a canary that fails each: {never:?}"
            ),
        );
    }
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
