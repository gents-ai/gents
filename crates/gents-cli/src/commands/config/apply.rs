use anyhow::{Context, Result};
use gents_store::collection::Collection;
use std::path::Path;

use crate::cli::*;
use crate::config_writes::ConfigAccess;
use crate::desired_state;
use crate::print_json;
use crate::shared::*;
use crate::{
    apply_desired_state_changes, build_desired_state_live_bundle, config_apply_counts_changed,
    diff_has_pending_apply, live_manifest_from_bundle, resolve_config_access,
};

pub(crate) async fn config_apply(args: ConfigApplyArgs) -> Result<()> {
    let (access, home) =
        resolve_config_access(args.home.as_deref(), args.graphql.as_deref()).await?;
    let exported_home = desired_state::home::read_exported_home_config(&args.root)?;

    let bound = super::binding::load_bound_manifest(super::binding::ManifestBindingOptions {
        root: &args.root,
        home: args.home.as_deref(),
        graphql: args.graphql.as_deref(),
        bind_node_did: args.bind_node_did,
        force_rebind_concrete_did: args.force_rebind_concrete_did,
        access: Some(&access),
    })
    .await?
    .require_valid()?;
    let prepared_home = exported_home
        .as_ref()
        .map(|exported| {
            desired_state::home::prepare_exported_home_config(
                &home,
                &bound.context.target_node_did,
                &access,
                exported,
            )
        })
        .transpose()?;

    let schemas =
        gents_pack::pack::collection_ownership::apply_pack_schemas_if_present(&access, &args.root)
            .await
            .context("config apply: pack-local schemas/")?;

    let mut report = apply_bound_desired_manifest(&args.root, &access, &bound, args.prune).await?;
    report.schemas = schemas;
    if let Some(prepared) = prepared_home {
        let home_report = desired_state::home::commit_prepared_home_config(
            &home,
            &bound.context.target_node_did,
            &access,
            &bound.manifest,
            prepared,
        )
        .await?;
        report.home = Some(home_report);
    }
    if (report
        .schemas
        .as_ref()
        .is_some_and(gents_pack::pack::collection_ownership::PackSchemaPhase::changed)
        || report.home.as_ref().is_some_and(|home| home.changed))
        && report.status == "noop"
    {
        report.status = "applied";
        report.changed = true;
    }
    for warning in &report.warnings {
        eprintln!("warning: {warning}");
    }
    print_json(&serde_json::to_value(&report)?)?;
    if report.ok {
        Ok(())
    } else {
        anyhow::bail!("desired-state apply did not converge")
    }
}

pub(crate) async fn apply_bound_desired_manifest(
    root: &Path,
    access: &ConfigAccess,
    bound: &super::binding::BoundDesiredManifest,
    prune: bool,
) -> Result<ConfigApplyReport> {
    let desired_manifest = &bound.manifest;

    let live_errs =
        desired_state::validate::validate_manifest_against_live(desired_manifest, access).await?;
    if !live_errs.is_empty() {
        for e in &live_errs {
            tracing::error!(error = %e, "live config validation failed");
        }
        anyhow::bail!("{} live validation error(s)", live_errs.len());
    }

    let desired_bundle =
        desired_state::export_bundle_from_manifest(desired_manifest, access.mode())?;

    let desired_bundle_ref = &desired_bundle;
    let access_mode = access.mode().to_owned();
    let access_mode_ref = &access_mode;
    // The plan is derived from the snapshot it commits against: a confirmed
    // conflict re-reads the live configuration, re-plans and re-signs.
    let enrollment_gate = gents_store::identity::lock_client_access_gate_for_access(access).await;
    let (planned, applied, pruned, warnings) = access
        .transact_signed_conflict_rebuild("cli.config.apply", move |txn| {
            Box::pin(async move {
                let live_bundle = crate::config_bundle::read_owned_config_bundle_in_txn(
                    txn,
                    &desired_manifest.node.node_did,
                    access_mode_ref.clone(),
                )
                .await?;
                let (live_node, live_manifest) =
                    live_manifest_from_bundle(desired_manifest, &live_bundle)?;
                let planned = desired_state::diff_manifests(
                    root,
                    access_mode_ref,
                    desired_manifest,
                    live_node.as_ref(),
                    &live_manifest,
                    prune,
                );
                anyhow::ensure!(
                    planned.live_validation_errors.is_empty(),
                    "cannot apply invalid config diff: {}",
                    planned.live_validation_errors.join("; ")
                );
                let (applied_total, warnings) =
                    apply_desired_state_changes(txn, desired_bundle_ref, &planned).await?;
                let (applied, pruned) = split_apply_counts(applied_total, &planned, prune);
                Ok::<_, anyhow::Error>((planned, applied, pruned, warnings))
            })
        })
        .await
        .context("config apply transaction")?;
    drop(enrollment_gate);

    if access.actor_did().is_some() {
        if let Some(engineer_did) =
            crate::config_import::applied_engineer_agent_did(desired_manifest)
        {
            gents_documents::provision_default_admin_engineer(
                access,
                access,
                &bound.context.target_node_did,
                engineer_did,
            )
            .await
            .context("config apply: provisioning default Engineer authority")?;
        }
    }

    let remaining_bundle = build_desired_state_live_bundle(access, desired_manifest).await?;
    let (remaining_node, remaining_manifest) =
        live_manifest_from_bundle(desired_manifest, &remaining_bundle)?;
    let remaining = desired_state::diff_manifests(
        root,
        access.mode(),
        desired_manifest,
        remaining_node.as_ref(),
        &remaining_manifest,
        false,
    );

    let changed = config_apply_counts_changed(&applied) || config_apply_counts_changed(&pruned);
    let report = ConfigApplyReport {
        status: if changed { "applied" } else { "noop" },
        ok: !diff_has_pending_apply(&remaining.counts),
        exact_match: remaining.ok,
        changed,
        root: root.display().to_string(),
        access_mode: access.mode().to_string(),
        node_did: bound.context.target_node_did.clone(),
        schemas: None,
        home: None,
        planned: planned.counts.clone(),
        applied,
        pruned,
        remaining: remaining.counts.clone(),
        warnings,
    };
    Ok(report)
}

fn split_apply_counts(
    applied_total: ConfigApplyCounts,
    planned: &desired_state::DesiredStateDiffReport,
    prune: bool,
) -> (ConfigApplyCounts, ConfigApplyCounts) {
    let pruned = if prune {
        prune_counts_from_plan(planned)
    } else {
        ConfigApplyCounts::default()
    };
    let applied = applied_total.saturating_sub(&pruned);
    (applied, pruned)
}

fn prune_counts_from_plan(planned: &desired_state::DesiredStateDiffReport) -> ConfigApplyCounts {
    let mut counts = ConfigApplyCounts::default();
    for collection in Collection::ALL {
        counts.set(collection, planned.collections.get(collection).delete.len());
    }
    counts
}
