use std::collections::BTreeMap;

use defra_core::RequestContext;
use gents_protocol::schemas::BuiltInPolicy;
use rapidhash::{HashMapExt, RapidHashMap};
use schema::CollectionVersion;

use super::custom_graph::group_custom_collections;
use super::phase1::Phase1Context;
use super::ResolvedCustomCollection;
use crate::local::store_migration::export::{
    collection_version_to_sdl, find_matching_policy_yaml_and_counter, policies_structurally_equal,
    policy_to_yaml, verify_custom_schema_parity, SchemaLookup,
};
use crate::local::store_migration::{Result, StoreMigrationError};
use crate::node_scope::ContextCalls as _;

pub(super) fn build_source_schema_lookup(
    source_collection_names: &RapidHashMap<String, String>,
    custom_collections: &[ResolvedCustomCollection],
) -> SchemaLookup {
    let mut lookup = SchemaLookup::default();
    for (id, name) in source_collection_names {
        lookup.insert_id_mapping(id.clone(), name.clone());
    }
    for col in custom_collections {
        lookup.insert_version(&col.schema);
    }
    lookup
}

pub(super) async fn register_custom_policies_and_schemas(
    ctx: &mut Phase1Context<'_>,
    custom_collections: &[ResolvedCustomCollection],
    source_lookup: &SchemaLookup,
) -> Result<RapidHashMap<String, String>> {
    let owner_ctx = RequestContext::default().with_identity(Some(ctx.nac_owner.to_string()));
    let custom_policy_map = register_custom_policies(ctx, &owner_ctx).await?;
    let mut policy_id_remap = build_migration_policy_remap(ctx, &custom_policy_map);

    let groups = group_custom_collections(custom_collections, source_lookup);
    for group in groups {
        let mut sdls = Vec::with_capacity(group.len());
        let mut group_names = Vec::with_capacity(group.len());
        for &idx in &group {
            let col = &custom_collections[idx];
            let sdl = collection_version_to_sdl(
                &col.schema,
                ctx.source_policy_ids,
                ctx.target_ids,
                &custom_policy_map,
                source_lookup,
            )?;
            sdls.push(sdl);
            group_names.push(col.schema.name.clone());
        }
        let combined_sdl = sdls.join("\n\n");
        let label = group_names.join(", ");
        let created = ctx
            .staged
            .add_collection_as(&owner_ctx, &combined_sdl)
            .await
            .map_err(|error| StoreMigrationError::CustomCollection {
                collection: label.clone(),
                reason: error.to_string(),
            })?;
        let created_by_name: RapidHashMap<String, CollectionVersion> = created
            .into_iter()
            .map(|cv| (cv.name.clone(), cv))
            .collect();
        let all_staged = ctx
            .staged
            .get_collections_as(&owner_ctx, &schema::CollectionSelector::all())
            .await
            .map_err(|error| StoreMigrationError::CustomCollection {
                collection: label,
                reason: format!("reading back registered custom schema: {error}"),
            })?;
        let active_staged: RapidHashMap<String, CollectionVersion> = all_staged
            .into_iter()
            .filter(|c| c.is_active)
            .map(|c| (c.name.clone(), c))
            .collect();
        let staged_lookup = SchemaLookup::from_versions(active_staged.values());

        for &idx in &group {
            let col = &custom_collections[idx];
            let readback = active_staged
                .get(&col.schema.name)
                .or_else(|| created_by_name.get(&col.schema.name))
                .ok_or_else(|| StoreMigrationError::CustomCollection {
                    collection: col.schema.name.clone(),
                    reason: "staged node did not register custom collection".to_owned(),
                })?;
            verify_custom_schema_parity(&col.schema, readback, source_lookup, &staged_lookup)?;
            ctx.target_schemas
                .insert(readback.name.clone(), readback.clone());
        }
    }

    policy_id_remap.shrink_to_fit();
    Ok(policy_id_remap)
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
