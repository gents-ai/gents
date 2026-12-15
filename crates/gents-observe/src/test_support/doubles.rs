use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use gents_protocol::row::AgentRequestRow;
use gents_session::goal_history::{GoalCompositeCommit, ReuseFacts};
use gents_store::config_client::{ConfigApplyTxn, ConfigRead};
use serde_json::{json, Value};

pub(crate) struct ReadScope {
    pub(crate) rows: Vec<AgentRequestRow>,
    pub(crate) refuse_history: bool,
    pub(crate) history_reads: AtomicUsize,
}

#[async_trait::async_trait]
impl ConfigRead for ReadScope {
    async fn execute_read(
        &self,
        query: &str,
    ) -> Result<Value, gents_store::config_client::ConfigClientError> {
        if query.contains("AgentRequest(") {
            let rows = self
                .rows
                .iter()
                .map(|row| {
                    let mut value = serde_json::to_value(row).unwrap();
                    value["_docID"] = json!(row.doc_id);
                    value
                })
                .collect::<Vec<_>>();
            return Ok(json!({"data":{"AgentRequest":rows}}));
        }
        self.history_reads.fetch_add(1, Ordering::Relaxed);
        if self.refuse_history {
            return Err(gents_store::graphql::GraphqlResponseError::from(
                gents_protocol::database_error::GraphqlFailure::new(
                    "Goal",
                    json!([{"message": "retained Goal history is unavailable"}]),
                ),
            )
            .into());
        }
        Ok(json!({"data":{"Goal":[]}}))
    }
}

pub(crate) struct HistoryReader {
    pub(crate) calls: Mutex<Vec<Vec<String>>>,
    pub(crate) fault: Option<&'static str>,
}

#[async_trait::async_trait]
impl ConfigRead for HistoryReader {
    async fn execute_read(
        &self,
        query: &str,
    ) -> Result<Value, gents_store::config_client::ConfigClientError> {
        if query.contains("_commits(") {
            return Ok(json!({"data":{"_commits":(0..67).rev().map(|index| json!({
                "cid":format!("commit-{index:03}"), "height":index + 1, "fieldName":"_C",
                "heads":if index == 0 {vec![]} else {vec![json!({"cid":format!("commit-{:03}",index-1),"fieldName":"_C"})]}
            })).collect::<Vec<_>>()}}));
        }
        let Some((_, suffix)) = query.split_once("cid: [") else {
            return Ok(json!({"data":{"Goal":[{"_docID":"goal-document"}]}}));
        };
        let (raw, _) = suffix.split_once(']').unwrap();
        let cids: Vec<String> = serde_json::from_str(&format!("[{raw}]"))?;
        let batch = {
            let mut calls = self.calls.lock().unwrap();
            calls.push(cids.clone());
            calls.len()
        };
        if batch == 2 && self.fault == Some("unavailable") {
            return Err(gents_store::config_client::ConfigClientError::Json(
                serde_json::Error::io(std::io::Error::other("retained block unavailable")),
            ));
        }
        let mut rows = cids
            .iter()
            .map(|cid| {
                json!({
                    "_docID":"goal-document", "node_did":"owner", "session_id":"chat", "goal_id":"goal",
                    "status":"active", "objective":cid, "assignment_root_request_doc_id":"physical-root"
                })
            })
            .collect::<Vec<_>>();
        if batch == 2 && self.fault == Some("omitted") {
            rows.pop();
        }
        if batch == 2 && self.fault == Some("foreign") {
            rows[0]["node_did"] = json!("other-owner");
        }
        if batch == 2 && self.fault == Some("projection") {
            rows[0]["status"] = json!("paused");
        }
        Ok(json!({"data":{"Goal":rows}}))
    }
}

pub(crate) struct UnchangedAssignmentReader {
    pub(crate) inner: HistoryReader,
    pub(crate) metadata_fault: Option<&'static str>,
}

#[async_trait::async_trait]
impl ConfigRead for UnchangedAssignmentReader {
    async fn execute_read(
        &self,
        query: &str,
    ) -> Result<Value, gents_store::config_client::ConfigClientError> {
        let mut response = self.inner.execute_read(query).await?;
        if let Some(commits) = response
            .pointer_mut("/data/_commits")
            .and_then(Value::as_array_mut)
        {
            for commit in commits {
                let height = commit["height"].as_u64().unwrap();
                commit["links"] = json!([{
                    "cid":format!("field-{height}"),
                    "height":height,
                    "fieldName":if height == 1 {"goal_id"} else {"tokens_used"}
                }]);
                for head in commit["heads"].as_array_mut().unwrap() {
                    head["height"] = json!(height - 1);
                }
                if height == 21 {
                    match self.metadata_fault {
                        Some("missing_link") => {
                            commit["links"][0].as_object_mut().unwrap().remove("height");
                        }
                        Some("unknown_link") => {
                            commit["links"][0]["fieldName"] = json!("future_field")
                        }
                        Some("immutable") => commit["links"][0]["fieldName"] = json!("_I"),
                        Some("assignment") => commit["links"][0]["fieldName"] = json!("status"),
                        Some("merge") => commit["heads"]
                            .as_array_mut()
                            .unwrap()
                            .push(json!({"cid":"commit-000", "height":1,"fieldName":"_C"})),
                        Some("missing_parent") => commit["heads"][0]["cid"] = json!("unavailable"),
                        Some("parent_height") => commit["heads"][0]["height"] = json!(1),
                        _ => {}
                    }
                }
            }
        }
        Ok(response)
    }
}

pub(crate) struct NativeReader<'txn, 'node> {
    txn: &'txn ConfigApplyTxn<'node>,
    full: bool,
    pub(crate) cids: Mutex<Vec<String>>,
    pub(crate) facts: Mutex<Vec<ReuseFacts>>,
}

impl<'txn, 'node> NativeReader<'txn, 'node> {
    pub(crate) fn new(txn: &'txn ConfigApplyTxn<'node>, full: bool) -> Self {
        Self {
            txn,
            full,
            cids: Mutex::new(Vec::new()),
            facts: Mutex::new(Vec::new()),
        }
    }
}

#[async_trait::async_trait]
impl ConfigRead for NativeReader<'_, '_> {
    async fn execute_read(
        &self,
        query: &str,
    ) -> Result<Value, gents_store::config_client::ConfigClientError> {
        let mut response = self.txn.execute(query).await?;
        if let Some((_, rest)) = query.split_once("cid: [") {
            let raw = rest.split_once(']').unwrap().0;
            let cids: Vec<String> = serde_json::from_str(&format!("[{raw}]"))?;
            self.cids.lock().unwrap().extend(cids);
        }
        if let Some(commits) = response
            .pointer_mut("/data/_commits")
            .and_then(Value::as_array_mut)
        {
            for commit in commits {
                let decoded: GoalCompositeCommit = serde_json::from_value(commit.clone())?;
                self.facts.lock().unwrap().push(decoded.reuse_facts());
                if self.full {
                    commit.as_object_mut().unwrap().remove("links");
                }
            }
        }
        Ok(response)
    }
}
