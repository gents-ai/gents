use std::path::Path;
use std::sync::Arc;

use defra_core::RequestContext;
use futures::FutureExt as _;

use super::MigrationExecutionContext;
use crate::local::backend_protection::{
    configure_temporary_node, verify_provenance_marker_for_lineage, with_default_pool_held,
    BackendProtectionError,
};
use crate::local::storage_backend::StoreMemory;
use crate::local::store_key::persistent_builder;
use crate::local::store_migration::deployment::{classify_promoted_journal, JournalState};
use crate::local::store_migration::journal::{
    copy_store_tree_scratch, exists_no_symlink, export_scratch_path, finish_staged_migration,
    load_journal, staging_path,
};
use crate::local::store_migration::manifest::read_versioned_manifest;
use crate::local::store_migration::{MigrationPhase, Result, StoreMigrationError, LINEAGE_VERSION};
use crate::node_scope::ContextCalls as _;

/// Verifies a completed prior-hop promoted store (engine `MANIFEST`,
/// cryptographic provenance HMAC for `journal.to_lineage`, non-contradicting
/// `migrated_from`, and openable/readable store on a scratch copy) BEFORE
/// reclaiming `data.migration-source/` and the prior journal.
pub(super) async fn verify_and_reclaim_prior_hop(
    data: &Path,
    ctx: &MigrationExecutionContext,
) -> Result<()> {
    let journal = load_journal(data)?.ok_or_else(|| StoreMigrationError::InconsistentPaths {
        data: data.to_path_buf(),
    })?;
    if journal.phase != MigrationPhase::Promoted {
        return Err(StoreMigrationError::InconsistentPaths {
            data: data.to_path_buf(),
        });
    }
    let stage_exists = exists_no_symlink(&staging_path(data))?;
    let manifest = read_versioned_manifest(data)?.ok_or_else(|| {
        StoreMigrationError::SourceManifestMissing {
            path: data.to_path_buf(),
        }
    })?;
    let manifest_matches = manifest.lineage == journal.to_lineage
        && manifest.lineage < LINEAGE_VERSION
        && manifest
            .migrated_from
            .is_none_or(|from| from == journal.from_lineage);
    let has_engine_manifest = exists_no_symlink(data)? && data.join("MANIFEST").is_file();
    let hmac_ok = has_engine_manifest
        && verify_provenance_marker_for_lineage(data, &ctx.store_key, journal.to_lineage)
            .await
            .is_ok();
    let readable_ok = if manifest_matches && hmac_ok {
        verify_store_openable(data, ctx).await.is_ok()
    } else {
        false
    };
    let verdict = classify_promoted_journal(
        journal.to_lineage == LINEAGE_VERSION,
        manifest_matches,
        hmac_ok && readable_ok,
        journal.from_lineage < journal.to_lineage,
        stage_exists,
    );
    if verdict != JournalState::StalePromotedPriorHop {
        return Err(StoreMigrationError::InconsistentPaths {
            data: data.to_path_buf(),
        });
    }
    tracing::info!(
        from_lineage = journal.from_lineage,
        to_lineage = journal.to_lineage,
        "reclaiming verified prior-hop promoted migration artifacts before staging"
    );
    let reclaim = data.to_path_buf();
    nuclei::task::spawn_blocking(move || finish_staged_migration(&reclaim, true))
        .join()
        .await
        .map_err(|e| StoreMigrationError::Join(e.to_string()))??;
    Ok(())
}

async fn verify_store_openable(data: &Path, ctx: &MigrationExecutionContext) -> Result<()> {
    let source = data.to_path_buf();
    let scratch = export_scratch_path(&source);
    let src_copy = source.clone();
    let dst_copy = scratch.clone();
    nuclei::task::spawn_blocking(move || -> Result<()> {
        if exists_no_symlink(&dst_copy)? {
            std::fs::remove_dir_all(&dst_copy)?;
        }
        std::fs::create_dir(&dst_copy)?;
        copy_store_tree_scratch(&src_copy, &dst_copy)
    })
    .join()
    .await
    .map_err(|e| StoreMigrationError::Join(e.to_string()))??;

    let key = Arc::clone(&ctx.store_key);
    let node_did = ctx.node_identity.did().to_owned();
    let open_path = scratch.clone();
    let result = with_default_pool_held(
        async move {
            let builder = configure_temporary_node(
                persistent_builder(&open_path, &key, StoreMemory::DESKTOP)
                    .map_err(|e| StoreMigrationError::Export(e.to_string()))?,
                "defra-mig-prior-verify",
            )
            .with_node_identity_did(node_did)
            .with_node_acp_enabled();
            let node = Arc::new(
                builder
                    .build()
                    .await
                    .map_err(|e| StoreMigrationError::Export(e.to_string()))?,
            );
            let check = async {
                let nac_owner = node
                    .nac_manager()
                    .owner()
                    .await
                    .ok_or(StoreMigrationError::MissingNacOwner)?;
                let owner_ctx =
                    RequestContext::default().with_identity(Some(nac_owner.to_string()));
                let cols = node
                    .get_collections_as(&owner_ctx, &schema::CollectionSelector::all())
                    .await
                    .map_err(|e| StoreMigrationError::Export(e.to_string()))?;
                if cols.is_empty() {
                    return Err(StoreMigrationError::Export(
                        "prior-hop store contains no readable collections".to_owned(),
                    ));
                }
                Ok(())
            }
            .await;
            let shutdown = node.shutdown().await;
            drop(node);
            let _ = crate::local::home::wait_for_engine_release(&open_path).await;
            if let Err(err) = shutdown {
                tracing::warn!(%err, "closing prior-hop verification node");
            }
            check
        }
        .boxed(),
        |error| StoreMigrationError::Backend(BackendProtectionError::Node(error)),
        |error| StoreMigrationError::Join(error.to_string()),
    )
    .await;

    let cleanup = scratch;
    let _ = nuclei::task::spawn_blocking(move || {
        if exists_no_symlink(&cleanup).unwrap_or(false) {
            let _ = std::fs::remove_dir_all(&cleanup);
        }
    })
    .join()
    .await;
    result
}
