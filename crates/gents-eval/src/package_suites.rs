use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};

use gents_documents::pack_origin::{ensure_origin_owned, PackOriginError};
use gents_documents::pack_spec::{is_valid_index_version, is_valid_pack_name, DEFAULT_NAMESPACE};
use gents_documents::{suggest_snake_case_name, EvalDefinition, EvalSplit, EvalSubjectFixture};
use gents_pack::pack::archive::{write_built_pack_files, PackArchive};
use gents_pack::pack::authoring::to_snake_case;
use gents_pack::pack::core_packs::runtime_release;
use gents_pack::pack::{
    interpolate, is_distributable_asset_path, load_pack_config, validate_manifest,
    PackInstallOptions, PackManifest,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tempfile::{NamedTempFile, TempDir};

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
        let splits: Vec<String> = self.splits.iter().map(|split| split_name(*split)).collect();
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
    #[error("invalid pack name {0:?}: must be lowercase snake_case ([a-z][a-z0-9_]*)")]
    InvalidPackName(String),
    #[error("invalid pack version {0:?}: must be a valid semver string (e.g. \"0.1.0\")")]
    InvalidVersion(String),
    #[error("pack description must not be blank")]
    InvalidDescription,
    #[error("invalid tag {0:?}: tags must not be blank")]
    InvalidTag(String),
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
    #[error("invalid matrix.json at {}: {detail}", path.display())]
    InvalidMatrix { path: PathBuf, detail: String },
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
    #[error("refusing to write non-distributable asset path {0:?}")]
    InvalidAssetPath(String),
    #[error("output directory {} is not empty; pass --force to replace it", .0.display())]
    OutputNotEmpty(PathBuf),
    #[error("refusing output path {}: {detail}", path.display())]
    UnsafeOutputPath { path: PathBuf, detail: String },
    #[error("archive path {} already exists; pass --force to replace it", .0.display())]
    ArchiveExists(PathBuf),
    #[error("refusing archive path {}: {detail}", path.display())]
    UnsafeArchivePath { path: PathBuf, detail: String },
    #[error("packaged manifest validation failed: {0:#}")]
    InvalidManifest(#[source] anyhow::Error),
    #[error("round-trip pack validation failed: {0:#}")]
    RoundTripValidation(#[source] anyhow::Error),
    #[error("building pack archive failed: {0:#}")]
    ArchiveBuild(#[source] anyhow::Error),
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
        tags: extra_tags,
        description,
    } = validate_options(options)?;
    validate_output_paths(options)?;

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
        match build_packaged_definition(&suite, &splits, &extra_tags, &coordinate)? {
            Some(item) => packaged.push(item),
            None => skipped_suites.push(suite.id.to_owned()),
        }
    }
    if packaged.is_empty() {
        let splits = splits
            .iter()
            .map(|split| split_name(*split))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(PackageSuitesError::NoMatchingCases { splits });
    }

    let (manifest, files) = assemble_pack_files(
        options,
        &splits,
        &extra_tags,
        description.as_deref(),
        &packaged,
    )?;
    let expected_definitions: Vec<EvalDefinition> = packaged
        .iter()
        .map(|item| item.definition.clone())
        .collect();

    let (staging_holder, staging_dir) =
        stage_and_validate(&options.out_dir, &manifest, &files, &expected_definitions)?;
    let staged_archive = match &options.archive {
        Some(archive_path) => Some(stage_archive(archive_path, &files)?),
        None => None,
    };

    publish_staged_directory(&options.out_dir, &staging_dir, options.force)?;
    drop(staging_holder);

    let archive_digest = match (&options.archive, staged_archive) {
        (Some(archive_path), Some((temp, digest))) => {
            persist_staged_archive(temp, archive_path, options.force)?;
            Some(digest)
        }
        _ => None,
    };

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
        tags: extra_tags,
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
        return Err(PackageSuitesError::InvalidPackName(
            options.pack_name.clone(),
        ));
    }
    if !is_valid_index_version(&options.version)
        || semver::Version::parse(&options.version).is_err()
    {
        return Err(PackageSuitesError::InvalidVersion(options.version.clone()));
    }
    let description = match &options.description {
        Some(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return Err(PackageSuitesError::InvalidDescription);
            }
            Some(trimmed.to_owned())
        }
        None => None,
    };
    let mut tags = BTreeSet::new();
    for raw in &options.tags {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(PackageSuitesError::InvalidTag(raw.clone()));
        }
        tags.insert(trimmed.to_owned());
    }
    let splits = if options.splits.is_empty() {
        vec![EvalSplit::Validation]
    } else {
        let mut canonical = Vec::new();
        for split in [EvalSplit::Train, EvalSplit::Validation] {
            if options.splits.contains(&split) {
                canonical.push(split);
            }
        }
        canonical
    };
    Ok(ValidatedOptions {
        splits,
        tags: tags.into_iter().collect(),
        description,
    })
}

fn validate_output_paths(options: &PackageSuitesOptions) -> Result<(), PackageSuitesError> {
    let out_dir = &options.out_dir;
    if out_dir.as_os_str().is_empty() || out_dir.file_name().is_none() {
        return Err(PackageSuitesError::UnsafeOutputPath {
            path: out_dir.clone(),
            detail: "output path must name a directory".to_owned(),
        });
    }
    match std::fs::symlink_metadata(out_dir) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(source) => {
            return Err(PackageSuitesError::Io {
                path: out_dir.clone(),
                source,
            });
        }
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(PackageSuitesError::UnsafeOutputPath {
                    path: out_dir.clone(),
                    detail: "output path must not be a symlink".to_owned(),
                });
            }
            if !meta.is_dir() {
                return Err(PackageSuitesError::UnsafeOutputPath {
                    path: out_dir.clone(),
                    detail: "output path exists and is not a directory".to_owned(),
                });
            }
            if !options.force && dir_is_non_empty(out_dir)? {
                return Err(PackageSuitesError::OutputNotEmpty(out_dir.clone()));
            }
        }
    }

    let resolved_out = resolve_through_existing_ancestor(out_dir)?;
    let resolved_suites = resolve_through_existing_ancestor(&options.suites_dir)?;
    check_out_dir_safety(
        out_dir,
        &resolved_out,
        &options.suites_dir,
        &resolved_suites,
    )?;

    if let Some(archive_path) = &options.archive {
        validate_archive_path(
            archive_path,
            out_dir,
            &resolved_out,
            &options.suites_dir,
            &resolved_suites,
            options.force,
        )?;
    }
    Ok(())
}

fn dir_is_non_empty(dir: &Path) -> Result<bool, PackageSuitesError> {
    let mut entries = std::fs::read_dir(dir).map_err(|source| PackageSuitesError::Io {
        path: dir.to_owned(),
        source,
    })?;
    Ok(entries
        .next()
        .transpose()
        .map_err(|source| PackageSuitesError::Io {
            path: dir.to_owned(),
            source,
        })?
        .is_some())
}

fn check_out_dir_safety(
    out_dir: &Path,
    resolved_out: &Path,
    suites_dir: &Path,
    resolved_suites: &Path,
) -> Result<(), PackageSuitesError> {
    if resolved_out.parent().is_none() {
        return Err(PackageSuitesError::UnsafeOutputPath {
            path: out_dir.to_owned(),
            detail: "refusing filesystem root".to_owned(),
        });
    }
    if resolved_out == resolved_suites
        || resolved_suites.starts_with(resolved_out)
        || resolved_out.starts_with(resolved_suites)
    {
        return Err(PackageSuitesError::UnsafeOutputPath {
            path: out_dir.to_owned(),
            detail: format!(
                "output path overlaps input suites directory {}",
                suites_dir.display()
            ),
        });
    }
    if let Ok(cwd) = std::env::current_dir().and_then(|dir| dir.canonicalize()) {
        if cwd == resolved_out || cwd.starts_with(resolved_out) {
            return Err(PackageSuitesError::UnsafeOutputPath {
                path: out_dir.to_owned(),
                detail: "refusing the current working directory or its ancestor".to_owned(),
            });
        }
    }
    if let Some(home) = std::env::home_dir().and_then(|dir| dir.canonicalize().ok()) {
        if home == resolved_out || home.starts_with(resolved_out) {
            return Err(PackageSuitesError::UnsafeOutputPath {
                path: out_dir.to_owned(),
                detail: "refusing the user home directory or its ancestor".to_owned(),
            });
        }
    }
    Ok(())
}

fn validate_archive_path(
    archive_path: &Path,
    out_dir: &Path,
    resolved_out: &Path,
    suites_dir: &Path,
    resolved_suites: &Path,
    force: bool,
) -> Result<(), PackageSuitesError> {
    if archive_path.as_os_str().is_empty() || archive_path.file_name().is_none() {
        return Err(PackageSuitesError::UnsafeArchivePath {
            path: archive_path.to_owned(),
            detail: "archive path must name a file".to_owned(),
        });
    }
    match std::fs::symlink_metadata(archive_path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(source) => {
            return Err(PackageSuitesError::Io {
                path: archive_path.to_owned(),
                source,
            });
        }
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(PackageSuitesError::UnsafeArchivePath {
                    path: archive_path.to_owned(),
                    detail: "archive path must not be a symlink".to_owned(),
                });
            }
            if meta.is_dir() {
                return Err(PackageSuitesError::UnsafeArchivePath {
                    path: archive_path.to_owned(),
                    detail: "archive path exists and is a directory".to_owned(),
                });
            }
            if !force {
                return Err(PackageSuitesError::ArchiveExists(archive_path.to_owned()));
            }
        }
    }
    let resolved_archive = resolve_through_existing_ancestor(archive_path)?;
    if resolved_archive == resolved_out || resolved_archive.starts_with(resolved_out) {
        return Err(PackageSuitesError::UnsafeArchivePath {
            path: archive_path.to_owned(),
            detail: format!(
                "archive path must not lie inside output directory {}",
                out_dir.display()
            ),
        });
    }
    if resolved_archive == resolved_suites || resolved_archive.starts_with(resolved_suites) {
        return Err(PackageSuitesError::UnsafeArchivePath {
            path: archive_path.to_owned(),
            detail: format!(
                "archive path must not lie inside input suites directory {}",
                suites_dir.display()
            ),
        });
    }
    Ok(())
}

/// Resolves `path` by canonicalizing its deepest existing ancestor so symlinked
/// parent directories are compared on the same real path even when the leaf
/// does not exist yet.
fn resolve_through_existing_ancestor(path: &Path) -> Result<PathBuf, PackageSuitesError> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|source| PackageSuitesError::Io {
                path: path.to_owned(),
                source,
            })?
            .join(path)
    };
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut cursor = absolute.as_path();
    let base = loop {
        match cursor.canonicalize() {
            Ok(canonical) => break canonical,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let Some(component) = cursor.components().next_back() else {
                    break PathBuf::new();
                };
                match component {
                    Component::Normal(name) => tail.push(name.to_os_string()),
                    Component::ParentDir => tail.push(std::ffi::OsString::from("..")),
                    Component::CurDir => {}
                    Component::RootDir | Component::Prefix(_) => break cursor.to_path_buf(),
                }
                match cursor.parent() {
                    Some(parent) => cursor = parent,
                    None => break PathBuf::new(),
                }
            }
            Err(source) => {
                return Err(PackageSuitesError::Io {
                    path: cursor.to_path_buf(),
                    source,
                });
            }
        }
    };
    let mut resolved = base;
    for segment in tail.into_iter().rev() {
        for component in Path::new(&segment).components() {
            match component {
                Component::CurDir => {}
                Component::ParentDir => {
                    resolved.pop();
                }
                other => resolved.push(other.as_os_str()),
            }
        }
    }
    Ok(resolved)
}

fn select_suites<'a>(
    suites_dir: &Path,
    requested: &[String],
    all_suites: &'a [Suite],
) -> Result<Vec<SelectedSuite<'a>>, PackageSuitesError> {
    let raw: Vec<&'a Suite> = if requested.is_empty() {
        let matrix_rank = read_matrix_rank(suites_dir)?;
        let mut ordered: Vec<&'a Suite> = all_suites.iter().collect();
        ordered.sort_by(|a, b| {
            let a_rank =
                a.id.as_deref()
                    .and_then(|id| matrix_rank.get(id).copied())
                    .unwrap_or(usize::MAX);
            let b_rank =
                b.id.as_deref()
                    .and_then(|id| matrix_rank.get(id).copied())
                    .unwrap_or(usize::MAX);
            (a_rank, a.label(), a.path.as_str()).cmp(&(b_rank, b.label(), b.path.as_str()))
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
            if matches.is_empty() {
                let known = all_suites
                    .iter()
                    .map(Suite::label)
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(PackageSuitesError::UnknownSuite {
                    id: id.clone(),
                    dir: suites_dir.to_owned(),
                    known,
                });
            }
            if matches.len() > 1 {
                return Err(PackageSuitesError::DuplicateSuite {
                    id: id.clone(),
                    dir: suites_dir.to_owned(),
                });
            }
            chosen.push(matches[0]);
        }
        chosen
    };

    let mut suite_ids = BTreeSet::new();
    let mut definition_ids = BTreeSet::new();
    let mut validated = Vec::with_capacity(raw.len());
    for suite in raw {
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
        if !definition_ids.insert(loaded.definition.definition_id.as_str()) {
            return Err(PackageSuitesError::DuplicateSuite {
                id: loaded.definition.definition_id.clone(),
                dir: suites_dir.to_owned(),
            });
        }
        validated.push(SelectedSuite {
            id,
            loaded,
            subject_fixtures: &suite.subject_fixtures,
        });
    }
    Ok(validated)
}

fn suite_load_error(suite: &Suite) -> PackageSuitesError {
    let problems = if suite.problems.0.is_empty() {
        "suite did not produce a valid id or eval definition".to_owned()
    } else {
        suite
            .problems
            .0
            .iter()
            .map(|problem| format!("{}: {}", problem.at, problem.detail))
            .collect::<Vec<_>>()
            .join("; ")
    };
    PackageSuitesError::SuiteLoad {
        suite: suite.label().to_owned(),
        problems,
    }
}

fn read_matrix_rank(suites_dir: &Path) -> Result<BTreeMap<String, usize>, PackageSuitesError> {
    let matrix_path = suites_dir.join(MATRIX_FILE);
    if !matrix_path.is_file() {
        return Ok(BTreeMap::new());
    }
    let bytes = std::fs::read(&matrix_path).map_err(|source| PackageSuitesError::Io {
        path: matrix_path.clone(),
        source,
    })?;
    let defaults =
        load::parse_matrix_defaults(&bytes).ok_or_else(|| PackageSuitesError::InvalidMatrix {
            path: matrix_path,
            detail: "expected {\"default\": [<suite id>, ...]}".to_owned(),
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

    merge_subject_fixtures(suite_id, &mut definition, suite.subject_fixtures)?;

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

    let subject_files = build_subject_for_definition(&definition, SubjectCommandExecution::Off)
        .and_then(|files| {
            validate_subject_files(&files)?;
            for case in &definition.cases {
                fixtures_with(
                    definition.fixtures.as_ref(),
                    case.fixtures.as_ref(),
                    &|asset| subject_asset_files(&files, asset),
                )?;
            }
            Ok(files)
        })
        .map_err(|source| PackageSuitesError::InvalidSubject {
            suite: suite_id.to_owned(),
            source,
        })?;
    let _ = subject_files;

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

fn merge_subject_fixtures(
    suite_id: &str,
    definition: &mut EvalDefinition,
    suite_fixtures: &[EvalSubjectFixture],
) -> Result<(), PackageSuitesError> {
    for fixture in suite_fixtures {
        if let Some(existing) = definition
            .subject
            .subject_fixtures
            .iter()
            .find(|existing| existing.name == fixture.name)
        {
            if existing != fixture {
                return Err(PackageSuitesError::SubjectFixtureConflict {
                    suite: suite_id.to_owned(),
                    fixture: fixture.name.clone(),
                });
            }
            continue;
        }
        definition.subject.subject_fixtures.push(fixture.clone());
    }
    Ok(())
}

fn assemble_pack_files(
    options: &PackageSuitesOptions,
    splits: &[EvalSplit],
    extra_tags: &[String],
    description: Option<&str>,
    packaged: &[PackagedSuite],
) -> Result<(PackManifest, BTreeMap<String, Vec<u8>>), PackageSuitesError> {
    let mut files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut suite_dirs: BTreeMap<String, String> = BTreeMap::new();
    let mut owners: BTreeMap<String, String> = BTreeMap::new();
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
            let asset_path = canonical_case_asset_path(&suite_dir, &case.case_id)?;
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

    let config = json!({ "eval_definitions": definitions });
    files.insert(CONFIG.to_owned(), pretty_json(&config)?);
    files.insert(
        README_FILE.to_owned(),
        render_readme(options, splits, description, packaged).into_bytes(),
    );

    let mut manifest_tags = BTreeSet::from(["eval".to_owned()]);
    manifest_tags.extend(extra_tags.iter().cloned());
    let total_cases: usize = packaged
        .iter()
        .map(|item| item.definition.cases.len())
        .sum();
    let description = description.map(str::to_owned).unwrap_or_else(|| {
        format!(
            "Packaged eval suites ({} suites, {} cases).",
            packaged.len(),
            total_cases
        )
    });
    let assets: Vec<String> = files.keys().cloned().collect();
    let manifest_value = json!({
        "manifest_version": 1,
        "name": options.pack_name,
        "version": options.version,
        "description": description,
        "authors": [AUTHOR],
        "tags": manifest_tags.into_iter().collect::<Vec<_>>(),
        "assets": assets,
        "config": CONFIG,
    });
    let manifest: PackManifest = serde_json::from_value(manifest_value.clone())
        .map_err(|error| PackageSuitesError::InvalidManifest(error.into()))?;
    validate_manifest(&options.pack_name, &manifest)
        .map_err(PackageSuitesError::InvalidManifest)?;

    files.insert(MANIFEST.to_owned(), pretty_json(&manifest_value)?);
    if let Some(path) = files.keys().find(|path| !is_distributable_asset_path(path)) {
        return Err(PackageSuitesError::InvalidAssetPath(path.clone()));
    }
    Ok((manifest, files))
}

fn canonical_suite_dir(suite_id: &str) -> String {
    let suite_dir = canonical_segment(suite_id, "suite");
    if is_distributable_asset_path(&format!("cases/{suite_dir}/case.json")) {
        suite_dir
    } else {
        format!("suite_{suite_dir}")
    }
}

fn canonical_case_asset_path(suite_dir: &str, case_id: &str) -> Result<String, PackageSuitesError> {
    let case_stem = canonical_segment(case_id, "case");
    let path = format!("cases/{suite_dir}/{case_stem}.json");
    if !is_distributable_asset_path(&path) {
        return Err(PackageSuitesError::InvalidAssetPath(path));
    }
    Ok(path)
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
    let total_cases: usize = packaged
        .iter()
        .map(|item| item.definition.cases.len())
        .sum();
    let splits: Vec<String> = splits.iter().map(|split| split_name(*split)).collect();
    if let Some(description) = description {
        let _ = writeln!(text, "{description}\n");
    }
    let _ = writeln!(
        text,
        "Self-contained eval suite pack (`v{}`) containing {} cases across {} suites (splits: {}).\n",
        options.version,
        total_cases,
        packaged.len(),
        splits.join(", ")
    );
    text.push_str("## Suites\n\n");
    text.push_str("| suite | definition_id | cases | subject_fixtures |\n");
    text.push_str("|---|---|---|---|\n");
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

fn stage_and_validate(
    out_dir: &Path,
    manifest: &PackManifest,
    files: &BTreeMap<String, Vec<u8>>,
    expected: &[EvalDefinition],
) -> Result<(TempDir, PathBuf), PackageSuitesError> {
    let parent = parent_dir(out_dir);
    std::fs::create_dir_all(parent).map_err(|source| PackageSuitesError::Io {
        path: parent.to_path_buf(),
        source,
    })?;
    let holder = private_sibling_dir(parent, ".package-suites-stage-")?;
    let staging = holder.path().join("pack");
    std::fs::create_dir_all(&staging).map_err(|source| PackageSuitesError::Io {
        path: staging.clone(),
        source,
    })?;
    for (relative, bytes) in files {
        let target = staging.join(relative);
        if let Some(dir) = target.parent() {
            std::fs::create_dir_all(dir).map_err(|source| PackageSuitesError::Io {
                path: dir.to_path_buf(),
                source,
            })?;
        }
        std::fs::write(&target, bytes).map_err(|source| PackageSuitesError::Io {
            path: target,
            source,
        })?;
    }

    let config = load_pack_config(
        manifest,
        &PackInstallOptions {
            node_did: ROUNDTRIP_OWNER.to_owned(),
        },
        &|path| Ok(std::fs::read(staging.join(path))?),
        &|_| None,
    )
    .map_err(PackageSuitesError::RoundTripValidation)?;

    if config.eval_definitions.len() != expected.len() {
        return Err(PackageSuitesError::RoundTripValidation(anyhow::anyhow!(
            "expected {} eval definitions on round-trip load, got {}",
            expected.len(),
            config.eval_definitions.len()
        )));
    }
    for (loaded, expected) in config.eval_definitions.iter().zip(expected) {
        if loaded
            .cases
            .iter()
            .any(|case| case.split == EvalSplit::HeldOut)
        {
            return Err(PackageSuitesError::HeldOutForbidden);
        }
        let mut normalized = expected.clone();
        normalized.node_did = ROUNDTRIP_OWNER.to_owned();
        normalized.updated_at = None;
        if *loaded != normalized {
            return Err(PackageSuitesError::RoundTripValidation(anyhow::anyhow!(
                "round-trip definition {:?} differed from packaged definition",
                expected.definition_id
            )));
        }
    }
    Ok((holder, staging))
}

fn stage_archive(
    archive_path: &Path,
    files: &BTreeMap<String, Vec<u8>>,
) -> Result<(NamedTempFile, String), PackageSuitesError> {
    let mut bytes = Vec::new();
    let header = write_built_pack_files(files, &mut bytes, &runtime_release())
        .map_err(PackageSuitesError::ArchiveBuild)?;
    PackArchive::from_bytes(&bytes)
        .map_err(|error| PackageSuitesError::ArchiveBuild(error.into()))?;

    let parent = parent_dir(archive_path);
    std::fs::create_dir_all(parent).map_err(|source| PackageSuitesError::Io {
        path: parent.to_path_buf(),
        source,
    })?;
    let mut temp = tempfile::Builder::new()
        .prefix(".package-suites-archive-")
        .tempfile_in(parent)
        .map_err(|source| PackageSuitesError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    temp.write_all(&bytes)
        .and_then(|()| temp.flush())
        .map_err(|source| PackageSuitesError::Io {
            path: archive_path.to_owned(),
            source,
        })?;
    Ok((temp, header.digest))
}

fn publish_staged_directory(
    out_dir: &Path,
    staging: &Path,
    force: bool,
) -> Result<(), PackageSuitesError> {
    let existing = match std::fs::symlink_metadata(out_dir) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(source) => {
            return Err(PackageSuitesError::Io {
                path: out_dir.to_owned(),
                source,
            });
        }
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(PackageSuitesError::UnsafeOutputPath {
                    path: out_dir.to_owned(),
                    detail: "output path changed to a symlink or non-directory".to_owned(),
                });
            }
            true
        }
    };

    if !force {
        // POSIX rename replaces an empty target directory atomically and fails
        // with DirectoryNotEmpty if another writer populated it concurrently.
        return std::fs::rename(staging, out_dir).map_err(|source| {
            if matches!(
                source.kind(),
                std::io::ErrorKind::DirectoryNotEmpty | std::io::ErrorKind::AlreadyExists
            ) {
                PackageSuitesError::OutputNotEmpty(out_dir.to_owned())
            } else {
                PackageSuitesError::Io {
                    path: out_dir.to_owned(),
                    source,
                }
            }
        });
    }

    if !existing {
        return std::fs::rename(staging, out_dir).map_err(|source| PackageSuitesError::Io {
            path: out_dir.to_owned(),
            source,
        });
    }

    let parent = parent_dir(out_dir);
    let backup_holder = private_sibling_dir(parent, ".package-suites-backup-")?;
    let backup = backup_holder.path().join("pack");
    std::fs::rename(out_dir, &backup).map_err(|source| PackageSuitesError::Io {
        path: out_dir.to_owned(),
        source,
    })?;
    if let Err(publish_error) = std::fs::rename(staging, out_dir) {
        if let Err(restore_error) = std::fs::rename(&backup, out_dir) {
            let kept = backup_holder.keep();
            return Err(PackageSuitesError::RestoreFailed {
                path: out_dir.to_owned(),
                backup: kept.join("pack"),
                source: restore_error,
            });
        }
        return Err(PackageSuitesError::Io {
            path: out_dir.to_owned(),
            source: publish_error,
        });
    }
    backup_holder
        .close()
        .map_err(|source| PackageSuitesError::Io {
            path: out_dir.to_owned(),
            source,
        })?;
    Ok(())
}

fn persist_staged_archive(
    temp: NamedTempFile,
    path: &Path,
    force: bool,
) -> Result<(), PackageSuitesError> {
    if force {
        temp.persist(path).map_err(|error| PackageSuitesError::Io {
            path: path.to_owned(),
            source: error.error,
        })?;
    } else {
        temp.persist_noclobber(path).map_err(|error| {
            if error.error.kind() == std::io::ErrorKind::AlreadyExists {
                PackageSuitesError::ArchiveExists(path.to_owned())
            } else {
                PackageSuitesError::Io {
                    path: path.to_owned(),
                    source: error.error,
                }
            }
        })?;
    }
    Ok(())
}

fn parent_dir(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn private_sibling_dir(parent: &Path, prefix: &str) -> Result<TempDir, PackageSuitesError> {
    tempfile::Builder::new()
        .prefix(prefix)
        .tempdir_in(parent)
        .map_err(|source| PackageSuitesError::Io {
            path: parent.to_path_buf(),
            source,
        })
}

fn pretty_json<T>(value: &T) -> Result<Vec<u8>, PackageSuitesError>
where
    T: Serialize,
{
    let mut bytes = serde_json::to_vec_pretty(value).map_err(PackageSuitesError::Serialize)?;
    bytes.push(b'\n');
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_documents::read_desired_state_typed_in_txn;
    use gents_pack::pack::{
        install_pack_documents, load_pack_install_config, DriftPolicy, InstalledVia, PackIdentity,
    };
    use gents_store::collection::Collection;

    fn write_json(root: &Path, relative: &str, value: &Value) {
        let path = root.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
    }

    fn synthetic_case(case_id: &str, split: &str, prompt: &str) -> Value {
        json!({
            "case_id": case_id,
            "split": split,
            "stages": [{
                "stage_id": "ask",
                "prompt": prompt,
                "checks": [{
                    "check": "final_message_matches",
                    "tier": "acceptance",
                    "params": {
                        "all": [{ "matches": "(?i)ok" }]
                    }
                }]
            }]
        })
    }

    fn write_suite(
        suite_dir: &Path,
        suite_id: &str,
        definition_id: &str,
        cases: &[(&str, &str)],
        subject_fixtures: Value,
    ) {
        let mut assets = vec!["README.md".to_owned(), "pack_config.json".to_owned()];
        let mut case_refs = Vec::new();
        for (file_stem, _) in cases {
            let rel = format!("cases/{file_stem}.json");
            assets.push(rel.clone());
            case_refs.push(format!("./{rel}"));
        }
        write_json(
            suite_dir,
            "suite.json",
            &json!({
                "id": suite_id,
                "title": format!("Suite {suite_id}"),
                "coverage": ["synthetic"],
                "subject_fixtures": subject_fixtures,
            }),
        );
        let manifest_name = canonical_segment(suite_id, "suite");
        write_json(
            suite_dir,
            "manifest.json",
            &json!({
                "manifest_version": 1,
                "name": manifest_name,
                "version": "0.1.0",
                "description": format!("Synthetic suite {suite_id}."),
                "authors": ["tests"],
                "assets": assets,
                "config": "pack_config.json",
            }),
        );
        std::fs::write(suite_dir.join("README.md"), format!("# {suite_id}\n")).unwrap();
        write_json(
            suite_dir,
            "pack_config.json",
            &json!({
                "eval_definitions": [{
                    "definition_id": definition_id,
                    "comparability_version": 1,
                    "title": format!("Definition {definition_id}"),
                    "subject": {
                        "kind": "agent",
                        "inference_slots": ["engineer"]
                    },
                    "cases": case_refs,
                }]
            }),
        );
        for (file_stem, split) in cases {
            let case_id = file_stem.replace('_', "-");
            write_json(
                suite_dir,
                &format!("cases/{file_stem}.json"),
                &synthetic_case(
                    &case_id,
                    split,
                    &format!("Answer case {case_id} and keep ${{KEEP_LITERAL}} verbatim."),
                ),
            );
            write_json(
                suite_dir,
                &format!("vectors/cases/{file_stem}.json"),
                &json!({ "synthetic_vector": true }),
            );
        }
    }

    fn inline_skill_and_target_fixture() -> Value {
        json!([{
            "name": "bench_skill",
            "why": "Provides an inline skill and agent target referencing the Engineer slot.",
            "documents": {
                "skills": [{
                    "skill_id": "bench-helper",
                    "name": "Bench Helper",
                    "description": "Synthetic skill fixture",
                    "instructions": "Keep ${GENTS_PACK_NODE_DID} and $trial literal.",
                    "tags": ["bench"]
                }],
                "agent_targets": [{
                    "target_id": "bench-target",
                    "target_node_did": "${GENTS_PACK_NODE_DID}",
                    "name": "Bench Target",
                    "description": "Synthetic target fixture",
                    "agent_did": "gents:agent-slot:engineer"
                }]
            }
        }])
    }

    fn collect_relative_files(root: &Path) -> BTreeSet<String> {
        let mut files = BTreeSet::new();
        let mut pending = vec![root.to_path_buf()];
        while let Some(dir) = pending.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let entry = entry.unwrap();
                let path = entry.path();
                if path.is_dir() {
                    pending.push(path);
                } else {
                    files.insert(
                        path.strip_prefix(root)
                            .unwrap()
                            .to_string_lossy()
                            .replace('\\', "/"),
                    );
                }
            }
        }
        files
    }

    fn base_options(suites_dir: PathBuf, out_dir: PathBuf) -> PackageSuitesOptions {
        PackageSuitesOptions {
            suites_dir,
            suites: Vec::new(),
            splits: Vec::new(),
            pack_name: "gents_bench_test".to_owned(),
            version: DEFAULT_VERSION.to_owned(),
            description: None,
            tags: vec!["val28".to_owned()],
            out_dir,
            archive: None,
            force: false,
        }
    }

    #[test]
    fn packages_validation_only_excludes_held_out_and_vectors_and_inlines_fixtures() {
        let workspace = tempfile::tempdir().unwrap();
        let suites_root = workspace.path().join("suites");
        let out_dir = workspace.path().join("packaged");
        let archive_path = workspace.path().join("gents_bench_test.pack");

        write_json(
            &suites_root,
            MATRIX_FILE,
            &json!({ "default": ["beta-suite", "alpha-suite"] }),
        );
        write_suite(
            &suites_root.join("alpha-suite"),
            "alpha-suite",
            "alpha-def",
            &[
                ("train_one", "train"),
                ("val_one", "validation"),
                ("secret_one", "held_out"),
            ],
            inline_skill_and_target_fixture(),
        );
        write_suite(
            &suites_root.join("beta-suite"),
            "beta-suite",
            "beta-def",
            &[("val_beta", "validation"), ("secret_beta", "held_out")],
            json!([]),
        );
        write_suite(
            &suites_root.join("train-only"),
            "train-only",
            "train-only-def",
            &[("only_train", "train"), ("only_secret", "held_out")],
            json!([]),
        );
        std::fs::create_dir_all(suites_root.join("alpha-suite/.git")).unwrap();
        std::fs::write(
            suites_root.join("alpha-suite/.git/HEAD"),
            "ref: refs/heads/main\n",
        )
        .unwrap();

        let mut options = base_options(suites_root, out_dir.clone());
        options.archive = Some(archive_path.clone());
        let report = package_suites(&options).unwrap();

        assert_eq!(report.pack_name, "gents_bench_test");
        assert_eq!(report.splits, vec![EvalSplit::Validation]);
        assert_eq!(report.total_cases, 2);
        assert_eq!(report.skipped_suites, vec!["train-only"]);
        assert_eq!(
            report
                .suites
                .iter()
                .map(|suite| (suite.id.as_str(), suite.cases, suite.subject_fixtures))
                .collect::<Vec<_>>(),
            vec![("beta-suite", 1, 0), ("alpha-suite", 1, 1)]
        );
        assert!(report.archive_digest.is_some());

        let readme = std::fs::read_to_string(out_dir.join(README_FILE)).unwrap();
        assert!(!readme.contains("train-only"), "{readme}");

        let emitted = collect_relative_files(&out_dir);
        assert_eq!(
            emitted,
            BTreeSet::from([
                "README.md".to_owned(),
                "cases/alpha_suite/val_one.json".to_owned(),
                "cases/beta_suite/val_beta.json".to_owned(),
                "manifest.json".to_owned(),
                "pack_config.json".to_owned(),
            ])
        );
        assert!(emitted.iter().all(|path| !path.contains("vectors")));
        assert!(emitted.iter().all(|path| !path.contains(".git")));
        assert!(emitted.iter().all(|path| !path.contains("secret")));

        let manifest: PackManifest =
            serde_json::from_slice(&std::fs::read(out_dir.join(MANIFEST)).unwrap()).unwrap();
        let config = load_pack_config(
            &manifest,
            &PackInstallOptions {
                node_did: "did:key:other-installer".to_owned(),
            },
            &|path| Ok(std::fs::read(out_dir.join(path))?),
            &|_| None,
        )
        .unwrap();
        assert_eq!(config.eval_definitions.len(), 2);
        for def in &config.eval_definitions {
            assert!(def.cases.iter().all(|c| c.split == EvalSplit::Validation));
            assert!(def.tags.contains(&"val28".to_owned()));
        }
        let alpha = config
            .eval_definitions
            .iter()
            .find(|def| def.definition_id == "alpha-def")
            .unwrap();
        assert!(alpha.tags.contains(&"suite:alpha-suite".to_owned()));
        assert_eq!(
            alpha.cases[0].stages[0].prompt,
            "Answer case val-one and keep ${KEEP_LITERAL} verbatim."
        );
        assert_eq!(alpha.subject.subject_fixtures.len(), 1);
        assert_eq!(alpha.subject.subject_fixtures[0].name, "bench_skill");

        let subject_files =
            build_subject_for_definition(alpha, SubjectCommandExecution::Off).unwrap();
        validate_subject_files(&subject_files).unwrap();
        let subject_config: Value = serde_json::from_slice(&subject_files[CONFIG]).unwrap();
        let skills = subject_config["skills"].as_array().unwrap();
        assert!(
            skills
                .iter()
                .any(|skill| skill["skill_id"] == "bench-helper"
                    && skill["instructions"] == "Keep ${GENTS_PACK_NODE_DID} and $trial literal."),
            "{subject_config}"
        );

        let archive_bytes = std::fs::read(&archive_path).unwrap();
        let archive = PackArchive::from_bytes(&archive_bytes).unwrap();
        assert_eq!(archive.manifest().name, "gents_bench_test");
        assert_eq!(archive.digest(), report.archive_digest.as_deref().unwrap());
    }

    #[test]
    fn refuses_held_out_split_with_typed_error() {
        let workspace = tempfile::tempdir().unwrap();
        let suites_root = workspace.path().join("suites");
        write_suite(
            &suites_root.join("desk"),
            "desk",
            "desk",
            &[("val_a", "validation"), ("held_a", "held_out")],
            json!([]),
        );

        let mut options = base_options(suites_root, workspace.path().join("out"));
        options.splits = vec![EvalSplit::Validation, EvalSplit::HeldOut];
        let error = package_suites(&options).unwrap_err();
        assert!(
            matches!(error, PackageSuitesError::HeldOutForbidden),
            "{error}"
        );
        assert!(!options.out_dir.exists());
    }

    #[test]
    fn refuses_external_asset_and_invalid_subject_fixtures_at_package_time() {
        let workspace = tempfile::tempdir().unwrap();
        let suites_root = workspace.path().join("suites");
        let suite_dir = suites_root.join("with-asset");
        write_suite(
            &suite_dir,
            "with-asset",
            "with-asset",
            &[("val_a", "validation")],
            json!([{
                "name": "external_file",
                "why": "References a suite file on disk.",
                "assets": ["fixtures/extra.txt"]
            }]),
        );
        std::fs::create_dir_all(suite_dir.join("fixtures")).unwrap();
        std::fs::write(suite_dir.join("fixtures/extra.txt"), "external").unwrap();

        let options = base_options(suites_root, workspace.path().join("out"));
        let error = package_suites(&options).unwrap_err();
        assert!(
            matches!(error, PackageSuitesError::InvalidDefinition { .. }),
            "{error}"
        );
        assert!(!options.out_dir.exists());

        let broken_root = workspace.path().join("broken_subject");
        write_suite(
            &broken_root.join("bad-sidecar"),
            "bad-sidecar",
            "bad-sidecar",
            &[("val_a", "validation")],
            json!([{
                "name": "missing_prompt",
                "why": "References an undeclared sidecar in skill instructions.",
                "documents": {
                    "skills": [{
                        "skill_id": "broken",
                        "name": "Broken",
                        "description": "Missing sidecar",
                        "instructions": "./skills/missing.md"
                    }]
                }
            }]),
        );
        let error =
            package_suites(&base_options(broken_root, workspace.path().join("out2"))).unwrap_err();
        assert!(
            matches!(error, PackageSuitesError::InvalidSubject { .. }),
            "{error}"
        );

        let missing_case_asset = workspace.path().join("missing_case_asset");
        write_suite(
            &missing_case_asset.join("needs-asset"),
            "needs-asset",
            "needs-asset",
            &[("val_a", "validation")],
            json!([]),
        );
        write_json(
            &missing_case_asset.join("needs-asset"),
            "cases/val_a.json",
            &json!({
                "case_id": "val-a",
                "split": "validation",
                "fixtures": { "assets": ["fixtures/missing.txt"] },
                "stages": [{
                    "stage_id": "ask",
                    "prompt": "Reply ok.",
                    "checks": [{
                        "check": "final_message_matches",
                        "tier": "acceptance",
                        "params": { "all": [{ "matches": "(?i)ok" }] }
                    }]
                }]
            }),
        );
        let error = package_suites(&base_options(
            missing_case_asset,
            workspace.path().join("out3"),
        ))
        .unwrap_err();
        assert!(
            matches!(error, PackageSuitesError::InvalidSubject { .. }),
            "{error}"
        );
    }

    #[test]
    fn refuses_fixture_conflict_foreign_origin_tag_and_suite_dir_collision() {
        let workspace = tempfile::tempdir().unwrap();
        let suites_root = workspace.path().join("conflict");
        let suite_dir = suites_root.join("desk");
        write_suite(
            &suite_dir,
            "desk",
            "desk",
            &[("val_a", "validation")],
            json!([{ "name": "shared", "why": "From suite.json" }]),
        );
        write_json(
            &suite_dir,
            "pack_config.json",
            &json!({
                "eval_definitions": [{
                    "definition_id": "desk",
                    "comparability_version": 1,
                    "subject": {
                        "kind": "agent",
                        "inference_slots": ["engineer"],
                        "subject_fixtures": [{ "name": "shared", "why": "Different reason" }]
                    },
                    "cases": ["./cases/val_a.json"]
                }]
            }),
        );
        let error =
            package_suites(&base_options(suites_root, workspace.path().join("out_c"))).unwrap_err();
        assert!(
            matches!(error, PackageSuitesError::SubjectFixtureConflict { .. }),
            "{error}"
        );

        let origin_root = workspace.path().join("origin");
        write_suite(
            &origin_root.join("desk"),
            "desk",
            "desk",
            &[("val_a", "validation")],
            json!([]),
        );
        let mut opts = base_options(origin_root, workspace.path().join("out_o"));
        opts.tags.push("gents:pack:other/pack".to_owned());
        let error = package_suites(&opts).unwrap_err();
        assert!(
            matches!(error, PackageSuitesError::InvalidOriginTag { .. }),
            "{error}"
        );

        let collision_root = workspace.path().join("collision");
        write_suite(
            &collision_root.join("a-b"),
            "a-b",
            "a-b",
            &[("val_one", "validation")],
            json!([]),
        );
        write_suite(
            &collision_root.join("a_b"),
            "a_b",
            "a_b",
            &[("val_two", "validation")],
            json!([]),
        );
        let error = package_suites(&base_options(
            collision_root,
            workspace.path().join("out_col"),
        ))
        .unwrap_err();
        assert!(
            matches!(error, PackageSuitesError::AssetPathCollision { .. }),
            "{error}"
        );
    }

    #[test]
    fn refuses_overlapping_output_and_symlinked_archive_inside_output() {
        let workspace = tempfile::tempdir().unwrap();
        let suites_root = workspace.path().join("suites");
        write_suite(
            &suites_root.join("desk"),
            "desk",
            "desk",
            &[("val_a", "validation")],
            json!([]),
        );

        let mut inside_suites = base_options(suites_root.clone(), suites_root.join("desk"));
        inside_suites.force = true;
        let error = package_suites(&inside_suites).unwrap_err();
        assert!(
            matches!(error, PackageSuitesError::UnsafeOutputPath { .. }),
            "{error}"
        );

        let mut archive_in_suites = base_options(suites_root.clone(), workspace.path().join("out"));
        archive_in_suites.archive = Some(suites_root.join("desk/suite.json"));
        archive_in_suites.force = true;
        let error = package_suites(&archive_in_suites).unwrap_err();
        assert!(
            matches!(error, PackageSuitesError::UnsafeArchivePath { .. }),
            "{error}"
        );

        #[cfg(unix)]
        {
            let real_dir = workspace.path().join("real");
            let alias_dir = workspace.path().join("alias");
            std::fs::create_dir_all(&real_dir).unwrap();
            std::os::unix::fs::symlink(&real_dir, &alias_dir).unwrap();
            let mut aliased = base_options(suites_root, real_dir.join("pack"));
            aliased.archive = Some(alias_dir.join("pack/manifest.json"));
            let error = package_suites(&aliased).unwrap_err();
            assert!(
                matches!(error, PackageSuitesError::UnsafeArchivePath { .. }),
                "{error}"
            );
        }
    }

    #[test]
    fn single_suite_directory_works_identically_to_multi_suite_root() {
        let workspace = tempfile::tempdir().unwrap();
        let single_dir = workspace.path().join("single-suite");
        write_suite(
            &single_dir,
            "single-suite",
            "single-def",
            &[("val_only", "validation"), ("held_only", "held_out")],
            inline_skill_and_target_fixture(),
        );

        let options = base_options(single_dir, workspace.path().join("out"));
        let report = package_suites(&options).unwrap();
        assert_eq!(report.suites.len(), 1);
        assert_eq!(report.suites[0].id, "single-suite");
        assert_eq!(report.total_cases, 1);
        assert!(options
            .out_dir
            .join("cases/single_suite/val_only.json")
            .is_file());
    }

    #[test]
    fn refuses_non_empty_out_dir_without_force_and_replaces_with_force() {
        let workspace = tempfile::tempdir().unwrap();
        let suites_root = workspace.path().join("suites");
        write_suite(
            &suites_root.join("desk"),
            "desk",
            "desk",
            &[("val_a", "validation")],
            json!([]),
        );
        let out_dir = workspace.path().join("out");
        std::fs::create_dir_all(&out_dir).unwrap();
        std::fs::write(out_dir.join("stale.txt"), "stale").unwrap();

        let mut options = base_options(suites_root, out_dir.clone());
        let error = package_suites(&options).unwrap_err();
        assert!(
            matches!(error, PackageSuitesError::OutputNotEmpty(_)),
            "{error}"
        );
        assert!(out_dir.join("stale.txt").is_file());

        options.force = true;
        let report = package_suites(&options).unwrap();
        assert_eq!(report.total_cases, 1);
        assert!(!out_dir.join("stale.txt").exists());
        assert!(out_dir.join(MANIFEST).is_file());
    }

    #[nuclei::test]
    async fn packaged_pack_installs_cleanly_through_pack_install_loader_into_signed_home() {
        let workspace = tempfile::tempdir().unwrap();
        let suites_root = workspace.path().join("suites");
        let out_dir = workspace.path().join("bench_pack");
        let archive_path = workspace.path().join("bench_pack.pack");
        write_suite(
            &suites_root.join("agent-config"),
            "agent-config",
            "agent-config",
            &[
                ("train_case", "train"),
                ("val_case", "validation"),
                ("held_case", "held_out"),
            ],
            inline_skill_and_target_fixture(),
        );

        let mut options = base_options(suites_root, out_dir);
        options.pack_name = "bench_install_test".to_owned();
        options.archive = Some(archive_path.clone());
        let report = package_suites(&options).unwrap();
        assert_eq!(report.total_cases, 1);

        let archive_bytes = std::fs::read(&archive_path).unwrap();
        let archive = PackArchive::from_bytes(&archive_bytes).unwrap();

        let (db, _user, access) = gents_documents::test_support::SignedHome::start(
            "package-suites-install",
            gents_observe::lifecycle_hooks::composition(),
        )
        .await
        .into_parts();
        let owner = db.node_identity.did().to_owned();

        let bound = load_pack_install_config(
            &access,
            archive.manifest(),
            &PackInstallOptions {
                node_did: owner.clone(),
            },
            &|path| Ok(archive.asset(path)?.to_vec()),
            &|_| None,
            InstalledVia::Operator,
        )
        .await
        .unwrap();
        let config = bound
            .bind_inference(archive.manifest(), &BTreeMap::new())
            .unwrap();
        let mut identity =
            PackIdentity::new(archive.manifest(), archive.digest().to_owned(), Vec::new());
        identity.installation_doc_id = bound.installation_doc_id;
        identity.agent_bindings = bound.agent_bindings;

        let installed_report = install_pack_documents(
            &access,
            &owner,
            &identity,
            &config,
            DriftPolicy::Overwrite,
            &gents_inference::resolved::ProviderProfilePolicy,
        )
        .await
        .unwrap();
        assert_eq!(installed_report.created.len(), 1);

        let stored: EvalDefinition = access
            .transact_readonly("package_suites.verify_installed", |txn| {
                let owner = owner.clone();
                Box::pin(async move {
                    read_desired_state_typed_in_txn(
                        txn,
                        Collection::EvalDefinition,
                        &owner,
                        "agent-config",
                    )
                    .await
                })
            })
            .await
            .unwrap()
            .expect("packaged EvalDefinition must exist in DefraDB");

        assert_eq!(stored.definition_id, "agent-config");
        assert_eq!(stored.cases.len(), 1);
        assert_eq!(stored.cases[0].case_id, "val-case");
        assert_eq!(stored.cases[0].split, EvalSplit::Validation);
        assert!(stored.tags.contains(&"suite:agent-config".to_owned()));
        assert!(stored.tags.contains(&"val28".to_owned()));
        assert_eq!(stored.subject.subject_fixtures.len(), 1);
        assert_eq!(stored.subject.subject_fixtures[0].name, "bench_skill");

        let subject_files =
            build_subject_for_definition(&stored, SubjectCommandExecution::Off).unwrap();
        validate_subject_files(&subject_files).unwrap();
        let subject_config: Value = serde_json::from_slice(&subject_files[CONFIG]).unwrap();
        let targets = subject_config["agent_targets"].as_array().unwrap();
        assert!(
            targets
                .iter()
                .any(|target| target["target_id"] == "bench-target"
                    && target["agent_did"] == "gents:agent-slot:engineer"),
            "{subject_config}"
        );
    }
}
