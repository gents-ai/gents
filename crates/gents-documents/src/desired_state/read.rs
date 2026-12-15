#[cfg(test)]
use super::plan::{
    document_identity, ensure_expectations_hold, DesiredStateApplyPlan, DesiredStateExpectation,
};
use super::projection::config_projection;
#[cfg(test)]
use super::projection::desired_state_document_digest;
use anyhow::{Context, Result};
use gents_protocol::graphql::graphql_rows_from_response;
use gents_store::collection::Collection;
use gents_store::config_client::ConfigApplyTxn;
use gents_store::graphql::{escape_graphql_string, graphql_string_list_literal};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

const READ_RECORDS_PAGE_SIZE: usize = 256;

pub(super) type DesiredStateRecordKey = (Collection, String, String, String);
pub(super) type DesiredStateRecord = (String, Value);

#[cfg(test)]
nuclei::task_local! {
    static DESIRED_STATE_READ_PAGE_QUERIES: std::sync::Arc<std::sync::atomic::AtomicUsize>;
}

#[cfg(test)]
fn record_desired_state_read_page_query() {
    let _ = DESIRED_STATE_READ_PAGE_QUERIES
        .try_with(|queries| queries.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
}

#[cfg(test)]
pub(crate) async fn count_desired_state_read_page_queries<F>(future: F) -> (F::Output, usize)
where
    F: std::future::Future,
{
    let queries = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let output = DESIRED_STATE_READ_PAGE_QUERIES
        .scope(queries.clone(), future)
        .await;
    (output, queries.load(std::sync::atomic::Ordering::Relaxed))
}

pub async fn read_record(
    txn: &ConfigApplyTxn<'_>,
    collection: Collection,
    owner: &str,
    id: &str,
) -> Result<Option<(String, Value)>> {
    Ok(read_records(txn, collection, owner, &[id])
        .await?
        .remove(id))
}

pub async fn read_record_scoped(
    txn: &ConfigApplyTxn<'_>,
    collection: Collection,
    owner: &str,
    tenant_id: &str,
    id: &str,
) -> Result<Option<(String, Value)>> {
    let effective_tenant = if super::projection::collection_supports_tenant_id(collection) {
        tenant_id
    } else {
        gents_store::identity::DEFAULT_TENANT_ID
    };
    let mut records =
        read_records_paged_scoped(txn, collection, owner, &[id], READ_RECORDS_PAGE_SIZE).await?;
    Ok(records.remove(&(effective_tenant.to_owned(), id.to_owned())))
}

pub async fn read_records(
    txn: &ConfigApplyTxn<'_>,
    collection: Collection,
    owner: &str,
    ids: &[&str],
) -> Result<BTreeMap<String, (String, Value)>> {
    read_records_paged(txn, collection, owner, ids, READ_RECORDS_PAGE_SIZE).await
}

#[cfg(test)]
pub(crate) async fn read_records_with_page_size(
    txn: &ConfigApplyTxn<'_>,
    collection: Collection,
    owner: &str,
    ids: &[&str],
    page_size: usize,
) -> Result<BTreeMap<String, (String, Value)>> {
    read_records_paged(txn, collection, owner, ids, page_size).await
}

async fn read_records_paged(
    txn: &ConfigApplyTxn<'_>,
    collection: Collection,
    owner: &str,
    ids: &[&str],
    page_size: usize,
) -> Result<BTreeMap<String, (String, Value)>> {
    let scoped = read_records_paged_scoped(txn, collection, owner, ids, page_size).await?;
    let mut grouped: BTreeMap<String, Vec<(String, DesiredStateRecord)>> = BTreeMap::new();
    for ((tenant_id, id), record) in scoped {
        grouped.entry(id).or_default().push((tenant_id, record));
    }
    let mut out = BTreeMap::new();
    for (id, mut entries) in grouped {
        if entries.len() == 1 {
            out.insert(id, entries.pop().expect("single entry").1);
        } else if let Some(pos) = entries
            .iter()
            .position(|(tenant_id, _)| tenant_id == gents_store::identity::DEFAULT_TENANT_ID)
        {
            out.insert(id, entries.swap_remove(pos).1);
        } else {
            anyhow::bail!(
                "multiple live {} documents share owner {owner:?} and ID {id:?} across tenants",
                collection.graphql_type()
            );
        }
    }
    Ok(out)
}

async fn read_records_paged_scoped(
    txn: &ConfigApplyTxn<'_>,
    collection: Collection,
    owner: &str,
    ids: &[&str],
    page_size: usize,
) -> Result<BTreeMap<(String, String), (String, Value)>> {
    let mut unique_ids = BTreeSet::new();
    for id in ids {
        anyhow::ensure!(
            !owner.trim().is_empty() && !id.trim().is_empty(),
            "configuration reference requires owner and ID"
        );
        if collection.keyed_by_owner() {
            anyhow::ensure!(*id == owner, "{collection} reference must match owner");
        }
        unique_ids.insert(*id);
    }
    let mut out = BTreeMap::new();
    if unique_ids.is_empty() {
        return Ok(out);
    }
    let fields = if collection == Collection::InferenceBackend {
        crate::inference_backend::backend_metadata_fields()?
    } else {
        config_projection(collection, None)?.0
    };
    let supports_tenant = super::projection::collection_supports_tenant_id(collection);
    let selection = if supports_tenant {
        format!("_docID tenant_id {}", fields.join(" "))
    } else {
        format!("_docID {}", fields.join(" "))
    };
    let name = collection.graphql_type();
    let unique_field = collection.unique_field();
    let ordered: Vec<&str> = unique_ids.into_iter().collect();
    for page in ordered.chunks(page_size.max(1)) {
        let filter = if collection.keyed_by_owner() {
            format!(
                r#"{{ node_did: {{ _eq: "{}" }} }}"#,
                escape_graphql_string(owner)
            )
        } else {
            format!(
                r#"{{ node_did: {{ _eq: "{}" }}, {unique_field}: {{ _in: {} }} }}"#,
                escape_graphql_string(owner),
                graphql_string_list_literal(page.iter().copied())
            )
        };
        let response = txn
            .execute(&format!("{{ {name}(filter: {filter}) {{ {selection} }} }}"))
            .await?;
        #[cfg(test)]
        record_desired_state_read_page_query();
        let mut by_key: BTreeMap<(String, String), Vec<Value>> = BTreeMap::new();
        for row in graphql_rows_from_response(&response, name) {
            let id = row
                .get(unique_field)
                .and_then(Value::as_str)
                .context("configuration row missing logical ID")?
                .to_owned();
            let tenant_id = if supports_tenant {
                row.get("tenant_id")
                    .and_then(Value::as_str)
                    .unwrap_or(gents_store::identity::DEFAULT_TENANT_ID)
                    .to_owned()
            } else {
                gents_store::identity::DEFAULT_TENANT_ID.to_owned()
            };
            by_key.entry((tenant_id, id)).or_default().push(row);
        }
        for ((tenant_id, id), mut rows) in by_key {
            anyhow::ensure!(
                rows.len() <= 1,
                "multiple live {name} documents share owner {owner:?}, tenant {tenant_id:?}, and ID {id:?}"
            );
            let mut row = rows.pop().context("grouped configuration row is empty")?;
            let doc_id = row
                .as_object_mut()
                .context("configuration row must be an object")?
                .remove("_docID")
                .and_then(|value| value.as_str().map(str::to_owned))
                .context("configuration row missing physical ID")?;
            if supports_tenant
                && row
                    .get("tenant_id")
                    .and_then(Value::as_str)
                    .is_some_and(str::is_empty)
            {
                if let Some(obj) = row.as_object_mut() {
                    obj.remove("tenant_id");
                }
            }
            if collection == Collection::InferenceBackend {
                let metadata: crate::InferenceBackendMetadata = serde_json::from_value(row)?;
                row = serde_json::to_value(metadata.into_backend()?)?;
            }
            let (_, value) = config_projection(collection, Some(&row))?;
            out.insert(
                (tenant_id, id),
                (doc_id, value.context("canonical projection missing")?),
            );
        }
    }
    Ok(out)
}

pub(super) async fn read_identity_records(
    txn: &ConfigApplyTxn<'_>,
    identities: &[(Collection, String, String, String)],
) -> Result<BTreeMap<DesiredStateRecordKey, DesiredStateRecord>> {
    let mut requested: BTreeMap<(Collection, String), BTreeSet<String>> = BTreeMap::new();
    for (collection, owner, _, id) in identities {
        requested
            .entry((*collection, owner.clone()))
            .or_default()
            .insert(id.clone());
    }

    let mut records = BTreeMap::new();
    for ((collection, owner), ids) in requested {
        let ids = ids.into_iter().collect::<Vec<_>>();
        let id_refs = ids.iter().map(String::as_str).collect::<Vec<_>>();
        for ((tenant_id, id), record) in
            read_records_paged_scoped(txn, collection, &owner, &id_refs, READ_RECORDS_PAGE_SIZE)
                .await?
        {
            records.insert((collection, owner.clone(), tenant_id, id), record);
        }
    }
    Ok(records)
}

pub async fn read_desired_state_document_in_txn(
    txn: &ConfigApplyTxn<'_>,
    collection: Collection,
    node_did: &str,
    unique_value: &str,
) -> Result<Option<Value>> {
    Ok(read_record(txn, collection, node_did, unique_value)
        .await?
        .map(|(_, value)| super::projection::strip_tenant_metadata(&value)))
}

pub async fn read_desired_state_documents_in_txn(
    txn: &ConfigApplyTxn<'_>,
    collection: Collection,
    owner: &str,
    ids: &[&str],
) -> Result<BTreeMap<String, Value>> {
    Ok(read_records(txn, collection, owner, ids)
        .await?
        .into_iter()
        .map(|(id, (_, value))| (id, super::projection::strip_tenant_metadata(&value)))
        .collect())
}

pub async fn read_desired_state_typed_in_txn<T>(
    txn: &ConfigApplyTxn<'_>,
    collection: Collection,
    owner: &str,
    id: &str,
) -> Result<Option<T>>
where
    T: serde::de::DeserializeOwned,
{
    read_record(txn, collection, owner, id)
        .await?
        .map(|(_, value)| {
            super::projection::decode_desired_state_document(&value)
                .with_context(|| format!("decoding {} {id:?}", collection.graphql_type()))
        })
        .transpose()
}

pub async fn read_desired_state_typed_scoped_in_txn<T>(
    txn: &ConfigApplyTxn<'_>,
    collection: Collection,
    owner: &str,
    tenant_id: &str,
    id: &str,
) -> Result<Option<T>>
where
    T: serde::de::DeserializeOwned,
{
    read_record_scoped(txn, collection, owner, tenant_id, id)
        .await?
        .map(|(_, value)| {
            super::projection::decode_desired_state_document(&value)
                .with_context(|| format!("decoding {} {id:?}", collection.graphql_type()))
        })
        .transpose()
}

pub async fn read_desired_state_typed_record_in_txn<T>(
    txn: &ConfigApplyTxn<'_>,
    collection: Collection,
    owner: &str,
    id: &str,
) -> Result<Option<(String, T)>>
where
    T: serde::de::DeserializeOwned,
{
    read_record(txn, collection, owner, id)
        .await?
        .map(|(doc_id, value)| {
            let decoded = super::projection::decode_desired_state_document(&value)
                .with_context(|| format!("decoding {} {id:?}", collection.graphql_type()))?;
            Ok((doc_id, decoded))
        })
        .transpose()
}

pub async fn read_desired_state_typed_records_in_txn<T>(
    txn: &ConfigApplyTxn<'_>,
    collection: Collection,
    owner: &str,
    ids: &[&str],
) -> Result<BTreeMap<String, (String, T)>>
where
    T: serde::de::DeserializeOwned,
{
    read_records(txn, collection, owner, ids)
        .await?
        .into_iter()
        .map(|(id, (doc_id, value))| {
            let decoded = super::projection::decode_desired_state_document(&value)
                .with_context(|| format!("decoding {} {id:?}", collection.graphql_type()))?;
            Ok((id, (doc_id, decoded)))
        })
        .collect()
}

#[cfg(test)]
pub(crate) async fn expect_existing_documents_unchanged(
    txn: &ConfigApplyTxn<'_>,
    plan: &DesiredStateApplyPlan,
) -> Result<()> {
    let identities = plan
        .documents()
        .iter()
        .map(|document| {
            let (owner, id) = document_identity(document.collection, &document.add)?;
            let tenant_id = super::plan::document_tenant_id(document.collection, &document.add);
            Ok((
                document.collection,
                owner.to_owned(),
                tenant_id.to_owned(),
                id.to_owned(),
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    let records = read_identity_records(txn, &identities).await?;
    let mut expected = Vec::new();
    for document in plan.documents() {
        let (owner, id) = document_identity(document.collection, &document.add)?;
        let tenant_id = super::plan::document_tenant_id(document.collection, &document.add);
        if records.contains_key(&(
            document.collection,
            owner.to_owned(),
            tenant_id.to_owned(),
            id.to_owned(),
        )) {
            expected.push(DesiredStateExpectation {
                collection: document.collection,
                owner: owner.to_owned(),
                id: id.to_owned(),
                digest: Some(desired_state_document_digest(&document.add)?),
            });
        }
    }
    let guarded = DesiredStateApplyPlan::new(Vec::new())?.with_expected(expected)?;
    ensure_expectations_hold(txn, &guarded).await
}
