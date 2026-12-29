use std::sync::Arc;

use defra_node::Node as EmbeddedNode;
use rapidhash::{HashSetExt, RapidHashSet};
use schema::{CollectionVersion, FieldKind, ScalarKind};
use serde_json::{json, Map, Value};

use crate::config_client::ConfigAccess;
use crate::local::store_migration::{Result, StoreMigrationError};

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
    Ok(
        gents_protocol::graphql::graphql_rows_from_response(&response, collection_name)
            .into_iter()
            .filter_map(|row| row.get("_docID").and_then(Value::as_str).map(str::to_owned))
            .collect(),
    )
}

pub(super) async fn fetch_row_chunk(
    node: &Arc<EmbeddedNode>,
    nac_owner: &identity::Did,
    collection_name: &str,
    query: &str,
    ids: &[String],
) -> Result<Vec<(String, Map<String, Value>)>> {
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
    let Some(arr) = response
        .pointer_mut(&format!("/data/{collection_name}"))
        .and_then(Value::as_array_mut)
    else {
        return Ok(Vec::new());
    };
    let mut out = Vec::with_capacity(arr.len());
    for row in arr.drain(..) {
        let Value::Object(mut fields) = row else {
            continue;
        };
        let Some(old_doc_id) = fields.remove("_docID").and_then(|v| match v {
            Value::String(s) => Some(s),
            _ => None,
        }) else {
            continue;
        };
        out.push((old_doc_id, fields));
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
