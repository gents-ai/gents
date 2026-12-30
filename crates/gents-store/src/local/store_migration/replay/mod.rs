use std::path::Path;
use std::sync::Arc;

use super::admission::{inspect_startup_admission, startup_decision_error};
use super::deployment::{
    admit_deployment_migration, inspect_home_deployment, plan_policy_bundle_rotation,
    InvocationMode, JournalState, StartupDecision,
};
use super::export::export_source_snapshot;
use super::fs_ops::verify_store_lock_matches;
use super::journal::{
    abort_staging_clean, begin_staged_migration, exists_no_symlink, load_journal,
    rebind_staging_journal, retired_path, run_staged_migration,
};
use super::manifest::{read_versioned_manifest, ManifestPolicyIds, StoreManifest};
use super::plan::rc9_upgrade_plan;
use super::verify::{seal_stage_in_order, verification_transition, VerificationTransition};
use super::{
    AcpProvider, MigrationPhase, Result, StoreMigrationError, LINEAGE_VERSION,
    STORE_CONTRACT_VERSION,
};
use crate::local::document_acp::{self, DocumentAcp};
use crate::local::store_compat;

mod acp_replay;
mod cid_rewrite;
mod custom_deferred;
mod custom_graph;
mod custom_replay;
mod custom_schema_replay;
mod mutate;
mod order;
mod ownership;
mod parents;
mod payload_rewrite;
mod phase1;
mod phase1_aux;
mod phase1_batch;
mod phase1_prepare;
mod phase1_wave;
mod phase2;
mod prior_hop;
mod remap;
mod rewrite;
mod signatures;
mod stage;
mod types;
mod verify_acp;
mod verify_probes;

use order::{prepare_replay_batch, topological_sort_docs};
use ownership::{derive_managed_agents, resolve_batch_ownership, resolve_custom_ownership};
use parents::synthesize_parent_links;
use prior_hop::verify_and_reclaim_prior_hop;
pub(crate) use stage::StagedMigrationWriteCap;
use stage::{build_and_probe_stage, StageBuildInput};
use types::{
    AcpVerifyEntry, DerivedAgentEntry, PendingAcpRelationship, Phase2Backfill,
    ResolvedCustomCollection, ResolvedCustomDoc, ResolvedDoc,
};
pub use types::{MigrationExecutionContext, StagedMigrationReport};

pub async fn execute_staged_migration(
    data: &Path,
    lock: &crate::local::home::StoreLock,
    invocation: InvocationMode,
    ctx: &MigrationExecutionContext,
) -> Result<Option<StagedMigrationReport>> {
    verify_store_lock_matches(data, lock)?;
    let inspection = inspect_startup_admission(data, invocation, ctx.user_custody_held);
    match inspection.decision {
        StartupDecision::OpenDirectly | StartupDecision::OpenAndFinishMigration => {
            return Ok(None);
        }
        StartupDecision::RunAutomaticStagedMigration
        | StartupDecision::RunExplicitStagedMigration => {
            if let Some(verdict) = inspection.deployment_verdict {
                if !verdict.admits_local_staged_execution() {
                    return Err(StoreMigrationError::DeploymentRefused(verdict));
                }
            }
            let plan = inspection.upgrade_plan.ok_or_else(|| {
                let (from_lineage, from_contract) = inspection
                    .source_manifest
                    .as_ref()
                    .map_or((0, 0), |m| (m.lineage, m.contract_version));
                StoreMigrationError::NoUpgradePath {
                    from_lineage,
                    from_contract,
                    to_lineage: LINEAGE_VERSION,
                    to_contract: STORE_CONTRACT_VERSION,
                }
            })?;
            if inspection.journal == JournalState::StalePromotedPriorHop {
                verify_and_reclaim_prior_hop(data, ctx).await?;
            }
            begin_staged_migration(
                data,
                plan.from_lineage,
                plan.to_lineage,
                plan.primary_change_kind(),
            )?;
        }
        StartupDecision::ResumeStagedMigration => {
            if let Some(journal) = load_journal(data)? {
                if journal.phase == MigrationPhase::Staging {
                    let plan = inspection.upgrade_plan.ok_or_else(|| {
                        let (from_lineage, from_contract) = inspection
                            .source_manifest
                            .as_ref()
                            .map_or((0, 0), |m| (m.lineage, m.contract_version));
                        StoreMigrationError::NoUpgradePath {
                            from_lineage,
                            from_contract,
                            to_lineage: LINEAGE_VERSION,
                            to_contract: STORE_CONTRACT_VERSION,
                        }
                    })?;
                    rebind_staging_journal(
                        data,
                        plan.from_lineage,
                        plan.to_lineage,
                        plan.primary_change_kind(),
                    )?;
                }
            }
        }
        _ => {
            return Err(
                startup_decision_error(data, &inspection).unwrap_or_else(|| {
                    StoreMigrationError::InconsistentPaths {
                        data: data.to_path_buf(),
                    }
                }),
            );
        }
    }

    let report = Arc::new(std::sync::Mutex::new(None::<StagedMigrationReport>));
    let run_result = run_staged_migration::<_, _, StoreMigrationError>(data, |source, stage| {
        let report_slot = Arc::clone(&report);
        async move {
            let staged_report = stage_and_verify_rebuild(&source, &stage, ctx).await?;
            if let Ok(mut guard) = report_slot.lock() {
                *guard = Some(staged_report);
            }
            Ok(())
        }
    })
    .await;

    if let Err(error) = run_result {
        if let Ok(Some(journal)) = load_journal(data) {
            if journal.phase == MigrationPhase::Staging
                && !exists_no_symlink(&retired_path(data)).unwrap_or(true)
            {
                let _ = abort_staging_clean(data);
            }
        }
        return Err(error);
    }

    tracing::info!(data = %data.display(), "staged migration promoted cleanly");
    Ok(report.lock().ok().and_then(|mut guard| guard.take()))
}

pub async fn stage_and_verify_rebuild(
    source: &Path,
    stage: &Path,
    ctx: &MigrationExecutionContext,
) -> Result<StagedMigrationReport> {
    let manifest = read_versioned_manifest(source)?.ok_or_else(|| {
        StoreMigrationError::SourceManifestMissing {
            path: source.to_path_buf(),
        }
    })?;
    let observed_dep = inspect_home_deployment(source, Some(manifest.document_acp));
    let mode = observed_dep
        .mode
        .ok_or_else(|| StoreMigrationError::UnsupportedDeployment {
            reason: "deployment metadata is missing or inconsistent with manifest".to_owned(),
        })?;
    let requested_provider = match manifest.document_acp {
        DocumentAcp::Local => AcpProvider::Local,
        DocumentAcp::Vera => AcpProvider::Vera,
    };
    let verdict = admit_deployment_migration(
        mode,
        requested_provider,
        cfg!(feature = "vera"),
        true,
        observed_dep.deployment_intact,
        observed_dep.pending_switch,
        observed_dep.pending_handover,
    );
    if !verdict.admits_local_staged_execution() {
        return Err(StoreMigrationError::DeploymentRefused(verdict));
    }

    let plan = rc9_upgrade_plan(
        manifest.lineage,
        u64::from(manifest.contract_version),
        LINEAGE_VERSION,
        u64::from(STORE_CONTRACT_VERSION),
        requested_provider,
    )
    .ok_or(StoreMigrationError::NoUpgradePath {
        from_lineage: manifest.lineage,
        from_contract: manifest.contract_version,
        to_lineage: LINEAGE_VERSION,
        to_contract: STORE_CONTRACT_VERSION,
    })?;

    let policy_rotation = plan_policy_bundle_rotation(
        requested_provider,
        plan.policy_plan.rebind_collections,
        false,
        false,
        plan.policy_plan.rebind_collections,
        manifest.has_legacy_mailbox_policy() || plan.drops_retired_collections,
        false,
    );
    if policy_rotation.provider != requested_provider
        || (plan.policy_plan.rebuild_staged_store && !policy_rotation.rebuilds_staged_store)
    {
        return Err(StoreMigrationError::Replay(
            "policy rotation plan disagreed with upgrade plan".to_owned(),
        ));
    }

    tracing::info!(
        from_lineage = manifest.lineage,
        to_lineage = LINEAGE_VERSION,
        provider = ?requested_provider,
        "starting staged store migration rebuild"
    );

    let mut snapshot =
        export_source_snapshot(source, Arc::clone(&ctx.store_key), ctx.node_identity.did()).await?;

    let derived_agents = Arc::new(derive_managed_agents(
        &snapshot,
        ctx.node_identity.as_ref(),
    )?);
    let (mut resolved_docs, quarantined_durable, mut quarantined_counts) = resolve_batch_ownership(
        requested_provider,
        snapshot.durable_docs,
        &snapshot.nac_owner,
        ctx.node_identity.did(),
        &derived_agents,
        ctx.user_custody_held,
        ctx.unreachable_owner_policy,
    )?;
    let (resolved_custom, quarantined_custom, quarantined_custom_counts) =
        resolve_custom_ownership(
            requested_provider,
            snapshot.custom_collections,
            &snapshot.nac_owner,
            ctx.node_identity.did(),
            &derived_agents,
            ctx.user_custody_held,
            ctx.unreachable_owner_policy,
        )?;
    for (col, count) in quarantined_custom_counts {
        *quarantined_counts.entry(col).or_default() += count;
    }

    synthesize_parent_links(&mut resolved_docs, &plan)?;
    let (ordered_docs, extracted_attachments) = prepare_replay_batch(
        resolved_docs,
        &plan,
        &snapshot.nac_owner,
        &mut snapshot.spill,
    )?;
    let spill = Arc::new(snapshot.spill);
    let ordered_docs = topological_sort_docs(ordered_docs)?;
    let durable_docs_migrated = ordered_docs.len();

    let connection = observed_dep
        .recorded
        .as_ref()
        .map(|dep| dep.connection.clone())
        .unwrap_or_default();
    let target_ids = document_acp::policy_ids_for_connection(
        (manifest.document_acp == DocumentAcp::Vera).then_some(&connection),
    );

    let (mut checks, phase2_count, inserted_attachments, deployment_to_record) =
        build_and_probe_stage(StageBuildInput {
            stage,
            manifest: &manifest,
            provider: requested_provider,
            nac_owner: &snapshot.nac_owner,
            source_doc_counts: &snapshot.source_doc_counts,
            quarantined_counts: &quarantined_counts,
            extra_nac_grants: &snapshot.extra_nac_grants,
            ordered_docs,
            custom_collections: &resolved_custom,
            custom_policies: &snapshot.custom_policies,
            source_collection_names: &snapshot.source_collection_names,
            extracted_attachments: &extracted_attachments,
            tool_file_versions: &snapshot.tool_file_versions,
            derived_agents: Arc::clone(&derived_agents),
            spill,
            ctx,
            connection: &connection,
            target_ids,
        })
        .await?;

    if !checks.pre_seal_passed() {
        wipe_stage(stage).await;
        return Err(StoreMigrationError::VerificationFailed(checks.outcome()));
    }

    let migrated_manifest = StoreManifest::for_migrated_store(
        manifest.lineage,
        LINEAGE_VERSION,
        manifest.document_acp,
        ManifestPolicyIds::from_home_policy_ids(target_ids),
        store_compat::fingerprint(target_ids),
    );
    seal_stage_in_order(
        stage,
        &ctx.store_key,
        target_ids,
        &migrated_manifest,
        deployment_to_record.as_ref(),
        &mut checks,
    )
    .await?;

    let outcome = checks.outcome();
    let custom_docs_migrated: usize = resolved_custom.iter().map(|c| c.docs.len()).sum();
    match verification_transition(MigrationPhase::Staging, outcome) {
        VerificationTransition::AdvanceToVerified => Ok(StagedMigrationReport {
            from_lineage: manifest.lineage,
            to_lineage: LINEAGE_VERSION,
            from_contract: u64::from(manifest.contract_version),
            to_contract: u64::from(STORE_CONTRACT_VERSION),
            strategy: plan.strategy,
            durable_docs_migrated,
            custom_docs_migrated,
            extracted_attachments: inserted_attachments,
            phase2_patches_applied: phase2_count,
            quarantined_external_docs: quarantined_durable + quarantined_custom,
            verify_outcome: outcome,
        }),
        VerificationTransition::AbortKeepSource | VerificationTransition::Refuse => {
            wipe_stage(stage).await;
            Err(StoreMigrationError::VerificationFailed(outcome))
        }
    }
}

async fn wipe_stage(stage: &Path) {
    let wipe = stage.to_path_buf();
    let _ = nuclei::task::spawn_blocking(move || {
        if wipe.exists() {
            let _ = std::fs::remove_dir_all(&wipe);
        }
    })
    .join()
    .await;
}
