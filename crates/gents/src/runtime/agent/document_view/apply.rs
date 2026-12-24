#[cfg(test)]
use super::ControlUpdateOutcome;
use super::DocumentRuntimeView;
use anyhow::{Context, Result};
use defra_node::Node as EmbeddedNode;
use gents_documents::{config_projection, Trigger};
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
                    let contained = match (&mut admission, response.get_mut("data")) {
                        (Some(admission), Some(data)) => {
                            admission
                                .admit(Collection::Trigger.graphql_type(), data)
                                .await?
                        }
                        _ => RapidHashSet::default(),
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
