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

    for (argv, expected_grant) in [
        (
            json!(["schema", "collection", "list"]),
            "Tools.built_ins.enable_schema_tool",
        ),
        (json!(["query", "find"]), "Tools.datastore"),
        (
            json!(["mutate", "preview", "create"]),
            "Tools.datastore.write_collections",
        ),
        (json!(["p2p", "status"]), "Tools.built_ins.enable_p2p_tool"),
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
        .with_mutate(std::sync::Arc::new(DbTool::new()))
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
        json!({"argv": ["help", "mutate"], "options": {}}),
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
    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn db_help_routes_schema_root_topics_and_collection_get_hints_target() {
    let node = std::sync::Arc::new(defra_node::Node::builder().build().await.unwrap());
    let with_schema =
        DbTool::for_schema(crate::builtin::schema_help::SchemaTool::new(node.clone()));
    let with_mutate = DbTool::for_mutate(std::sync::Arc::new(DbTool::new()));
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

    let mutate = with_mutate
        .call(
            serde_json::from_value(json!({"argv": ["help", "mutate", "create"]})).unwrap(),
            &env,
        )
        .await
        .unwrap();
    assert!(mutate.contains("next_call.args"), "{mutate}");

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
async fn db_advertised_verbs_conform_to_lean() {
    use gents_lean_vocab::families::tool_policy_advertised_surface_db_advertised_verbs as family;
    let node = std::sync::Arc::new(defra_node::Node::builder().build().await.unwrap());
    let env = ToolCallEnvelope::default();
    let cases = family::cases();
    assert_eq!(cases.len(), 16);

    for case in cases {
        let mut tool = DbTool::new();
        if case.input.has_schema {
            tool = tool.with_schema(crate::builtin::schema_help::SchemaTool::new(node.clone()));
        }
        if case.input.has_query {
            tool = tool.with_query(crate::builtin::defra_query::DefraQueryTool::new(
                node.clone(),
                crate::builtin::defra_query::CollectionScope::all(),
            ));
        }
        if case.input.has_mutate {
            tool = tool.with_mutate(std::sync::Arc::new(DbTool::new()));
        }
        if case.input.has_p2p {
            tool = tool.with_p2p(crate::builtin::p2p::P2pTool::new(
                node.clone(),
                None,
                None,
                false,
            ));
        }

        let def = tool.definition(String::new()).await;
        let params_bytes = serde_json::to_vec(&def.parameters).unwrap().len();
        assert!(
            params_bytes < 500,
            "db parameters schema must stay under 500 bytes, got {params_bytes}"
        );
        let argv_desc = def.parameters["properties"]["argv"]["description"]
            .as_str()
            .unwrap();
        let top_help: Value = serde_json::from_str(
            &tool
                .call(
                    serde_json::from_value(json!({"argv": ["help"]})).unwrap(),
                    &env,
                )
                .await
                .unwrap(),
        )
        .unwrap();
        let top_help_text = top_help["help"].as_str().unwrap();

        let mut advertised = Vec::new();
        for domain in ["schema", "query", "mutate", "p2p"] {
            let quoted = format!("\"{domain}\"");
            let in_def = def.description.contains(domain) && argv_desc.contains(&quoted);
            let in_top_help = top_help["granted"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v == domain)
                && top_help["examples"].get(domain).is_some()
                && top_help_text.contains(domain);
            assert_eq!(
                in_def, in_top_help,
                "{domain} mismatch for {:?}: def={:?} top={top_help}",
                case.input, def.description
            );
            if in_def {
                advertised.push(domain.to_owned());
            } else {
                // Ungranted domains must also be absent from empty/unknown errors and refused by dispatch_help.
                let empty_err = tool
                    .call(serde_json::from_value(json!({"argv": []})).unwrap(), &env)
                    .await
                    .unwrap_err()
                    .to_string();
                assert!(
                    !empty_err.contains(domain),
                    "empty_err leaked {domain}: {empty_err}"
                );
                let help_err = tool
                    .call(
                        serde_json::from_value(json!({"argv": ["help", domain]})).unwrap(),
                        &env,
                    )
                    .await
                    .unwrap_err()
                    .to_string();
                assert!(
                    help_err.contains("not granted"),
                    "help {domain}: {help_err}"
                );
            }
        }
        assert!(def.description.contains("help") && argv_desc.contains("\"help\""));
        advertised.push("help".to_owned());
        case.check(advertised);
    }

    node.shutdown().await.expect("shut down test node");
}
