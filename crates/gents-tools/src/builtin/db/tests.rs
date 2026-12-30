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

    for topic in ["schema", "query"] {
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
    for argv in [
        json!(["help", "p2p"]),
        json!(["p2p", "--help"]),
        json!(["p2p", "help", "enrollment"]),
    ] {
        let p2p_help: Value = serde_json::from_str(
            &tool
                .call(serde_json::from_value(json!({"argv": argv})).unwrap(), &env)
                .await
                .expect("p2p help should work read-only even when ungranted"),
        )
        .unwrap();
        assert_eq!(p2p_help["granted"], json!(false), "{p2p_help}");
        assert!(
            p2p_help["outcome"]["help"].is_string(),
            "expected p2p help text: {p2p_help}"
        );
        assert!(
            p2p_help["grant_guidance"]
                .as_str()
                .unwrap()
                .contains("enable_p2p_tool"),
            "{p2p_help}"
        );
    }
    for argv in [json!(["help", "mutate"]), json!(["mutate", "--help"])] {
        let mutate_help: Value = serde_json::from_str(
            &tool
                .call(serde_json::from_value(json!({"argv": argv})).unwrap(), &env)
                .await
                .expect("mutate help should work read-only even when ungranted"),
        )
        .unwrap();
        assert_eq!(mutate_help["granted"], json!(false), "{mutate_help}");
        assert!(
            mutate_help["help"].as_str().unwrap().contains("db mutate"),
            "{mutate_help}"
        );
        assert!(
            mutate_help["grant_guidance"]
                .as_str()
                .unwrap()
                .contains("write_collections"),
            "{mutate_help}"
        );
    }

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
    assert!(
        ungranted_bare_err["error"]
            .as_str()
            .unwrap()
            .contains("not granted"),
        "{ungranted_bare_err}"
    );
    assert_eq!(
        ungranted_bare_err["recovery"],
        json!({"tool": "config", "args": {"argv": ["help", "tools"]}})
    );
    let node = std::sync::Arc::new(defra_node::Node::builder().build().await.unwrap());
    let query_tool = DbTool::for_query(crate::builtin::defra_query::DefraQueryTool::new(
        node.clone(),
        crate::builtin::defra_query::CollectionScope::all(),
        "did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK"
            .parse()
            .unwrap(),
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
            "did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK"
                .parse()
                .unwrap(),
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
        "did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK"
            .parse()
            .unwrap(),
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
        "did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK"
            .parse()
            .unwrap(),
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
        "did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK"
            .parse()
            .unwrap(),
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

#[nuclei::test]
async fn db_plural_suggest_domain_singularizes_and_ungranted_subcommands_guide_to_query_fields() {
    let store = gents_store::test_support::TestStore::start(
        "db-plural-and-discovery",
        gents_session::test_support::no_lifecycle_plugins(),
    )
    .await;
    let node = store.node.clone();
    node.add_collection("type Shipment { reference: String }")
        .await
        .unwrap();
    let env = ToolCallEnvelope::default();

    let with_schema =
        DbTool::for_schema(crate::builtin::schema_help::SchemaTool::new(node.clone()));
    for (input, expected_argv) in [
        (
            json!(["collections"]),
            json!(["schema", "collection", "list"]),
        ),
        (
            json!(["collections", "get", "Shipment"]),
            json!(["schema", "collection", "get", "Shipment"]),
        ),
        (json!(["versions"]), json!(["schema", "version", "list"])),
        (
            json!(["versions", "Shipment"]),
            json!(["schema", "version", "list", "Shipment"]),
        ),
        (json!(["views"]), json!(["schema", "view", "list"])),
        (
            json!(["migrations"]),
            json!(["help", "schema", "migration"]),
        ),
        (
            json!(["migrations", "set"]),
            json!(["help", "schema", "migration", "set"]),
        ),
    ] {
        let err: Value = serde_json::from_str(
            &with_schema
                .call(
                    serde_json::from_value(json!({"argv": input})).unwrap(),
                    &env,
                )
                .await
                .unwrap_err()
                .to_string(),
        )
        .unwrap();
        assert_eq!(
            err["recovery"],
            json!({"tool": "db", "args": {"argv": expected_argv}}),
            "input {input}: {err}"
        );
        with_schema
            .call(
                serde_json::from_value(err["recovery"]["args"].clone()).unwrap(),
                &env,
            )
            .await
            .unwrap_or_else(|e| panic!("suggested recovery for {input} failed: {e}"));
    }

    let query_only = DbTool::for_query(
        crate::builtin::defra_query::DefraQueryTool::new(
            node.clone(),
            crate::builtin::defra_query::CollectionScope::restricted(vec![
                "Archived".into(),
                "Agent".into(),
                "Shipment".into(),
            ]),
            "did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK"
                .parse()
                .unwrap(),
        )
        .with_tenant_bounded(true),
    )
    .with_tenant_bounded(true);

    for bare in [json!(["collection", "list"]), json!(["collections"])] {
        let err: Value = serde_json::from_str(
            &query_only
                .call(serde_json::from_value(json!({"argv": bare})).unwrap(), &env)
                .await
                .unwrap_err()
                .to_string(),
        )
        .unwrap();
        assert!(
            !err["error"]
                .as_str()
                .unwrap()
                .contains("unknown db subcommand"),
            "bare {bare} should report ungranted domain, not unknown subcommand: {err}"
        );
        assert_eq!(
            err["recovery"],
            json!({"tool": "db", "args": {"argv": ["query", "fields"]}}),
            "{err}"
        );
    }

    let engineer_with_query = DbTool::for_query(
        crate::builtin::defra_query::DefraQueryTool::new(
            node.clone(),
            crate::builtin::defra_query::CollectionScope::restricted(vec!["Shipment".into()]),
            "did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK"
                .parse()
                .unwrap(),
        )
        .with_tools_category(true),
    )
    .with_tools_category(true);
    let engineer_schema_err: Value = serde_json::from_str(
        &engineer_with_query
            .call(
                serde_json::from_value(json!({"argv": ["schema", "collection", "create"]}))
                    .unwrap(),
                &env,
            )
            .await
            .unwrap_err()
            .to_string(),
    )
    .unwrap();
    assert_eq!(
        engineer_schema_err["recovery"],
        json!({"tool": "config", "args": {"argv": ["help", "tools"]}}),
        "{engineer_schema_err}"
    );
    let engineer_scope_err: Value = serde_json::from_str(
        &engineer_with_query
            .call(
                serde_json::from_value(json!({
                    "argv": ["query", "find"],
                    "options": {"collection": "Other", "fields": ["_docID"]}
                }))
                .unwrap(),
                &env,
            )
            .await
            .unwrap_err()
            .to_string(),
    )
    .unwrap();
    assert!(
        engineer_scope_err["error"]
            .as_str()
            .unwrap()
            .contains("Tools.datastore.defra_query_collections"),
        "{engineer_scope_err}"
    );
    let tenant_scope_err: Value = serde_json::from_str(
        &query_only
            .call(
                serde_json::from_value(json!({
                    "argv": ["query", "find"],
                    "options": {"collection": "Other", "fields": ["_docID"]}
                }))
                .unwrap(),
                &env,
            )
            .await
            .unwrap_err()
            .to_string(),
    )
    .unwrap();
    assert!(
        !tenant_scope_err["error"]
            .as_str()
            .unwrap()
            .contains("Tools.datastore.defra_query_collections"),
        "{tenant_scope_err}"
    );

    let listed: Value = serde_json::from_str(
        &query_only
            .call(
                serde_json::from_value(json!({"argv": ["query", "fields"]})).unwrap(),
                &env,
            )
            .await
            .expect("query fields without collection should list visible collections"),
    )
    .unwrap();
    assert_eq!(listed["collections"], json!(["Shipment"]));
    assert_eq!(listed["application_collections"], json!(["Shipment"]));
    assert_eq!(listed["runtime_collections_count"], json!(1));
    assert_eq!(
        listed["next_call"],
        json!({
            "tool": "db",
            "args": {"argv": ["query", "fields"], "options": {"collection": "Shipment"}}
        })
    );
    let followed: Value = serde_json::from_str(
        &query_only
            .call(
                serde_json::from_value(listed["next_call"]["args"].clone()).unwrap(),
                &env,
            )
            .await
            .expect("following next_call from query fields must succeed"),
    )
    .unwrap();
    assert_eq!(followed["collection"], json!("Shipment"));

    let all_query = DbTool::for_query(crate::builtin::defra_query::DefraQueryTool::new(
        node.clone(),
        crate::builtin::defra_query::CollectionScope::all(),
        "did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK"
            .parse()
            .unwrap(),
    ));
    let introspected: Value = serde_json::from_str(
        &all_query
            .call(
                serde_json::from_value(json!({"argv": ["query", "fields"]})).unwrap(),
                &env,
            )
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(introspected["collections"], json!(["Shipment"]));
    assert_eq!(introspected["application_collections"], json!(["Shipment"]));
    assert!(
        introspected["runtime_collections_count"].as_u64().unwrap() > 0,
        "{introspected}"
    );
    let rendered = introspected.to_string();
    for protected in gents_documents::PROTECTED_DATASTORE_COLLECTIONS {
        assert!(
            !rendered.contains(protected),
            "discovery must never expose protected collection {protected}: {rendered}"
        );
    }
    assert_eq!(
        introspected["next_call"],
        json!({
            "tool": "db",
            "args": {"argv": ["query", "fields"], "options": {"collection": "Shipment"}}
        })
    );

    let missing_col: Value = serde_json::from_str(
        &query_only
            .call(
                serde_json::from_value(json!({"argv": ["query", "find"]})).unwrap(),
                &env,
            )
            .await
            .unwrap_err()
            .to_string(),
    )
    .unwrap();
    assert!(
        missing_col["error"].as_str().unwrap().contains("Shipment"),
        "{missing_col}"
    );
    assert_eq!(
        missing_col["recovery"],
        json!({"tool": "db", "args": {"argv": ["query", "fields"]}})
    );

    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn db_help_shortcuts_route_lens_singular_schema_mutate_and_p2p_scope() {
    let store = gents_store::test_support::TestStore::start(
        "db-help-shortcuts",
        gents_session::test_support::no_lifecycle_plugins(),
    )
    .await;
    let node = store.node.clone();
    let tool = DbTool::new()
        .with_schema(crate::builtin::schema_help::SchemaTool::new(node.clone()))
        .with_query(crate::builtin::defra_query::DefraQueryTool::new(
            node.clone(),
            crate::builtin::defra_query::CollectionScope::all(),
            "did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK"
                .parse()
                .unwrap(),
        ))
        .with_p2p(crate::builtin::p2p::P2pTool::new(
            node.clone(),
            None,
            None,
            false,
        ));
    let env = ToolCallEnvelope::default();

    for argv in [
        json!(["help", "lens"]),
        json!(["help", "lenses"]),
        json!(["help", "lens", "workflow"]),
        json!(["help", "schema", "lens"]),
        json!(["help", "schema", "lenses"]),
        json!(["help", "schema", "migrations"]),
        json!(["help", "collection"]),
        json!(["help", "view"]),
        json!(["help", "version"]),
        json!(["help", "versions"]),
        json!(["help", "migration"]),
        json!(["help", "migrations"]),
        json!(["help", "batch"]),
        json!(["help", "create"]),
        json!(["help", "update"]),
        json!(["help", "delete"]),
        json!(["help", "scope"]),
    ] {
        let out = tool
            .call(serde_json::from_value(json!({"argv": argv})).unwrap(), &env)
            .await
            .unwrap_or_else(|e| panic!("help shortcut {argv} should resolve cleanly, got: {e}"));
        assert!(!out.is_empty(), "{argv}");
    }

    let create_help: Value = serde_json::from_str(
        &tool
            .call(
                serde_json::from_value(json!({"argv": ["help", "create"]})).unwrap(),
                &env,
            )
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(create_help["granted"], json!(false));
    assert!(
        create_help["help"].as_str().unwrap().contains("preview"),
        "{create_help}"
    );

    let scope_help: Value = serde_json::from_str(
        &tool
            .call(
                serde_json::from_value(json!({"argv": ["help", "scope"]})).unwrap(),
                &env,
            )
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(
        scope_help["outcome"]["help"]
            .as_str()
            .unwrap()
            .contains("P2P"),
        "{scope_help}"
    );

    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn bundled_help_strings_db_and_config_help_paths_resolve_cleanly() {
    use std::collections::BTreeSet;
    use std::path::Path;

    let agent_home = gents_session::test_support::AgentHome::start("help-path-scan").await;
    let db_tool = DbTool::new()
        .with_schema(crate::builtin::schema_help::SchemaTool::new(
            agent_home.node.clone(),
        ))
        .with_query(crate::builtin::defra_query::DefraQueryTool::new(
            agent_home.node.clone(),
            crate::builtin::defra_query::CollectionScope::all(),
            "did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK"
                .parse()
                .unwrap(),
        ))
        .with_p2p(crate::builtin::p2p::P2pTool::new(
            agent_home.node.clone(),
            None,
            None,
            true,
        ))
        .with_tools_category(true);

    let cfg = crate::surface::SelfConfigToolConfig {
        enabled: true,
        agent_did: agent_home.agent_did().to_owned(),
        preview: true,
        enable_schema_tool: true,
        enable_pack_install: true,
        enable_pack_authority: true,
        categories: [
            "agent",
            "context",
            "tools",
            "inference",
            "automation",
            "policy",
            "node",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect(),
        ..Default::default()
    };
    let config_tools = crate::builtin::self_config::build_runtime_self_config_tools(
        std::sync::Arc::default(),
        agent_home.node.clone(),
        agent_home.agent_identity.clone(),
        agent_home.node_identity.clone(),
        &cfg,
        std::sync::Arc::new(crate::plugin_host::NoPluginHost),
        std::sync::Arc::new(gents_session::task_run::NoTaskRunService),
    )
    .await
    .expect("build self-config tool for help scan");
    let config_tool = config_tools[0].as_ref();

    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let help_files = [
        "src/builtin/db.rs",
        "src/builtin/p2p.rs",
        "src/builtin/schema_help/help.rs",
        "src/builtin/schema_help/help/collections.rs",
        "src/builtin/schema_help/help/concepts.rs",
        "src/builtin/schema_help/help/indexes.rs",
        "src/builtin/schema_help/help/lenses.rs",
        "src/builtin/self_config/command/help.rs",
        "src/builtin/self_config/command/source/help.rs",
    ];

    let is_help_token = |word: &str| {
        !word.is_empty()
            && word
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
            && !matches!(
                word,
                "for" | "with" | "to" | "or" | "and" | "is" | "in" | "on" | "by" | "the" | "a"
            )
    };

    let extract_prose_help_paths =
        |content: &str, prefix: &str, out: &mut BTreeSet<Vec<String>>| {
            let mut rest = content;
            while let Some(idx) = rest.find(prefix) {
                let before = &rest[..idx];
                let after = &rest[idx + prefix.len()..];
                if before.ends_with("unknown ") {
                    rest = after;
                    continue;
                }
                let mut argv = vec!["help".to_owned()];
                for raw in after.split_whitespace() {
                    let clean = raw.trim_end_matches(|c: char| {
                        matches!(c, '.' | ',' | ';' | ':' | ')' | '`' | '"' | '\'' | '|')
                    });
                    let ended = clean.len() != raw.len();
                    if is_help_token(clean) {
                        argv.push(clean.to_owned());
                        if ended {
                            break;
                        }
                    } else {
                        break;
                    }
                }
                if argv.len() > 1 {
                    out.insert(argv);
                }
                rest = after;
            }
        };

    let extract_json_help_paths = |content: &str, prefix: &str, out: &mut BTreeSet<Vec<String>>| {
        let mut rest = content;
        while let Some(idx) = rest.find(prefix) {
            let after = &rest[idx + prefix.len()..];
            if let Some(end) = after.find(']') {
                let slice = format!("[{}]", &after[..end]);
                let unescaped = slice.replace(r#"\""#, "\"");
                if let Ok(mut words) = serde_json::from_str::<Vec<String>>(&unescaped) {
                    if words.iter().all(|w| {
                        !w.is_empty()
                            && !w.chars().any(|c| c.is_ascii_uppercase())
                            && !w.contains('|')
                    }) {
                        words.insert(0, "help".to_owned());
                        out.insert(words);
                    }
                }
            }
            rest = after;
        }
    };

    let mut db_paths = BTreeSet::new();
    let mut config_paths = BTreeSet::new();
    for rel in help_files {
        let content = std::fs::read_to_string(manifest_dir.join(rel))
            .unwrap_or_else(|e| panic!("read {rel}: {e}"));
        extract_prose_help_paths(&content, "db help ", &mut db_paths);
        extract_prose_help_paths(&content, "config help ", &mut config_paths);
        extract_json_help_paths(&content, r#"db ["help","#, &mut db_paths);
        extract_json_help_paths(&content, r#"db [\"help\","#, &mut db_paths);
        extract_json_help_paths(&content, r#"config ["help","#, &mut config_paths);
        extract_json_help_paths(&content, r#"config `["help","#, &mut config_paths);
        extract_json_help_paths(&content, r#"config [\"help\","#, &mut config_paths);
        if rel.ends_with("self_config/command/help.rs") {
            for marker in ["(help ", "See help ", "Workflow: help ", "outcomes: help "] {
                extract_prose_help_paths(&content, marker, &mut config_paths);
            }
        }
    }

    assert!(
        db_paths.len() >= 20,
        "expected scanner to find at least 20 db help paths, found {}: {db_paths:?}",
        db_paths.len()
    );
    assert!(
        config_paths.len() >= 4,
        "expected scanner to find at least 4 config help paths, found {}: {config_paths:?}",
        config_paths.len()
    );

    let env = ToolCallEnvelope::default();
    for argv in &db_paths {
        db_tool
            .call(
                DbParams {
                    argv: argv.clone(),
                    options: Default::default(),
                },
                &env,
            )
            .await
            .unwrap_or_else(|e| panic!("bundled db help path {argv:?} failed: {e}"));
    }
    for argv in &config_paths {
        config_tool
            .call(json!({"argv": argv}).to_string(), &env)
            .await
            .unwrap_or_else(|e| panic!("bundled config help path {argv:?} failed: {e}"));
    }

    agent_home
        .node
        .shutdown()
        .await
        .expect("shut down agent home node");
}

#[nuclei::test]
async fn ungranted_db_mutate_mentions_datastore_tool_surface_route() {
    let payload = json!({
        "argv": ["mutate", "create"],
        "options": {"collection": "Note", "input": {"title": "a"}}
    });

    let without_tools = DbTool::new()
        .call(
            serde_json::from_value(payload.clone()).unwrap(),
            &ToolCallEnvelope::default(),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(
        without_tools.contains("cannot be self-widened")
            && without_tools
                .contains("ask an operator or Engineer to configure a DatastoreToolSurface")
            && !without_tools.contains("create a DatastoreToolSurface"),
        "{without_tools}"
    );

    let with_tools = DbTool::new()
        .with_tools_category(true)
        .call(
            serde_json::from_value(payload).unwrap(),
            &ToolCallEnvelope::default(),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(
        with_tools.contains("cannot be self-widened")
            && with_tools.contains("create a DatastoreToolSurface")
            && with_tools.contains("datastore_tool_surface_ids"),
        "{with_tools}"
    );
}
