use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use schema::CollectionVersion;
use serde_json::{Map, Value};

use super::catalog::Collection;
use super::deployment::{
    admit_deployment_migration, inspect_home_deployment, plan_policy_bundle_rotation, ActorClass,
    UnreachableOwnerPolicy,
};
use super::export::{export_source_snapshot, ExportedCustomDocument, ExportedDocument};
use super::manifest::{read_versioned_manifest, ManifestPolicyIds, StoreManifest};
use super::plan::{rc9_upgrade_plan, UpgradeStrategy};
use super::verify::{
    seal_stage_in_order, verification_transition, VerificationTransition, VerifyOutcome,
};
use super::{
    AcpProvider, MigrationPhase, Result, StoreMigrationError, LINEAGE_VERSION,
    STORE_CONTRACT_VERSION,
};
use crate::identity::NodeIdentity;
use crate::local::document_acp::{self, DocumentAcp};
use crate::local::store_compat;
use crate::local::store_key::StoreKey;

mod acp_replay;
mod cid_rewrite;
mod order;
mod ownership;
mod parents;
mod payload_rewrite;
mod phase1;
mod phase1_aux;
mod phase2;
mod remap;
mod rewrite;
mod signatures;
mod stage;
mod verify_probes;

use order::{prepare_replay_batch, topological_sort_docs};
use ownership::{derive_managed_agents, resolve_batch_ownership, resolve_custom_ownership};
use parents::synthesize_parent_links;
use stage::{build_and_probe_stage, StageBuildInput};

#[derive(Clone)]
pub struct MigrationExecutionContext {
    pub store_key: Arc<StoreKey>,
    pub node_identity: Arc<dyn NodeIdentity>,
    pub user_custody_held: bool,
    pub unreachable_owner_policy: UnreachableOwnerPolicy,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedMigrationReport {
    pub from_lineage: u64,
    pub to_lineage: u64,
    pub from_contract: u64,
    pub to_contract: u64,
    pub strategy: UpgradeStrategy,
    pub durable_docs_migrated: usize,
    pub custom_docs_migrated: usize,
    pub extracted_attachments: usize,
    pub phase2_patches_applied: usize,
    pub quarantined_external_docs: usize,
    pub verify_outcome: VerifyOutcome,
}

pub(super) struct DerivedAgentEntry {
    pub(super) identity: Arc<dyn NodeIdentity>,
    pub(super) signer: crate::identity::ManagedAgentSigner,
}

pub(super) struct ResolvedDoc {
    pub(super) doc: ExportedDocument,
    pub(super) owner_did: identity::Did,
    pub(super) actor_class: ActorClass,
}

pub(super) struct ResolvedCustomDoc {
    pub(super) doc: ExportedCustomDocument,
    pub(super) owner_did: identity::Did,
    pub(super) actor_class: ActorClass,
}

pub(super) struct ResolvedCustomCollection {
    pub(super) schema: CollectionVersion,
    pub(super) docs: Vec<ResolvedCustomDoc>,
}

pub(super) struct Phase2Backfill {
    pub(super) collection: Collection,
    pub(super) collection_name: String,
    pub(super) new_doc_id: String,
    pub(super) owner_did: identity::Did,
    pub(super) actor_class: ActorClass,
    pub(super) deferred_fields: Map<String, Value>,
    pub(super) deferred_json: Map<String, Value>,
    pub(super) deferred_json_strings: BTreeMap<String, String>,
}

pub(super) struct PendingAcpRelationship {
    pub(super) collection_name: String,
    pub(super) policy_id: String,
    pub(super) resource_name: String,
    pub(super) new_doc_id: String,
    pub(super) owner_did: identity::Did,
    pub(super) relation: String,
    pub(super) raw_subject: String,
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

    let snapshot =
        export_source_snapshot(source, Arc::clone(&ctx.store_key), ctx.node_identity.did()).await?;

    let derived_agents = derive_managed_agents(&snapshot, ctx.node_identity.as_ref())?;
    let (mut resolved_docs, quarantined_durable) = resolve_batch_ownership(
        snapshot.durable_docs,
        &snapshot.nac_owner,
        ctx.node_identity.did(),
        &derived_agents,
        ctx.user_custody_held,
        ctx.unreachable_owner_policy,
    )?;
    let (resolved_custom, quarantined_custom) = resolve_custom_ownership(
        snapshot.custom_collections,
        &snapshot.nac_owner,
        ctx.node_identity.did(),
        &derived_agents,
        ctx.user_custody_held,
        ctx.unreachable_owner_policy,
    )?;

    synthesize_parent_links(&mut resolved_docs, &plan)?;
    let (ordered_docs, extracted_attachments) =
        prepare_replay_batch(resolved_docs, &plan, &snapshot.nac_owner)?;
    let ordered_docs = topological_sort_docs(ordered_docs)?;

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
            nac_owner: &snapshot.nac_owner,
            extra_nac_grants: &snapshot.extra_nac_grants,
            ordered_docs: &ordered_docs,
            custom_collections: &resolved_custom,
            extracted_attachments: &extracted_attachments,
            tool_file_versions: &snapshot.tool_file_versions,
            derived_agents: &derived_agents,
            ctx,
            connection: &connection,
            target_ids,
        })
        .await?;

    if !checks.pre_seal_passed() {
        let wipe = stage.to_path_buf();
        let _ = nuclei::task::spawn_blocking(move || {
            if wipe.exists() {
                let _ = std::fs::remove_dir_all(&wipe);
            }
        })
        .join()
        .await;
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
            durable_docs_migrated: ordered_docs.len(),
            custom_docs_migrated,
            extracted_attachments: inserted_attachments,
            phase2_patches_applied: phase2_count,
            quarantined_external_docs: quarantined_durable + quarantined_custom,
            verify_outcome: outcome,
        }),
        VerificationTransition::AbortKeepSource | VerificationTransition::Refuse => {
            let wipe = stage.to_path_buf();
            let _ = nuclei::task::spawn_blocking(move || {
                if wipe.exists() {
                    let _ = std::fs::remove_dir_all(&wipe);
                }
            })
            .join()
            .await;
            Err(StoreMigrationError::VerificationFailed(outcome))
        }
    }
}
