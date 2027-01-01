use crate::schema::catalog::{baseline, ensure, Catalog, OrdinaryIndex, ORDINARY_INDEXES};
use defra_node::Node as EmbeddedNode;
use gents_protocol::schemas::{AGENT_REQUEST, AGENT_REQUEST_NAME};
use serde_json::Value;

use super::common::fresh_node;

fn created_request_doc_id(data: &Value) -> String {
    let value = data
        .get("created")
        .expect("aliased create_AgentRequest response");
    let row = value
        .as_array()
        .and_then(|rows| rows.first())
        .unwrap_or(value);
    row["_docID"]
        .as_str()
        .expect("created physical document ID")
        .to_owned()
}

fn scan_metric(value: &Value, name: &str) -> Option<u64> {
    match value {
        Value::Object(fields) => fields
            .get(name)
            .and_then(Value::as_u64)
            .or_else(|| fields.values().find_map(|value| scan_metric(value, name))),
        Value::Array(values) => values.iter().find_map(|value| scan_metric(value, name)),
        _ => None,
    }
}

async fn assert_indexed_query(node: &EmbeddedNode, query: &str, index: &str, max_fetches: u64) {
    let plan = node
        .execute(&query.replacen("query", "query @explain", 1))
        .await;
    assert!(!plan.has_errors(), "query plan: {:?}", plan.errors);
    let plan_data = plan.data.unwrap();
    assert!(
        plan_data.to_string().contains(index),
        "query should use {index}: {plan_data}"
    );
    let executed = node
        .execute(&query.replacen("query", "query @explain(type: execute)", 1))
        .await;
    assert!(
        !executed.has_errors(),
        "executed plan: {:?}",
        executed.errors
    );
    let plan = executed.data.unwrap();
    assert!(
        plan.to_string().contains(index),
        "executed query should use {index}: {plan}"
    );
    for metric in ["docFetches", "indexFetches"] {
        let count = scan_metric(&plan, metric).expect("executed scan metric");
        assert!(
            count <= max_fetches,
            "bounded read exceeded {max_fetches}: {metric}={count}: {plan}"
        );
    }
}

fn catalog_with_request_index<'a>(indexes: &'a [OrdinaryIndex<'static>]) -> Catalog<'a> {
    let request = baseline(gents_protocol::schemas::HomePolicyIds::node_store())
        .iter()
        .find(|entry| entry.name == AGENT_REQUEST_NAME)
        .expect("AgentRequest baseline");
    Catalog {
        baseline: std::slice::from_ref(request),
        ordinary_indexes: indexes,
    }
}

async fn create_request(node: &EmbeddedNode, id: &str, session: &str, content: &str) -> String {
    let id = gents_protocol::graphql::escape_graphql_string(id);
    let session = gents_protocol::graphql::escape_graphql_string(session);
    let content = gents_protocol::graphql::escape_graphql_string(content);
    let created = node
        .execute(
            &crate::test_support::filed_rows(
                node,
                &format!(
                    r#"mutation {{ created: create_AgentRequest(input: {{
                request_id: "{id}"
                node_did: "did:key:node-a"
                requester_did: "did:key:requester"
                session_id: "{session}"
                lifecycle_state: "pending"
                content: "{content}"
            }}) {{ _docID }} }}"#
                ),
            )
            .await,
        )
        .await;
    assert!(
        !created.has_errors(),
        "create request: {:?}",
        created.errors
    );
    created_request_doc_id(&created.data.expect("create response data"))
}

async fn create_trigger_request(node: &EmbeddedNode, id: &str, created_at: &str) -> String {
    let id = gents_protocol::graphql::escape_graphql_string(id);
    let created_at = gents_protocol::graphql::escape_graphql_string(created_at);
    let created = node
        .execute(
            &crate::test_support::filed_rows(
                node,
                &format!(
                    r#"mutation {{ created: create_AgentRequest(input: {{
                request_id: "{id}"
                node_did: "did:key:node-a"
                session_id: "task-session"
                caused_by_trigger_id: "trigger-a"
                purpose: "normal"
                created_at: "{created_at}"
                lifecycle_state: "completed"
            }}) {{ _docID }} }}"#
                ),
            )
            .await,
        )
        .await;
    assert!(
        !created.has_errors(),
        "create trigger request: {:?}",
        created.errors
    );
    created_request_doc_id(&created.data.expect("create response data"))
}

async fn create_retry_request(node: &EmbeddedNode, id: &str, retry_parent: &str) -> String {
    let id = gents_protocol::graphql::escape_graphql_string(id);
    let retry_parent = gents_protocol::graphql::escape_graphql_string(retry_parent);
    let created = node
        .execute(
            &crate::test_support::filed_rows(
                node,
                &format!(
                    r#"mutation {{ created: create_AgentRequest(input: {{
                request_id: "{id}"
                node_did: "did:key:node-a"
                requester_did: "did:key:requester"
                session_id: "session-a"
                retry_parent_request: "{retry_parent}"
                lifecycle_state: "pending"
            }}) {{ _docID }} }}"#
                ),
            )
            .await,
        )
        .await;
    assert!(
        !created.has_errors(),
        "create retry request: {:?}",
        created.errors
    );
    created_request_doc_id(&created.data.expect("create response data"))
}

async fn request_rows(node: &EmbeddedNode) -> Value {
    let response = node
        .execute("query { AgentRequest { _docID request_id node_did session_id lifecycle_state } }")
        .await;
    assert!(
        !response.has_errors(),
        "read requests: {:?}",
        response.errors
    );
    let mut rows = response.data.unwrap()["AgentRequest"]
        .as_array()
        .expect("AgentRequest array")
        .clone();
    rows.sort_by(|left, right| left["_docID"].as_str().cmp(&right["_docID"].as_str()));
    Value::Array(rows)
}

fn request_index(collection: &defra_node::CollectionVersion) -> Value {
    let index = collection
        .indexes
        .iter()
        .find(|index| index.name == "AgentRequest_node_did_session_id")
        .expect("reconciled AgentRequest index");
    serde_json::json!({
        "name": index.name,
        "fields": index.fields.iter().map(|field| (&field.name, field.descending)).collect::<Vec<_>>(),
    })
}

fn trigger_history_index(collection: &defra_node::CollectionVersion) -> Value {
    let index = collection
        .indexes
        .iter()
        .find(|index| index.name == "AgentRequest_node_trigger_created_request")
        .expect("reconciled AgentRequest trigger history index");
    serde_json::json!({
        "name": index.name,
        "fields": index.fields.iter().map(|field| (&field.name, field.descending)).collect::<Vec<_>>(),
    })
}

fn index_inventory(collection: &defra_node::CollectionVersion) -> Vec<Value> {
    let mut indexes = collection
        .indexes
        .iter()
        .map(|index| {
            serde_json::json!({
                "name": index.name,
                "fields": index.fields.iter().map(|field| (&field.name, field.descending)).collect::<Vec<_>>(),
            })
        })
        .collect::<Vec<_>>();
    indexes.sort_by(|left, right| left["name"].as_str().cmp(&right["name"].as_str()));
    indexes
}

#[nuclei::test]
async fn existing_and_fresh_stores_reconcile_the_same_index_without_changing_documents() {
    let indexes = ORDINARY_INDEXES
        .iter()
        .copied()
        .filter(|index| index.collection == AGENT_REQUEST_NAME)
        .collect::<Vec<_>>();
    let catalog = catalog_with_request_index(&indexes);
    let existing = fresh_node().await;
    crate::test_support::register_with_related(&existing, AGENT_REQUEST)
        .await
        .expect("register pre-index AgentRequest schema");
    let first_doc = create_request(existing.as_ref(), "request-twin", "session-a", "first").await;
    let second_doc = create_request(existing.as_ref(), "request-twin", "session-a", "second").await;
    let before_collection = existing
        .get_collection(AGENT_REQUEST_NAME)
        .expect("load pre-index collection")
        .expect("AgentRequest collection exists");
    assert!(!before_collection
        .indexes
        .iter()
        .any(|index| index.name == "AgentRequest_node_did_session_id"));
    let before_rows = request_rows(existing.as_ref()).await;

    ensure(existing.as_ref(), &catalog)
        .await
        .expect("reconcile existing index");
    let after_first_reconciliation = existing
        .get_collection(AGENT_REQUEST_NAME)
        .expect("load reconciled collection")
        .expect("AgentRequest collection exists");
    let first_definition = request_index(&after_first_reconciliation);
    for previous in &before_collection.indexes {
        assert!(
            after_first_reconciliation
                .indexes
                .iter()
                .any(|current| current.clone().normalized() == previous.clone().normalized()),
            "existing index changed during reconciliation: {previous:?}"
        );
    }

    ensure(existing.as_ref(), &catalog)
        .await
        .expect("repeat reconciliation");
    let after_repeat = existing
        .get_collection(AGENT_REQUEST_NAME)
        .expect("load collection after repeat")
        .expect("AgentRequest collection exists");
    assert_eq!(request_index(&after_repeat), first_definition);
    assert_eq!(before_collection.version_id, after_repeat.version_id);
    assert_eq!(before_collection.collection_id, after_repeat.collection_id);
    assert_eq!(request_rows(existing.as_ref()).await, before_rows);
    let mut expected_docs = [first_doc.as_str(), second_doc.as_str()];
    expected_docs.sort_unstable();
    assert_eq!(
        before_rows
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["_docID"].as_str().unwrap())
            .collect::<Vec<_>>(),
        expected_docs
    );

    let mut history_docs = Vec::new();
    for index in 0..64 {
        history_docs.push(
            create_trigger_request(
                existing.as_ref(),
                &format!("historic-{index:03}"),
                "2025-01-01T00:00:00Z",
            )
            .await,
        );
    }
    let older_task = create_trigger_request(
        existing.as_ref(),
        "task-request-older",
        "2026-01-01T00:00:00Z",
    )
    .await;
    let newer_task = create_trigger_request(
        existing.as_ref(),
        "task-request-newer",
        "2026-01-02T00:00:00Z",
    )
    .await;
    for index in 0..16 {
        let created = existing
            .execute(
                &crate::test_support::filed_rows(
                    &existing,
                    &format!(
                        r#"mutation {{
            create_AgentRequest(input: {{ request_id: "legacy-{index}",
                node_did: "did:key:node-a", session_id: "task-session",
                caused_by_trigger_id: "trigger-a", purpose: null,
                created_at: "2030-01-01T00:00:00Z", lifecycle_state: "completed"
            }}) {{ _docID }}
        }}"#
                    ),
                )
                .await,
            )
            .await;
        assert!(
            !created.has_errors(),
            "legacy fixture: {:?}",
            created.errors
        );
    }
    let trigger_query = r#"query {
        AgentRequest(
            filter: { node_did: { _eq: "did:key:node-a" }, caused_by_trigger_id: { _eq: "trigger-a" }, purpose: { _eq: "normal" } },
            order: [{ node_did: ASC }, { caused_by_trigger_id: ASC }, { purpose: ASC }, { created_at: DESC }, { request_id: DESC }, { session_id: ASC }], limit: 8
        ) { _docID request_id }
    }"#;
    let trigger_rows = existing.execute(trigger_query).await;
    assert!(
        !trigger_rows.has_errors(),
        "trigger read: {:?}",
        trigger_rows.errors
    );
    let trigger_data = trigger_rows.data.unwrap();
    let trigger_rows = trigger_data["AgentRequest"]
        .as_array()
        .expect("trigger request rows");
    assert_eq!(trigger_rows.len(), 8);
    assert_eq!(trigger_rows[0]["_docID"], newer_task);
    assert_eq!(trigger_rows[1]["_docID"], older_task);
    for (row, expected) in trigger_rows[2..].iter().zip(history_docs.iter().rev()) {
        assert_eq!(row["_docID"], *expected);
    }
    assert_indexed_query(
        existing.as_ref(),
        trigger_query,
        "AgentRequest_node_trigger_created_request",
        9,
    )
    .await;

    let retry_doc = create_retry_request(existing.as_ref(), "retry-child", "request-twin").await;
    let predecessor_query = r#"query {
        AgentRequest(filter: {
            request_id: { _eq: "request-twin" }, node_did: { _eq: "did:key:node-a" },
            session_id: { _eq: "session-a" }, requester_did: { _eq: "did:key:requester" }
        }) { _docID }
    }"#;
    let predecessor_rows = existing.execute(predecessor_query).await;
    assert!(
        !predecessor_rows.has_errors(),
        "predecessor read: {:?}",
        predecessor_rows.errors
    );
    assert_eq!(
        predecessor_rows.data.unwrap()["AgentRequest"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_indexed_query(
        existing.as_ref(),
        predecessor_query,
        "AgentRequest_request_node_session_requester",
        2,
    )
    .await;

    let retry_query = r#"query {
        AgentRequest(filter: {
            retry_parent_request: { _eq: "request-twin" }, node_did: { _eq: "did:key:node-a" },
            session_id: { _eq: "session-a" }, requester_did: { _eq: "did:key:requester" }
        }) { _docID }
    }"#;
    let retry_rows = existing.execute(retry_query).await;
    assert!(
        !retry_rows.has_errors(),
        "retry read: {:?}",
        retry_rows.errors
    );
    assert_eq!(
        retry_rows.data.unwrap()["AgentRequest"],
        serde_json::json!([{"_docID": retry_doc}])
    );
    assert_indexed_query(
        existing.as_ref(),
        retry_query,
        "AgentRequest_retry_parent_node_session_requester",
        1,
    )
    .await;

    let excluded_doc = gents_protocol::graphql::escape_graphql_string(&first_doc);
    let filtered_query = format!(
        r#"query {{ AgentRequest(filter: {{ node_did: {{ _eq: "did:key:node-a" }}, session_id: {{ _eq: "session-a" }}, _docID: {{ _neq: "{excluded_doc}" }} }}) {{ _docID }} }}"#
    );
    let filtered = existing.execute(&filtered_query).await;
    assert!(
        !filtered.has_errors(),
        "filtered read: {:?}",
        filtered.errors
    );
    let mut filtered_docs = filtered.data.unwrap()["AgentRequest"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["_docID"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    filtered_docs.sort();
    let mut expected = vec![second_doc, retry_doc];
    expected.sort();
    assert_eq!(
        filtered_docs, expected,
        "exclude only the specified physical document"
    );
    assert_indexed_query(
        existing.as_ref(),
        &filtered_query,
        "AgentRequest_node_did_session_id",
        3,
    )
    .await;

    let fresh = fresh_node().await;
    crate::test_support::register_with_related(&fresh, gents_protocol::schemas::AGENT_SESSION)
        .await
        .expect("register what AgentRequest relates to");
    ensure(fresh.as_ref(), &catalog)
        .await
        .expect("fresh baseline and index");
    let fresh_collection = fresh
        .get_collection(AGENT_REQUEST_NAME)
        .expect("load fresh collection")
        .expect("AgentRequest collection exists");
    assert_eq!(after_repeat.version_id, fresh_collection.version_id);
    assert_eq!(after_repeat.collection_id, fresh_collection.collection_id);
    assert_eq!(request_index(&fresh_collection), first_definition);
    assert_eq!(
        trigger_history_index(&fresh_collection),
        trigger_history_index(&after_repeat)
    );
    assert_eq!(
        index_inventory(&fresh_collection),
        index_inventory(&after_repeat),
        "fresh and upgraded collections have the same complete index inventory"
    );

    existing.shutdown().await.expect("shut down test node");
    fresh.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn ordinary_indexes_backfill_and_bound_scans_on_existing_collections() {
    use gents_protocol::schemas::{
        HomePolicyIds, AGENT_MESSAGE, AGENT_MESSAGE_NAME, AGENT_OUTPUT_SEGMENT,
        AGENT_OUTPUT_SEGMENT_NAME, AGENT_TOOL_CALL, AGENT_TOOL_CALL_NAME, INFERENCE_CALL,
        INFERENCE_CALL_NAME, RENDERED_REQUEST, RENDERED_REQUEST_NAME,
    };

    let node = fresh_node().await;
    let ids = HomePolicyIds::node_store();
    let baseline_entries = baseline(ids);
    let catalog_for = |collection: &str, index_name: &str| {
        let entry = baseline_entries
            .iter()
            .find(|c| c.name == collection)
            .unwrap();
        let index = ORDINARY_INDEXES
            .iter()
            .find(|i| i.name == index_name)
            .unwrap();
        Catalog {
            baseline: std::slice::from_ref(entry),
            ordinary_indexes: std::slice::from_ref(index),
        }
    };

    crate::test_support::register_with_related(&node, AGENT_OUTPUT_SEGMENT)
        .await
        .unwrap();
    let before_output = node
        .get_collection(AGENT_OUTPUT_SEGMENT_NAME)
        .unwrap()
        .unwrap();
    let mut output_inputs = (0..32)
        .map(|turn| serde_json::json!({
            "request_doc_id": "request-a", "node_did": "n", "session_id": "s",
            "source": {"kind": "provider_turn", "scope": "inference.1", "turn_index": turn, "attempt": 0},
            "source_key": format!("provider_turn:inference.1:{turn}:0"),
            "payload": format!("turn-{turn}"),
        }))
        .collect::<Vec<_>>();
    for (request, payload) in [
        ("request-a", "conflict-1"),
        ("request-a", "conflict-2"),
        ("request-b", "foreign"),
    ] {
        output_inputs.push(serde_json::json!({
            "request_doc_id": request, "node_did": "n", "session_id": "s",
            "source": {"kind": "provider_turn", "scope": "inference.1", "turn_index": 17, "attempt": 0},
            "source_key": "provider_turn:inference.1:17:0",
            "payload": payload,
        }));
    }
    let output_input =
        gents_protocol::graphql::graphql_input_literal(&Value::Array(output_inputs)).unwrap();
    let created = node
        .execute(
            &crate::test_support::filed_rows(
                &node,
                &format!(
                    "mutation {{ create_AgentOutputSegment(input: {output_input}) {{ _docID }} }}"
                ),
            )
            .await,
        )
        .await;
    assert!(!created.has_errors(), "{:?}", created.errors);
    let output_index = ORDINARY_INDEXES
        .iter()
        .find(|index| index.collection == AGENT_OUTPUT_SEGMENT_NAME)
        .unwrap();
    let output_catalog = catalog_for(AGENT_OUTPUT_SEGMENT_NAME, output_index.name);
    for _ in 0..2 {
        ensure(node.as_ref(), &output_catalog).await.unwrap();
        let after = node
            .get_collection(AGENT_OUTPUT_SEGMENT_NAME)
            .unwrap()
            .unwrap();
        assert_eq!(before_output.version_id, after.version_id);
        assert_eq!(before_output.collection_id, after.collection_id);
        let query = r#"query { AgentOutputSegment(filter: {
            request_doc_id: {_eq: "request-a"}, source_key: {_eq: "provider_turn:inference.1:17:0"}
        }) { payload } }"#;
        let rows = node.execute(query).await;
        assert!(!rows.has_errors(), "{:?}", rows.errors);
        let mut payloads = rows.data.unwrap()["AgentOutputSegment"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["payload"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>();
        payloads.sort();
        assert_eq!(payloads, ["conflict-1", "conflict-2", "turn-17"]);
        assert_indexed_query(node.as_ref(), query, output_index.name, 3).await;
    }

    crate::test_support::register_with_related(&node, AGENT_TOOL_CALL)
        .await
        .unwrap();
    let before_tool = node.get_collection(AGENT_TOOL_CALL_NAME).unwrap().unwrap();
    let historical = (0..160)
        .map(|i| {
            serde_json::json!({
                "tool_call_key": format!("old-{i}"), "session_id": "s-bg", "node_did": "n-bg", "await_mode": "background",
                "lifecycle_state": "completed", "status": "completed"
            })
        })
        .collect::<Vec<_>>();
    let input = gents_protocol::graphql::graphql_input_literal(&Value::Array(historical)).unwrap();
    let created = node
        .execute(
            &crate::test_support::filed_rows(
                &node,
                &format!("mutation {{ create_AgentToolCall(input:{input}) {{_docID}} }}"),
            )
            .await,
        )
        .await;
    assert!(!created.has_errors(), "{:?}", created.errors);
    let bg_catalog = catalog_for(AGENT_TOOL_CALL_NAME, "AgentToolCall_node_await_status");
    ensure(node.as_ref(), &bg_catalog).await.unwrap();
    let bg_query = r#"query { AgentToolCall(filter:{node_did:{_eq:"n-bg"},await_mode:{_eq:"background"},lifecycle_state:{_in:["completed","failed","timedOut","cancelled"]},status:{_like:"completionPending%",_ge:"completionPending",_lt:"completionPendinh"}}){tool_call_key} }"#;
    assert_indexed_query(
        node.as_ref(),
        bg_query,
        "AgentToolCall_node_await_status",
        0,
    )
    .await;
    let cases = serde_json::json!([
        {"tool_call_key":"pending","session_id":"s-bg","node_did":"n-bg","await_mode":"background","lifecycle_state":"completed","status":"completionPending:success"},
        {"tool_call_key":"bare-prefix","session_id":"s-bg","node_did":"n-bg","await_mode":"background","lifecycle_state":"failed","status":"completionPending"},
        {"tool_call_key":"unicode","session_id":"s-bg","node_did":"n-bg","await_mode":"background","lifecycle_state":"cancelled","status":"completionPending:é"},
        {"tool_call_key":"running","session_id":"s-bg","node_did":"n-bg","await_mode":"background","lifecycle_state":"running","status":"completionPending:success"},
        {"tool_call_key":"foreground","session_id":"s-bg","node_did":"n-bg","await_mode":"foreground","lifecycle_state":"completed","status":"completionPending:success"},
        {"tool_call_key":"foreign","session_id":"s-bg","node_did":"other","await_mode":"background","lifecycle_state":"completed","status":"completionPending:success"},
        {"tool_call_key":"past-prefix","session_id":"s-bg","node_did":"n-bg","await_mode":"background","lifecycle_state":"completed","status":"completionPendinh"}
    ]);
    let input = gents_protocol::graphql::graphql_input_literal(&cases).unwrap();
    let created = node
        .execute(
            &crate::test_support::filed_rows(
                &node,
                &format!("mutation {{ create_AgentToolCall(input:{input}) {{_docID}} }}"),
            )
            .await,
        )
        .await;
    assert!(!created.has_errors(), "{:?}", created.errors);
    let legacy = bg_query.replace(",_ge:\"completionPending\",_lt:\"completionPendinh\"", "");
    let mut observed = Vec::new();
    for q in [bg_query, &legacy] {
        let result = node.execute(q).await;
        assert!(!result.has_errors(), "{:?}", result.errors);
        let mut keys = result.data.unwrap()["AgentToolCall"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["tool_call_key"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>();
        keys.sort();
        observed.push(keys);
    }
    assert_eq!(observed[0], ["bare-prefix", "pending", "unicode"]);
    assert_eq!(observed[0], observed[1]);
    assert_indexed_query(
        node.as_ref(),
        bg_query,
        "AgentToolCall_node_await_status",
        4,
    )
    .await;
    assert_eq!(
        before_tool.version_id,
        node.get_collection(AGENT_TOOL_CALL_NAME)
            .unwrap()
            .unwrap()
            .version_id
    );

    let transcript_rows = (0..160)
        .map(|i| {
            serde_json::json!({
                "tool_call_key": format!("tool-{i:03}"),
                "session_id": if i < 80 { "s" } else { "other-session" },
                "node_did": "n-transcript",
                "requester_did": "r",
                "message_sequence": i / 2,
            })
        })
        .chain((0..40).map(|i| {
            serde_json::json!({
                "tool_call_key": format!("local-{i:03}"), "session_id": "s",
                "node_did": "n-transcript", "requester_did": null, "message_sequence": i / 2,
            })
        }))
        .chain([
            serde_json::json!({"tool_call_key":"foreign-node", "session_id":"s", "node_did":"other", "requester_did":"r", "message_sequence":100}),
            serde_json::json!({"tool_call_key":"foreign-requester", "session_id":"s", "node_did":"n-transcript", "requester_did":"other", "message_sequence":100}),
        ])
        .collect::<Vec<_>>();
    let input =
        gents_protocol::graphql::graphql_input_literal(&Value::Array(transcript_rows)).unwrap();
    let created = node
        .execute(
            &crate::test_support::filed_rows(
                &node,
                &format!("mutation {{ create_AgentToolCall(input:{input}) {{_docID}} }}"),
            )
            .await,
        )
        .await;
    assert!(!created.has_errors(), "{:?}", created.errors);
    let transcript_query = r#"query { AgentToolCall(filter:{session_id:{_eq:"s"},node_did:{_eq:"n-transcript"},requester_did:{_eq:"r"}},order:[{message_sequence:DESC},{tool_call_key:DESC}],limit:10){_docID message_sequence tool_call_key} }"#;
    let original_transcript = node.execute(transcript_query).await;
    assert!(
        !original_transcript.has_errors(),
        "{:?}",
        original_transcript.errors
    );
    let transcript_catalog =
        catalog_for(AGENT_TOOL_CALL_NAME, "AgentToolCall_session_sequence_key");
    for _ in 0..2 {
        ensure(node.as_ref(), &transcript_catalog).await.unwrap();
        let result = node.execute(transcript_query).await;
        assert!(!result.has_errors(), "{:?}", result.errors);
        assert_eq!(original_transcript.data, result.data);
        let keys = result.data.as_ref().unwrap()["AgentToolCall"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["tool_call_key"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            keys,
            (70..80)
                .rev()
                .map(|i| format!("tool-{i:03}"))
                .collect::<Vec<_>>()
        );
        assert_indexed_query(
            node.as_ref(),
            transcript_query,
            "AgentToolCall_session_sequence_key",
            12,
        )
        .await;
        assert_eq!(
            before_tool.version_id,
            node.get_collection(AGENT_TOOL_CALL_NAME)
                .unwrap()
                .unwrap()
                .version_id
        );
    }

    // An upgrade appends the sequence index *after* the equally selective
    // background-job index, even when a fresh catalog lists it first.
    const SCOPED: &str = "AgentToolCall_node_session_requester_sequence_key";
    let tool_indexes = ORDINARY_INDEXES
        .iter()
        .filter(|index| index.collection == AGENT_TOOL_CALL_NAME)
        .copied()
        .collect::<Vec<_>>();
    let existing = tool_indexes
        .iter()
        .filter(|index| index.name != SCOPED)
        .copied()
        .collect::<Vec<_>>();
    for indexes in [&existing, &tool_indexes] {
        ensure(
            node.as_ref(),
            &Catalog {
                baseline: transcript_catalog.baseline,
                ordinary_indexes: indexes,
            },
        )
        .await
        .unwrap();
    }
    let upgraded = node.execute(transcript_query).await;
    assert!(!upgraded.has_errors(), "{:?}", upgraded.errors);
    assert_eq!(original_transcript.data, upgraded.data);
    // The current pin has no order tie-breaker for an unbounded tip. Each
    // range (including the compact tip's deferred sequence) distinguishes
    // the timeline index from the job index even on an upgraded store.
    for (query, keys) in [
        (
            r#"query { AgentToolCall(filter:{session_id:{_eq:"s"},node_did:{_eq:"n-transcript"},requester_did:{_eq:"r"},message_sequence:{_gt:34}},order:[{message_sequence:DESC},{tool_call_key:DESC}],limit:10){_docID message_sequence tool_call_key} }"#,
            (70..80)
                .rev()
                .map(|i| format!("tool-{i:03}"))
                .collect::<Vec<_>>(),
        ),
        (
            r#"query { AgentToolCall(filter:{session_id:{_eq:"s"},node_did:{_eq:"n-transcript"},requester_did:{_eq:"r"},message_sequence:{_lt:35}},order:[{message_sequence:DESC},{tool_call_key:DESC}],limit:10){_docID message_sequence tool_call_key} }"#,
            (60..70).rev().map(|i| format!("tool-{i:03}")).collect(),
        ),
        (
            r#"query { AgentToolCall(filter:{session_id:{_eq:"s"},node_did:{_eq:"n-transcript"},requester_did:{_eq:"r"},message_sequence:{_gt:5}},order:[{message_sequence:ASC},{tool_call_key:ASC}],limit:10){_docID message_sequence tool_call_key} }"#,
            (12..22).map(|i| format!("tool-{i:03}")).collect(),
        ),
        (
            r#"query { AgentToolCall(filter:{session_id:{_eq:"s"},node_did:{_eq:"n-transcript"},requester_did:{_eq:null},message_sequence:{_gt:14}},order:[{message_sequence:DESC},{tool_call_key:DESC}],limit:10){_docID message_sequence tool_call_key} }"#,
            (30..40).rev().map(|i| format!("local-{i:03}")).collect(),
        ),
    ] {
        let result = node.execute(query).await;
        assert!(!result.has_errors(), "{:?}", result.errors);
        let data = result.data.unwrap();
        let actual = data["AgentToolCall"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["tool_call_key"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(actual, keys);
        assert_indexed_query_without_order_node(node.as_ref(), query, SCOPED, 12).await;
    }
    assert_eq!(
        before_tool.version_id,
        node.get_collection(AGENT_TOOL_CALL_NAME)
            .unwrap()
            .unwrap()
            .version_id
    );

    crate::test_support::register_with_related(&node, AGENT_MESSAGE)
        .await
        .unwrap();
    let before_msg = node.get_collection(AGENT_MESSAGE_NAME).unwrap().unwrap();
    let msg_input = Value::Array(
        (0..160)
            .map(|i| {
                serde_json::json!({"message_key": format!("message-{i}"), "node_did": "n", "session_id": "s", "sequence": i})
            })
            .collect(),
    );
    let msg_input = gents_protocol::graphql::graphql_input_literal(&msg_input).unwrap();
    let created = node
        .execute(
            &crate::test_support::filed_rows(
                &node,
                &format!("mutation {{create_AgentMessage(input:{msg_input}){{_docID}}}}"),
            )
            .await,
        )
        .await;
    assert!(!created.has_errors(), "{:?}", created.errors);
    let msg_query = r#"query {AgentMessage(filter:{session_id:{_eq:"s"}},order:[{sequence:DESC},{_docID:ASC}],limit:30){_docID sequence}}"#;
    let original_msg = node.execute(msg_query).await;
    assert!(!original_msg.has_errors(), "{:?}", original_msg.errors);
    let msg_catalog = catalog_for(AGENT_MESSAGE_NAME, "AgentMessage_session_sequence");
    ensure(node.as_ref(), &msg_catalog).await.unwrap();
    let msg_result = node.execute(msg_query).await;
    assert!(!msg_result.has_errors(), "{:?}", msg_result.errors);
    assert_eq!(original_msg.data, msg_result.data);
    assert_indexed_query(
        node.as_ref(),
        msg_query,
        "AgentMessage_session_sequence",
        31,
    )
    .await;
    assert_eq!(
        before_msg.version_id,
        node.get_collection(AGENT_MESSAGE_NAME)
            .unwrap()
            .unwrap()
            .version_id
    );

    crate::test_support::register_with_related(&node, INFERENCE_CALL)
        .await
        .unwrap();
    let call = |id: String, state: &str, ended_at: &str| {
        serde_json::json!({
            "call_id": id, "node_did": "n", "session_id": "s", "call_kind": "inference", "call_state": state, "ended_at": ended_at
        })
    };
    let mut calls = (0..160)
        .map(|i| {
            call(
                format!("old-{i}"),
                "completed",
                "2026-01-01T00:00:00.000001+00:00",
            )
        })
        .collect::<Vec<_>>();
    calls.extend([
        call(
            "recent".into(),
            "completed",
            "2026-10-22T21:20:00.193356+00:00",
        ),
        call(
            "recent-failed".into(),
            "failed",
            "2026-10-22T21:21:00+00:00",
        ),
        call("running".into(), "running", "2026-10-22T21:21:00+00:00"),
    ]);
    let calls_input = gents_protocol::graphql::graphql_input_literal(&Value::Array(calls)).unwrap();
    let created = node
        .execute(
            &crate::test_support::filed_rows(
                &node,
                &format!("mutation {{ create_InferenceCall(input:{calls_input}) {{_docID}} }}"),
            )
            .await,
        )
        .await;
    assert!(!created.has_errors(), "{:?}", created.errors);
    let call_catalog = catalog_for(INFERENCE_CALL_NAME, "InferenceCall_kind_ended_at");
    ensure(node.as_ref(), &call_catalog).await.unwrap();
    let call_query = r#"query { InferenceCall(
        filter: { call_kind: { _eq: "inference" }, call_state: { _in: ["completed", "failed", "cancelled"] }, ended_at: { _ge: "2026-10-22T21:15:00" } },
        order: [{ ended_at: DESC }, { call_id: DESC }], limit: 500
    ) { call_id } }"#;
    let rows = node.execute(call_query).await;
    assert!(!rows.has_errors(), "{:?}", rows.errors);
    let ids_out = rows.data.unwrap()["InferenceCall"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["call_id"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(ids_out, ["recent-failed", "recent"]);
    assert_indexed_query(node.as_ref(), call_query, "InferenceCall_kind_ended_at", 4).await;

    crate::test_support::register_with_related(&node, RENDERED_REQUEST)
        .await
        .unwrap();
    let before_rendered = node.get_collection(RENDERED_REQUEST_NAME).unwrap().unwrap();
    let rendered_rows = (0..100)
        .map(|turn| {
            serde_json::json!({
                "capture_key": format!("capture-{turn}"), "request_doc_id": "physical-request",
                "node_did": "node", "session_id": "session", "turn_index": turn,
                "attempt": 0, "capture_scope": "inference.1", "capture_version": 1,
                "source": "openai_chat_completions", "request_json": "{}", "provenance_json": "{}",
            })
        })
        .collect::<Vec<_>>();
    let rendered_input =
        gents_protocol::graphql::graphql_input_literal(&Value::Array(rendered_rows)).unwrap();
    let created = node
        .execute(
            &crate::test_support::filed_rows(
                &node,
                &format!(
                    "mutation {{ create_RenderedRequest(input:{rendered_input}) {{_docID}} }}"
                ),
            )
            .await,
        )
        .await;
    assert!(!created.has_errors(), "{:?}", created.errors);
    let rendered_catalog = catalog_for(
        RENDERED_REQUEST_NAME,
        "RenderedRequest_request_node_session_turn_attempt",
    );
    let rendered_query = r#"query { RenderedRequest(filter:{request_doc_id:{_eq:"physical-request"},node_did:{_eq:"node"},session_id:{_eq:"session"},turn_index:{_eq:73},attempt:{_eq:0},capture_scope:{_like:"inference.%"}},limit:2){capture_version source request_json provenance_json} }"#;
    for _ in 0..2 {
        ensure(node.as_ref(), &rendered_catalog).await.unwrap();
        assert_indexed_query(
            node.as_ref(),
            rendered_query,
            "RenderedRequest_request_node_session_turn_attempt",
            2,
        )
        .await;
        assert_eq!(
            before_rendered.version_id,
            node.get_collection(RENDERED_REQUEST_NAME)
                .unwrap()
                .unwrap()
                .version_id
        );
        let response = node.execute(rendered_query).await;
        assert_eq!(
            response.data.unwrap()["RenderedRequest"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }

    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn output_segment_tail_close_and_retry_queries_use_bounded_composite_indexes() {
    use gents_protocol::schemas::{AGENT_OUTPUT_SEGMENT, AGENT_OUTPUT_SEGMENT_NAME};

    let node = fresh_node().await;
    let ids = gents_protocol::schemas::HomePolicyIds::node_store();
    crate::test_support::register_with_related(&node, AGENT_OUTPUT_SEGMENT)
        .await
        .unwrap();

    let source_key = "tool_call:tool-a";
    let mut inputs = (0..64)
        .map(|ordinal| {
            serde_json::json!({
                "request_doc_id": "request-a", "node_did": "n", "session_id": "s",
                "source": {"kind": "tool_call", "tool_call_doc_id": "tool-a"},
                "source_key": source_key,
                "ordinal": ordinal,
                "is_close": false,
                "stream_bytes_after": [(ordinal + 1) * 16],
                "payload": format!("chunk-{ordinal:03}"),
                "created_at": format!("2026-10-01T00:00:{ordinal:02}Z"),
            })
        })
        .collect::<Vec<_>>();
    // Add another source in the same request to ensure source_key isolation.
    for ordinal in 0..16 {
        inputs.push(serde_json::json!({
            "request_doc_id": "request-a", "node_did": "n", "session_id": "s",
            "source": {"kind": "tool_call", "tool_call_doc_id": "tool-b"},
            "source_key": "tool_call:tool-b",
            "ordinal": ordinal,
            "is_close": false,
            "stream_bytes_after": [(ordinal + 1) * 16],
            "payload": format!("other-{ordinal:03}"),
            "created_at": format!("2026-10-01T01:00:{ordinal:02}Z"),
        }));
    }
    let batch = gents_protocol::graphql::graphql_input_literal(&Value::Array(inputs)).unwrap();
    let created = node
        .execute(
            &crate::test_support::filed_rows(
                &node,
                &format!("mutation {{ create_AgentOutputSegment(input: {batch}) {{ _docID }} }}"),
            )
            .await,
        )
        .await;
    assert!(!created.has_errors(), "{:?}", created.errors);

    let entry = baseline(ids)
        .iter()
        .find(|entry| entry.name == AGENT_OUTPUT_SEGMENT_NAME)
        .expect("AgentOutputSegment baseline");
    let indexes = ORDINARY_INDEXES
        .iter()
        .copied()
        .filter(|index| index.collection == AGENT_OUTPUT_SEGMENT_NAME)
        .collect::<Vec<_>>();
    let catalog = Catalog {
        baseline: std::slice::from_ref(entry),
        ordinary_indexes: &indexes,
    };
    ensure(node.as_ref(), &catalog).await.unwrap();

    // 1. Bounded descending tail read uses (request_doc_id ASC, source_key ASC, ordinal DESC)
    let tail_query = r#"query {
        AgentOutputSegment(
            filter: { request_doc_id: { _eq: "request-a" }, source_key: { _eq: "tool_call:tool-a" } },
            order: { ordinal: DESC },
            limit: 3
        ) { ordinal }
    }"#;
    let tail_rows = node.execute(tail_query).await;
    assert!(!tail_rows.has_errors(), "{:?}", tail_rows.errors);
    let ordinals = tail_rows.data.unwrap()["AgentOutputSegment"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["ordinal"].as_i64().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(ordinals, vec![63, 62, 61]);
    assert_indexed_query(
        node.as_ref(),
        tail_query,
        "AgentOutputSegment_request_source_key_ordinal",
        3,
    )
    .await;

    // 2. Closure check uses (request_doc_id ASC, is_close ASC, source_key ASC) with 0 fetches when open
    let close_query = r#"query {
        AgentOutputSegment(
            filter: { request_doc_id: { _eq: "request-a" }, is_close: { _eq: true }, source_key: { _eq: "tool_call:tool-a" } },
            limit: 2
        ) { _docID }
    }"#;
    let open_close = node.execute(close_query).await;
    assert!(!open_close.has_errors(), "{:?}", open_close.errors);
    assert!(open_close.data.unwrap()["AgentOutputSegment"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_indexed_query(
        node.as_ref(),
        close_query,
        "AgentOutputSegment_request_close_source_key",
        1,
    )
    .await;

    // 3. Retry-identity check uses (request_doc_id ASC, created_at ASC, source_key ASC)
    let retry_query = r#"query {
        AgentOutputSegment(
            filter: { request_doc_id: { _eq: "request-a" }, created_at: { _eq: "2026-10-01T00:00:42Z" }, source_key: { _eq: "tool_call:tool-a" } },
            limit: 2
        ) { ordinal }
    }"#;
    let retry_rows = node.execute(retry_query).await;
    assert!(!retry_rows.has_errors(), "{:?}", retry_rows.errors);
    let retry_ordinals = retry_rows.data.unwrap()["AgentOutputSegment"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["ordinal"].as_i64().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(retry_ordinals, vec![42]);
    assert_indexed_query(
        node.as_ref(),
        retry_query,
        "AgentOutputSegment_request_created_source_key",
        1,
    )
    .await;

    // 4. After writing a terminal-only closure (ordinal: null, is_close: true),
    // closure lookup finds it in <= 1 fetch and tail DESC still returns highest integer ordinals first.
    let close_created = node
        .execute(
            &crate::test_support::filed_rows(
                &node,
                r#"mutation { create_AgentOutputSegment(input: {
                request_doc_id: "request-a", node_did: "n", session_id: "s",
                source: {kind: "tool_call", tool_call_doc_id: "tool-a"},
                source_key: "tool_call:tool-a",
                is_close: true,
                created_at: "2026-10-01T00:01:00Z"
            }) { _docID } }"#,
            )
            .await,
        )
        .await;
    assert!(!close_created.has_errors(), "{:?}", close_created.errors);
    let closed_rows = node.execute(close_query).await;
    assert!(!closed_rows.has_errors(), "{:?}", closed_rows.errors);
    assert_eq!(
        closed_rows.data.unwrap()["AgentOutputSegment"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_indexed_query(
        node.as_ref(),
        close_query,
        "AgentOutputSegment_request_close_source_key",
        1,
    )
    .await;
    let tail_after_close = node.execute(tail_query).await;
    assert!(
        !tail_after_close.has_errors(),
        "{:?}",
        tail_after_close.errors
    );
    let ordinals_after_close = tail_after_close.data.unwrap()["AgentOutputSegment"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["ordinal"].as_i64().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(ordinals_after_close, vec![63, 62, 61]);

    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn cluster3_tool_control_claim_job_pin_and_background_status_indexes_are_selected() {
    let node = fresh_node().await;
    crate::schema::catalog::ensure_runtime(node.as_ref())
        .await
        .unwrap();

    let session = crate::test_support::bare_session(&node, "node-a", "sess-a").await;
    let claim_rows = (0..120)
        .map(|i| {
            serde_json::json!({
                "intent_doc_id": format!("intent-{i}"),
                "intent_json": "{}",
                "agent_did": "agent-a",
                "_filed_underID": session,
                "receipt_json": if i == 0 { serde_json::Value::Null } else { serde_json::json!("{}") },
                "settled": i != 0,
            })
        })
        .collect::<Vec<_>>();
    let input = gents_protocol::graphql::graphql_input_literal(&Value::Array(claim_rows)).unwrap();
    let created = node
        .execute(
            &crate::test_support::filed_rows(
                &node,
                &format!("mutation {{ create_AgentToolControlClaim(input:{input}) {{_docID}} }}"),
            )
            .await,
        )
        .await;
    assert!(!created.has_errors(), "{:?}", created.errors);
    assert_indexed_query(
        node.as_ref(),
        r#"query { AgentToolControlClaim(filter: { agent_did: { _eq: "agent-a" }, settled: { _eq: false } }) { _docID } }"#,
        "AgentToolControlClaim_agent_did_settled",
        1,
    )
    .await;

    let tool_rows = (0..120)
        .map(|i| {
            serde_json::json!({
                "tool_call_key": format!("call-{i}"),
                "node_did": if i % 3 == 0 { "node-b" } else { "node-a" },
                "session_id": if i < 60 { "sess-a" } else { "sess-b" },
                "requester_did": "req-a",
                "await_mode": if i % 2 == 0 { "background" } else { "foreground" },
                "lifecycle_state": if i % 4 == 0 { "running" } else { "completed" },
                "started_at": format!("2026-10-01T00:{:02}:{:02}Z", i / 60, i % 60),
                "has_job_pin": i == 5 || i == 65 || i == 66,
            })
        })
        .collect::<Vec<_>>();
    let input = gents_protocol::graphql::graphql_input_literal(&Value::Array(tool_rows)).unwrap();
    let created = node
        .execute(
            &crate::test_support::filed_rows(
                &node,
                &format!("mutation {{ create_AgentToolCall(input:{input}) {{_docID}} }}"),
            )
            .await,
        )
        .await;
    assert!(!created.has_errors(), "{:?}", created.errors);

    assert_indexed_query(
        node.as_ref(),
        r#"query { AgentToolCall(filter: { has_job_pin: { _eq: true }, node_did: { _eq: "node-a" }, session_id: { _eq: "sess-a" } }, order: [{ started_at: DESC }, { _docID: DESC }], limit: 5) { _docID } }"#,
        "AgentToolCall_has_job_pin_node_session_started",
        1,
    )
    .await;
    assert_indexed_query(
        node.as_ref(),
        r#"query { AgentToolCall(filter: { has_job_pin: { _eq: true }, session_id: { _eq: "sess-a" } }, order: [{ started_at: DESC }, { _docID: DESC }], limit: 5) { _docID } }"#,
        "AgentToolCall_has_job_pin_session_started",
        1,
    )
    .await;
    assert_indexed_query(
        node.as_ref(),
        r#"query { AgentToolCall(filter: { has_job_pin: { _eq: true }, node_did: { _eq: "node-a" }, started_at: { _lte: "2026-10-01T00:05:00Z" } }, order: [{ started_at: DESC }, { _docID: DESC }], limit: 5) { _docID } }"#,
        "AgentToolCall_has_job_pin_node_started",
        2,
    )
    .await;
    assert_indexed_query(
        node.as_ref(),
        r#"query { AgentToolCall(filter: { has_job_pin: { _eq: true }, started_at: { _lte: "2026-10-01T00:05:00Z" } }, order: [{ started_at: DESC }, { _docID: DESC }], limit: 5) { _docID } }"#,
        "AgentToolCall_has_job_pin_started",
        3,
    )
    .await;
    assert_indexed_query(
        node.as_ref(),
        r#"query { AgentToolCall(filter: { has_job_pin: { _eq: true }, session_id: { _eq: "sess-a" }, lifecycle_state: { _in: ["pending", "running"] }, started_at: { _lte: "2026-10-01T00:05:00Z" } }, order: [{ started_at: DESC }, { _docID: DESC }], limit: 5) { _docID } }"#,
        "AgentToolCall_has_job_pin_session_started",
        1,
    )
    .await;
    assert_indexed_query(
        node.as_ref(),
        r#"query { AgentToolCall(filter: { node_did: { _eq: "node-a" }, session_id: { _eq: "sess-a" }, requester_did: { _eq: "req-a" }, await_mode: { _eq: "background" }, lifecycle_state: { _eq: "running" } }) { _docID } }"#,
        "AgentToolCall_node_session_requester_await_state",
        15,
    )
    .await;

    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn cluster_one_composite_indexes_bound_hot_path_queries() {
    use gents_protocol::schemas::{
        HomePolicyIds, AGENT_MESSAGE, AGENT_MESSAGE_NAME, AGENT_SESSION, AGENT_SESSION_NAME,
        INFERENCE_CALL, INFERENCE_CALL_NAME,
    };

    let node = fresh_node().await;
    let ids = HomePolicyIds::node_store();
    let baseline_entries = baseline(ids);
    let indexes_for = |collection: &str| {
        ORDINARY_INDEXES
            .iter()
            .copied()
            .filter(|i| i.collection == collection)
            .collect::<Vec<_>>()
    };

    for (collection, schema) in [
        (AGENT_REQUEST_NAME, AGENT_REQUEST),
        (AGENT_MESSAGE_NAME, AGENT_MESSAGE),
        (AGENT_SESSION_NAME, AGENT_SESSION),
        (INFERENCE_CALL_NAME, INFERENCE_CALL),
    ] {
        crate::test_support::register_with_related(&node, schema)
            .await
            .unwrap();
        let entry = baseline_entries
            .iter()
            .find(|c| c.name == collection)
            .unwrap();
        let indexes = indexes_for(collection);
        let full = Catalog {
            baseline: std::slice::from_ref(entry),
            ordinary_indexes: &indexes,
        };
        ensure(node.as_ref(), &full).await.unwrap();
    }

    let mut request_inputs = Vec::new();
    for i in 0..64 {
        request_inputs.push(serde_json::json!({
            "request_id": format!("done-{i:03}"),
            "node_did": "did:key:node-a",
            "requester_did": "did:key:r",
            "admission_signer_did": "did:key:r",
            "admission_kind": "client",
            "relationships_pending": false,
            "caused_by_parent_tool_call_doc_id": "tc-old",
            "caused_by_trigger_id": "trigger-a",
            "purpose": "normal",
            "session_id": "session-a",
            "lifecycle_state": "completed",
        }));
    }
    for i in 0..32 {
        request_inputs.push(serde_json::json!({
            "request_id": format!("other-session-{i:03}"),
            "node_did": "did:key:node-a",
            "requester_did": "did:key:r",
            "admission_signer_did": "did:key:r",
            "admission_kind": "client",
            "relationships_pending": false,
            "caused_by_trigger_id": "trigger-b",
            "purpose": "normal",
            "session_id": "session-b",
            "lifecycle_state": "pending",
        }));
    }
    for i in 0..2 {
        request_inputs.push(serde_json::json!({
            "request_id": format!("active-{i}"),
            "node_did": "did:key:node-a",
            "requester_did": "did:key:r",
            "admission_signer_did": "did:key:r",
            "admission_kind": "client",
            "relationships_pending": true,
            "caused_by_parent_tool_call_doc_id": "tc-1",
            "caused_by_trigger_id": "trigger-a",
            "purpose": "normal",
            "session_id": "session-a",
            "lifecycle_state": "pending",
        }));
    }
    let req_batch =
        gents_protocol::graphql::graphql_input_literal(&Value::Array(request_inputs)).unwrap();
    let created = node
        .execute(
            &crate::test_support::filed_rows(
                &node,
                &format!("mutation {{ create_AgentRequest(input: {req_batch}) {{ _docID }} }}"),
            )
            .await,
        )
        .await;
    assert!(!created.has_errors(), "{:?}", created.errors);

    assert_indexed_query(
        node.as_ref(),
        r#"query { AgentRequest(filter: { node_did: { _eq: "did:key:node-a" }, requester_did: { _eq: "did:key:r" }, admission_signer_did: { _eq: "did:key:r" }, admission_kind: { _eq: "client" }, relationships_pending: { _eq: true }, caused_by_parent_tool_call_doc_id: { _ne: null } }, order: [{ _docID: ASC }], limit: 65) { _docID } }"#,
        "AgentRequest_node_did_relationships_pending",
        3,
    )
    .await;

    assert_indexed_query(
        node.as_ref(),
        r#"query { AgentRequest(filter: { node_did: { _eq: "did:key:node-a" }, purpose: { _eq: "normal" }, lifecycle_state: { _in: ["pending", "claimed", "processing", "waiting_for_backend", "resuming_backend"] }, session_id: { _eq: "session-a" } }, order: [{ _docID: ASC }], limit: 65) { _docID } }"#,
        "AgentRequest_node_lifecycle_session",
        3,
    )
    .await;

    assert_indexed_query(
        node.as_ref(),
        r#"query { AgentRequest(filter: { node_did: { _eq: "did:key:node-a" }, caused_by_trigger_id: { _eq: "trigger-a" }, purpose: { _eq: "normal" }, lifecycle_state: { _in: ["pending", "claimed", "processing", "waiting_for_backend", "resuming_backend"] } }, order: [{ _docID: ASC }], limit: 65) { _docID } }"#,
        "AgentRequest_node_trigger_lifecycle",
        3,
    )
    .await;

    let mut msg_inputs = (0..64)
        .map(|i| {
            serde_json::json!({
                "node_did": "n",
                "session_id": "s",
                "sequence": i,
                "request_doc_id": "req-1",
                "message_key": format!("msg-{i:03}"),
            })
        })
        .collect::<Vec<_>>();
    msg_inputs.extend([
        serde_json::json!({
            "node_did": "n",
            "session_id": "s",
            "sequence": 64,
            "request_doc_id": "req-1",
            "message_key": "background-completion-notification:a",
        }),
        serde_json::json!({
            "node_did": "n",
            "session_id": "s",
            "sequence": 65,
            "request_doc_id": "req-1",
            "message_key": "background-completion-notification:b",
        }),
    ]);
    let msg_batch =
        gents_protocol::graphql::graphql_input_literal(&Value::Array(msg_inputs)).unwrap();
    let created = node
        .execute(
            &crate::test_support::filed_rows(
                &node,
                &format!("mutation {{ create_AgentMessage(input: {msg_batch}) {{ _docID }} }}"),
            )
            .await,
        )
        .await;
    assert!(!created.has_errors(), "{:?}", created.errors);

    assert_indexed_query(
        node.as_ref(),
        r#"query { AgentMessage(filter: { node_did: { _eq: "n" }, session_id: { _eq: "s" }, request_doc_id: { _ne: null }, message_key: { _ge: "background-completion-notification:", _lt: "background-completion-notification;" } }, order: [{ _docID: ASC }], limit: 65) { message_key } }"#,
        "AgentMessage_node_session_message_key",
        3,
    )
    .await;

    let session_inputs = (0..64)
        .map(|i| {
            serde_json::json!({
                "node_did": "n",
                "agent_did": "n",
                "session_id": format!("sess-{i:03}"),
                "created_at": format!("2026-10-01T00:00:{i:02}Z"),
            })
        })
        .collect::<Vec<_>>();
    let session_batch =
        gents_protocol::graphql::graphql_input_literal(&Value::Array(session_inputs)).unwrap();
    let created = node
        .execute(
            &crate::test_support::filed_rows(
                &node,
                &format!("mutation {{ create_AgentSession(input: {session_batch}) {{ _docID }} }}"),
            )
            .await,
        )
        .await;
    assert!(!created.has_errors(), "{:?}", created.errors);

    assert_indexed_query(
        node.as_ref(),
        r#"query { AgentSession(filter: { node_did: { _eq: "n" }, created_at: { _ne: null } }, order: [{ created_at: DESC }, { session_id: DESC }], limit: 5) { session_id } }"#,
        "AgentSession_node_created_session",
        6,
    )
    .await;

    let mut call_inputs = (0..64)
        .map(|i| {
            serde_json::json!({
                "call_id": format!("call-a-{i:03}"),
                "node_did": "n", "session_id": "s",
                "backend_id": "backend-a",
                "model_name": "model-a",
                "call_state": "completed",
                "queued_at": format!("2026-10-01T00:{:02}:00Z", i),
            })
        })
        .collect::<Vec<_>>();
    call_inputs.extend((0..64).map(|i| {
        serde_json::json!({
            "call_id": format!("call-b-{i:03}"),
            "node_did": "n", "session_id": "s",
            "backend_id": "backend-b",
            "model_name": "model-b",
            "call_state": "completed",
            "queued_at": format!("2026-10-02T00:{:02}:00Z", i),
        })
    }));
    call_inputs.push(serde_json::json!({
        "call_id": "call-limited",
        "node_did": "n", "session_id": "s",
        "backend_id": "backend-a",
        "model_name": "model-a",
        "call_state": "failed",
        "provider_limit": "usage_limited",
        "queued_at": "2026-10-03T00:00:00Z",
    }));
    let call_batch =
        gents_protocol::graphql::graphql_input_literal(&Value::Array(call_inputs)).unwrap();
    let created = node
        .execute(
            &crate::test_support::filed_rows(
                &node,
                &format!("mutation {{ create_InferenceCall(input: {call_batch}) {{ _docID }} }}"),
            )
            .await,
        )
        .await;
    assert!(!created.has_errors(), "{:?}", created.errors);

    assert_indexed_query(
        node.as_ref(),
        r#"query { InferenceCall(filter: { node_did: { _eq: "n" }, backend_id: { _eq: "backend-a" }, model_name: { _eq: "model-a" }, queued_at: { _ne: null }, call_state: { _eq: "completed" } }, order: [{ queued_at: DESC }, { call_id: DESC }], limit: 1) { call_id } }"#,
        "InferenceCall_node_backend_model_state_queued_call",
        2,
    )
    .await;

    assert_indexed_query(
        node.as_ref(),
        r#"query { InferenceCall(filter: { node_did: { _eq: "n" }, backend_id: { _eq: "backend-a" }, model_name: { _eq: "model-a" }, queued_at: { _ne: null }, call_state: { _eq: "failed" }, provider_limit: { _eq: "usage_limited" } }, order: [{ queued_at: DESC }, { call_id: DESC }], limit: 1) { call_id } }"#,
        "InferenceCall_node_backend_model_state_queued_call",
        2,
    )
    .await;

    assert_indexed_query(
        node.as_ref(),
        r#"query { InferenceCall(filter: { node_did: { _eq: "n" }, backend_id: { _eq: "backend-a" } }, order: [{ queued_at: DESC }, { call_id: DESC }], limit: 5) { call_id } }"#,
        "InferenceCall_node_backend_queued_call",
        6,
    )
    .await;

    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn cluster_two_composite_indexes_bound_fetches() {
    use gents_protocol::schemas::{
        AGENT_REQUEST_NAME, CALLBACK_INVOCATION_NAME, CALLBACK_RESULT_NAME, GOAL_NAME,
        TRIGGER_FIRE_NAME,
    };

    let node = fresh_node().await;
    crate::schema::ensure_runtime_schemas(node.as_ref())
        .await
        .unwrap();

    let created = node
        .execute(
            r#"mutation { create_Agent(input: {node_did: "did:test:owner", agent_did: "did:test:agent", creation_nonce: "indexed", inference_profile_id: "fixture"}) { _docID } }"#,
        )
        .await;
    assert!(!created.has_errors(), "{:?}", created.errors);
    let agent = created.data.unwrap()["create_Agent"][0]["_docID"].clone();

    let mut goal_inputs = Vec::new();
    let mut request_inputs = Vec::new();
    let mut fire_inputs = Vec::new();
    let mut invocation_inputs = Vec::new();
    let mut result_inputs = Vec::new();
    for i in 0..32 {
        let ts = format!("2026-10-01T00:00:{i:02}Z");
        let is_target = i < 2;
        goal_inputs.push(serde_json::json!({
            "goal_id": format!("goal-{i:02}"),
            "session_id": format!("sess-{i:02}"),
            "node_did": "did:test:agent",
            "objective": "work",
            "status": if is_target { "active" } else { "complete" },
            "created_at": ts,
        }));
        request_inputs.push(serde_json::json!({
            "request_id": format!("req-{i:02}"),
            "session_id": "sess-target",
            "node_did": "did:test:agent",
            "agent_did": "did:test:agent",
            "execution_origin": "scheduled",
            "lifecycle_state": "completed",
            "created_at": ts,
        }));
        fire_inputs.push(serde_json::json!({
            "fire_key": format!("fk-{i:02}"),
            "owner_did": "did:test:owner",
            "trigger_id": "trig-1",
            "source_collection": "Schedule",
            "source_doc_id": format!("occ-{i:02}"),
            "task_id": "task-1",
            "session_id": "sess-1",
            "request_id": format!("req-fire-{i:02}"),
            "goal_assignment_applied": false,
            "emit_outcome": is_target,
            "queued_serial": false,
            "created_at": ts,
        }));
        invocation_inputs.push(serde_json::json!({
            "_agentID": agent,
            "invocation_id": format!("inv-{i:02}"),
            "owner_node_did": "did:test:owner",
            "agent_did": "did:test:agent",
            "callback_id": "cb-1",
            "input": {},
            "origin": {
                "kind": "event",
                "binding_id": "bind-1",
                "source_collection": "Watched",
                "source_doc_id": format!("src-{i:02}"),
                "source_version": "created",
            },
            "idempotency_key": format!("dk-{i:02}"),
            "lifecycle_state": if is_target { "pending" } else { "succeeded" },
            "attempts": 0,
            "created_at": ts,
        }));
        result_inputs.push(serde_json::json!({
            "_agentID": agent,
            "result_id": format!("res-{i:02}"),
            "invocation_id": format!("inv-{i:02}"),
            "owner_node_did": "did:test:owner",
            "agent_did": "did:test:agent",
            "created_at": ts,
        }));
    }
    for (collection, rows) in [
        (GOAL_NAME, goal_inputs),
        (AGENT_REQUEST_NAME, request_inputs),
        (TRIGGER_FIRE_NAME, fire_inputs),
        (CALLBACK_INVOCATION_NAME, invocation_inputs),
        (CALLBACK_RESULT_NAME, result_inputs),
    ] {
        let batch = gents_protocol::graphql::graphql_input_literal(&Value::Array(rows)).unwrap();
        let created = node
            .execute(
                &crate::test_support::filed_rows(
                    &node,
                    &format!("mutation {{ create_{collection}(input: {batch}) {{ _docID }} }}"),
                )
                .await,
            )
            .await;
        assert!(!created.has_errors(), "{collection}: {:?}", created.errors);
    }

    assert_indexed_query(
        &node,
        r#"query { Goal(filter: { node_did: { _eq: "did:test:agent" }, status: { _eq: "active" } }) { goal_id } }"#,
        "Goal_node_status_created_goal",
        4,
    )
    .await;
    assert_indexed_query(
        &node,
        r#"query { AgentRequest(filter: { node_did: { _eq: "did:test:agent" }, session_id: { _eq: "sess-target" } }, order: [{ created_at: DESC }, { request_id: DESC }], limit: 3) { request_id } }"#,
        "AgentRequest_node_session_created_request",
        4,
    )
    .await;
    assert_indexed_query(
        &node,
        r#"query { TriggerFire(filter: { owner_did: { _eq: "did:test:owner" }, emit_outcome: { _eq: true } }) { request_id } }"#,
        "TriggerFire_owner_emit_created",
        4,
    )
    .await;
    assert_indexed_query(
        &node,
        r#"query { CallbackInvocation(filter: { owner_node_did: { _eq: "did:test:owner" }, agent_did: { _eq: "did:test:agent" }, lifecycle_state: { _eq: "pending" } }) { invocation_id } }"#,
        "CallbackInvocation_owner_agent_state_created",
        4,
    )
    .await;
    assert_indexed_query(
        &node,
        r#"query { CallbackResult(filter: { owner_node_did: { _eq: "did:test:owner" }, agent_did: { _eq: "did:test:agent" }, created_at: { _lt: "2026-10-01T00:00:02Z" } }) { result_id } }"#,
        "CallbackResult_owner_agent_created",
        4,
    )
    .await;

    node.shutdown().await.expect("shut down test node");
}

async fn assert_indexed_query_without_order_node(
    node: &EmbeddedNode,
    query: &str,
    index: &str,
    max_fetches: u64,
) {
    let executed = node
        .execute(&query.replacen("query", "query @explain(type: execute)", 1))
        .await;
    assert!(
        !executed.has_errors(),
        "executed plan: {:?}",
        executed.errors
    );
    let plan = executed.data.unwrap();
    let plan_text = plan.to_string();
    assert!(
        plan_text.contains(index),
        "executed query should use {index}: {plan_text}"
    );
    assert!(
        !plan_text.contains("orderNode"),
        "executed query should not use orderNode: {plan_text}"
    );
    for metric in ["docFetches", "indexFetches"] {
        let count = scan_metric(&plan, metric).expect("executed scan metric");
        assert!(
            count <= max_fetches,
            "bounded read exceeded {max_fetches}: {metric}={count}: {plan}"
        );
    }
}

#[nuclei::test]
async fn prometheus_liveness_and_windowed_inference_queries_use_composite_indexes() {
    use gents_protocol::schemas::{
        HomePolicyIds, AGENT_TOOL_CALL, AGENT_TOOL_CALL_NAME, INFERENCE_CALL, INFERENCE_CALL_NAME,
    };

    let node = fresh_node().await;
    let ids = HomePolicyIds::node_store();
    let baseline_entries = baseline(ids);
    let catalog_for = |collection: &str, index_names: &[&str]| {
        let entry = baseline_entries
            .iter()
            .find(|c| c.name == collection)
            .unwrap();
        let indexes = ORDINARY_INDEXES
            .iter()
            .copied()
            .filter(|i| i.collection == collection && index_names.contains(&i.name))
            .collect::<Vec<_>>();
        assert_eq!(indexes.len(), index_names.len());
        (
            Catalog {
                baseline: std::slice::from_ref(entry),
                ordinary_indexes: &[],
            },
            indexes,
            entry,
        )
    };

    crate::test_support::register_with_related(&node, AGENT_TOOL_CALL)
        .await
        .unwrap();
    let before_tool = node.get_collection(AGENT_TOOL_CALL_NAME).unwrap().unwrap();
    let mut tool_inputs = (0..64)
        .map(|i| {
            serde_json::json!({
                "tool_call_key": format!("other-req-{i:03}"),
                "request_doc_id": "req-other", "session_id": "s",
                "node_did": "did:key:node-a",
                "started_at": format!("2026-10-22T20:{:02}:00Z", i % 60),
                "completed_at": format!("2026-10-22T20:{:02}:30Z", i % 60),
            })
        })
        .collect::<Vec<_>>();
    tool_inputs.extend([
        serde_json::json!({
            "tool_call_key": "target-a",
            "request_doc_id": "req-target", "session_id": "s",
            "node_did": "did:key:node-a",
            "started_at": "2026-10-22T21:00:00Z",
            "completed_at": "2026-10-22T21:00:10Z",
        }),
        serde_json::json!({
            "tool_call_key": "target-b",
            "request_doc_id": "req-target", "session_id": "s",
            "node_did": "did:key:node-a",
            "started_at": "2026-10-22T21:00:00Z",
            "completed_at": null,
        }),
        serde_json::json!({
            "tool_call_key": "target-c",
            "request_doc_id": "req-target", "session_id": "s",
            "node_did": "did:key:node-a",
            "started_at": null,
            "completed_at": "2026-10-22T21:00:20Z",
        }),
        serde_json::json!({
            "tool_call_key": "foreign-node",
            "request_doc_id": "req-target", "session_id": "s",
            "node_did": "did:key:node-b",
            "started_at": "2026-10-22T22:00:00Z",
            "completed_at": "2026-10-22T22:00:00Z",
        }),
    ]);
    let tool_input =
        gents_protocol::graphql::graphql_input_literal(&Value::Array(tool_inputs)).unwrap();
    let created = node
        .execute(
            &crate::test_support::filed_rows(
                &node,
                &format!("mutation {{ create_AgentToolCall(input: {tool_input}) {{ _docID }} }}"),
            )
            .await,
        )
        .await;
    assert!(!created.has_errors(), "{:?}", created.errors);

    let (_, tool_indexes, tool_entry) = catalog_for(
        AGENT_TOOL_CALL_NAME,
        &[
            "AgentToolCall_request_node_started_key",
            "AgentToolCall_request_node_completed_key",
        ],
    );
    let tool_catalog = Catalog {
        baseline: std::slice::from_ref(tool_entry),
        ordinary_indexes: &tool_indexes,
    };
    for _ in 0..2 {
        ensure(node.as_ref(), &tool_catalog).await.unwrap();
        let after = node.get_collection(AGENT_TOOL_CALL_NAME).unwrap().unwrap();
        assert_eq!(before_tool.version_id, after.version_id);
        assert_eq!(before_tool.collection_id, after.collection_id);
    }

    let scrape_tool_started = r#"query { AgentToolCall(
        filter: { request_doc_id: { _eq: "req-target" }, node_did: { _eq: "did:key:node-a" }, started_at: { _ne: null } },
        order: { started_at: DESC },
        limit: 1
    ) { tool_call_key started_at } }"#;
    let client_tool_started = r#"query { AgentToolCall(
        filter: { node_did: { _eq: "did:key:node-a" }, request_doc_id: { _eq: "req-target" }, started_at: { _ne: null } },
        order: [{ started_at: DESC }, { tool_call_key: DESC }],
        limit: 1
    ) { tool_call_key started_at } }"#;
    for q in [scrape_tool_started, client_tool_started] {
        assert_indexed_query_without_order_node(
            node.as_ref(),
            q,
            "AgentToolCall_request_node_started_key",
            3,
        )
        .await;
    }
    let res = node.execute(client_tool_started).await;
    assert!(!res.has_errors(), "{:?}", res.errors);
    assert_eq!(
        res.data.unwrap()["AgentToolCall"][0]["tool_call_key"],
        "target-b"
    );

    let scrape_tool_completed = r#"query { AgentToolCall(
        filter: { request_doc_id: { _eq: "req-target" }, node_did: { _eq: "did:key:node-a" }, completed_at: { _ne: null } },
        order: { completed_at: DESC },
        limit: 1
    ) { tool_call_key completed_at } }"#;
    let client_tool_completed = r#"query { AgentToolCall(
        filter: { node_did: { _eq: "did:key:node-a" }, request_doc_id: { _eq: "req-target" }, completed_at: { _ne: null } },
        order: [{ completed_at: DESC }, { tool_call_key: DESC }],
        limit: 1
    ) { tool_call_key completed_at } }"#;
    for q in [scrape_tool_completed, client_tool_completed] {
        assert_indexed_query_without_order_node(
            node.as_ref(),
            q,
            "AgentToolCall_request_node_completed_key",
            3,
        )
        .await;
    }
    let res = node.execute(client_tool_completed).await;
    assert!(!res.has_errors(), "{:?}", res.errors);
    assert_eq!(
        res.data.unwrap()["AgentToolCall"][0]["tool_call_key"],
        "target-c"
    );

    crate::test_support::register_with_related(&node, INFERENCE_CALL)
        .await
        .unwrap();
    let before_call = node.get_collection(INFERENCE_CALL_NAME).unwrap().unwrap();
    let mut call_inputs = (0..128)
        .map(|i| {
            serde_json::json!({
                "call_id": format!("historic-{i:03}"),
                "request_doc_id": "req-other", "session_id": "s",
                "node_did": "did:key:node-a",
                "call_kind": "inference",
                "call_state": "completed",
                "started_at": "2026-01-01T00:00:00Z",
                "ended_at": "2026-01-01T00:00:01Z",
            })
        })
        .collect::<Vec<_>>();
    call_inputs.extend([
        serde_json::json!({
            "call_id": "live-1",
            "request_doc_id": "req-target", "session_id": "s",
            "node_did": "did:key:node-a",
            "call_kind": "inference",
            "call_state": "completed",
            "started_at": "2026-10-22T21:18:00Z",
            "ended_at": "2026-10-22T21:19:00Z",
        }),
        serde_json::json!({
            "call_id": "live-2",
            "request_doc_id": "req-target", "session_id": "s",
            "node_did": "did:key:node-a",
            "call_kind": "scheduled",
            "call_state": "failed",
            "started_at": "2026-10-22T21:20:00Z",
            "ended_at": "2026-10-22T21:20:00Z",
        }),
        serde_json::json!({
            "call_id": "live-3",
            "request_doc_id": "req-target", "session_id": "s",
            "node_did": "did:key:node-a",
            "call_kind": "compaction",
            "call_state": "completed",
            "started_at": "2026-10-22T21:20:00Z",
            "ended_at": "2026-10-22T21:20:00Z",
        }),
        serde_json::json!({
            "call_id": "live-4",
            "request_doc_id": "req-target", "session_id": "s",
            "node_did": "did:key:node-a",
            "call_kind": "oneoff",
            "call_state": "running",
            "started_at": "2026-10-22T21:21:00Z",
            "ended_at": null,
        }),
    ]);
    let call_input =
        gents_protocol::graphql::graphql_input_literal(&Value::Array(call_inputs)).unwrap();
    let created = node
        .execute(
            &crate::test_support::filed_rows(
                &node,
                &format!("mutation {{ create_InferenceCall(input: {call_input}) {{ _docID }} }}"),
            )
            .await,
        )
        .await;
    assert!(!created.has_errors(), "{:?}", created.errors);

    let (_, call_indexes, call_entry) = catalog_for(
        INFERENCE_CALL_NAME,
        &[
            "InferenceCall_kind_ended_at",
            "InferenceCall_ended_at_call_id",
            "InferenceCall_request_node_started_call",
            "InferenceCall_request_node_ended_call",
        ],
    );
    let call_catalog = Catalog {
        baseline: std::slice::from_ref(call_entry),
        ordinary_indexes: &call_indexes,
    };
    for _ in 0..2 {
        ensure(node.as_ref(), &call_catalog).await.unwrap();
        let after = node.get_collection(INFERENCE_CALL_NAME).unwrap().unwrap();
        assert_eq!(before_call.version_id, after.version_id);
        assert_eq!(before_call.collection_id, after.collection_id);
    }

    let scrape_call_started = r#"query { InferenceCall(
        filter: { request_doc_id: { _eq: "req-target" }, node_did: { _eq: "did:key:node-a" }, started_at: { _ne: null } },
        order: { started_at: DESC },
        limit: 1
    ) { call_id started_at } }"#;
    let client_call_started = r#"query { InferenceCall(
        filter: { node_did: { _eq: "did:key:node-a" }, request_doc_id: { _eq: "req-target" }, started_at: { _ne: null } },
        order: [{ started_at: DESC }, { call_id: DESC }],
        limit: 1
    ) { call_id started_at } }"#;
    for q in [scrape_call_started, client_call_started] {
        assert_indexed_query_without_order_node(
            node.as_ref(),
            q,
            "InferenceCall_request_node_started_call",
            4,
        )
        .await;
    }
    let res = node.execute(client_call_started).await;
    assert!(!res.has_errors(), "{:?}", res.errors);
    assert_eq!(res.data.unwrap()["InferenceCall"][0]["call_id"], "live-4");

    let scrape_call_ended = r#"query { InferenceCall(
        filter: { request_doc_id: { _eq: "req-target" }, node_did: { _eq: "did:key:node-a" }, ended_at: { _ne: null } },
        order: { ended_at: DESC },
        limit: 1
    ) { call_id ended_at } }"#;
    let client_call_ended = r#"query { InferenceCall(
        filter: { node_did: { _eq: "did:key:node-a" }, request_doc_id: { _eq: "req-target" }, ended_at: { _ne: null } },
        order: [{ ended_at: DESC }, { call_id: DESC }],
        limit: 1
    ) { call_id ended_at } }"#;
    for q in [scrape_call_ended, client_call_ended] {
        assert_indexed_query_without_order_node(
            node.as_ref(),
            q,
            "InferenceCall_request_node_ended_call",
            4,
        )
        .await;
    }
    let res = node.execute(client_call_ended).await;
    assert!(!res.has_errors(), "{:?}", res.errors);
    assert_eq!(res.data.unwrap()["InferenceCall"][0]["call_id"], "live-3");

    let metrics_page_1 = r#"query { InferenceCall(
        filter: {
            call_kind: { _in: ["inference", "compaction", "scheduled", "oneoff"] },
            call_state: { _in: ["completed", "failed", "cancelled"] },
            ended_at: { _ge: "2026-10-22T21:15:00" }
        },
        order: [{ ended_at: DESC }, { call_id: DESC }],
        limit: 2
    ) { call_id ended_at } }"#;
    assert_indexed_query_without_order_node(
        node.as_ref(),
        metrics_page_1,
        "InferenceCall_ended_at_call_id",
        3,
    )
    .await;
    let page1 = node.execute(metrics_page_1).await;
    assert!(!page1.has_errors(), "{:?}", page1.errors);
    let page1_ids = page1.data.unwrap()["InferenceCall"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["call_id"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(page1_ids, ["live-3", "live-2"]);

    let metrics_page_2 = r#"query { InferenceCall(
        filter: {
            call_kind: { _in: ["inference", "compaction", "scheduled", "oneoff"] },
            call_state: { _in: ["completed", "failed", "cancelled"] },
            ended_at: { _ge: "2026-10-22T21:15:00", _le: "2026-10-22T21:20:00Z" },
            _or: [{ ended_at: { _lt: "2026-10-22T21:20:00Z" } }, { ended_at: { _eq: "2026-10-22T21:20:00Z" }, call_id: { _lt: "live-2" } }]
        },
        order: [{ ended_at: DESC }, { call_id: DESC }],
        limit: 2
    ) { call_id ended_at } }"#;
    assert_indexed_query_without_order_node(
        node.as_ref(),
        metrics_page_2,
        "InferenceCall_ended_at_call_id",
        3,
    )
    .await;
    let page2 = node.execute(metrics_page_2).await;
    assert!(!page2.has_errors(), "{:?}", page2.errors);
    let page2_ids = page2.data.unwrap()["InferenceCall"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["call_id"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(page2_ids, ["live-1"]);

    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn rendered_request_blocks_are_found_by_content_key_and_session() {
    use gents_protocol::schemas::{HomePolicyIds, RENDERED_REQUEST_BLOCK_NAME};

    let ids = HomePolicyIds::node_store();
    let block_baseline = baseline(ids)
        .iter()
        .find(|entry| entry.name == RENDERED_REQUEST_BLOCK_NAME)
        .expect("RenderedRequestBlock baseline");
    let node = fresh_node().await;
    crate::test_support::register_with_related(&node, block_baseline.sdl)
        .await
        .unwrap();
    let hot = crate::test_support::bare_session(&node, "did:key:node", "sess-hot").await;
    let mut blocks: Vec<Value> = (0..64)
        .map(|i| {
            serde_json::json!({
                "_filed_underID": hot,
                "agent_did": "did:key:agent",
                "content_key": format!("key-{i}"),
                "payload": format!("payload-{i}"),
                "byte_len": 16,
                "created_at": "2026-01-01T00:00:00Z",
            })
        })
        .collect();
    // Shared content keys in other sessions ensure single-field `content_key`
    // is less selective than the composite index.
    for other in 0..8 {
        let session =
            crate::test_support::bare_session(&node, "did:key:node", &format!("other-{other}"))
                .await;
        for key in ["key-1", "key-42"] {
            blocks.push(serde_json::json!({
                "_filed_underID": session,
                "agent_did": "did:key:agent",
                "content_key": key,
                "payload": "shared",
                "byte_len": 6,
                "created_at": "2026-01-01T00:00:00Z",
            }));
        }
    }
    let input = gents_protocol::graphql::graphql_input_literal(&Value::Array(blocks)).unwrap();
    let created = node
        .execute(
            &crate::test_support::filed_rows(
                &node,
                &format!("mutation {{ create_RenderedRequestBlock(input: {input}) {{ _docID }} }}"),
            )
            .await,
        )
        .await;
    assert!(!created.has_errors(), "{:?}", created.errors);

    let lookup = r#"query { RenderedRequestBlock(filter: { content_key: { _in: ["key-1", "key-42"] }, _filed_underID: { _eq: "{hot}" } }) { _docID content_key } }"#
        .replace("{hot}", &hot);
    let executed = node
        .execute(&lookup.replacen("query", "query @explain(type: execute)", 1))
        .await;
    assert!(
        !executed.has_errors(),
        "executed plan: {:?}",
        executed.errors
    );
    let plan = executed.data.unwrap();
    for metric in ["docFetches", "indexFetches"] {
        let count = scan_metric(&plan, metric).expect("executed scan metric");
        assert!(
            count <= 4,
            "bounded read exceeded 4: {metric}={count}: {plan}"
        );
    }
    let rows = node.execute(&lookup).await;
    assert!(!rows.has_errors(), "{:?}", rows.errors);
    let mut keys: Vec<String> = rows.data.unwrap()["RenderedRequestBlock"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["content_key"].as_str().unwrap().to_owned())
        .collect();
    keys.sort();
    assert_eq!(keys, ["key-1", "key-42"]);
    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn agent_message_request_sequence_and_inference_call_session_context_indexes_bound_tip_reads()
{
    use gents_protocol::schemas::{
        HomePolicyIds, AGENT_MESSAGE_NAME, AGENT_OUTPUT_SEGMENT_NAME, INFERENCE_CALL_NAME,
    };

    let base = baseline(HomePolicyIds::node_store());
    let node = fresh_node().await;

    let msg_entry = base
        .iter()
        .find(|entry| entry.name == AGENT_MESSAGE_NAME)
        .expect("AgentMessage baseline");
    crate::test_support::register_with_related(&node, msg_entry.sdl)
        .await
        .unwrap();
    let before_msg = node.get_collection(AGENT_MESSAGE_NAME).unwrap().unwrap();
    let msg_rows: Vec<Value> = (0..96)
        .map(|seq| {
            let req = format!("req-{}", seq / 2);
            serde_json::json!({
                "node_did": "did:key:node",
                "session_id": "sess-hot",
                "requester_did": "did:key:user",
                "request_doc_id": req,
                "message_key": format!("authored:{req}:msg-{seq}"),
                "sequence": seq,
                "role": if seq % 2 == 0 { "user" } else { "assistant" },
            })
        })
        .collect();
    let msg_input =
        gents_protocol::graphql::graphql_input_literal(&Value::Array(msg_rows)).unwrap();
    let created = node
        .execute(
            &crate::test_support::filed_rows(
                &node,
                &format!("mutation {{ create_AgentMessage(input: {msg_input}) {{ _docID }} }}"),
            )
            .await,
        )
        .await;
    assert!(!created.has_errors(), "{:?}", created.errors);

    let msg_indexes: Vec<_> = ORDINARY_INDEXES
        .iter()
        .copied()
        .filter(|index| index.collection == AGENT_MESSAGE_NAME)
        .collect();
    let msg_catalog = Catalog {
        baseline: std::slice::from_ref(msg_entry),
        ordinary_indexes: &msg_indexes,
    };
    for _ in 0..2 {
        ensure(node.as_ref(), &msg_catalog).await.unwrap();
        let after_msg = node.get_collection(AGENT_MESSAGE_NAME).unwrap().unwrap();
        assert_eq!(before_msg.version_id, after_msg.version_id);
        assert_eq!(before_msg.collection_id, after_msg.collection_id);
        let anchor_query = r#"query { AgentMessage(filter: {
            node_did: { _eq: "did:key:node" },
            requester_did: { _eq: "did:key:user" },
            session_id: { _eq: "sess-hot" },
            request_doc_id: { _eq: "req-47" }
        }, order: [{ sequence: ASC }, { message_key: ASC }], limit: 1) { _docID sequence } }"#;
        assert_indexed_query(
            node.as_ref(),
            anchor_query,
            "AgentMessage_node_session_request_sequence",
            2,
        )
        .await;
        let prompt_query = r#"query { AgentMessage(filter: {
            node_did: { _eq: "did:key:node" },
            requester_did: { _eq: "did:key:user" },
            session_id: { _eq: "sess-hot" },
            request_doc_id: { _eq: "req-47" },
            message_key: { _eq: "authored:req-47:msg-94" },
            role: { _eq: "user" }
        }, order: [{ sequence: ASC }, { message_key: ASC }], limit: 2) { _docID sequence } }"#;
        assert_indexed_query(
            node.as_ref(),
            prompt_query,
            "AgentMessage_node_session_message_key",
            2,
        )
        .await;
    }

    let call_entry = base
        .iter()
        .find(|entry| entry.name == INFERENCE_CALL_NAME)
        .expect("InferenceCall baseline");
    crate::test_support::register_with_related(&node, call_entry.sdl)
        .await
        .unwrap();
    let before_call = node.get_collection(INFERENCE_CALL_NAME).unwrap().unwrap();
    let call_rows: Vec<Value> = (0..96)
        .map(|i| {
            serde_json::json!({
                "call_id": format!("call-{i:03}"),
                "node_did": "did:key:node",
                "session_id": "sess-hot",
                "call_kind": "inference",
                "request_doc_id": format!("req-{i:03}"),
                "request_id": format!("logical-{i:03}"),
                "call_seq": i,
                "queued_at": format!("2026-10-01T00:{:02}:{:02}Z", i / 60, i % 60),
                "context_accounting_json": "{}",
            })
        })
        .collect();
    let call_input =
        gents_protocol::graphql::graphql_input_literal(&Value::Array(call_rows)).unwrap();
    let created = node
        .execute(
            &crate::test_support::filed_rows(
                &node,
                &format!("mutation {{ create_InferenceCall(input: {call_input}) {{ _docID }} }}"),
            )
            .await,
        )
        .await;
    assert!(!created.has_errors(), "{:?}", created.errors);

    let call_indexes: Vec<_> = ORDINARY_INDEXES
        .iter()
        .copied()
        .filter(|index| index.collection == INFERENCE_CALL_NAME)
        .collect();
    let call_catalog = Catalog {
        baseline: std::slice::from_ref(call_entry),
        ordinary_indexes: &call_indexes,
    };
    for _ in 0..2 {
        ensure(node.as_ref(), &call_catalog).await.unwrap();
        let after_call = node.get_collection(INFERENCE_CALL_NAME).unwrap().unwrap();
        assert_eq!(before_call.version_id, after_call.version_id);
        assert_eq!(before_call.collection_id, after_call.collection_id);
        let indexed_query = r#"query { InferenceCall(filter: {
            node_did: { _eq: "did:key:node" },
            call_kind: { _eq: "inference" },
            session_id: { _eq: "sess-hot" }
        }, order: [{ queued_at: DESC }, { call_seq: DESC }, { call_id: DESC }, { _docID: DESC }], limit: 10) {
            _docID call_id
        } }"#;
        assert_indexed_query(
            node.as_ref(),
            indexed_query,
            "InferenceCall_node_kind_session_queued_seq_call",
            12,
        )
        .await;
        for empty_filter in ["null", "\"\""] {
            let retained_probe = format!(
                r#"query {{ InferenceCall(filter: {{
                    node_did: {{ _eq: "did:key:node" }},
                    call_kind: {{ _eq: "inference" }},
                    session_id: {{ _eq: {empty_filter} }},
                    queued_at: {{ _ge: "2026-10-01T00:01:26Z" }}
                }}, order: [{{ queued_at: DESC }}, {{ call_seq: DESC }}, {{ call_id: DESC }}, {{ _docID: DESC }}], limit: 1) {{
                    _docID
                }} }}"#
            );
            assert_indexed_query(
                node.as_ref(),
                &retained_probe,
                "InferenceCall_node_kind_session_queued_seq_call",
                0,
            )
            .await;
        }
    }

    // Verify a retained row with `session_id: null` is also retrieved via the
    // composite index with bounded fetches rather than a full-node scan.
    let hot = crate::test_support::bare_session(&node, "did:key:node", "sess-hot").await;
    let null_created = node
        .execute(
            &r#"mutation { create_InferenceCall(input: {
                _filed_underID: "{hot}",
                call_id: "call-legacy-null",
                node_did: "did:key:node",
                call_kind: "inference",
                request_doc_id: "req-legacy",
                request_id: "logical-legacy",
                call_seq: 99,
                queued_at: "2026-10-01T00:02:00Z",
                context_accounting_json: "{}"
            }) { _docID } }"#
                .replace("{hot}", &hot),
        )
        .await;
    assert!(!null_created.has_errors(), "{:?}", null_created.errors);
    let null_probe = r#"query { InferenceCall(filter: {
        node_did: { _eq: "did:key:node" },
        call_kind: { _eq: "inference" },
        session_id: { _eq: null },
        queued_at: { _ge: "2026-10-01T00:01:26Z" }
    }, order: [{ queued_at: DESC }, { call_seq: DESC }, { call_id: DESC }, { _docID: DESC }], limit: 1) {
        _docID call_id
    } }"#;
    assert_indexed_query(
        node.as_ref(),
        null_probe,
        "InferenceCall_node_kind_session_queued_seq_call",
        2,
    )
    .await;
    let null_rows = node.execute(null_probe).await;
    assert!(!null_rows.has_errors(), "{:?}", null_rows.errors);
    let null_list = null_rows.data.unwrap()["InferenceCall"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(null_list.len(), 1);
    assert_eq!(null_list[0]["call_id"].as_str(), Some("call-legacy-null"));

    // Verify AgentOutputSegment live-tip and single-source dependency queries
    // stay bounded on `AgentOutputSegment_request_source_key_ordinal`.
    let seg_entry = base
        .iter()
        .find(|entry| entry.name == AGENT_OUTPUT_SEGMENT_NAME)
        .expect("AgentOutputSegment baseline");
    crate::test_support::register_with_related(&node, seg_entry.sdl)
        .await
        .unwrap();
    let seg_indexes: Vec<_> = ORDINARY_INDEXES
        .iter()
        .copied()
        .filter(|index| index.collection == AGENT_OUTPUT_SEGMENT_NAME)
        .collect();
    ensure(
        node.as_ref(),
        &Catalog {
            baseline: std::slice::from_ref(seg_entry),
            ordinary_indexes: &seg_indexes,
        },
    )
    .await
    .unwrap();
    let mut seg_rows = Vec::new();
    for i in 0..80 {
        seg_rows.push(serde_json::json!({
            "node_did": "did:key:node",
            "requester_did": "did:key:user",
            "session_id": "sess-hot",
            "request_doc_id": "req-live",
            "source": {"kind": "tool_call", "tool_call_doc_id": format!("tool-{i}")},
            "source_key": format!("tool_call:tool-{i}"),
            "ordinal": 0,
            "is_close": false,
            "payload": "tool-output",
        }));
    }
    for i in 0..3 {
        seg_rows.push(serde_json::json!({
            "node_did": "did:key:node",
            "requester_did": "did:key:user",
            "session_id": "sess-hot",
            "request_doc_id": "req-live",
            "source": {"kind": "provider_turn", "scope": "inference.0", "turn_index": 0, "attempt": 0},
            "source_key": "provider_turn:inference.0:0:0",
            "ordinal": i,
            "is_close": false,
            "payload": "live-text",
        }));
    }
    let seg_input =
        gents_protocol::graphql::graphql_input_literal(&Value::Array(seg_rows)).unwrap();
    let created = node
        .execute(
            &crate::test_support::filed_rows(
                &node,
                &format!(
                    "mutation {{ create_AgentOutputSegment(input: {seg_input}) {{ _docID }} }}"
                ),
            )
            .await,
        )
        .await;
    assert!(!created.has_errors(), "{:?}", created.errors);
    let live_tip_query = r#"query { AgentOutputSegment(filter: {
        node_did: { _eq: "did:key:node" },
        requester_did: { _eq: "did:key:user" },
        session_id: { _eq: "sess-hot" },
        request_doc_id: { _eq: "req-live" },
        _and: [
            { source_key: { _ge: "provider_turn:inference." } },
            { source_key: { _lt: "provider_turn:inference/" } }
        ]
    }, order: [{ ordinal: ASC }, { _docID: ASC }], limit: 2049) { _docID payload } }"#;
    assert_indexed_query(
        node.as_ref(),
        live_tip_query,
        "AgentOutputSegment_request_source_key_ordinal",
        3,
    )
    .await;
    let single_source_query = r#"query { AgentOutputSegment(filter: {
        node_did: { _eq: "did:key:node" },
        requester_did: { _eq: "did:key:user" },
        request_doc_id: { _eq: "req-live" },
        source_key: { _eq: "tool_call:tool-1" }
    }, order: [{ ordinal: ASC }, { _docID: ASC }], limit: 2049) { _docID payload } }"#;
    assert_indexed_query(
        node.as_ref(),
        single_source_query,
        "AgentOutputSegment_request_source_key_ordinal",
        1,
    )
    .await;

    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn recent_interrupts_are_found_without_reading_every_session() {
    use gents_protocol::schemas::{AGENT_SESSION_INTERRUPT, AGENT_SESSION_INTERRUPT_NAME};
    let node = fresh_node().await;
    crate::test_support::register_with_related(&node, AGENT_SESSION_INTERRUPT)
        .await
        .unwrap();
    let base = baseline(gents_protocol::schemas::HomePolicyIds::node_store());
    let entry = base
        .iter()
        .find(|entry| entry.name == AGENT_SESSION_INTERRUPT_NAME)
        .expect("AgentSessionInterrupt baseline");
    let indexes: Vec<_> = ORDINARY_INDEXES
        .iter()
        .copied()
        .filter(|index| index.collection == AGENT_SESSION_INTERRUPT_NAME)
        .collect();
    ensure(
        node.as_ref(),
        &Catalog {
            baseline: std::slice::from_ref(entry),
            ordinary_indexes: &indexes,
        },
    )
    .await
    .unwrap();
    for i in 0..40 {
        crate::test_support::bare_session(&node, "did:key:node", &format!("session-{i}")).await;
    }
    for (session, at) in [
        ("session-3", "2026-12-01T00:00:00Z"),
        ("session-7", "2026-12-29T12:00:00Z"),
    ] {
        let updated = node
            .execute(&format!(
                r#"mutation {{ update_AgentSessionInterrupt(filter: {{ session_id: {{ _eq: "{session}" }} }}, input: {{ interrupted_at: "{at}" }}) {{ _docID }} }}"#
            ))
            .await;
        assert!(!updated.has_errors(), "{:?}", updated.errors);
    }

    let recent = r#"query { AgentSessionInterrupt(filter: {
        node_did: { _eq: "did:key:node" },
        interrupted_at: { _ge: "2026-12-28T12:00:00Z" }
    }, order: { interrupted_at: DESC }, limit: 16) { _docID session_id interrupted_at } }"#;
    assert_indexed_query(
        node.as_ref(),
        recent,
        "AgentSessionInterrupt_node_interrupted",
        2,
    )
    .await;
    let found = node.execute(recent).await;
    assert!(!found.has_errors(), "{:?}", found.errors);
    let data = found.data.unwrap();
    let rows = data["AgentSessionInterrupt"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{data}");
    assert_eq!(rows[0]["session_id"].as_str(), Some("session-7"));

    node.shutdown().await.expect("shut down test node");
}
