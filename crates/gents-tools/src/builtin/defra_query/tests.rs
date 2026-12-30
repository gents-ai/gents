use gents_store::node_scope::ContextCalls as _;
use std::sync::Arc;

use gents_loop::tool::Tool;
use serde_json::{json, Value};

use super::*;
use crate::builtin::db::DbTool;

fn query_tool(node: Arc<defra_node::Node>, scope: CollectionScope) -> DefraQueryTool {
    let owner = node.node_identity_did().unwrap().parse().unwrap();
    DefraQueryTool::new(node, scope, owner)
}

#[nuclei::test]
async fn keyword_search_ranks_native_rows_and_preserves_query_boundaries() {
    let node = Arc::new(
        gents_store::test_support::node_builder()
            .build()
            .await
            .unwrap(),
    );
    node.add_collection("type Reports { duty: String @fulltext rank: String }")
        .await
        .unwrap();
    for (duty, rank) in [
        ("Coordinate crew duty rotations", "Captain"),
        ("Inspect engine maintenance", "Commander"),
        ("Plan the cargo manifest", "Captain"),
    ] {
        gents_store::config_client::ConfigAccess::write_local(
            &node,
            "seed_keyword_query",
            &format!(
                "mutation {{ add_Reports(input: {{duty: \"{}\", rank: \"{}\"}}) {{_docID}} }}",
                gents_store::graphql::escape_graphql_string(duty),
                gents_store::graphql::escape_graphql_string(rank)
            ),
        )
        .await
        .unwrap();
    }
    let tool = query_tool(
        node.clone(),
        CollectionScope::restricted(vec!["Reports".into()]),
    );
    let base = json!({"argv":["search"],"collection":"Reports","options":{"fields":["duty"],"search_fields":["duty"],"text":"crew duty","limit":3,"order":[{"rank":"ASC"}]}});
    let result: Value = serde_json::from_str(
        &DefraQueryTool::call_query(
            &tool,
            serde_json::from_value(base.clone()).unwrap(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(result["returned_count"], 3);
    assert_eq!(
        result["results"][0]["duty"],
        "Coordinate crew duty rotations"
    );
    assert!(result["results"][0]["_score"].as_f64().unwrap() > 0.0);
    assert_eq!(result["results"][1]["_score"], 0.0);
    assert_eq!(result["ranking"], "bm25");
    let mut filtered = base.clone();
    filtered["options"]["filter"] = json!({"rank":{"_eq":"Commander"}});
    let result: Value = serde_json::from_str(
        &DefraQueryTool::call_query(
            &tool,
            serde_json::from_value(filtered).unwrap(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(result["returned_count"], 1);
    assert_eq!(result["results"][0]["duty"], "Inspect engine maintenance");
    for (key, value, expected) in [
        ("text", json!(""), "nonempty search terms"),
        ("text", json!(42), "nonempty search terms"),
        ("search_fields", json!([]), "at least one field"),
        (
            "search_fields",
            json!(["duty) { rank }"]),
            "invalid field name",
        ),
        (
            "search_fields",
            json!(["missing"]),
            "available String field",
        ),
        ("search_fields", json!(["BM25"]), "available String field"),
        ("limit", json!(0), "search limit"),
        ("limit", json!(1001), "search limit"),
        (
            "filter",
            json!({"missing":{"_eq":"x"}}),
            "unknown filter field",
        ),
        ("order", json!({"duty":"SIDEWAYS"}), "ASC or DESC"),
    ] {
        let mut args = base.clone();
        args["options"][key] = value;
        let error = DefraQueryTool::call_query(
            &tool,
            serde_json::from_value(args).unwrap(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(error.contains(expected), "{key}: {error}");
        assert!(error.contains("search"), "{error}");
    }
    let mut escaped = base.clone();
    escaped["options"]["text"] = json!("crew\" ) { rank } #");
    escaped["options"]["filter"] = json!({"duty":{"_neq":") { order: ["}});
    let result: Value = serde_json::from_str(
        &DefraQueryTool::call_query(
            &tool,
            serde_json::from_value(escaped).unwrap(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(result["returned_count"], 3);
    for collection in ["OtherReports", "OAuthCredential"] {
        let mut args = base.clone();
        args["collection"] = json!(collection);
        let error = DefraQueryTool::call_query(
            &tool,
            serde_json::from_value(args).unwrap(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("scope") || error.contains("protected"),
            "{error}"
        );
    }
    node.shutdown().await.expect("shut down test node");
}

async fn seeded_node() -> Arc<defra_node::Node> {
    let node = Arc::new(
        gents_store::test_support::node_builder()
            .build()
            .await
            .unwrap(),
    );
    gents_store::schema::ensure_runtime_schemas(node.as_ref())
        .await
        .unwrap();

    for (request_id, lifecycle_state) in [
        ("req-pending-1", "pending"),
        ("req-pending-2", "pending"),
        ("req-completed-1", "completed"),
    ] {
        let mutation = format!(
            r#"mutation {{
                create_AgentRequest(input: {{
                    request_id: "{request_id}",
                    purpose: "normal",
                    node_did: "did:key:z-test",
                    session_id: "session-query",
                    lifecycle_state: "{lifecycle_state}",
                    content: "hello"
                }}) {{ _docID }}
            }}"#
        );
        let resp = node
            .execute(&gents_store::test_support::filed_rows(&node, &mutation).await)
            .await;
        assert!(!resp.has_errors(), "seed insert failed: {:?}", resp.errors);
    }

    node
}

#[nuclei::test]
async fn oversized_field_is_truncated_json_stays_valid() {
    let node = Arc::new(
        gents_store::test_support::node_builder()
            .build()
            .await
            .unwrap(),
    );
    gents_store::schema::ensure_runtime_schemas(node.as_ref())
        .await
        .unwrap();

    let big_content = "x".repeat(MAX_FIELD_STRING_BYTES + 5_000);
    let mutation = format!(
        r#"mutation {{
            create_AgentRequest(input: {{
                request_id: "req-big-content",
                purpose: "normal",
                node_did: "did:key:z-test",
                session_id: "session-query",
                lifecycle_state: "pending",
                content: "{big_content}"
            }}) {{ _docID }}
        }}"#
    );
    let resp = node
        .execute(&gents_store::test_support::filed_rows(&node, &mutation).await)
        .await;
    assert!(!resp.has_errors(), "seed insert failed: {:?}", resp.errors);

    let tool = query_tool(Arc::clone(&node), CollectionScope::all());
    let raw_output = DefraQueryTool::call_query(
        &tool,
        DefraQueryParams {
            collection: "AgentRequest".to_string(),
            filter: Some(json!({ "request_id": { "_eq": "req-big-content" } })),
            fields: vec!["request_id".to_string(), "content".to_string()],
            limit: None,
        }
        .into(),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .expect("query must succeed");

    let parsed: serde_json::Value =
        serde_json::from_str(&raw_output).expect("output must be parseable JSON after truncation");

    assert_eq!(parsed["collection"], "AgentRequest");
    assert_eq!(parsed["truncated"], true, "truncated flag must be true");
    assert!(
        parsed["total_bytes"].as_u64().unwrap_or(0) > 0,
        "total_bytes must be reported"
    );

    let rows = parsed["results"].as_array().expect("results array");
    assert_eq!(rows.len(), 1, "exactly one matching row");
    let content = rows[0]["content"]
        .as_str()
        .expect("content must be a string");
    assert!(
        content.contains("[truncated: showed"),
        "honest truncation marker must be present in content field: {content}"
    );
    assert!(
        content.len() < big_content.len(),
        "returned content must be shorter than the original: returned={}, original={}",
        content.len(),
        big_content.len()
    );
}

#[nuclei::test]
async fn returns_only_rows_matching_the_filter() {
    let node = seeded_node().await;
    let tool = query_tool(node, CollectionScope::all());

    let output = DefraQueryTool::call_query(
        &tool,
        DefraQueryParams {
            collection: "AgentRequest".to_string(),
            filter: Some(json!({ "lifecycle_state": { "_eq": "pending" } })),
            fields: vec!["request_id".to_string(), "lifecycle_state".to_string()],
            limit: None,
        }
        .into(),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .expect("filtered query should succeed");

    let parsed: serde_json::Value = serde_json::from_str(&output).unwrap();
    assert_eq!(parsed["collection"], "AgentRequest");
    assert_eq!(parsed["returned_count"], 2);

    let results = parsed["results"].as_array().unwrap();
    assert_eq!(results.len(), 2);
    for row in results {
        assert_eq!(row["lifecycle_state"], "pending");
        assert!(row["request_id"]
            .as_str()
            .unwrap()
            .starts_with("req-pending-"));
    }
}

#[nuclei::test]
async fn rejects_query_against_collection_outside_scope() {
    let node = seeded_node().await;
    let tool = query_tool(
        node,
        CollectionScope::restricted(vec!["AgentSession".to_string()]),
    );

    let err = DefraQueryTool::call_query(
        &tool,
        DefraQueryParams {
            collection: "AgentRequest".to_string(),
            filter: None,
            fields: vec!["request_id".to_string()],
            limit: None,
        }
        .into(),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .expect_err("querying outside the allowed scope must fail");

    assert!(
        err.to_string()
            .contains("not within the allowed query scope"),
        "{err}"
    );
}

#[nuclei::test]
async fn protected_collections_are_refused_by_reads_and_discovery() {
    let node = seeded_node().await;
    let tool = query_tool(node, CollectionScope::all());
    for case in gents_lean_vocab::families::datastore_protection_refusal::cases() {
        let collection = case.input.collection.clone();
        let refused = |outcome: Option<String>| {
            outcome.is_some_and(|message| {
                message.contains("protected") && message.contains(collection.as_str())
            })
        };
        let read = DefraQueryTool::call_query(
            &tool,
            DefraQueryParams {
                collection: collection.clone(),
                filter: None,
                fields: vec!["score_bp".to_string()],
                limit: None,
            }
            .into(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .err()
        .map(|error| format!("{error:#}"));
        let discovery = DefraQueryTool::call_query(
            &tool,
            DefraQueryParams {
                collection: collection.clone(),
                filter: None,
                fields: vec!["*".to_string()],
                limit: None,
            }
            .into(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .err()
        .map(|error| format!("{error:#}"));
        case.check(
            gents_lean_vocab::families::datastore_protection_refusal::RefusalOutput {
                read_refused: refused(read),
                discovery_refused: refused(discovery),
            },
        );
    }
}

#[nuclei::test]
async fn invalid_tool_call_created_at_suggests_started_and_completed_at() {
    let node = seeded_node().await;
    let tool = query_tool(node, CollectionScope::all());

    let err = DefraQueryTool::call_query(
        &tool,
        DefraQueryParams {
            collection: "AgentToolCall".to_string(),
            filter: None,
            fields: vec!["tool_name".to_string(), "created_at".to_string()],
            limit: None,
        }
        .into(),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .expect_err("invalid field must fail");

    let msg = err.to_string();
    assert!(msg.contains("AgentToolCall"), "{msg}");
    assert!(msg.contains("created_at"), "{msg}");
    assert!(msg.contains("started_at"), "suggestion missing: {msg}");
    assert!(msg.contains("completed_at"), "suggestion missing: {msg}");
    assert!(msg.contains("tool_call_key"), "inventory missing: {msg}");
}

#[nuclei::test]
async fn invalid_agent_request_fields_get_suggestions() {
    let node = seeded_node().await;
    let tool = query_tool(node, CollectionScope::all());

    let err = DefraQueryTool::call_query(
        &tool,
        DefraQueryParams {
            collection: "AgentRequest".to_string(),
            filter: None,
            fields: vec!["agent_name".to_string()],
            limit: None,
        }
        .into(),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .expect_err("invalid field must fail");
    let msg = err.to_string();
    assert!(msg.contains("agent_name"), "{msg}");
    assert!(msg.contains("node_did"), "suggestion missing: {msg}");
    assert!(msg.contains("request_id"), "inventory missing: {msg}");

    let err = DefraQueryTool::call_query(
        &tool,
        DefraQueryParams {
            collection: "AgentRequest".to_string(),
            filter: None,
            fields: vec!["request_id".to_string(), "updated_at".to_string()],
            limit: None,
        }
        .into(),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .expect_err("invalid field must fail");
    let msg = err.to_string();
    assert!(msg.contains("updated_at"), "{msg}");
    assert!(msg.contains("created_at"), "suggestion missing: {msg}");
}

#[nuclei::test]
async fn invalid_filter_key_gets_diagnostics() {
    let node = seeded_node().await;
    let tool = query_tool(node, CollectionScope::all());

    let err = DefraQueryTool::call_query(
        &tool,
        DefraQueryParams {
            collection: "AgentToolCall".to_string(),
            filter: Some(json!({ "created_at": { "_gt": "2026-01-01" } })),
            fields: vec!["tool_name".to_string()],
            limit: None,
        }
        .into(),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .expect_err("invalid filter key must fail");
    let msg = err.to_string();
    assert!(msg.contains("created_at"), "{msg}");
    assert!(msg.contains("started_at"), "suggestion missing: {msg}");
}

#[nuclei::test]
async fn wildcard_fields_returns_field_inventory() {
    let node = seeded_node().await;
    let tool = query_tool(node, CollectionScope::all());

    let output = DefraQueryTool::call_query(
        &tool,
        DefraQueryParams {
            collection: "AgentRequest".to_string(),
            filter: None,
            fields: vec!["*".to_string()],
            limit: None,
        }
        .into(),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .expect("discovery must succeed");

    let parsed: serde_json::Value = serde_json::from_str(&output).unwrap();
    assert_eq!(parsed["collection"], "AgentRequest");
    assert_eq!(parsed["discovery"], true);
    let names: Vec<&str> = parsed["fields"]
        .as_array()
        .expect("fields array")
        .iter()
        .map(|f| f["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"request_id"), "{names:?}");
    assert!(names.contains(&"lifecycle_state"), "{names:?}");
    assert!(!names.contains(&"AVG"), "aggregates hidden: {names:?}");
    assert!(!names.contains(&"_version"), "internals hidden: {names:?}");
}

#[nuclei::test]
async fn discovery_lists_exactly_the_fields_the_model_leaves_visible() {
    let node = seeded_node().await;
    let tool = query_tool(node, CollectionScope::all());
    for case in gents_lean_vocab::families::discovery_field_visibility_listing::cases() {
        let output = DefraQueryTool::call_query(
            &tool,
            DefraQueryParams {
                collection: case.input.collection.clone(),
                filter: None,
                fields: vec!["*".to_string()],
                limit: None,
            }
            .into(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .expect("discovery must succeed");
        let parsed: Value = serde_json::from_str(&output).unwrap();
        let listed = parsed["fields"]
            .as_array()
            .expect("fields array")
            .iter()
            .any(|f| f["name"].as_str() == Some(case.input.field.as_str()));
        case.check(
            gents_lean_vocab::families::discovery_field_visibility_listing::FieldOutput { listed },
        );
    }
}

#[nuclei::test]
async fn discovery_respects_collection_scope() {
    let node = seeded_node().await;
    let tool = query_tool(
        node,
        CollectionScope::restricted(vec!["AgentSession".to_string()]),
    );

    let err = DefraQueryTool::call_query(
        &tool,
        DefraQueryParams {
            collection: "AgentRequest".to_string(),
            filter: None,
            fields: vec!["*".to_string()],
            limit: None,
        }
        .into(),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .expect_err("discovery outside scope must fail");
    assert!(
        err.to_string()
            .contains("not within the allowed query scope"),
        "{err}"
    );
}

#[nuclei::test]
async fn unknown_collection_reports_does_not_exist() {
    let node = seeded_node().await;
    let unprivileged = query_tool(node.clone(), CollectionScope::all());
    let privileged = query_tool(node, CollectionScope::all())
        .with_schema_tool(true)
        .with_tools_category(true);

    let err = DefraQueryTool::call_query(
        &unprivileged,
        DefraQueryParams {
            collection: "NoSuchCollection".to_string(),
            filter: None,
            fields: vec!["x".to_string()],
            limit: None,
        }
        .into(),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .expect_err("unknown collection must fail");
    let msg = err.to_string();
    assert!(msg.contains("NoSuchCollection"), "{msg}");
    assert!(msg.contains("does not exist"), "{msg}");
    assert!(!msg.contains("schema collection list"), "{msg}");
    assert!(!msg.contains("config datastore get"), "{msg}");

    for collection in ["NoSuchCollection", "surface-name"] {
        let error = DefraQueryTool::call_query(
            &privileged,
            QueryParams {
                argv: vec!["fields".into()],
                collection: Some(collection.into()),
                ..Default::default()
            },
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap_err();
        let result: Value = serde_json::from_str(&error.to_string()).unwrap();
        assert_eq!(
            result["recovery"],
            json!({"tool":"db","args":{"argv":["schema","collection","list"]}})
        );
        assert!(result["error"]
            .as_str()
            .unwrap()
            .contains("config datastore get"));
    }
}

#[nuclei::test]
async fn wildcard_mixed_with_fields_is_rejected_with_hint() {
    let node = seeded_node().await;
    let tool = query_tool(node, CollectionScope::all());

    let find_help = query_help(Some("find"), false, false).expect("find help");
    assert!(
        find_help.contains("\"*\"") && find_help.contains("argv:[\"query\",\"fields\"]"),
        "{find_help}"
    );

    for bad_fields in [
        vec!["request_id".to_string(), "*".to_string()],
        vec!["*".to_string()],
    ] {
        let err = DefraQueryTool::call_query(
            &tool,
            QueryParams {
                argv: vec!["find".to_string()],
                collection: Some("AgentRequest".to_string()),
                options: serde_json::from_value(json!({"fields": bad_fields})).unwrap(),
            },
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .expect_err("wildcard in find options.fields must fail");
        let parsed: serde_json::Value = serde_json::from_str(&err.to_string()).unwrap();
        let message = parsed["error"].as_str().unwrap();
        assert!(
            message.contains("[\"*\"]") && message.contains("must be the only entry"),
            "{parsed}"
        );
        assert_eq!(
            parsed["recovery"],
            json!({"tool": "db", "args": {"argv": ["query", "fields"], "options": {"collection": "AgentRequest"}}}),
            "{parsed}"
        );
        let replayed = Tool::call(
            &DbTool::for_query(tool.clone()),
            serde_json::from_value(parsed["recovery"]["args"].clone()).unwrap(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .expect("wildcard recovery call must replay cleanly");
        let discovered: serde_json::Value = serde_json::from_str(&replayed).unwrap();
        assert_eq!(discovered["collection"], "AgentRequest");
        assert_eq!(discovered["discovery"], true);
        assert!(discovered["fields"]
            .as_array()
            .is_some_and(|f| !f.is_empty()));
    }

    for bad_value in [json!(null), json!("*")] {
        let err = DefraQueryTool::call_query(
            &tool,
            QueryParams {
                argv: vec!["find".to_string()],
                collection: Some("AgentRequest".to_string()),
                options: serde_json::from_value(json!({"fields": bad_value})).unwrap(),
            },
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .expect_err("null or bare wildcard options.fields must fail with guided recovery");
        let parsed: serde_json::Value = serde_json::from_str(&err.to_string()).unwrap();
        assert_eq!(
            parsed["recovery"],
            json!({"tool": "db", "args": {"argv": ["query", "fields"], "options": {"collection": "AgentRequest"}}}),
            "bad_value={bad_value}: {parsed}"
        );
        let replayed = Tool::call(
            &DbTool::for_query(tool.clone()),
            serde_json::from_value(parsed["recovery"]["args"].clone()).unwrap(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .expect("null/wildcard recovery call must replay cleanly");
        let discovered: serde_json::Value = serde_json::from_str(&replayed).unwrap();
        assert_eq!(discovered["collection"], "AgentRequest");
        assert_eq!(discovered["discovery"], true);
    }
}

#[nuclei::test]
async fn count_is_filtered_total_and_find_is_a_stable_page() {
    let node = Arc::new(
        gents_store::test_support::node_builder()
            .build()
            .await
            .unwrap(),
    );
    node.add_collection("type Ticket { name: String priority: Int status: String }")
        .await
        .unwrap();
    for n in 0..73 {
        gents_store::config_client::ConfigAccess::write_local(&node,"seed_query_count",&format!("mutation {{ create_Ticket(input:{{name:\"T{n:03}\",priority:{n},status:\"open\"}}){{_docID}} }}")).await.unwrap();
    }
    let tool = query_tool(
        node.clone(),
        CollectionScope::restricted(vec!["Ticket".into()]),
    );
    let count:QueryParams=serde_json::from_value(json!({"argv":["count"],"collection":"Ticket","options":{"filter":{"status":{"_eq":"open"}}}})).unwrap();
    let result: serde_json::Value = serde_json::from_str(
        &DefraQueryTool::call_query(&tool, count, &gents_loop::tool::ToolCallEnvelope::default())
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(result["total_count"], 73);
    let find:QueryParams=serde_json::from_value(json!({"argv":["find"],"collection":"Ticket","options":{"fields":["name","priority"],"order":[{"priority":"ASC"}],"offset":5,"limit":5}})).unwrap();
    let result: serde_json::Value = serde_json::from_str(
        &DefraQueryTool::call_query(&tool, find, &gents_loop::tool::ToolCallEnvelope::default())
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(result["returned_count"], 5);
    assert_eq!(result["results"][0]["name"], "T005");
    assert_eq!(result["results"][4]["name"], "T009");
    assert!(result.get("count").is_none());
    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn equal_collection_grants_read_only_the_bound_principals_acp_rows() {
    let keys = tempfile::tempdir().unwrap();
    let alice =
        gents_store::identity::KeyIdentity::load_or_create(keys.path().join("alice.key"), None)
            .unwrap();
    let alice_node_did = gents_store::identity::NodeIdentity::did(&alice).to_owned();
    let alice_agent = gents_store::identity::resolve_agent_identity(
        &alice,
        &gents_store::identity::provision_agent_identity(&alice).unwrap(),
    )
    .unwrap();
    let bob_agent = gents_store::identity::resolve_agent_identity(
        &alice,
        &gents_store::identity::provision_agent_identity(&alice).unwrap(),
    )
    .unwrap();
    let alice_did = gents_store::identity::NodeIdentity::did(&*alice_agent).to_owned();
    let bob_did = gents_store::identity::NodeIdentity::did(&*bob_agent).to_owned();
    let node = Arc::new(
        defra_node::Node::builder()
            .with_node_identity_did(alice_node_did.clone())
            .build()
            .await
            .unwrap(),
    );
    let policy = node
        .add_dac_policy_as(
            &defra_core::RequestContext::default().with_identity(Some(alice_node_did.clone())),
            "name: Private query rows\nresources:\n  - name: records\n    relations:\n      - name: reader\n    permissions:\n      - name: read\n        expr: reader\n      - name: update\n      - name: delete\n",
        )
        .await
        .unwrap();
    node.add_collection(&gents_protocol::schemas::HomePolicyIds::node_store().render(&format!(
        "type PrivateRecord @policy(id: \"{}\", resource: \"records\") {{ label: String @fulltext }}",
        gents_store::graphql::escape_graphql_string(&policy)
    )))
    .await
    .unwrap();
    for (agent, label) in [(&alice_agent, "Alice-only"), (&bob_agent, "Bob-only")] {
        let mutation = format!(
            "mutation {{ add_PrivateRecord(input: {{label: \"{}\"}}) {{_docID}} }}",
            gents_store::graphql::escape_graphql_string(label)
        );
        let access = gents_store::config_client::ConfigAccess::local_managed_agent(
            node.clone(),
            ::identity::Did::new(gents_store::identity::NodeIdentity::did(&**agent)).unwrap(),
            agent.as_ref(),
        )
        .unwrap();
        access
            .transact_write("seed_private_query", |txn| {
                let mutation = &mutation;
                Box::pin(async move { txn.execute(mutation).await })
            })
            .await
            .unwrap();
    }
    let mut ids = rapidhash::RapidHashMap::default();
    for (did, label) in [(&alice_did, "Alice-only"), (&bob_did, "Bob-only")] {
        let rows = gents_store::config_client::ConfigAccess::local_as(
            node.clone(),
            ::identity::Did::new(did.as_str()).unwrap(),
        )
        .transact_readonly("test.private_field_ids", |txn| {
            Box::pin(async move { txn.execute("{PrivateRecord {_docID label}}").await })
        })
        .await
        .unwrap();
        ids.insert(
            label,
            rows["data"]["PrivateRecord"][0]["_docID"]
                .as_str()
                .unwrap()
                .to_owned(),
        );
    }
    for (did, label, hidden) in [
        (alice_did, "Alice-only", "Bob-only"),
        (bob_did, "Bob-only", "Alice-only"),
    ] {
        let tool = DefraQueryTool::new(
            node.clone(),
            CollectionScope::restricted(vec!["PrivateRecord".into()]),
            ::identity::Did::new(did.clone()).unwrap(),
        );
        let find: QueryParams = serde_json::from_value(
            json!({"argv":["find"],"collection":"PrivateRecord","options":{"fields":["label"]}}),
        )
        .unwrap();
        let result: Value = serde_json::from_str(
            &DefraQueryTool::call_query(
                &tool,
                find,
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .unwrap(),
        )
        .unwrap();
        assert_eq!(result["returned_count"], 1);
        assert_eq!(result["results"][0]["label"], label);
        for (target, permitted) in [(label, true), (hidden, false)] {
            let request: QueryParams=serde_json::from_value(json!({"argv":["find"],"collection":"PrivateRecord","options":{"fields":["label"],"filter":{"_or":[{"label":{"_eq":label}},{"label":{"_eq":hidden}}]},"field_page":{"doc_id":ids[target],"field":"label"}}})).unwrap();
            let read = DefraQueryTool::call_query(
                &tool,
                request,
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await;
            assert_eq!(read.is_ok(), permitted);
            if permitted {
                let value: Value = serde_json::from_str(&read.unwrap()).unwrap();
                assert_eq!(value["field_page"]["text"], label);
            }
        }
        let search: QueryParams = serde_json::from_value(json!({"argv":["search"],"collection":"PrivateRecord","options":{"fields":["label"],"search_fields":["label"],"text":label,"limit":10}})).unwrap();
        let result: Value = serde_json::from_str(
            &DefraQueryTool::call_query(
                &tool,
                search,
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .unwrap(),
        )
        .unwrap();
        assert_eq!(result["returned_count"], 1);
        assert_eq!(result["results"][0]["label"], label);
        assert!(result["results"][0]["_score"].as_f64().unwrap() > 0.0);
        assert_eq!(result["ranking"], "bm25");

        let bounded = BoundedQueryTool::new(
            gents_store::config_client::ConfigAccess::local(node.clone()),
            gents_documents::QueryToolDecl {
                tool_name: "private_records".into(),
                collection: "PrivateRecord".into(),
                description: String::new(),
                fields: vec!["label".into()],
                filter_fields: vec![],
            },
        )
        .with_actor(::identity::Did::new(did).unwrap());
        let result: Value = serde_json::from_str(
            &Tool::call(
                &bounded,
                super::bounded::BoundedQueryParams(serde_json::Map::new()),
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .unwrap(),
        )
        .unwrap();
        assert_eq!(result["results"].as_array().unwrap().len(), 1);
        assert_eq!(result["results"][0]["label"], label);

        let count: QueryParams = serde_json::from_value(json!({"argv":["count"],"collection":"PrivateRecord","options":{"filter":{"label":{"_eq":hidden}}}})).unwrap();
        let result: Value = serde_json::from_str(
            &DefraQueryTool::call_query(
                &tool,
                count,
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .unwrap(),
        )
        .unwrap();
        assert_eq!(result["total_count"], 0);
    }
    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn explain_preserves_native_plan_and_requires_explicit_execution() {
    let node = Arc::new(
        gents_store::test_support::node_builder()
            .build()
            .await
            .unwrap(),
    );
    node.add_collection("type PlanTicket { reference: String status: String @index }")
        .await
        .unwrap();
    gents_store::config_client::ConfigAccess::write_local(
        &node,
        "seed_plan",
        r#"mutation { add_PlanTicket(input:{reference:"P1",status:"open"}){_docID} }"#,
    )
    .await
    .unwrap();
    let access = gents_store::config_client::ConfigAccess::local(node.clone());
    let scope = CollectionScope::restricted(vec!["PlanTicket".into()]);
    let args: QueryParams = serde_json::from_value(json!({"argv":["explain"],"collection":"PlanTicket","options":{"fields":["reference"],"filter":{"status":{"_eq":"closed"}},"limit":5}})).unwrap();
    let result = execute_command(&access, &args, &scope).await.unwrap();
    let params = DefraQueryParams {
        collection: "PlanTicket".into(),
        fields: vec!["reference".into()],
        filter: args.options.get("filter").cloned(),
        limit: Some(5),
    };
    let rendered = build_paged_query(&params, &scope, None, 0).unwrap();
    let native = access
        .execute(&format!("query @explain(type: simple) {rendered}"))
        .await
        .unwrap();
    assert_eq!(result["plan"], native["data"]["explain"]);
    assert_eq!(result["mode"], "simple");
    assert!(result["plan"].get("executionSuccess").is_none());
    assert!(result["plan"].to_string().contains("indexName"));
    node.add_collection("type PlainTicket { reference: String status: String }")
        .await
        .unwrap();
    let plain_scope = CollectionScope::restricted(vec!["PlainTicket".into()]);
    let mut plain = args.clone();
    plain.collection = Some("PlainTicket".into());
    let full_scan = execute_command(&access, &plain, &plain_scope)
        .await
        .unwrap();
    assert!(full_scan["plan"].to_string().contains("scanNode"));
    assert!(!full_scan["plan"].to_string().contains("indexName"));
    assert!(full_scan["findings"].to_string().contains("no indexName"));
    let mut bad_field = args.clone();
    bad_field
        .options
        .insert("fields".into(), json!(["shipment_reference"]));
    let error = execute_command(&access, &bad_field, &scope)
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("reference"));
    let mut execute = args.clone();
    execute.options.insert("mode".into(), json!("execute"));
    let executed = execute_command(&access, &execute, &scope).await.unwrap();
    assert_eq!(executed["plan"]["executionSuccess"], true);
    assert!(executed["plan"].get("planExecutions").is_some());
    let mut invalid = args.clone();
    invalid.options.insert("mode".into(), json!("debug"));
    assert!(execute_command(&access, &invalid, &scope)
        .await
        .unwrap_err()
        .to_string()
        .contains("simple or execute"));
    invalid.collection = Some("OAuthCredential".into());
    assert!(execute_command(&access, &invalid, &CollectionScope::all())
        .await
        .is_err());
    invalid.collection = Some("EvalVerdict".into());
    assert!(execute_command(&access, &invalid, &CollectionScope::all())
        .await
        .is_err());
    invalid.collection = Some("OtherTicket".into());
    assert!(execute_command(&access, &invalid, &scope).await.is_err());
    let persisted = access
        .execute("{ PlanTicket { reference status } }")
        .await
        .unwrap();
    assert_eq!(persisted["data"]["PlanTicket"][0]["status"], "open");
    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn a_write_verb_is_sent_to_the_write_tool_and_its_grant() {
    let node = seeded_node().await;
    for holds_tools in [true, false] {
        let tool =
            query_tool(Arc::clone(&node), CollectionScope::all()).with_tools_category(holds_tools);
        for verb in [
            "write", "create", "insert", "update", "delete", "mutate", "add",
        ] {
            let params: QueryParams = serde_json::from_value(
                json!({"argv":[verb],"collection":"Board","options":{"input":{"title":"x"}}}),
            )
            .unwrap();
            let error = DefraQueryTool::call_query(
                &tool,
                params,
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .expect_err("query has no write verb")
            .to_string();
            let error: serde_json::Value = serde_json::from_str(&error).expect(&error);
            assert!(
                error["error"]
                    .as_str()
                    .unwrap()
                    .contains("Writes go through db mutate"),
                "{verb}: {error}"
            );
            let recovery = &error["recovery"];
            assert!(
                recovery["how"]
                    .as_str()
                    .unwrap()
                    .contains("cannot be self-widened")
                    && recovery["how"].as_str().unwrap().contains("Board"),
                "{verb}: {error}"
            );
            assert!(recovery.get("next_call").is_none(), "{verb}: {error}");
        }
    }
}

#[nuclei::test]
async fn find_signer_names_who_wrote_a_document_not_who_it_claims() {
    let keys = tempfile::tempdir().unwrap();
    let node_key =
        gents_store::identity::KeyIdentity::load_or_create(keys.path().join("node.key"), None)
            .unwrap();
    let agent = || {
        gents_store::identity::resolve_agent_identity(
            &node_key,
            &gents_store::identity::provision_agent_identity(&node_key).unwrap(),
        )
        .unwrap()
    };
    let (alice, bob) = (agent(), agent());
    let did = |a: &dyn gents_store::identity::NodeIdentity| {
        gents_store::identity::NodeIdentity::did(a).to_owned()
    };
    let (alice_did, bob_did) = (did(&*alice), did(&*bob));
    let node = Arc::new(
        defra_node::Node::builder()
            .with_node_identity_did(gents_store::identity::NodeIdentity::did(&node_key).to_owned())
            .build()
            .await
            .unwrap(),
    );
    node.add_collection("type Order { login: String }")
        .await
        .unwrap();
    let write = |who: &std::sync::Arc<dyn gents_store::identity::NodeIdentity>,
                 mutation: String| {
        let access = gents_store::config_client::ConfigAccess::local_managed_agent(
            node.clone(),
            ::identity::Did::new(gents_store::identity::NodeIdentity::did(&**who)).unwrap(),
            who.as_ref(),
        )
        .unwrap();
        async move {
            access
                .transact_write("seed_signed_order", |txn| {
                    let mutation = &mutation;
                    Box::pin(async move { txn.execute(mutation).await })
                })
                .await
                .unwrap()
        }
    };
    // Alice writes an order that claims to be bob's.
    let forged = write(
        &alice,
        r#"mutation { add_Order(input: {login: "bob"}) {_docID} }"#.into(),
    )
    .await;
    let forged_id = forged["data"]["add_Order"][0]["_docID"]
        .as_str()
        .unwrap()
        .to_owned();
    // Bob writes his own, then edits alice's.
    let own = write(
        &bob,
        r#"mutation { add_Order(input: {login: "bob"}) {_docID} }"#.into(),
    )
    .await;
    let own_id = own["data"]["add_Order"][0]["_docID"]
        .as_str()
        .unwrap()
        .to_owned();
    let update = |id: &str, login: &str| {
        format!(
            r#"mutation {{ update_Order(docID: "{id}", input: {{login: "{login}"}}) {{_docID}} }}"#
        )
    };
    write(&bob, update(&forged_id, "bob!")).await;
    // Alice edits bob's order in between, then bob edits it again: created and
    // latest both name bob, so only writers shows alice's edit.
    write(&alice, update(&own_id, "alice")).await;
    write(&bob, update(&own_id, "bob")).await;

    let tool = query_tool(
        node.clone(),
        CollectionScope::restricted(vec!["Order".into()]),
    );
    let find: QueryParams = serde_json::from_value(
        json!({"argv":["find"],"collection":"Order","options":{"fields":["login"],"signer":true}}),
    )
    .unwrap();
    let result: Value = serde_json::from_str(
        &DefraQueryTool::call_query(&tool, find, &gents_loop::tool::ToolCallEnvelope::default())
            .await
            .unwrap(),
    )
    .unwrap();
    let mut signers = result["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            assert!(
                row.get("_docID").is_none(),
                "unselected _docID stays hidden"
            );
            assert_eq!(row["_signer"]["unsigned"], false);
            let writers: std::collections::BTreeSet<String> =
                serde_json::from_value(row["_signer"]["writers"].clone()).unwrap();
            (
                row["login"].as_str().unwrap().to_owned(),
                row["_signer"]["created"].as_str().unwrap().to_owned(),
                row["_signer"]["latest"].as_str().unwrap().to_owned(),
                writers,
            )
        })
        .collect::<Vec<_>>();
    signers.sort();
    let both = std::collections::BTreeSet::from([alice_did.clone(), bob_did.clone()]);
    assert_eq!(
        signers,
        vec![
            // Bob's own order, edited by alice in between.
            ("bob".into(), bob_did.clone(), bob_did.clone(), both.clone()),
            // Alice's forged order, edited by bob.
            ("bob!".into(), alice_did.clone(), bob_did.clone(), both),
        ]
    );

    let bad: QueryParams = serde_json::from_value(
        json!({"argv":["find"],"collection":"Order","options":{"fields":["login"],"signer":"yes"}}),
    )
    .unwrap();
    let error =
        DefraQueryTool::call_query(&tool, bad, &gents_loop::tool::ToolCallEnvelope::default())
            .await
            .unwrap_err();
    assert!(format!("{error:#}").contains("signer must be true or false"));

    let paged: QueryParams = serde_json::from_value(json!({"argv":["find"],"collection":"Order","options":{"fields":["login"],"signer":true,"field_page":{"doc_id":own_id,"field":"login","offset_bytes":0}}}))
    .unwrap();
    let error =
        DefraQueryTool::call_query(&tool, paged, &gents_loop::tool::ToolCallEnvelope::default())
            .await
            .unwrap_err();
    assert!(
        format!("{error:#}").contains("field_page cannot combine with signer"),
        "a field page never silently drops the requested _signer: {error:#}"
    );
}

async fn run_query(tool: &DefraQueryTool, args: Value) -> std::result::Result<Value, Value> {
    let is_db = args
        .get("argv")
        .and_then(Value::as_array)
        .is_some_and(|argv| {
            argv.first().and_then(Value::as_str) == Some("query")
                || (argv.first().and_then(Value::as_str) == Some("help")
                    && argv.get(1).and_then(Value::as_str) == Some("query"))
        });
    let outcome = if is_db {
        Tool::call(
            &DbTool::for_query(tool.clone()),
            serde_json::from_value(args).unwrap(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .map_err(|error| error.to_string())
    } else {
        DefraQueryTool::call_query(
            tool,
            serde_json::from_value(args).unwrap(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .map_err(|error| error.to_string())
    };
    match outcome {
        Ok(text) => Ok(serde_json::from_str(&text).unwrap()),
        Err(error) => Err(serde_json::from_str(&error).unwrap()),
    }
}

#[nuclei::test]
async fn relationship_selections_follow_grants_and_acp() {
    let keys = tempfile::tempdir().unwrap();
    let owner =
        gents_store::identity::KeyIdentity::load_or_create(keys.path().join("owner.key"), None)
            .unwrap();
    let node_did = gents_store::identity::NodeIdentity::did(&owner).to_owned();
    let agents: Vec<_> = (0..2)
        .map(|_| {
            gents_store::identity::resolve_agent_identity(
                &owner,
                &gents_store::identity::provision_agent_identity(&owner).unwrap(),
            )
            .unwrap()
        })
        .collect();
    let node = Arc::new(
        defra_node::Node::builder()
            .with_node_identity_did(node_did.clone())
            .build()
            .await
            .unwrap(),
    );
    let policy = node
        .add_dac_policy_as(
            &defra_core::RequestContext::default().with_identity(Some(node_did.clone())),
            "name: Private related rows\nresources:\n  - name: records\n    relations:\n      - name: reader\n    permissions:\n      - name: read\n        expr: reader\n      - name: update\n      - name: delete\n",
        )
        .await
        .unwrap();
    node.add_collection(&gents_protocol::schemas::HomePolicyIds::node_store().render(&format!(
        "type LinkedRecord @policy(id: \"{}\", resource: \"records\") {{ label: String notes: [RecordNote] }} type RecordNote {{ text: String record: LinkedRecord }}",
        gents_store::graphql::escape_graphql_string(&policy)
    )))
    .await
    .unwrap();
    let mut ids = Vec::new();
    for (agent, label) in agents.iter().zip(["Mine", "Theirs"]) {
        let did = ::identity::Did::new(gents_store::identity::NodeIdentity::did(&**agent)).unwrap();
        let access = gents_store::config_client::ConfigAccess::local_managed_agent(
            node.clone(),
            did.clone(),
            agent.as_ref(),
        )
        .unwrap();
        let mutation =
            format!("mutation {{ add_LinkedRecord(input: {{label: \"{label}\"}}) {{_docID}} }}");
        let created = access
            .transact_write("seed_linked_record", |txn| {
                let mutation = &mutation;
                Box::pin(async move { txn.execute(mutation).await })
            })
            .await
            .unwrap();
        ids.push(
            created["data"]["add_LinkedRecord"][0]["_docID"]
                .as_str()
                .unwrap()
                .to_owned(),
        );
    }
    let mut notes = vec![
        ("about-mine".to_owned(), &ids[0]),
        ("about-theirs".to_owned(), &ids[1]),
    ];
    notes.extend((0..21).map(|n| (format!("more-{n:02}"), &ids[0])));
    for (text, record) in &notes {
        gents_store::config_client::ConfigAccess::write_local(
            &node,
            "seed_record_note",
            &format!("mutation {{ add_RecordNote(input: {{text: \"{text}\", record: \"{record}\"}}) {{_docID}} }}"),
        )
        .await
        .unwrap();
    }
    let reader =
        ::identity::Did::new(gents_store::identity::NodeIdentity::did(&*agents[0])).unwrap();
    let granted = DefraQueryTool::new(
        node.clone(),
        CollectionScope::restricted(vec!["RecordNote".into(), "LinkedRecord".into()]),
        reader.clone(),
    );
    let about = json!({"text":{"_in":["about-mine","about-theirs"]}});
    let linked = run_query(&granted, json!({"argv":["find"],"collection":"RecordNote","options":{"fields":["text","record.label","record._docID"],"filter":about,"order":[{"text":"ASC"}]}})).await.unwrap();
    assert_eq!(
        linked["results"],
        json!([
            {"text":"about-mine","record":{"label":"Mine","_docID":ids[0]}},
            {"text":"about-theirs","record":null},
        ])
    );
    let many = run_query(&granted, json!({"argv":["find"],"collection":"LinkedRecord","options":{"fields":["label","notes.text"]}})).await.unwrap();
    assert_eq!(many["returned_count"], 1);
    assert_eq!(many["results"][0]["label"], "Mine");
    assert_eq!(many["results"][0]["notes"].as_array().unwrap().len(), 20);
    assert_eq!(
        many["truncated_relations"],
        json!([{"row":0,"relation":"notes","shown":20}])
    );
    let across = run_query(&granted, json!({"argv":["find"],"collection":"RecordNote","options":{"fields":["text"],"filter":{"record":{"label":{"_eq":"Mine"}}}}})).await.unwrap();
    assert_eq!(across["returned_count"], 22);
    let unselected = run_query(&granted, json!({"argv":["find"],"collection":"RecordNote","options":{"fields":["text"],"filter":{"record":{"label":{"_eq":"Theirs"}}}}})).await.unwrap();
    assert_eq!(
        unselected["results"],
        json!([]),
        "a filter on an unreadable relation cannot reveal whether it matches"
    );
    for (fields, expected, next) in [
        (
            json!(["record"]),
            "select its fields as record.FIELD",
            json!({"argv":["query","fields"],"options":{"collection":"LinkedRecord"}}),
        ),
        (
            json!(["text.size"]),
            "is a value, not a relationship",
            json!({"argv":["query","fields"],"options":{"collection":"RecordNote"}}),
        ),
        (
            json!(["record.notes.text"]),
            "crosses more than one relationship",
            json!({"argv":["query","fields"],"options":{"collection":"RecordNote"}}),
        ),
        (
            json!(["record.lable"]),
            "did you mean \"label\"",
            json!({"argv":["query","fields"],"options":{"collection":"LinkedRecord"}}),
        ),
    ] {
        let refused = run_query(
            &granted,
            json!({"argv":["find"],"collection":"RecordNote","options":{"fields":fields}}),
        )
        .await
        .unwrap_err();
        assert!(
            refused["error"].as_str().unwrap().contains(expected),
            "{refused}"
        );
        assert_eq!(refused["recovery"]["args"], next, "{refused}");
    }
    let narrow = DefraQueryTool::new(
        node.clone(),
        CollectionScope::restricted(vec!["RecordNote".into()]),
        reader,
    );
    for options in [
        json!({"fields":["text","record.label"]}),
        json!({"fields":["text"],"filter":{"record":{"label":{"_eq":"Mine"}}}}),
    ] {
        let refused = run_query(
            &narrow,
            json!({"argv":["find"],"collection":"RecordNote","options":options}),
        )
        .await
        .unwrap_err();
        assert!(
            refused["error"]
                .as_str()
                .unwrap()
                .contains("not within the allowed query scope"),
            "{refused}"
        );
    }
    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn vector_search_ranks_by_the_fields_index_metric() {
    let node = Arc::new(
        gents_store::test_support::node_builder()
            .build()
            .await
            .unwrap(),
    );
    node.add_collection("type CatalogItem { sku: String coordinates: [Float32!] @index(vector: {dimensions: 3, flat: {metric: EUCLIDEAN}}) }")
        .await
        .unwrap();
    for (sku, coordinates) in [("a", "[0, 0, 0]"), ("b", "[1, 1, 1]"), ("c", "[5, 5, 5]")] {
        gents_store::config_client::ConfigAccess::write_local(
            &node,
            "seed_vector_search",
            &format!("mutation {{ add_CatalogItem(input: {{sku: \"{sku}\", coordinates: {coordinates}}}) {{_docID}} }}"),
        )
        .await
        .unwrap();
    }
    let tool = query_tool(
        node.clone(),
        CollectionScope::restricted(vec!["CatalogItem".into()]),
    );
    let base = json!({"argv":["search"],"collection":"CatalogItem","options":{"fields":["sku"],"vector_field":"coordinates","vector":[4, 4, 4],"limit":2}});
    let nearest = run_query(&tool, base.clone()).await.unwrap();
    assert_eq!(nearest["ranking"], "similarity");
    assert_eq!(nearest["results"][0]["sku"], "c");
    assert_eq!(nearest["results"][1]["sku"], "b");
    assert!(
        nearest["results"][0]["_score"].as_f64().unwrap()
            > nearest["results"][1]["_score"].as_f64().unwrap()
    );
    assert!(nearest["results"][0].get("_docID").is_none());
    let mut filtered = base.clone();
    filtered["options"]["filter"] = json!({"sku":{"_neq":"c"}});
    let filtered = run_query(&tool, filtered).await.unwrap();
    assert_eq!(filtered["results"][0]["sku"], "b");
    assert_eq!(filtered["results"][1]["sku"], "a");
    for (key, value, expected) in [
        ("text", json!("crate"), "give exactly one"),
        ("vector_field", json!("sku"), "numeric list field"),
        ("vector", json!([]), "nonempty array of numbers"),
        ("vector", json!([4, 4]), "same length"),
    ] {
        let mut args = base.clone();
        args["options"][key] = value;
        let refused = run_query(&tool, args).await.unwrap_err();
        assert!(
            refused["error"].as_str().unwrap().contains(expected),
            "{key}: {refused}"
        );
    }
    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn definition_documents_verb_only_argv_and_option_properties() {
    let node = Arc::new(
        gents_store::test_support::node_builder()
            .build()
            .await
            .unwrap(),
    );
    let tool = DbTool::for_query(query_tool(node.clone(), CollectionScope::all()));
    let def = Tool::definition(&tool, String::new()).await;

    assert_eq!(def.name, "db");
    assert!(
        def.description.contains("query") && def.description.contains("help"),
        "{}",
        def.description
    );
    let props = &def.parameters["properties"];
    let argv_desc = props["argv"]["description"].as_str().unwrap();
    assert!(argv_desc.contains("query"), "{argv_desc}");
    assert!(argv_desc.contains("help"), "{argv_desc}");

    assert_eq!(props["options"]["type"], "object");
    assert_eq!(props["options"]["additionalProperties"], true);
    let options_desc = props["options"]["description"].as_str().unwrap();
    assert!(options_desc.contains("help"), "{options_desc}");

    let all_help = ["find", "search", "explain", "count", "field_page", "signer"]
        .into_iter()
        .map(|verb| query_help(Some(verb), false, false).unwrap())
        .collect::<Vec<_>>()
        .join("\n");
    let restricted_overview = query_help(None, false, false).unwrap();
    assert!(!restricted_overview.contains("config"));
    assert!(!restricted_overview.contains("schema"));
    assert!(!query_help(Some("search"), false, false)
        .unwrap()
        .contains("schema"));
    let full_overview = query_help(None, true, true).unwrap();
    assert!(full_overview.contains("config") && full_overview.contains("db schema"));
    assert!(query_help(Some("search"), true, false)
        .unwrap()
        .contains("schema"));
    for key in [
        "fields",
        "filter",
        "limit",
        "offset",
        "order",
        "text",
        "search_fields",
        "vector_field",
        "vector",
        "mode",
        "field_page",
        "signer",
    ] {
        assert!(
            all_help.contains(key),
            "query help must document options.{key}"
        );
    }
    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn find_with_explain_option_returns_executable_explain_recovery() {
    let node = Arc::new(
        gents_store::test_support::node_builder()
            .build()
            .await
            .unwrap(),
    );
    node.add_collection("type DeliveryAudit { reference: String status: String priority: Int }")
        .await
        .unwrap();
    gents_store::config_client::ConfigAccess::write_local(
        &node,
        "seed_explain_recovery",
        r#"mutation { add_DeliveryAudit(input: {reference: "Q-01", status: "queued", priority: 1}) {_docID} }"#,
    )
    .await
    .unwrap();
    let tool = query_tool(
        node.clone(),
        CollectionScope::restricted(vec!["DeliveryAudit".into()]),
    );

    let root_help = run_query(&tool, json!({"argv": ["help"]})).await.unwrap();
    assert!(
        root_help["help"]
            .as_str()
            .unwrap()
            .contains("explain inspects a native plan"),
        "{root_help}"
    );

    let err = run_query(
        &tool,
        json!({
            "argv": ["find"],
            "collection": "DeliveryAudit",
            "options": {
                "fields": ["reference", "status"],
                "filter": {"status": {"_eq": "delivered"}},
                "limit": 5,
                "explain": {"mode": "execute"}
            }
        }),
    )
    .await
    .unwrap_err();
    assert!(
        err["error"]
            .as_str()
            .unwrap()
            .contains("argv:[\"query\",\"explain\"]"),
        "{err}"
    );
    assert_eq!(
        err["recovery"],
        json!({
            "tool": "db",
            "args": {
                "argv": ["query", "explain"],
                "options": {
                    "collection": "DeliveryAudit",
                    "fields": ["reference", "status"],
                    "filter": {"status": {"_eq": "delivered"}},
                    "limit": 5,
                    "mode": "execute"
                }
            }
        })
    );
    let recovered = run_query(&tool, err["recovery"]["args"].clone())
        .await
        .unwrap();
    assert_eq!(recovered["mode"], "execute");
    assert_eq!(recovered["plan"]["executionSuccess"], true);

    // find with options.explain: true and a find-only option drops find-only options
    // and keeps default simple mode (never defaults to execute).
    let err = run_query(
        &tool,
        json!({
            "argv": ["find"],
            "collection": "DeliveryAudit",
            "options": {
                "fields": ["reference"],
                "limit": 5,
                "signer": true,
                "explain": true
            }
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(err["recovery"]["args"]["argv"], json!(["query", "explain"]));
    assert!(err["recovery"]["args"]["options"].get("explain").is_none());
    assert!(err["recovery"]["args"]["options"].get("signer").is_none());
    assert!(err["recovery"]["args"]["options"].get("mode").is_none());
    let recovered = run_query(&tool, err["recovery"]["args"].clone())
        .await
        .unwrap();
    assert_eq!(recovered["mode"], "simple");
    assert!(recovered["plan"].get("executionSuccess").is_none());

    // find with options.explain: {type: "execute"}, "execute", and options.mode: "execute".
    for options in [
        json!({"fields": ["reference"], "explain": {"type": "execute"}}),
        json!({"fields": ["reference"], "explain": "execute"}),
        json!({"fields": ["reference"], "mode": "execute"}),
    ] {
        let err = run_query(
            &tool,
            json!({"argv": ["find"], "collection": "DeliveryAudit", "options": options}),
        )
        .await
        .unwrap_err();
        assert_eq!(err["recovery"]["args"]["argv"], json!(["query", "explain"]));
        assert_eq!(err["recovery"]["args"]["options"]["mode"], "execute");
        let recovered = run_query(&tool, err["recovery"]["args"].clone())
            .await
            .unwrap();
        assert_eq!(recovered["mode"], "execute");
    }

    // find with options.explain: false keeps find and removes explain.
    let err = run_query(
        &tool,
        json!({
            "argv": ["find"],
            "collection": "DeliveryAudit",
            "options": {"fields": ["reference"], "explain": false}
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(err["recovery"]["args"]["argv"], json!(["query", "find"]));
    assert!(err["recovery"]["args"]["options"].get("explain").is_none());
    let recovered = run_query(&tool, err["recovery"]["args"].clone())
        .await
        .unwrap();
    assert_eq!(recovered["returned_count"], 1);

    // explain with nested options.explain or options.type rewrites to options.mode.
    for (bad_key, bad_val, expected_mode) in [
        ("explain", json!({"mode": "execute"}), "execute"),
        ("type", json!("simple"), "simple"),
    ] {
        let mut opts = serde_json::Map::new();
        opts.insert("fields".into(), json!(["reference"]));
        opts.insert(bad_key.into(), bad_val);
        let err = run_query(
            &tool,
            json!({"argv": ["explain"], "collection": "DeliveryAudit", "options": opts}),
        )
        .await
        .unwrap_err();
        assert_eq!(err["recovery"]["args"]["options"]["mode"], expected_mode);
        let recovered = run_query(&tool, err["recovery"]["args"].clone())
            .await
            .unwrap();
        assert_eq!(recovered["mode"], expected_mode);
    }

    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn positional_collection_help_and_option_mistakes_return_actionable_recovery() {
    let node = Arc::new(
        gents_store::test_support::node_builder()
            .build()
            .await
            .unwrap(),
    );
    node.add_collection("type Reports { duty: String @fulltext rank: String }")
        .await
        .unwrap();
    gents_store::config_client::ConfigAccess::write_local(
        &node,
        "seed_ux_query",
        r#"mutation { add_Reports(input: {duty: "Coordinate crew duty", rank: "Captain"}) {_docID} }"#,
    )
    .await
    .unwrap();
    let tool = query_tool(
        node.clone(),
        CollectionScope::restricted(vec!["Reports".into()]),
    );

    let err = run_query(&tool, json!({"argv": ["fields", "Reports"]}))
        .await
        .unwrap_err();
    let msg = err["error"].as_str().unwrap();
    assert!(
        msg.contains("[\"query\", \"fields\"]") && msg.contains("options.collection"),
        "{err}"
    );
    assert_eq!(
        err["recovery"],
        json!({"tool": "db", "args": {"argv": ["query", "fields"], "options": {"collection": "Reports"}}})
    );
    let recovered = run_query(&tool, err["recovery"]["args"].clone())
        .await
        .unwrap();
    assert_eq!(recovered["collection"], "Reports");

    let err = run_query(
        &tool,
        json!({"argv": ["find", "Reports"], "options": {"fields": ["duty"]}}),
    )
    .await
    .unwrap_err();
    assert_eq!(
        err["recovery"],
        json!({"tool": "db", "args": {"argv": ["query", "find"], "options": {"collection": "Reports", "fields": ["duty"]}}})
    );
    let recovered = run_query(&tool, err["recovery"]["args"].clone())
        .await
        .unwrap();
    assert_eq!(recovered["returned_count"], 1);

    let err = run_query(&tool, json!({"argv": ["find", "Reports"]}))
        .await
        .unwrap_err();
    assert!(
        err["error"].as_str().unwrap().contains("options.fields"),
        "{err}"
    );
    assert_eq!(
        err["recovery"],
        json!({"tool": "db", "args": {"argv": ["query", "find"], "options": {"collection": "Reports"}}})
    );

    let err = run_query(&tool, json!({"argv": ["find"], "collection": "Reports"}))
        .await
        .unwrap_err();
    assert!(
        err["error"]
            .as_str()
            .unwrap()
            .contains("options.fields is required"),
        "{err}"
    );
    assert_eq!(
        err["recovery"],
        json!({"tool": "db", "args": {"argv": ["query", "fields"], "options": {"collection": "Reports"}}})
    );
    assert_eq!(
        run_query(&tool, err["recovery"]["args"].clone())
            .await
            .unwrap()["collection"],
        "Reports"
    );

    for help_args in [
        json!({"argv": ["help"], "collection": "Reports"}),
        json!({"argv": ["help", "find"], "collection": "Reports"}),
        json!({"argv": ["find", "--help"], "collection": "Reports", "options": {"fields": ["duty"]}}),
    ] {
        let ok = run_query(&tool, help_args.clone()).await.unwrap();
        assert!(
            ok["help"].as_str().is_some_and(|s| !s.is_empty()),
            "{help_args}: {ok}"
        );
    }
    let err = run_query(
        &tool,
        json!({"argv": ["help"], "options": {"fields": ["duty"]}}),
    )
    .await
    .unwrap_err();
    assert_eq!(
        err["recovery"],
        json!({"tool": "db", "args": {"argv": ["help", "query"]}})
    );

    let err = run_query(
        &tool,
        json!({"argv": ["search"], "collection": "Reports", "options": {"fields": ["duty"], "search_fields": ["duty"], "query": "crew duty"}}),
    )
    .await
    .unwrap_err();
    assert!(
        err["error"].as_str().unwrap().contains("options.text")
            && err["error"]
                .as_str()
                .unwrap()
                .contains("options.search_fields"),
        "{err}"
    );
    assert_eq!(err["recovery"]["args"]["options"]["text"], "crew duty");
    assert!(err["recovery"]["args"]["options"].get("query").is_none());
    let recovered = run_query(&tool, err["recovery"]["args"].clone())
        .await
        .unwrap();
    assert_eq!(recovered["ranking"], "bm25");

    let err = run_query(
        &tool,
        json!({"argv": ["search"], "collection": "Reports", "options": {"fields": ["duty"], "keywords": "crew"}}),
    )
    .await
    .unwrap_err();
    assert!(
        err["error"].as_str().unwrap().contains("options.text"),
        "{err}"
    );
    assert_eq!(
        err["recovery"],
        json!({"tool": "db", "args": {"argv": ["help", "query", "search"]}})
    );

    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn find_emits_next_offset_and_limit_note_on_cap_clamps_with_note_and_refuses_zero_limit() {
    let node = Arc::new(
        gents_store::test_support::node_builder()
            .build()
            .await
            .unwrap(),
    );
    node.add_collection("type PageItem { label: String }")
        .await
        .expect("add PageItem");
    for idx in 0..5 {
        gents_store::config_client::ConfigAccess::write_local(
            &node,
            "seed_page_item",
            &format!(
                "mutation {{ add_PageItem(input: {{ label: \"item-{idx}\" }}) {{ _docID }} }}"
            ),
        )
        .await
        .expect("seed PageItem");
    }
    let tool = query_tool(node.clone(), CollectionScope::all());

    // Zero limit is cleanly refused instead of silently clamped to 1.
    let zero_err = run_query(
        &tool,
        json!({"argv": ["find"], "collection": "PageItem", "options": {"fields": ["label"], "limit": 0}}),
    )
    .await
    .unwrap_err();
    assert!(
        zero_err["error"].as_str().unwrap().contains("at least 1"),
        "{zero_err}"
    );

    // Page hitting cap emits next_offset, effective limit, and limit_note.
    let page1 = run_query(
        &tool,
        json!({"argv": ["find"], "collection": "PageItem", "options": {"fields": ["label"], "limit": 2, "offset": 0}}),
    )
    .await
    .unwrap();
    assert_eq!(page1["returned_count"], 2);
    assert_eq!(page1["limit"], 2);
    assert_eq!(page1["next_offset"], 2);
    assert!(
        page1["limit_note"].as_str().unwrap().contains("offset: 2"),
        "{page1}"
    );

    // Final partial page below cap omits next_offset and limit_note.
    let page3 = run_query(
        &tool,
        json!({"argv": ["find"], "collection": "PageItem", "options": {"fields": ["label"], "limit": 2, "offset": 4}}),
    )
    .await
    .unwrap();
    assert_eq!(page3["returned_count"], 1);
    assert!(page3.get("next_offset").is_none(), "{page3}");
    assert!(page3.get("limit_note").is_none(), "{page3}");

    // Over-max limit clamps to 1000 and emits effective limit + limit_note.
    let clamped = run_query(
        &tool,
        json!({"argv": ["find"], "collection": "PageItem", "options": {"fields": ["label"], "limit": 5000}}),
    )
    .await
    .unwrap();
    assert_eq!(clamped["returned_count"], 5);
    assert_eq!(clamped["limit"], 1000);
    assert!(clamped.get("next_offset").is_none(), "{clamped}");
    assert!(
        clamped["limit_note"]
            .as_str()
            .unwrap()
            .contains("clamped to 1000"),
        "{clamped}"
    );

    // count with fields/limit removes unsupported options in next_call.
    let count_fields = run_query(
        &tool,
        json!({"argv": ["count"], "collection": "PageItem", "options": {"fields": ["label"], "limit": 5, "filter": {"label": {"_eq": "item-0"}}}}),
    )
    .await
    .unwrap_err();
    assert_eq!(
        count_fields["recovery"],
        json!({
            "tool": "db",
            "args": {
                "argv": ["query", "count"],
                "options": {
                    "collection": "PageItem",
                    "filter": {"label": {"_eq": "item-0"}}
                }
            }
        })
    );
    let counted = run_query(&tool, count_fields["recovery"]["args"].clone())
        .await
        .unwrap();
    assert_eq!(counted["total_count"], 1);

    // sort rewrites to order; pages explains limit/offset/field_page.
    let sort_err = run_query(
        &tool,
        json!({"argv": ["find"], "collection": "PageItem", "options": {"fields": ["label"], "sort": [{"label": "DESC"}]}}),
    )
    .await
    .unwrap_err();
    assert_eq!(
        sort_err["recovery"]["args"]["options"]["order"],
        json!([{"label": "DESC"}])
    );
    let sorted = run_query(&tool, sort_err["recovery"]["args"].clone())
        .await
        .unwrap();
    assert_eq!(sorted["results"][0]["label"], "item-4");

    let pages_err = run_query(
        &tool,
        json!({"argv": ["find"], "collection": "PageItem", "options": {"fields": ["label"], "pages": 1}}),
    )
    .await
    .unwrap_err();
    assert!(
        pages_err["error"].as_str().unwrap().contains("field_page"),
        "{pages_err}"
    );

    // CLI flags or extra argv tokens give actionable guidance; schema-less discovery omits schema command.
    let flag_err = run_query(
        &tool,
        json!({"argv": ["find", "--fields", "label"], "collection": "PageItem"}),
    )
    .await
    .unwrap_err();
    assert!(
        flag_err["error"].as_str().unwrap().contains("options"),
        "{flag_err}"
    );
    let default_tool = query_tool(node.clone(), CollectionScope::all());
    let listed = run_query(&default_tool, json!({"argv": ["fields"]}))
        .await
        .expect("query fields without collection lists visible collections");
    assert_eq!(listed["application_collections"], json!(["PageItem"]));
    assert_eq!(
        listed["next_call"],
        json!({"tool": "db", "args": {"argv": ["query", "fields"], "options": {"collection": "PageItem"}}})
    );
    let missing_col = run_query(&default_tool, json!({"argv": ["find"]}))
        .await
        .unwrap_err();
    assert_eq!(
        missing_col["recovery"],
        json!({"tool": "db", "args": {"argv": ["query", "fields"]}})
    );
    assert!(!missing_col["error"].as_str().unwrap().contains("schema"));
    assert!(!missing_col["error"].as_str().unwrap().contains("config"));

    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn query_fields_surfaces_index_uniqueness_and_field_count_from_live_schema() {
    let node = Arc::new(
        gents_store::test_support::node_builder()
            .build()
            .await
            .unwrap(),
    );
    node.add_collection(
        "type IndexedItem @index(fields: [\"tenant\", \"code\"], unique: true) { \
            slug: String @index(unique: true) \
            tenant: String \
            code: String @index \
            notes: String @fulltext \
        }",
    )
    .await
    .unwrap();
    let tool = query_tool(node.clone(), CollectionScope::all());
    let discovered = run_query(
        &tool,
        json!({"argv": ["fields"], "collection": "IndexedItem"}),
    )
    .await
    .expect("query fields must succeed");
    assert_eq!(discovered["collection"], "IndexedItem");
    assert_eq!(discovered["discovery"], true);
    assert!(discovered.get("count").is_none(), "{discovered}");
    let fields = discovered["fields"].as_array().expect("fields array");
    assert_eq!(discovered["field_count"], fields.len());
    let field = |name: &str| {
        fields
            .iter()
            .find(|entry| entry["name"] == name)
            .unwrap_or_else(|| panic!("missing {name} in {discovered}"))
    };
    assert_eq!(field("slug")["unique"], true, "{discovered}");
    assert_eq!(field("slug")["indexed"], true, "{discovered}");
    assert_eq!(field("code")["indexed"], true, "{discovered}");
    assert!(field("code").get("unique").is_none(), "{discovered}");
    assert_eq!(field("notes")["fulltext"], true, "{discovered}");
    let indexes = discovered["indexes"].as_array().expect("indexes array");
    assert!(
        indexes
            .iter()
            .any(|idx| idx["fields"] == json!(["slug"]) && idx["unique"] == true),
        "{discovered}"
    );
    assert!(
        indexes
            .iter()
            .any(|idx| idx["fields"] == json!(["tenant", "code"]) && idx["unique"] == true),
        "{discovered}"
    );
    assert!(
        indexes
            .iter()
            .any(|idx| idx["fields"] == json!(["notes"]) && idx["kind"] == "fulltext"),
        "{discovered}"
    );

    node.shutdown().await.expect("shut down test node");
}
