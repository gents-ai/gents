#[cfg(test)]
use super::ControlUpdateOutcome;
use super::DocumentRuntimeView;
use anyhow::{Context, Result};
use defra_node::Node as EmbeddedNode;
use gents_documents::{
    config_projection, BackendModelCatalog, InferenceBackendObservation, Trigger,
};
use gents_store::collection::Collection;
use gents_store::config_client::ConfigAccess;
use gents_store::graphql::escape_graphql_string;
use rapidhash::{RapidHashMap, RapidHashSet};

const TRIGGER_CHECK_CHUNK_SIZE: usize = 128;

/// Runtime-observed collections that are not themselves configuration.
/// PackInstallation is not itself configuration: a pack install or remove
/// writes or deletes only this record, and the plugin-store change it carries
/// reaches change detection through the resolved plugin identities on the
/// tool surface, so it must still wake the reconciler.
const OBSERVED_NON_CONFIG_COLLECTIONS: [&str; 4] = [
    "OAuthCredential",
    "ToolServiceHealthState",
    "PackInstallation",
    gents_protocol::schemas::INFERENCE_BACKEND_OBSERVATION_NAME,
];

/// Every collection whose change can alter the runtime control snapshot.
pub(crate) fn control_collection_names() -> impl Iterator<Item = &'static str> {
    Collection::ALL
        .iter()
        .map(|collection| collection.graphql_type())
        .chain(OBSERVED_NON_CONFIG_COLLECTIONS)
}

pub(crate) fn is_relevant_control_collection(collection_name: &str) -> bool {
    control_collection_names().any(|name| name == collection_name)
}

fn trigger_config_eq(left: &Trigger, right: &Trigger) -> bool {
    let mut left_normalized = left.clone();
    let mut right_normalized = right.clone();
    left_normalized.updated_at = None;
    right_normalized.updated_at = None;
    left_normalized == right_normalized
}

pub(crate) async fn trigger_config_changed(
    node: &std::sync::Arc<EmbeddedNode>,
    node_did: &str,
    reader_did: &str,
    doc_ids: &RapidHashSet<String>,
    view: &DocumentRuntimeView,
) -> Result<bool> {
    if doc_ids.is_empty() {
        return Ok(false);
    }
    anyhow::ensure!(
        view.node.value.node_did == node_did,
        "runtime view owner mismatch"
    );
    let reader = identity::Did::new(reader_did.to_owned()).context("invalid runtime reader DID")?;
    let fields = config_projection(Collection::Trigger, None)?.0.join(" ");
    let existing_by_doc_id = view
        .triggers
        .values()
        .map(|record| (record.doc_id.as_str(), &record.value))
        .collect::<RapidHashMap<_, _>>();
    let doc_id_list = doc_ids.iter().cloned().collect::<Vec<_>>();
    let owner = node_did.to_owned();
    let owner_escaped = escape_graphql_string(node_did);
    let node_doc_id = view.node.doc_id.clone();
    let queries = doc_id_list
        .chunks(TRIGGER_CHECK_CHUNK_SIZE)
        .map(|chunk| {
            let ids_list = chunk
                .iter()
                .map(|doc_id| format!(r#""{}""#, escape_graphql_string(doc_id)))
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                r#"{{ Trigger(filter: {{ _docID: {{ _in: [{ids_list}] }}, node_did: {{ _eq: "{owner_escaped}" }} }}) {{ _docID _version {{ cid height fieldName }} tenant_id {fields} }} }}"#
            )
        })
        .collect::<Vec<_>>();

    let mut fetched_by_doc_id = RapidHashMap::default();
    ConfigAccess::transact_local_readonly(
        node,
        Some(reader),
        "check_trigger_config_changes",
        move |txn| {
            let queries = queries.clone();
            let owner = owner.clone();
            let node_doc_id = node_doc_id.clone();
            Box::pin(async move {
                let mut admission =
                    gents_store::config_client::ConfigurationRows::begin(txn, &owner, &node_doc_id)
                        .await?;
                let mut rows_by_doc_id = RapidHashMap::default();
                let mut ignored_unknown_kinds = RapidHashMap::default();
                for query in &queries {
                    let mut response = txn.execute(query).await?;
                    let contained = match response.get_mut("data") {
                        Some(data) => {
                            admission
                                .admit(Collection::Trigger.graphql_type(), data)
                                .await?
                        }
                        None => RapidHashSet::default(),
                    };
                    let decoded = super::load::decode_collection_records::<Trigger>(
                        response.get("data"),
                        &owner,
                        Collection::Trigger,
                        &contained,
                        &mut ignored_unknown_kinds,
                    )?;
                    for ((_, trigger_id), record) in decoded.iter() {
                        rows_by_doc_id.insert(
                            record.doc_id.clone(),
                            (trigger_id.clone(), record.value.clone()),
                        );
                    }
                }
                Ok::<_, anyhow::Error>(rows_by_doc_id)
            })
        },
    )
    .await?
    .into_iter()
    .for_each(|(doc_id, entry)| {
        fetched_by_doc_id.insert(doc_id, entry);
    });

    for doc_id in &doc_id_list {
        match fetched_by_doc_id.get(doc_id.as_str()) {
            Some((trigger_id, decoded)) => {
                if gents_protocol::canonical::is_retired_reserved_id(trigger_id) {
                    if existing_by_doc_id.contains_key(doc_id.as_str()) {
                        return Ok(true);
                    }
                    continue;
                }
                let Some(existing) = existing_by_doc_id.get(doc_id.as_str()) else {
                    return Ok(true);
                };
                if !trigger_config_eq(decoded, existing) {
                    return Ok(true);
                }
            }
            None => {
                if existing_by_doc_id.contains_key(doc_id.as_str()) {
                    return Ok(true);
                }
            }
        }
    }

    Ok(false)
}

/// Whether two observations of a backend differ at most in their probe times,
/// which no resolution reads.
fn observation_config_eq(
    left: &InferenceBackendObservation,
    right: &InferenceBackendObservation,
) -> bool {
    let InferenceBackendObservation {
        metadata_doc_id,
        backend_id,
        catalogs,
        probe_status,
        last_probe: _,
    } = left;
    *metadata_doc_id == right.metadata_doc_id
        && *backend_id == right.backend_id
        && *probe_status == right.probe_status
        && catalogs.len() == right.catalogs.len()
        && catalogs.iter().zip(&right.catalogs).all(|(left, right)| {
            let BackendModelCatalog {
                node_did,
                observed_at: _,
                models,
            } = left;
            *node_did == right.node_did && *models == right.models
        })
}

pub(crate) async fn observation_config_changed(
    node: &std::sync::Arc<EmbeddedNode>,
    node_did: &str,
    reader_did: &str,
    view: &DocumentRuntimeView,
) -> Result<bool> {
    anyhow::ensure!(
        view.node.value.node_did == node_did,
        "runtime view owner mismatch"
    );
    let reader = identity::Did::new(reader_did.to_owned()).context("invalid runtime reader DID")?;
    let name = gents_protocol::schemas::INFERENCE_BACKEND_OBSERVATION_NAME;
    let query = format!(
        "{{ {} }}",
        gents_inference::backends::registry::backend_observations_query_root(node_did)?
    );
    let owner = node_did.to_owned();
    let node_doc_id = view.node.doc_id.clone();
    let (data, mut contained) = ConfigAccess::transact_local_readonly(
        node,
        Some(reader),
        "check_backend_observation_changes",
        move |txn| {
            let query = query.clone();
            let owner = owner.clone();
            let node_doc_id = node_doc_id.clone();
            Box::pin(async move {
                let mut admission =
                    gents_store::config_client::ConfigurationRows::begin(txn, &owner, &node_doc_id)
                        .await?;
                let mut response = txn.execute(&query).await?;
                let mut data = response
                    .get_mut("data")
                    .map(serde_json::Value::take)
                    .context("backend observation query returned no data")?;
                let contained = admission.admit(name, &mut data).await?;
                Ok::<_, anyhow::Error>((data, contained))
            })
        },
    )
    .await?;
    contained.extend(view.contained_backends.iter().cloned());
    let mut backends = view.backends.clone();
    backends.extend(view.unobservable_backends.clone());
    let (observations, _) =
        super::load::backend_observations(Some(&data), node_did, &contained, &mut backends)?;
    let same_backends = backends.len() == view.backends.len()
        && backends.keys().all(|id| view.backends.contains_key(id));
    let same_observations = observations.len() == view.backend_observations.len()
        && observations.iter().all(|(id, observation)| {
            view.backend_observations
                .get(id)
                .is_some_and(|loaded| observation_config_eq(observation, loaded))
        });
    Ok(!same_backends || !same_observations)
}

#[cfg(test)]
pub(crate) async fn apply_control_update(
    node_did: &str,
    collection_name: &str,
    _doc_id: &str,
    view: &mut DocumentRuntimeView,
) -> Result<ControlUpdateOutcome> {
    anyhow::ensure!(
        view.node.value.node_did == node_did,
        "runtime view owner mismatch"
    );
    if is_relevant_control_collection(collection_name) {
        Ok(ControlUpdateOutcome::FullReload)
    } else {
        Ok(ControlUpdateOutcome::Irrelevant)
    }
}
