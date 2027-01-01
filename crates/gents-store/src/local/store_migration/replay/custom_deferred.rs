use std::collections::BTreeMap;

use serde_json::{Map, Value};

use super::mutate::{
    apply_verified_updates_batch, VerifiedUpdateEntry, PHASE2_UPDATE_BATCH_MAX_DOCS,
};
use super::phase1::Phase1Context;
use super::remap::RemapTable;
use crate::local::store_migration::deployment::ActorClass;
use crate::local::store_migration::{Result, StoreMigrationError};

pub(super) struct DeferredCustomFk {
    pub(super) collection_name: String,
    pub(super) new_doc_id: String,
    pub(super) owner_did: identity::Did,
    pub(super) actor_class: ActorClass,
    pub(super) fields: Vec<(String, String, String)>,
}

pub(super) fn lookup_typed_fk<'a>(
    remap: &'a RemapTable,
    old_id: &str,
    expected_collection: &str,
) -> Option<std::result::Result<&'a str, ()>> {
    if let Some((col_name, new_id)) = remap.custom_docs.get(old_id) {
        return Some(if col_name == expected_collection {
            Ok(new_id.as_str())
        } else {
            Err(())
        });
    }
    if let Some(entry) = remap.docs.get(old_id) {
        return Some(if entry.collection.sdl_name() == expected_collection {
            Ok(entry.new_doc_id.as_str())
        } else {
            Err(())
        });
    }
    None
}

pub(super) async fn apply_deferred_custom_fks(
    ctx: &Phase1Context<'_>,
    deferred: Vec<DeferredCustomFk>,
    remap: &RemapTable,
) -> Result<()> {
    if deferred.is_empty() {
        return Ok(());
    }
    let mut by_actor: BTreeMap<
        (String, u8),
        (identity::Did, ActorClass, Vec<VerifiedUpdateEntry>),
    > = BTreeMap::new();
    for item in deferred {
        let mut update_input = Map::new();
        for (field, old_id, expected_target) in item.fields {
            let new_id = match lookup_typed_fk(remap, &old_id, &expected_target) {
                Some(Ok(mapped)) => mapped.to_owned(),
                _ => {
                    return Err(StoreMigrationError::UnresolvedReference {
                        collection: item.collection_name,
                        field,
                        old_id,
                        expected_target,
                    });
                }
            };
            update_input.insert(field, Value::String(new_id));
        }
        let class_key = match item.actor_class {
            ActorClass::User => 0,
            ActorClass::Node => 1,
            ActorClass::ManagedAgent => 2,
            ActorClass::ExternalActor => 3,
        };
        let entry = by_actor
            .entry((item.owner_did.as_str().to_owned(), class_key))
            .or_insert_with(|| (item.owner_did, item.actor_class, Vec::new()));
        entry.2.push(VerifiedUpdateEntry {
            collection_name: item.collection_name,
            new_doc_id: item.new_doc_id,
            update_input,
        });
    }
    for (_, (owner_did, actor_class, entries)) in by_actor {
        let mut batch = Vec::with_capacity(PHASE2_UPDATE_BATCH_MAX_DOCS);
        for entry in entries {
            batch.push(entry);
            if batch.len() >= PHASE2_UPDATE_BATCH_MAX_DOCS {
                apply_verified_updates_batch(
                    ctx.staged,
                    ctx.provider,
                    ctx.write_cap,
                    ctx.nac_owner,
                    &owner_did,
                    actor_class,
                    ctx.derived_agents,
                    std::mem::take(&mut batch),
                )
                .await?;
            }
        }
        if !batch.is_empty() {
            apply_verified_updates_batch(
                ctx.staged,
                ctx.provider,
                ctx.write_cap,
                ctx.nac_owner,
                &owner_did,
                actor_class,
                ctx.derived_agents,
                batch,
            )
            .await?;
        }
    }
    Ok(())
}
