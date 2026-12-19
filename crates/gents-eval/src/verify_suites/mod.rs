//! Offline verification of a checkout of eval suites: the checks behind `gents utils eval verify-suites`.

mod definition;
mod invariants;
pub(crate) mod load;
mod report;
mod rules;
mod staged;
pub mod suite_file;
mod vectors;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::checks::CheckRegistry;

pub use report::{Area, Problem, RepairTarget, SuiteSummary, VerifySuitesReport};

pub const MATRIX_FILE: &str = "matrix.json";

/// The files of a pack, by path.
pub type SubjectFiles = BTreeMap<String, Vec<u8>>;

/// The files the subject of the suite in a directory declares, which a trial freezes and stages its `fixtures.assets` from, or why the suite's `subject_fixtures` do not only add to the Engineer init makes; the Engineer is made above this crate.
pub type SubjectLayering<'a> = dyn Fn(&Path) -> Result<SubjectFiles, String> + 'a;

#[derive(Default)]
pub struct VerifySuitesOptions<'a> {
    /// Verify only the suite of this id.
    pub suite: Option<String>,
    /// Read `<vectors_dir>/<suite path>/<case file>` instead of the co-located `<suite dir>/vectors/<case file>`; verifying every suite, a vector file anywhere under it mirrors a case.
    pub vectors_dir: Option<PathBuf>,
    /// Hold every definition to the core packs the running build's init installs.
    pub check_core_packs: bool,
    pub subject_layering: Option<&'a SubjectLayering<'a>>,
}

#[derive(Debug, thiserror::Error)]
pub enum VerifySuitesError {
    #[error("reading {}: {source}", path.display())]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("{} holds no suite: a suite is a directory with suite.json beside pack_config.json", .0.display())]
    NoSuites(PathBuf),
    #[error("no suite {id} under {}; it holds {known}", dir.display())]
    UnknownSuite {
        id: String,
        dir: PathBuf,
        known: String,
    },
    #[error("the vectors directory {} is not a directory", .0.display())]
    VectorsDir(PathBuf),
    #[error("the scratch store that applies a vector's schema failed: {0}")]
    ScratchStore(String),
}

#[derive(Default)]
pub(crate) struct Problems(pub(crate) BTreeSet<Problem>);

impl Problems {
    fn add(&mut self, area: Area, at: impl Into<String>, detail: impl Into<String>) {
        self.0.insert(Problem {
            area,
            rule: None,
            at: at.into(),
            detail: detail.into(),
        });
    }

    fn rule(&mut self, rule: u8, at: impl Into<String>, detail: impl Into<String>) {
        self.0.insert(Problem {
            area: Area::Rule,
            rule: Some(rule),
            at: at.into(),
            detail: detail.into(),
        });
    }
}

/// The suites of `id`, or every suite. A suite whose `suite.json` names no readable id may be the one asked for, so when no suite has the id those are verified in its place.
fn selected<'a>(
    suites_dir: &Path,
    suites: &'a [load::Suite],
    id: Option<&str>,
) -> Result<Vec<&'a load::Suite>, VerifySuitesError> {
    let Some(id) = id else {
        return Ok(suites.iter().collect());
    };
    let of = |wanted: Option<&str>| -> Vec<&load::Suite> {
        suites
            .iter()
            .filter(|suite| suite.id.as_deref() == wanted)
            .collect()
    };
    let named = of(Some(id));
    let found = if named.is_empty() { of(None) } else { named };
    if found.is_empty() {
        return Err(VerifySuitesError::UnknownSuite {
            id: id.to_owned(),
            dir: suites_dir.to_owned(),
            known: suites
                .iter()
                .map(load::Suite::label)
                .collect::<Vec<_>>()
                .join(", "),
        });
    }
    Ok(found)
}

pub async fn verify_suites(
    suites_dir: &Path,
    options: VerifySuitesOptions<'_>,
) -> Result<VerifySuitesReport, VerifySuitesError> {
    if let Some(dir) = options.vectors_dir.as_ref().filter(|dir| !dir.is_dir()) {
        return Err(VerifySuitesError::VectorsDir(dir.clone()));
    }
    let mut problems = Problems::default();
    let suites = load::suites(suites_dir)?;
    if suites.is_empty() {
        return Err(VerifySuitesError::NoSuites(suites_dir.to_owned()));
    }
    let selected = selected(suites_dir, &suites, options.suite.as_deref())?;
    load::duplicate_problems(&selected, &mut problems);
    if options.suite.is_none() {
        load::matrix_problems(suites_dir, &suites, &mut problems)?;
    }
    let registry = CheckRegistry::builtin();
    let canon = definition::Canon::new();
    let tools = rules::known_tools(&suites);
    let mut scratch = vectors::Scratch::default();
    let mut summaries = Vec::new();
    let mut repair_targets = BTreeSet::new();
    let mut vectored = BTreeSet::new();
    for suite in selected {
        let mut summary = SuiteSummary {
            id: suite.label().to_owned(),
            path: suite.path.clone(),
            ..SuiteSummary::default()
        };
        problems.0.extend(suite.problems.0.iter().cloned());
        let subject = options
            .subject_layering
            .map(|layering| match layering(&suite.dir) {
                Ok(files) => files,
                Err(problem) => {
                    problems.add(Area::Subject, &suite.path, problem);
                    SubjectFiles::new()
                }
            });
        if let Some(loaded) = &suite.loaded {
            summary.cases = loaded.definition.cases.len();
            definition::check(suite, loaded, &registry, &canon, &options, &mut problems).await;
            rules::check(suite, loaded, &tools, &mut problems);
            invariants::check(suite, loaded, &mut problems);
            summary.staged_packs = staged::check(
                suite,
                loaded,
                subject.as_ref(),
                &mut problems,
                &mut repair_targets,
            );
            let external = options
                .vectors_dir
                .as_ref()
                .map(|dir| dir.join(&suite.path));
            let vectors = vectors::Dirs {
                suites: suites_dir,
                vectors: external
                    .clone()
                    .unwrap_or_else(|| suite.dir.join(vectors::VECTORS_DIR)),
            };
            let replayed = vectors::check(
                suite,
                loaded,
                &vectors,
                &registry,
                &mut scratch,
                &mut problems,
            )
            .await?;
            summary.vectored_cases = replayed.cases;
            summary.vectors = replayed.vectors;
            if external.is_none() || options.suite.is_some() {
                vectors::orphan_problems(
                    &vectors,
                    &vectors.vectors,
                    &replayed.expected,
                    &mut problems,
                )?;
            }
            vectored.extend(replayed.expected);
        }
        summaries.push(summary);
    }
    if let (Some(dir), None) = (&options.vectors_dir, &options.suite) {
        let vectors = vectors::Dirs {
            suites: suites_dir,
            vectors: dir.clone(),
        };
        vectors::orphan_problems(&vectors, dir, &vectored, &mut problems)?;
    }
    Ok(VerifySuitesReport {
        suites_dir: suites_dir.to_owned(),
        suites: summaries,
        repair_targets: repair_targets.into_iter().collect(),
        problems: problems.0.into_iter().collect(),
    })
}
