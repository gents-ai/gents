use std::fmt::Write as _;
use std::sync::Arc;

use defra_node::Node as EmbeddedNode;
use rapidhash::RapidHashMap;
use serde_json::{json, Map, Value};

use super::stage::StagedMigrationWriteCap;
use super::DerivedAgentEntry;
use crate::config_client::ConfigAccess;
use crate::graphql::{
    commit_holds_field, document_composite_version, escape_graphql_string, mutation_documents,
    FIELD_COMMIT_SELECTION,
};
use crate::local::store_migration::deployment::{ActorClass, CustodyVerdict};
use crate::local::store_migration::{AcpProvider, Result, StoreMigrationError};

pub(super) const PHASE1_CREATE_BATCH_MAX_DOCS: usize = 64;
pub(super) const PHASE1_CREATE_BATCH_MAX_BYTES: usize = 512 * 1024;
pub(super) const FIELD_COMMIT_ALIAS_BATCH: usize = 32;
pub(super) const PHASE2_UPDATE_BATCH_MAX_DOCS: usize = 32;

pub(super) fn json_map_byte_len(map: &Map<String, Value>) -> usize {
    map.iter().fold(2usize, |acc, (k, v)| {
        acc.saturating_add(k.len())
            .saturating_add(4)
            .saturating_add(json_value_byte_len(v))
    })
}

fn json_value_byte_len(val: &Value) -> usize {
    match val {
        Value::Null | Value::Bool(true) => 4,
        Value::Bool(false) => 5,
        Value::Number(n) => n.to_string().len(),
        Value::String(s) => s.len().saturating_add(2),
        Value::Array(items) => items.iter().fold(2usize, |acc, item| {
            acc.saturating_add(json_value_byte_len(item))
                .saturating_add(1)
        }),
        Value::Object(map) => json_map_byte_len(map),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn execute_mutation_as(
    staged: &Arc<EmbeddedNode>,
    provider: AcpProvider,
    write_cap: Option<StagedMigrationWriteCap>,
    nac_owner: &identity::Did,
    owner_did: &identity::Did,
    actor_class: ActorClass,
    derived_agents: &RapidHashMap<String, DerivedAgentEntry>,
    collection_name: &str,
    mutation: &str,
    variables: &Value,
) -> Result<Value> {
    match actor_class {
        ActorClass::ManagedAgent => {
            let entry = derived_agents.get(owner_did.as_str()).ok_or_else(|| {
                StoreMigrationError::OwnerCustodyRefused {
                    collection: collection_name.to_owned(),
                    doc_id: String::new(),
                    owner_did: owner_did.as_str().to_owned(),
                    verdict: CustodyVerdict::RefuseAgentDerivationMismatch,
                }
            })?;
            let access = ConfigAccess::local_with_agent_signer(
                Arc::clone(staged),
                owner_did.clone(),
                entry.signer.clone(),
            )
            .map_err(|error| StoreMigrationError::Replay(error.to_string()))?;
            access
                .transact_write::<_, crate::config_client::ConfigClientError, _>(
                    "store_migration.agent",
                    |txn| {
                        let mutation = mutation.to_owned();
                        let variables = variables.clone();
                        Box::pin(
                            async move { txn.execute_with_variables(&mutation, &variables).await },
                        )
                    },
                )
                .await
                .map_err(|error| StoreMigrationError::Replay(error.to_string()))
        }
        ActorClass::User if provider == AcpProvider::Local => {
            let cap = write_cap.ok_or_else(|| StoreMigrationError::OwnerCustodyRefused {
                collection: collection_name.to_owned(),
                doc_id: String::new(),
                owner_did: owner_did.as_str().to_owned(),
                verdict: CustodyVerdict::RefuseUserCustodyUnavailable,
            })?;
            ConfigAccess::execute_staged_migration_write_as_actor(
                cap,
                staged,
                nac_owner,
                owner_did,
                mutation,
                variables,
                "store_migration.user",
            )
            .await
            .map_err(|error| StoreMigrationError::Replay(error.to_string()))
        }
        ActorClass::User => Err(StoreMigrationError::OwnerCustodyRefused {
            collection: collection_name.to_owned(),
            doc_id: String::new(),
            owner_did: owner_did.as_str().to_owned(),
            verdict: CustodyVerdict::RefuseUserCustodyUnavailable,
        }),
        ActorClass::Node => {
            ConfigAccess::transact_local_write::<_, crate::config_client::ConfigClientError, _>(
                staged,
                Some(owner_did.clone()),
                "store_migration.node",
                |txn| {
                    let mutation = mutation.to_owned();
                    let variables = variables.clone();
                    Box::pin(async move { txn.execute_with_variables(&mutation, &variables).await })
                },
            )
            .await
            .map_err(|error| StoreMigrationError::Replay(error.to_string()))
        }
        ActorClass::ExternalActor if provider == AcpProvider::Local => {
            let cap = write_cap.ok_or_else(|| StoreMigrationError::OwnerCustodyRefused {
                collection: collection_name.to_owned(),
                doc_id: String::new(),
                owner_did: owner_did.as_str().to_owned(),
                verdict: CustodyVerdict::RefuseExternalOwnerUnreachable,
            })?;
            ConfigAccess::execute_staged_migration_write_as_actor(
                cap,
                staged,
                nac_owner,
                owner_did,
                mutation,
                variables,
                "store_migration.local_owner",
            )
            .await
            .map_err(|error| StoreMigrationError::Replay(error.to_string()))
        }
        ActorClass::ExternalActor => Err(StoreMigrationError::OwnerCustodyRefused {
            collection: collection_name.to_owned(),
            doc_id: String::new(),
            owner_did: owner_did.as_str().to_owned(),
            verdict: CustodyVerdict::RefuseExternalOwnerUnreachable,
        }),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn create_document_as(
    staged: &Arc<EmbeddedNode>,
    provider: AcpProvider,
    write_cap: Option<StagedMigrationWriteCap>,
    nac_owner: &identity::Did,
    owner_did: &identity::Did,
    actor_class: ActorClass,
    derived_agents: &RapidHashMap<String, DerivedAgentEntry>,
    collection_name: &str,
    input: Map<String, Value>,
    select_version: bool,
) -> Result<(String, Option<String>, Option<String>)> {
    let mut created = create_documents_batch_as(
        staged,
        provider,
        write_cap,
        nac_owner,
        owner_did,
        actor_class,
        derived_agents,
        collection_name,
        vec![input],
        select_version,
    )
    .await?;
    let (doc_id, composite) = created.pop().ok_or_else(|| {
        StoreMigrationError::Replay(format!("create_{collection_name} returned empty batch"))
    })?;
    Ok((doc_id, composite, None))
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn create_documents_batch_as(
    staged: &Arc<EmbeddedNode>,
    provider: AcpProvider,
    write_cap: Option<StagedMigrationWriteCap>,
    nac_owner: &identity::Did,
    owner_did: &identity::Did,
    actor_class: ActorClass,
    derived_agents: &RapidHashMap<String, DerivedAgentEntry>,
    collection_name: &str,
    inputs: Vec<Map<String, Value>>,
    select_version: bool,
) -> Result<Vec<(String, Option<String>)>> {
    let expected = inputs.len();
    if expected == 0 {
        return Ok(Vec::new());
    }
    let ver_sel = if select_version {
        " _version { cid height fieldName }"
    } else {
        ""
    };
    let mutation = format!(
        "mutation($inputs: [{collection_name}MutationInputArg!]!) {{ create_{collection_name}(input: $inputs) {{ _docID{ver_sel} }} }}"
    );
    let variables = json!({
        "inputs": inputs.into_iter().map(Value::Object).collect::<Vec<_>>()
    });
    let response = execute_mutation_as(
        staged,
        provider,
        write_cap,
        nac_owner,
        owner_did,
        actor_class,
        derived_agents,
        collection_name,
        &mutation,
        &variables,
    )
    .await?;
    let field_name = format!("create_{collection_name}");
    let rows = mutation_documents(&response, &field_name)
        .map_err(|error| StoreMigrationError::Replay(error.to_string()))?
        .unwrap_or_default();
    if rows.len() != expected {
        return Err(StoreMigrationError::Replay(format!(
            "batched {field_name} returned {} rows (expected {expected})",
            rows.len()
        )));
    }
    let mut results = Vec::with_capacity(expected);
    for (idx, row) in rows.iter().enumerate() {
        let doc_id = row
            .get("_docID")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                StoreMigrationError::Replay(format!(
                    "batched {field_name} row {idx} missing _docID"
                ))
            })?
            .to_owned();
        let composite = if select_version {
            document_composite_version(row, collection_name)
                .map_err(|error| StoreMigrationError::Replay(error.to_string()))?
                .map(|c| c.cid)
        } else {
            None
        };
        results.push((doc_id, composite));
    }
    Ok(results)
}

fn build_field_commit_batch_query(chunk: &[String]) -> String {
    let mut query = String::from("query {");
    for (idx, doc_id) in chunk.iter().enumerate() {
        let escaped = escape_graphql_string(doc_id);
        let _ = write!(
            query,
            r#" w{idx}: _commits(docID: "{escaped}") {{ {FIELD_COMMIT_SELECTION} }}"#
        );
    }
    query.push_str(" }");
    query
}

fn select_batched_field_commit_cids(
    response: &Value,
    chunk: &[String],
    field_name: &str,
) -> Result<Vec<Option<String>>> {
    let data = response
        .get("data")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            StoreMigrationError::Replay("batched _commits response missing data object".to_owned())
        })?;
    let mut selected = Vec::with_capacity(chunk.len());
    for (idx, doc_id) in chunk.iter().enumerate() {
        let commits = data
            .get(&format!("w{idx}"))
            .and_then(Value::as_array)
            .ok_or_else(|| {
                StoreMigrationError::Replay(format!(
                    "batched _commits response missing array for {doc_id}"
                ))
            })?;
        selected.push(highest_field_commit_cid(commits, field_name));
    }
    Ok(selected)
}

pub(super) async fn query_field_commit_cids_batch(
    staged: &Arc<EmbeddedNode>,
    nac_owner: &identity::Did,
    doc_ids: &[String],
    field_name: &str,
) -> Result<Vec<Option<String>>> {
    if doc_ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut results = Vec::with_capacity(doc_ids.len());
    for chunk in doc_ids.chunks(FIELD_COMMIT_ALIAS_BATCH) {
        let query = build_field_commit_batch_query(chunk);
        let response = ConfigAccess::read_local_as_nac_owner(
            staged,
            nac_owner,
            &query,
            "store_migration.field_commit_batch",
        )
        .await
        .map_err(|error| StoreMigrationError::Replay(error.to_string()))?;
        results.extend(select_batched_field_commit_cids(
            &response, chunk, field_name,
        )?);
    }
    Ok(results)
}

fn highest_field_commit_cid(commits: &[Value], field_name: &str) -> Option<String> {
    commits
        .iter()
        .filter(|v| commit_holds_field(v, field_name))
        .filter_map(|v| {
            let cid = v.get("cid")?.as_str()?;
            let height = v.get("height").and_then(Value::as_i64).unwrap_or(0);
            Some((height, cid))
        })
        .max_by_key(|(height, _)| *height)
        .map(|(_, cid)| cid.to_owned())
}

pub(super) struct VerifiedUpdateEntry {
    pub(super) collection_name: String,
    pub(super) new_doc_id: String,
    pub(super) update_input: Map<String, Value>,
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn apply_verified_updates_batch(
    staged: &Arc<EmbeddedNode>,
    provider: AcpProvider,
    write_cap: Option<StagedMigrationWriteCap>,
    nac_owner: &identity::Did,
    owner_did: &identity::Did,
    actor_class: ActorClass,
    derived_agents: &RapidHashMap<String, DerivedAgentEntry>,
    entries: Vec<VerifiedUpdateEntry>,
) -> Result<()> {
    if entries.is_empty() {
        return Ok(());
    }
    let label_collection = entries[0].collection_name.clone();
    let mut var_decls = String::new();
    let mut body = String::new();
    let mut vars = Map::with_capacity(entries.len() * 2);
    let mut expected: Vec<(String, String)> = Vec::with_capacity(entries.len());

    for (idx, entry) in entries.into_iter().enumerate() {
        if idx > 0 {
            var_decls.push_str(", ");
        }
        let _ = write!(
            var_decls,
            "$d{idx}: [ID!], $i{idx}: {}MutationInputArg!",
            entry.collection_name
        );
        let _ = write!(
            body,
            " u{idx}: update_{}(docID: $d{idx}, input: $i{idx}) {{ _docID }}",
            entry.collection_name
        );
        vars.insert(
            format!("d{idx}"),
            Value::Array(vec![Value::String(entry.new_doc_id.clone())]),
        );
        vars.insert(format!("i{idx}"), Value::Object(entry.update_input));
        expected.push((entry.collection_name, entry.new_doc_id));
    }
    let mutation = format!("mutation({var_decls}) {{{body} }}");
    let variables = Value::Object(vars);
    let response = execute_mutation_as(
        staged,
        provider,
        write_cap,
        nac_owner,
        owner_did,
        actor_class,
        derived_agents,
        &label_collection,
        &mutation,
        &variables,
    )
    .await?;
    for (idx, (collection_name, new_doc_id)) in expected.iter().enumerate() {
        let alias = format!("u{idx}");
        let rows = mutation_documents(&response, &alias)
            .map_err(|e| StoreMigrationError::Replay(e.to_string()))?
            .unwrap_or_default();
        if rows.len() != 1 || rows[0].get("_docID").and_then(Value::as_str) != Some(new_doc_id) {
            return Err(StoreMigrationError::Replay(format!(
                "phase2 update_{collection_name} affected {} rows (expected 1 for {new_doc_id})",
                rows.len()
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{
        build_field_commit_batch_query, highest_field_commit_cid, select_batched_field_commit_cids,
    };
    use crate::graphql::FIELD_COMMIT_SELECTION;

    #[test]
    fn batched_field_commit_query_requests_shared_immutable_fields() {
        let query = build_field_commit_batch_query(&["doc-a".to_owned(), "doc-b".to_owned()]);
        assert_eq!(
            query,
            format!(
                r#"query {{ w0: _commits(docID: "doc-a") {{ {FIELD_COMMIT_SELECTION} }} w1: _commits(docID: "doc-b") {{ {FIELD_COMMIT_SELECTION} }} }}"#
            )
        );
    }

    #[test]
    fn batched_field_commit_selection_handles_legacy_and_shared_immutable_blocks() {
        let own = |cid: &str, height: i64| json!({ "cid": cid, "height": height, "fieldName": "payload", "fields": null });
        let shared = |cid: &str, height: i64, fields: &[&str]| json!({ "cid": cid, "height": height, "fieldName": "_immutable", "fields": fields });
        let response = json!({
            "data": {
                "w0": [shared("bafy-shared", 1, &["content_key", "payload"])],
                "w1": [shared("bafy-without", 1, &["content_key"])],
                "w2": [
                    own("bafy-own", 1),
                    shared("bafy-shared-hi", 2, &["payload"]),
                    shared("bafy-without", 3, &["content_key"]),
                ],
                "w3": [
                    shared("bafy-shared-lo", 1, &["payload"]),
                    own("bafy-own-hi", 2),
                ],
            }
        });
        let chunk = vec![
            "doc-a".to_owned(),
            "doc-b".to_owned(),
            "doc-c".to_owned(),
            "doc-d".to_owned(),
        ];
        let selected = select_batched_field_commit_cids(&response, &chunk, "payload").unwrap();
        assert_eq!(
            selected,
            vec![
                Some("bafy-shared".to_owned()),
                None,
                Some("bafy-shared-hi".to_owned()),
                Some("bafy-own-hi".to_owned()),
            ]
        );
        assert_eq!(
            highest_field_commit_cid(
                &[shared("bafy-single", 4, &["content_key", "payload"])],
                "payload",
            ),
            Some("bafy-single".to_owned())
        );
    }
}
