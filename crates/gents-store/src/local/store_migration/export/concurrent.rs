use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Arc, Mutex};

use defra_node::Node as EmbeddedNode;
use futures::stream::{self, StreamExt as _};
use rapidhash::{HashMapExt, RapidHashMap};
use schema::CollectionVersion;

use super::ephemeral::{self, ToolFileVersion};
use super::meta::DocIndexMeta;
use super::nac_grants::harvest_actor_dids;
use super::reader::{
    fetch_row_chunk, list_collection_doc_ids, read_doc_acp, selectable_field_names,
};
use super::spill::SpillWriter;
use super::{ExportedDocument, EXPORT_BATCH_SIZE};
use crate::local::store_migration::catalog::{
    collection_disposition, Collection, CollectionDisposition,
};
use crate::local::store_migration::{Result, StoreMigrationError};

pub(super) struct BuiltinTarget {
    pub(super) col_order: usize,
    pub(super) name: String,
    pub(super) collection: Collection,
    pub(super) cv: Arc<CollectionVersion>,
}

pub(super) struct ConcurrentDurableExport {
    pub(super) durable_docs: Vec<ExportedDocument>,
    pub(super) tool_file_versions: RapidHashMap<String, Vec<ToolFileVersion>>,
    pub(super) source_doc_counts: RapidHashMap<String, usize>,
    pub(super) dropped_collection_counts: RapidHashMap<String, usize>,
    pub(super) observed_actors: BTreeSet<String>,
}

struct DurableChunkTask {
    col_order: usize,
    chunk_idx: usize,
    collection: Collection,
    cv: Arc<CollectionVersion>,
    query: Arc<String>,
    ids: Vec<String>,
}

struct DurableChunkResult {
    col_order: usize,
    chunk_idx: usize,
    collection: Collection,
    docs: Vec<ExportedDocument>,
    actors: BTreeSet<String>,
    tool_file_versions: Vec<(String, Vec<ToolFileVersion>)>,
}

enum EnumeratedCollection {
    Durable {
        col_order: usize,
        collection: Collection,
        cv: Arc<CollectionVersion>,
        doc_ids: Vec<String>,
    },
    Dropped {
        name: String,
        count: usize,
    },
}

pub(super) async fn export_builtin_collections_concurrent(
    node: &Arc<EmbeddedNode>,
    nac_owner: &identity::Did,
    source_data: &Path,
    mut targets: Vec<BuiltinTarget>,
    spill_mutex: &Arc<Mutex<SpillWriter>>,
    concurrency: usize,
) -> Result<ConcurrentDurableExport> {
    targets.sort_by_key(|target| {
        collection_disposition(target.collection) != CollectionDisposition::EphemeralDrop
    });

    let mut enum_stream = stream::iter(targets)
        .map(|target| {
            let node = Arc::clone(node);
            let nac_owner = nac_owner.clone();
            let source_data = source_data.to_path_buf();
            nuclei::spawn(async move {
                enumerate_builtin_target(&node, &nac_owner, &source_data, target).await
            })
            .join()
        })
        .buffer_unordered(concurrency);

    let mut source_doc_counts: RapidHashMap<String, usize> = RapidHashMap::new();
    let mut dropped_collection_counts: RapidHashMap<String, usize> = RapidHashMap::new();
    let mut chunk_tasks = Vec::new();
    let mut expected_durable_total = 0usize;
    let mut expected_per_col: RapidHashMap<Collection, usize> = RapidHashMap::new();

    while let Some(joined) = enum_stream.next().await {
        let item = joined.map_err(|error| StoreMigrationError::Join(error.to_string()))??;
        match item {
            EnumeratedCollection::Dropped { name, count } => {
                dropped_collection_counts.insert(name, count);
            }
            EnumeratedCollection::Durable {
                col_order,
                collection,
                cv,
                doc_ids,
            } => {
                let count = doc_ids.len();
                source_doc_counts.insert(collection.sdl_name().to_owned(), count);
                expected_per_col.insert(collection, count);
                expected_durable_total += count;
                if count == 0 {
                    continue;
                }
                let selection = selectable_field_names(&cv).join(" ");
                let query = Arc::new(format!(
                    "query($ids: [ID!]) {{ {}(docID: $ids) {{ {selection} }} }}",
                    cv.name
                ));
                for (chunk_idx, chunk) in doc_ids.chunks(EXPORT_BATCH_SIZE).enumerate() {
                    chunk_tasks.push(DurableChunkTask {
                        col_order,
                        chunk_idx,
                        collection,
                        cv: Arc::clone(&cv),
                        query: Arc::clone(&query),
                        ids: chunk.to_vec(),
                    });
                }
            }
        }
    }

    let mut completed = Vec::with_capacity(chunk_tasks.len());
    let mut chunk_stream = stream::iter(chunk_tasks)
        .map(|task| {
            let node = Arc::clone(node);
            let nac_owner = nac_owner.clone();
            let spill = Arc::clone(spill_mutex);
            nuclei::spawn(
                async move { export_durable_chunk(&node, &nac_owner, &spill, task).await },
            )
            .join()
        })
        .buffer_unordered(concurrency);

    while let Some(joined) = chunk_stream.next().await {
        let chunk = joined.map_err(|error| StoreMigrationError::Join(error.to_string()))??;
        completed.push(chunk);
    }
    completed.sort_by_key(|r| (r.col_order, r.chunk_idx));

    let mut durable_docs = Vec::with_capacity(expected_durable_total);
    let mut tool_file_versions: RapidHashMap<String, Vec<ToolFileVersion>> = RapidHashMap::new();
    let mut exported_per_col: RapidHashMap<Collection, usize> = RapidHashMap::new();
    let mut observed_actors = BTreeSet::new();

    for chunk in completed {
        observed_actors.extend(chunk.actors);
        for (doc_id, versions) in chunk.tool_file_versions {
            tool_file_versions.insert(doc_id, versions);
        }
        *exported_per_col.entry(chunk.collection).or_default() += chunk.docs.len();
        for mut doc in chunk.docs {
            doc.export_index = durable_docs.len();
            durable_docs.push(doc);
        }
    }

    for (collection, expected) in expected_per_col {
        let exported = exported_per_col.get(&collection).copied().unwrap_or(0);
        if exported != expected {
            return Err(StoreMigrationError::Export(format!(
                "collection {} exported {exported} docs, expected {expected}",
                collection.sdl_name()
            )));
        }
    }

    Ok(ConcurrentDurableExport {
        durable_docs,
        tool_file_versions,
        source_doc_counts,
        dropped_collection_counts,
        observed_actors,
    })
}

async fn enumerate_builtin_target(
    node: &Arc<EmbeddedNode>,
    nac_owner: &identity::Did,
    source_data: &Path,
    target: BuiltinTarget,
) -> Result<EnumeratedCollection> {
    match collection_disposition(target.collection) {
        CollectionDisposition::Durable => {
            let doc_ids = list_collection_doc_ids(node, nac_owner, &target.cv.name).await?;
            Ok(EnumeratedCollection::Durable {
                col_order: target.col_order,
                collection: target.collection,
                cv: target.cv,
                doc_ids,
            })
        }
        CollectionDisposition::EphemeralDrop => {
            let count = ephemeral::check_unsettled_ephemeral(
                node,
                nac_owner,
                source_data,
                target.collection,
                &target.cv,
            )
            .await?;
            Ok(EnumeratedCollection::Dropped {
                name: target.name,
                count,
            })
        }
        CollectionDisposition::ReindexableDrop | CollectionDisposition::RetiredDrop => {
            let ids = list_collection_doc_ids(node, nac_owner, &target.cv.name).await?;
            Ok(EnumeratedCollection::Dropped {
                name: target.name,
                count: ids.len(),
            })
        }
    }
}

async fn export_durable_chunk(
    node: &Arc<EmbeddedNode>,
    nac_owner: &identity::Did,
    spill: &Mutex<SpillWriter>,
    task: DurableChunkTask,
) -> Result<DurableChunkResult> {
    let rows = fetch_row_chunk(node, nac_owner, &task.cv.name, &task.query, &task.ids).await?;
    let acp = node.document_acp();
    let col_idx = task.collection as u32;
    let mut docs = Vec::with_capacity(rows.len());
    let mut actors = BTreeSet::new();
    let mut tool_file_versions = Vec::new();

    for (old_doc_id, fields) in rows {
        let (owner_did, source_resource, relationships) =
            read_doc_acp(acp.as_ref(), nac_owner, &task.cv, &old_doc_id).await?;
        harvest_actor_dids(&fields, &owner_did, &relationships, &mut actors);
        let meta = DocIndexMeta::from_fields(task.collection, &fields);
        let serialized = serde_json::to_vec(&fields)?;
        drop(fields);
        let fields_spill = spill
            .lock()
            .map_err(|_| StoreMigrationError::Export("spill writer mutex poisoned".to_owned()))?
            .append_serialized_fields(col_idx, &serialized)?;
        drop(serialized);
        if task.collection == Collection::ToolFileContent {
            let versions = ephemeral::export_tool_file_versions(
                node,
                nac_owner,
                &task.cv.name,
                &old_doc_id,
                col_idx,
                spill,
            )
            .await?;
            tool_file_versions.push((old_doc_id.clone(), versions));
        }
        docs.push(ExportedDocument {
            collection: task.collection,
            collection_name: task.cv.name.clone(),
            old_doc_id,
            fields_spill,
            meta,
            owner_did,
            source_resource,
            relationships,
            export_index: 0,
        });
    }

    Ok(DurableChunkResult {
        col_order: task.col_order,
        chunk_idx: task.chunk_idx,
        collection: task.collection,
        docs,
        actors,
        tool_file_versions,
    })
}
