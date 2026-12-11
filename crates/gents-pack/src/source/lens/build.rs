//! The lens build: the module is produced in process (a preset generated
//! from the spec's arguments, or the author's `.wat` or `.wasm` assembled),
//! sealed under the digest of its bytes, read back, and only that sealed copy
//! is inspected and run.

use std::path::PathBuf;
use std::sync::Arc;

use gents_documents::source_workspace::{LensMode, LensSpec, SourceKind, SourceSpec};
use gents_store::local::scratch::{ScratchLease, ScratchRoot};
use serde_json::{json, Value};

use super::cases::run_case;
use super::{abi_admitted, inspect, lens_checks, preset_module, Needs, Preset, PresetError};
use crate::source::build::{
    acquire, bytes_digest, off_runtime, open_sealed_bytes, release, seal, sealed_name,
    select_cases, snapshot_cases, snapshot_spec, SourceBuild, SourceBuildError,
};
use crate::source::decision::{
    build_verdict, case_summary, cases_required, checks_ok, CaseOutcome, Verdict,
};
use crate::source::snapshot::SourceSnapshot;

/// The largest module a lens build seals.
pub const MAX_LENS_MODULE_BYTES: u64 = 8 << 20;

const EXTENSION: &str = "wasm";

pub struct LensBuildRequest<'a> {
    pub scratch: &'a ScratchRoot,
    pub snapshot: &'a SourceSnapshot,
    pub holder: &'a str,
    pub single_case: Option<&'a str>,
}

/// A sealed lens module read back and verified: its bytes hash to
/// `archive_digest`, and `artifact_digest` is the lens's ID, the digest of
/// those bytes with the arguments it runs with.
#[derive(Debug, Clone)]
pub struct SealedLens {
    pub bytes: Vec<u8>,
    pub archive_digest: String,
    pub artifact_digest: String,
    pub path: PathBuf,
}

/// The lens ID of a module and its arguments, which a view's `spec.lens.cid`
/// and a migration's preview pin.
pub fn lens_cid(archive_digest: &str, arguments: Option<&Value>) -> String {
    bytes_digest(json!([archive_digest, arguments]).to_string().as_bytes())
}

/// The modules DefraDB runs for the lens: the sealed bytes, forward, with
/// the spec's arguments.
pub fn lens_modules(bytes: &[u8], arguments: Option<&Value>) -> Vec<lens::LensModule> {
    let module = lens::LensModule::from_bytes(bytes.to_vec());
    vec![match arguments {
        Some(arguments) => module.with_arguments(arguments.clone()),
        None => module,
    }]
}

/// The sealed module `archive_digest` names under the lease's key. Nothing
/// sealed under that name, or bytes that hash to anything else, is `None`.
pub fn open_sealed_lens(
    lease: &ScratchLease,
    archive_digest: &str,
    arguments: Option<&Value>,
) -> Result<Option<SealedLens>, SourceBuildError> {
    Ok(open_sealed_bytes(
        lease,
        &sealed_name(archive_digest, EXTENSION),
        MAX_LENS_MODULE_BYTES,
        archive_digest,
    )?
    .map(|(bytes, path)| SealedLens {
        bytes,
        archive_digest: archive_digest.to_owned(),
        artifact_digest: lens_cid(archive_digest, arguments),
        path,
    }))
}

/// The module the spec names, or why there is none: a compile failure.
fn module_of(spec: &LensSpec, snapshot: &SourceSnapshot) -> Result<Vec<u8>, String> {
    let bytes = match spec.mode {
        LensMode::Preset => {
            let name = spec.preset.as_deref().unwrap_or_default();
            let preset = Preset::named(name).ok_or_else(|| {
                PresetError::Unknown {
                    name: name.to_owned(),
                }
                .to_string()
            })?;
            preset_module(preset, spec.arguments.as_ref()).map_err(|error| error.to_string())?
        }
        LensMode::Module => {
            let entry = spec.entry.as_deref().unwrap_or("src/lens.wat");
            let file = snapshot
                .tree
                .files
                .iter()
                .find(|file| file.document.path == entry)
                .ok_or_else(|| format!("the workspace has no entry file {entry:?}"))?;
            let source = file
                .document
                .bytes()
                .ok_or_else(|| format!("{entry} holds neither text nor a blob"))?;
            wat::parse_bytes(&source)
                .map_err(|error| format!("{entry}: {error}"))?
                .into_owned()
        }
        LensMode::Rust => {
            return Err("this runtime does not compile Rust lenses: it ships no vendored lens_sdk toolchain. Use mode preset, or mode module with a .wat or .wasm entry".to_owned())
        }
    };
    if bytes.len() as u64 > MAX_LENS_MODULE_BYTES {
        return Err(format!(
            "the module is {} bytes; a lens module is at most {MAX_LENS_MODULE_BYTES}",
            bytes.len()
        ));
    }
    wasmparser::Validator::new()
        .validate_all(&bytes)
        .map_err(|error| format!("the module is not valid WebAssembly: {error}"))?;
    Ok(bytes)
}

/// Builds the lens workspace `request.snapshot` read. A module that does not
/// assemble, a refused check and a failed case are verdicts, not errors.
pub async fn build_lens_workspace(
    request: LensBuildRequest<'_>,
) -> Result<SourceBuild, SourceBuildError> {
    let snapshot = request.snapshot;
    let SourceSpec::Lens(spec) = snapshot_spec(snapshot, SourceKind::Lens)? else {
        unreachable!("snapshot_spec returns the kind it was asked for");
    };
    let cases = snapshot_cases(snapshot)?;
    let selected = select_cases(&cases, request.single_case)?;
    let lease = acquire(
        request.scratch.clone(),
        snapshot.workspace_doc_id.clone(),
        request.holder.to_owned(),
    )
    .await?;
    let mut build = SourceBuild {
        source_digest: snapshot.source_digest.clone(),
        verdict: Verdict::CompileFailed,
        version: None,
        generation: lease.generation(),
        archive_digest: None,
        artifact_digest: None,
        artifact_bytes: None,
        sealed_path: None,
        checks: Vec::new(),
        cases: Vec::new(),
        diagnostics: None,
    };
    let required = cases_required(SourceKind::Lens);
    let module = match module_of(&spec, snapshot) {
        Ok(module) => module,
        Err(diagnostics) => {
            build.diagnostics = Some(diagnostics);
            build.verdict = build_verdict(false, true, required, case_summary(&[], false));
            release(lease).await?;
            return Ok(build);
        }
    };
    let archive_digest = bytes_digest(&module);
    let sealed = {
        let (lease, digest, arguments) = (
            Arc::clone(&lease),
            archive_digest.clone(),
            spec.arguments.clone(),
        );
        off_runtime(move || {
            seal(&lease, &sealed_name(&digest, EXTENSION), &module)?;
            open_sealed_lens(&lease, &digest, arguments.as_ref())?
                .ok_or(SourceBuildError::SealChanged)
        })
        .await?
    };
    let preset = match spec.mode {
        LensMode::Preset => spec.preset.as_deref().and_then(Preset::named),
        LensMode::Module | LensMode::Rust => None,
    };
    let roundtrips = selected.iter().any(|case| {
        serde_json::from_str::<Value>(&case.text)
            .is_ok_and(|case| case["roundtrip"].as_bool() == Some(true))
    });
    let needs = Needs {
        inverse: spec.inverse || roundtrips,
        set_param: spec.arguments.is_some(),
    };
    let module = inspect(&sealed.bytes).map_err(|source| SourceBuildError::Inspect { source })?;
    build.checks = lens_checks(abi_admitted(&module, needs), preset, spec.lens_use);
    if checks_ok(&build.checks) {
        let modules = super::lens_modules(&sealed.bytes, spec.arguments.as_ref());
        for case in selected {
            build
                .cases
                .push(run_case(&modules, spec.lens_use, case).await);
        }
    }
    let outcomes: Vec<CaseOutcome> = build.cases.iter().map(|case| case.outcome).collect();
    build.verdict = build_verdict(
        true,
        checks_ok(&build.checks),
        required,
        case_summary(&outcomes, request.single_case.is_some()),
    );
    build.artifact_bytes = Some(sealed.bytes.len() as u64);
    build.archive_digest = Some(sealed.archive_digest);
    build.artifact_digest = Some(sealed.artifact_digest);
    build.sealed_path = Some(sealed.path);
    release(lease).await?;
    Ok(build)
}
