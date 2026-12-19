mod publish;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use gents_documents::pack_origin::{ensure_origin_owned, PackOriginError};
use gents_documents::pack_spec::{is_valid_pack_name, DEFAULT_NAMESPACE};
use gents_documents::{suggest_snake_case_name, EvalDefinition, EvalSplit, EvalSubjectFixture};
use gents_pack::pack::archive::{write_built_pack_files, PackArchive};
use gents_pack::pack::authoring::to_snake_case;
use gents_pack::pack::core_packs::runtime_release;
use gents_pack::pack::{
    interpolate, is_distributable_asset_path, is_valid_pack_version, load_pack_config,
    validate_manifest, PackInstallOptions, PackManifest,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::authoring::write::split_name;
use crate::runner::spec::{fixtures_with, subject_asset_files};
use crate::subject::{
    build_subject_for_definition, validate_subject_files, SubjectCommandExecution, CONFIG, MANIFEST,
};
use crate::verify_suites::load::{self, Loaded, Suite, OWNER};
use crate::verify_suites::{VerifySuitesError, MATRIX_FILE};

pub const DEFAULT_VERSION: &str = "0.1.0";
const README_FILE: &str = "README.md";
const AUTHOR: &str = "gents utils eval package-suites";
const ROUNDTRIP_OWNER: &str = "did:key:package-suites-roundtrip";

#[derive(Debug, Clone)]
pub struct PackageSuitesOptions {
    pub suites_dir: PathBuf,
    pub suites: Vec<String>,
    pub splits: Vec<EvalSplit>,
    pub pack_name: String,
    pub version: String,
    pub description: Option<String>,
    pub tags: Vec<String>,
    pub out_dir: PathBuf,
    pub archive: Option<PathBuf>,
    pub force: bool,
}

impl PackageSuitesOptions {
    pub fn default_pack_name(suites_dir: &Path) -> String {
        suites_dir
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(suggest_snake_case_name)
            .unwrap_or_else(|| "eval_suites".to_owned())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackagedSuiteSummary {
    pub id: String,
    pub definition_id: String,
    pub cases: usize,
    pub subject_fixtures: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageSuitesReport {
    pub pack_name: String,
    pub version: String,
    pub out_dir: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub archive: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub archive_digest: Option<String>,
    pub splits: Vec<EvalSplit>,
    pub tags: Vec<String>,
    pub suites: Vec<PackagedSuiteSummary>,
    pub total_cases: usize,
    pub skipped_suites: Vec<String>,
}

impl PackageSuitesReport {
    pub fn render(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "Packaged {} v{} -> {} ({} suites, {} cases)",
            self.pack_name,
            self.version,
            self.out_dir.display(),
            self.suites.len(),
            self.total_cases
        );
        if let Some(archive) = &self.archive {
            match &self.archive_digest {
                Some(digest) => {
                    let _ = writeln!(out, "Archive: {} ({digest})", archive.display());
                }
                None => {
                    let _ = writeln!(out, "Archive: {}", archive.display());
                }
            }
        }
        let splits: Vec<String> = self.splits.iter().map(|s| split_name(*s)).collect();
        let _ = writeln!(out, "Splits: {}", splits.join(", "));
        if !self.tags.is_empty() {
            let _ = writeln!(out, "Tags: {}", self.tags.join(", "));
        }
        for suite in &self.suites {
            let _ = writeln!(
                out,
                "  - {} (definition {}, {} cases, {} subject fixtures)",
                suite.id, suite.definition_id, suite.cases, suite.subject_fixtures
            );
        }
        if !self.skipped_suites.is_empty() {
            let _ = writeln!(
                out,
                "Skipped (0 matching cases): {}",
                self.skipped_suites.join(", ")
            );
        }
        out
    }
}

#[derive(Debug, thiserror::Error)]
pub enum PackageSuitesError {
    #[error("held_out split is forbidden in packaged eval suites")]
    HeldOutForbidden,
    #[error("{0}")]
    InvalidOption(String),
    #[error("suite {suite:?} carries an invalid pack origin tag: {source}")]
    InvalidOriginTag {
        suite: String,
        #[source]
        source: PackOriginError,
    },
    #[error("failed to read suites under {}: {source}", path.display())]
    LoadSuites {
        path: PathBuf,
        #[source]
        source: VerifySuitesError,
    },
    #[error("{} holds no suites: expected suite.json beside pack_config.json", .0.display())]
    NoSuites(PathBuf),
    #[error("unknown suite {id:?} under {}; available suites: {known}", dir.display())]
    UnknownSuite {
        id: String,
        dir: PathBuf,
        known: String,
    },
    #[error("duplicate suite or definition {id:?} under {}", dir.display())]
    DuplicateSuite { id: String, dir: PathBuf },
    #[error("suite {suite:?} failed to load: {problems}")]
    SuiteLoad { suite: String, problems: String },
    #[error("no cases matched requested splits ({splits}) across selected suites")]
    NoMatchingCases { splits: String },
    #[error(
        "suite {suite:?} subject fixture {fixture:?} conflicts with an existing fixture on its definition"
    )]
    SubjectFixtureConflict { suite: String, fixture: String },
    #[error(
        "suite {suite:?} froze verification owner DID into its definition; use \"$trial\" or suite.json subject_fixtures instead of ${{GENTS_PACK_NODE_DID}}"
    )]
    FrozenVerificationOwner { suite: String },
    #[error("suite {suite:?} failed definition validation: {source:#}")]
    InvalidDefinition {
        suite: String,
        #[source]
        source: anyhow::Error,
    },
    #[error("suite {suite:?} failed subject validation: {source:#}")]
    InvalidSubject {
        suite: String,
        #[source]
        source: anyhow::Error,
    },
    #[error("asset path collision on {path:?} between {first:?} and {second:?}")]
    AssetPathCollision {
        path: String,
        first: String,
        second: String,
    },
    #[error("output directory {} is not empty; pass --force to replace it", .0.display())]
    OutputNotEmpty(PathBuf),
    #[error("archive path {} already exists; pass --force to replace it", .0.display())]
    ArchiveExists(PathBuf),
    #[error("refusing path {}: {detail}", path.display())]
    UnsafePath { path: PathBuf, detail: String },
    #[error("packaged manifest validation failed: {0:#}")]
    InvalidManifest(#[source] anyhow::Error),
    #[error("round-trip pack validation failed: {0:#}")]
    RoundTripValidation(#[source] anyhow::Error),
    #[error("building pack archive failed: {0:#}")]
    ArchiveBuild(#[source] anyhow::Error),
    #[error("staging pack files in {}: {source:#}", path.display())]
    StageWrite {
        path: PathBuf,
        #[source]
        source: anyhow::Error,
    },
    #[error("JSON serialization failed: {0}")]
    Serialize(#[source] serde_json::Error),
    #[error(
        "failed to restore previous output at {} after publish error ({source}); backup kept at {}",
        path.display(),
        backup.display()
    )]
    RestoreFailed {
        path: PathBuf,
        backup: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("filesystem error at {}: {source}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

struct ValidatedOptions {
    splits: Vec<EvalSplit>,
    tags: Vec<String>,
    description: Option<String>,
}

struct SelectedSuite<'a> {
    id: &'a str,
    loaded: &'a Loaded,
    subject_fixtures: &'a [EvalSubjectFixture],
}

struct PackagedSuite {
    id: String,
    definition: EvalDefinition,
}

pub fn package_suites(
    options: &PackageSuitesOptions,
) -> Result<PackageSuitesReport, PackageSuitesError> {
    let ValidatedOptions {
        splits,
        tags,
        description,
    } = validate_options(options)?;
    publish::validate_output_paths(options)?;

    let all_suites =
        load::suites(&options.suites_dir).map_err(|source| PackageSuitesError::LoadSuites {
            path: options.suites_dir.clone(),
            source,
        })?;
    if all_suites.is_empty() {
        return Err(PackageSuitesError::NoSuites(options.suites_dir.clone()));
    }
    let selected = select_suites(&options.suites_dir, &options.suites, &all_suites)?;
    let coordinate = format!("{DEFAULT_NAMESPACE}/{}", options.pack_name);

    let mut packaged = Vec::new();
    let mut skipped_suites = Vec::new();
    for suite in selected {
        match build_packaged_definition(&suite, &splits, &tags, &coordinate)? {
            Some(item) => packaged.push(item),
            None => skipped_suites.push(suite.id.to_owned()),
        }
    }
    if packaged.is_empty() {
        let splits = splits
            .iter()
            .map(|s| split_name(*s))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(PackageSuitesError::NoMatchingCases { splits });
    }

    let (manifest, files) =
        assemble_pack_files(options, &splits, &tags, description.as_deref(), &packaged)?;
    round_trip_validate(&manifest, &files, &packaged)?;

    let (archive_bytes, archive_digest) = match &options.archive {
        Some(_) => {
            let (bytes, digest) = build_and_verify_archive(&files)?;
            (Some(bytes), Some(digest))
        }
        None => (None, None),
    };

    publish::publish(
        &options.out_dir,
        options.archive.as_deref(),
        &files,
        archive_bytes.as_deref(),
        options.force,
    )?;

    let suites: Vec<PackagedSuiteSummary> = packaged
        .iter()
        .map(|item| PackagedSuiteSummary {
            id: item.id.clone(),
            definition_id: item.definition.definition_id.clone(),
            cases: item.definition.cases.len(),
            subject_fixtures: item.definition.subject.subject_fixtures.len(),
        })
        .collect();
    let total_cases = suites.iter().map(|suite| suite.cases).sum();

    Ok(PackageSuitesReport {
        pack_name: options.pack_name.clone(),
        version: options.version.clone(),
        out_dir: options.out_dir.clone(),
        archive: options.archive.clone(),
        archive_digest,
        splits,
        tags,
        suites,
        total_cases,
        skipped_suites,
    })
}

fn validate_options(
    options: &PackageSuitesOptions,
) -> Result<ValidatedOptions, PackageSuitesError> {
    if options.splits.contains(&EvalSplit::HeldOut) {
        return Err(PackageSuitesError::HeldOutForbidden);
    }
    if !is_valid_pack_name(&options.pack_name) {
        return Err(PackageSuitesError::InvalidOption(format!(
            "invalid pack name {:?}: must be lowercase snake_case ([a-z][a-z0-9_]*)",
            options.pack_name
        )));
    }
    if !is_valid_pack_version(&options.version) {
        return Err(PackageSuitesError::InvalidOption(format!(
            "invalid pack version {:?}: must be a valid semver string (e.g. \"0.1.0\")",
            options.version
        )));
    }
    let description = match &options.description {
        Some(text) if text.trim().is_empty() => {
            return Err(PackageSuitesError::InvalidOption(
                "pack description must not be blank".to_owned(),
            ));
        }
        Some(text) => Some(text.trim().to_owned()),
        None => None,
    };
    let mut tags = BTreeSet::new();
    for raw in &options.tags {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(PackageSuitesError::InvalidOption(format!(
                "invalid tag {raw:?}: tags must not be blank"
            )));
        }
        tags.insert(trimmed.to_owned());
    }
    let splits = if options.splits.is_empty() {
        vec![EvalSplit::Validation]
    } else {
        [EvalSplit::Train, EvalSplit::Validation]
            .into_iter()
            .filter(|split| options.splits.contains(split))
            .collect()
    };
    Ok(ValidatedOptions {
        splits,
        tags: tags.into_iter().collect(),
        description,
    })
}

fn select_suites<'a>(
    suites_dir: &Path,
    requested: &[String],
    all_suites: &'a [Suite],
) -> Result<Vec<SelectedSuite<'a>>, PackageSuitesError> {
    let raw: Vec<&'a Suite> = if requested.is_empty() {
        let rank = read_matrix_rank(suites_dir)?;
        let mut ordered: Vec<&'a Suite> = all_suites.iter().collect();
        ordered.sort_by_key(|s| {
            let r =
                s.id.as_deref()
                    .and_then(|id| rank.get(id).copied())
                    .unwrap_or(usize::MAX);
            (r, s.label(), s.path.as_str())
        });
        ordered
    } else {
        let mut seen = BTreeSet::new();
        let mut chosen = Vec::new();
        for id in requested {
            if !seen.insert(id.as_str()) {
                continue;
            }
            let matches: Vec<&'a Suite> = all_suites
                .iter()
                .filter(|suite| suite.id.as_deref() == Some(id.as_str()))
                .collect();
            match matches.as_slice() {
                [] => {
                    return Err(PackageSuitesError::UnknownSuite {
                        id: id.clone(),
                        dir: suites_dir.to_owned(),
                        known: all_suites
                            .iter()
                            .map(Suite::label)
                            .collect::<Vec<_>>()
                            .join(", "),
                    });
                }
                [only] => chosen.push(*only),
                _ => {
                    return Err(PackageSuitesError::DuplicateSuite {
                        id: id.clone(),
                        dir: suites_dir.to_owned(),
                    });
                }
            }
        }
        chosen
    };

    let (mut suite_ids, mut def_ids) = (BTreeSet::new(), BTreeSet::new());
    raw.into_iter()
        .map(|suite| {
            let (Some(id), Some(loaded)) = (suite.id.as_deref(), suite.loaded.as_ref()) else {
                return Err(suite_load_error(suite));
            };
            if !suite.problems.0.is_empty() {
                return Err(suite_load_error(suite));
            }
            if !suite_ids.insert(id) {
                return Err(PackageSuitesError::DuplicateSuite {
                    id: id.to_owned(),
                    dir: suites_dir.to_owned(),
                });
            }
            if !def_ids.insert(loaded.definition.definition_id.as_str()) {
                return Err(PackageSuitesError::DuplicateSuite {
                    id: loaded.definition.definition_id.clone(),
                    dir: suites_dir.to_owned(),
                });
            }
            Ok(SelectedSuite {
                id,
                loaded,
                subject_fixtures: &suite.subject_fixtures,
            })
        })
        .collect()
}

fn suite_load_error(suite: &Suite) -> PackageSuitesError {
    let problems = if suite.problems.0.is_empty() {
        "suite did not produce a valid id or eval definition".to_owned()
    } else {
        suite
            .problems
            .0
            .iter()
            .map(|p| format!("{}: {}", p.at, p.detail))
            .collect::<Vec<_>>()
            .join("; ")
    };
    PackageSuitesError::SuiteLoad {
        suite: suite.label().to_owned(),
        problems,
    }
}

fn read_matrix_rank(suites_dir: &Path) -> Result<BTreeMap<String, usize>, PackageSuitesError> {
    let path = suites_dir.join(MATRIX_FILE);
    if !path.is_file() {
        return Ok(BTreeMap::new());
    }
    let bytes = std::fs::read(&path).map_err(|source| PackageSuitesError::Io {
        path: path.clone(),
        source,
    })?;
    let defaults = load::parse_matrix_defaults(&bytes).ok_or_else(|| {
        PackageSuitesError::InvalidOption(format!(
            "invalid matrix.json at {}: expected {{\"default\": [<suite id>, ...]}}",
            path.display()
        ))
    })?;
    let mut rank = BTreeMap::new();
    for (index, id) in defaults.into_iter().enumerate() {
        rank.entry(id).or_insert(index);
    }
    Ok(rank)
}

fn build_packaged_definition(
    suite: &SelectedSuite<'_>,
    allowed_splits: &[EvalSplit],
    extra_tags: &[String],
    coordinate: &str,
) -> Result<Option<PackagedSuite>, PackageSuitesError> {
    let suite_id = suite.id;
    let mut definition = suite.loaded.definition.clone();
    definition
        .cases
        .retain(|case| case.split != EvalSplit::HeldOut && allowed_splits.contains(&case.split));
    if definition.cases.is_empty() {
        return Ok(None);
    }

    for fixture in suite.subject_fixtures {
        match definition
            .subject
            .subject_fixtures
            .iter()
            .find(|existing| existing.name == fixture.name)
        {
            Some(existing) if existing != fixture => {
                return Err(PackageSuitesError::SubjectFixtureConflict {
                    suite: suite_id.to_owned(),
                    fixture: fixture.name.clone(),
                });
            }
            Some(_) => {}
            None => definition.subject.subject_fixtures.push(fixture.clone()),
        }
    }

    let mut tags: BTreeSet<String> = definition.tags.iter().cloned().collect();
    tags.insert(format!("suite:{suite_id}"));
    tags.extend(extra_tags.iter().cloned());
    definition.tags = tags.into_iter().collect();
    definition.updated_at = None;
    ensure_origin_owned(&definition.tags, coordinate).map_err(|source| {
        PackageSuitesError::InvalidOriginTag {
            suite: suite_id.to_owned(),
            source,
        }
    })?;

    definition
        .validate()
        .map_err(|source| PackageSuitesError::InvalidDefinition {
            suite: suite_id.to_owned(),
            source,
        })?;

    let mut check_value =
        serde_json::to_value(&definition).map_err(PackageSuitesError::Serialize)?;
    if let Some(object) = check_value.as_object_mut() {
        object.remove("node_did");
    }
    if json_contains_str(&check_value, OWNER) {
        return Err(PackageSuitesError::FrozenVerificationOwner {
            suite: suite_id.to_owned(),
        });
    }

    build_subject_for_definition(&definition, SubjectCommandExecution::Off)
        .and_then(|files| {
            validate_subject_files(&files)?;
            for case in &definition.cases {
                fixtures_with(
                    definition.fixtures.as_ref(),
                    case.fixtures.as_ref(),
                    &|asset| subject_asset_files(&files, asset),
                )?;
            }
            Ok(())
        })
        .map_err(|source| PackageSuitesError::InvalidSubject {
            suite: suite_id.to_owned(),
            source,
        })?;

    Ok(Some(PackagedSuite {
        id: suite_id.to_owned(),
        definition,
    }))
}

fn json_contains_str(value: &Value, needle: &str) -> bool {
    match value {
        Value::String(text) => text.contains(needle),
        Value::Array(items) => items.iter().any(|item| json_contains_str(item, needle)),
        Value::Object(fields) => fields
            .values()
            .any(|field| json_contains_str(field, needle)),
        _ => false,
    }
}

fn assemble_pack_files(
    options: &PackageSuitesOptions,
    splits: &[EvalSplit],
    extra_tags: &[String],
    description: Option<&str>,
    packaged: &[PackagedSuite],
) -> Result<(PackManifest, BTreeMap<String, Vec<u8>>), PackageSuitesError> {
    let mut files = BTreeMap::new();
    let mut suite_dirs = BTreeMap::new();
    let mut owners = BTreeMap::new();
    let mut definitions = Vec::with_capacity(packaged.len());

    for item in packaged {
        let suite_dir = canonical_suite_dir(&item.id);
        let dir_path = format!("cases/{suite_dir}");
        if let Some(first) = suite_dirs.insert(dir_path.clone(), item.id.clone()) {
            return Err(PackageSuitesError::AssetPathCollision {
                path: dir_path,
                first,
                second: item.id.clone(),
            });
        }

        let mut references = Vec::with_capacity(item.definition.cases.len());
        for case in &item.definition.cases {
            let asset_path = format!(
                "cases/{suite_dir}/{}.json",
                canonical_segment(&case.case_id, "case")
            );
            let label = format!("{}/{}", item.id, case.case_id);
            if let Some(first) = owners.insert(asset_path.clone(), label.clone()) {
                return Err(PackageSuitesError::AssetPathCollision {
                    path: asset_path,
                    first,
                    second: label,
                });
            }
            files.insert(asset_path.clone(), pretty_json(case)?);
            references.push(format!("./{asset_path}"));
        }

        let mut entry =
            serde_json::to_value(&item.definition).map_err(PackageSuitesError::Serialize)?;
        let object =
            entry
                .as_object_mut()
                .ok_or_else(|| PackageSuitesError::InvalidDefinition {
                    suite: item.id.clone(),
                    source: anyhow::anyhow!("serialized definition is not a JSON object"),
                })?;
        object.remove("node_did");
        object.remove("updated_at");
        object.remove("cases");
        interpolate::escape_values(&mut entry);
        entry["cases"] = json!(references);
        definitions.push(entry);
    }

    files.insert(
        CONFIG.to_owned(),
        pretty_json(&json!({ "eval_definitions": definitions }))?,
    );
    files.insert(
        README_FILE.to_owned(),
        render_readme(options, splits, description, packaged).into_bytes(),
    );

    let mut manifest_tags = BTreeSet::from(["eval".to_owned()]);
    manifest_tags.extend(extra_tags.iter().cloned());
    let total_cases: usize = packaged.iter().map(|i| i.definition.cases.len()).sum();
    let description = description.map(str::to_owned).unwrap_or_else(|| {
        format!(
            "Packaged eval suites ({} suites, {} cases).",
            packaged.len(),
            total_cases
        )
    });
    let manifest_value = json!({
        "manifest_version": 1,
        "name": options.pack_name,
        "version": options.version,
        "description": description,
        "authors": [AUTHOR],
        "tags": manifest_tags.into_iter().collect::<Vec<_>>(),
        "assets": files.keys().cloned().collect::<Vec<_>>(),
        "config": CONFIG,
    });
    let manifest: PackManifest = serde_json::from_value(manifest_value.clone())
        .map_err(|error| PackageSuitesError::InvalidManifest(error.into()))?;
    validate_manifest(&options.pack_name, &manifest)
        .map_err(PackageSuitesError::InvalidManifest)?;

    files.insert(MANIFEST.to_owned(), pretty_json(&manifest_value)?);
    Ok((manifest, files))
}

fn canonical_suite_dir(suite_id: &str) -> String {
    let dir = canonical_segment(suite_id, "suite");
    if is_distributable_asset_path(&format!("cases/{dir}/case.json")) {
        dir
    } else {
        format!("suite_{dir}")
    }
}

fn canonical_segment(raw: &str, prefix: &str) -> String {
    if let Some(valid) = suggest_snake_case_name(raw) {
        return valid;
    }
    let body = to_snake_case(raw);
    if body.is_empty() {
        prefix.to_owned()
    } else {
        format!("{prefix}_{body}")
    }
}

fn render_readme(
    options: &PackageSuitesOptions,
    splits: &[EvalSplit],
    description: Option<&str>,
    packaged: &[PackagedSuite],
) -> String {
    let mut text = String::new();
    let _ = writeln!(text, "# {}\n", options.pack_name);
    if let Some(description) = description {
        let _ = writeln!(text, "{description}\n");
    }
    let total_cases: usize = packaged.iter().map(|i| i.definition.cases.len()).sum();
    let splits: Vec<String> = splits.iter().map(|s| split_name(*s)).collect();
    let _ = writeln!(
        text,
        "Self-contained eval suite pack (`v{}`) containing {} cases across {} suites (splits: {}).\n",
        options.version,
        total_cases,
        packaged.len(),
        splits.join(", ")
    );
    text.push_str(
        "## Suites\n\n| suite | definition_id | cases | subject_fixtures |\n|---|---|---|---|\n",
    );
    for item in packaged {
        let _ = writeln!(
            text,
            "| {} | {} | {} | {} |",
            item.id,
            item.definition.definition_id,
            item.definition.cases.len(),
            item.definition.subject.subject_fixtures.len()
        );
    }
    text
}

fn round_trip_validate(
    manifest: &PackManifest,
    files: &BTreeMap<String, Vec<u8>>,
    packaged: &[PackagedSuite],
) -> Result<(), PackageSuitesError> {
    let config = load_pack_config(
        manifest,
        &PackInstallOptions {
            node_did: ROUNDTRIP_OWNER.to_owned(),
        },
        &|path| {
            files
                .get(path)
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("pack has no asset {path:?}"))
        },
        &|_| None,
    )
    .map_err(PackageSuitesError::RoundTripValidation)?;

    if config.eval_definitions.len() != packaged.len() {
        return Err(PackageSuitesError::RoundTripValidation(anyhow::anyhow!(
            "expected {} eval definitions on round-trip load, got {}",
            packaged.len(),
            config.eval_definitions.len()
        )));
    }
    for (loaded, item) in config.eval_definitions.iter().zip(packaged) {
        if loaded
            .cases
            .iter()
            .any(|case| case.split == EvalSplit::HeldOut)
        {
            return Err(PackageSuitesError::HeldOutForbidden);
        }
        let mut normalized = item.definition.clone();
        normalized.node_did = ROUNDTRIP_OWNER.to_owned();
        normalized.updated_at = None;
        if *loaded != normalized {
            return Err(PackageSuitesError::RoundTripValidation(anyhow::anyhow!(
                "round-trip definition {:?} differed from packaged definition",
                item.definition.definition_id
            )));
        }
    }
    Ok(())
}

fn build_and_verify_archive(
    files: &BTreeMap<String, Vec<u8>>,
) -> Result<(Vec<u8>, String), PackageSuitesError> {
    let mut bytes = Vec::new();
    let header = write_built_pack_files(files, &mut bytes, &runtime_release())
        .map_err(PackageSuitesError::ArchiveBuild)?;
    PackArchive::from_bytes(&bytes)
        .map_err(|error| PackageSuitesError::ArchiveBuild(error.into()))?;
    Ok((bytes, header.digest))
}

fn pretty_json<T>(value: &T) -> Result<Vec<u8>, PackageSuitesError>
where
    T: Serialize,
{
    let mut bytes = serde_json::to_vec_pretty(value).map_err(PackageSuitesError::Serialize)?;
    bytes.push(b'\n');
    Ok(bytes)
}
