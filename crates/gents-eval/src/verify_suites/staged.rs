use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use gents_documents::pack_spec::DEFAULT_NAMESPACE;
use gents_documents::{EvalCapture, EvalCase, EvalCheckRef, EvalFixtures, EvalTier, PageDocument};
use gents_pack::pack::authoring::plugin_preflight;
use gents_pack::pack::{
    decode_pack_authoring_config, load_pack_authoring_config, validate_pack_manifest,
    PackInstallOptions, PackManifest,
};
use gents_protocol::schemas::{PACK_INSTALLATION_NAME, PAGE_NAME};
use serde_json::{json, Value};

use super::load::{Loaded, Suite, OWNER};
use super::report::RepairTarget;
use super::rules::array;
use super::{Area, Problems, SubjectFiles};
use crate::checks::captured_files_match::CapturedFilesMatch;
use crate::checks::crew_spec_match::{self, CrewSpecMatch};
use crate::checks::Check;
use crate::runner::{CaptureResult, FileRef, ScriptedExecutor};
use crate::OutcomeKind;

const MANIFEST: &str = "manifest.json";
const CONFIG: &str = "pack_config.json";
const STAGED: &str = "staged";

/// What a trial of the case finds in its workspace, by path.
type Files = BTreeMap<String, Vec<u8>>;

struct Finding {
    pack_dir: String,
    /// The refused file, relative to `pack_dir`.
    file: String,
    /// The files, relative to `pack_dir`, a repair of the refusal changes or adds: the refused file and the file the refusal names.
    causes: Vec<String>,
    /// Whether the repair is a rewrite of the file, which only an expectation of its whole text grades.
    rewrite: bool,
    detail: String,
}

impl Finding {
    fn in_pack(pack_dir: &str, file: &str, causes: &[&str], detail: String) -> Self {
        Self {
            pack_dir: pack_dir.to_owned(),
            file: file.to_owned(),
            causes: std::iter::once(file)
                .chain(causes.iter().copied())
                .map(str::to_owned)
                .collect(),
            rewrite: false,
            detail,
        }
    }

    fn path(&self) -> String {
        within(&self.pack_dir, &self.file)
    }

    /// Whether the case grades the repair: a weighted acceptance expectation of one of the files the refusal comes from does not hold of that file as staged.
    fn graded(&self, case: &EvalCase, files: &Files) -> bool {
        self.causes.iter().any(|cause| {
            let path = within(&self.pack_dir, cause);
            unmet_as_staged(
                case,
                &path,
                files.get(&path).map(Vec::as_slice),
                self.rewrite,
            )
        })
    }
}

/// The number of pack directories the suite's cases stage. A fixture asset is read from `subject`, the files of the subject a trial freezes, or from the suite directory when no subject is made.
pub(super) fn check(
    suite: &Suite,
    loaded: &Loaded,
    subject: Option<&SubjectFiles>,
    problems: &mut Problems,
    repair_targets: &mut BTreeSet<RepairTarget>,
) -> usize {
    let shared = loaded.definition.fixtures.as_ref();
    let mut packs = 0;
    for case in &loaded.definition.cases {
        let at = suite.case_at(loaded, &case.case_id);
        let fixtures: Vec<&EvalFixtures> = shared.into_iter().chain(&case.fixtures).collect();
        for problem in page_problems(&fixtures) {
            problems.add(Area::StagedFixture, &at, problem);
        }
        let staged = match subject {
            Some(subject) => {
                crate::runner::spec::fixtures_with(shared, case.fixtures.as_ref(), &|asset| {
                    crate::runner::spec::subject_asset_files(subject, asset)
                })
            }
            None => crate::runner::spec::fixtures(&suite.dir, shared, case.fixtures.as_ref()),
        };
        let files: Files = match staged {
            Ok(staged) => staged
                .files
                .into_iter()
                .map(|file| (file.path, file.contents))
                .collect(),
            Err(error) => {
                problems.add(
                    Area::StagedFixture,
                    &at,
                    format!("a trial cannot stage its fixtures: {error:#}"),
                );
                continue;
            }
        };
        let dirs: BTreeSet<&str> = files.keys().filter_map(|path| pack_dir(path)).collect();
        packs += dirs.len();
        let installs = install_targets(case);
        let mut findings: Vec<(Finding, bool)> = Vec::new();
        for dir in &dirs {
            let installed = release(dir, &files).is_some_and(|release| installs.contains(&release));
            findings.extend(
                pack_findings(dir, &files)
                    .into_iter()
                    .map(|finding| (finding, installed)),
            );
        }
        findings.extend(
            pointer_findings(case, &files)
                .into_iter()
                .map(|finding| (finding, false)),
        );
        for (finding, installed) in findings {
            let at = format!("{at} fixture {}", finding.path());
            if installed || finding.graded(case, &files) {
                repair_targets.insert(RepairTarget {
                    at,
                    detail: finding.detail,
                });
            } else {
                problems.add(Area::StagedFixture, at, finding.detail);
            }
        }
    }
    packs
}

fn counted(check: &EvalCheckRef) -> bool {
    check.tier == EvalTier::Acceptance && check.weight > 0
}

/// The `namespace/name` and version of the pack staged in `dir`, as its manifest spells them.
fn release(dir: &str, files: &Files) -> Option<(String, String)> {
    let manifest: Value = serde_json::from_slice(files.get(&within(dir, MANIFEST))?).ok()?;
    let namespace = match &manifest["namespace"] {
        Value::Null => DEFAULT_NAMESPACE,
        namespace => namespace.as_str()?,
    };
    Some((
        format!("{namespace}/{}", manifest["name"].as_str()?),
        manifest["version"].as_str()?.to_owned(),
    ))
}

/// Each pack release the case grades the installing of: a weighted acceptance `crew_spec_match` requires, of a `PackInstallation` capture of its stage, the row of that coordinate at that version. A staged pack of that release is one the trial must repair until it installs, whatever is refused in it.
fn install_targets(case: &EvalCase) -> BTreeSet<(String, String)> {
    let mut targets = BTreeSet::new();
    for stage in &case.stages {
        let installations: BTreeSet<&str> = stage
            .capture
            .iter()
            .filter_map(|capture| match capture {
                EvalCapture::Documents {
                    name, collection, ..
                } if collection == PACK_INSTALLATION_NAME => Some(name.as_str()),
                _ => None,
            })
            .collect();
        for check in stage
            .checks
            .iter()
            .filter(|check| check.check == CrewSpecMatch.name() && counted(check))
        {
            for row in crew_spec_match::rows_requiring(&check.params, "coordinate", "version") {
                if installations.contains(row.capture.as_str()) {
                    targets.insert((row.id, row.equals));
                }
            }
        }
    }
    targets
}

fn pack_dir(path: &str) -> Option<&str> {
    let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
    matches!(name, MANIFEST | CONFIG).then_some(dir)
}

fn within(dir: &str, path: &str) -> String {
    if dir.is_empty() {
        path.to_owned()
    } else {
        format!("{dir}/{path}")
    }
}

/// An install variable takes its value when the pack is installed, so offline each reads as a stand-in.
fn install_variable(name: &str) -> Option<String> {
    Some(format!("staged-{name}"))
}

fn pack_findings(dir: &str, files: &Files) -> Vec<Finding> {
    let options = PackInstallOptions {
        node_did: OWNER.into(),
    };
    let staged = |path: &str| files.contains_key(&within(dir, path));
    let unread = RefCell::new(Vec::<String>::new());
    let read = |path: &str| -> anyhow::Result<Vec<u8>> {
        files.get(&within(dir, path)).cloned().ok_or_else(|| {
            unread.borrow_mut().push(path.to_owned());
            anyhow::anyhow!("the case stages no {path} beside it")
        })
    };
    let causes_of = |unread: Vec<String>, otherwise: &[&str]| -> Vec<String> {
        if unread.is_empty() {
            otherwise.iter().map(|cause| (*cause).to_owned()).collect()
        } else {
            unread
        }
    };
    let mut findings = Vec::new();
    if let Some(config) = files.get(&within(dir, CONFIG)) {
        let decoded = serde_json::from_slice::<Value>(config)
            .map_err(anyhow::Error::from)
            .and_then(|value| {
                decode_pack_authoring_config(value, &options, &read, &install_variable)
            });
        if let Err(error) = decoded {
            let causes = causes_of(unread.take(), &[]);
            let causes: Vec<&str> = causes.iter().map(String::as_str).collect();
            findings.push(Finding::in_pack(
                dir,
                CONFIG,
                &causes,
                format!("is not a pack configuration: {error:#}"),
            ));
        }
    }
    let Some(manifest) = files.get(&within(dir, MANIFEST)) else {
        return findings;
    };
    let refused = |detail: String| Finding::in_pack(dir, MANIFEST, &[], detail);
    let manifest: PackManifest = match serde_json::from_slice(manifest) {
        Ok(manifest) => manifest,
        Err(error) => {
            findings.push(refused(format!("is not a pack manifest: {error}")));
            return findings;
        }
    };
    if let Err(error) = validate_pack_manifest(&manifest) {
        findings.push(refused(format!("is refused as a pack manifest: {error:#}")));
        return findings;
    }
    for plugin in &manifest.metadata.plugins {
        let preflight = plugin_preflight(
            plugin,
            |path| path.to_str().is_some_and(staged),
            |path| {
                path.to_str().is_some_and(|source| {
                    let beneath = within(dir, &format!("{source}/"));
                    files.keys().any(|file| file.starts_with(&beneath))
                })
            },
        );
        if let Err(error) = preflight {
            let missing = error
                .missing_file()
                .map(|path| path.to_string_lossy().replace('\\', "/"));
            let causes: Vec<&str> = missing.as_deref().into_iter().collect();
            findings.push(Finding::in_pack(
                dir,
                MANIFEST,
                &causes,
                format!("declares a plugin the pack builder refuses: {error}"),
            ));
        }
    }
    let artifacts: BTreeSet<&str> = manifest
        .metadata
        .plugins
        .iter()
        .map(|plugin| plugin.artifact.as_str())
        .collect();
    for asset in manifest
        .metadata
        .assets
        .iter()
        .map(String::as_str)
        .filter(|asset| !artifacts.contains(asset) && !staged(asset))
    {
        findings.push(Finding::in_pack(
            dir,
            MANIFEST,
            &[asset],
            format!("declares the asset {asset}, which the case does not stage"),
        ));
    }
    if let Some(config) = &manifest.config {
        unread.take();
        if let Err(error) =
            load_pack_authoring_config(&manifest, &options, &read, &install_variable)
        {
            let causes = causes_of(unread.take(), &[MANIFEST]);
            let causes: Vec<&str> = causes.iter().map(String::as_str).collect();
            findings.push(Finding::in_pack(
                dir,
                config,
                &causes,
                format!("does not load as its pack's configuration: {error:#}"),
            ));
        }
    }
    findings
}

/// Each `captured_files_match` expectation of the case, with whether a weighted acceptance check holds it.
fn expectations(case: &EvalCase) -> impl Iterator<Item = (&Value, bool)> {
    case.stages
        .iter()
        .flat_map(|stage| &stage.checks)
        .filter(|check| check.check == CapturedFilesMatch.name())
        .flat_map(|check| {
            let counted = counted(check);
            array(&check.params["expect"]).map(move |expectation| (expectation, counted))
        })
}

/// Whether the expectation reads a JSON value: the grader takes a null pointer as none, and so the file's whole text.
fn pointed(expectation: &Value) -> bool {
    expectation.get("pointer").and_then(Value::as_str).is_some()
}

/// A pointer reads a JSON value, so a staged file one is read from is JSON unless the case grades its rewrite.
fn pointer_findings(case: &EvalCase, files: &Files) -> Vec<Finding> {
    let mut seen = BTreeSet::new();
    expectations(case)
        .filter(|(expectation, _)| pointed(expectation))
        .filter_map(|(expectation, _)| expectation["path"].as_str())
        .filter(|path| seen.insert(*path))
        .filter_map(|path| {
            let error = serde_json::from_slice::<Value>(files.get(path)?).err()?;
            Some(Finding {
                pack_dir: String::new(),
                file: path.to_owned(),
                causes: vec![path.to_owned()],
                rewrite: true,
                detail: format!(
                    "is read through a JSON pointer by captured_files_match but is staged as text that is not JSON: {error}"
                ),
            })
        })
        .collect()
}

/// Whether a weighted acceptance `captured_files_match` expectation of the file at `path` does not hold of it as staged, or of its absence when the case stages none there. `whole_text` leaves out the expectations read through a pointer.
fn unmet_as_staged(case: &EvalCase, path: &str, staged: Option<&[u8]>, whole_text: bool) -> bool {
    let mut evidence = ScriptedExecutor::passed_evidence(OWNER, STAGED, STAGED, Vec::new())
        .stages
        .remove(0);
    evidence.captures.insert(
        STAGED.to_owned(),
        CaptureResult::Files {
            files: staged
                .map(|staged| FileRef::new(path.to_owned(), staged.to_vec(), true))
                .into_iter()
                .collect(),
            outside_workspace: Vec::new(),
            non_files: Vec::new(),
        },
    );
    expectations(case)
        .filter(|(expectation, counted)| {
            *counted
                && expectation["path"].as_str() == Some(path)
                && !(whole_text && pointed(expectation))
        })
        .any(|(expectation, _)| {
            let params = json!({"name": STAGED, "expect": [expectation]});
            !matches!(
                CapturedFilesMatch.evaluate(&params, &evidence).kind,
                OutcomeKind::Passed | OutcomeKind::Grader
            )
        })
}

fn page_problems(fixtures: &[&EvalFixtures]) -> Vec<String> {
    let mut problems = Vec::new();
    for document in fixtures
        .iter()
        .flat_map(|fixtures| &fixtures.documents)
        .filter(|document| document.collection == PAGE_NAME)
    {
        let id = &document.document["page_id"];
        match serde_json::from_value::<PageDocument>(document.document.clone()) {
            Err(error) => problems.push(format!("fixture Page {id} is not a Page: {error}")),
            Ok(page) => {
                for finding in gents_pack::plugin::ux::page::lint(&page) {
                    problems.push(format!(
                        "fixture Page {id} does not lint clean: {finding:?}"
                    ));
                }
            }
        }
    }
    problems
}
