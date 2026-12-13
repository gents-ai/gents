use rapidhash::{HashSetExt, RapidHashSet};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use defra_node::Node as EmbeddedNode;
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use gents_documents::callback::validate_callback_binding;
use gents_store::graphql::{
    escape_graphql_string, first_row, graphql_with_transaction_retry, rows,
};

use gents_session::workspace::{
    read_isolated_workspace_doc, read_workspace_placement_doc, IsolatedWorkspaceDoc,
    MemoryWorkspaceDocuments, RepositoryPlacementRef, WorkspaceDocuments, WorkspacePlacementDoc,
};

pub(crate) const SUCCEEDED_REPAIR_WINDOW: Duration = Duration::from_secs(24 * 60 * 60);
pub(crate) const SUCCEEDED_REPAIR_LIMIT: u32 = 256;

const INVOCATION_FIELDS: &str = "invocation_id owner_node_did agent_did callback_id configuration_generation claimed_callback origin input idempotency_key caused_by_correlation lifecycle_state attempts action_plan action_journal error claimed_at created_at";
const RESULT_FIELDS: &str = "result_id invocation_id binding_id owner_node_did agent_did workspace_id work_unit_id caused_by_correlation created_at";

pub use gents_documents::{
    CallbackBinding as CallbackBindingDoc, CallbackModule as CallbackModuleDoc,
};

#[derive(Debug, Clone, Deserialize)]
pub struct CallbackInvocationDoc {
    /// Immutable projected planner input captured before dispatch; retries
    /// never reread changed source rows or recompute a persisted action plan.
    #[serde(deserialize_with = "deserialize_callback_input")]
    pub input: serde_json::Value,
    pub invocation_id: String,
    pub owner_node_did: String,
    pub agent_did: String,
    pub callback_id: String,
    #[serde(default)]
    pub configuration_generation: Option<String>,
    #[serde(default)]
    pub claimed_callback: Option<String>,
    pub origin: gents_documents::CallbackInvocationOrigin,
    pub idempotency_key: String,
    #[serde(default)]
    pub caused_by_correlation: Option<String>,
    pub lifecycle_state: String,
    #[serde(default)]
    pub attempts: Option<i64>,
    #[serde(default)]
    pub action_plan: Option<String>,
    #[serde(default)]
    pub action_journal: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub claimed_at: Option<String>,
    #[serde(default)]
    pub created_at: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub(super) struct CallbackConfigDocIds {
    pub binding: String,
    pub source: String,
    pub callback: String,
}

pub(super) fn configuration_generation(
    binding: &gents_documents::CallbackBinding,
    source: &gents_documents::EventSource,
    callback: &gents_documents::Callback,
    ids: &CallbackConfigDocIds,
) -> Result<String> {
    let bytes = serde_json::to_vec(&(binding, source, callback, ids))?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

const CALLBACK_INPUT_ENVELOPE_VERSION: &str = "_gents_callback_input_version";
const CALLBACK_INPUT_ENVELOPE_VALUE: &str = "value";

fn callback_input_for_storage(input: &Value) -> Value {
    if input.is_array() {
        serde_json::json!({
            CALLBACK_INPUT_ENVELOPE_VERSION: 1,
            CALLBACK_INPUT_ENVELOPE_VALUE: input,
        })
    } else {
        input.clone()
    }
}

pub(super) fn callback_input_from_storage(mut input: Value) -> Value {
    let Some(object) = input.as_object_mut() else {
        return input;
    };
    let is_envelope = object.len() == 2
        && object
            .get(CALLBACK_INPUT_ENVELOPE_VERSION)
            .and_then(Value::as_u64)
            == Some(1)
        && object.contains_key(CALLBACK_INPUT_ENVELOPE_VALUE);
    if is_envelope {
        object
            .remove(CALLBACK_INPUT_ENVELOPE_VALUE)
            .unwrap_or(Value::Null)
    } else {
        input
    }
}

fn deserialize_callback_input<'de, D>(deserializer: D) -> Result<Value, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Value::deserialize(deserializer).map(callback_input_from_storage)
}

#[derive(Debug, Clone, Deserialize)]
pub struct CallbackResultDoc {
    pub result_id: String,
    pub invocation_id: String,
    #[serde(default)]
    pub binding_id: Option<String>,
    pub owner_node_did: String,
    pub agent_did: String,
    #[serde(default)]
    pub workspace_id: Option<String>,
    #[serde(default)]
    pub work_unit_id: Option<String>,
    #[serde(default)]
    pub caused_by_correlation: Option<String>,
    #[serde(default)]
    pub created_at: Option<String>,
    /// Stamped from the invocation's frozen input so a consumer Agent reads
    /// the route from this result, not from the producer's invocation.
    #[serde(flatten)]
    pub route: gents_protocol::trigger_delivery::HandoffRoute,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct CallbackResultInvocationRow {
    pub invocation_id: String,
    #[serde(default)]
    pub parent_linked: bool,
}

async fn load_config<T>(
    node: &std::sync::Arc<EmbeddedNode>,
    collection: gents_store::collection::Collection,
    owner: &str,
    id: &str,
) -> Result<Option<T>>
where
    T: serde::de::DeserializeOwned + Send,
{
    Ok(load_config_record(node, collection, owner, id)
        .await?
        .map(|(_, value)| value))
}

pub(super) async fn load_config_record<T>(
    node: &std::sync::Arc<EmbeddedNode>,
    collection: gents_store::collection::Collection,
    owner: &str,
    id: &str,
) -> Result<Option<(String, T)>>
where
    T: serde::de::DeserializeOwned + Send,
{
    load_config_record_scoped(
        node,
        collection,
        owner,
        gents_store::identity::DEFAULT_TENANT_ID,
        id,
    )
    .await
}

pub(super) async fn load_config_record_scoped<T>(
    node: &std::sync::Arc<EmbeddedNode>,
    collection: gents_store::collection::Collection,
    owner: &str,
    tenant_id: &str,
    id: &str,
) -> Result<Option<(String, T)>>
where
    T: serde::de::DeserializeOwned + Send,
{
    gents_store::config_client::ConfigAccess::transact_local_readonly(
        node,
        None,
        "callback.read_config",
        |txn| {
            Box::pin(async move {
                let record = gents_documents::read_desired_state_record_scoped_in_txn(
                    txn, collection, owner, tenant_id, id,
                )
                .await?
                .map(|(doc, value)| {
                    gents_documents::decode_desired_state_document(&value).map(|value| (doc, value))
                })
                .transpose()?;
                Ok::<_, anyhow::Error>(record)
            })
        },
    )
    .await
}

pub(super) async fn load_enabled_binding_records(
    node: &EmbeddedNode,
    owner: &str,
) -> Result<Vec<(String, String, CallbackBindingDoc)>> {
    let (fields, _) = gents_documents::config_projection(
        gents_store::collection::Collection::CallbackBinding,
        None,
    )?;
    let query = format!(
        "{{ CallbackBinding(filter: {{ node_did: {{ _eq: \"{}\" }} }}) {{ _docID tenant_id {} }} }}",
        escape_graphql_string(owner),
        fields.join(" ")
    );
    let response = graphql_with_transaction_retry(node, &query, "query CallbackBinding").await?;
    let raw_rows: Vec<Value> = rows(&response, "CallbackBinding")?;
    let mut records = Vec::with_capacity(raw_rows.len());
    let mut ids = RapidHashSet::new();
    for mut row in raw_rows {
        let obj = row
            .as_object_mut()
            .context("CallbackBinding row is not an object")?;
        let doc_id = obj
            .remove("_docID")
            .and_then(|v| v.as_str().map(str::to_owned))
            .filter(|id| !id.is_empty())
            .context("CallbackBinding row missing _docID")?;
        let tenant_id = obj
            .remove("tenant_id")
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_default();
        let binding: CallbackBindingDoc = serde_json::from_value(row)?;
        anyhow::ensure!(
            binding.node_did == owner
                && ids.insert((tenant_id.clone(), binding.binding_id.clone())),
            "ambiguous or foreign CallbackBinding"
        );
        validate_callback_binding(&binding)?;
        if binding.enabled
            && !gents_protocol::canonical::is_retired_reserved_id(&binding.binding_id)
        {
            records.push((doc_id, tenant_id, binding));
        }
    }
    records.sort_by(|(_, tenant_a, a), (_, tenant_b, b)| {
        tenant_a
            .cmp(tenant_b)
            .then_with(|| a.binding_id.cmp(&b.binding_id))
    });
    Ok(records)
}

#[cfg(test)]
pub async fn list_enabled_bindings(
    node: &EmbeddedNode,
    owner: &str,
) -> Result<Vec<CallbackBindingDoc>> {
    Ok(load_enabled_binding_records(node, owner)
        .await?
        .into_iter()
        .map(|(_, _, binding)| binding)
        .collect())
}

#[cfg(test)]
pub async fn load_callback_module(
    node: &std::sync::Arc<EmbeddedNode>,
    module_id: &str,
    owner: &str,
) -> Result<Option<CallbackModuleDoc>> {
    load_config(
        node,
        gents_store::collection::Collection::CallbackModule,
        owner,
        module_id,
    )
    .await
}

pub(super) async fn load_callback_module_as(
    access: &gents_store::config_client::ConfigAccess,
    module_id: &str,
    owner: &str,
) -> Result<Option<(String, CallbackModuleDoc)>> {
    access
        .transact_readonly("callback.read_module_as_agent", |txn| {
            Box::pin(async move {
                gents_documents::read_desired_state_typed_record_in_txn(
                    txn,
                    gents_store::collection::Collection::CallbackModule,
                    owner,
                    module_id,
                )
                .await
            })
        })
        .await
}
pub async fn load_callback(
    node: &std::sync::Arc<EmbeddedNode>,
    callback_id: &str,
    owner: &str,
) -> Result<Option<gents_documents::Callback>> {
    load_config(
        node,
        gents_store::collection::Collection::Callback,
        owner,
        callback_id,
    )
    .await
}
#[cfg(test)]
pub async fn load_binding(
    node: &std::sync::Arc<EmbeddedNode>,
    binding_id: &str,
    owner: &str,
) -> Result<Option<CallbackBindingDoc>> {
    load_config(
        node,
        gents_store::collection::Collection::CallbackBinding,
        owner,
        binding_id,
    )
    .await
}
#[cfg(test)]
pub async fn load_event_source(
    node: &std::sync::Arc<EmbeddedNode>,
    source_id: &str,
    owner: &str,
) -> Result<Option<gents_documents::EventSource>> {
    load_config(
        node,
        gents_store::collection::Collection::EventSource,
        owner,
        source_id,
    )
    .await
}

pub async fn load_trusted_callback_signers(node: &EmbeddedNode) -> Result<BTreeSet<String>> {
    let query = r#"{
        Node(filter: { enabled: { _eq: true } }) {
            node_did
        }
    }"#;
    let response =
        graphql_with_transaction_retry(node, query, "query trusted Node signers").await?;
    let rows: Vec<Value> = rows(&response, "Node")?;
    Ok(rows
        .into_iter()
        .filter_map(|row| {
            row.get("node_did")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|did| !did.is_empty())
                .map(str::to_string)
        })
        .collect())
}

pub async fn load_invocation(
    node: &std::sync::Arc<EmbeddedNode>,
    invocation_id: &str,
    owner: &str,
    agent_did: &str,
) -> Result<Option<CallbackInvocationDoc>> {
    let query = format!(
        r#"{{
            CallbackInvocation(
                filter: {{ invocation_id: {{ _eq: "{id}" }}, owner_node_did: {{ _eq: "{owner}" }} }},
                limit: 2
            ) {{ {INVOCATION_FIELDS} }}
        }}"#,
        id = escape_graphql_string(invocation_id),
        owner = escape_graphql_string(owner),
    );
    let response = callback_query_as(node, agent_did, &query, "callback.read_invocation")
        .await
        .with_context(|| format!("query CallbackInvocation {invocation_id}"))?;
    anyhow::ensure!(
        rows::<Value>(&response, "CallbackInvocation").map(|rows| rows.len())? <= 1,
        "ambiguous node-scoped callback/workspace document"
    );
    Ok(first_row(&response, "CallbackInvocation")?)
}

pub async fn load_invocation_by_key(
    node: &std::sync::Arc<EmbeddedNode>,
    key: &str,
    owner: &str,
    agent_did: &str,
) -> Result<Option<CallbackInvocationDoc>> {
    let query = format!(
        r#"{{
            CallbackInvocation(
                filter: {{ idempotency_key: {{ _eq: "{key}" }}, owner_node_did: {{ _eq: "{owner}" }}, agent_did: {{ _eq: "{agent}" }} }},
                limit: 2
            ) {{ {INVOCATION_FIELDS} }}
        }}"#,
        key = escape_graphql_string(key),
        owner = escape_graphql_string(owner),
        agent = escape_graphql_string(agent_did),
    );
    let response =
        callback_query_as(node, agent_did, &query, "callback.read_invocation_by_key").await?;
    anyhow::ensure!(
        rows::<Value>(&response, "CallbackInvocation").map(|rows| rows.len())? <= 1,
        "ambiguous node-scoped callback/workspace document"
    );
    Ok(first_row(&response, "CallbackInvocation")?)
}

#[cfg(test)]
pub(super) async fn list_recoverable_invocations(
    node: &std::sync::Arc<EmbeddedNode>,
    owner_node_did: &str,
    engine: &super::CallbackEngine,
) -> Result<Vec<CallbackInvocationDoc>> {
    list_recoverable_invocations_with_repair_status(node, owner_node_did, engine)
        .await
        .map(|(invocations, _)| invocations)
}

pub(super) async fn list_recoverable_invocations_with_repair_status(
    node: &std::sync::Arc<EmbeddedNode>,
    owner_node_did: &str,
    engine: &super::CallbackEngine,
) -> Result<(Vec<CallbackInvocationDoc>, bool)> {
    let mut invocations = Vec::new();
    let mut any_repair_failed = false;
    for (agent, access) in engine.watcher_agent_accesses()? {
        let mut repair_failed = false;
        for collection in ["CallbackInvocation", "CallbackResult"] {
            if let Err(error) =
                repair_unlinked_children(node, &access, owner_node_did, &agent, collection).await
            {
                tracing::warn!(agent_did = %agent, %collection, %error, "callback parent repair remains pending");
                repair_failed = true;
                any_repair_failed = true;
                break;
            }
        }
        if repair_failed {
            continue;
        }
        invocations.extend(
            query_owner_invocations(
                node,
                owner_node_did,
                &agent,
                r#"["pending", "claimed", "running"]"#,
            )
            .await?,
        );
        invocations.extend(
            list_recent_succeeded_missing_result(node, &access, owner_node_did, &agent).await?,
        );
    }
    Ok((invocations, any_repair_failed))
}

pub(super) async fn repair_unlinked_children(
    node: &std::sync::Arc<EmbeddedNode>,
    access: &gents_store::config_client::ConfigAccess,
    owner: &str,
    agent_did: &str,
    collection: &str,
) -> Result<()> {
    anyhow::ensure!(
        matches!(collection, "CallbackInvocation" | "CallbackResult"),
        "invalid callback child collection"
    );
    const PAGE: usize = 64;
    let limit = PAGE + 1;
    let filter = format!(
        r#"owner_node_did: {{ _eq: "{}" }}, agent_did: {{ _eq: "{}" }}, parent_linked: {{ _eq: false }}"#,
        escape_graphql_string(owner),
        escape_graphql_string(agent_did),
    );
    let mut seen_doc_ids: Vec<String> = Vec::new();
    loop {
        let seek = if seen_doc_ids.is_empty() {
            String::new()
        } else {
            let quoted = seen_doc_ids
                .iter()
                .map(|id| format!(r#""{}""#, escape_graphql_string(id)))
                .collect::<Vec<_>>()
                .join(", ");
            format!(r#", _docID: {{ _nin: [{quoted}] }}"#)
        };
        let query = format!(
            "{{ {collection}(filter: {{ {filter}{seek} }}, order: [{{ _docID: ASC }}], limit: {limit}) {{ _docID invocation_id }} }}"
        );
        let response = callback_query_as(node, agent_did, &query, "callback.list_unlinked").await?;
        let mut page: Vec<Value> = rows(&response, collection)?;
        let more = page.len() > PAGE;
        page.truncate(PAGE);
        let mut advanced = false;
        for row in &page {
            let doc_id = row["_docID"]
                .as_str()
                .filter(|id| !id.is_empty())
                .context("callback parent repair lacks document ID")?;
            let invocation_id = row["invocation_id"]
                .as_str()
                .filter(|id| !id.is_empty())
                .context("callback parent repair lacks invocation ID")?;
            ensure_callback_parent(node, access, collection, invocation_id, owner, agent_did)
                .await?;
            seen_doc_ids.push(doc_id.to_owned());
            advanced = true;
        }
        if !more || !advanced {
            return Ok(());
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct ScopedCallbackInvocationRow {
    #[serde(flatten)]
    pub invocation: CallbackInvocationDoc,
    #[serde(default)]
    pub parent_linked: Option<bool>,
}

pub(super) async fn load_invocations_by_doc_ids(
    node: &std::sync::Arc<EmbeddedNode>,
    owner_node_did: &str,
    agent_did: &str,
    doc_ids: &[String],
) -> Result<Vec<ScopedCallbackInvocationRow>> {
    const CHUNK: usize = 64;
    let mut found = Vec::new();
    for chunk in doc_ids.chunks(CHUNK) {
        let quoted = chunk
            .iter()
            .map(|id| format!(r#""{}""#, escape_graphql_string(id)))
            .collect::<Vec<_>>()
            .join(", ");
        let query = format!(
            r#"{{
                CallbackInvocation(
                    filter: {{
                        _docID: {{ _in: [{quoted}] }},
                        owner_node_did: {{ _eq: "{owner}" }},
                        agent_did: {{ _eq: "{agent}" }}
                    }}
                ) {{ parent_linked {INVOCATION_FIELDS} }}
            }}"#,
            owner = escape_graphql_string(owner_node_did),
            agent = escape_graphql_string(agent_did),
        );
        let response =
            callback_query_as(node, agent_did, &query, "callback.scoped_invocations").await?;
        found.extend(rows::<ScopedCallbackInvocationRow>(
            &response,
            "CallbackInvocation",
        )?);
    }
    Ok(found)
}

pub(super) async fn load_unlinked_result_invocations_by_doc_ids(
    node: &std::sync::Arc<EmbeddedNode>,
    owner_node_did: &str,
    agent_did: &str,
    doc_ids: &[String],
) -> Result<Vec<String>> {
    const CHUNK: usize = 64;
    let mut invocation_ids = Vec::new();
    for chunk in doc_ids.chunks(CHUNK) {
        let quoted = chunk
            .iter()
            .map(|id| format!(r#""{}""#, escape_graphql_string(id)))
            .collect::<Vec<_>>()
            .join(", ");
        let query = format!(
            r#"{{
                CallbackResult(
                    filter: {{
                        _docID: {{ _in: [{quoted}] }},
                        owner_node_did: {{ _eq: "{owner}" }},
                        agent_did: {{ _eq: "{agent}" }},
                        parent_linked: {{ _eq: false }}
                    }}
                ) {{ invocation_id }}
            }}"#,
            owner = escape_graphql_string(owner_node_did),
            agent = escape_graphql_string(agent_did),
        );
        let response =
            callback_query_as(node, agent_did, &query, "callback.scoped_unlinked_results").await?;
        for row in rows::<Value>(&response, "CallbackResult")? {
            if let Some(id) = row["invocation_id"].as_str().filter(|id| !id.is_empty()) {
                invocation_ids.push(id.to_owned());
            }
        }
    }
    Ok(invocation_ids)
}

async fn list_recent_succeeded_missing_result(
    node: &std::sync::Arc<EmbeddedNode>,
    access: &gents_store::config_client::ConfigAccess,
    owner_node_did: &str,
    agent_did: &str,
) -> Result<Vec<CallbackInvocationDoc>> {
    let cutoff = succeeded_repair_cutoff(chrono::Utc::now());
    let query = format!(
        r#"{{
            CallbackInvocation(
                filter: {{
                    owner_node_did: {{ _eq: "{owner}" }},
                    agent_did: {{ _eq: "{agent}" }},
                    lifecycle_state: {{ _eq: "succeeded" }},
                    created_at: {{ _ge: "{cutoff}" }}
                }},
                order: {{ created_at: DESC }},
                limit: {limit}
            ) {{ {INVOCATION_FIELDS} }}
        }}"#,
        owner = escape_graphql_string(owner_node_did),
        agent = escape_graphql_string(agent_did),
        cutoff = escape_graphql_string(&cutoff),
        limit = SUCCEEDED_REPAIR_LIMIT,
    );
    let response = callback_query_as(node, agent_did, &query, "callback.recent_succeeded").await?;
    let succeeded: Vec<CallbackInvocationDoc> = rows(&response, "CallbackInvocation")?;
    if succeeded.is_empty() {
        return Ok(Vec::new());
    }
    let results = load_callback_results_for_invocations(
        node,
        access,
        succeeded.iter().map(|row| row.invocation_id.as_str()),
        owner_node_did,
        agent_did,
    )
    .await?;
    Ok(succeeded_missing_result(succeeded, &results))
}

pub(super) async fn list_recent_failed(
    node: &std::sync::Arc<EmbeddedNode>,
    owner_node_did: &str,
    engine: &super::CallbackEngine,
) -> Result<Vec<CallbackInvocationDoc>> {
    let cutoff = succeeded_repair_cutoff(chrono::Utc::now());
    let mut failed = Vec::new();
    for (agent, _access) in engine.watcher_agent_accesses()? {
        let query = format!(
            r#"{{
            CallbackInvocation(
                filter: {{
                    owner_node_did: {{ _eq: "{owner}" }},
                    agent_did: {{ _eq: "{agent}" }},
                    lifecycle_state: {{ _eq: "failed" }},
                    created_at: {{ _ge: "{cutoff}" }}
                }},
                order: {{ created_at: DESC }},
                limit: {limit}
            ) {{ {INVOCATION_FIELDS} }}
        }}"#,
            owner = escape_graphql_string(owner_node_did),
            agent = escape_graphql_string(&agent),
            cutoff = escape_graphql_string(&cutoff),
            limit = SUCCEEDED_REPAIR_LIMIT,
        );
        let response = callback_query_as(node, &agent, &query, "callback.list_failed").await?;
        failed.extend(rows::<CallbackInvocationDoc>(
            &response,
            "CallbackInvocation",
        )?);
    }
    Ok(failed)
}

pub(crate) fn succeeded_repair_cutoff(now: chrono::DateTime<chrono::Utc>) -> String {
    let start = now
        - chrono::Duration::from_std(SUCCEEDED_REPAIR_WINDOW)
            .unwrap_or_else(|_| chrono::Duration::hours(24));
    start.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

pub(crate) fn succeeded_missing_result(
    succeeded: Vec<CallbackInvocationDoc>,
    result_invocation_ids: &RapidHashSet<String>,
) -> Vec<CallbackInvocationDoc> {
    succeeded
        .into_iter()
        .filter(|row| !result_invocation_ids.contains(&row.invocation_id))
        .collect()
}

pub(super) async fn load_callback_results_for_invocations(
    node: &std::sync::Arc<EmbeddedNode>,
    access: &gents_store::config_client::ConfigAccess,
    invocation_ids: impl IntoIterator<Item = &str>,
    owner: &str,
    agent_did: &str,
) -> Result<RapidHashSet<String>> {
    let ids: Vec<String> = invocation_ids
        .into_iter()
        .map(|id| format!(r#""{}""#, escape_graphql_string(id)))
        .collect();
    if ids.is_empty() {
        return Ok(RapidHashSet::new());
    }
    let query = format!(
        r#"{{
            CallbackResult(
                filter: {{ invocation_id: {{ _in: [{ids}] }}, owner_node_did: {{ _eq: "{owner}" }}, agent_did: {{ _eq: "{agent}" }} }},
                limit: {limit}
            ) {{ invocation_id parent_linked }}
        }}"#,
        ids = ids.join(", "),
        owner = escape_graphql_string(owner),
        agent = escape_graphql_string(agent_did),
        limit = SUCCEEDED_REPAIR_LIMIT,
    );
    let response =
        callback_query_as(node, agent_did, &query, "callback.results_for_repair").await?;
    let rows: Vec<CallbackResultInvocationRow> = rows(&response, "CallbackResult")?;
    let mut complete = RapidHashSet::new();
    for row in rows {
        if !row.parent_linked {
            ensure_callback_parent(
                node,
                access,
                "CallbackResult",
                &row.invocation_id,
                owner,
                agent_did,
            )
            .await?;
        }
        complete.insert(row.invocation_id);
    }
    Ok(complete)
}

async fn query_owner_invocations(
    node: &std::sync::Arc<EmbeddedNode>,
    owner_node_did: &str,
    agent_did: &str,
    states: &str,
) -> Result<Vec<CallbackInvocationDoc>> {
    let query = format!(
        r#"{{
            CallbackInvocation(
                filter: {{
                    owner_node_did: {{ _eq: "{owner}" }},
                    agent_did: {{ _eq: "{agent}" }},
                    lifecycle_state: {{ _in: {states} }}
                }},
                order: {{ created_at: ASC }}
            ) {{ {INVOCATION_FIELDS} }}
        }}"#,
        owner = escape_graphql_string(owner_node_did),
        agent = escape_graphql_string(agent_did),
        states = states,
    );
    let response = callback_query_as(node, agent_did, &query, "callback.list_invocations")
        .await
        .with_context(|| format!("query CallbackInvocation states {states}"))?;
    Ok(rows(&response, "CallbackInvocation")?)
}

async fn callback_query_as(
    node: &std::sync::Arc<EmbeddedNode>,
    agent_did: &str,
    query: &str,
    operation: &'static str,
) -> Result<defra_node::QueryResponse> {
    gents_store::config_client::ConfigAccess::transact_local_readonly(
        node,
        Some(identity::Did::new(agent_did.to_owned())?),
        operation,
        |txn| Box::pin(async move { txn.execute_local_response(query).await }),
    )
    .await
    .map_err(Into::into)
}

pub async fn load_callback_result(
    node: &std::sync::Arc<EmbeddedNode>,
    invocation_id: &str,
    owner: &str,
    agent_did: &str,
) -> Result<Option<CallbackResultDoc>> {
    let query = format!(
        r#"{{
            CallbackResult(
                filter: {{ invocation_id: {{ _eq: "{id}" }}, owner_node_did: {{ _eq: "{owner}" }}, agent_did: {{ _eq: "{agent}" }} }},
                limit: 2
            ) {{ {RESULT_FIELDS} }}
        }}"#,
        id = escape_graphql_string(invocation_id),
        owner = escape_graphql_string(owner),
        agent = escape_graphql_string(agent_did),
    );
    let response = callback_query_as(node, agent_did, &query, "callback.read_result").await?;
    anyhow::ensure!(
        rows::<Value>(&response, "CallbackResult").map(|rows| rows.len())? <= 1,
        "ambiguous node-scoped callback/workspace document"
    );
    Ok(first_row(&response, "CallbackResult")?)
}

pub async fn create_pending_invocation(
    node: &std::sync::Arc<EmbeddedNode>,
    access: &gents_store::config_client::ConfigAccess,
    invocation: &CallbackInvocationDoc,
) -> Result<CallbackInvocationDoc> {
    anyhow::ensure!(
        access.actor_did().as_deref() == Some(invocation.agent_did.as_str()),
        "callback invocation actor mismatch"
    );
    if let Some(existing) = load_invocation_by_key(
        node,
        &invocation.idempotency_key,
        &invocation.owner_node_did,
        &invocation.agent_did,
    )
    .await?
    {
        ensure_callback_parent(
            node,
            access,
            "CallbackInvocation",
            &existing.invocation_id,
            &existing.owner_node_did,
            &existing.agent_did,
        )
        .await?;
        return Ok(existing);
    }
    let now = invocation
        .created_at
        .clone()
        .unwrap_or_else(|| chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
    let input = serde_json::json!({
        "invocation_id": invocation.invocation_id, "owner_node_did": invocation.owner_node_did,
        "agent_did": invocation.agent_did,
        "callback_id": invocation.callback_id, "origin": invocation.origin,
        "configuration_generation": invocation.configuration_generation,
        "claimed_callback": null,
        "input": callback_input_for_storage(&invocation.input),
        "idempotency_key": invocation.idempotency_key,
        "caused_by_correlation": invocation.caused_by_correlation,
        "lifecycle_state": "pending", "attempts": 0,
        "action_plan": null, "action_journal": "[]", "error": null, "claimed_at": null,
        "created_at": now, "parent_linked": true
    });
    let mutation = "mutation($input: CallbackInvocationMutationInputArg!) { create_CallbackInvocation(input: $input) { _docID } }";
    let written = access
        .transact_write("callback.create_invocation", |txn| {
            let input = &input;
            Box::pin(async move {
                let parent = callback_agent_parent_in_txn(
                    txn,
                    &invocation.owner_node_did,
                    &invocation.agent_did,
                )
                .await?;
                let mut variables = serde_json::json!({"input": input});
                variables["input"]["agent_doc_id"] = parent.clone().into();
                let response = txn.execute_with_variables(mutation, &variables).await?;
                stage_callback_child_parent(txn, "CallbackInvocation", &response, &parent).await?;
                Ok::<_, anyhow::Error>(response)
            })
        })
        .await;
    let stored = match written {
        Ok(_) => load_invocation_by_key(
            node,
            &invocation.idempotency_key,
            &invocation.owner_node_did,
            &invocation.agent_did,
        )
        .await?
        .ok_or_else(|| anyhow!("created CallbackInvocation missing after write")),
        Err(error) => {
            if let Some(existing) = load_invocation_by_key(
                node,
                &invocation.idempotency_key,
                &invocation.owner_node_did,
                &invocation.agent_did,
            )
            .await?
            {
                ensure_callback_parent(
                    node,
                    access,
                    "CallbackInvocation",
                    &existing.invocation_id,
                    &existing.owner_node_did,
                    &existing.agent_did,
                )
                .await?;
                return Ok(existing);
            }
            Err(error).context("create_CallbackInvocation")
        }
    }?;
    Ok(stored)
}

pub(super) async fn stage_callback_child_parent(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    collection: &str,
    response: &Value,
    parent: &str,
) -> Result<()> {
    anyhow::ensure!(
        matches!(collection, "CallbackInvocation" | "CallbackResult"),
        "invalid callback child collection"
    );
    let doc = gents_store::graphql::created_doc_id(response, collection)?;
    txn.add_resource_relationship(collection, &doc, "parent", "agents", parent)
        .await?;
    Ok(())
}

/// Resolve the configured Agent while writing as its runtime-managed actor.
pub(super) async fn callback_agent_parent_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    node_did: &str,
    agent_did: &str,
) -> Result<String> {
    anyhow::ensure!(
        txn.actor_did() == Some(agent_did),
        "callback creation requires the selected agent as its authenticated actor"
    );
    use gents_protocol::document_query::{fields::agent as fields, Filter, Query, Selection};
    let rendered = Query::select(Selection::doc_id())
        .filter(
            Filter::eq(fields::NODE_DID, node_did).and(Filter::eq(fields::AGENT_DID, agent_did)),
        )
        .limit(2)
        .render();
    let response = txn.run(&rendered).await?;
    let rows = response["data"]["Agent"]
        .as_array()
        .context("callback Agent lookup omitted its result")?;
    let [agent] = rows.as_slice() else {
        anyhow::bail!("callback requires one visible physical Agent");
    };
    Ok(agent["_docID"]
        .as_str()
        .filter(|id| !id.is_empty())
        .context("callback Agent has no physical document ID")?
        .to_owned())
}

/// ACP1 creates the document before its owner grants the parent relation.
/// The marker schedules idempotent repair after interruption; authorization is
/// always decided by DefraDB. This trial assumes node-admitted writers are
/// trusted because ACP1 does not bind the creator to the authored agent field.
pub(super) async fn ensure_callback_parent(
    node: &std::sync::Arc<EmbeddedNode>,
    access: &gents_store::config_client::ConfigAccess,
    collection: &str,
    invocation_id: &str,
    owner: &str,
    agent_did: &str,
) -> Result<()> {
    anyhow::ensure!(
        matches!(collection, "CallbackInvocation" | "CallbackResult"),
        "invalid callback child collection"
    );
    let query = format!(
        "{{ {collection}(filter: {{invocation_id: {{_eq: \"{}\"}}, owner_node_did: {{_eq: \"{}\"}}, agent_did: {{_eq: \"{}\"}}}}, limit: 2) {{_docID agent_doc_id parent_linked}} }}",
        escape_graphql_string(invocation_id), escape_graphql_string(owner), escape_graphql_string(agent_did),
    );
    let response = callback_query_as(node, agent_did, &query, "callback.read_parent_link").await?;
    let rows: Vec<Value> = rows(&response, collection)?;
    let [row] = rows.as_slice() else {
        anyhow::bail!("callback child is missing or ambiguous");
    };
    if row["parent_linked"].as_bool() == Some(true) {
        return Ok(());
    }
    let doc_id = row["_docID"]
        .as_str()
        .filter(|id| !id.is_empty())
        .context("callback child has no document ID")?;
    let parent = row["agent_doc_id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .context("callback child has no Agent parent")?;
    anyhow::ensure!(
        access.actor_did().as_deref() == Some(agent_did),
        "callback parent actor mismatch"
    );
    // The Agent creator grants and marks in one native transaction, so
    // neither commits without the other (`Identity.Household.recoverParent`).
    access
        .transact_write("callback.publish_parent", |txn| {
            Box::pin(async move {
                let expected = callback_agent_parent_in_txn(txn, owner, agent_did).await?;
                anyhow::ensure!(parent == expected, "callback Agent parent changed");
                txn.add_resource_relationship(collection, doc_id, "parent", "agents", parent)
                    .await?;
                let marked = txn.execute(&format!(
                    "mutation {{ update_{collection}(docID: \"{}\", input: {{parent_linked: true}}) {{ _docID }} }}",
                    escape_graphql_string(doc_id),
                )).await?;
                anyhow::ensure!(
                    marked["data"][format!("update_{collection}")]
                        .as_array()
                        .is_some_and(|rows| rows.len() == 1),
                    "callback child disappeared before parent repair was recorded"
                );
                Ok::<_, anyhow::Error>(())
            })
        })
        .await
}

pub(super) fn update_invocation_mutation(
    doc_id: &str,
    invocation: &CallbackInvocationDoc,
) -> String {
    let journal = invocation.action_journal.as_deref().unwrap_or("[]");
    format!(
        r#"mutation {{
            update_CallbackInvocation(
                docID: "{doc_id}",
                input: {{
                    lifecycle_state: "{state}",
                    attempts: {attempts},
                    {claimed_callback}
                    {plan}
                    action_journal: "{journal}",
                    {error}
                    {claimed_at}
                }}
            ) {{ _docID }}
        }}"#,
        doc_id = escape_graphql_string(doc_id),
        state = escape_graphql_string(&invocation.lifecycle_state),
        attempts = invocation.attempts.unwrap_or(0),
        claimed_callback = optional_graphql_string_field(
            "claimed_callback",
            invocation.claimed_callback.as_deref()
        ),
        plan = optional_graphql_string_field("action_plan", invocation.action_plan.as_deref()),
        journal = escape_graphql_string(journal),
        error = optional_graphql_string_field("error", invocation.error.as_deref()),
        claimed_at = optional_graphql_string_field("claimed_at", invocation.claimed_at.as_deref()),
    )
}

/// Looks up the invocation by its unique `(owner_node_did, invocation_id)` key
/// so concurrent workers never scan the shared `(owner, agent, state, created)`
/// index and conflict on each other's rows, then applies the CAS state check
/// and updates by `docID` within the same transaction snapshot.
pub(super) async fn update_invocation_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    invocation: &CallbackInvocationDoc,
    expected_state: Option<&str>,
) -> Result<bool> {
    let lookup = format!(
        r#"{{ CallbackInvocation(filter: {{ owner_node_did: {{ _eq: "{owner}" }}, invocation_id: {{ _eq: "{id}" }} }}, limit: 1) {{ _docID agent_did lifecycle_state }} }}"#,
        owner = escape_graphql_string(&invocation.owner_node_did),
        id = escape_graphql_string(&invocation.invocation_id),
    );
    let found = txn.execute(&lookup).await?;
    let Some(row) = found
        .pointer("/data/CallbackInvocation/0")
        .filter(|row| row.is_object())
    else {
        return Ok(false);
    };
    if row.get("agent_did").and_then(Value::as_str) != Some(invocation.agent_did.as_str()) {
        return Ok(false);
    }
    if let Some(expected) = expected_state {
        if row.get("lifecycle_state").and_then(Value::as_str) != Some(expected) {
            return Ok(false);
        }
    }
    let Some(doc_id) = row.get("_docID").and_then(Value::as_str) else {
        return Ok(false);
    };
    let mutation = update_invocation_mutation(doc_id, invocation);
    let response = txn.execute_local_response(&mutation).await?;
    Ok(
        gents_store::graphql::single_mutation_document(&response, "update_CallbackInvocation")?
            .is_some(),
    )
}

fn optional_graphql_string_field(name: &str, value: Option<&str>) -> String {
    value
        .map(|value| format!(r#"{name}: "{}","#, escape_graphql_string(value)))
        .unwrap_or_else(|| format!("{name}: null,"))
}

pub async fn update_invocation(
    access: &gents_store::config_client::ConfigAccess,
    invocation: &CallbackInvocationDoc,
    expected_state: Option<&str>,
) -> Result<bool> {
    anyhow::ensure!(
        access.actor_did().as_deref() == Some(invocation.agent_did.as_str()),
        "callback update actor mismatch"
    );
    access
        .transact_write("callback.update_invocation", |txn| {
            Box::pin(async move { update_invocation_in_txn(txn, invocation, expected_state).await })
        })
        .await
}

pub(super) fn create_callback_result_mutation(
    result: &CallbackResultDoc,
    agent_doc_id: &str,
    parent_linked: bool,
) -> String {
    let now = result
        .created_at
        .clone()
        .unwrap_or_else(|| chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
    format!(
        r#"mutation {{
            create_CallbackResult(input: {{
                result_id: "{result_id}",
                invocation_id: "{invocation_id}",
                {binding_id}
                owner_node_did: "{owner}",
                agent_did: "{agent}",
                agent_doc_id: "{agent_doc_id}",
                parent_linked: {parent_linked},
                {workspace}
                {work_unit_id}
                {correlation}
                {route},
                created_at: "{created_at}"
            }}) {{ _docID }}
        }}"#,
        result_id = escape_graphql_string(&result.result_id),
        invocation_id = escape_graphql_string(&result.invocation_id),
        binding_id = optional_graphql_string_field("binding_id", result.binding_id.as_deref()),
        owner = escape_graphql_string(&result.owner_node_did),
        agent = escape_graphql_string(&result.agent_did),
        agent_doc_id = escape_graphql_string(agent_doc_id),
        workspace = optional_graphql_string_field("workspace_id", result.workspace_id.as_deref()),
        work_unit_id =
            optional_graphql_string_field("work_unit_id", result.work_unit_id.as_deref()),
        correlation = optional_graphql_string_field(
            "caused_by_correlation",
            result.caused_by_correlation.as_deref()
        ),
        route = gents_session::workspace::handoff_route_fields(&result.route),
        created_at = escape_graphql_string(&now),
    )
}

pub async fn create_callback_result(
    node: &std::sync::Arc<EmbeddedNode>,
    access: &gents_store::config_client::ConfigAccess,
    result: &CallbackResultDoc,
) -> Result<CallbackResultDoc> {
    anyhow::ensure!(
        access.actor_did().as_deref() == Some(result.agent_did.as_str()),
        "callback result actor mismatch"
    );
    if let Some(existing) = load_callback_result(
        node,
        &result.invocation_id,
        &result.owner_node_did,
        &result.agent_did,
    )
    .await?
    {
        ensure_callback_parent(
            node,
            access,
            "CallbackResult",
            &existing.invocation_id,
            &existing.owner_node_did,
            &existing.agent_did,
        )
        .await?;
        return Ok(existing);
    }
    let stored = match access
        .transact_write("callback.create_result", |txn| {
            Box::pin(async move {
                let parent =
                    callback_agent_parent_in_txn(txn, &result.owner_node_did, &result.agent_did)
                        .await?;
                let response = txn
                    .execute(&create_callback_result_mutation(result, &parent, true))
                    .await?;
                stage_callback_child_parent(txn, "CallbackResult", &response, &parent).await?;
                Ok::<_, anyhow::Error>(response)
            })
        })
        .await
    {
        Ok(_) => load_callback_result(
            node,
            &result.invocation_id,
            &result.owner_node_did,
            &result.agent_did,
        )
        .await?
        .ok_or_else(|| anyhow!("created CallbackResult missing after write")),
        Err(error) => {
            if let Some(existing) = load_callback_result(
                node,
                &result.invocation_id,
                &result.owner_node_did,
                &result.agent_did,
            )
            .await?
            {
                ensure_callback_parent(
                    node,
                    access,
                    "CallbackResult",
                    &existing.invocation_id,
                    &existing.owner_node_did,
                    &existing.agent_did,
                )
                .await?;
                return Ok(existing);
            }
            Err(error).context("create_CallbackResult")
        }
    }?;
    Ok(stored)
}

pub async fn load_repository_placement(
    access: &gents_store::config_client::ConfigAccess,
    repository_id: &str,
    owner: &str,
    agent_did: &str,
) -> Result<Option<RepositoryPlacementRef>> {
    anyhow::ensure!(
        !agent_did.is_empty() && access.actor_did().as_deref() == Some(agent_did),
        "callback workspace actor mismatch"
    );
    let row: Option<gents_documents::RepositoryPlacement> = access
        .transact_readonly("callback.read_repository_placement", |txn| {
            Box::pin(async move {
                gents_documents::read_desired_state_document_in_txn(
                    txn,
                    gents_store::collection::Collection::RepositoryPlacement,
                    owner,
                    repository_id,
                )
                .await?
                .map(|value| serde_json::from_value(value).map_err(anyhow::Error::from))
                .transpose()
            })
        })
        .await?;
    Ok(row.map(|row| RepositoryPlacementRef {
        repository_id: row.repository_id,
        owner_node_did: row.node_did,
        host_path: PathBuf::from(row.host_path),
        enabled: row.enabled,
    }))
}

pub async fn load_memory_workspace_docs(
    access: &gents_store::config_client::ConfigAccess,
    workspace_id: &str,
    owner: &str,
    agent_did: &str,
) -> Result<MemoryWorkspaceDocuments> {
    let mut docs = MemoryWorkspaceDocuments::default();
    if let Some(workspace) = load_isolated_workspace(access, workspace_id, owner, agent_did).await?
    {
        docs.write_isolated_workspace(workspace)?;
    }
    if let Some(placement) =
        load_workspace_placement(access, workspace_id, owner, agent_did).await?
    {
        docs.write_placement(placement)?;
    }
    Ok(docs)
}

pub(crate) async fn load_isolated_workspace(
    access: &gents_store::config_client::ConfigAccess,
    workspace_id: &str,
    owner: &str,
    agent_did: &str,
) -> Result<Option<IsolatedWorkspaceDoc>> {
    anyhow::ensure!(
        !agent_did.is_empty() && access.actor_did().as_deref() == Some(agent_did),
        "callback workspace actor mismatch"
    );
    read_isolated_workspace_doc(access, workspace_id, owner).await
}

pub(crate) async fn load_workspace_placement(
    access: &gents_store::config_client::ConfigAccess,
    workspace_id: &str,
    owner: &str,
    agent_did: &str,
) -> Result<Option<WorkspacePlacementDoc>> {
    anyhow::ensure!(
        !agent_did.is_empty() && access.actor_did().as_deref() == Some(agent_did),
        "callback workspace actor mismatch"
    );
    read_workspace_placement_doc(access, workspace_id, owner).await
}

#[cfg(test)]
mod tenant_decode_tests {
    use super::*;
    use gents_documents::test_support::{AdmitAllProfiles, SignedHome};
    use gents_documents::{
        apply_desired_state_plan, DesiredStateApplyDocument, DesiredStateApplyPlan,
    };
    use gents_store::collection::Collection;
    use serde_json::json;

    #[nuclei::test]
    async fn tenant_tagged_callback_documents_decode_cleanly() -> Result<()> {
        let home = SignedHome::start(
            "tenant-callback-documents-decode",
            gents_store::node_extension::Extensions::none(),
        )
        .await;
        let node_did = home.node_did().to_owned();
        let (_owner_a, owner_a_access, _tenant) = home
            .create_tenant_with_shared_backend("tenant-a", "backend", &AdmitAllProfiles)
            .await?;

        home.node_access()
            .add_collection("type TenantEvent { kind: String }")
            .await?;

        let agent = home.provision_agent().await;
        let docs = vec![
            (
                Collection::InferenceProfile,
                json!({
                    "node_did": node_did,
                    "tenant_id": "tenant-a",
                    "profile_id": "profile",
                    "backend_id": "backend",
                    "model_name": "model"
                }),
            ),
            (
                Collection::Agent,
                json!({
                    "node_did": node_did,
                    "tenant_id": "tenant-a",
                    "agent_did": agent.agent_did,
                    "creation_nonce": agent.creation_nonce,
                    "inference_profile_id": "profile"
                }),
            ),
            (
                Collection::EventSource,
                json!({
                    "node_did": node_did,
                    "tenant_id": "tenant-a",
                    "event_source_id": "tenant-source",
                    "source_collection": "TenantEvent"
                }),
            ),
            (
                Collection::CallbackModule,
                json!({
                    "node_did": node_did,
                    "tenant_id": "tenant-a",
                    "module_id": "tenant-module",
                    "abi_version": 1,
                    "artifact_bytes": "AA=="
                }),
            ),
            (
                Collection::Callback,
                json!({
                    "node_did": node_did,
                    "tenant_id": "tenant-a",
                    "callback_id": "tenant-callback",
                    "handler": {
                        "kind": "module",
                        "module_id": "tenant-module"
                    }
                }),
            ),
            (
                Collection::CallbackBinding,
                json!({
                    "node_did": node_did,
                    "tenant_id": "tenant-a",
                    "binding_id": "tenant-binding",
                    "agent_did": agent.agent_did,
                    "event_source_id": "tenant-source",
                    "callback_id": "tenant-callback",
                    "input_fields": ["kind"]
                }),
            ),
        ];
        let plan = DesiredStateApplyPlan::new(
            docs.into_iter()
                .map(|(collection, value)| DesiredStateApplyDocument {
                    collection,
                    add: value.clone(),
                    update: value,
                })
                .collect(),
        )?;
        home.node_access()
            .transact_write("test.callback_tenant.seed", |txn| {
                let plan = &plan;
                Box::pin(
                    async move { apply_desired_state_plan(txn, plan, &AdmitAllProfiles).await },
                )
            })
            .await?;

        assert!(
            load_config_record::<gents_documents::Callback>(
                &home.store.node,
                Collection::Callback,
                &node_did,
                "tenant-callback",
            )
            .await?
            .is_none(),
            "default-tenant Callback lookup must not cross into tenant-a"
        );
        let (_, callback) = load_config_record_scoped::<gents_documents::Callback>(
            &home.store.node,
            Collection::Callback,
            &node_did,
            "tenant-a",
            "tenant-callback",
        )
        .await?
        .expect("tenant Callback loaded");
        assert_eq!(callback.callback_id, "tenant-callback");

        assert!(
            load_config_record::<gents_documents::CallbackBinding>(
                &home.store.node,
                Collection::CallbackBinding,
                &node_did,
                "tenant-binding",
            )
            .await?
            .is_none(),
            "default-tenant CallbackBinding lookup must not cross into tenant-a"
        );
        let (_, binding) = load_config_record_scoped::<gents_documents::CallbackBinding>(
            &home.store.node,
            Collection::CallbackBinding,
            &node_did,
            "tenant-a",
            "tenant-binding",
        )
        .await?
        .expect("tenant CallbackBinding loaded");
        assert_eq!(binding.binding_id, "tenant-binding");

        assert!(
            load_config_record::<gents_documents::EventSource>(
                &home.store.node,
                Collection::EventSource,
                &node_did,
                "tenant-source",
            )
            .await?
            .is_none(),
            "default-tenant EventSource lookup must not cross into tenant-a"
        );
        let (_, source) = load_config_record_scoped::<gents_documents::EventSource>(
            &home.store.node,
            Collection::EventSource,
            &node_did,
            "tenant-a",
            "tenant-source",
        )
        .await?
        .expect("tenant EventSource loaded");
        assert_eq!(source.event_source_id, "tenant-source");

        let (_, module) = load_callback_module_as(&owner_a_access, "tenant-module", &node_did)
            .await?
            .expect("tenant CallbackModule loaded");
        assert_eq!(module.module_id, "tenant-module");

        home.store.node.shutdown().await?;
        Ok(())
    }
}
