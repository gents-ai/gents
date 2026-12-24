use anyhow::Result;
use gents_protocol::session::SessionScope;
use gents_store::config_client::ConfigApplyTxn;
use serde_json::Value;

use super::ContentReader;

/// Drops from `response`'s `collection` rows, before any is decoded or
/// counted, those the Agent of the session `scope` did not create: it writes
/// every capture of its session's tools (Lean `Projection.expectedOwner`).
/// None is left when the session or a row's creator is unknown.
pub async fn retain_captured_rows_in_txn(
    txn: &ConfigApplyTxn<'_>,
    scope: &SessionScope,
    response: &mut Value,
    collection: &str,
) -> Result<()> {
    let session = gents_store::config_client::agent_session::load_agent_session_owner_in_txn(
        txn,
        &scope.node_did,
        &scope.session_id,
    )
    .await?;
    let creators = session
        .iter()
        .map(|row| row.session.agent_did.as_str())
        .collect::<Vec<_>>();
    txn.retain_rows_created_by(response, collection, &creators)
        .await?;
    Ok(())
}

impl ContentReader<'_, '_> {
    /// [`retain_captured_rows_in_txn`] from either reader.
    pub(crate) async fn retain_captured_rows(
        self,
        scope: &SessionScope,
        response: Value,
        collection: &str,
    ) -> Result<Value> {
        match self {
            Self::Access(access) => {
                access
                    .transact_readonly("file_contents.captured_rows", |txn| {
                        let mut response = response.clone();
                        Box::pin(async move {
                            retain_captured_rows_in_txn(txn, scope, &mut response, collection)
                                .await?;
                            Ok::<_, anyhow::Error>(response)
                        })
                    })
                    .await
            }
            Self::Transaction(txn) => {
                let mut response = response;
                retain_captured_rows_in_txn(txn, scope, &mut response, collection).await?;
                Ok(response)
            }
        }
    }
}
