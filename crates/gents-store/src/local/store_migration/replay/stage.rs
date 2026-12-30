use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use futures::FutureExt as _;
use gents_protocol::schemas::HomePolicyIds;
use rapidhash::RapidHashMap;

use super::ownership::{grant_target_nac, load_target_schemas, revoke_temp_migration_nac};
use super::phase1::{execute_phase1_replay, Phase1Context};
use super::phase2::execute_phase2_backfill;
use super::verify_probes::{run_pre_seal_verification, VerificationInput};
use super::{DerivedAgentEntry, MigrationExecutionContext, ResolvedCustomCollection, ResolvedDoc};
use crate::local::backend_protection::{
    configure_migration_node, migration_regolith_options, with_default_pool_held,
    BackendProtectionError,
};
use crate::local::document_acp::{self, VeraConnection};
use crate::local::storage_backend::StoreMemory;
use crate::local::store_key::persistent_builder;
use crate::local::store_migration::attachments::ExtractedAttachment;
use crate::local::store_migration::catalog::Collection;
use crate::local::store_migration::deployment::ActorClass;
use crate::local::store_migration::export::{SpillStore, ToolFileVersion};
use crate::local::store_migration::fs_ops::sync_tree;
use crate::local::store_migration::manifest::LegacyStoreManifest;
use crate::local::store_migration::verify::VerifyChecks;
use crate::local::store_migration::{AcpProvider, Result, StoreMigrationError};

/// Capability token proving the caller holds an isolated Local-ACP staged
/// migration node; constructible solely inside this module.
#[derive(Clone, Copy)]
pub(crate) struct StagedMigrationWriteCap(());

impl StagedMigrationWriteCap {
    fn new() -> Self {
        Self(())
    }
}

pub(super) struct StageBuildInput<'a> {
    pub(super) stage: &'a Path,
    pub(super) manifest: &'a LegacyStoreManifest,
    pub(super) provider: AcpProvider,
    pub(super) nac_owner: &'a identity::Did,
    pub(super) source_doc_counts: &'a RapidHashMap<String, usize>,
    pub(super) quarantined_counts: &'a RapidHashMap<String, usize>,
    pub(super) extra_nac_grants: &'a RapidHashMap<String, Vec<String>>,
    pub(super) ordered_docs: Vec<ResolvedDoc>,
    pub(super) custom_collections: &'a [ResolvedCustomCollection],
    pub(super) custom_policies: &'a BTreeMap<String, acp::Policy>,
    pub(super) source_collection_names: &'a RapidHashMap<String, String>,
    pub(super) extracted_attachments: &'a [ExtractedAttachment],
    pub(super) tool_file_versions: &'a RapidHashMap<String, Vec<ToolFileVersion>>,
    pub(super) derived_agents: Arc<RapidHashMap<String, DerivedAgentEntry>>,
    pub(super) spill: Arc<SpillStore>,
    pub(super) ctx: &'a MigrationExecutionContext,
    pub(super) connection: &'a VeraConnection,
    pub(super) target_ids: &'static HomePolicyIds,
}

fn compute_independent_expected_counts(
    source_doc_counts: &RapidHashMap<String, usize>,
    quarantined_counts: &RapidHashMap<String, usize>,
    replayed_durable_counts: &BTreeMap<String, usize>,
    custom_collections: &[ResolvedCustomCollection],
    inserted_attachments: usize,
) -> Result<BTreeMap<String, usize>> {
    let mut expected: BTreeMap<String, usize> = BTreeMap::new();
    for (col_name, &source_count) in source_doc_counts {
        let quarantined = quarantined_counts.get(col_name).copied().unwrap_or(0);
        let surviving = source_count.checked_sub(quarantined).ok_or_else(|| {
            StoreMigrationError::Replay(format!(
                "quarantined count {quarantined} exceeds source count {source_count} for {col_name}"
            ))
        })?;
        expected.insert(col_name.clone(), surviving);
    }

    let mut replayed = replayed_durable_counts.clone();
    for col in custom_collections {
        replayed.insert(col.schema.name.clone(), col.docs.len());
    }
    for (col_name, &exp) in &expected {
        let got = replayed.get(col_name).copied().unwrap_or(0);
        if got != exp {
            return Err(StoreMigrationError::Replay(format!(
                "export-to-replay count mismatch for {col_name}: source expected {exp}, replay batch has {got}"
            )));
        }
    }
    for (col_name, &got) in &replayed {
        if !expected.contains_key(col_name) && got > 0 {
            return Err(StoreMigrationError::Replay(format!(
                "replay batch contains unexpected collection {col_name} ({got} docs) absent from source counts"
            )));
        }
    }
    if inserted_attachments > 0 {
        *expected.entry("Attachment".to_owned()).or_default() += inserted_attachments;
    }
    Ok(expected)
}

fn collect_external_owners(
    ordered_docs: &[ResolvedDoc],
    custom_collections: &[ResolvedCustomCollection],
) -> BTreeSet<String> {
    let mut owners = BTreeSet::new();
    for entry in ordered_docs {
        if entry.actor_class == ActorClass::ExternalActor {
            owners.insert(entry.owner_did.as_str().to_owned());
        }
    }
    for col in custom_collections {
        for doc in &col.docs {
            if doc.actor_class == ActorClass::ExternalActor {
                owners.insert(doc.owner_did.as_str().to_owned());
            }
        }
    }
    owners
}

pub(super) async fn build_and_probe_stage(
    input: StageBuildInput<'_>,
) -> Result<(VerifyChecks, usize, usize, Option<document_acp::Deployment>)> {
    let stage_path = input.stage.to_path_buf();
    let sync_path = stage_path.clone();
    let key = Arc::clone(&input.ctx.store_key);
    let node_identity = Arc::clone(&input.ctx.node_identity);
    let node_did = node_identity.did().to_owned();
    let nac_owner_clone = input.nac_owner.clone();
    let document_acp = input.manifest.document_acp;
    let from_lineage = input.manifest.lineage;
    let provider = input.provider;
    let write_cap = (provider == AcpProvider::Local).then(StagedMigrationWriteCap::new);
    let source_policy_ids = input.manifest.policy_ids.clone();
    let connection = input.connection.clone();
    let target_ids = input.target_ids;
    let source_doc_counts = input.source_doc_counts;
    let quarantined_counts = input.quarantined_counts;
    let extra_nac_grants = input.extra_nac_grants;
    let ordered_docs = input.ordered_docs;
    let custom_collections = input.custom_collections;
    let custom_policies = input.custom_policies;
    let source_collection_names = input.source_collection_names;
    let extracted_attachments = input.extracted_attachments;
    let tool_file_versions = input.tool_file_versions;
    let derived_agents = input.derived_agents;
    let spill = input.spill;
    let external_owners = collect_external_owners(&ordered_docs, custom_collections);
    let mut replayed_durable_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut expected_agents = rapidhash::RapidHashSet::default();
    for entry in &ordered_docs {
        *replayed_durable_counts
            .entry(entry.doc.collection.sdl_name().to_owned())
            .or_default() += 1;
        if entry.doc.collection == Collection::Agent {
            if let Some(did) = entry.doc.meta.get("agent_did") {
                expected_agents.insert(did.to_owned());
            }
        }
    }

    let outcome = with_default_pool_held(
        async move {
            let builder = configure_migration_node(
                persistent_builder(&stage_path, &key, StoreMemory::SERVER)
                    .map_err(|error| StoreMigrationError::Replay(error.to_string()))?,
                "defra-mig-stage",
            )
            .with_regolith_options(migration_regolith_options())
            .with_storage_durability(storage::backends::DurabilityMode::Eventual)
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

                let temp_grants = grant_target_nac(
                    &staged,
                    &nac_owner_clone,
                    &node_did,
                    &derived_agents,
                    extra_nac_grants,
                    &external_owners,
                )
                .await?;

                crate::schema::ensure_runtime_schemas(&staged)
                    .await
                    .map_err(|error| StoreMigrationError::Replay(error.to_string()))?;

                let mut target_schemas = load_target_schemas(&staged, &nac_owner_clone).await?;

                let mut p1_ctx = Phase1Context {
                    staged: &staged,
                    from_lineage,
                    provider,
                    write_cap,
                    nac_owner: &nac_owner_clone,
                    node_identity: &node_identity,
                    source_policy_ids: &source_policy_ids,
                    custom_policies,
                    source_collection_names,
                    derived_agents: &derived_agents,
                    target_schemas: &mut target_schemas,
                    target_ids,
                    tool_file_versions,
                    spill: &spill,
                };
                let p1 = execute_phase1_replay(
                    &mut p1_ctx,
                    ordered_docs,
                    custom_collections,
                    extracted_attachments,
                )
                .await?;

                let target_schemas = Arc::new(target_schemas);
                let phase2_count = execute_phase2_backfill(
                    &staged,
                    provider,
                    write_cap,
                    &nac_owner_clone,
                    p1.phase2_items,
                    p1.pending_acp,
                    p1.event_source_cursors,
                    &p1.remap,
                    &derived_agents,
                )
                .await?;

                revoke_temp_migration_nac(&staged, &nac_owner_clone, &temp_grants).await?;

                let expected_counts = compute_independent_expected_counts(
                    source_doc_counts,
                    quarantined_counts,
                    &replayed_durable_counts,
                    custom_collections,
                    p1.inserted_attachments,
                )?;
                let checks = run_pre_seal_verification(&VerificationInput {
                    staged: &staged,
                    from_lineage,
                    nac_owner: &nac_owner_clone,
                    node_did: &node_did,
                    acp_verify_entries: &p1.acp_verify_entries,
                    expected_agents: &expected_agents,
                    custom_collections,
                    expected_counts: &expected_counts,
                    extra_nac_grants,
                    external_owners: &external_owners,
                    remap: &p1.remap,
                    target_schemas: &target_schemas,
                    target_ids,
                })
                .await?;

                Ok((checks, phase2_count, p1.inserted_attachments, deployment))
            }
            .await;

            let shutdown = staged.shutdown().await;
            drop(staged);
            let release = crate::local::home::wait_for_engine_release(&stage_path).await;
            match (run_result, shutdown, release) {
                (Err(err), _, _) => Err(err),
                (Ok(_), Err(err), _) => Err(StoreMigrationError::Replay(format!(
                    "shutting down staged migration node: {err}"
                ))),
                (Ok(_), Ok(()), Err(err)) => Err(StoreMigrationError::Replay(format!(
                    "waiting for staged migration engine release: {err}"
                ))),
                (Ok(ok), Ok(()), Ok(())) => Ok(ok),
            }
        }
        .boxed(),
        |error| StoreMigrationError::Backend(BackendProtectionError::Node(error)),
        |error| StoreMigrationError::Join(error.to_string()),
    )
    .await?;

    nuclei::task::spawn_blocking(move || sync_tree(&sync_path))
        .join()
        .await
        .map_err(|error| StoreMigrationError::Join(error.to_string()))??;

    Ok(outcome)
}
