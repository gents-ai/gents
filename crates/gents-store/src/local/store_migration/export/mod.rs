use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use defra_core::RequestContext;
use defra_node::Node as EmbeddedNode;
use rapidhash::{HashMapExt, RapidHashMap};
use schema::CollectionVersion;

use super::catalog::{collection_disposition, Collection, CollectionDisposition};
use super::journal::{
    copy_store_tree_scratch, exists_no_symlink, export_scratch_path, spill_file_path,
};
use super::{Result, StoreMigrationError};
use crate::local::backend_protection::{
    configure_temporary_node, with_default_pool_held, BackendProtectionError,
};
use crate::local::storage_backend::StoreMemory;
use crate::local::store_key::{persistent_builder, StoreKey};
use crate::node_scope::ContextCalls as _;

mod custom_policy;
mod custom_schema;
mod meta;
mod nac_grants;
mod reader;
mod spill;
pub(crate) use custom_policy::{find_matching_policy_counter, policy_to_yaml};
pub(crate) use custom_schema::collection_version_to_sdl;
pub use custom_schema::ToolFileVersion;
pub use meta::DocIndexMeta;
use nac_grants::{collect_extra_nac_grants, harvest_actor_dids};
use reader::{fetch_row_chunk, list_collection_doc_ids, read_doc_acp, selectable_field_names};
use spill::SpillWriter;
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
    pub tool_file_versions: RapidHashMap<String, Vec<ToolFileVersion>>,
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
            let builder = configure_temporary_node(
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
            let exported = export_from_node(&node, &source_ref, &node_did, spill_path).await;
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
    for cv in collections {
        if cv.is_active {
            active_by_name.insert(cv.name.clone(), cv);
        }
    }

    let mut state = ExportState {
        durable_docs: Vec::new(),
        tool_file_versions: RapidHashMap::new(),
        observed_actors: BTreeSet::new(),
        export_index: 0,
        spill: SpillWriter::create(spill_path)?,
    };
    let mut custom_collections = Vec::new();
    let mut custom_policies: BTreeMap<String, acp::Policy> = BTreeMap::new();
    let mut dropped_collection_counts: RapidHashMap<String, usize> = RapidHashMap::new();

    let mut sorted_names: Vec<String> = active_by_name.keys().cloned().collect();
    sorted_names.sort();
    tracing::info!(
        collections = sorted_names.len(),
        "exporting source store collections"
    );

    for name in sorted_names {
        let Some(cv) = active_by_name.get(&name) else {
            continue;
        };
        let Some(collection) = Collection::from_sdl_name(&name) else {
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
            let docs = export_custom_rows(
                node,
                &nac_owner,
                cv,
                &mut state.observed_actors,
                &mut state.spill,
            )
            .await?;
            custom_collections.push(ExportedCustomCollection {
                schema: cv.clone(),
                docs,
            });
            continue;
        };
        match collection_disposition(collection) {
            CollectionDisposition::Durable => {
                export_collection_rows(node, &nac_owner, collection, cv, &mut state).await?;
            }
            CollectionDisposition::EphemeralDrop => {
                let count = custom_schema::check_unsettled_ephemeral(
                    node,
                    &nac_owner,
                    source_data,
                    collection,
                    cv,
                )
                .await?;
                dropped_collection_counts.insert(name, count);
            }
            CollectionDisposition::ReindexableDrop | CollectionDisposition::RetiredDrop => {
                let ids = list_collection_doc_ids(node, &nac_owner, &cv.name).await?;
                dropped_collection_counts.insert(name, ids.len());
            }
        }
    }

    let extra_nac_grants = collect_extra_nac_grants(
        node,
        &owner_ctx,
        &nac_owner,
        node_did,
        &state.observed_actors,
    )
    .await?;

    let spill = state.spill.finish()?;
    let custom_doc_count: usize = custom_collections.iter().map(|c| c.docs.len()).sum();
    tracing::info!(
        durable_docs = state.durable_docs.len(),
        custom_collections = custom_collections.len(),
        custom_docs = custom_doc_count,
        "completed source store export"
    );

    Ok(SourceSnapshot {
        nac_owner,
        durable_docs: state.durable_docs,
        custom_collections,
        custom_policies,
        tool_file_versions: state.tool_file_versions,
        dropped_collection_counts,
        extra_nac_grants,
        spill,
    })
}

struct ExportState {
    durable_docs: Vec<ExportedDocument>,
    tool_file_versions: RapidHashMap<String, Vec<ToolFileVersion>>,
    observed_actors: BTreeSet<String>,
    export_index: usize,
    spill: SpillWriter,
}

async fn export_collection_rows(
    node: &Arc<EmbeddedNode>,
    nac_owner: &identity::Did,
    collection: Collection,
    cv: &CollectionVersion,
    state: &mut ExportState,
) -> Result<()> {
    let doc_ids = list_collection_doc_ids(node, nac_owner, &cv.name).await?;
    if doc_ids.is_empty() {
        return Ok(());
    }
    let selection = selectable_field_names(cv).join(" ");
    let query = format!(
        "query($ids: [ID!]) {{ {}(docID: $ids) {{ {selection} }} }}",
        cv.name
    );
    let acp = node.document_acp();

    for chunk in doc_ids.chunks(EXPORT_BATCH_SIZE) {
        let rows = fetch_row_chunk(node, nac_owner, &cv.name, &query, chunk).await?;
        for (old_doc_id, fields) in rows {
            let (owner_did, source_resource, relationships) =
                read_doc_acp(acp.as_ref(), nac_owner, cv, &old_doc_id).await?;
            harvest_actor_dids(
                &fields,
                &owner_did,
                &relationships,
                &mut state.observed_actors,
            );
            let meta = DocIndexMeta::from_fields(collection, &fields);
            let fields_spill = state.spill.append_fields(&fields)?;
            drop(fields);
            if collection == Collection::ToolFileContent {
                let versions = custom_schema::export_tool_file_versions(
                    node,
                    nac_owner,
                    &cv.name,
                    &old_doc_id,
                    &mut state.spill,
                )
                .await?;
                state
                    .tool_file_versions
                    .insert(old_doc_id.clone(), versions);
            }
            state.durable_docs.push(ExportedDocument {
                collection,
                collection_name: cv.name.clone(),
                old_doc_id,
                fields_spill,
                meta,
                owner_did,
                source_resource,
                relationships,
                export_index: state.export_index,
            });
            state.export_index += 1;
        }
    }
    Ok(())
}

async fn export_custom_rows(
    node: &Arc<EmbeddedNode>,
    nac_owner: &identity::Did,
    cv: &CollectionVersion,
    observed_actors: &mut BTreeSet<String>,
    spill: &mut SpillWriter,
) -> Result<Vec<ExportedCustomDocument>> {
    let doc_ids = list_collection_doc_ids(node, nac_owner, &cv.name).await?;
    if doc_ids.is_empty() {
        return Ok(Vec::new());
    }
    let selection = selectable_field_names(cv).join(" ");
    let query = format!(
        "query($ids: [ID!]) {{ {}(docID: $ids) {{ {selection} }} }}",
        cv.name
    );
    let acp = node.document_acp();
    let mut docs = Vec::with_capacity(doc_ids.len());

    for chunk in doc_ids.chunks(EXPORT_BATCH_SIZE) {
        let rows = fetch_row_chunk(node, nac_owner, &cv.name, &query, chunk).await?;
        for (old_doc_id, fields) in rows {
            let (owner_did, source_resource, relationships) =
                read_doc_acp(acp.as_ref(), nac_owner, cv, &old_doc_id).await?;
            harvest_actor_dids(&fields, &owner_did, &relationships, observed_actors);
            let fields_spill = spill.append_fields(&fields)?;
            docs.push(ExportedCustomDocument {
                collection_name: cv.name.clone(),
                old_doc_id,
                fields_spill,
                owner_did,
                source_resource,
                relationships,
            });
        }
    }
    Ok(docs)
}
