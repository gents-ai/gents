use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use gents_documents::EvalDefinition;
use gents_pack::pack::{load_pack_config, PackInstallOptions, PackManifest};
use serde_json::Value;

use super::suite_file::{SubjectFixture, SuiteFile, SUITE_FILE};
use super::{Area, Problems, VerifySuitesError, MATRIX_FILE};

pub(crate) const OWNER: &str = "did:key:eval-owner";
const CONFIG_FILE: &str = "pack_config.json";
const MANIFEST_FILE: &str = "manifest.json";

/// The default list `matrix.json` holds when the suites directory has none, as the launcher's `suites.py` reads it.
const LAUNCHER_MATRIX: &str = include_str!("../../../../scripts/evals/matrix.json");

pub(crate) struct Suite {
    /// `None` when `suite.json` names no id that can be read.
    pub(crate) id: Option<String>,
    pub(crate) dir: PathBuf,
    /// Relative to the suites directory.
    pub(crate) path: String,
    pub(super) unvectored_cases: usize,
    pub(crate) subject_fixtures: Vec<SubjectFixture>,
    pub(crate) loaded: Option<Loaded>,
    /// What reading the suite's own files found.
    pub(crate) problems: Problems,
}

pub(crate) struct Loaded {
    pub(crate) definition: EvalDefinition,
    /// Each case's file, relative to the suite directory, by case id.
    pub(super) case_files: BTreeMap<String, String>,
}

impl Suite {
    pub(crate) fn label(&self) -> &str {
        self.id.as_deref().unwrap_or(&self.path)
    }

    pub(super) fn file_at(&self) -> String {
        Path::new(&self.path)
            .join(SUITE_FILE)
            .to_string_lossy()
            .replace('\\', "/")
    }

    pub(super) fn case_at(&self, loaded: &Loaded, case_id: &str) -> String {
        match loaded.case_files.get(case_id) {
            Some(file) => format!("{}/{file}", self.path),
            None => format!("{} case {case_id}", self.path),
        }
    }
}

pub(super) fn read(path: &Path) -> Result<Vec<u8>, VerifySuitesError> {
    std::fs::read(path).map_err(|source| VerifySuitesError::Read {
        path: path.to_owned(),
        source,
    })
}

pub(super) fn entries(dir: &Path) -> Result<Vec<PathBuf>, VerifySuitesError> {
    let failed = |source| VerifySuitesError::Read {
        path: dir.to_owned(),
        source,
    };
    let mut paths = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(failed)? {
        paths.push(entry.map_err(failed)?.path());
    }
    paths.sort();
    Ok(paths)
}

pub(super) fn relative(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

/// A directory holding `suite.json` is a suite and nothing beneath it is another; a directory whose name starts with `.` holds none.
pub(crate) fn suites(root: &Path) -> Result<Vec<Suite>, VerifySuitesError> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_owned()];
    while let Some(dir) = pending.pop() {
        let registered = dir.join(SUITE_FILE).is_file();
        if registered {
            found.push(suite(root, &dir)?);
        }
        for path in entries(&dir)? {
            if path.is_dir() && !hidden(&path) && !registered {
                pending.push(path);
            }
        }
    }
    found.sort_by(|a, b| Path::new(&a.path).cmp(Path::new(&b.path)));
    Ok(found)
}

pub(super) fn hidden(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name.to_string_lossy().starts_with('.'))
}

fn suite(root: &Path, dir: &Path) -> Result<Suite, VerifySuitesError> {
    let mut suite = Suite {
        id: None,
        dir: dir.to_owned(),
        path: relative(root, dir),
        unvectored_cases: 0,
        subject_fixtures: Vec::new(),
        loaded: None,
        problems: Problems::default(),
    };
    let at = suite.file_at();
    let bytes = read(&dir.join(SUITE_FILE))?;
    let file: SuiteFile = match serde_json::from_slice(&bytes) {
        Ok(file) => file,
        Err(error) => {
            suite.problems.add(Area::Suite, at, error.to_string());
            suite.id = serde_json::from_slice::<Value>(&bytes)
                .ok()
                .and_then(|file| file["id"].as_str().map(str::to_owned));
            return Ok(suite);
        }
    };
    for problem in file.problems() {
        suite.problems.add(Area::Suite, &at, problem);
    }
    match load(dir) {
        Ok(loaded) => suite.loaded = Some(loaded),
        Err(problem) => suite.problems.add(Area::Definition, &suite.path, problem),
    }
    suite.id = Some(file.id);
    suite.unvectored_cases = file.unvectored_cases;
    suite.subject_fixtures = file.subject_fixtures;
    Ok(suite)
}

fn load(dir: &Path) -> Result<Loaded, String> {
    let json = |name: &str| -> Result<Value, String> {
        let bytes = std::fs::read(dir.join(name)).map_err(|error| format!("{name}: {error}"))?;
        serde_json::from_slice(&bytes).map_err(|error| format!("{name}: {error}"))
    };
    let manifest: PackManifest = serde_json::from_value(json(MANIFEST_FILE)?)
        .map_err(|error| format!("{MANIFEST_FILE}: {error}"))?;
    if manifest.config.as_deref() != Some(CONFIG_FILE) {
        return Err(format!(
            "{MANIFEST_FILE}: a suite's manifest selects {CONFIG_FILE} as its config, which the launcher reads its cases from, not {}",
            manifest.config.as_deref().unwrap_or("none")
        ));
    }
    let config = load_pack_config(
        &manifest,
        &PackInstallOptions {
            node_did: OWNER.into(),
        },
        &|path| Ok(std::fs::read(dir.join(path))?),
        &|_| None,
    )
    .map_err(|error| format!("{error:#}"))?;
    let [definition] = config.eval_definitions.as_slice() else {
        return Err(format!(
            "a suite's pack carries one eval definition, not {}",
            config.eval_definitions.len()
        ));
    };
    let mut case_files = BTreeMap::new();
    let authored = json(CONFIG_FILE)?;
    for entry in authored["eval_definitions"][0]["cases"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let Some(file) = entry.as_str() else {
            return Err(format!(
                "{CONFIG_FILE}: a suite lists each case as a ./cases/<file>.json path, not inline"
            ));
        };
        let file = file.trim_start_matches("./");
        let case_id = json(file)?["case_id"]
            .as_str()
            .ok_or_else(|| format!("{file}: no case_id"))?
            .to_owned();
        case_files.insert(case_id, file.to_owned());
    }
    Ok(Loaded {
        definition: definition.clone(),
        case_files,
    })
}

pub(super) fn duplicate_problems(suites: &[&Suite], problems: &mut Problems) {
    let mut ids = BTreeSet::new();
    let mut definitions = BTreeSet::new();
    for suite in suites {
        let definition = suite
            .loaded
            .as_ref()
            .map(|loaded| loaded.definition.definition_id.as_str());
        if suite.id.as_deref().is_some_and(|id| !ids.insert(id))
            || definition.is_some_and(|definition| !definitions.insert(definition))
        {
            problems.add(
                Area::Suite,
                suite.file_at(),
                format!(
                    "suite {} or its definition {} is registered twice",
                    suite.label(),
                    definition.unwrap_or("(unloaded)")
                ),
            );
        }
    }
}

pub(crate) fn parse_matrix_defaults(bytes: &[u8]) -> Option<Vec<String>> {
    serde_json::from_slice::<Value>(bytes)
        .ok()
        .and_then(|matrix| serde_json::from_value::<Vec<String>>(matrix["default"].clone()).ok())
}

/// The default list is the suites' own `matrix.json`, or else the launcher's, and each id in it names a suite.
pub(super) fn matrix_problems(
    root: &Path,
    suites: &[Suite],
    problems: &mut Problems,
) -> Result<(), VerifySuitesError> {
    let own = root.join(MATRIX_FILE);
    let (matrix, origin) = if own.is_file() {
        (read(&own)?, "")
    } else {
        (
            LAUNCHER_MATRIX.as_bytes().to_vec(),
            "; the suites hold no matrix.json, so this is the launcher's own default list, and one suite alone is verified with --suite",
        )
    };
    let Some(defaults) = parse_matrix_defaults(&matrix) else {
        problems.add(
            Area::Matrix,
            MATRIX_FILE,
            "is not {\"default\": [<suite id>, ...]}",
        );
        return Ok(());
    };
    let ids: BTreeSet<&str> = suites
        .iter()
        .filter_map(|suite| suite.id.as_deref())
        .collect();
    for default in defaults.iter().filter(|id| !ids.contains(id.as_str())) {
        problems.add(
            Area::Matrix,
            MATRIX_FILE,
            format!("default {default} has no {SUITE_FILE}{origin}"),
        );
    }
    Ok(())
}
