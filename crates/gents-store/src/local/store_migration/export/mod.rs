use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, Mutex};

use defra_core::RequestContext;
use defra_node::Node as EmbeddedNode;
use rapidhash::{HashMapExt, RapidHashMap};
use schema::CollectionVersion;

use super::catalog::Collection;
use super::journal::{
    copy_store_tree_scratch, exists_no_symlink, export_scratch_path, spill_file_path,
};
use super::{Result, StoreMigrationError};
use crate::local::backend_protection::{
    configure_migration_node, migration_worker_count, with_default_pool_held,
    BackendProtectionError,
};
use crate::local::storage_backend::StoreMemory;
use crate::local::store_key::{persistent_builder, StoreKey};
use crate::node_scope::ContextCalls as _;

mod concurrent;
mod custom_policy;
mod custom_schema;
mod custom_schema_fields;
mod custom_schema_lookup;
mod custom_schema_parity;
mod custom_schema_vector;
mod ephemeral;
mod meta;
mod nac_grants;
mod reader;
mod spill;
use concurrent::{export_builtin_collections_concurrent, BuiltinTarget};
pub(crate) use custom_policy::{
    find_matching_policy_yaml_and_counter, policies_structurally_equal, policy_to_yaml,
};
pub(crate) use custom_schema::collection_version_to_sdl;
pub(crate) use custom_schema_lookup::{
    partner_relation_field, validate_custom_schemas, SchemaLookup,
};
pub(crate) use custom_schema_parity::verify_custom_schema_parity;
pub use ephemeral::ToolFileVersion;
pub use meta::DocIndexMeta;
use nac_grants::collect_extra_nac_grants;
use reader::export_custom_rows;
pub(crate) use spill::SpillWriter;
pub use spill::{SpillHandle, SpillStore};

const EXPORT_BATCH_SIZE: usize = 64;

#[derive(Debug, Clone)]
pub struct ExportedDocument {
    pub collection: Collection,
    pub collection_name: String,
    pub old_doc_id: String,
    pub fields_spill: SpillHandle,
    pub meta: DocIndexMeta,
    pub owner_did: Option<identity::Did>,
    pub source_resource: Option<String>,
    pub relationships: Vec<acp::DocumentRelationship>,
    pub export_index: usize,
}

#[derive(Debug, Clone)]
pub struct ExportedCustomDocument {
    pub collection_name: String,
    pub old_doc_id: String,
    pub fields_spill: SpillHandle,
    pub owner_did: Option<identity::Did>,
    pub source_resource: Option<String>,
    pub relationships: Vec<acp::DocumentRelationship>,
}

#[derive(Debug, Clone)]
pub struct ExportedCustomCollection {
    pub schema: CollectionVersion,
    pub docs: Vec<ExportedCustomDocument>,
}

pub struct SourceSnapshot {
    pub nac_owner: identity::Did,
    pub durable_docs: Vec<ExportedDocument>,
    pub custom_collections: Vec<ExportedCustomCollection>,
    pub custom_policies: BTreeMap<String, acp::Policy>,
    pub source_collection_names: RapidHashMap<String, String>,
    pub tool_file_versions: RapidHashMap<String, Vec<ToolFileVersion>>,
    pub source_doc_counts: RapidHashMap<String, usize>,
    pub dropped_collection_counts: RapidHashMap<String, usize>,
    pub extra_nac_grants: RapidHashMap<String, Vec<String>>,
    pub spill: SpillStore,
}

/// Copies `source_data` into a same-filesystem scratch sibling before opening
/// so `source_data` stays byte-identical (no WAL rotation or lock mutation).
pub async fn export_source_snapshot(
    source_data: &Path,
    key: Arc<StoreKey>,
    node_did: &str,
) -> Result<SourceSnapshot> {
    use futures::FutureExt as _;
    let source = source_data.to_path_buf();
    let scratch_path = export_scratch_path(&source);
    let spill_path = spill_file_path(&source);
    let src_copy = source.clone();
    let dst_copy = scratch_path.clone();
    nuclei::task::spawn_blocking(move || -> Result<()> {
        if exists_no_symlink(&dst_copy)? {
            std::fs::remove_dir_all(&dst_copy)?;
        }
        std::fs::create_dir(&dst_copy)?;
        copy_store_tree_scratch(&src_copy, &dst_copy)
    })
    .join()
    .await
    .map_err(|error| StoreMigrationError::Join(error.to_string()))??;

    let node_did = node_did.to_owned();
    let open_path = scratch_path.clone();
    let source_ref = source.clone();
    let exported = with_default_pool_held(
        async move {
            let builder = configure_migration_node(
                persistent_builder(&open_path, &key, StoreMemory::DESKTOP)
                    .map_err(|error| StoreMigrationError::Export(error.to_string()))?,
                "defra-mig-export",
            )
            .with_node_identity_did(node_did.clone())
            .with_node_acp_enabled();
            let node = Arc::new(
                builder
                    .build()
                    .await
                    .map_err(|error| StoreMigrationError::Export(error.to_string()))?,
            );
            let exported = export_from_node(&node, &source_ref, &node_did, &key, spill_path).await;
            let shutdown = node.shutdown().await;
            drop(node);
            let _ = crate::local::home::wait_for_engine_release(&open_path).await;
            if let Err(error) = shutdown {
                tracing::warn!(%error, "closing temporary migration export node");
            }
            exported
        }
        .boxed(),
        |error| StoreMigrationError::Backend(BackendProtectionError::Node(error)),
        |error| StoreMigrationError::Join(error.to_string()),
    )
    .await;

    let cleanup = scratch_path;
    let _ = nuclei::task::spawn_blocking(move || {
        if exists_no_symlink(&cleanup).unwrap_or(false) {
            let _ = std::fs::remove_dir_all(&cleanup);
        }
    })
    .join()
    .await;
    exported
}

async fn export_from_node(
    node: &Arc<EmbeddedNode>,
    source_data: &Path,
    node_did: &str,
    store_key: &StoreKey,
    spill_path: std::path::PathBuf,
) -> Result<SourceSnapshot> {
    let nac_owner = node
        .nac_manager()
        .owner()
        .await
        .ok_or(StoreMigrationError::MissingNacOwner)?;
    if nac_owner.as_str() == node_did {
        return Err(StoreMigrationError::NodeOwnedNac);
    }

    let owner_ctx = RequestContext::default().with_identity(Some(nac_owner.to_string()));
    let collections = node
        .get_collections_as(&owner_ctx, &schema::CollectionSelector::all())
        .await
        .map_err(|error| StoreMigrationError::Export(error.to_string()))?;

    let mut active_by_name: RapidHashMap<String, CollectionVersion> = RapidHashMap::new();
    let mut source_collection_names: RapidHashMap<String, String> = RapidHashMap::new();
    for cv in collections {
        if cv.is_active {
            if !cv.collection_id.is_empty() {
                source_collection_names.insert(cv.collection_id.clone(), cv.name.clone());
            }
            if !cv.version_id.is_empty() {
                source_collection_names.insert(cv.version_id.clone(), cv.name.clone());
            }
            source_collection_names.insert(cv.name.clone(), cv.name.clone());
            active_by_name.insert(cv.name.clone(), cv);
        }
    }

    let mut sorted_names: Vec<String> = active_by_name.keys().cloned().collect();
    sorted_names.sort();
    let source_lookup = SchemaLookup::from_versions(active_by_name.values());

    let mut custom_policies: BTreeMap<String, acp::Policy> = BTreeMap::new();
    let mut custom_names: Vec<String> = Vec::new();
    for name in &sorted_names {
        if Collection::from_sdl_name(name).is_none() {
            if let Some(cv) = active_by_name.get(name) {
                if let Some(policy) = cv.policy.as_ref() {
                    if !custom_policies.contains_key(&policy.id) {
                        if let Some(def) = node
                            .get_dac_policy_as(&owner_ctx, &policy.id)
                            .await
                            .map_err(|error| StoreMigrationError::Export(error.to_string()))?
                        {
                            custom_policies.insert(policy.id.clone(), def);
                        }
                    }
                }
                custom_names.push(name.clone());
            }
        }
    }

    let custom_cv_refs: Vec<&CollectionVersion> = custom_names
        .iter()
        .filter_map(|name| active_by_name.get(name))
        .collect();
    validate_custom_schemas(&custom_cv_refs, &source_lookup, &custom_policies)?;

    let mut source_doc_counts: RapidHashMap<String, usize> = RapidHashMap::new();
    let mut observed_actors: BTreeSet<String> = BTreeSet::new();
    let mut spill = SpillWriter::create(spill_path, store_key)?;
    let mut custom_collections = Vec::new();

    let concurrency = migration_worker_count();
    tracing::info!(
        collections = sorted_names.len(),
        custom_collections = custom_names.len(),
        concurrency,
        "exporting source store collections"
    );

    let mut builtin_targets = Vec::new();
    for (col_order, name) in sorted_names.into_iter().enumerate() {
        let Some(cv) = active_by_name.remove(&name) else {
            continue;
        };
        let Some(collection) = Collection::from_sdl_name(&name) else {
            let custom_idx = 0x8000_0000u32 | (custom_collections.len() as u32);
            let docs = export_custom_rows(
                node,
                &nac_owner,
                &cv,
                custom_idx,
                &mut source_doc_counts,
                &mut observed_actors,
                &mut spill,
            )
            .await?;
            custom_collections.push(ExportedCustomCollection { schema: cv, docs });
            continue;
        };
        builtin_targets.push(BuiltinTarget {
            col_order,
            name,
            collection,
            cv: Arc::new(cv),
        });
    }

    let spill_mutex = Arc::new(Mutex::new(spill));
    let builtin = export_builtin_collections_concurrent(
        node,
        &nac_owner,
        source_data,
        builtin_targets,
        &spill_mutex,
        concurrency,
    )
    .await?;

    source_doc_counts.extend(builtin.source_doc_counts);
    observed_actors.extend(builtin.observed_actors);

    let extra_nac_grants =
        collect_extra_nac_grants(node, &owner_ctx, &nac_owner, node_did, &observed_actors).await?;

    let spill = Arc::try_unwrap(spill_mutex)
        .map_err(|_| {
            StoreMigrationError::Export("spill writer still referenced after export".to_owned())
        })?
        .into_inner()
        .map_err(|_| StoreMigrationError::Export("spill writer mutex poisoned".to_owned()))?
        .finish()?;
    let custom_doc_count: usize = custom_collections.iter().map(|c| c.docs.len()).sum();
    tracing::info!(
        durable_docs = builtin.durable_docs.len(),
        custom_collections = custom_collections.len(),
        custom_docs = custom_doc_count,
        "completed source store export"
    );

    Ok(SourceSnapshot {
        nac_owner,
        durable_docs: builtin.durable_docs,
        custom_collections,
        custom_policies,
        source_collection_names,
        tool_file_versions: builtin.tool_file_versions,
        source_doc_counts,
        dropped_collection_counts: builtin.dropped_collection_counts,
        extra_nac_grants,
        spill,
    })
}
