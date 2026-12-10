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

    // Help always works and reports granted subcommands.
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

    // Subcommand help pages work even before a subcommand is granted.
    for topic in ["schema", "query", "mutate", "p2p"] {
        let out = tool
            .call(
                serde_json::from_value(json!({"argv": ["help", topic]})).unwrap(),
                &env,
            )
            .await
            .unwrap_or_else(|e| panic!("help {topic} failed: {e}"));
        assert!(!out.is_empty());
    }
    let enrollment_help = tool
        .call(
            serde_json::from_value(json!({"argv": ["p2p", "help", "enrollment"]})).unwrap(),
            &env,
        )
        .await
        .unwrap();
    assert!(enrollment_help.contains("offer_token"), "{enrollment_help}");

    // Unknown subcommand lists all valid verbs and suggests prefixed recovery for bare subcommands.
    let bare_err: Value = serde_json::from_str(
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
    let message = bare_err["error"].as_str().unwrap();
    for verb in ["schema", "query", "mutate", "p2p", "help"] {
        assert!(message.contains(verb), "missing {verb} in {message}");
    }
    assert_eq!(
        bare_err["recovery"],
        json!({"tool": "db", "args": {"argv": ["query", "find"], "options": {"collection": "Ship"}}})
    );
}

#[nuclei::test]
async fn schema_dash_help_is_consistent_with_and_without_schema_grant() {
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
        let a = without_schema
            .call(serde_json::from_value(json!({"argv": argv})).unwrap(), &env)
            .await
            .unwrap();
        let b = with_schema
            .call(serde_json::from_value(json!({"argv": argv})).unwrap(), &env)
            .await
            .unwrap();
        assert_eq!(a, b, "{argv}");
        assert!(
            a.contains(r#"{"argv":["schema","collection","preview","create"]"#),
            "{argv}: {a}"
        );
    }

    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn db_help_accepts_empty_and_null_options_but_rejects_non_empty() {
    let tool = DbTool::new();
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
}

#[nuclei::test]
async fn db_help_routes_schema_root_topics_and_collection_get_hints_target() {
    let tool = DbTool::new();
    let env = ToolCallEnvelope::default();

    let collections = tool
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

    let nullability = tool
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

    let mutate = tool
        .call(
            serde_json::from_value(json!({"argv": ["help", "mutate", "create"]})).unwrap(),
            &env,
        )
        .await
        .unwrap();
    assert!(mutate.contains("next_call.args"), "{mutate}");

    let node = std::sync::Arc::new(defra_node::Node::builder().build().await.unwrap());
    let with_schema =
        DbTool::for_schema(crate::builtin::schema_help::SchemaTool::new(node.clone()));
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
