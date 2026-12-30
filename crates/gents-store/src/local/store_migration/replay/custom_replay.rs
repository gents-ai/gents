use std::collections::BTreeMap;

use defra_core::RequestContext;
use gents_protocol::schemas::BuiltInPolicy;
use rapidhash::{HashMapExt, HashSetExt, RapidHashMap, RapidHashSet};
use serde_json::{Map, Value};

use super::acp_replay::re_register_relationships_phase1;
use super::mutate::{
    create_documents_batch_as, json_map_byte_len, PHASE1_CREATE_BATCH_MAX_BYTES,
    PHASE1_CREATE_BATCH_MAX_DOCS,
};
use super::phase1::Phase1Context;
use super::phase1_batch::relationship_target_doc_id;
use super::remap::RemapTable;
use super::{PendingAcpRelationship, ResolvedCustomCollection, ResolvedCustomDoc};
use crate::local::store_migration::catalog::HouseholdRelationIndex;
use crate::local::store_migration::deployment::ActorClass;
use crate::local::store_migration::export::{
    collection_version_to_sdl, find_matching_policy_yaml_and_counter, policies_structurally_equal,
    policy_to_yaml, verify_custom_schema_parity,
};
use crate::local::store_migration::{Result, StoreMigrationError};
use crate::node_scope::ContextCalls as _;

pub(super) async fn replay_custom_collections(
    ctx: &mut Phase1Context<'_>,
    custom_collections: &[ResolvedCustomCollection],
    household_rels: &HouseholdRelationIndex,
    remap: &mut RemapTable,
    pending_acp: &mut Vec<PendingAcpRelationship>,
) -> Result<RapidHashMap<String, String>> {
    let owner_ctx = RequestContext::default().with_identity(Some(ctx.nac_owner.to_string()));
    let custom_policy_map = register_custom_policies(ctx, &owner_ctx).await?;
    let mut policy_id_remap = build_migration_policy_remap(ctx, &custom_policy_map);

    for col in custom_collections {
        let sdl = collection_version_to_sdl(
            &col.schema,
            ctx.source_policy_ids,
            ctx.target_ids,
            &custom_policy_map,
        )?;
        let created = ctx
            .staged
            .add_collection_as(&owner_ctx, &sdl)
            .await
            .map_err(|error| StoreMigrationError::CustomCollection {
                collection: col.schema.name.clone(),
                reason: error.to_string(),
            })?;
        let cv = created
            .into_iter()
            .find(|c| c.name == col.schema.name)
            .ok_or_else(|| StoreMigrationError::CustomCollection {
                collection: col.schema.name.clone(),
                reason: "staged node did not register custom collection".to_owned(),
            })?;
        let readback = ctx
            .staged
            .get_collections_as(&owner_ctx, &schema::CollectionSelector::all())
            .await
            .map_err(|error| StoreMigrationError::CustomCollection {
                collection: col.schema.name.clone(),
                reason: format!("reading back registered custom schema: {error}"),
            })?
            .into_iter()
            .find(|c| c.is_active && c.name == col.schema.name)
            .unwrap_or_else(|| cv.clone());
        verify_custom_schema_parity(&col.schema, &readback)?;
        ctx.target_schemas
            .insert(readback.name.clone(), readback.clone());

        let household_id = ctx.target_ids.id(BuiltInPolicy::Household);
        let mut batch_owner: Option<(identity::Did, ActorClass)> = None;
        let mut batch_docs: Vec<&ResolvedCustomDoc> = Vec::new();
        let mut batch_inputs: Vec<Map<String, Value>> = Vec::new();
        let mut batch_old_ids: RapidHashSet<&str> = RapidHashSet::new();
        let mut batch_bytes = 0usize;

        for doc in &col.docs {
            let fields = ctx.spill.read_fields(doc.doc.fields_spill)?;
            let mut input = Map::new();
            for (k, v) in fields {
                if !v.is_null() {
                    input.insert(k, v);
                }
            }
            let entry_bytes = json_map_byte_len(&input);
            let refs_batch = doc
                .doc
                .relationships
                .iter()
                .filter_map(|rel| relationship_target_doc_id(&rel.subject))
                .any(|id| batch_old_ids.contains(id));
            let must_flush = !batch_inputs.is_empty()
                && (batch_owner.as_ref() != Some(&(doc.owner_did.clone(), doc.actor_class))
                    || batch_inputs.len() >= PHASE1_CREATE_BATCH_MAX_DOCS
                    || batch_bytes.saturating_add(entry_bytes) > PHASE1_CREATE_BATCH_MAX_BYTES
                    || refs_batch);
            if must_flush {
                if let Some((cur_owner, cur_class)) = batch_owner.take() {
                    flush_custom_batch(
                        ctx,
                        household_id,
                        household_rels,
                        &readback,
                        &cur_owner,
                        cur_class,
                        std::mem::take(&mut batch_docs),
                        std::mem::take(&mut batch_inputs),
                        remap,
                        pending_acp,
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
            batch_docs.push(doc);
            batch_inputs.push(input);
        }
        if let Some((cur_owner, cur_class)) = batch_owner.take() {
            flush_custom_batch(
                ctx,
                household_id,
                household_rels,
                &readback,
                &cur_owner,
                cur_class,
                batch_docs,
                batch_inputs,
                remap,
                pending_acp,
            )
            .await?;
        }
    }
    policy_id_remap.shrink_to_fit();
    Ok(policy_id_remap)
}

#[allow(clippy::too_many_arguments)]
async fn flush_custom_batch(
    ctx: &Phase1Context<'_>,
    household_id: &str,
    household_rels: &HouseholdRelationIndex,
    readback: &schema::CollectionVersion,
    owner_did: &identity::Did,
    actor_class: ActorClass,
    docs: Vec<&ResolvedCustomDoc>,
    inputs: Vec<Map<String, Value>>,
    remap: &mut RemapTable,
    pending_acp: &mut Vec<PendingAcpRelationship>,
) -> Result<()> {
    if inputs.is_empty() {
        return Ok(());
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
    for (doc, (new_id, _)) in docs.into_iter().zip(created) {
        remap.custom_docs.insert(
            doc.doc.old_doc_id.clone(),
            (readback.name.clone(), new_id.clone()),
        );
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

fn build_migration_policy_remap(
    ctx: &Phase1Context<'_>,
    custom_policy_map: &BTreeMap<String, String>,
) -> RapidHashMap<String, String> {
    let mut map = RapidHashMap::new();
    for (key, builtin) in [
        ("household", BuiltInPolicy::Household),
        ("client_journal", BuiltInPolicy::ClientJournal),
        ("tool_file_change", BuiltInPolicy::ToolFileChange),
    ] {
        let target_id = ctx.target_ids.id(builtin);
        if let Some(old_id) = ctx.source_policy_ids.get(key) {
            map.insert(old_id.clone(), target_id.to_owned());
        }
    }
    for (old_id, new_id) in custom_policy_map {
        map.insert(old_id.clone(), new_id.clone());
    }
    map
}

async fn register_custom_policies(
    ctx: &Phase1Context<'_>,
    owner_ctx: &RequestContext,
) -> Result<BTreeMap<String, String>> {
    let mut mapped = BTreeMap::new();
    for (old_id, policy) in ctx.custom_policies {
        let is_builtin = [
            ("household", BuiltInPolicy::Household),
            ("client_journal", BuiltInPolicy::ClientJournal),
            ("tool_file_change", BuiltInPolicy::ToolFileChange),
        ]
        .iter()
        .any(|(key, builtin)| {
            old_id == ctx.target_ids.id(*builtin)
                || ctx
                    .source_policy_ids
                    .get(*key)
                    .is_some_and(|known| known == old_id)
        });
        if is_builtin {
            continue;
        }
        let canonical_yaml = policy_to_yaml(policy)?;
        let new_id =
            if let Some((yaml, counter)) = find_matching_policy_yaml_and_counter(policy, old_id)? {
                match ctx
                    .staged
                    .add_dac_policy_with_counter_as(owner_ctx, &yaml, counter)
                    .await
                {
                    Ok(id) => Ok(id),
                    Err(_) if yaml != canonical_yaml => {
                        ctx.staged
                            .add_dac_policy_as(owner_ctx, &canonical_yaml)
                            .await
                    }
                    Err(error) => Err(error),
                }
            } else {
                ctx.staged
                    .add_dac_policy_as(owner_ctx, &canonical_yaml)
                    .await
            }
            .map_err(|error| StoreMigrationError::CustomCollection {
                collection: policy.name.clone(),
                reason: format!("registering custom policy {old_id}: {error}"),
            })?;

        let readback = ctx
            .staged
            .get_dac_policy_as(owner_ctx, &new_id)
            .await
            .map_err(|error| StoreMigrationError::CustomCollection {
                collection: policy.name.clone(),
                reason: format!("reading back custom policy {new_id}: {error}"),
            })?
            .ok_or_else(|| StoreMigrationError::CustomCollection {
                collection: policy.name.clone(),
                reason: format!("registered custom policy {new_id} not found on readback"),
            })?;
        if !policies_structurally_equal(policy, &readback) {
            return Err(StoreMigrationError::CustomCollection {
                collection: policy.name.clone(),
                reason: format!(
                    "registered custom policy {new_id} diverged structurally from source policy {old_id}"
                ),
            });
        }
        tracing::info!(
            policy_name = %policy.name,
            old_id,
            new_id = %new_id,
            "registered and verified custom pack DAC policy on staged store"
        );
        mapped.insert(old_id.clone(), new_id);
    }
    Ok(mapped)
}
