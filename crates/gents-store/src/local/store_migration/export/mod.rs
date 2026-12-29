use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use defra_core::RequestContext;
use defra_node::Node as EmbeddedNode;
use rapidhash::{HashMapExt, HashSetExt, RapidHashMap, RapidHashSet};
use schema::{CollectionVersion, FieldKind, ScalarKind};
use serde_json::{Map, Value};

use super::catalog::{collection_disposition, Collection, CollectionDisposition};
use super::journal::{copy_store_tree_scratch, exists_no_symlink, export_scratch_path};
use super::{Result, StoreMigrationError};
use crate::config_client::ConfigAccess;
use crate::local::backend_protection::{
    configure_temporary_node, with_default_pool_held, BackendProtectionError,
};
use crate::local::storage_backend::StoreMemory;
use crate::local::store_key::{persistent_builder, StoreKey};
use crate::node_scope::ContextCalls as _;

mod custom_schema;
mod nac_grants;
pub(crate) use custom_schema::collection_version_to_sdl;
pub use custom_schema::ToolFileVersion;
use nac_grants::{collect_extra_nac_grants, harvest_actor_dids};

#[derive(Debug, Clone)]
pub struct ExportedDocument {
    pub collection: Collection,
    pub collection_name: String,
    pub old_doc_id: String,
    pub fields: Map<String, Value>,
    pub owner_did: Option<identity::Did>,
    pub source_resource: Option<String>,
    pub relationships: Vec<acp::DocumentRelationship>,
    pub export_index: usize,
}

#[derive(Debug, Clone)]
pub struct ExportedCustomDocument {
    pub collection_name: String,
    pub old_doc_id: String,
    pub fields: Map<String, Value>,
    pub owner_did: Option<identity::Did>,
    pub source_resource: Option<String>,
    pub relationships: Vec<acp::DocumentRelationship>,
}

#[derive(Debug, Clone)]
pub struct ExportedCustomCollection {
    pub schema: CollectionVersion,
    pub docs: Vec<ExportedCustomDocument>,
}

#[derive(Debug, Clone)]
pub struct SourceSnapshot {
    pub nac_owner: identity::Did,
    pub durable_docs: Vec<ExportedDocument>,
    pub custom_collections: Vec<ExportedCustomCollection>,
    pub tool_file_versions: RapidHashMap<String, Vec<ToolFileVersion>>,
    pub dropped_collection_counts: RapidHashMap<String, usize>,
    pub extra_nac_grants: RapidHashMap<String, Vec<String>>,
}

pub(crate) fn selectable_field_names(cv: &CollectionVersion) -> Vec<String> {
    let mut names = Vec::new();
    let mut seen = RapidHashSet::new();
    names.push("_docID".to_owned());
    seen.insert("_docID".to_owned());
    for field in &cv.fields {
        if field.name == "_version" || field.name == "_docID" {
            continue;
        }
        match field.kind {
            FieldKind::Scalar(ScalarKind::None) => continue,
            FieldKind::Scalar(_) | FieldKind::ScalarArray(_) => {
                if seen.insert(field.name.clone()) {
                    names.push(field.name.clone());
                }
            }
            _ => continue,
        }
    }
    names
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
                persistent_builder(&open_path, &key, StoreMemory::SERVER)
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
            let exported = export_from_node(&node, &source_ref, &node_did).await;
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
    };
    let mut custom_collections = Vec::new();
    let mut dropped_collection_counts: RapidHashMap<String, usize> = RapidHashMap::new();

    let mut sorted_names: Vec<String> = active_by_name.keys().cloned().collect();
    sorted_names.sort();

    for name in sorted_names {
        let Some(cv) = active_by_name.get(&name) else {
            continue;
        };
        let Some(collection) = Collection::from_sdl_name(&name) else {
            let docs = export_custom_rows(node, &nac_owner, cv, &mut state.observed_actors).await?;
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
                let query = format!("{{ {} {{ _docID }} }}", cv.name);
                let resp = ConfigAccess::read_local_as_nac_owner(
                    node,
                    &nac_owner,
                    &query,
                    "store_migration.count_dropped",
                )
                .await
                .map_err(|error| StoreMigrationError::Export(error.to_string()))?;
                let count =
                    gents_protocol::graphql::graphql_rows_from_response(&resp, &cv.name).len();
                dropped_collection_counts.insert(name, count);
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

    Ok(SourceSnapshot {
        nac_owner,
        durable_docs: state.durable_docs,
        custom_collections,
        tool_file_versions: state.tool_file_versions,
        dropped_collection_counts,
        extra_nac_grants,
    })
}

struct ExportState {
    durable_docs: Vec<ExportedDocument>,
    tool_file_versions: RapidHashMap<String, Vec<ToolFileVersion>>,
    observed_actors: BTreeSet<String>,
    export_index: usize,
}

async fn export_collection_rows(
    node: &Arc<EmbeddedNode>,
    nac_owner: &identity::Did,
    collection: Collection,
    cv: &CollectionVersion,
    state: &mut ExportState,
) -> Result<()> {
    let rows = read_all_rows(node, nac_owner, cv).await?;
    for (old_doc_id, fields, owner_did, source_resource, relationships) in rows {
        harvest_actor_dids(
            &fields,
            &owner_did,
            &relationships,
            &mut state.observed_actors,
        );
        if collection == Collection::ToolFileContent {
            let versions =
                custom_schema::export_tool_file_versions(node, nac_owner, &cv.name, &old_doc_id)
                    .await?;
            state
                .tool_file_versions
                .insert(old_doc_id.clone(), versions);
        }
        state.durable_docs.push(ExportedDocument {
            collection,
            collection_name: cv.name.clone(),
            old_doc_id,
            fields,
            owner_did,
            source_resource,
            relationships,
            export_index: state.export_index,
        });
        state.export_index += 1;
    }
    Ok(())
}

async fn export_custom_rows(
    node: &Arc<EmbeddedNode>,
    nac_owner: &identity::Did,
    cv: &CollectionVersion,
    observed_actors: &mut BTreeSet<String>,
) -> Result<Vec<ExportedCustomDocument>> {
    let rows = read_all_rows(node, nac_owner, cv).await?;
    let mut docs = Vec::with_capacity(rows.len());
    for (old_doc_id, fields, owner_did, source_resource, relationships) in rows {
        harvest_actor_dids(&fields, &owner_did, &relationships, observed_actors);
        docs.push(ExportedCustomDocument {
            collection_name: cv.name.clone(),
            old_doc_id,
            fields,
            owner_did,
            source_resource,
            relationships,
        });
    }
    Ok(docs)
}

type ExportedRowTuple = (
    String,
    Map<String, Value>,
    Option<identity::Did>,
    Option<String>,
    Vec<acp::DocumentRelationship>,
);

async fn read_all_rows(
    node: &Arc<EmbeddedNode>,
    nac_owner: &identity::Did,
    cv: &CollectionVersion,
) -> Result<Vec<ExportedRowTuple>> {
    let selection = selectable_field_names(cv).join(" ");
    let query = format!("{{ {} {{ {} }} }}", cv.name, selection);
    let response =
        ConfigAccess::read_local_as_nac_owner(node, nac_owner, &query, "store_migration.export")
            .await
            .map_err(|error| StoreMigrationError::Export(error.to_string()))?;
    let rows = gents_protocol::graphql::graphql_rows_from_response(&response, &cv.name);
    let acp = node.document_acp();
    let mut out = Vec::with_capacity(rows.len());

    for row in rows {
        let Some(obj) = row.as_object() else {
            continue;
        };
        let Some(old_doc_id) = obj.get("_docID").and_then(Value::as_str) else {
            continue;
        };
        let mut fields = obj.clone();
        fields.remove("_docID");

        let (owner_did, source_resource, relationships) = if let Some(policy) = cv.policy.as_ref() {
            let owner = acp
                .get_doc_owner(&policy.id, &policy.resource_name, old_doc_id)
                .await
                .map_err(|error| StoreMigrationError::Export(error.to_string()))?;
            let list_actor = owner.as_ref().unwrap_or(nac_owner);
            let rels = match acp
                .list_relationships(list_actor, &policy.id, &policy.resource_name, old_doc_id)
                .await
            {
                Ok(rels) => rels,
                Err(acp::Error::NotManager { .. }) => Vec::new(),
                Err(error) => return Err(StoreMigrationError::Export(error.to_string())),
            };
            (owner, Some(policy.resource_name.clone()), rels)
        } else {
            (None, None, Vec::new())
        };
        out.push((
            old_doc_id.to_owned(),
            fields,
            owner_did,
            source_resource,
            relationships,
        ));
    }
    Ok(out)
}
