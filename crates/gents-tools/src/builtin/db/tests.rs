use gents_loop::tool::{Tool, ToolCallEnvelope, ToolFootprint};
use gents_protocol::tool_names::{DbVerb, DB_TOOL_NAME};
use serde_json::{json, Value};

use super::{DbParams, DbTool};

#[test]
fn db_verbs_conform_to_lean() {
    let tool = DbTool::new();
    let envelope = ToolCallEnvelope::default();
    gents_lean_vocab::families::tool_policy_command_verbs_db_verbs::replay(|argv| {
        let verb = DbVerb::classify_argv(argv);
        let params = DbParams {
            argv: argv.to_vec(),
            options: Default::default(),
        };
        let is_read_footprint = tool.footprint(&params, &envelope) == ToolFootprint::Read;
        gents_lean_vocab::families::tool_policy_command_verbs_db_verbs::DbVerbOutput {
            verb: verb.as_str().to_owned(),
            is_read_footprint,
        }
    });
}

#[nuclei::test]
async fn db_definition_is_slim_and_under_500_bytes() {
    let tool = DbTool::new();
    let def = tool.definition(String::new()).await;
    assert_eq!(def.name, DB_TOOL_NAME);
    let params_bytes = serde_json::to_vec(&def.parameters).unwrap().len();
    assert!(
        params_bytes < 500,
        "db parameters schema must stay under 500 bytes, got {params_bytes}"
    );
}

#[nuclei::test]
async fn db_enforces_fine_grained_subcommand_grants_and_self_corrects() {
    let tool = DbTool::new().with_tools_category(true);
    let env = ToolCallEnvelope::default();

    for (argv, expected_grant, self_grantable) in [
        (
            json!(["schema", "collection", "list"]),
            "Tools.built_ins.enable_schema_tool",
            true,
        ),
        (json!(["query", "find"]), "Tools.datastore", true),
        (
            json!(["mutate", "preview", "create"]),
            "Tools.datastore.write_collections",
            false,
        ),
        (
            json!(["p2p", "status"]),
            "Tools.built_ins.enable_p2p_tool",
            true,
        ),
    ] {
        let err = tool
            .call(serde_json::from_value(json!({"argv": argv})).unwrap(), &env)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.contains(expected_grant),
            "expected refusal naming {expected_grant}, got: {err}"
        );
        assert_eq!(
            err.contains("After editing your own Tools, check the receipt; if applied, exit `script` and call the tool again without ending your reply"),
            self_grantable,
            "unexpected own-Tools timing hint for {argv}: {err}"
        );
        assert!(
            !err.contains("next top-level turn"),
            "refusal for {argv} must not invite ending the reply: {err}"
        );
    }

    // Help overview always works and reports granted subcommands; ungranted domains are refused.
    let help: Value = serde_json::from_str(
        &tool
            .call(
                serde_json::from_value(json!({"argv": ["help"]})).unwrap(),
                &env,
            )
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(help["granted"], json!([]));
    assert_eq!(help["examples"], json!({}));
    assert_eq!(help["topics"], json!([]));

    for topic in ["schema", "query", "mutate", "p2p"] {
        let err = tool
            .call(
                serde_json::from_value(json!({"argv": ["help", topic]})).unwrap(),
                &env,
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("not granted"), "help {topic}: {err}");
    }
    let enrollment_err = tool
        .call(
            serde_json::from_value(json!({"argv": ["p2p", "help", "enrollment"]})).unwrap(),
            &env,
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(enrollment_err.contains("not granted"), "{enrollment_err}");

    // Without grants, bare subcommands never suggest ungranted domains or list ungranted verbs.
    let ungranted_bare_err: Value = serde_json::from_str(
        &tool
            .call(
                serde_json::from_value(
                    json!({"argv": ["find"], "options": {"collection": "Ship"}}),
                )
                .unwrap(),
                &env,
            )
            .await
            .unwrap_err()
            .to_string(),
    )
    .unwrap();
    assert_eq!(
        ungranted_bare_err["recovery"],
        json!({"tool": "db", "args": {"argv": ["help"]}})
    );
    let node = std::sync::Arc::new(defra_node::Node::builder().build().await.unwrap());
    let query_tool = DbTool::for_query(crate::builtin::defra_query::DefraQueryTool::new(
        node.clone(),
        crate::builtin::defra_query::CollectionScope::all(),
    ));
    let bare_err: Value = serde_json::from_str(
        &query_tool
            .call(
                serde_json::from_value(
                    json!({"argv": ["find"], "options": {"collection": "Ship"}}),
                )
                .unwrap(),
                &env,
            )
            .await
            .unwrap_err()
            .to_string(),
    )
    .unwrap();
    let message = bare_err["error"].as_str().unwrap();
    assert!(
        message.contains("query") && message.contains("help"),
        "{message}"
    );
    assert!(
        !message.contains("mutate") && !message.contains("p2p"),
        "{message}"
    );
    assert_eq!(
        bare_err["recovery"],
        json!({"tool": "db", "args": {"argv": ["query", "find"], "options": {"collection": "Ship"}}})
    );
    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn schema_dash_help_requires_schema_grant_and_keeps_consistent_forms() {
    let node = std::sync::Arc::new(defra_node::Node::builder().build().await.unwrap());
    let env = ToolCallEnvelope::default();
    let without_schema = DbTool::new();
    let with_schema =
        DbTool::for_schema(crate::builtin::schema_help::SchemaTool::new(node.clone()));

    for argv in [
        json!(["schema", "--help", "collection", "create"]),
        json!(["schema", "collection", "preview", "create", "--help"]),
        json!(["help", "schema", "collection", "create"]),
    ] {
        let refused = without_schema
            .call(serde_json::from_value(json!({"argv": argv})).unwrap(), &env)
            .await
            .unwrap_err()
            .to_string();
        assert!(refused.contains("not granted"), "{argv}: {refused}");
        assert!(
            !refused.contains("Tools."),
            "caller without tools category must not be told to enable Tools directly: {refused}"
        );

        let b = with_schema
            .call(serde_json::from_value(json!({"argv": argv})).unwrap(), &env)
            .await
            .unwrap();
        assert!(
            b.contains(r#"{"argv":["schema","collection","preview","create"]"#),
            "{argv}: {b}"
        );
    }

    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn db_help_accepts_empty_and_null_options_but_rejects_non_empty() {
    let node = std::sync::Arc::new(defra_node::Node::builder().build().await.unwrap());
    let tool = DbTool::new()
        .with_schema(crate::builtin::schema_help::SchemaTool::new(node.clone()))
        .with_query(crate::builtin::defra_query::DefraQueryTool::new(
            node.clone(),
            crate::builtin::defra_query::CollectionScope::all(),
        ))
        .with_p2p(crate::builtin::p2p::P2pTool::new(
            node.clone(),
            None,
            None,
            false,
        ));
    let env = ToolCallEnvelope::default();

    for payload in [
        json!({"argv": ["help"], "options": {}}),
        json!({"argv": ["help"], "options": null}),
        json!({"argv": ["help", "query"], "options": {}}),
        json!({"argv": ["help", "schema"], "options": {}}),
        json!({"argv": ["help", "p2p"], "options": {}}),
    ] {
        let out = tool
            .call(serde_json::from_value(payload.clone()).unwrap(), &env)
            .await
            .unwrap_or_else(|e| panic!("{payload} should succeed, got: {e}"));
        assert!(!out.is_empty(), "{payload}");
    }

    let err = tool
        .call(
            serde_json::from_value(json!({"argv": ["help"], "options": {"collection": "Order"}}))
                .unwrap(),
            &env,
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("help accepts argv only"), "{err}");

    // Read-only P2P never domain-corrects bare mutating P2P commands into p2p actions.
    let ro_p2p = DbTool::for_p2p(crate::builtin::p2p::P2pTool::new(
        node.clone(),
        None,
        None,
        false,
    ));
    let bare_approve: Value = serde_json::from_str(
        &ro_p2p
            .call(
                serde_json::from_value(json!({"argv": ["enrollment", "approve", "req-1"]}))
                    .unwrap(),
                &env,
            )
            .await
            .unwrap_err()
            .to_string(),
    )
    .unwrap();
    assert_eq!(
        bare_approve["recovery"],
        json!({"tool": "db", "args": {"argv": ["help"]}})
    );
    let bare_pending: Value = serde_json::from_str(
        &ro_p2p
            .call(
                serde_json::from_value(json!({"argv": ["enrollment", "pending"]})).unwrap(),
                &env,
            )
            .await
            .unwrap_err()
            .to_string(),
    )
    .unwrap();
    assert_eq!(
        bare_pending["recovery"],
        json!({"tool": "db", "args": {"argv": ["p2p", "enrollment", "pending"]}})
    );

    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn db_help_routes_schema_root_topics_and_collection_get_hints_target() {
    let node = std::sync::Arc::new(defra_node::Node::builder().build().await.unwrap());
    let with_schema =
        DbTool::for_schema(crate::builtin::schema_help::SchemaTool::new(node.clone()));
    let query_only = DbTool::for_query(crate::builtin::defra_query::DefraQueryTool::new(
        node.clone(),
        crate::builtin::defra_query::CollectionScope::all(),
    ));
    let env = ToolCallEnvelope::default();

    let collections = with_schema
        .call(
            serde_json::from_value(json!({"argv": ["help", "collections"]})).unwrap(),
            &env,
        )
        .await
        .unwrap();
    assert!(
        collections.contains("db help schema collections TOPIC")
            && collections.contains("delete smoke-test documents"),
        "{collections}"
    );

    let nullability = with_schema
        .call(
            serde_json::from_value(json!({"argv": ["help", "fields", "nullability"]})).unwrap(),
            &env,
        )
        .await
        .unwrap();
    assert!(
        nullability.contains("DefraDB default") && nullability.contains("wire schema"),
        "{nullability}"
    );

    // Query-only agents asking `help fields` receive `query fields` guidance, not a schema denial.
    let query_fields_help: Value = serde_json::from_str(
        &query_only
            .call(
                serde_json::from_value(json!({"argv": ["help", "fields"]})).unwrap(),
                &env,
            )
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(
        query_fields_help["help"]
            .as_str()
            .unwrap()
            .contains(r#"["query","fields"]"#),
        "{query_fields_help}"
    );

    let err: Value = serde_json::from_str(
        &with_schema
            .call(
                serde_json::from_value(json!({
                    "argv": ["schema", "collection", "get"],
                    "options": {"name": "Shipment"}
                }))
                .unwrap(),
                &env,
            )
            .await
            .unwrap_err()
            .to_string(),
    )
    .unwrap();
    let msg = err["error"].as_str().unwrap();
    assert!(
        msg.contains("options.target_id")
            && msg.contains(r#"["schema", "collection", "get", NAME]"#),
        "{msg}"
    );
    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn db_tenant_bounded_refusals_never_suggest_schema_or_p2p_self_grants() {
    let env = ToolCallEnvelope::default();

    let no_query = DbTool::new()
        .with_tools_category(true)
        .with_tenant_bounded(true);
    let schema_err = no_query
        .call(
            serde_json::from_value(json!({"argv": ["schema", "collection", "list"]})).unwrap(),
            &env,
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(
        !schema_err.contains("enable_schema_tool"),
        "tenant-bounded schema refusal must not suggest enabling Tools.built_ins.enable_schema_tool: {schema_err}"
    );
    assert!(
        schema_err.contains("tenant bounds"),
        "expected tenant bounds explanation, got: {schema_err}"
    );

    let p2p_err = no_query
        .call(
            serde_json::from_value(json!({"argv": ["p2p", "status"]})).unwrap(),
            &env,
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(
        !p2p_err.contains("enable_p2p_tool"),
        "tenant-bounded p2p refusal must not suggest enabling Tools.built_ins.enable_p2p_tool: {p2p_err}"
    );
    assert!(
        p2p_err.contains("tenant bounds"),
        "expected tenant bounds explanation, got: {p2p_err}"
    );

    let node = std::sync::Arc::new(defra_node::Node::builder().build().await.unwrap());
    let with_query = DbTool::for_query(crate::builtin::defra_query::DefraQueryTool::new(
        node.clone(),
        crate::builtin::defra_query::CollectionScope::all(),
    ))
    .with_tools_category(true)
    .with_tenant_bounded(true);
    let guided_err = with_query
        .call(
            serde_json::from_value(json!({"argv": ["schema", "collection", "list"]})).unwrap(),
            &env,
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(
        !guided_err.contains("enable_schema_tool"),
        "tenant-bounded schema refusal must not suggest Tools.built_ins.enable_schema_tool: {guided_err}"
    );
    assert!(
        guided_err.contains("db query fields"),
        "tenant-bounded agent with db query must be guided to `db query fields`, got: {guided_err}"
    );

    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn db_help_routes_query_verb_topics_when_granted_and_refuses_when_ungranted() {
    let node = std::sync::Arc::new(defra_node::Node::builder().build().await.unwrap());
    let env = ToolCallEnvelope::default();
    let granted = DbTool::for_query(crate::builtin::defra_query::DefraQueryTool::new(
        node.clone(),
        crate::builtin::defra_query::CollectionScope::all(),
    ))
    .with_schema(crate::builtin::schema_help::SchemaTool::new(node.clone()))
    .with_tools_category(true);
    let ungranted_with_tools = DbTool::new().with_tools_category(true);
    let ungranted_without_tools = DbTool::new();

    for topic in ["find", "count", "search", "explain"] {
        for argv in [json!(["help", topic]), json!([topic, "--help"])] {
            let reply: Value = serde_json::from_str(
                &granted
                    .call(serde_json::from_value(json!({"argv": argv})).unwrap(), &env)
                    .await
                    .unwrap_or_else(|e| {
                        panic!("db {argv} should succeed when query is granted: {e}")
                    }),
            )
            .unwrap();
            let expected =
                crate::builtin::defra_query::query_help(Some(topic), true, true).unwrap();
            assert_eq!(
                reply["help"].as_str(),
                Some(expected.as_str()),
                "db {argv} help mismatch"
            );

            let err_tools = ungranted_with_tools
                .call(serde_json::from_value(json!({"argv": argv})).unwrap(), &env)
                .await
                .unwrap_err()
                .to_string();
            assert!(
                err_tools.contains("Tools.datastore.enable_defra_query")
                    && !err_tools.contains("unknown db help topic"),
                "ungranted with tools for {argv}: {err_tools}"
            );

            let err_no_tools = ungranted_without_tools
                .call(serde_json::from_value(json!({"argv": argv})).unwrap(), &env)
                .await
                .unwrap_err()
                .to_string();
            assert!(
                err_no_tools.contains("not granted")
                    && !err_no_tools.contains("Tools.")
                    && !err_no_tools.contains("unknown db help topic"),
                "ungranted without tools for {argv}: {err_no_tools}"
            );
        }

        let opts_err: Value = serde_json::from_str(
            &granted
                .call(
                    serde_json::from_value(
                        json!({"argv": ["help", topic], "options": {"collection": "Order"}}),
                    )
                    .unwrap(),
                    &env,
                )
                .await
                .unwrap_err()
                .to_string(),
        )
        .unwrap();
        assert!(
            opts_err["error"]
                .as_str()
                .unwrap()
                .contains("help accepts argv only"),
            "{opts_err}"
        );
        assert_eq!(
            opts_err["recovery"],
            json!({"tool": "db", "args": {"argv": ["help", "query", topic]}})
        );
    }

    let fields_dash: Value = serde_json::from_str(
        &granted
            .call(
                serde_json::from_value(json!({"argv": ["fields", "--help"]})).unwrap(),
                &env,
            )
            .await
            .expect("db fields --help routes to query fields help"),
    )
    .unwrap();
    assert_eq!(
        fields_dash["help"].as_str(),
        Some(
            crate::builtin::defra_query::query_help(Some("fields"), true, true)
                .unwrap()
                .as_str()
        )
    );

    node.shutdown().await.expect("shut down test node");
}
