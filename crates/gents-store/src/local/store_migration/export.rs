use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use defra_core::RequestContext;
use defra_node::Node as EmbeddedNode;
use rapidhash::{HashMapExt, HashSetExt, RapidHashMap, RapidHashSet};
use schema::{CollectionVersion, FieldKind, ScalarKind};
use serde_json::{Map, Value};

use super::catalog::{collection_disposition, Collection, CollectionDisposition};
use super::journal::copy_store_tree;
use super::{Result, StoreMigrationError};
use crate::config_client::ConfigAccess;
use crate::local::backend_protection::{
    configure_temporary_node, with_default_pool_held, BackendProtectionError,
};
use crate::local::storage_backend::StoreMemory;
use crate::local::store_key::{persistent_builder, StoreKey};
use crate::node_scope::ContextCalls as _;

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
pub struct SourceSnapshot {
    pub nac_owner: identity::Did,
    pub durable_docs: Vec<ExportedDocument>,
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

/// Copies `source_data` into an isolated scratch directory before opening so
/// `source_data` stays byte-identical (no WAL rotation or engine lock mutation).
pub async fn export_source_snapshot(
    source_data: &Path,
    key: Arc<StoreKey>,
    node_did: &str,
) -> Result<SourceSnapshot> {
    use futures::FutureExt as _;
    let source = source_data.to_path_buf();
    let scratch = tempfile::tempdir().map_err(StoreMigrationError::Io)?;
    let scratch_path = scratch.path().to_path_buf();
    copy_store_tree(&source, &scratch_path)?;
    let node_did = node_did.to_owned();
    let exported = with_default_pool_held(
        async move {
            let builder = configure_temporary_node(
                persistent_builder(&scratch_path, &key, StoreMemory::SERVER)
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
            let exported = export_from_node(&node, &node_did).await;
            let shutdown = node.shutdown().await;
            drop(node);
            let _ = crate::local::home::wait_for_engine_release(&scratch_path).await;
            if let Err(error) = shutdown {
                tracing::warn!(%error, "closing temporary migration export node");
            }
            exported
        }
        .boxed(),
        |error| StoreMigrationError::Export(BackendProtectionError::Node(error).to_string()),
        |error| StoreMigrationError::Join(error.to_string()),
    )
    .await;
    drop(scratch);
    exported
}

async fn export_from_node(node: &Arc<EmbeddedNode>, node_did: &str) -> Result<SourceSnapshot> {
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

    let mut durable_docs = Vec::new();
    let mut dropped_collection_counts: RapidHashMap<String, usize> = RapidHashMap::new();
    let mut observed_actors: BTreeSet<String> = BTreeSet::new();
    let mut export_index = 0usize;

    let mut sorted_names: Vec<String> = active_by_name.keys().cloned().collect();
    sorted_names.sort();

    for name in sorted_names {
        let Some(cv) = active_by_name.get(&name) else {
            continue;
        };
        let Some(collection) = Collection::from_sdl_name(&name) else {
            tracing::debug!(collection = %name, "skipping non-catalog collection during export");
            continue;
        };
        match collection_disposition(collection) {
            CollectionDisposition::Durable => {
                export_collection_rows(
                    node,
                    &nac_owner,
                    collection,
                    cv,
                    &mut durable_docs,
                    &mut observed_actors,
                    &mut export_index,
                )
                .await?;
            }
            CollectionDisposition::EphemeralDrop
            | CollectionDisposition::ReindexableDrop
            | CollectionDisposition::RetiredDrop => {
                dropped_collection_counts.insert(name, 0);
            }
        }
    }

    let extra_nac_grants =
        collect_extra_nac_grants(node, &owner_ctx, &nac_owner, node_did, &observed_actors).await?;

    Ok(SourceSnapshot {
        nac_owner,
        durable_docs,
        dropped_collection_counts,
        extra_nac_grants,
    })
}

async fn export_collection_rows(
    node: &Arc<EmbeddedNode>,
    nac_owner: &identity::Did,
    collection: Collection,
    cv: &CollectionVersion,
    out: &mut Vec<ExportedDocument>,
    observed_actors: &mut BTreeSet<String>,
    export_index: &mut usize,
) -> Result<()> {
    let field_names = selectable_field_names(cv);
    let selection = field_names.join(" ");
    let query = format!("{{ {} {{ {} }} }}", cv.name, selection);
    let response =
        ConfigAccess::read_local_as_nac_owner(node, nac_owner, &query, "store_migration.export")
            .await
            .map_err(|error| StoreMigrationError::Export(error.to_string()))?;
    let rows = gents_protocol::graphql::graphql_rows_from_response(&response, &cv.name);
    let acp = node.document_acp();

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
            if let Some(owner) = &owner {
                observed_actors.insert(owner.as_str().to_owned());
            }
            for rel in &rels {
                if rel.subject.starts_with("did:") {
                    observed_actors.insert(rel.subject.clone());
                }
            }
            (owner, Some(policy.resource_name.clone()), rels)
        } else {
            (None, None, Vec::new())
        };

        out.push(ExportedDocument {
            collection,
            collection_name: cv.name.clone(),
            old_doc_id: old_doc_id.to_owned(),
            fields,
            owner_did,
            source_resource,
            relationships,
            export_index: *export_index,
        });
        *export_index += 1;
    }
    Ok(())
}

async fn collect_extra_nac_grants(
    node: &Arc<EmbeddedNode>,
    owner_ctx: &RequestContext,
    nac_owner: &identity::Did,
    node_did: &str,
    observed_actors: &BTreeSet<String>,
) -> Result<RapidHashMap<String, Vec<String>>> {
    let mut grants: RapidHashMap<String, Vec<String>> = RapidHashMap::new();
    for actor in observed_actors {
        if actor == nac_owner.as_str() || actor == node_did {
            continue;
        }
        let Ok(provenance) = node.explain_nac_subject_as(owner_ctx, actor).await else {
            continue;
        };
        let mut perms: BTreeSet<String> = BTreeSet::new();
        for entry in provenance {
            perms.insert(entry.permission.as_str().to_owned());
        }
        if !perms.is_empty() {
            grants.insert(actor.clone(), perms.into_iter().collect());
        }
    }
    Ok(grants)
}
