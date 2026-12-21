use super::plan::DesiredStateApplyPlan;
use anyhow::{Context, Result};
use gents_store::collection::Collection;
use gents_store::config_client::schema_introspection::{self, SchemaField};
use gents_store::config_client::ConfigApplyTxn;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

pub(super) type IntrospectedFields = BTreeMap<String, Option<BTreeMap<String, SchemaField>>>;

const INTROSPECTION_PAGE: usize = 64;

fn event_source_schema_fields(source: &crate::EventSource) -> (Option<&str>, Option<&str>) {
    let correlation = source
        .correlation_field
        .as_deref()
        .map(str::trim)
        .filter(|field| !field.is_empty());
    let count_field = source
        .group
        .as_ref()
        .and_then(|group| group.expected_count.as_ref())
        .and_then(|count| match count {
            crate::EventGroupCount::SourceField { source_field } => Some(source_field.as_str()),
            crate::EventGroupCount::Fixed(_) => None,
        })
        .map(str::trim)
        .filter(|field| !field.is_empty());
    (correlation, count_field)
}

fn obligation_count_fields(candidate: &Value) -> Result<Vec<(String, String, String)>> {
    let entries = crate::deserialize_optional_surface_tools(
        candidate.get("entries").cloned().unwrap_or(Value::Null),
    )?;
    Ok(entries
        .unwrap_or_default()
        .into_iter()
        .filter_map(|entry| match entry {
            crate::SurfaceToolDecl::Create(decl) => {
                let field = decl
                    .output_obligation
                    .as_ref()
                    .and_then(|obligation| obligation.expected_count_field.clone())?;
                Some((decl.tool_name.clone(), decl.collection.clone(), field))
            }
            crate::SurfaceToolDecl::Update(decl) => {
                let field = decl
                    .output_obligation
                    .as_ref()
                    .and_then(|obligation| obligation.expected_count_field.clone())?;
                Some((decl.tool_name.clone(), decl.collection.clone(), field))
            }
            crate::SurfaceToolDecl::Query(_) => None,
        })
        .collect())
}

fn event_source_filter(source: &crate::EventSource) -> Option<&str> {
    source
        .filter
        .as_deref()
        .map(str::trim)
        .filter(|filter| !filter.is_empty())
}

fn schema_targets(collection: Collection, candidate: &Value) -> Vec<String> {
    match collection {
        Collection::EventSource => {
            super::projection::decode_desired_state_document::<crate::EventSource>(candidate)
                .ok()
                .filter(|source| {
                    event_source_schema_fields(source) != (None, None)
                        || event_source_filter(source).is_some()
                })
                .map(|source| source.source_collection)
                .into_iter()
                .collect()
        }
        Collection::DatastoreToolSurface => obligation_count_fields(candidate)
            .map(|fields| {
                fields
                    .into_iter()
                    .map(|(_, collection, _)| collection)
                    .collect()
            })
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

pub(super) async fn prefetch_declared_fields(
    txn: &ConfigApplyTxn<'_>,
    plan: &DesiredStateApplyPlan,
    introspected: &mut IntrospectedFields,
) -> Result<()> {
    let wanted: Vec<String> = plan
        .documents()
        .iter()
        .flat_map(|document| {
            [&document.add, &document.update]
                .into_iter()
                .flat_map(|payload| schema_targets(document.collection, payload))
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter(|collection| {
            !introspected.contains_key(collection)
                && schema_introspection::introspection_query(collection).is_ok()
        })
        .collect();
    for page in wanted.chunks(INTROSPECTION_PAGE) {
        let names: Vec<&str> = page.iter().map(String::as_str).collect();
        let query = schema_introspection::introspection_query_many(&names)?;
        let response = txn.execute(&query).await?;
        let schemas =
            schema_introspection::parse_collection_schemas(response.get("data"), names.len());
        for (name, schema) in names.into_iter().zip(schemas) {
            introspected.insert(
                name.to_owned(),
                schema.map(|schema| {
                    schema
                        .fields
                        .into_iter()
                        .map(|field| (field.name.clone(), field))
                        .collect()
                }),
            );
        }
    }
    Ok(())
}

pub(super) async fn declared_fields<'a>(
    txn: &ConfigApplyTxn<'_>,
    collection: &str,
    introspected: &'a mut IntrospectedFields,
) -> Result<Option<&'a BTreeMap<String, SchemaField>>> {
    if !introspected.contains_key(collection) {
        if let Ok(query) = schema_introspection::introspection_query(collection) {
            let response = txn.execute(&query).await?;
            let fields =
                schema_introspection::parse_collection_schema(response.get("data")).map(|schema| {
                    schema
                        .fields
                        .into_iter()
                        .map(|field| (field.name.clone(), field))
                        .collect::<BTreeMap<_, _>>()
                });
            introspected.insert(collection.to_owned(), fields);
        }
    }
    Ok(introspected.get(collection).and_then(Option::as_ref))
}

pub async fn collection_is_installed(txn: &ConfigApplyTxn<'_>, collection: &str) -> Result<bool> {
    Ok(
        declared_fields(txn, collection, &mut IntrospectedFields::new())
            .await?
            .is_some(),
    )
}

pub(super) async fn validate_output_obligation_count_fields(
    txn: &ConfigApplyTxn<'_>,
    candidate: &Value,
    introspected: &mut IntrospectedFields,
) -> Result<()> {
    let surface_id = candidate
        .get("surface_id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    for (tool_name, collection, field) in obligation_count_fields(candidate)? {
        let field = field.as_str();
        let Some(fields) = declared_fields(txn, &collection, introspected).await? else {
            continue;
        };
        match fields.get(field) {
            Some(declared)
                if schema_introspection::can_hold_canonical_count(declared.named_type()) => {}
            Some(declared) => anyhow::bail!(
                "DatastoreToolSurface {surface_id} tool {:?} output_obligation.expected_count_field {field:?} names a {} field of {}, which cannot carry the count; the runtime parses an integer or its canonical decimal spelling out of the call argument",
                tool_name,
                declared.type_name,
                collection,
            ),
            None => anyhow::bail!(
                "DatastoreToolSurface {surface_id} tool {:?} output_obligation.expected_count_field {field:?} does not exist on {}",
                tool_name,
                collection,
            ),
        }
    }
    Ok(())
}

pub(super) async fn validate_event_source_live_fields(
    txn: &ConfigApplyTxn<'_>,
    candidate: &Value,
    introspected: &mut IntrospectedFields,
) -> Result<()> {
    let source: crate::EventSource = super::projection::decode_desired_state_document(candidate)
        .context("decoding EventSource for live-field validation")?;
    let (correlation, count_field) = event_source_schema_fields(&source);
    let filter = event_source_filter(&source);
    if correlation.is_none() && count_field.is_none() && filter.is_none() {
        return Ok(());
    }
    let Some(fields) = declared_fields(txn, &source.source_collection, introspected).await? else {
        return Ok(());
    };
    if let Some(filter) = filter {
        for field in gents_store::graphql::graphql_filter_top_level_fields(filter)? {
            if field != "_docID" && !fields.contains_key(&field) {
                let available = fields
                    .keys()
                    .filter(|name| {
                        !schema_introspection::is_aggregate_pseudo_field(name)
                            && (!name.starts_with('_') || name.as_str() == "_docID")
                    })
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .join(", ");
                anyhow::bail!(
                    "EventSource {} filter references unknown field {:?} on {}; available fields: [{}]",
                    source.event_source_id,
                    field,
                    source.source_collection,
                    available
                );
            }
        }
    }
    if let Some(field) = correlation {
        match fields.get(field) {
            Some(declared) if declared.named_type() == "String" => {}
            Some(declared) => anyhow::bail!(
                "EventSource {} correlation_field {:?} must be String, found {}",
                source.event_source_id,
                field,
                declared.type_name
            ),
            None => anyhow::bail!(
                "EventSource {} correlation_field {:?} does not exist on {}",
                source.event_source_id,
                field,
                source.source_collection
            ),
        }
    }
    if let Some(field) = count_field {
        match fields.get(field) {
            Some(declared)
                if schema_introspection::can_hold_canonical_count(declared.named_type()) => {}
            Some(declared) => anyhow::bail!(
                "EventSource {} expected_count_field {:?} names a {} field of {}, which cannot \
                 carry the count; the runtime parses an integer or its canonical decimal spelling \
                 out of the source document",
                source.event_source_id,
                field,
                declared.type_name,
                source.source_collection
            ),
            None => anyhow::bail!(
                "EventSource {} expected_count_field {:?} does not exist on {}",
                source.event_source_id,
                field,
                source.source_collection
            ),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gents_store::config_client::ConfigAccess;
    use serde_json::json;

    use super::*;

    #[nuclei::test]
    async fn event_source_live_validation_rejects_unknown_filter_fields() {
        let node = Arc::new(defra_node::Node::builder().build().await.unwrap());
        node.add_collection(
            "type MeterOutcome { terminal_state: String source_handoff_id: String }",
        )
        .await
        .unwrap();
        let bad = json!({
            "node_did": "did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK",
            "event_source_id": "bad-field",
            "source_collection": "MeterOutcome",
            "filter": r#"{status: {_eq: "completed"}}"#
        });
        let good = json!({
            "node_did": "did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK",
            "event_source_id": "good-field",
            "source_collection": "MeterOutcome",
            "filter": r#"{_and: [{terminal_state: {_eq: "completed"}}, {source_handoff_id: {_like: "redline-%"}}]}"#
        });
        let error = ConfigAccess::transact_local_readonly(&node, None, "test.bad_filter", |txn| {
            let bad = bad.clone();
            Box::pin(async move {
                validate_event_source_live_fields(txn, &bad, &mut IntrospectedFields::new()).await
            })
        })
        .await
        .expect_err("unknown filter field must fail live schema validation");
        let message = format!("{error:#}");
        assert!(
            message.contains("\"status\"")
                && message.contains("terminal_state")
                && message.contains("source_handoff_id"),
            "error should name the unknown field and available fields: {message}"
        );
        ConfigAccess::transact_local_readonly(&node, None, "test.good_filter", |txn| {
            let good = good.clone();
            Box::pin(async move {
                validate_event_source_live_fields(txn, &good, &mut IntrospectedFields::new()).await
            })
        })
        .await
        .expect("declared filter fields should pass live schema validation");
        node.shutdown().await.expect("shut down test node");
    }
}
