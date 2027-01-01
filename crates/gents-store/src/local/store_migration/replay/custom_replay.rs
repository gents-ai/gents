use std::sync::Arc;

use gents_protocol::schemas::BuiltInPolicy;
use rapidhash::{HashSetExt, RapidHashMap, RapidHashSet};
use schema::{CollectionVersion, FieldDescription};
use serde_json::{Map, Value};

use super::acp_replay::re_register_relationships_phase1;
use super::custom_deferred::{apply_deferred_custom_fks, lookup_typed_fk, DeferredCustomFk};
use super::custom_graph::{
    custom_primary_fk_targets, order_self_referential_docs, topological_order_custom_collections,
    CustomFkSpec,
};
use super::mutate::{
    create_documents_batch_as, json_map_byte_len, PHASE1_CREATE_BATCH_MAX_BYTES,
    PHASE1_CREATE_BATCH_MAX_DOCS,
};
use super::phase1::Phase1Context;
use super::phase1_wave::relationship_target_doc_id;
use super::remap::RemapTable;
use super::{PendingAcpRelationship, ResolvedCustomCollection, ResolvedCustomDoc};
use crate::local::store_migration::catalog::HouseholdRelationIndex;
use crate::local::store_migration::deployment::ActorClass;
use crate::local::store_migration::export::SchemaLookup;
use crate::local::store_migration::{Result, StoreMigrationError};

type DeferredFkField = (String, String, String);
type CustomBatchItem<'a> = (
    &'a ResolvedCustomDoc,
    Map<String, Value>,
    Vec<DeferredFkField>,
);
type PreparedCustomDoc = (Map<String, Value>, Vec<DeferredFkField>);

pub(super) async fn replay_custom_documents(
    ctx: &Phase1Context<'_>,
    shared_target_schemas: &RapidHashMap<String, Arc<CollectionVersion>>,
    custom_collections: &[ResolvedCustomCollection],
    source_lookup: &SchemaLookup,
    household_rels: &HouseholdRelationIndex,
    remap: &mut RemapTable,
    pending_acp: &mut Vec<PendingAcpRelationship>,
) -> Result<()> {
    if custom_collections.is_empty() {
        return Ok(());
    }
    let all_custom_doc_ids: RapidHashMap<&str, &str> = custom_collections
        .iter()
        .flat_map(|col| {
            col.docs
                .iter()
                .map(|doc| (doc.doc.old_doc_id.as_str(), col.schema.name.as_str()))
        })
        .collect();
    let col_order = topological_order_custom_collections(custom_collections, source_lookup)?;
    let household_id = ctx.target_ids.id(BuiltInPolicy::Household);
    let mut deferred_fks: Vec<DeferredCustomFk> = Vec::new();

    for col_idx in col_order {
        let col = &custom_collections[col_idx];
        let Some(readback) = shared_target_schemas.get(&col.schema.name) else {
            return Err(StoreMigrationError::CustomCollection {
                collection: col.schema.name.clone(),
                reason: "staged target schema missing registered custom collection".to_owned(),
            });
        };
        let fk_targets = custom_primary_fk_targets(&col.schema, source_lookup)?;
        let doc_order = order_self_referential_docs(col, &fk_targets, ctx.spill)?;

        let mut batch_owner: Option<(identity::Did, ActorClass)> = None;
        let mut batch_items: Vec<CustomBatchItem<'_>> = Vec::new();
        let mut batch_old_ids: RapidHashSet<&str> = RapidHashSet::new();
        let mut batch_bytes = 0usize;

        for doc_idx in doc_order {
            let doc = &col.docs[doc_idx];
            let fields = ctx.spill.read_fields(doc.doc.fields_spill)?;
            let fk_refs_batch = fk_targets.keys().any(|fk| {
                fields
                    .get(fk)
                    .and_then(Value::as_str)
                    .is_some_and(|id| batch_old_ids.contains(id))
            });
            let acp_refs_batch = doc
                .doc
                .relationships
                .iter()
                .filter_map(|rel| relationship_target_doc_id(&rel.subject))
                .any(|id| batch_old_ids.contains(id));
            if (fk_refs_batch || acp_refs_batch) && !batch_items.is_empty() {
                if let Some((cur_owner, cur_class)) = batch_owner.take() {
                    flush_custom_batch(
                        ctx,
                        household_id,
                        household_rels,
                        readback,
                        &cur_owner,
                        cur_class,
                        std::mem::take(&mut batch_items),
                        remap,
                        pending_acp,
                        &mut deferred_fks,
                    )
                    .await?;
                    batch_old_ids.clear();
                    batch_bytes = 0;
                }
            }

            let (input, doc_deferred) = prepare_custom_doc_input(
                &col.schema.name,
                readback,
                fields,
                &fk_targets,
                remap,
                &all_custom_doc_ids,
            )?;
            let entry_bytes = json_map_byte_len(&input);
            let must_flush = !batch_items.is_empty()
                && (batch_owner.as_ref() != Some(&(doc.owner_did.clone(), doc.actor_class))
                    || batch_items.len() >= PHASE1_CREATE_BATCH_MAX_DOCS
                    || batch_bytes.saturating_add(entry_bytes) > PHASE1_CREATE_BATCH_MAX_BYTES);
            if must_flush {
                if let Some((cur_owner, cur_class)) = batch_owner.take() {
                    flush_custom_batch(
                        ctx,
                        household_id,
                        household_rels,
                        readback,
                        &cur_owner,
                        cur_class,
                        std::mem::take(&mut batch_items),
                        remap,
                        pending_acp,
                        &mut deferred_fks,
                    )
                    .await?;
                    batch_old_ids.clear();
                    batch_bytes = 0;
                }
            }
            if batch_owner.is_none() {
                batch_owner = Some((doc.owner_did.clone(), doc.actor_class));
            }
            batch_old_ids.insert(doc.doc.old_doc_id.as_str());
            batch_bytes = batch_bytes.saturating_add(entry_bytes);
            batch_items.push((doc, input, doc_deferred));
        }

        if let Some((cur_owner, cur_class)) = batch_owner.take() {
            flush_custom_batch(
                ctx,
                household_id,
                household_rels,
                readback,
                &cur_owner,
                cur_class,
                batch_items,
                remap,
                pending_acp,
                &mut deferred_fks,
            )
            .await?;
        }
    }

    apply_deferred_custom_fks(ctx, deferred_fks, remap).await
}

fn prepare_custom_doc_input(
    collection_name: &str,
    readback: &CollectionVersion,
    fields: Map<String, Value>,
    fk_targets: &RapidHashMap<String, CustomFkSpec>,
    remap: &RemapTable,
    all_custom_doc_ids: &RapidHashMap<&str, &str>,
) -> Result<PreparedCustomDoc> {
    let mut input = Map::new();
    let mut deferred = Vec::new();
    for (k, v) in fields {
        if v.is_null() {
            continue;
        }
        if readback
            .field_by_name(&k)
            .is_some_and(FieldDescription::is_secondary_relation)
        {
            continue;
        }
        if let Some(spec) = fk_targets.get(&k) {
            let Some(old_target) = v.as_str().filter(|s| !s.is_empty()) else {
                continue;
            };
            match lookup_typed_fk(remap, old_target, &spec.target_collection) {
                Some(Ok(new_target)) => {
                    input.insert(k, Value::String(new_target.to_owned()));
                }
                Some(Err(())) => {
                    return Err(StoreMigrationError::UnresolvedReference {
                        collection: collection_name.to_owned(),
                        field: k,
                        old_id: old_target.to_owned(),
                        expected_target: spec.target_collection.clone(),
                    });
                }
                None => {
                    if all_custom_doc_ids
                        .get(old_target)
                        .is_some_and(|&col| col == spec.target_collection.as_str())
                    {
                        if spec.immutable {
                            return Err(StoreMigrationError::ImmutableDependencyCycle);
                        }
                        deferred.push((k, old_target.to_owned(), spec.target_collection.clone()));
                    } else {
                        return Err(StoreMigrationError::UnresolvedReference {
                            collection: collection_name.to_owned(),
                            field: k,
                            old_id: old_target.to_owned(),
                            expected_target: spec.target_collection.clone(),
                        });
                    }
                }
            }
            continue;
        }
        input.insert(k, v);
    }
    Ok((input, deferred))
}

#[allow(clippy::too_many_arguments)]
async fn flush_custom_batch(
    ctx: &Phase1Context<'_>,
    household_id: &str,
    household_rels: &HouseholdRelationIndex,
    readback: &CollectionVersion,
    owner_did: &identity::Did,
    actor_class: ActorClass,
    items: Vec<CustomBatchItem<'_>>,
    remap: &mut RemapTable,
    pending_acp: &mut Vec<PendingAcpRelationship>,
    deferred_fks: &mut Vec<DeferredCustomFk>,
) -> Result<()> {
    if items.is_empty() {
        return Ok(());
    }
    let mut docs = Vec::with_capacity(items.len());
    let mut inputs = Vec::with_capacity(items.len());
    let mut deferred_per_doc = Vec::with_capacity(items.len());
    for (doc, input, deferred) in items {
        docs.push(doc);
        inputs.push(input);
        deferred_per_doc.push(deferred);
    }
    let created = create_documents_batch_as(
        ctx.staged,
        ctx.provider,
        ctx.write_cap,
        ctx.nac_owner,
        owner_did,
        actor_class,
        ctx.derived_agents,
        &readback.name,
        inputs,
        false,
    )
    .await?;
    let mut paired = Vec::with_capacity(docs.len());
    for ((doc, deferred), (new_id, _)) in docs.into_iter().zip(deferred_per_doc).zip(created) {
        remap.custom_docs.insert(
            doc.doc.old_doc_id.clone(),
            (readback.name.clone(), new_id.clone()),
        );
        if !deferred.is_empty() {
            deferred_fks.push(DeferredCustomFk {
                collection_name: readback.name.clone(),
                new_doc_id: new_id.clone(),
                owner_did: doc.owner_did.clone(),
                actor_class: doc.actor_class,
                fields: deferred,
            });
        }
        paired.push((doc, new_id));
    }
    for (doc, new_id) in &paired {
        re_register_relationships_phase1(
            ctx.staged,
            household_id,
            household_rels,
            &doc.owner_did,
            readback,
            new_id,
            &doc.doc.relationships,
            remap,
            pending_acp,
        )
        .await?;
    }
    Ok(())
}
