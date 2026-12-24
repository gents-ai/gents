use std::sync::Arc;

use anyhow::Context as _;
use defra_node::Node as EmbeddedNode;
use gents_protocol::document_query::{
    fields::owed_delivery as fields, Create, Filter, Input, Query, Selection,
};
use gents_protocol::owed_delivery::OwedDeliveryRow;

use super::{ConfigAccess, ConfigApplyTxn};

/// Creates the record under the runtime's Node unless the runtime already
/// recorded its key (Lean `Hooks.OwedDelivery.publishOne`).
async fn create_unless_present(
    txn: &ConfigApplyTxn<'_>,
    runtime: &identity::Did,
    row: &OwedDeliveryRow,
) -> anyhow::Result<()> {
    txn.validate_runtime_actor(runtime)?;
    let mut existing = txn
        .run(
            &Query::select(Selection::doc_id())
                .filter(Filter::eq(fields::DELIVERY_KEY, row.delivery_key.as_str()))
                .render(),
        )
        .await?;
    txn.retain_rows_owned_by_actor(&mut existing, "OwedDelivery")
        .await?;
    if !gents_protocol::graphql::graphql_rows_from_response(&existing, "OwedDelivery").is_empty() {
        return Ok(());
    }
    let (node, _) = super::node_deferred_operation::published_node_in_txn(txn, runtime)
        .await?
        .context("the runtime has published no Node to file an owed delivery under")?;
    let mut input = serde_json::to_value(row)?;
    input["_nodeID"] = node.into();
    let input = Input::from_serialized(input);
    txn.run(&Create::<fields::Doc>::new(input).render()).await?;
    Ok(())
}

/// Publishes one owed delivery as the runtime, in its own transaction.
async fn publish(
    access: &ConfigAccess,
    runtime: &identity::Did,
    row: &OwedDeliveryRow,
) -> anyhow::Result<()> {
    access
        .transact_write("hooks.owed_delivery.publish", |txn| {
            Box::pin(create_unless_present(txn, runtime, row))
        })
        .await
}

/// Publishes the deliveries a committed transaction owes, as the runtime
/// identity of the node that hosted it. Never fails the committed
/// transaction: its transition committed whatever happens to the record
/// (Lean `Hooks.must_commit_is_decided_by_core`); a record that is not
/// published is reported.
pub(super) async fn publish_owed(node: Option<&Arc<EmbeddedNode>>, rows: Vec<OwedDeliveryRow>) {
    let runtime = node.and_then(|node| {
        node.node_identity_did()
            .and_then(|did| identity::Did::new(did).ok())
            .map(|did| (node, did))
    });
    let Some((node, runtime)) = runtime else {
        for row in &rows {
            tracing::warn!(
                point = row.point,
                plugin = row.plugin,
                subject = row.subject_id,
                "an owed lifecycle delivery cannot be recorded outside its hosting runtime"
            );
        }
        return;
    };
    let access = ConfigAccess::local_as(Arc::clone(node), runtime.clone());
    for mut row in rows {
        row.node_did = runtime.as_str().to_owned();
        let row = &row;
        if let Err(error) = publish(&access, &runtime, row).await {
            tracing::warn!(
                point = row.point,
                plugin = row.plugin,
                subject = row.subject_id,
                error = %gents_protocol::error_chain::ErrorChain(error.as_ref()),
                "an owed lifecycle delivery was not recorded"
            );
        }
    }
}
