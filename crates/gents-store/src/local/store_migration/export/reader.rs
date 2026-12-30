use std::collections::BTreeSet;
use std::sync::Arc;

use defra_node::Node as EmbeddedNode;
use rapidhash::{HashSetExt, RapidHashMap, RapidHashSet};
use schema::{CollectionVersion, FieldKind, ScalarKind};
use serde_json::{json, Map, Value};

use super::nac_grants::harvest_actor_dids;
use super::spill::SpillWriter;
use super::{ExportedCustomDocument, EXPORT_BATCH_SIZE};
use crate::config_client::ConfigAccess;
use crate::local::store_migration::{Result, StoreMigrationError};

pub(crate) fn selectable_field_names(cv: &CollectionVersion) -> Vec<String> {
    let mut names = Vec::new();
    let mut seen = RapidHashSet::new();
    names.push("_docID".to_owned());
    seen.insert("_docID".to_owned());
    for field in &cv.fields {
        if field.name == "_version" || field.name == "_docID" || field.is_secondary_relation() {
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

pub(super) async fn list_collection_doc_ids(
    node: &Arc<EmbeddedNode>,
    nac_owner: &identity::Did,
    collection_name: &str,
) -> Result<Vec<String>> {
    let query = format!("{{ {collection_name} {{ _docID }} }}");
    let response =
        ConfigAccess::read_local_as_nac_owner(node, nac_owner, &query, "store_migration.list_ids")
            .await
            .map_err(|error| StoreMigrationError::Export(error.to_string()))?;
    let arr = response
        .pointer(&format!("/data/{collection_name}"))
        .and_then(Value::as_array)
        .ok_or_else(|| {
            StoreMigrationError::Export(format!(
                "missing or non-array /data/{collection_name} when enumerating doc IDs"
            ))
        })?;
    let mut ids = Vec::with_capacity(arr.len());
    let mut seen = RapidHashSet::with_capacity(arr.len());
    for row in arr {
        let doc_id = row
            .get("_docID")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                StoreMigrationError::Export(format!(
                    "row in {collection_name} missing valid _docID during enumeration"
                ))
            })?;
        if !seen.insert(doc_id.to_owned()) {
            return Err(StoreMigrationError::Export(format!(
                "duplicate _docID {doc_id} enumerated in {collection_name}"
            )));
        }
        ids.push(doc_id.to_owned());
    }
    Ok(ids)
}

pub(super) async fn fetch_row_chunk(
    node: &Arc<EmbeddedNode>,
    nac_owner: &identity::Did,
    collection_name: &str,
    query: &str,
    ids: &[String],
) -> Result<Vec<(String, Map<String, Value>)>> {
    let expected: RapidHashSet<&str> = ids.iter().map(String::as_str).collect();
    if expected.len() != ids.len() {
        return Err(StoreMigrationError::Export(format!(
            "duplicate requested doc IDs in {collection_name} export chunk"
        )));
    }
    let vars = json!({ "ids": ids });
    let mut response = ConfigAccess::read_local_as_nac_owner_with_variables(
        node,
        nac_owner,
        query,
        Some(&vars),
        "store_migration.export_chunk",
    )
    .await
    .map_err(|error| StoreMigrationError::Export(error.to_string()))?;
    let arr = response
        .pointer_mut(&format!("/data/{collection_name}"))
        .and_then(Value::as_array_mut)
        .ok_or_else(|| {
            StoreMigrationError::Export(format!(
                "missing or non-array /data/{collection_name} in paginated export chunk"
            ))
        })?;
    let mut out = Vec::with_capacity(arr.len());
    let mut seen = RapidHashSet::with_capacity(ids.len());
    for row in arr.drain(..) {
        let Value::Object(mut fields) = row else {
            return Err(StoreMigrationError::Export(format!(
                "non-object row in {collection_name} export chunk"
            )));
        };
        let old_doc_id = fields
            .remove("_docID")
            .and_then(|v| match v {
                Value::String(s) if !s.is_empty() => Some(s),
                _ => None,
            })
            .ok_or_else(|| {
                StoreMigrationError::Export(format!(
                    "row missing valid _docID in {collection_name} export chunk"
                ))
            })?;
        if !expected.contains(old_doc_id.as_str()) {
            return Err(StoreMigrationError::Export(format!(
                "unexpected _docID {old_doc_id} returned in {collection_name} export chunk"
            )));
        }
        if !seen.insert(old_doc_id.clone()) {
            return Err(StoreMigrationError::Export(format!(
                "duplicate _docID {old_doc_id} returned in {collection_name} export chunk"
            )));
        }
        out.push((old_doc_id, fields));
    }
    if seen.len() != expected.len() {
        return Err(StoreMigrationError::Export(format!(
            "partial export chunk for {collection_name}: requested {} docs, received {}",
            expected.len(),
            seen.len()
        )));
    }
    Ok(out)
}

pub(super) async fn read_doc_acp(
    acp: &dyn acp::DocumentACP,
    nac_owner: &identity::Did,
    cv: &CollectionVersion,
    old_doc_id: &str,
) -> Result<(
    Option<identity::Did>,
    Option<String>,
    Vec<acp::DocumentRelationship>,
)> {
    let Some(policy) = cv.policy.as_ref() else {
        return Ok((None, None, Vec::new()));
    };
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
    Ok((owner, Some(policy.resource_name.clone()), rels))
}

pub(super) async fn export_custom_rows(
    node: &Arc<EmbeddedNode>,
    nac_owner: &identity::Did,
    cv: &CollectionVersion,
    col_idx: u32,
    source_doc_counts: &mut RapidHashMap<String, usize>,
    observed_actors: &mut BTreeSet<String>,
    spill: &mut SpillWriter,
) -> Result<Vec<ExportedCustomDocument>> {
    let doc_ids = list_collection_doc_ids(node, nac_owner, &cv.name).await?;
    source_doc_counts.insert(cv.name.clone(), doc_ids.len());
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
            let fields_spill = spill.append_fields(col_idx, &fields)?;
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
    if docs.len() != doc_ids.len() {
        return Err(StoreMigrationError::Export(format!(
            "custom collection {} exported {} docs, expected {}",
            cv.name,
            docs.len(),
            doc_ids.len()
        )));
    }
    Ok(docs)
}
