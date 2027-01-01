use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path};
#[cfg(test)]
use std::sync::Arc;

use anyhow::{Context, Result};
use serde_json::Value;

use super::cluster_tokens::expand_cluster_tokens_in;
use crate::checks::captured_fields_match::{test, Expectation};
use crate::runner::cluster::{ClusterError, EvalCluster, NodeTarget, TenantHandle};
use crate::runner::executor::{Capture, CaptureResult, FileRef};
use crate::runner::harness::{self, server::FixtureServer};
use crate::runner::subject_binding::SubjectAgent;
#[cfg(test)]
use gents::defra_node::Node as EmbeddedNode;
#[cfg(test)]
use gents_store::graphql::graphql_with_transaction_retry;
use gents_store::graphql::{
    escape_graphql_string, validate_collection_identifier, validate_graphql_name,
};

pub(super) mod runs;

#[derive(Clone, Copy, Default)]
pub(super) struct CaptureBindings<'a> {
    pub subject: Option<&'a SubjectAgent>,
    pub evaluator_did: Option<&'a str>,
    pub request_id: Option<&'a str>,
    pub seed_doc_id: Option<&'a str>,
    /// The trigger-fired requests that existed before the stage began;
    /// absent, none are excluded.
    pub prior_runs: Option<&'a BTreeSet<String>>,
    /// The trial's fixture server, whose requests a `$fixture_requests`
    /// capture reads.
    pub fixture: Option<&'a FixtureServer>,
}

/// What a capture binds of the node it reads, by cluster node index: that
/// node's subject, and the runs it had fired before the stage began. Where a
/// node has neither, the stage's own bindings stand.
#[derive(Clone, Copy, Default)]
pub(super) struct NodeBindings<'a> {
    pub subjects: &'a [SubjectAgent],
    pub prior_runs: Option<&'a BTreeMap<usize, BTreeSet<String>>>,
}

impl<'a> CaptureBindings<'a> {
    fn on_node(self, nodes: NodeBindings<'a>, index: usize) -> Self {
        Self {
            subject: nodes.subjects.get(index).or(self.subject),
            prior_runs: nodes
                .prior_runs
                .and_then(|prior| prior.get(&index))
                .or(self.prior_runs),
            ..self
        }
    }
}

/// The cluster nodes `capture` reads, a capture that names none reading the
/// node at `default_node_index`.
pub(super) fn capture_nodes(
    cluster: &EvalCluster,
    capture: &Capture,
    default_node_index: usize,
) -> Result<Vec<usize>, ClusterError> {
    match capture
        .node()
        .unwrap_or(NodeTarget::Index(default_node_index))
    {
        NodeTarget::All => Ok((0..cluster.len()).collect()),
        target => Ok(vec![cluster.resolve_index(Some(target))?]),
    }
}

/// `capture` with the cluster tokens of its filter and `signed_by` bound.
fn bound_to_cluster(capture: &Capture, cluster: &EvalCluster) -> Capture {
    let mut bound = capture.clone();
    if let Capture::Documents {
        filter, signed_by, ..
    } = &mut bound
    {
        *filter = expand_cluster_tokens_in(filter, cluster);
        if let Some(by) = signed_by {
            *by = expand_cluster_tokens_in(by, cluster);
        }
    }
    bound
}

#[cfg(test)]
pub(super) async fn run_captures(
    node: &Arc<EmbeddedNode>,
    trial_did: &str,
    session_id: &str,
    workspace: &Path,
    captures: &[Capture],
    bindings: CaptureBindings<'_>,
) -> BTreeMap<String, CaptureResult> {
    let access = match bindings.evaluator_did {
        Some(did) => match ::identity::Did::new(did) {
            Ok(actor) => gents_store::config_client::ConfigAccess::local_as(node.clone(), actor),
            Err(error) => {
                tracing::warn!(%error, "eval capture evaluator identity is invalid");
                return BTreeMap::new();
            }
        },
        None => gents_store::config_client::ConfigAccess::local(node.clone()),
    };
    run_captures_with_access(
        &access, trial_did, session_id, workspace, captures, bindings,
    )
    .await
}

pub(super) async fn run_captures_on_cluster(
    cluster: &EvalCluster,
    tenant: &TenantHandle,
    default_node_index: usize,
    session_id: &str,
    captures: &[Capture],
    nodes: NodeBindings<'_>,
    bindings: CaptureBindings<'_>,
) -> BTreeMap<String, CaptureResult> {
    let mut results = BTreeMap::new();
    for capture in captures {
        let capture = &bound_to_cluster(capture, cluster);
        match capture.node() {
            Some(NodeTarget::Primary | NodeTarget::Index(_)) | None => {
                let index = match capture_nodes(cluster, capture, default_node_index) {
                    Ok(indexes) => indexes[0],
                    Err(error) => {
                        tracing::warn!(%error, "eval capture target node is invalid");
                        continue;
                    }
                };
                let (Ok(node), Ok(access)) = (cluster.node(index), tenant.access(index)) else {
                    continue;
                };
                run_single_capture(
                    access,
                    node.did(),
                    session_id,
                    tenant.workspace_root(),
                    capture,
                    bindings.on_node(nodes, index),
                    &mut results,
                )
                .await;
            }
            Some(NodeTarget::All) => {
                run_cluster_wide_capture(
                    cluster,
                    tenant,
                    session_id,
                    capture,
                    nodes,
                    bindings,
                    &mut results,
                )
                .await;
            }
        }
    }
    results
}

async fn run_cluster_wide_capture(
    cluster: &EvalCluster,
    tenant: &TenantHandle,
    session_id: &str,
    capture: &Capture,
    nodes: NodeBindings<'_>,
    bindings: CaptureBindings<'_>,
    results: &mut BTreeMap<String, CaptureResult>,
) {
    let name = capture_name_of(capture);
    let mut merged_rows = Vec::new();
    let mut merged_collections = Vec::new();
    let mut kind = None;
    for index in 0..cluster.len() {
        let (Ok(node), Ok(access)) = (cluster.node(index), tenant.access(index)) else {
            tracing::warn!(
                capture = %name,
                node_index = index,
                "all-node capture omitted because node access was unavailable"
            );
            return;
        };
        let mut per_node = BTreeMap::new();
        for (existing_name, existing_val) in results.iter() {
            per_node.insert(existing_name.clone(), existing_val.clone());
        }
        run_single_capture(
            access,
            node.did(),
            session_id,
            tenant.workspace_root(),
            capture,
            bindings.on_node(nodes, index),
            &mut per_node,
        )
        .await;
        let Some(result) = per_node.remove(name) else {
            // Never publish partial cluster-wide rows as complete evidence: a
            // zero-row or max-count check could otherwise pass while a peer failed.
            tracing::warn!(
                capture = %name,
                node_index = index,
                node_did = %node.did(),
                "all-node capture failed on peer; omitting incomplete merged capture"
            );
            return;
        };
        match result {
            CaptureResult::Documents { rows } => {
                kind = Some("documents");
                for mut row in rows {
                    if let Some(obj) = row.as_object_mut() {
                        obj.insert("_node_did".into(), Value::String(node.did().to_owned()));
                        obj.insert("_node_index".into(), serde_json::json!(index));
                    }
                    merged_rows.push(row);
                }
            }
            CaptureResult::Schema { collections } => {
                kind = Some("schema");
                merged_collections.extend(collections);
            }
            CaptureResult::Files { .. } => {
                results.insert(name.to_owned(), result);
                return;
            }
        }
    }
    match kind {
        Some("documents") => {
            results.insert(
                name.to_owned(),
                CaptureResult::Documents { rows: merged_rows },
            );
        }
        Some("schema") => {
            results.insert(
                name.to_owned(),
                CaptureResult::Schema {
                    collections: merged_collections,
                },
            );
        }
        _ => {}
    }
}

fn capture_name_of(capture: &Capture) -> &str {
    match capture {
        Capture::Schema { name, .. }
        | Capture::Documents { name, .. }
        | Capture::File { name, .. }
        | Capture::Runs { name, .. } => name,
    }
}

pub(super) async fn run_captures_with_access(
    access: &gents_store::config_client::ConfigAccess,
    trial_did: &str,
    session_id: &str,
    workspace: &Path,
    captures: &[Capture],
    bindings: CaptureBindings<'_>,
) -> BTreeMap<String, CaptureResult> {
    let mut results = BTreeMap::new();
    for capture in captures {
        run_single_capture(
            access,
            trial_did,
            session_id,
            workspace,
            capture,
            bindings,
            &mut results,
        )
        .await;
    }
    results
}

async fn run_single_capture(
    access: &gents_store::config_client::ConfigAccess,
    trial_did: &str,
    session_id: &str,
    workspace: &Path,
    capture: &Capture,
    bindings: CaptureBindings<'_>,
    results: &mut BTreeMap<String, CaptureResult>,
) {
    match capture {
        Capture::Schema {
            name, collections, ..
        } => {
            let mut versions = Vec::new();
            let mut failed = false;
            for collection in collections {
                match access.collection_version(collection).await {
                    Ok(Some(version)) => versions.push(version),
                    Ok(None) => {}
                    Err(error) => {
                        tracing::warn!(error = %format!("{error:#}"), capture = %name,
                            "eval schema capture failed; recording no capture");
                        failed = true;
                        break;
                    }
                }
            }
            if !failed {
                results.insert(
                    name.clone(),
                    CaptureResult::Schema {
                        collections: versions,
                    },
                );
            }
        }
        Capture::Documents {
            name,
            collection,
            filter,
            fields,
            ..
        } if collection == harness::REQUESTS_COLLECTION => {
            match fixture_requests(bindings, filter, fields) {
                Ok(rows) => {
                    results.insert(name.clone(), CaptureResult::Documents { rows });
                }
                Err(error) => tracing::warn!(
                    error = %format!("{error:#}"),
                    capture = %name,
                    "eval fixture request capture failed; the stage records no capture under that name"
                ),
            }
        }
        Capture::Documents {
            name,
            collection,
            filter,
            fields,
            signer,
            signed_by,
            ..
        } => {
            let bound =
                bind_capture_subject(filter, session_id, bindings, results).and_then(|filter| {
                    let signed_by = signed_by
                        .as_ref()
                        .map(|by| bind_signer(by, session_id, bindings, results))
                        .transpose()?;
                    Ok((filter, signed_by))
                });
            let (filter, signed_by) = match bound {
                Ok(bound) => bound,
                Err(error) => {
                    tracing::warn!(%error, capture = %name, "eval capture identity binding failed");
                    return;
                }
            };
            let rows = async {
                let rows =
                    capture_documents_with_access(access, collection, &filter, fields, trial_did)
                        .await?;
                with_signers(access, rows, *signer, signed_by.as_deref()).await
            };
            match rows.await {
                Ok(rows) => {
                    results.insert(name.clone(), CaptureResult::Documents { rows });
                }
                Err(error) => tracing::warn!(
                    error = %format!("{error:#}"),
                    capture = %name,
                    "eval document capture failed; the stage records no capture under that name"
                ),
            }
        }
        Capture::File {
            name,
            glob,
            text_paths,
            ..
        } => {
            if let Some(result) = capture_files(workspace, glob, text_paths) {
                results.insert(name.clone(), result);
            }
        }
        Capture::Runs {
            name,
            trigger_id,
            source_collection,
            of_seed,
            ..
        } => match runs::capture_runs(
            access,
            trial_did,
            &runs::RunSelector {
                trigger: trigger_id.clone(),
                collection: source_collection.clone(),
                of_seed: *of_seed,
            },
            bindings,
        )
        .await
        {
            Ok(rows) => {
                results.insert(name.clone(), CaptureResult::Documents { rows });
            }
            Err(error) => tracing::warn!(
                error = %format!("{error:#}"),
                capture = %name,
                "eval runs capture failed; the stage records no capture under that name"
            ),
        },
    }
}

fn fixture_requests(
    bindings: CaptureBindings<'_>,
    filter: &Value,
    fields: &[String],
) -> Result<Vec<Value>> {
    let server = bindings
        .fixture
        .context("the trial has no fixture server")?;
    Ok(harness::select_requests(
        &server.requests(),
        filter,
        fields,
    )?)
}

fn bind_capture_subject(
    filter: &Value,
    session_id: &str,
    bindings: CaptureBindings<'_>,
    captures: &BTreeMap<String, CaptureResult>,
) -> Result<Value> {
    let mut filter = bind_capture_session(filter, session_id);
    bind_capture_evaluator(&mut filter, bindings.evaluator_did)?;
    bind_capture_request(&mut filter, bindings.request_id)?;
    crate::runner::subject_binding::bind_subject_references(&mut filter, bindings.subject)?;
    bind_capture_references(&mut filter, captures)?;
    Ok(filter)
}

fn bind_signer(
    reference: &Value,
    session_id: &str,
    bindings: CaptureBindings<'_>,
    captures: &BTreeMap<String, CaptureResult>,
) -> Result<String> {
    match bind_capture_subject(reference, session_id, bindings, captures)? {
        Value::String(did) if identity::Did::new(&did).is_ok() => Ok(did),
        other => anyhow::bail!("signed_by resolves to {other}, not a DID"),
    }
}

/// Rows with the provenance a capture opted into: `signed_by` keeps the rows
/// that DID signed every version of
/// ([`gents_store::provenance::DocumentSigners::signed_only_by`]) and `signer`
/// adds each kept row's signers as `_signer`.
async fn with_signers(
    access: &gents_store::config_client::ConfigAccess,
    rows: Vec<Value>,
    signer: bool,
    signed_by: Option<&str>,
) -> Result<Vec<Value>> {
    if !signer && signed_by.is_none() {
        return Ok(rows);
    }
    let mut kept = Vec::with_capacity(rows.len());
    for mut row in rows {
        let doc_id = row["_docID"]
            .as_str()
            .context("a captured row came back without _docID")?;
        let signers = gents_store::provenance::document_signers(access, doc_id)
            .await
            .with_context(|| format!("naming the signers of document {doc_id}"))?;
        if signed_by.is_some_and(|only| !signers.signed_only_by(only)) {
            continue;
        }
        if signer {
            row["_signer"] = serde_json::to_value(signers)?;
        }
        kept.push(row);
    }
    Ok(kept)
}

fn bind_capture_request(value: &mut Value, request_id: Option<&str>) -> Result<()> {
    match value {
        Value::String(text) if text == "$request" => {
            *text = request_id
                .filter(|id| !id.is_empty())
                .context("eval stage request ID is not available")?
                .to_owned();
        }
        Value::Array(values) => {
            for value in values {
                bind_capture_request(value, request_id)?;
            }
        }
        Value::Object(fields) => {
            for value in fields.values_mut() {
                bind_capture_request(value, request_id)?;
            }
        }
        _ => {}
    }
    Ok(())
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CaptureReference {
    capture: String,
    source_match: Expectation,
    field: String,
}

pub(crate) fn substitute_capture_references(value: &Value) -> Result<Value> {
    if let Some(reference) = value.as_object().and_then(|object| {
        (object.len() == 1)
            .then(|| object.get("$capture"))
            .flatten()
    }) {
        let reference: CaptureReference = serde_json::from_value(reference.clone())?;
        let _ = test(reference.source_match).map_err(anyhow::Error::msg)?;
        anyhow::ensure!(
            !reference.capture.is_empty() && !reference.field.is_empty(),
            "capture reference capture and field must be nonempty"
        );
        return Ok(Value::String("capture-reference".to_owned()));
    }
    match value {
        Value::Array(items) => items
            .iter()
            .map(substitute_capture_references)
            .collect::<Result<Vec<_>>>()
            .map(Value::Array),
        Value::Object(fields) => fields
            .iter()
            .map(|(key, nested)| Ok((key.clone(), substitute_capture_references(nested)?)))
            .collect::<Result<serde_json::Map<String, Value>>>()
            .map(Value::Object),
        other => Ok(other.clone()),
    }
}

fn bind_capture_references(
    value: &mut Value,
    captures: &BTreeMap<String, CaptureResult>,
) -> Result<()> {
    if let Some(reference) = value.as_object().and_then(|object| {
        (object.len() == 1)
            .then(|| object.get("$capture"))
            .flatten()
    }) {
        let reference: CaptureReference = serde_json::from_value(reference.clone())?;
        let (field, matcher) = test(reference.source_match).map_err(anyhow::Error::msg)?;
        let Some(CaptureResult::Documents { rows }) = captures.get(&reference.capture) else {
            anyhow::bail!("referenced capture is unavailable: {}", reference.capture);
        };
        let lookup =
            |row: &Value, path: &str| path.split('.').try_fold(row, |v, key| v.get(key)).cloned();
        let mut matching = rows.iter().filter(|row| {
            field
                .resolve(|path| lookup(row, path))
                .is_some_and(|actual| matcher.holds(&actual))
        });
        let row = matching
            .next()
            .context("capture reference has no matching row")?;
        anyhow::ensure!(matching.next().is_none(), "capture reference is ambiguous");
        let selected =
            lookup(row, &reference.field).context("capture reference field is absent")?;
        anyhow::ensure!(
            selected.as_str().is_some_and(|s| !s.is_empty()),
            "capture reference field is not a nonempty string"
        );
        *value = selected;
    } else {
        match value {
            Value::Array(values) => {
                for value in values {
                    bind_capture_references(value, captures)?;
                }
            }
            Value::Object(fields) => {
                for value in fields.values_mut() {
                    bind_capture_references(value, captures)?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn bind_capture_evaluator(value: &mut Value, evaluator_did: Option<&str>) -> Result<()> {
    match value {
        Value::String(text) if text == "$evaluator" => {
            *text = evaluator_did
                .filter(|did| !did.is_empty())
                .context("eval capture evaluator DID is not available")?
                .to_owned();
        }
        Value::Array(values) => {
            for value in values {
                bind_capture_evaluator(value, evaluator_did)?;
            }
        }
        Value::Object(fields) => {
            for value in fields.values_mut() {
                bind_capture_evaluator(value, evaluator_did)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn bind_capture_session(value: &Value, session_id: &str) -> Value {
    match value {
        Value::String(text) if text == "$session" => Value::String(session_id.into()),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|v| bind_capture_session(v, session_id))
                .collect(),
        ),
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(key, v)| (key.clone(), bind_capture_session(v, session_id)))
                .collect(),
        ),
        other => other.clone(),
    }
}

#[cfg(test)]
pub(super) async fn capture_documents(
    node: &EmbeddedNode,
    collection: &str,
    filter: &Value,
    fields: &[String],
    trial_did: &str,
) -> Result<Vec<Value>> {
    let query = documents_capture_query(collection, filter, fields, trial_did)?;
    let response = graphql_with_transaction_retry(node, &query, "eval trial capture").await?;
    Ok(response
        .data
        .as_ref()
        .and_then(|data| data.get(collection))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default())
}

pub(in crate::runner::embedded) async fn capture_documents_with_access(
    access: &gents_store::config_client::ConfigAccess,
    collection: &str,
    filter: &Value,
    fields: &[String],
    trial_did: &str,
) -> Result<Vec<Value>> {
    let query = documents_capture_query(collection, filter, fields, trial_did)?;
    if collection == gents_protocol::schemas::INFERENCE_BACKEND_NAME {
        return capture_inference_backends(access, filter, fields, trial_did).await;
    }
    let response = access.execute(&query).await?;
    Ok(response
        .get("data")
        .and_then(|data| data.get(collection))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default())
}

async fn capture_inference_backends(
    access: &gents_store::config_client::ConfigAccess,
    filter: &Value,
    fields: &[String],
    trial_did: &str,
) -> Result<Vec<Value>> {
    let (allowed, _) = gents_documents::config_projection(
        gents_store::collection::Collection::InferenceBackend,
        None,
    )?;
    let mut filter_fields = Vec::new();
    gents_session::defra_tools::defra_query::collect_filter_field_keys(filter, &mut filter_fields);
    for field in fields.iter().chain(filter_fields.iter()) {
        anyhow::ensure!(
            field == "_docID" || allowed.contains(&field.as_str()),
            "field {field:?} is not part of the logical InferenceBackend"
        );
    }
    let query = documents_capture_query(
        gents_protocol::schemas::INFERENCE_BACKEND_METADATA_NAME,
        filter,
        &["node_did".into()],
        trial_did,
    )?;
    let mut selected = vec!["_docID".to_owned()];
    for field in fields.iter().cloned().chain(
        filter
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(key, _)| !key.starts_with('_'))
            .map(|(key, _)| key.clone()),
    ) {
        if !selected.contains(&field) {
            selected.push(field);
        }
    }
    access
        .transact_readonly("eval.capture.inference_backends", |txn| {
            let query = &query;
            let selected = &selected;
            Box::pin(async move {
                let response = txn.execute(query).await?;
                let rows = response["data"]
                    [gents_protocol::schemas::INFERENCE_BACKEND_METADATA_NAME]
                    .as_array()
                    .context("backend metadata capture returned no rows array")?;
                let mut nodes = BTreeSet::new();
                for row in rows {
                    nodes.insert(
                        row["node_did"]
                            .as_str()
                            .context("backend metadata lacks node_did")?
                            .to_owned(),
                    );
                }
                let mut by_doc = BTreeMap::new();
                for node in nodes {
                    for backend in
                        gents_documents::list_inference_backends_in_txn(txn, &node).await?
                    {
                        let doc = backend
                            .physical_doc_id
                            .clone()
                            .context("backend metadata lacks physical identity")?;
                        let enabled = backend.enabled;
                        let mut value = serde_json::to_value(backend)?;
                        let object = value
                            .as_object_mut()
                            .context("backend projection is not an object")?;
                        object.insert("_docID".into(), Value::String(doc.clone()));
                        object.insert("enabled".into(), Value::Bool(enabled));
                        by_doc.insert(doc, value);
                    }
                }
                rows.iter()
                    .map(|row| {
                        let doc = row["_docID"]
                            .as_str()
                            .context("backend metadata lacks physical identity")?;
                        let backend = by_doc
                            .get(doc)
                            .context("matching backend is unavailable to the same actor")?;
                        let mut projected = serde_json::Map::new();
                        for field in selected {
                            projected.insert(
                                field.clone(),
                                backend.get(field).cloned().unwrap_or(Value::Null),
                            );
                        }
                        Ok(Value::Object(projected))
                    })
                    .collect::<Result<Vec<_>>>()
            })
        })
        .await
}

pub(crate) fn documents_capture_query(
    collection: &str,
    filter: &Value,
    fields: &[String],
    trial_did: &str,
) -> Result<String> {
    validate_collection_identifier(collection)?;
    anyhow::ensure!(
        !gents_protocol::schemas::is_credential_collection(collection)
            || collection == gents_protocol::schemas::INFERENCE_BACKEND_NAME,
        "credential collection {collection:?} cannot be retained as eval capture evidence"
    );
    validate_filter_names(filter)?;
    for field in fields {
        anyhow::ensure!(
            !gents_session::defra_tools::defra_query::is_restricted_field(collection, field),
            "field {field:?} on {collection:?} is restricted and cannot be captured"
        );
    }
    let mut filter_fields = Vec::new();
    gents_session::defra_tools::defra_query::collect_filter_field_keys(filter, &mut filter_fields);
    for field in &filter_fields {
        anyhow::ensure!(
            !gents_session::defra_tools::defra_query::is_restricted_field(collection, field),
            "field {field:?} on {collection:?} is restricted and cannot be used in a capture filter"
        );
    }
    let mut selected = vec!["_docID".to_string()];
    let filter_fields = filter
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(key, _)| !key.starts_with('_'))
        .map(|(key, _)| key.clone());
    for field in fields.iter().cloned().chain(filter_fields) {
        validate_graphql_name(&field)?;
        if !selected.contains(&field) {
            selected.push(field);
        }
    }
    Ok(format!(
        "query {{ {collection}(filter: {}) {{ {} }} }}",
        render_graphql_input(filter, trial_did),
        selected.join(" ")
    ))
}

fn validate_filter_names(filter: &Value) -> Result<()> {
    match filter {
        Value::Object(map) => map.iter().try_for_each(|(key, nested)| {
            validate_graphql_name(key)?;
            validate_filter_names(nested)
        }),
        Value::Array(items) => items.iter().try_for_each(validate_filter_names),
        _ => Ok(()),
    }
}

pub(crate) fn render_graphql_input(value: &Value, trial_did: &str) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(value) => value.to_string(),
        Value::Number(value) => value.to_string(),
        Value::String(text) => format!(
            "\"{}\"",
            escape_graphql_string(&text.replace("$trial", trial_did))
        ),
        Value::Array(items) => format!(
            "[{}]",
            items
                .iter()
                .map(|item| render_graphql_input(item, trial_did))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Value::Object(map) => format!(
            "{{{}}}",
            map.iter()
                .map(|(key, nested)| format!("{key}: {}", render_graphql_input(nested, trial_did)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

fn capture_files(
    workspace: &Path,
    glob: &str,
    text_paths: &BTreeSet<String>,
) -> Option<CaptureResult> {
    match collect_files(workspace, glob, text_paths) {
        Ok(result) => Some(result),
        Err(error) => {
            tracing::warn!(
                error = %format!("{error:#}"),
                glob = %glob,
                "eval file capture was refused or failed; the stage records no capture under that name"
            );
            None
        }
    }
}

const MAX_CAPTURE_FILE_BYTES: u64 = 64 * 1024 * 1024;

fn open_workspace_regular_file(path: &Path) -> std::io::Result<std::fs::File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    opts.open(path)
}

fn collect_files(
    workspace: &Path,
    glob: &str,
    text_paths: &BTreeSet<String>,
) -> Result<CaptureResult> {
    anyhow::ensure!(
        Path::new(glob)
            .components()
            .all(|component| matches!(component, Component::Normal(_))),
        "file capture glob {glob:?} must stay inside the trial workspace"
    );
    let resolved_workspace = workspace
        .canonicalize()
        .with_context(|| format!("resolving {}", workspace.display()))?;
    let root = glob::Pattern::escape(
        workspace
            .to_str()
            .with_context(|| format!("{} is not UTF-8", workspace.display()))?,
    );
    let mut files = Vec::new();
    let mut outside_workspace = Vec::new();
    let mut non_files = Vec::new();
    for matched in glob::glob(&format!("{root}/{glob}")).context("compiling a capture glob")? {
        let path = matched.context("reading a capture glob match")?;
        let relative = path
            .strip_prefix(workspace)
            .with_context(|| format!("{} is outside the trial workspace", path.display()))?
            .to_str()
            .with_context(|| format!("{} is not UTF-8", path.display()))?
            .to_string();
        let sym_meta = match std::fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(_) => {
                non_files.push(relative);
                continue;
            }
        };
        if sym_meta.file_type().is_symlink() {
            match path.canonicalize() {
                Ok(resolved) if resolved.starts_with(&resolved_workspace) => {
                    non_files.push(relative);
                }
                Ok(_) => {
                    tracing::warn!(
                        path = %path.display(),
                        workspace = %resolved_workspace.display(),
                        "eval file capture skipped a symlink resolving outside the trial workspace"
                    );
                    outside_workspace.push(relative);
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    non_files.push(relative);
                }
                Err(_) => {
                    tracing::warn!(
                        path = %path.display(),
                        workspace = %resolved_workspace.display(),
                        "eval file capture skipped an unresolvable symlink"
                    );
                    outside_workspace.push(relative);
                }
            }
            continue;
        }
        if !sym_meta.file_type().is_file() {
            non_files.push(relative);
            continue;
        }
        let parent_inside = path
            .parent()
            .and_then(|parent| parent.canonicalize().ok())
            .is_some_and(|resolved| resolved.starts_with(&resolved_workspace));
        if !parent_inside {
            tracing::warn!(
                path = %path.display(),
                workspace = %resolved_workspace.display(),
                "eval file capture skipped a match whose parent resolves outside the trial workspace"
            );
            outside_workspace.push(relative);
            continue;
        }
        let file = match open_workspace_regular_file(&path) {
            Ok(file) => file,
            Err(error) if error.raw_os_error() == Some(libc::ELOOP) => {
                outside_workspace.push(relative);
                continue;
            }
            Err(error) => {
                return Err(error).with_context(|| format!("opening {}", path.display()));
            }
        };
        let opened_meta = file
            .metadata()
            .with_context(|| format!("stat {}", path.display()))?;
        if !opened_meta.file_type().is_file() {
            non_files.push(relative);
            continue;
        }
        let keep_text = text_paths.contains(&relative);
        files.push(FileRef::from_reader(
            relative,
            file,
            keep_text,
            MAX_CAPTURE_FILE_BYTES,
        )?);
    }
    files.sort_by(|left, right| left.path.cmp(&right.path));
    outside_workspace.sort();
    non_files.sort();
    Ok(CaptureResult::Files {
        files,
        outside_workspace,
        non_files,
    })
}

#[cfg(test)]
mod tests;
