use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use defra_node::Node as EmbeddedNode;
use rapidhash::{RapidHashMap, RapidHashSet};
use schema::CollectionVersion;
use serde_json::{Map, Value};

use super::phase1_batch::PendingBatchItem;
use super::remap::RemapTable;
use super::rewrite::prepare_phase1_input;
use crate::local::store_migration::catalog::{
    check_migrated_create, edges_for_collection, gated_resource_spec, Collection, ParentField,
};
use crate::local::store_migration::export::SpillStore;
use crate::local::store_migration::{Result, StoreMigrationError};

pub(super) type CreateGateAdmittedCache =
    RapidHashSet<(String, String, Option<(ParentField, String)>)>;

pub(super) struct CreateGateTarget<'a> {
    pub(super) collection_name: &'a str,
    pub(super) old_doc_id: &'a str,
    pub(super) owner_did: &'a identity::Did,
    pub(super) parent_link: Option<(ParentField, &'a str)>,
    pub(super) resource_name: &'a str,
}

pub(super) struct PreparedBatchItem {
    pub(super) old_doc_id: String,
    pub(super) node_did: Option<String>,
    pub(super) relationships: Vec<acp::DocumentRelationship>,
    pub(super) create_input: Map<String, Value>,
    pub(super) deferred_fields: Map<String, Value>,
    pub(super) deferred_json: Map<String, Value>,
    pub(super) deferred_json_strings: BTreeMap<String, String>,
    pub(super) event_source_collection: Option<String>,
    pub(super) parent_link: Option<(ParentField, String)>,
    pub(super) old_fields: Option<Map<String, Value>>,
}

pub(super) fn extract_acp_parent_link(
    collection: Collection,
    fields: &Map<String, Value>,
) -> Option<(ParentField, String)> {
    edges_for_collection(collection)
        .find(|e| e.acp_parent)
        .and_then(|e| {
            let old_parent = fields.get(e.field)?.as_str()?;
            let field = parent_field_from_wire(e.field)?;
            Some((field, old_parent.to_owned()))
        })
}

pub(super) async fn verify_create_gate_preflight(
    staged: &Arc<EmbeddedNode>,
    household_id: &str,
    resource_doc_map: &RapidHashMap<(String, String), String>,
    admitted_cache: &Mutex<CreateGateAdmittedCache>,
    target: CreateGateTarget<'_>,
) -> Result<()> {
    let Some(spec) = gated_resource_spec(target.resource_name) else {
        return Ok(());
    };
    let cache_key = (
        target.owner_did.as_str().to_owned(),
        target.resource_name.to_owned(),
        target
            .parent_link
            .map(|(field, parent)| (field, parent.to_owned())),
    );
    let cached = admitted_cache
        .lock()
        .map_err(|_| StoreMigrationError::Replay("create-gate cache mutex poisoned".to_owned()))?
        .contains(&cache_key);
    if cached {
        return Ok(());
    }
    let verdict = check_migrated_create(
        staged.document_acp().as_ref(),
        household_id,
        resource_doc_map,
        target.owner_did,
        &spec.resource,
        target.parent_link,
    )
    .await
    .map_err(|error| StoreMigrationError::Replay(error.to_string()))?;
    if !verdict.admitted() {
        return Err(StoreMigrationError::Replay(format!(
            "create-gate preflight refused {} {} as {}: {verdict:?}",
            target.collection_name, target.old_doc_id, target.owner_did
        )));
    }
    admitted_cache
        .lock()
        .map_err(|_| StoreMigrationError::Replay("create-gate cache mutex poisoned".to_owned()))?
        .insert(cache_key);
    Ok(())
}

fn parent_field_from_wire(wire: &str) -> Option<ParentField> {
    match wire {
        "_nodeID" => Some(ParentField::NodeId),
        "_owning_tenantID" => Some(ParentField::OwningTenantId),
        "_agentID" => Some(ParentField::AgentId),
        "_filed_underID" => Some(ParentField::FiledUnderId),
        "_requestID" => Some(ParentField::RequestId),
        "_controlID" => Some(ParentField::ControlId),
        "_workspaceID" => Some(ParentField::WorkspaceId),
        "_questionID" => Some(ParentField::QuestionId),
        _ => None,
    }
}

pub(super) fn prepare_batch_blocking(
    collection: Collection,
    cv: Arc<CollectionVersion>,
    items: Vec<PendingBatchItem>,
    spill: Arc<SpillStore>,
    prior_remap: Arc<RemapTable>,
    policy_id_remap: Arc<RapidHashMap<String, String>>,
    needs_preflight: bool,
) -> Result<Vec<PreparedBatchItem>> {
    let needs_old_fields = matches!(
        collection,
        Collection::AgentRequest | Collection::AgentRequestRetryBudget
    );
    let mut prepared_items = Vec::with_capacity(items.len());
    for item in items {
        let mut fields = spill.read_fields(item.fields_spill)?;
        item.meta.apply_to_fields(&mut fields);
        let parent_link = needs_preflight
            .then(|| extract_acp_parent_link(collection, &fields))
            .flatten();
        let prepared =
            prepare_phase1_input(collection, &fields, &cv, &prior_remap, &policy_id_remap)?;
        let event_source_collection = (collection == Collection::EventSourceCursor)
            .then(|| {
                fields
                    .get("source_collection")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            })
            .flatten();
        let node_did = (collection == Collection::Node)
            .then(|| item.meta.get("node_did").map(str::to_owned))
            .flatten();
        let old_fields = needs_old_fields.then_some(fields);
        prepared_items.push(PreparedBatchItem {
            old_doc_id: item.old_doc_id,
            node_did,
            relationships: item.relationships,
            create_input: prepared.create_input,
            deferred_fields: prepared.deferred_fields,
            deferred_json: prepared.deferred_json,
            deferred_json_strings: prepared.deferred_json_strings,
            event_source_collection,
            parent_link,
            old_fields,
        });
    }
    Ok(prepared_items)
}
