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

/// Of rows that share one identity, a client keeps the one it stored itself:
/// over HTTP it learns of no other owner.
async fn keep_own_rows(txn: &ConfigApplyTxn<'_>, name: &str, rows: &mut Vec<Value>) -> Result<()> {
    let doc_id = |row: &Value| row["_docID"].as_str().unwrap_or_default().to_owned();
    let ids: Vec<_> = rows.iter().map(doc_id).collect();
    let own = txn.documents_owned_by_actor(name, &ids).await?;
    if own.len() == 1 {
        rows.retain(|row| own.contains(&doc_id(row)));
    }
    Ok(())
}

/// [`keep_own_rows`] for every identity several of `rows` share.
pub(crate) async fn keep_own_twins(
    txn: &ConfigApplyTxn<'_>,
    collection: Collection,
    rows: &mut Vec<Value>,
) -> Result<()> {
    let mut by_identity: BTreeMap<_, Vec<Value>> = BTreeMap::new();
    for row in rows.drain(..) {
        let text = |field: &str| row[field].as_str().unwrap_or_default().to_owned();
        by_identity
            .entry((text("tenant_id"), text(collection.unique_field())))
            .or_default()
            .push(row);
    }
    for mut twins in by_identity.into_values() {
        if twins.len() > 1 {
            keep_own_rows(txn, collection.graphql_type(), &mut twins).await?;
        }
        rows.append(&mut twins);
    }
    Ok(())
}

/// Every `collection` row of `node_did` that [`ConfigApplyTxn::admitted_configuration`]
/// admits, decoded by `decode` from its document ID, its tenant and its
/// `fields`. A contained
/// row that does not decode is left out alone, and so is one a client did not
/// store itself: nobody admitted it for that client.
pub(crate) async fn list_records<T, F>(
    txn: &ConfigApplyTxn<'_>,
    collection: Collection,
    node_did: &str,
    fields: &[&str],
    decode: F,
) -> Result<Vec<T>>
where
    F: Fn(&str, &str, Value) -> Result<T>,
{
    let name = collection.graphql_type();
    let tenant_field = if super::projection::collection_supports_tenant_id(collection) {
        "tenant_id "
    } else {
        ""
    };
    let (response, contained) = txn
        .admitted_configuration(
            node_did,
            &format!(
                r#"{{ {name}(filter: {{ node_did: {{ _eq: "{}" }} }}) {{ _docID {tenant_field}{} }} }}"#,
                escape_graphql_string(node_did),
                fields.join(" ")
            ),
            &[name],
        )
        .await?;
    let mut rows = graphql_rows_from_response(&response, name);
    keep_own_twins(txn, collection, &mut rows).await?;
    let mut decoded = Vec::with_capacity(rows.len());
    for mut row in rows {
        let object = row
            .as_object_mut()
            .context("configuration row must be an object")?;
        let doc_id = object.remove("_docID");
        let tenant = object.remove("tenant_id");
        let tenant_id = tenant
            .as_ref()
            .and_then(Value::as_str)
            .unwrap_or(gents_store::identity::DEFAULT_TENANT_ID);
        let doc_id = doc_id.as_ref().and_then(Value::as_str).unwrap_or_default();
        match decode(doc_id, tenant_id, row) {
            Ok(value) => decoded.push(value),
            Err(error)
                if contained.contains(doc_id)
                    || (txn.is_client()
                        && !txn
                            .documents_owned_by_actor(name, &[doc_id.to_owned()])
                            .await?
                            .contains(doc_id)) =>
            {
                tracing::warn!(
                    collection = name,
                    doc_id,
                    error = %format!("{error:#}"),
                    "leaving out a configuration row that does not decode"
                );
            }
            Err(error) => return Err(error),
        }
    }
    Ok(decoded)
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
            .execute_configuration(
                owner,
                &format!("{{ {name}(filter: {filter}) {{ {selection} }} }}"),
                &[name],
            )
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
            if rows.len() > 1 {
                keep_own_rows(txn, name, &mut rows).await?;
            }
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

#[cfg(test)]
mod admission_tests {
    use crate::test_support::SignedHome;
    use gents_store::identity::{GrantSet, NodeIdentity as _};
    use serde_json::{json, Value};

    /// The inference lists decode the documents admitted under their Node.
    #[nuclei::test]
    async fn inference_lists_decode_admitted_documents() {
        let home = SignedHome::start(
            "elsewhere-inference-rows",
            gents_store::node_extension::Extensions::none(),
        )
        .await;
        home.create_agent("Listed", &crate::test_support::AdmitAllProfiles)
            .await;
        let node_did = home.node_did().to_owned();
        let unrelated = nuclei::task::spawn_blocking(|| {
            gents_store::test_support::test_identity("elsewhere-inference-rows-unrelated")
        })
        .await;
        GrantSet::AgentBaseline
            .grant(&home.node_access(), &unrelated.did().parse().unwrap())
            .await
            .unwrap();
        let foreign = home.client_access(&unrelated);
        crate::test_support::bootstrap_signed_test_node(&foreign, unrelated.did()).await;
        let own_node = foreign
            .transact_readonly("test.elsewhere.node", |txn| {
                let unrelated = &unrelated;
                Box::pin(
                    async move { crate::registered_node_doc_in_txn(txn, unrelated.did()).await },
                )
            })
            .await
            .unwrap();
        let listed = async || {
            let mut listed = Vec::new();
            for access in [&home.node_access(), &home.user_access] {
                let rows = access
                    .transact_readonly("test.elsewhere.list", |txn| {
                        let node_did = &node_did;
                        Box::pin(async move {
                            let backends =
                                crate::list_inference_backends_in_txn(txn, node_did).await?;
                            let profiles =
                                crate::list_inference_profiles_in_txn(txn, node_did).await?;
                            let default_tenant =
                                crate::list_inference_profiles_for_tenant_in_txn(txn, node_did, "")
                                    .await?;
                            Ok::<_, anyhow::Error>([
                                serde_json::to_value(backends)?,
                                serde_json::to_value(profiles)?,
                                serde_json::to_value(default_tenant)?,
                            ])
                        })
                    })
                    .await
                    .unwrap();
                listed.push(rows);
            }
            listed
        };
        let before = listed().await;
        assert!(before
            .iter()
            .all(|[backends, profiles, _]| backends != &json!([]) && profiles != &json!([])));
        let elsewhere: [(&str, &str, &str, Value); 2] = [
            (
                "InferenceProfile",
                gents_protocol::schemas::INFERENCE_PROFILE,
                "reader",
                json!({"node_did": node_did, "tenant_id": "", "profile_id": "elsewhere"}),
            ),
            (
                "InferenceBackendMetadata",
                gents_protocol::schemas::INFERENCE_BACKEND_METADATA,
                "reader",
                json!({"_nodeID": own_node, "node_did": node_did, "backend_id": "elsewhere"}),
            ),
        ];
        for (collection, sdl, relation, input) in &elsewhere {
            let doc = foreign
                .transact_write("test.elsewhere.create", |txn| {
                    let input = json!({"input": input});
                    Box::pin(async move {
                        let created = txn
                            .execute_client_signed_create(
                                &format!("mutation($input: {collection}MutationInputArg!) {{ create_{collection}(input: $input) {{ _docID }} }}"),
                                &input,
                                sdl,
                            )
                            .await?;
                        Ok::<_, anyhow::Error>(gents_store::graphql::created_doc_id(
                            &created, collection,
                        )?)
                    })
                })
                .await
                .unwrap();
            for reader in [node_did.as_str(), home.user.did()] {
                foreign
                    .add_actor_relationship(collection, &doc, relation, &reader.parse().unwrap())
                    .await
                    .unwrap();
            }
            let seen = home
                .node_access()
                .execute(&format!(
                    r#"{{ {collection}(filter: {{ _docID: {{ _eq: "{doc}" }} }}) {{ _docID }} }}"#
                ))
                .await
                .unwrap();
            assert_eq!(seen["data"][collection][0]["_docID"], json!(doc));
        }
        assert_eq!(listed().await, before);
    }
}
