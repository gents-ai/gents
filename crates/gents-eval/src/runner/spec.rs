use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};

use crate::checks::captured_files_match::{self, CapturedFilesMatch};
use crate::checks::Check;
use crate::runner::{
    review, Capture, FixtureDocument, FixtureFile, FrozenCell, FrozenRun, PlannedTrial, ScriptKey,
    StageProgress, StageSpec, TrialFixtures, TrialSpec,
};
use gents_documents::{EvalCase, EvalFixtures, EvalStage};

pub(super) fn trial_spec(
    frozen: &FrozenRun,
    planned: &PlannedTrial,
    case: &EvalCase,
    cell: &FrozenCell,
    wants_script_key: bool,
) -> Result<TrialSpec> {
    let mut inference = cell.inference.clone();
    inference.seed = planned.seed;
    Ok(TrialSpec {
        trial_id: planned.trial_id.clone(),
        pack_dir: cell.pack_dir.clone(),
        pack_digest: cell.spec.subject.pack_digest.clone(),
        agent_slot: cell.spec.subject.agent_slot.clone(),
        evaluator_did: frozen.record.evaluator_did.clone(),
        inference,
        fixtures: fixtures(
            &cell.pack_dir,
            frozen.definition.fixtures.as_ref(),
            case.fixtures.as_ref(),
        )?,
        host_bash: frozen.definition.subject.host_bash,
        core_packs: frozen.definition.subject.core_packs.clone(),
        enabled_core_packs: frozen.definition.subject.enabled_core_packs.clone(),
        inference_slots: frozen.definition.subject.inference_slots.clone(),
        stages: stage_specs(case, &frozen.captures),
        trial_dir: frozen.run_dir.join("trials").join(&planned.trial_id),
        oauth_broker_file: cell
            .node_oauth
            .as_ref()
            .and_then(|_| frozen.oauth_broker_file.clone()),
        script_key: wants_script_key.then(|| ScriptKey {
            cell_label: planned.cell_label.clone(),
            case_id: planned.case_id.clone(),
            trial_index: planned.trial_index,
            attempt: planned.attempt,
        }),
        progress: StageProgress::default(),
        review: review::StageReview::new(case),
        partial_evidence: Default::default(),
    })
}

pub(super) fn stage_specs(case: &EvalCase, fallback: &[Capture]) -> Vec<StageSpec> {
    case.stages
        .iter()
        .map(|stage| StageSpec {
            stage_id: stage.stage_id.clone(),
            prompt: stage.prompt.clone(),
            seed: stage.seed.as_ref().map(|seed| FixtureDocument {
                collection: seed.collection.clone(),
                document: seed.document.clone(),
                session_readers: seed.session_readers.clone(),
                session_agent_owned: seed.session_agent_owned,
                expired_client_request: seed.expired_client_request,
            }),
            expect_fire: stage.expect_fire,
            deadline_secs: stage.deadline_secs,
            settle: stage.settle,
            continuation: stage.continuation.clone(),
            review_previous: stage.review_previous,
            node: None,
            captures: stage_captures(stage, fallback),
        })
        .collect()
}

fn stage_captures(stage: &EvalStage, fallback: &[Capture]) -> Vec<Capture> {
    let mut captures: Vec<Capture> = if stage.capture.is_empty() {
        fallback.to_vec()
    } else {
        stage.capture.iter().map(Capture::from).collect()
    };
    let reads = stage
        .checks
        .iter()
        .filter(|check| check.check == CapturedFilesMatch.name())
        .filter_map(|check| captured_files_match::text_paths(&check.params));
    for (read, paths) in reads {
        for capture in &mut captures {
            if let Capture::File {
                name, text_paths, ..
            } = capture
            {
                if *name == read {
                    text_paths.extend(paths.iter().cloned());
                }
            }
        }
    }
    captures
}

pub(crate) fn fixtures(
    pack_dir: &Path,
    definition: Option<&EvalFixtures>,
    case: Option<&EvalFixtures>,
) -> Result<TrialFixtures> {
    fixtures_with(definition, case, &|asset| asset_files(pack_dir, asset))
}

/// The fixtures a trial stages, each declared asset read through `assets`.
pub(crate) fn fixtures_with(
    definition: Option<&EvalFixtures>,
    case: Option<&EvalFixtures>,
    assets: &dyn Fn(&str) -> Result<Vec<FixtureFile>>,
) -> Result<TrialFixtures> {
    let mut fixtures = TrialFixtures::default();
    for declared in [definition, case].into_iter().flatten() {
        fixtures.schemas.extend(declared.schemas.iter().cloned());
        fixtures
            .seed_schemas
            .extend(declared.seed_schemas.iter().cloned());
        fixtures
            .documents
            .extend(declared.documents.iter().map(|document| FixtureDocument {
                collection: document.collection.clone(),
                document: document.document.clone(),
                session_readers: document.session_readers.clone(),
                session_agent_owned: document.session_agent_owned,
                expired_client_request: document.expired_client_request,
            }));
        for asset in &declared.assets {
            fixtures.files.extend(assets(asset)?);
        }
        fixtures
            .files
            .extend(declared.files.iter().map(|file| FixtureFile {
                path: file.path.clone(),
                contents: file.contents.clone().into_bytes(),
            }));
    }
    Ok(fixtures)
}

fn inside_the_pack(asset: &str) -> Result<()> {
    anyhow::ensure!(
        Path::new(asset)
            .components()
            .all(|component| matches!(component, std::path::Component::Normal(_))),
        "fixture asset {asset:?} must be a path inside the pack"
    );
    Ok(())
}

/// The files of the asset in a pack held as `files` by path: the file at `asset`, or every file beneath it.
pub(crate) fn subject_asset_files(
    files: &BTreeMap<String, Vec<u8>>,
    asset: &str,
) -> Result<Vec<FixtureFile>> {
    inside_the_pack(asset)?;
    let beneath = format!("{asset}/");
    let found: Vec<FixtureFile> = files
        .iter()
        .filter(|(path, _)| *path == asset || path.starts_with(&beneath))
        .map(|(path, contents)| FixtureFile {
            path: path.clone(),
            contents: contents.clone(),
        })
        .collect();
    anyhow::ensure!(
        !found.is_empty(),
        "reading fixture asset {asset}: the subject the trial runs carries no such file"
    );
    Ok(found)
}

fn asset_files(pack_dir: &Path, asset: &str) -> Result<Vec<FixtureFile>> {
    inside_the_pack(asset)?;
    let path = pack_dir.join(asset);
    if !path.is_dir() {
        return Ok(vec![FixtureFile {
            path: asset.to_owned(),
            contents: std::fs::read(&path)
                .with_context(|| format!("reading fixture asset {}", path.display()))?,
        }]);
    }
    let mut files = Vec::new();
    let mut pending = vec![path];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir)
            .with_context(|| format!("reading fixture asset directory {}", dir.display()))?
        {
            let entry = entry?;
            let entry_path = entry.path();
            if entry.file_type()?.is_dir() {
                pending.push(entry_path);
                continue;
            }
            let relative = entry_path
                .strip_prefix(pack_dir)
                .context("fixture asset outside the pack")?
                .to_str()
                .with_context(|| format!("{} is not UTF-8", entry_path.display()))?
                .to_owned();
            files.push(FixtureFile {
                path: relative,
                contents: std::fs::read(&entry_path)
                    .with_context(|| format!("reading fixture asset {}", entry_path.display()))?,
            });
        }
    }
    files.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(files)
}
