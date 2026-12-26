//! Cross-session ancestry behind Lean `startedByJob`. Fuel is the caller's
//! `request_hop`: hop 0 reads nothing, and each level reads at most twice.

use std::collections::BTreeSet;

use anyhow::{Context, Result};
use gents_protocol::job::JobPin;
use serde_json::Value;

use gents_store::config_client::ConfigAccess;

#[cfg(test)]
nuclei::task_local! {
    static ANCESTRY_QUERIES: std::sync::Arc<std::sync::atomic::AtomicUsize>;
}

pub async fn started_by_job(
    access: &ConfigAccess,
    node_did: &str,
    session_id: &str,
    request_hop: u32,
) -> Result<bool> {
    let mut frontier = vec![session_id.to_owned()];
    let mut seen = BTreeSet::new();
    let mut fuel = request_hop;
    while fuel > 0 {
        fuel -= 1;
        let sessions: Vec<String> = frontier
            .drain(..)
            .filter(|session| seen.insert(session.clone()))
            .collect();
        if sessions.is_empty() {
            break;
        }
        let calls = cross_session_calls(access, node_did, &sessions).await?;
        if calls.is_empty() {
            break;
        }
        let document = {
            use gents_protocol::document_query::{
                fields::agent_tool_call as fields, Filter, Query, Selection,
            };
            Query::select(Selection::new().field(fields::JOB_PIN).filed_session())
                .filter(Filter::any_of(
                    fields::DOC_ID,
                    calls.iter().map(String::as_str),
                ))
                .render()
        };
        let mut parents = Vec::new();
        let mut started = false;
        for row in read(access, &document, "AgentToolCall").await? {
            if let Some(pin) = row.get("job_pin").filter(|value| !value.is_null()) {
                serde_json::from_value::<JobPin>(pin.clone()).context("decoding job_pin")?;
                started = true;
            } else {
                let session = row
                    .pointer("/filed_under/session_id")
                    .and_then(Value::as_str)
                    .context("AgentToolCall ancestry row is filed under no session")?;
                parents.push(session.to_owned());
            }
        }
        if started {
            return Ok(true);
        }
        parents.sort();
        parents.dedup();
        frontier = parents;
    }
    Ok(false)
}

async fn read(
    access: &ConfigAccess,
    document: &gents_protocol::document_query::Rendered,
    collection: &str,
) -> Result<Vec<Value>> {
    #[cfg(test)]
    let _ = ANCESTRY_QUERIES.try_with(|queries| {
        queries.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    });
    let response = access.read(document).await?;
    response
        .pointer(&format!("/data/{collection}"))
        .and_then(Value::as_array)
        .cloned()
        .with_context(|| format!("{collection} ancestry query omitted rows"))
}

async fn cross_session_calls(
    access: &ConfigAccess,
    node_did: &str,
    sessions: &[String],
) -> Result<Vec<String>> {
    let document = {
        use gents_protocol::document_query::{
            fields::agent_request as fields, filed_under_sessions, Filter, Query, Selection,
        };
        Query::select(Selection::new().field(fields::CAUSED_BY_PARENT_TOOL_CALL_DOC_ID))
            .filter(filed_under_sessions(
                node_did,
                sessions.iter().map(String::as_str),
            ))
            .filter(Filter::not_null(fields::CAUSED_BY_PARENT_REQUEST_DOC_ID))
            .filter(Filter::not_null(fields::CAUSED_BY_PARENT_TOOL_CALL_DOC_ID))
            .render()
    };
    let mut calls = Vec::new();
    for row in read(access, &document, "AgentRequest").await? {
        if let Some(call) = row
            .get("caused_by_parent_tool_call_doc_id")
            .and_then(Value::as_str)
        {
            calls.push(call.to_owned());
        }
    }
    calls.sort();
    calls.dedup();
    Ok(calls)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    use defra_node::Node as EmbeddedNode;
    use serde_json::{json, Value};

    use super::{started_by_job, ANCESTRY_QUERIES};
    use crate::call::lifecycle::admission_fixture::write_fixture_job_pin;
    use gents_store::config_client::ConfigAccess;

    async fn open() -> gents_store::test_support::TestStore {
        gents_store::test_support::TestStore::start(
            "plugin-job-ancestry",
            gents_session::test_support::no_lifecycle_plugins(),
        )
        .await
    }

    async fn session(node: &std::sync::Arc<EmbeddedNode>, session_id: &str) -> String {
        let rendered = {
            use gents_protocol::document_query::{
                fields::agent_session as fields, Filter, Query, Selection,
            };
            Query::select(Selection::doc_id())
                .filter(Filter::eq(fields::SESSION_ID, session_id))
                .render()
        };
        let found = ConfigAccess::local(node.clone())
            .read(&rendered)
            .await
            .unwrap();
        match found["data"]["AgentSession"][0]["_docID"].as_str() {
            Some(doc) => doc.to_owned(),
            None => gents_store::test_support::bare_session(node, "owner", session_id).await,
        }
    }

    async fn insert(node: &std::sync::Arc<EmbeddedNode>, collection: &str, value: Value) -> String {
        let session = session(node, value["session_id"].as_str().unwrap()).await;
        insert_filed(node, collection, value, &session).await
    }

    async fn insert_filed(
        node: &std::sync::Arc<EmbeddedNode>,
        collection: &str,
        value: Value,
        session: &str,
    ) -> String {
        ConfigAccess::transact_local_write(node, None, "test.plugin_job_ancestry", |txn| {
            let variables = gents_store::test_support::filed_under(&value, session);
            Box::pin(async move {
                let query = format!(
                    "mutation($input: {collection}MutationInputArg!) {{create_{collection}(input:$input){{_docID}}}}"
                );
                let response = txn
                    .execute_with_variables(&query, &variables)
                    .await?;
                Ok::<_, anyhow::Error>(gents_protocol::graphql::extract_mutation_doc_id(&response, collection)?)
            })
        })
        .await
        .unwrap()
    }

    async fn request(
        node: &std::sync::Arc<EmbeddedNode>,
        request_id: &str,
        session_id: &str,
        parent_request: Option<&str>,
        parent_call: Option<&str>,
    ) -> String {
        let mut value = json!({
            "request_id": request_id,
            "purpose": "normal",
            "node_did": "owner",
            "requester_did": null,
            "session_id": session_id,
            "agent_did": "configured",
            "lifecycle_state": "processing",
        });
        if let Some(parent) = parent_request {
            value["caused_by_parent_request_id"] = json!("parent");
            value["caused_by_parent_request_doc_id"] = json!(parent);
        }
        if let Some(call) = parent_call {
            value["caused_by_parent_tool_call_id"] = json!("call");
            value["caused_by_parent_tool_call_doc_id"] = json!(call);
        }
        insert(node, "AgentRequest", value).await
    }

    async fn tool(
        node: &Arc<EmbeddedNode>,
        tool_call_id: &str,
        session_id: &str,
        request_doc_id: &str,
        job: bool,
    ) -> String {
        let doc = insert(
            node,
            "AgentToolCall",
            json!({
                "request_id": session_id,
                "request_doc_id": request_doc_id,
                "node_did": "owner",
                "requester_did": null,
                "session_id": session_id,
                "tool_call_id": tool_call_id,
                "tool_name": gents_protocol::tool_names::AGENT_TOOL_NAME,
                "lifecycle_state": "running",
                "await_mode": "background",
            }),
        )
        .await;
        if job {
            write_fixture_job_pin(node, &doc).await.unwrap();
        }
        doc
    }

    async fn counted(
        access: &ConfigAccess,
        session_id: &str,
        hop: u32,
    ) -> (anyhow::Result<bool>, usize) {
        let queries = Arc::new(AtomicUsize::new(0));
        let output = ANCESTRY_QUERIES
            .scope(
                queries.clone(),
                started_by_job(access, "owner", session_id, hop),
            )
            .await;
        (output, queries.load(Ordering::Relaxed))
    }

    struct Chain {
        _db: gents_store::test_support::TestStore,
        node: Arc<EmbeddedNode>,
        child: String,
        grand: String,
        plain_child: String,
        plain_root: String,
    }

    async fn chain() -> Chain {
        let db = open().await;
        let node = db.node.clone();
        let root = request(&node, "root", "root", None, None).await;
        let job = tool(&node, "job", "root", &root, true).await;
        let child = "child\"session".to_owned();
        request(&node, "child", &child, Some(&root), Some(&job)).await;
        request(&node, "child-cont", &child, Some(&root), None).await;
        let mid = request(&node, "mid", "mid", Some(&root), Some(&job)).await;
        let bridge = tool(&node, "bridge", "mid", &mid, false).await;
        let grand = "grand\"session".to_owned();
        let grand_doc = request(&node, "grand", &grand, Some(&mid), Some(&bridge)).await;
        for index in 0..6 {
            request(&node, &format!("c{index}"), &grand, Some(&grand_doc), None).await;
        }
        let plain_root = "plain\"session".to_owned();
        let plain = request(&node, "plain", &plain_root, None, None).await;
        let call = tool(&node, "plain-call", &plain_root, &plain, false).await;
        let plain_child = "plain-child".to_owned();
        request(
            &node,
            "plain-child",
            &plain_child,
            Some(&plain),
            Some(&call),
        )
        .await;
        Chain {
            _db: db,
            node,
            child,
            grand,
            plain_child,
            plain_root,
        }
    }

    #[nuclei::test]
    async fn direct_job_child_session_is_started_by_job() {
        let chain = chain().await;
        let access = ConfigAccess::local(chain.node.clone());
        assert!(started_by_job(&access, "owner", &chain.child, 1)
            .await
            .unwrap());
        chain.node.shutdown().await.expect("shut down test node");
    }

    #[nuclei::test]
    async fn agent_new_grandchild_of_a_job_is_started_by_job() {
        let chain = chain().await;
        let access = ConfigAccess::local(chain.node.clone());
        assert!(started_by_job(&access, "owner", &chain.grand, 2)
            .await
            .unwrap());
        chain.node.shutdown().await.expect("shut down test node");
    }

    #[nuclei::test]
    async fn unrelated_session_chain_is_not_started_by_job() {
        let chain = chain().await;
        let access = ConfigAccess::local(chain.node.clone());
        assert!(!started_by_job(&access, "owner", &chain.plain_child, 2)
            .await
            .unwrap());
        assert!(!started_by_job(&access, "owner", &chain.plain_root, 1)
            .await
            .unwrap());
        chain.node.shutdown().await.expect("shut down test node");
    }

    #[nuclei::test]
    async fn a_request_filed_under_another_session_is_no_ancestor_of_the_session_it_names() {
        let chain = chain().await;
        let elsewhere = session(&chain.node, "elsewhere").await;
        let root = request(&chain.node, "job-root", "elsewhere", None, None).await;
        let job = tool(&chain.node, "elsewhere-job", "elsewhere", &root, true).await;
        insert_filed(
            &chain.node,
            "AgentRequest",
            json!({
                "request_id": "misfiled", "purpose": "normal", "node_did": "owner",
                "session_id": chain.plain_child, "agent_did": "configured",
                "lifecycle_state": "processing",
                "caused_by_parent_request_id": "job-root",
                "caused_by_parent_request_doc_id": root,
                "caused_by_parent_tool_call_id": "elsewhere-job",
                "caused_by_parent_tool_call_doc_id": job,
            }),
            &elsewhere,
        )
        .await;
        let access = ConfigAccess::local(chain.node.clone());
        assert!(!started_by_job(&access, "owner", &chain.plain_child, 2)
            .await
            .unwrap());
        chain.node.shutdown().await.expect("shut down test node");
    }

    #[nuclei::test]
    async fn ancestry_walk_issues_at_most_two_queries_per_hop_level() {
        let chain = chain().await;
        let access = ConfigAccess::local(chain.node.clone());
        let (hit, hit_queries) = counted(&access, &chain.grand, 2).await;
        assert!(hit.unwrap());
        assert!(hit_queries <= 2 * (2 + 1), "{hit_queries}");
        let (shallow, shallow_queries) = counted(&access, &chain.grand, 1).await;
        assert!(!shallow.unwrap());
        assert!(shallow_queries <= 2 * (1 + 1), "{shallow_queries}");
        let (miss, miss_queries) = counted(&access, &chain.plain_child, 3).await;
        assert!(!miss.unwrap());
        assert!(miss_queries <= 2 * (3 + 1), "{miss_queries}");
        chain.node.shutdown().await.expect("shut down test node");
    }
}
