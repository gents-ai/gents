use super::*;
pub async fn agent_data(db: &AgentHome, query: &str) -> serde_json::Value {
    db.agent_access.execute(query).await.unwrap()["data"].clone()
}

pub async fn agent_write(db: &AgentHome, operation: &'static str, mutation: &str) {
    db.agent_access
        .transact_write(operation, |txn| {
            Box::pin(async move {
                Ok::<_, anyhow::Error>(
                    txn.execute(&gents_store::test_support::filed_rows_in_txn(txn, mutation).await)
                        .await?,
                )
            })
        })
        .await
        .unwrap();
}
