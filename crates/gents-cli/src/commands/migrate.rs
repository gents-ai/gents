use std::sync::Arc;

use anyhow::{Context, Result};
use gents_service::home_state::{
    cli_identity_paths, default_data_dir, load_initialized_home_identity, read_init_config,
    resolve_home_dir,
};
use gents_store::local::store_migration::{
    execute_staged_migration, inspect_startup_admission, plan_data_transforms, CustodyVerdict,
    DeploymentMigrationVerdict, HomeDeployment, InvocationMode, MigrationExecutionContext,
    StartupDecision, StoreMigrationError, UnreachableOwnerPolicy, LINEAGE_VERSION,
    STORE_CONTRACT_VERSION,
};
use serde_json::json;

use crate::cli::MigrateArgs;
use crate::print_json;

pub(crate) async fn migrate(args: MigrateArgs) -> Result<()> {
    let home_dir = resolve_home_dir(args.home.as_deref());
    let data_dir = default_data_dir(&home_dir);

    let precheck = inspect_startup_admission(&data_dir, InvocationMode::ExplicitMigrate, true);
    let signer_ready = match precheck.deployment.home_deployment {
        HomeDeployment::SoloVera => cli_identity_paths(&home_dir)
            .ok()
            .and_then(|paths| paths.identity_key_path().try_exists().ok())
            .unwrap_or(false),
        _ => true,
    };
    let inspection =
        inspect_startup_admission(&data_dir, InvocationMode::ExplicitMigrate, signer_ready);

    let plan_summary = inspection.upgrade_plan.as_ref().map(|plan| {
        let transforms = plan_data_transforms(plan);
        json!({
            "from_lineage": plan.from_lineage,
            "from_contract": plan.from_contract,
            "to_lineage": plan.to_lineage,
            "to_contract": plan.to_contract,
            "strategy": plan.strategy,
            "required_signer": plan.signer,
            "step_count": plan.step_count,
            "transforms": transforms,
        })
    });

    if args.dry_run {
        let output = json!({
            "dry_run": true,
            "home": home_dir,
            "data_dir": data_dir,
            "target_lineage": LINEAGE_VERSION,
            "target_contract": STORE_CONTRACT_VERSION,
            "status": inspection.status,
            "journal": inspection.journal,
            "deployment": inspection.deployment.home_deployment,
            "deployment_mode": inspection.deployment.mode,
            "deployment_verdict": inspection.deployment_verdict,
            "decision": inspection.decision,
            "source_manifest": inspection.source_manifest.as_ref().map(|m| json!({
                "lineage": m.lineage,
                "contract_version": m.contract_version,
                "storage_backend": m.storage_backend,
                "document_acp": m.document_acp,
                "legacy_mailbox_policy": m.has_legacy_mailbox_policy(),
            })),
            "plan": plan_summary,
        });
        print_json(&output)?;
        return Ok(());
    }

    match inspection.decision {
        StartupDecision::OpenDirectly => {
            let output = json!({
                "status": "up_to_date",
                "home": home_dir,
                "data_dir": data_dir,
                "lineage": LINEAGE_VERSION,
                "contract_version": STORE_CONTRACT_VERSION,
            });
            print_json(&output)?;
            return Ok(());
        }
        StartupDecision::OpenAndFinishMigration => {
            let output = json!({
                "status": "promoted_awaiting_boot",
                "home": home_dir,
                "data_dir": data_dir,
                "next": format!("Start the runtime to verify and finalize cleanup: gents runtime server --home {}", home_dir.display()),
            });
            print_json(&output)?;
            return Ok(());
        }
        StartupDecision::RunExplicitStagedMigration
        | StartupDecision::RunAutomaticStagedMigration
        | StartupDecision::ResumeStagedMigration => {}
        StartupDecision::RefuseSharedVeraUnsupported => {
            let verdict = inspection
                .deployment_verdict
                .unwrap_or(DeploymentMigrationVerdict::RefuseSharedActiveRequiresRePair);
            return Err(StoreMigrationError::DeploymentRefused(verdict).into());
        }
        StartupDecision::RefuseMissingUserSigner => {
            return Err(StoreMigrationError::OwnerCustodyRefused {
                doc_id: data_dir.display().to_string(),
                verdict: CustodyVerdict::RefuseUserCustodyUnavailable,
            }
            .into());
        }
        StartupDecision::PromptExplicitMigrate
        | StartupDecision::RefuseOlderUnsupported
        | StartupDecision::RefuseNewer
        | StartupDecision::RefuseCorrupt => {
            gents_store::local::backend_protection::refuse_other_lineage(&data_dir)?;
            return Err(StoreMigrationError::InconsistentPaths { data: data_dir }.into());
        }
    }

    let config = read_init_config(&home_dir)?.ok_or_else(|| {
        anyhow::anyhow!(
            "gents home {} is not initialized; cannot load node identity for migration",
            home_dir.display()
        )
    })?;
    let node_identity = load_initialized_home_identity(&home_dir, &config)
        .context("loading node identity for store migration")?;

    let store_lock = gents_store::local::home::acquire_store_at(
        &home_dir,
        &data_dir,
        std::time::Duration::ZERO,
    )
    .await
    .context(
        "acquiring exclusive store lock (stop any running Gents runtime before running `gents migrate`)",
    )?;
    let store_key = Arc::new(
        gents_store::local::store_key::open_home_store_key(&home_dir, &data_dir)
            .await
            .context("opening store encryption key")?,
    );

    let ctx = MigrationExecutionContext {
        store_key,
        node_identity,
        user_custody_held: signer_ready,
        unreachable_owner_policy: UnreachableOwnerPolicy::FailClosed,
    };

    let report = execute_staged_migration(
        &data_dir,
        &store_lock,
        InvocationMode::ExplicitMigrate,
        &ctx,
    )
    .await?;

    let output = json!({
        "status": "migrated",
        "home": home_dir,
        "data_dir": data_dir,
        "report": report.map(|r| json!({
            "from_lineage": r.from_lineage,
            "to_lineage": r.to_lineage,
            "from_contract": r.from_contract,
            "to_contract": r.to_contract,
            "strategy": r.strategy,
            "durable_docs_migrated": r.durable_docs_migrated,
            "extracted_attachments": r.extracted_attachments,
            "phase2_patches_applied": r.phase2_patches_applied,
            "quarantined_external_docs": r.quarantined_external_docs,
            "verify_outcome": r.verify_outcome,
        })),
        "next": format!("Start the runtime to finish verifying and reclaiming the retired source: gents runtime server --home {}", home_dir.display()),
    });
    print_json(&output)?;
    Ok(())
}

#[cfg(test)]
#[path = "migrate_tests.rs"]
mod tests;
