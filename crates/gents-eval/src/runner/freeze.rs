use std::path::{Path, PathBuf};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::checks::CHECK_REGISTRY_VERSION;
use crate::runner::divergence::{
    build_divergence, definition_divergences, merge_node_oauth_divergences, node_oauth_divergence,
    read_divergences, write_divergences, Divergence,
};
use crate::runner::executor::{Capture, InferenceBinding, Isolation};
use crate::{
    create_run, load_run, CellSpec, RunOrigin, RunRecord, DENOMINATOR_POLICY_V1, TAXONOMY_VERSION,
};
use gents_documents::{EvalDefinition, EvalSplit};
use gents_store::collection::Collection;
use gents_store::config_client::ConfigAccess;

pub(crate) mod documents;
pub(crate) mod pack;
pub(crate) mod snapshot;
pub(crate) mod validate;

use self::documents::{
    definition_ref, inference_binding, load_definition, node_oauth_freeze_decision, read_document,
    NodeOauthFreezeDecision,
};
use self::pack::{
    admit_plugins, finalize_cell, load_pack, materialize_pack, prepare_cell_pack, refuse_host_bash,
};
use self::snapshot::{
    read_frozen_definition, read_sidecar, sidecar_path, write_frozen_definition, write_sidecar,
};
use self::validate::{
    select_cases, validate_cell_identity, validate_core_pack_installer, validate_core_packs,
    validate_evaluator, validate_harness, validate_purpose, validate_seed_range,
};

#[derive(Clone, Debug)]
pub enum CellSource {
    Directory(PathBuf),
}

#[derive(Clone, Debug)]
pub struct CellRequest {
    pub cell_id: String,
    pub label: String,
    pub source: CellSource,
    pub agent_slot: String,
    pub inference_profile_id: String,
}

#[derive(Clone, Debug)]
pub struct RunRequest {
    pub run_id: String,
    pub owner: String,
    pub evaluator_did: String,
    pub definition_id: String,
    pub split: EvalSplit,
    pub case_ids: Option<Vec<String>>,
    pub cells: Vec<CellRequest>,
    pub trials_per_case: u32,
    pub seed_base: i64,
    pub deadline_secs: Option<u64>,
    pub concurrency: u32,
    pub max_infra_retries: u32,
    pub breaker_threshold: u32,
    pub purpose: String,
    pub source_commit: String,
    pub source_dirty: bool,
    pub captures: Vec<Capture>,
    pub runs_dir: PathBuf,
    /// How the cells' subjects and the launch differ from a production node,
    /// as the caller found them; `None` when the caller did not check.
    pub divergences: Option<Vec<Divergence>>,
}

#[derive(Clone, Debug)]
pub struct FrozenCell {
    pub spec: CellSpec,
    pub pack_dir: PathBuf,
    pub inference: InferenceBinding,
    pub(crate) node_oauth: Option<documents::NodeOauthUsage>,
    pub tools_unrestricted_bash: bool,
}

#[derive(Clone, Debug)]
pub struct FrozenRun {
    pub record: RunRecord,
    pub run_dir: PathBuf,
    pub definition: EvalDefinition,
    pub cells: Vec<FrozenCell>,
    pub captures: Vec<Capture>,
    pub breaker_threshold: u32,
    pub(crate) oauth_broker_file: Option<PathBuf>,
}

#[derive(Debug)]
pub struct FreezeRefused(pub String);

impl std::fmt::Display for FreezeRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for FreezeRefused {}

pub fn freeze_refused(error: &anyhow::Error) -> Option<&FreezeRefused> {
    error.downcast_ref::<FreezeRefused>()
}

fn refused(reason: impl Into<String>) -> anyhow::Error {
    anyhow::Error::from(FreezeRefused(reason.into()))
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct RunSidecar {
    breaker_threshold: u32,
    #[serde(default)]
    captures: Vec<Capture>,
}

#[derive(Clone, Copy)]
pub(crate) struct FreezeEnv<'a> {
    pub(crate) isolation: Isolation,
    pub(crate) archives: gents::core_packs::Archives<'a>,
    pub(crate) allow_node_oauth: bool,
    pub(crate) containerized: bool,
}

/// Validate `request`, materialize its packs and write its run; returns the
/// run already frozen for `request.run_id` when one exists.
pub async fn freeze(
    access: &ConfigAccess,
    request: &RunRequest,
    isolation: Isolation,
) -> Result<FrozenRun> {
    freeze_with_archives(
        access,
        request,
        FreezeEnv {
            isolation,
            archives: gents_core_packs::archives(),
            allow_node_oauth: false,
            containerized: false,
        },
    )
    .await
}

pub(crate) async fn freeze_with_archives(
    access: &ConfigAccess,
    request: &RunRequest,
    env: FreezeEnv<'_>,
) -> Result<FrozenRun> {
    let FreezeEnv {
        isolation,
        archives,
        allow_node_oauth,
        containerized,
    } = env;
    validate_purpose(&request.purpose)?;
    validate_evaluator(&request.evaluator_did)?;
    validate_cell_identity(request)?;
    validate_seed_range(request)?;
    let definition = load_definition(access, &request.owner, &request.definition_id).await?;
    validate_core_packs(&definition, archives)?;
    validate_harness(&definition)?;
    let case_ids = select_cases(request, &definition)?;

    let run_dir = request.runs_dir.join(&request.run_id);
    let mut prepared_cells = Vec::with_capacity(request.cells.len());
    for cell in &request.cells {
        prepared_cells
            .push(prepare_cell_pack(request, cell, isolation, definition.subject.host_bash).await?);
    }
    let run_allows_host_bash =
        definition.subject.host_bash || prepared_cells.iter().any(|cell| cell.allows_host_bash);
    let mut validated = Vec::with_capacity(prepared_cells.len());
    for prepared in prepared_cells {
        let (inference, node_oauth) = inference_binding(
            access,
            &request.owner,
            &prepared.cell.cell_id,
            &prepared.cell.inference_profile_id,
            allow_node_oauth,
            run_allows_host_bash,
            containerized,
        )
        .await?;
        validated.push(finalize_cell(prepared, inference, node_oauth, &run_dir));
    }
    for (cell, pack) in &validated {
        validate_core_pack_installer(
            &definition,
            &cell.spec.cell_id,
            &cell.spec.subject.agent_slot,
            &pack.authored,
        )?;
    }

    let origin = RunOrigin {
        definition: definition_ref(&definition)?,
        split: request.split,
        case_ids,
        cells: validated
            .iter()
            .map(|(cell, _)| cell.spec.clone())
            .collect(),
        trials_per_case: request.trials_per_case,
        seed_base: request.seed_base,
        deadline_secs: request.deadline_secs,
        concurrency: request.concurrency,
        denominator_policy: DENOMINATOR_POLICY_V1.to_owned(),
        taxonomy_version: TAXONOMY_VERSION.to_owned(),
        max_infra_retries: request.max_infra_retries,
        check_registry_version: CHECK_REGISTRY_VERSION.to_owned(),
        source_commit: request.source_commit.clone(),
        source_dirty: request.source_dirty,
        purpose: request.purpose.clone(),
        breaker_threshold: request.breaker_threshold,
    };
    let sidecar = RunSidecar {
        breaker_threshold: request.breaker_threshold,
        captures: request.captures.clone(),
    };

    let existing = load_run(access, &request.owner, &request.run_id).await?;
    if let Some(record) = &existing {
        reuse_or_refuse(record, &origin, &sidecar, &run_dir)?;
    }

    for (cell, pack) in &validated {
        materialize_pack(cell, pack)?;
    }
    write_sidecar(&run_dir, &sidecar)?;
    write_frozen_definition(&run_dir, &definition)?;
    match read_divergences(&run_dir) {
        None => {
            write_divergences(&run_dir, &run_divergences(request, &definition, &validated))?;
        }
        Some(mut existing_divs) => {
            let oauth_divs = oauth_divergences_for_cells(validated.iter().map(|(cell, _)| cell));
            if merge_node_oauth_divergences(&mut existing_divs, oauth_divs) {
                write_divergences(&run_dir, &existing_divs)?;
            }
        }
    }

    let record = match existing {
        Some(record) => record,
        None => {
            create_run(
                access,
                &request.run_id,
                &request.owner,
                &request.evaluator_did,
                &origin,
            )
            .await?
        }
    };
    let cells: Vec<FrozenCell> = validated.into_iter().map(|(cell, _)| cell).collect();
    if cells.iter().any(|cell| cell.node_oauth.is_some()) {
        tracing::warn!(
            run_id = %record.run_id,
            "eval run authorized with --allow-node-oauth; trials will spend launcher-brokered subscription credentials"
        );
    }
    tracing::info!(
        run_id = %record.run_id,
        cells = cells.len(),
        cases = record.origin.case_ids.len(),
        "eval run frozen with materialized packs"
    );
    Ok(FrozenRun {
        record,
        run_dir,
        definition,
        cells,
        captures: request.captures.clone(),
        breaker_threshold: request.breaker_threshold,
        oauth_broker_file: None,
    })
}

#[cfg(test)]
pub(crate) async fn thaw(
    access: &ConfigAccess,
    owner: &str,
    run_id: &str,
    runs_dir: &Path,
    isolation: Isolation,
) -> Result<FrozenRun> {
    thaw_with_archives(
        access,
        owner,
        run_id,
        runs_dir,
        FreezeEnv {
            isolation,
            archives: gents_core_packs::archives(),
            allow_node_oauth: false,
            containerized: false,
        },
    )
    .await
}

pub(crate) async fn thaw_with_archives(
    access: &ConfigAccess,
    owner: &str,
    run_id: &str,
    runs_dir: &Path,
    env: FreezeEnv<'_>,
) -> Result<FrozenRun> {
    let FreezeEnv {
        isolation,
        archives,
        allow_node_oauth,
        containerized,
    } = env;
    let record = load_run(access, owner, run_id)
        .await?
        .ok_or_else(|| refused(format!("no eval run {run_id:?} for {owner}")))?;
    if record.invalidated.is_some() {
        return Err(refused(format!("run {run_id} is invalidated")));
    }
    let run_dir = runs_dir.join(run_id);
    let sidecar = read_sidecar(&run_dir)?.ok_or_else(|| {
        refused(format!(
            "run {run_id} has no {}",
            sidecar_path(&run_dir).display()
        ))
    })?;

    let definition = match read_frozen_definition(&run_dir, &record.origin.definition)? {
        Some(definition) => definition,
        None => {
            let definition_id = &record.origin.definition.definition_id;
            let definition: EvalDefinition =
                read_document(access, Collection::EvalDefinition, owner, definition_id)
                    .await?
                    .ok_or_else(|| {
                        refused(format!(
                            "run {run_id} names no eval definition {definition_id:?}"
                        ))
                    })?;
            if definition_ref(&definition)?.digest != record.origin.definition.digest {
                return Err(refused(format!(
                    "eval definition {definition_id:?} changed since run {run_id} froze it"
                )));
            }
            definition
        }
    };
    validate_core_packs(&definition, archives)?;

    let mut thawed_packs = Vec::with_capacity(record.origin.cells.len());
    for spec in &record.origin.cells {
        let pack_dir = run_dir.join("cells").join(&spec.cell_id).join("pack");
        let pack = load_pack(&CellSource::Directory(pack_dir.clone()), owner).map_err(|error| {
            refused(format!(
                "cell {:?} materialized pack: {error:#}",
                spec.cell_id
            ))
        })?;
        if pack.digest != spec.subject.pack_digest {
            return Err(refused(format!(
                "cell {:?} materialized pack no longer digests to what run {run_id} froze",
                spec.cell_id
            )));
        }
        let pack = admit_plugins(pack, isolation).await.map_err(|error| {
            refused(format!(
                "cell {:?} materialized pack: {error:#}",
                spec.cell_id
            ))
        })?;
        validate_core_pack_installer(
            &definition,
            &spec.cell_id,
            &spec.subject.agent_slot,
            &pack.authored,
        )?;
        let unrestricted = refuse_host_bash(&pack.config, isolation, definition.subject.host_bash)?;
        let allows_host_bash =
            pack::host_bash(&pack.config).is_some() || definition.subject.host_bash;
        thawed_packs.push((spec, pack_dir, unrestricted.is_some(), allows_host_bash));
    }
    let run_allows_host_bash =
        definition.subject.host_bash || thawed_packs.iter().any(|(_, _, _, bash)| *bash);
    let mut cells = Vec::with_capacity(thawed_packs.len());
    for (spec, pack_dir, tools_unrestricted_bash, _) in thawed_packs {
        let (inference, node_oauth) = inference_binding(
            access,
            owner,
            &spec.cell_id,
            &spec.inference_profile_id,
            allow_node_oauth,
            run_allows_host_bash,
            containerized,
        )
        .await?;
        cells.push(FrozenCell {
            spec: spec.clone(),
            pack_dir,
            inference,
            node_oauth,
            tools_unrestricted_bash,
        });
    }

    let oauth_divs = oauth_divergences_for_cells(cells.iter());
    if !oauth_divs.is_empty() {
        let mut existing_divs = read_divergences(&run_dir).unwrap_or_default();
        if merge_node_oauth_divergences(&mut existing_divs, oauth_divs) {
            write_divergences(&run_dir, &existing_divs)?;
        }
    }

    // An origin frozen before `breaker_threshold` joined it holds the default,
    // indistinguishable from a run that chose the default, so only there does
    // `run.json` still decide.
    let breaker_threshold =
        if record.origin.breaker_threshold != gents::eval::documents::default_breaker_threshold() {
            record.origin.breaker_threshold
        } else {
            sidecar.breaker_threshold
        };

    if cells.iter().any(|cell| cell.node_oauth.is_some()) {
        tracing::warn!(
            run_id,
            "resumed eval run authorized with --allow-node-oauth; trials will spend launcher-brokered subscription credentials"
        );
    }
    tracing::info!(run_id, cells = cells.len(), "eval run thawed for resume");
    Ok(FrozenRun {
        record,
        run_dir,
        definition,
        cells,
        captures: sidecar.captures,
        breaker_threshold,
        oauth_broker_file: None,
    })
}

impl FrozenRun {
    pub(crate) fn uses_node_oauth(&self) -> bool {
        self.cells.iter().any(|cell| cell.node_oauth.is_some())
    }

    pub(crate) fn allows_host_bash(&self) -> bool {
        self.definition.subject.host_bash
            || self.cells.iter().any(|cell| cell.tools_unrestricted_bash)
    }

    pub(crate) fn broker_allowances(
        &self,
    ) -> Vec<gents_inference::auth::credential::BrokerAllowance> {
        let mut allowances = Vec::new();
        for cell in &self.cells {
            if let Some(allowance) = cell
                .node_oauth
                .as_ref()
                .and_then(documents::NodeOauthUsage::broker_allowance)
            {
                if !allowances.contains(&allowance) {
                    allowances.push(allowance);
                }
            }
        }
        allowances
    }
}

pub(crate) fn check_batch_node_oauth_isolation(
    runs: &[FrozenRun],
    allow_node_oauth: bool,
    containerized: bool,
) -> Result<()> {
    let uses_node_oauth = runs.iter().any(FrozenRun::uses_node_oauth);
    let allows_host_bash = runs.iter().any(FrozenRun::allows_host_bash);
    match node_oauth_freeze_decision(
        uses_node_oauth,
        allow_node_oauth,
        true,
        allows_host_bash,
        containerized,
        true,
    ) {
        NodeOauthFreezeDecision::AllowWithoutOauth
        | NodeOauthFreezeDecision::AllowWithBrokeredOauth => Ok(()),
        NodeOauthFreezeDecision::RefuseHostBash => Err(refused(
            "eval batch mixes a node_oauth run with a host-bash run; brokered subscription \
             credentials cannot share a launcher with host bash",
        )),
        NodeOauthFreezeDecision::RefuseContainerized => Err(refused(
            "eval batch uses node_oauth with containerized child processes that cannot reach \
             the host loopback OAuth broker",
        )),
        NodeOauthFreezeDecision::RefuseNotAuthorized => Err(refused(
            "eval batch uses node_oauth without --allow-node-oauth",
        )),
        NodeOauthFreezeDecision::RefuseUnsupportedProvider
        | NodeOauthFreezeDecision::RefuseMissingCredentials => Ok(()),
    }
}

fn oauth_divergences_for_cells<'a>(cells: impl Iterator<Item = &'a FrozenCell>) -> Vec<Divergence> {
    let mut out = Vec::new();
    for cell in cells {
        if let Some(usage) = &cell.node_oauth {
            out.extend(node_oauth_divergence(
                &cell.spec.cell_id,
                &usage.backend_id,
                usage.provider_kind,
                &usage.auth,
                usage.account_count,
            ));
        }
    }
    out
}

fn run_divergences(
    request: &RunRequest,
    definition: &EvalDefinition,
    cells: &[(FrozenCell, pack::LoadedPack)],
) -> Vec<Divergence> {
    let mut found = request.divergences.clone().unwrap_or_else(|| {
        vec![Divergence::narrows(
            "subject_unchecked",
            "the launcher did not check the subjects against the Engineer `gents init --engineer` makes",
        )]
    });
    found.extend(definition_divergences(definition));
    found.extend(build_divergence(
        &request.source_commit,
        request.source_dirty,
    ));
    found.extend(oauth_divergences_for_cells(
        cells.iter().map(|(cell, _)| cell),
    ));
    found
}

/// A run_id reuses the run already frozen for it; a different request for the
/// same id is refused. The evaluator DID records who asked and is not compared.
fn reuse_or_refuse(
    record: &RunRecord,
    origin: &RunOrigin,
    sidecar: &RunSidecar,
    run_dir: &Path,
) -> Result<()> {
    if record.invalidated.is_some() {
        return Err(refused(format!("run {} is invalidated", record.run_id)));
    }
    if &record.origin != origin {
        return Err(refused(format!(
            "run {} exists with a different origin",
            record.run_id
        )));
    }
    if read_sidecar(run_dir)?.is_some_and(|found| &found != sidecar) {
        return Err(refused(format!(
            "run {} exists with a different breaker threshold or capture list",
            record.run_id
        )));
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests;
