use anyhow::{Context, Result};

use gents_store::collection::Collection;
use gents_store::config_client::{publish_node_managers_in_txn, ConfigApplyTxn};

pub async fn publish_secret_configuration_in_txn(
    txn: &ConfigApplyTxn<'_>,
    collection: &str,
    doc_id: &str,
    node_did: &str,
) -> Result<()> {
    txn.add_actor_relationship(
        collection,
        doc_id,
        "runtime_writer",
        &identity::Did::new(node_did)?,
    )
    .await?;
    Ok(())
}

/// The registered Node a new row of `node_did` binds as its parent.
pub async fn registered_node_doc_in_txn(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
) -> Result<String> {
    let (parent, _) =
        super::desired_state::read::read_record(txn, Collection::Node, node_did, node_did)
            .await?
            .context("document publication requires a visible Node")?;
    let owners = txn
        .document_owner_registration("Node", std::slice::from_ref(&parent))
        .await?;
    anyhow::ensure!(
        owners.len() == 1
            && owners[0].doc_id == parent
            && owners[0].visible
            && owners[0].registered,
        "document publication requires a registered Node owner"
    );
    Ok(parent)
}

pub async fn publish_node_child_in_txn(
    txn: &ConfigApplyTxn<'_>,
    collection: &str,
    doc_id: &str,
    node_did: &str,
) -> Result<()> {
    let parent = registered_node_doc_in_txn(txn, node_did).await?;
    txn.add_resource_relationship(collection, doc_id, "parent", "nodes", &parent)
        .await?;
    publish_configuration_managers_in_txn(txn, collection, doc_id, &parent).await
}

/// The managers of a row whose bound field already files it under `parent`.
pub(crate) async fn publish_configuration_managers_in_txn(
    txn: &ConfigApplyTxn<'_>,
    collection: &str,
    doc_id: &str,
    parent: &str,
) -> Result<()> {
    match gents_protocol::schemas::identity_policy_resource(collection) {
        Some("configuration") => {
            publish_node_managers_in_txn(txn, collection, doc_id, "selection_manager", parent)
                .await?;
        }
        Some("shared_inference_backends") => {
            publish_node_managers_in_txn(txn, collection, doc_id, "selection_manager", parent)
                .await?;
            publish_node_managers_in_txn(txn, collection, doc_id, "uses_manager", parent).await?;
        }
        _ => {}
    }
    Ok(())
}
