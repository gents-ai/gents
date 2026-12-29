use std::path::Path;
use std::sync::Arc;

use futures::FutureExt as _;
use gents_protocol::schemas::HomePolicyIds;
use rapidhash::RapidHashMap;
use serde_json::{Map, Value};

use super::attachments::ExtractedAttachment;
use super::deployment::{
    admit_deployment_migration, inspect_home_deployment, plan_policy_bundle_rotation, ActorClass,
    UnreachableOwnerPolicy,
};
use super::export::{export_source_snapshot, ExportedDocument};
use super::manifest::{
    read_versioned_manifest, LegacyStoreManifest, ManifestPolicyIds, StoreManifest,
};
use super::plan::{rc9_upgrade_plan, UpgradeStrategy};
use super::verify::{
    seal_stage_in_order, verification_transition, VerificationTransition, VerifyChecks,
    VerifyOutcome,
};
use super::{
    AcpProvider, MigrationPhase, Result, StoreMigrationError, LINEAGE_VERSION,
    STORE_CONTRACT_VERSION,
};
use crate::identity::NodeIdentity;
use crate::local::backend_protection::{
    configure_temporary_node, with_default_pool_held, BackendProtectionError,
};
use crate::local::document_acp::{self, DocumentAcp, VeraConnection};
use crate::local::storage_backend::StoreMemory;
use crate::local::store_compat;
use crate::local::store_key::{persistent_builder, StoreKey};

mod order;
mod ownership;
mod phase1;
mod phase2;
mod rewrite;

use order::{prepare_replay_batch, synthesize_parent_links, topological_sort_docs};
use ownership::{
    derive_managed_agents, grant_target_nac, load_target_schemas, resolve_batch_ownership,
};
use phase1::execute_phase1_replay;
use phase2::{execute_phase2_backfill, run_pre_seal_verification};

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
    pub extracted_attachments: usize,
    pub phase2_patches_applied: usize,
    pub quarantined_external_docs: usize,
    pub verify_outcome: VerifyOutcome,
}

pub(super) struct DerivedAgentEntry {
    pub(super) signer: crate::identity::ManagedAgentSigner,
}

pub(super) struct ResolvedDoc {
    pub(super) doc: ExportedDocument,
    pub(super) owner_did: identity::Did,
    pub(super) actor_class: ActorClass,
}

pub(super) struct Phase2Backfill {
    pub(super) collection_name: String,
    pub(super) new_doc_id: String,
    pub(super) owner_did: identity::Did,
    pub(super) actor_class: ActorClass,
    pub(super) deferred_fields: Map<String, Value>,
    pub(super) deferred_terminal_output: Option<Value>,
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

    let _policy_rotation = plan_policy_bundle_rotation(
        requested_provider,
        plan.policy_plan.rebind_collections,
        false,
        false,
        plan.policy_plan.rebind_collections,
        manifest.has_legacy_mailbox_policy() || plan.drops_retired_collections,
        false,
    );

    let snapshot =
        export_source_snapshot(source, Arc::clone(&ctx.store_key), ctx.node_identity.did()).await?;

    let derived_agents = derive_managed_agents(&snapshot, ctx.node_identity.as_ref())?;
    let (resolved_docs, quarantined) = resolve_batch_ownership(
        snapshot.durable_docs,
        &snapshot.nac_owner,
        ctx.node_identity.did(),
        &derived_agents,
        ctx.user_custody_held,
        ctx.unreachable_owner_policy,
    )?;

    let (mut ordered_docs, extracted_attachments) =
        prepare_replay_batch(resolved_docs, &plan, &snapshot.nac_owner)?;
    synthesize_parent_links(&mut ordered_docs, &plan);
    let ordered_docs = topological_sort_docs(ordered_docs)?;

    let connection = observed_dep
        .recorded
        .as_ref()
        .map(|dep| dep.connection.clone())
        .unwrap_or_default();
    let target_ids = document_acp::policy_ids_for_connection(
        (manifest.document_acp == DocumentAcp::Vera).then_some(&connection),
    );

    let (mut checks, phase2_count, deployment_to_record) = build_and_probe_stage(
        stage,
        &manifest,
        &snapshot.nac_owner,
        &snapshot.extra_nac_grants,
        &ordered_docs,
        &extracted_attachments,
        &derived_agents,
        ctx,
        &connection,
        target_ids,
    )
    .await?;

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
    match verification_transition(MigrationPhase::Staging, outcome) {
        VerificationTransition::AdvanceToVerified => Ok(StagedMigrationReport {
            from_lineage: manifest.lineage,
            to_lineage: LINEAGE_VERSION,
            from_contract: u64::from(manifest.contract_version),
            to_contract: u64::from(STORE_CONTRACT_VERSION),
            strategy: plan.strategy,
            durable_docs_migrated: ordered_docs.len(),
            extracted_attachments: extracted_attachments.len(),
            phase2_patches_applied: phase2_count,
            quarantined_external_docs: quarantined,
            verify_outcome: outcome,
        }),
        VerificationTransition::AbortKeepSource | VerificationTransition::Refuse => {
            if stage.exists() {
                let _ = std::fs::remove_dir_all(stage);
            }
            Err(StoreMigrationError::VerificationFailed(outcome))
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn build_and_probe_stage(
    stage: &Path,
    manifest: &LegacyStoreManifest,
    nac_owner: &identity::Did,
    extra_nac_grants: &RapidHashMap<String, Vec<String>>,
    ordered_docs: &[ResolvedDoc],
    extracted_attachments: &[ExtractedAttachment],
    derived_agents: &RapidHashMap<String, DerivedAgentEntry>,
    ctx: &MigrationExecutionContext,
    connection: &VeraConnection,
    target_ids: &'static HomePolicyIds,
) -> Result<(VerifyChecks, usize, Option<document_acp::Deployment>)> {
    let stage_path = stage.to_path_buf();
    let key = Arc::clone(&ctx.store_key);
    let node_identity = Arc::clone(&ctx.node_identity);
    let node_did = node_identity.did().to_owned();
    let nac_owner_clone = nac_owner.clone();
    let document_acp = manifest.document_acp;
    let connection = connection.clone();

    with_default_pool_held(
        async move {
            let builder = configure_temporary_node(
                persistent_builder(&stage_path, &key, StoreMemory::SERVER)
                    .map_err(|error| StoreMigrationError::Replay(error.to_string()))?,
                "defra-mig-stage",
            )
            .with_storage_durability(storage::backends::DurabilityMode::Immediate)
            .with_node_identity_did(node_did.clone())
            .with_node_acp_owner(nac_owner_clone.as_str());

            let (builder, new_device) = document_acp::configure_fresh_with_bulletin(
                builder,
                &stage_path,
                &key,
                document_acp,
                &node_identity,
                &connection,
                false,
            )
            .await
            .map_err(|error| StoreMigrationError::Replay(error.to_string()))?;

            let staged = Arc::new(
                builder
                    .build()
                    .await
                    .map_err(|error| StoreMigrationError::Replay(error.to_string()))?,
            );

            let run_result: Result<_> = async {
                crate::node_extension::attach_all(
                    &staged,
                    &crate::node_extension::Extensions::of(Arc::new(document_acp::BoundPolicyIds(
                        target_ids,
                    ))),
                )
                .map_err(|error| StoreMigrationError::Replay(error.to_string()))?;
                crate::subscription_source::attach_local_auth_rev(&staged);

                let deployment = document_acp::created(
                    &staged,
                    document_acp,
                    &connection,
                    &stage_path,
                    &key,
                    new_device,
                )
                .await
                .map_err(|error| StoreMigrationError::Replay(error.to_string()))?;

                grant_target_nac(
                    &staged,
                    &nac_owner_clone,
                    &node_did,
                    derived_agents,
                    extra_nac_grants,
                )
                .await?;

                crate::schema::ensure_runtime_schemas(&staged)
                    .await
                    .map_err(|error| StoreMigrationError::Replay(error.to_string()))?;

                let target_schemas = load_target_schemas(&staged, &nac_owner_clone).await?;

                let (remap, phase2_items, expected_counts) = execute_phase1_replay(
                    &staged,
                    ordered_docs,
                    extracted_attachments,
                    derived_agents,
                    &target_schemas,
                    target_ids,
                )
                .await?;

                let phase2_count =
                    execute_phase2_backfill(&staged, phase2_items, &remap, derived_agents).await?;

                let checks = run_pre_seal_verification(
                    &staged,
                    &nac_owner_clone,
                    &node_did,
                    ordered_docs,
                    &expected_counts,
                    target_ids,
                )
                .await?;

                Ok((checks, phase2_count, deployment))
            }
            .await;

            let shutdown = staged.shutdown().await;
            drop(staged);
            let _ = crate::local::home::wait_for_engine_release(&stage_path).await;
            if let Err(error) = shutdown {
                tracing::warn!(%error, "closing temporary migration stage node");
            }
            run_result
        }
        .boxed(),
        |error| StoreMigrationError::Replay(BackendProtectionError::Node(error).to_string()),
        |error| StoreMigrationError::Join(error.to_string()),
    )
    .await
}
