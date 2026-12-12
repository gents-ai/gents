//! The plugin build of a source workspace. Each build works in the private
//! attempt directory of its own scratch lease. Before the compiler runs, the
//! pack's files are laid out from the snapshot and held in memory with the
//! plugin declaration they make; afterwards only the declared artifact is read
//! back, through the directory handle held since the layout. The pack is
//! written from those held bytes, sealed into the key's `sealed/` directory
//! under the digest of its bytes, and only that sealed copy is checked, tested
//! and attested: a process the compiler left behind can still write the
//! attempt directory, and nothing else it writes there is read (TLA+
//! `SourceWorkspaceInstall`, `SealBeforeTest`).

use std::collections::BTreeMap;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

use futures::future::BoxFuture;
use gents_documents::source_workspace::{
    role_of, Budget, PluginCase, Role, SourceKind, SourceSpec, SourceWorkspaceError, TreeCheck,
};
use gents_fs_runner::beneath::{Access, BeneathError, Intent, RootDir};
use gents_store::local::scratch::{
    ScratchClass, ScratchError, ScratchLease, ScratchPart, ScratchRoot,
};
use serde::{Deserialize, Serialize};

use super::decision::{
    build_verdict, case_summary, cases_required, checks_ok, CaseOutcome, CheckResult, Verdict,
};
use super::snapshot::SourceSnapshot;
use crate::pack::archive::{PackArchive, MAX_PACK_BYTES};
use crate::pack::authoring::source::{self as plugin_source, PluginLayout};
use crate::pack::{PackManifest, PackPlugin};
use crate::plugin::js_compile::{self, JsLanguage};

#[derive(Debug, thiserror::Error)]
pub enum SourceBuildError {
    #[error(transparent)]
    Workspace(#[from] SourceWorkspaceError),
    #[error(transparent)]
    Scratch(#[from] ScratchError),
    #[error(transparent)]
    Beneath(#[from] BeneathError),
    #[error("source workspace {doc_id} does not exist")]
    WorkspaceMissing { doc_id: String },
    #[error("the workspace's files are refused together: {check:?}")]
    Tree { check: TreeCheck },
    #[error("the workspace's files are over a budget: {budget:?}")]
    Budget { budget: Budget },
    #[error("file {path:?} was created by an actor who can no longer change this workspace")]
    UntrustedWriter { path: String },
    #[error(
        "the workspace has no source digest: its spec is not canonical or a file holds no bytes"
    )]
    NoDigest,
    #[error("a {found} workspace is not built as a {expected}")]
    Kind {
        expected: SourceKind,
        found: SourceKind,
    },
    #[error("spec is not a {kind} spec")]
    Spec {
        kind: SourceKind,
        #[source]
        source: serde_json::Error,
    },
    #[error("gents cannot build {language:?} plugins")]
    Language { language: String },
    #[error("the workspace has no entry file {path:?}")]
    EntryMissing { path: String },
    #[error("files {path:?} and {other:?} are both laid out at {destination:?} for the compiler")]
    Destination {
        path: String,
        other: String,
        destination: String,
    },
    #[error("{path} is over the {limit} byte limit")]
    TooLarge { path: PathBuf, limit: u64 },
    #[error("the laid-out pack is not the one-plugin pack of {plugin:?}")]
    Declaration { plugin: String },
    #[error("file {path:?} holds neither text nor a blob of bytes")]
    FileContent { path: String },
    #[error("the workspace has no case {name:?}")]
    CaseMissing { name: String },
    #[error("laying the workspace out for its compiler")]
    Materialize(#[source] anyhow::Error),
    #[error("packing the compiled plugin")]
    Pack(#[source] anyhow::Error),
    #[error("the sealed archive is not the archive that was packed")]
    SealChanged,
    #[error("sealing the build at {}", path.display())]
    Seal {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("a step of the build stopped: {0}")]
    Join(String),
    #[error("the sealed module could not be inspected")]
    Inspect {
        #[source]
        source: super::lens::InspectError,
    },
}

/// What a compiler that did not produce the plugin reported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompileFailure {
    pub diagnostics: String,
}

/// Compiles the one-plugin pack directory of an attempt. `root` is the
/// attempt directory, the only place the compiler may write.
pub trait SourceCompiler: Send + Sync {
    fn compile<'a>(
        &'a self,
        root: &'a Path,
        pack_dir: &'a Path,
    ) -> BoxFuture<'a, Result<(), CompileFailure>>;
}

/// The plugin a case runs: the artifact as the sealed archive holds it, and
/// the declaration the runtime laid out from the snapshot, whose authority is
/// the ceiling the case runs under.
#[derive(Debug, Clone, Copy)]
pub struct SealedPlugin<'a> {
    pub coordinate: &'a str,
    pub plugin: &'a PackPlugin,
    pub artifact: &'a [u8],
}

/// One case file of the snapshot, by the name of `tests/NAME.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceCase {
    pub name: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CaseResult {
    pub name: String,
    pub outcome: CaseOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<serde_json::Value>,
}

/// Runs one case against a sealed plugin through the production executor.
pub trait SourceCaseRunner: Send + Sync {
    fn run<'a>(
        &'a self,
        plugin: SealedPlugin<'a>,
        case: &'a SourceCase,
    ) -> BoxFuture<'a, CaseResult>;
}

pub struct PluginBuildRequest<'a> {
    pub scratch: &'a ScratchRoot,
    pub home: &'a Path,
    pub snapshot: &'a SourceSnapshot,
    pub holder: &'a str,
    pub schemas: &'a BTreeMap<String, String>,
    pub single_case: Option<&'a str>,
    pub compiler: &'a dyn SourceCompiler,
    pub runner: &'a dyn SourceCaseRunner,
}

/// What one build produced. The digests and the sealed path are present
/// exactly when the target compiled. `archive_digest` is the digest of the
/// sealed bytes; `artifact_digest` the digest the target's owner publishes
/// them under; `generation` is the scratch generation of the attempt, the
/// sequence the build's receipt is ordered by. Only a plugin has a version.
#[derive(Debug, Clone, PartialEq)]
pub struct SourceBuild {
    pub source_digest: String,
    pub verdict: Verdict,
    pub version: Option<String>,
    pub generation: u64,
    pub archive_digest: Option<String>,
    pub artifact_digest: Option<String>,
    pub artifact_bytes: Option<u64>,
    pub sealed_path: Option<PathBuf>,
    pub checks: Vec<CheckResult>,
    pub cases: Vec<CaseResult>,
    pub diagnostics: Option<String>,
}

/// A sealed archive read back and verified: its bytes hash to
/// `archive_digest`, it is the one-plugin pack of the coordinate, and
/// `artifact_digest` is the digest an install of it publishes for the plugin.
/// `pack_digest` is the pack's own digest over its entries, which the pack
/// store keys it by.
#[derive(Debug)]
pub struct SealedArchive {
    pub archive: PackArchive,
    pub bytes: Vec<u8>,
    pub archive_digest: String,
    pub pack_digest: String,
    pub artifact_digest: String,
    pub path: PathBuf,
}

pub(super) fn bytes_digest(bytes: &[u8]) -> String {
    format!("sha256:{}", crate::plugin::store::content_digest_hex(bytes))
}

/// The name of the sealed object `archive_digest` names, by the extension
/// of its target.
pub(super) fn sealed_name(archive_digest: &str, extension: &str) -> String {
    format!(
        "{}.{extension}",
        archive_digest
            .strip_prefix("sha256:")
            .unwrap_or(archive_digest)
    )
}

/// The bytes sealed as `name` under the lease's key, read through the held
/// `sealed/` directory within `limit` and hashed: nothing sealed there, a
/// file over the bound and one whose bytes hash to anything but
/// `archive_digest` are all `None`.
pub(super) fn open_sealed_bytes(
    lease: &ScratchLease,
    name: &str,
    limit: u64,
    archive_digest: &str,
) -> Result<Option<(Vec<u8>, PathBuf)>, SourceBuildError> {
    let path = lease.sealed().path().join(name);
    let file = match lease
        .sealed()
        .clone()
        .without_links()
        .existing(name)
        .and_then(|located| located.open(Access::Read))
    {
        Ok(file) => file,
        Err(error) if error.is_not_found() => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let Some(bytes) = read_within(file, limit, &path)? else {
        return Ok(None);
    };
    Ok((bytes_digest(&bytes) == archive_digest).then_some((bytes, path)))
}

/// The whole of a file opened through a held handle, or nothing when it is
/// longer than `limit`: no more than `limit` and one bytes are ever read.
pub(super) fn read_within(
    file: std::fs::File,
    limit: u64,
    path: &Path,
) -> Result<Option<Vec<u8>>, SourceBuildError> {
    let io = |source| SourceBuildError::Seal {
        path: path.to_owned(),
        source,
    };
    if file.metadata().map_err(io)?.len() > limit {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes).map_err(io)?;
    Ok((bytes.len() as u64 <= limit).then_some(bytes))
}

/// The sealed archive `archive_digest` names under the lease's key, read
/// through the held `sealed/` directory within the compressed pack bound and
/// hashed before it is parsed. Nothing sealed under that name is `None`; so
/// is a file over the bound, one whose bytes hash to anything else, one that
/// is no archive, and one that is not the one-plugin pack of `coordinate`.
pub fn open_sealed(
    lease: &ScratchLease,
    coordinate: &str,
    archive_digest: &str,
) -> Result<Option<SealedArchive>, SourceBuildError> {
    let Some((bytes, path)) = open_sealed_bytes(
        lease,
        &sealed_name(archive_digest, "pack"),
        MAX_PACK_BYTES as u64,
        archive_digest,
    )?
    else {
        return Ok(None);
    };
    let Ok(archive) = PackArchive::from_bytes(&bytes) else {
        return Ok(None);
    };
    if archive.manifest().metadata.plugins.len() != 1 {
        return Ok(None);
    }
    let Some(artifact_digest) = crate::pack::plugin_lifecycle::published_digests(&archive)
        .ok()
        .and_then(|digests| digests.get(coordinate).cloned())
    else {
        return Ok(None);
    };
    Ok(Some(SealedArchive {
        archive_digest: archive_digest.to_owned(),
        pack_digest: archive.digest().to_owned(),
        artifact_digest,
        path,
        archive,
        bytes,
    }))
}

/// Writes `bytes` into the lease's `sealed/` as `name`, durably.
pub(super) fn seal(lease: &ScratchLease, name: &str, bytes: &[u8]) -> Result<(), SourceBuildError> {
    let sealed = lease.sealed();
    let path = sealed.path().join(name);
    let io = |source| SourceBuildError::Seal {
        path: path.clone(),
        source,
    };
    sealed
        .locate_relative(Path::new(name), Intent::Create)?
        .replace_with(|file| {
            file.write_all(bytes).map_err(io)?;
            file.sync_all().map_err(io)
        })?;
    let held = sealed.existing("")?.open_dir()?;
    held.try_clone()
        .and_then(|held| std::fs::File::from(held).sync_all())
        .map_err(io)
}

pub(super) struct Layout {
    pub(super) plugin: PluginLayout,
    cases: Vec<SourceCase>,
}

pub(super) fn case_name(path: &str) -> String {
    let leaf = path.strip_prefix("tests/").unwrap_or(path);
    leaf.strip_suffix(".json").unwrap_or(leaf).to_owned()
}

pub(super) fn layout(snapshot: &SourceSnapshot) -> Result<Layout, SourceBuildError> {
    let header = &snapshot.tree.header;
    let spec = match SourceSpec::decode(header.kind, &header.spec).map_err(|source| {
        SourceBuildError::Spec {
            kind: header.kind,
            source,
        }
    })? {
        SourceSpec::Plugin(spec) => spec,
        other => {
            return Err(SourceBuildError::Kind {
                expected: SourceKind::Plugin,
                found: other.kind(),
            })
        }
    };
    let language = spec.language.trim().to_ascii_lowercase();
    let main = crate::pack::authoring::plugin_entry(&language)
        .and_then(|entry| entry.strip_prefix("source/"))
        .ok_or_else(|| SourceBuildError::Language {
            language: spec.language.clone(),
        })?;
    let entry = spec.entry.clone().unwrap_or_else(|| format!("src/{main}"));
    let mut source = None;
    let mut modules = Vec::new();
    let mut cases = Vec::new();
    let mut destinations: BTreeMap<&str, &str> = BTreeMap::new();
    let mut case_destinations: BTreeMap<String, &str> = BTreeMap::new();
    for file in &snapshot.tree.files {
        let path = file.document.path.as_str();
        let content = || SourceBuildError::FileContent {
            path: path.to_owned(),
        };
        let destination = match role_of(path) {
            Role::Case => {
                let leaf = path.strip_prefix("tests/").unwrap_or(path);
                if leaf.contains('/') {
                    return Err(SourceBuildError::Destination {
                        path: path.to_owned(),
                        other: path.to_owned(),
                        destination: format!("tests/{leaf}"),
                    });
                }
                let name = case_name(path);
                if let Some(other) = case_destinations.insert(name.clone(), path) {
                    return Err(SourceBuildError::Destination {
                        path: path.to_owned(),
                        other: other.to_owned(),
                        destination: format!("tests/{name}.json"),
                    });
                }
                cases.push(SourceCase {
                    name,
                    text: file.document.text.clone().ok_or_else(content)?,
                });
                continue;
            }
            Role::Source | Role::Asset if path == entry => {
                source = Some(file.document.text.clone().ok_or_else(content)?);
                main
            }
            Role::Source | Role::Asset => {
                let destination = path.strip_prefix("src/").unwrap_or(path);
                modules.push((
                    PathBuf::from(destination),
                    file.document.bytes().ok_or_else(content)?,
                ));
                destination
            }
        };
        if let Some(other) = destinations.insert(destination, path) {
            return Err(SourceBuildError::Destination {
                path: path.to_owned(),
                other: other.to_owned(),
                destination: format!("source/{destination}"),
            });
        }
    }
    cases.sort_by(|left, right| left.name.cmp(&right.name));
    let case_pairs = cases
        .iter()
        .map(|case| (case.name.clone(), case.text.clone()))
        .collect();
    let plugin = PluginLayout {
        plugin_id: header.workspace_id.clone(),
        description: spec.description.clone(),
        language,
        entry_source: source.ok_or(SourceBuildError::EntryMissing { path: entry })?,
        input_schema: spec.input_schema.clone(),
        data: spec.data.clone(),
        modules,
        cases: case_pairs,
    };
    Ok(Layout { plugin, cases })
}

/// The pack as the runtime laid it out before the compiler ran: every file
/// the manifest declares but the artifact, the plugin it declares, and the
/// pack directory held by handle, the only place the artifact is read from.
struct Trusted {
    pack_root: RootDir,
    files: BTreeMap<String, Vec<u8>>,
    plugin: PackPlugin,
}

/// Lays the snapshot out in the attempt's `src/` and holds what it laid out.
/// The compiler has not run, so every byte read here is the runtime's own.
fn materialize(
    src: &RootDir,
    layout: &Layout,
    version: &str,
    schemas: &BTreeMap<String, String>,
) -> Result<Trusted, SourceBuildError> {
    let id = &layout.plugin.plugin_id;
    plugin_source::materialize_plugin_layout(
        &src.path().join(id),
        &layout.plugin,
        version,
        schemas,
    )
    .map_err(SourceBuildError::Materialize)?;
    let pack_root = src.subdir(id)?.without_links();
    let manifest_bytes = pack_root.read("manifest.json")?;
    let manifest =
        PackManifest::from_slice(&manifest_bytes).map_err(SourceBuildError::Materialize)?;
    let declared = || SourceBuildError::Declaration { plugin: id.clone() };
    let [plugin] = manifest.metadata.plugins.as_slice() else {
        return Err(declared());
    };
    if plugin.name != *id
        || plugin.artifact != format!("{}{id}.afb", crate::pack::PLUGIN_ARTIFACT_PREFIX)
    {
        return Err(declared());
    }
    let mut files = BTreeMap::new();
    for path in crate::pack::declared_paths(&manifest) {
        if path != plugin.artifact {
            let bytes = pack_root.read(&path)?;
            files.insert(path, bytes);
        }
    }
    Ok(Trusted {
        pack_root,
        files,
        plugin: plugin.clone(),
    })
}

/// Reads the compiled artifact through the held pack directory, writes the
/// pack from the held files and that artifact alone, seals the written bytes
/// and reads the sealed copy back. A pack whose plugin is not the declaration
/// laid out is not this build's.
fn pack_and_seal(
    lease: &ScratchLease,
    trusted: &Trusted,
    coordinate: &str,
) -> Result<SealedArchive, SourceBuildError> {
    let artifact_path = trusted.pack_root.path().join(&trusted.plugin.artifact);
    let artifact = trusted
        .pack_root
        .existing(&trusted.plugin.artifact)
        .and_then(|located| located.open(Access::Read))?;
    let artifact = read_within(artifact, MAX_PACK_BYTES as u64, &artifact_path)?.ok_or(
        SourceBuildError::TooLarge {
            path: artifact_path,
            limit: MAX_PACK_BYTES as u64,
        },
    )?;
    let mut files = trusted.files.clone();
    files.insert(trusted.plugin.artifact.clone(), artifact);
    let mut packed = Vec::new();
    crate::pack::archive::write_built_pack_files(
        &files,
        &mut packed,
        &crate::pack::core_packs::runtime_release(),
    )
    .map_err(SourceBuildError::Pack)?;
    let archive_digest = bytes_digest(&packed);
    seal(lease, &sealed_name(&archive_digest, "pack"), &packed)?;
    open_sealed(lease, coordinate, &archive_digest)?
        .filter(|sealed| {
            sealed
                .archive
                .plugin(&trusted.plugin.name)
                .is_ok_and(|plugin| *plugin == trusted.plugin)
        })
        .ok_or(SourceBuildError::SealChanged)
}

fn data_grant_check(layout: &Layout) -> CheckResult {
    let parsed_cases: Vec<PluginCase> = layout
        .cases
        .iter()
        .filter_map(|case| {
            let mut parsed: PluginCase = serde_json::from_str(&case.text).ok()?;
            parsed.name = Some(case.name.clone());
            Some(parsed)
        })
        .collect();
    let missing = plugin_source::missing_data_grant_warning(
        &layout.plugin.plugin_id,
        layout.plugin.data.as_ref(),
        &parsed_cases,
    )
    .is_some();
    CheckResult {
        name: "data_declared".to_owned(),
        advisory: true,
        passed: !missing,
        detail: missing.then(|| {
            "spec.data is not set, but a case expects writes or data_calls: without spec.data ({collections, ops: [query|insert|update|delete]}) the host ignores writes and refuses data_calls".to_owned()
        }),
    }
}

fn admission_check(home: &Path, sealed: &SealedArchive) -> CheckResult {
    let (passed, detail) =
        match crate::pack::plugin_lifecycle::admission_blockers(home, &sealed.archive) {
            Ok(blockers) if blockers.is_empty() => (true, None),
            Ok(blockers) => (false, Some(serde_json::Value::Array(blockers).to_string())),
            Err(error) => (false, Some(format!("{error:#}"))),
        };
    CheckResult {
        name: "artifact_admitted".to_owned(),
        advisory: false,
        passed,
        detail,
    }
}

pub(super) async fn off_runtime<T>(
    step: impl FnOnce() -> Result<T, SourceBuildError> + Send + 'static,
) -> Result<T, SourceBuildError>
where
    T: Send + 'static,
{
    nuclei::task::spawn_blocking(step)
        .join()
        .await
        .map_err(|error| SourceBuildError::Join(error.to_string()))?
}

/// Compiles a JS/TS plugin purely in memory (no disk writes, no subprocess),
/// builds its one-plugin pack files in memory, seals the archive, and reads
/// the sealed copy back.
fn compile_and_seal_script_plugin(
    lease: &ScratchLease,
    layout: &Layout,
    version: &str,
    schemas: &BTreeMap<String, String>,
    language: JsLanguage,
) -> Result<Result<(PackPlugin, SealedArchive), CompileFailure>, SourceBuildError> {
    layout
        .plugin
        .validate()
        .map_err(SourceBuildError::Materialize)?;
    let id = &layout.plugin.plugin_id;
    let coordinate = layout.plugin.coordinate();
    let mut plugin = plugin_source::manifest_entry(&layout.plugin);
    let instructions = format!("plugins/{id}/TOOL.md");
    plugin.instructions = Some(instructions.clone());
    plugin.validate().map_err(SourceBuildError::Materialize)?;

    let entry = crate::pack::authoring::plugin_entry(&layout.plugin.language).ok_or_else(|| {
        SourceBuildError::Language {
            language: layout.plugin.language.clone(),
        }
    })?;
    let mut sources = BTreeMap::new();
    sources.insert(
        entry.to_owned(),
        layout.plugin.entry_source.as_bytes().to_vec(),
    );
    for (relative, bytes) in &layout.plugin.modules {
        let key = format!("source/{}", relative.to_string_lossy().replace('\\', "/"));
        sources.insert(key, bytes.clone());
    }
    let afb_manifest = afterburner_afb::manifest::Manifest {
        format: afterburner_afb::manifest::Format {
            version: afterburner_afb::reader_format_version(),
            min_reader: None,
        },
        package: afterburner_afb::manifest::Package {
            name: id.clone(),
            namespace: gents_documents::source_workspace::PLUGIN_SOURCE_NAMESPACE.to_owned(),
            version: version.to_owned(),
            language: layout.plugin.language.clone(),
            entry: entry.to_owned(),
            description: Some(plugin.description.clone()),
            homepage: None,
            license: None,
            keywords: vec![],
        },
        runtime: afterburner_afb::manifest::Runtime {
            min: afterburner_core::VERSION.to_owned(),
            target: None,
        },
        dependencies: Default::default(),
        npm: Default::default(),
        pip: Default::default(),
        gem: Default::default(),
        signature: None,
        metadata: Default::default(),
        extra: Default::default(),
    };
    let artifact = match js_compile::compile_embedded_js(
        &coordinate,
        &afb_manifest,
        &afterburner_core::Manifold::sealed(),
        &sources,
        language,
    ) {
        Ok(bytes) => bytes,
        Err(error) => {
            return Ok(Err(CompileFailure {
                diagnostics: error.to_string(),
            }));
        }
    };
    if artifact.len() as u64 > MAX_PACK_BYTES as u64 {
        return Err(SourceBuildError::TooLarge {
            path: PathBuf::from(&plugin.artifact),
            limit: MAX_PACK_BYTES as u64,
        });
    }

    let mut files = BTreeMap::new();
    let readme = plugin_source::tool_markdown_body(&plugin);
    files.insert("README.md".to_owned(), readme.as_bytes().to_vec());
    files.insert(instructions.clone(), readme.into_bytes());
    let mut assets = vec![
        "README.md".to_owned(),
        instructions,
        plugin.artifact.clone(),
    ];
    for (index, (collection, sdl)) in schemas.iter().enumerate() {
        let path = format!(
            "schemas/{:02}_{}.graphql",
            index + 1,
            crate::pack::authoring::names::to_snake_case(collection)
        );
        files.insert(path.clone(), sdl.as_bytes().to_vec());
        assets.push(path);
    }
    assets.sort();
    let manifest_json = serde_json::json!({
        "manifest_version": 1,
        "name": id,
        "version": version,
        "description": plugin.description,
        "authors": [format!("{} contributors", gents_documents::source_workspace::PLUGIN_SOURCE_NAMESPACE)],
        "tags": [],
        "namespace": gents_documents::source_workspace::PLUGIN_SOURCE_NAMESPACE,
        "dependencies": [],
        "plugins": [serde_json::to_value(&plugin).map_err(|error| SourceBuildError::Materialize(error.into()))?],
        "assets": assets,
    });
    let manifest_bytes = (serde_json::to_string_pretty(&manifest_json)
        .map_err(|error| SourceBuildError::Materialize(error.into()))?
        + "\n")
        .into_bytes();
    let parsed =
        PackManifest::from_slice(&manifest_bytes).map_err(SourceBuildError::Materialize)?;
    let [declared] = parsed.metadata.plugins.as_slice() else {
        return Err(SourceBuildError::Declaration { plugin: id.clone() });
    };
    if declared.name != *id
        || declared.artifact != format!("{}{id}.afb", crate::pack::PLUGIN_ARTIFACT_PREFIX)
    {
        return Err(SourceBuildError::Declaration { plugin: id.clone() });
    }
    files.insert("manifest.json".to_owned(), manifest_bytes);
    files.insert(plugin.artifact.clone(), artifact);

    let mut packed = Vec::new();
    crate::pack::archive::write_built_pack_files(
        &files,
        &mut packed,
        &crate::pack::core_packs::runtime_release(),
    )
    .map_err(SourceBuildError::Pack)?;
    let archive_digest = bytes_digest(&packed);
    seal(lease, &sealed_name(&archive_digest, "pack"), &packed)?;
    let sealed = open_sealed(lease, &coordinate, &archive_digest)?
        .filter(|sealed| {
            sealed
                .archive
                .plugin(&plugin.name)
                .is_ok_and(|found| *found == plugin)
        })
        .ok_or(SourceBuildError::SealChanged)?;
    Ok(Ok((plugin, sealed)))
}

/// Builds the plugin workspace `request.snapshot` read. The source digest is
/// the snapshot's and is never computed again; a failed compile, check or
/// case is a verdict, not an error.
pub async fn build_plugin_workspace(
    request: PluginBuildRequest<'_>,
) -> Result<SourceBuild, SourceBuildError> {
    let snapshot = request.snapshot;
    let layout = std::sync::Arc::new(layout(snapshot)?);
    let coordinate = layout.plugin.coordinate();
    let scratch = request.scratch.clone();
    let key = snapshot.workspace_doc_id.clone();
    let holder = request.holder.to_owned();
    let home = request.home.to_owned();
    let lease = acquire(scratch, key, holder).await?;
    let required = cases_required(snapshot.tree.header.kind);

    let (version, compiled) = if let Some(js_language) = JsLanguage::parse(&layout.plugin.language)
    {
        let (lease, layout, schemas, home) = (
            lease.clone(),
            layout.clone(),
            request.schemas.clone(),
            home.clone(),
        );
        off_runtime(move || {
            let installed = crate::pack::read_home_install(&home, &layout.plugin.coordinate())
                .map_err(SourceBuildError::Materialize)?;
            let version = plugin_source::next_version(
                installed.as_ref().map(|record| record.version.as_str()),
            );
            let sealed =
                compile_and_seal_script_plugin(&lease, &layout, &version, &schemas, js_language)?;
            Ok((version, sealed))
        })
        .await?
    } else {
        let src = lease.dir(ScratchPart::Src).clone();
        let pack_dir = src.path().join(&layout.plugin.plugin_id);
        let attempt = src.path().parent().unwrap_or(src.path()).to_owned();
        let (version, trusted) = {
            let (layout, schemas, home) = (layout.clone(), request.schemas.clone(), home.clone());
            off_runtime(move || {
                let installed = crate::pack::read_home_install(&home, &layout.plugin.coordinate())
                    .map_err(SourceBuildError::Materialize)?;
                let version = plugin_source::next_version(
                    installed.as_ref().map(|record| record.version.as_str()),
                );
                let trusted = materialize(&src, &layout, &version, &schemas)?;
                Ok((version, trusted))
            })
            .await?
        };
        let trusted = std::sync::Arc::new(trusted);
        let compiled = match request.compiler.compile(&attempt, &pack_dir).await {
            Err(failure) => Err(failure),
            Ok(()) => {
                let plugin = trusted.plugin.clone();
                let (lease, trusted, coordinate) =
                    (lease.clone(), trusted.clone(), coordinate.clone());
                let sealed =
                    off_runtime(move || pack_and_seal(&lease, &trusted, &coordinate)).await?;
                Ok((plugin, sealed))
            }
        };
        (version, compiled)
    };

    let mut build = SourceBuild {
        source_digest: snapshot.source_digest.clone(),
        verdict: Verdict::CompileFailed,
        version: Some(version),
        generation: lease.generation(),
        archive_digest: None,
        artifact_digest: None,
        artifact_bytes: None,
        sealed_path: None,
        checks: Vec::new(),
        cases: Vec::new(),
        diagnostics: None,
    };
    match compiled {
        Err(failure) => {
            build.diagnostics = Some(failure.diagnostics);
            build.verdict = build_verdict(false, true, required, case_summary(&[], false));
        }
        Ok((plugin, sealed)) => {
            let sealed = std::sync::Arc::new(sealed);
            let admission = {
                let (home, sealed) = (home.clone(), sealed.clone());
                off_runtime(move || Ok(admission_check(&home, &sealed))).await?
            };
            build.checks = vec![admission, data_grant_check(&layout)];
            let single = request.single_case;
            let selected = select_cases(&layout.cases, single)?;
            let artifact = sealed
                .archive
                .plugin_artifact(&layout.plugin.plugin_id)
                .map_err(SourceBuildError::Pack)?;
            if checks_ok(&build.checks) {
                for case in selected {
                    build.cases.push(
                        request
                            .runner
                            .run(
                                SealedPlugin {
                                    coordinate: &coordinate,
                                    plugin: &plugin,
                                    artifact,
                                },
                                case,
                            )
                            .await,
                    );
                }
            }
            let outcomes: Vec<CaseOutcome> = build.cases.iter().map(|case| case.outcome).collect();
            build.verdict = build_verdict(
                true,
                checks_ok(&build.checks),
                required,
                case_summary(&outcomes, single.is_some()),
            );
            build.artifact_bytes = Some(artifact.len() as u64);
            build.archive_digest = Some(sealed.archive_digest.clone());
            build.artifact_digest = Some(sealed.artifact_digest.clone());
            build.sealed_path = Some(sealed.path.clone());
        }
    }
    release(lease).await?;
    Ok(build)
}

/// A new attempt of the workspace `key`, held under `holder`.
pub(super) async fn acquire(
    scratch: ScratchRoot,
    key: String,
    holder: String,
) -> Result<std::sync::Arc<ScratchLease>, SourceBuildError> {
    Ok(std::sync::Arc::new(
        off_runtime(move || Ok(scratch.acquire(ScratchClass::Source, &key, &holder)?)).await?,
    ))
}

pub(super) async fn release(lease: std::sync::Arc<ScratchLease>) -> Result<(), SourceBuildError> {
    if let Ok(lease) = std::sync::Arc::try_unwrap(lease) {
        lease.release_async().await?;
    }
    Ok(())
}

/// The cases a build runs: every case, or the one `single` names.
pub(super) fn select_cases<'c>(
    cases: &'c [SourceCase],
    single: Option<&str>,
) -> Result<Vec<&'c SourceCase>, SourceBuildError> {
    let selected: Vec<&SourceCase> = cases
        .iter()
        .filter(|case| single.is_none_or(|name| case.name == name))
        .collect();
    match single {
        Some(name) if selected.is_empty() => Err(SourceBuildError::CaseMissing {
            name: name.to_owned(),
        }),
        _ => Ok(selected),
    }
}

/// The case files of a snapshot, by name. Every other file is the
/// target's.
pub(super) fn snapshot_cases(
    snapshot: &SourceSnapshot,
) -> Result<Vec<SourceCase>, SourceBuildError> {
    let mut cases = Vec::new();
    for file in &snapshot.tree.files {
        let path = file.document.path.as_str();
        if role_of(path) == Role::Case {
            cases.push(SourceCase {
                name: case_name(path),
                text: file
                    .document
                    .text
                    .clone()
                    .ok_or_else(|| SourceBuildError::FileContent {
                        path: path.to_owned(),
                    })?,
            });
        }
    }
    cases.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(cases)
}

/// The spec of a snapshot, refused unless it is of the kind built.
pub(super) fn snapshot_spec(
    snapshot: &SourceSnapshot,
    expected: SourceKind,
) -> Result<SourceSpec, SourceBuildError> {
    let header = &snapshot.tree.header;
    let spec =
        SourceSpec::decode(header.kind, &header.spec).map_err(|source| SourceBuildError::Spec {
            kind: header.kind,
            source,
        })?;
    if spec.kind() != expected {
        return Err(SourceBuildError::Kind {
            expected,
            found: spec.kind(),
        });
    }
    Ok(spec)
}
