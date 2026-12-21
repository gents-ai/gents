use super::*;
use gents_store::node_scope::ContextCalls as _;
use std::sync::Arc;

#[test]
fn admission_matches_executable_lean_owner() {
    gents_lean_vocab::families::contracts_application_write::replay::<String>(|i| {
        let observation = Observation {
            operation: i.operation.clone(),
            granted: i.granted,
            application: i.application,
            protected: i.is_protected,
            credential: i.credential,
            bounded: i.bounded,
            targets: i.targets as usize,
            limit: i.limit as usize,
            preview: i.preview,
            digest_matches: i.digest_matches,
        };
        gents_lean_vocab::families::contracts_application_write::ApplicationWriteOutput {
            admitted: observation.admitted(),
            may_apply: observation.may_apply(),
        }
    });
}

#[derive(Debug, Clone, Copy, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum PendingOperation {
    Create,
    Update,
    Delete,
}

#[derive(Debug, Clone, Copy, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum Sibling {
    CreateOutside,
    CreateInside,
    UpdateTarget,
    UpdateOther,
    DeleteTarget,
}

#[nuclei::test]
async fn a_sibling_write_stales_a_pending_preview_as_the_model_decides() {
    let (db, tool) = fixture().await;
    let node = db.node.clone();
    let cases = gents_lean_vocab::families::tool_policy_application_write_stale_after::cases::<
        PendingOperation,
        Sibling,
    >();
    for (index, case) in cases.into_iter().enumerate() {
        let target = format!("target-{index}");
        let other = format!("other-{index}");
        let selected = format!("queued-{index}");
        let unselected = format!("held-{index}");
        for (reference, status) in [(&target, &selected), (&other, &unselected)] {
            apply(
                &tool,
                call(
                    "create",
                    json!({"reference":reference,"status":status}),
                    None,
                ),
            )
            .await
            .unwrap();
        }
        let selection = json!({"status":{"_eq":selected}});
        let pending = match case.input.operation {
            PendingOperation::Create => call(
                "create",
                json!({"reference":format!("pending-{index}"),"status":unselected}),
                None,
            ),
            PendingOperation::Update => call("update", json!({"tags":["sent"]}), Some(selection)),
            PendingOperation::Delete => call("delete", Value::Null, Some(selection)),
        };
        let preview = tool.execute(&pending).await.unwrap();
        let next: WriteParams =
            serde_json::from_value(preview["next_call"]["args"].clone()).unwrap();
        let touch = json!({"payload":{"touched":index}});
        let sibling = match case.input.sibling {
            Sibling::CreateOutside => call(
                "create",
                json!({"reference":format!("later-{index}"),"status":unselected}),
                None,
            ),
            Sibling::CreateInside => call(
                "create",
                json!({"reference":format!("later-{index}"),"status":selected}),
                None,
            ),
            Sibling::UpdateTarget => {
                call("update", touch, Some(json!({"reference":{"_eq":target}})))
            }
            Sibling::UpdateOther => call("update", touch, Some(json!({"reference":{"_eq":other}}))),
            Sibling::DeleteTarget => call(
                "delete",
                Value::Null,
                Some(json!({"reference":{"_eq":target}})),
            ),
        };
        apply(&tool, sibling).await.unwrap();
        let stale = match tool.execute(&next).await {
            Ok(receipt) => {
                assert_eq!(receipt["committed"], true, "{receipt}");
                false
            }
            Err(error) => {
                let error = format!("{error:#}");
                assert!(error.contains("stale digest"), "{:?}: {error}", case.input);
                true
            }
        };
        case.check(stale);
    }
    node.shutdown().await.expect("node shutdown");
}

fn call(operation: &str, input: Value, filter: Option<Value>) -> WriteParams {
    let mut options = Map::new();
    if operation != "delete" {
        options.insert("input".into(), input);
    }
    if let Some(filter) = filter {
        options.insert("filter".into(), filter);
        options.insert("max_targets".into(), json!(2));
    }
    WriteParams {
        argv: vec!["preview".into(), operation.into()],
        collection: Some("Parcel".into()),
        options,
    }
}
async fn fixture() -> (gents_store::test_support::TestStore, WriteTool) {
    let db = gents_store::test_support::TestStore::start(
        "application-write",
        gents_session::test_support::no_lifecycle_plugins(),
    )
    .await;
    let node = db.node.clone();
    node.add_collection(
        "type Parcel { reference: String status: String tags: [String] payload: JSON }",
    )
    .await
    .unwrap();
    let tool = WriteTool::new(
        ConfigAccess::local(node.clone()),
        BTreeSet::from(["Parcel".into()]),
        None,
    )
    .with_capabilities(gents_tools::plugin_host::DbWriteCapabilities {
        query_scope: CollectionScope::all(),
        has_schema: true,
        holds_tools: false,
    });
    (db, tool)
}
async fn apply(tool: &WriteTool, preview: WriteParams) -> Result<Value> {
    let receipt = tool.execute(&preview).await?;
    let next = serde_json::from_value(receipt["next_call"]["args"].clone())?;
    tool.execute(&next).await
}

#[nuclei::test]
async fn preview_create_update_delete_and_fresh_reads_preserve_json() {
    let (db, tool) = fixture().await;
    let node = db.node.clone();
    let create = call(
        "create",
        json!({"reference":"a\" } bad { x","status":"queued","tags":[],"payload":{"empty":[],"a-b":[null]}}),
        None,
    );
    let preview = tool.execute(&create).await.unwrap();
    assert_eq!(preview["effect"]["target_count"], 1);
    let access = ConfigAccess::local(node.clone());
    let before = access.execute("{Parcel{_docID}}").await.unwrap();
    assert_eq!(before["data"]["Parcel"], json!([]));
    let next: WriteParams = serde_json::from_value(preview["next_call"]["args"].clone()).unwrap();
    tool.execute(&next).await.unwrap();
    let again = format!("{:#}", tool.execute(&next).await.unwrap_err());
    assert!(again.contains("already exists"), "{again}");
    let rows = access
        .execute("{Parcel{reference status tags payload}}")
        .await
        .unwrap();
    assert_eq!(
        rows["data"]["Parcel"][0]["payload"],
        json!({"empty":[],"a-b":[null]})
    );
    assert!(rows["data"]["Parcel"][0]["tags"].is_null());
    let filter = json!({"reference":{"_eq":"a\" } bad { x"}});
    apply(
        &tool,
        call(
            "update",
            json!({"status":"delivered"}),
            Some(filter.clone()),
        ),
    )
    .await
    .unwrap();
    let rows = access.execute("{Parcel{status}}").await.unwrap();
    assert_eq!(rows["data"]["Parcel"][0]["status"], "delivered");
    apply(&tool, call("delete", Value::Null, Some(filter)))
        .await
        .unwrap();
    assert_eq!(
        access.execute("{Parcel{_docID}}").await.unwrap()["data"]["Parcel"],
        json!([])
    );
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn changed_targets_and_overbroad_selection_never_apply() {
    let (db, tool) = fixture().await;
    let node = db.node.clone();
    for reference in ["one", "two", "three"] {
        apply(
            &tool,
            call(
                "create",
                json!({"reference":reference,"status":"queued"}),
                None,
            ),
        )
        .await
        .unwrap();
    }
    let mut update = call(
        "update",
        json!({"status":"sent"}),
        Some(json!({"reference":{"_eq":"one"}})),
    );
    let preview = tool.execute(&update).await.unwrap();
    let next: WriteParams = serde_json::from_value(preview["next_call"]["args"].clone()).unwrap();
    apply(
        &tool,
        call(
            "update",
            json!({"status":"changed"}),
            Some(json!({"reference":{"_eq":"one"}})),
        ),
    )
    .await
    .unwrap();
    assert!(tool
        .execute(&next)
        .await
        .unwrap_err()
        .to_string()
        .contains("stale"));
    update
        .options
        .insert("filter".into(), json!({"status":{"_ne":"missing"}}));
    let over_limit = Tool::call(
        &tool,
        update.clone(),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(over_limit.contains("3 targets"), "{over_limit}");
    assert!(over_limit.contains("Narrow"), "{over_limit}");
    let over_limit_json: Value = serde_json::from_str(&over_limit).unwrap();
    assert_eq!(
        over_limit_json["recovery"]["args"]["argv"],
        json!(["mutate", "preview", "update"])
    );
    update
        .options
        .insert("filter".into(), json!({"reference":{"_eq":"none"}}));
    let zero_match = Tool::call(
        &tool,
        update.clone(),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(zero_match.contains("0 targets"), "{zero_match}");
    assert!(zero_match.contains("no matching records"), "{zero_match}");
    assert!(
        !zero_match.contains("Narrow"),
        "0-match must not say Narrow: {zero_match}"
    );
    let zero_match_json: Value = serde_json::from_str(&zero_match).unwrap();
    assert_eq!(
        zero_match_json["recovery"],
        json!({
            "tool": "db",
            "args": {
                "argv": ["query", "find"],
                "options": {
                    "collection": "Parcel",
                    "fields": ["_docID"],
                    "limit": 10
                }
            }
        })
    );
    for operation in ["update", "delete"] {
        let malformed = call(
            operation,
            json!({"status":"sent"}),
            Some(json!({"and":[{"eq":{"reference":"one"}}]})),
        );
        let error = tool.execute(&malformed).await.unwrap_err();
        assert!(format!("{error:#}").contains("unknown filter field/operator"));
    }
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn managed_credentials_scope_and_injection_are_refused() {
    let (db, tool) = fixture().await;
    let node = db.node.clone();
    for (collection, expected) in [
        ("Tools", "Gents-managed"),
        ("OAuthCredential", "credentials"),
        ("EvalVerdict", "protected"),
        ("Other", "outside"),
        ("Parcel) {bad", "identifier"),
    ] {
        let mut args = call("create", json!({"reference":"x"}), None);
        args.collection = Some(collection.into());
        let error = tool.execute(&args).await.unwrap_err();
        assert!(error.to_string().contains(expected), "{error}");
    }
    let error = tool
        .execute(&call("create", json!({"status) {bad":"x"}), None))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("identifier"), "{error}");
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn native_relationship_input_uses_the_target_document_id() {
    let node_db = gents_store::test_support::TestStore::start(
        "native-relationship-input-uses-the-targe",
        gents_session::test_support::no_lifecycle_plugins(),
    )
    .await;
    let node = node_db.node.clone();
    node.add_collection(
        "type Writer { name: String books: [Volume] } type Volume { title: String author: Writer }",
    )
    .await
    .unwrap();
    let tool = WriteTool::new(
        ConfigAccess::local(node.clone()),
        BTreeSet::from(["Writer".into(), "Volume".into()]),
        None,
    );
    let mut writer = call("create", json!({"name":"Nora"}), None);
    writer.collection = Some("Writer".into());
    let receipt = apply(&tool, writer).await.unwrap();
    let id = receipt["effect"]["documents"][0]["_docID"]
        .as_str()
        .unwrap();
    let mut volume = call("create", json!({"title":"First","author":id}), None);
    volume.collection = Some("Volume".into());
    apply(&tool, volume).await.unwrap();
    let rows = ConfigAccess::local(node.clone())
        .execute("{Volume {title author {name}}}")
        .await
        .unwrap();
    assert_eq!(rows["data"]["Volume"][0]["author"]["name"], "Nora");
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn a_collection_grant_cannot_bypass_native_document_acp() {
    use gents_store::identity::NodeIdentity;
    let home = tempfile::tempdir().unwrap();
    let runtime_path = home.path().join("runtime.key");
    let runtime = gents_store::identity::KeyIdentity::load_or_create(&runtime_path, None).unwrap();
    let user =
        gents_store::identity::KeyIdentity::load_or_create(home.path().join("user.key"), None)
            .unwrap();
    let binding = gents_store::identity::provision_agent_identity(&runtime).unwrap();
    let reader = gents_store::identity::resolve_agent_identity(&runtime, &binding).unwrap();
    let key = gents_store::identity::load_file_identity(&runtime_path)
        .unwrap()
        .private_key_bytes();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}/api/v0/graphql", listener.local_addr().unwrap());
    let node = Arc::new(
        defra_node::Node::builder()
            .with_node_identity_did(runtime.did())
            .with_signing_key(defra_node::SigningKey::Ed25519(key))
            .with_node_acp_enabled()
            .with_http(defra_node::HttpConfig::with_listener(listener).unwrap())
            .build()
            .await
            .unwrap(),
    );
    let administrator =
        ConfigAccess::local_as(node.clone(), identity::Did::new(runtime.did()).unwrap());
    // Beyond the baseline, production Agents hold CollectionGet through datastore tools and
    // DocumentDelete through goal-create or self-config node operation sources.
    for did in [user.did(), reader.did()] {
        for permission in [
            acp::NodePermission::CollectionGet,
            acp::NodePermission::DocumentRead,
            acp::NodePermission::DocumentUpdate,
            acp::NodePermission::DocumentDelete,
            acp::NodePermission::DacRelationAdd,
        ] {
            administrator
                .grant_node_permission(&identity::Did::new(did).unwrap(), permission)
                .await
                .unwrap();
        }
    }
    let policy = node
        .add_dac_policy_as(
            &defra_core::RequestContext::default().with_identity(Some(runtime.did().to_owned())),
            "name: Application write ACP\nresources:\n  - name: parcels\n    relations:\n      - name: reader\n    permissions:\n      - name: read\n        expr: reader\n      - name: update\n      - name: delete\n",
        )
        .await
        .unwrap();
    let schema = format!("type Parcel @policy(id: \"{}\", resource: \"parcels\") {{ reference: String status: String }}",gents_store::graphql::escape_graphql_string(&policy));
    node.add_collection(&gents_protocol::schemas::HomePolicyIds::node_store().render(&schema))
        .await
        .unwrap();
    let owner = ConfigAccess::Graphql(
        gents_store::config_client::GraphqlEndpoint::as_principal(endpoint, user.did())
            .with_client_signing_capability(user.client_signing_capability().unwrap())
            .unwrap()
            .with_client_signed_agent_creates(),
    );
    let created = owner
        .transact_write("test.application_acp.create", |txn| {
            let schema = &schema;
            Box::pin(async move {
                txn.execute_client_signed_create(
            "mutation($input: ParcelMutationInputArg!) { create_Parcel(input:$input) {_docID} }",
            &json!({"input":{"reference":"PRIVATE","status":"queued"}}), schema,
        ).await
            })
        })
        .await
        .unwrap();
    let doc_id = gents_store::graphql::created_doc_id(&created, "Parcel").unwrap();
    let owners = owner
        .transact_readonly("test.application_acp.owner", |txn| {
            let doc_id = &doc_id;
            Box::pin(async move {
                txn.document_owners("Parcel", std::slice::from_ref(doc_id))
                    .await
            })
        })
        .await
        .unwrap();
    assert_eq!(
        owners[0].owner.as_ref().map(|did| did.as_str()),
        Some(user.did())
    );
    let reader_did = identity::Did::new(reader.did()).unwrap();
    owner
        .add_actor_relationship("Parcel", &doc_id, "reader", &reader_did)
        .await
        .unwrap();
    let reader_actor = defra_node::AcpIdentity::Authenticated(reader_did.clone());
    for (permission, expected) in [
        (defra_node::DocumentPermission::Read, true),
        (defra_node::DocumentPermission::Update, false),
        (defra_node::DocumentPermission::Delete, false),
    ] {
        assert_eq!(
            node.document_acp()
                .check_doc_access(&reader_actor, permission, &policy, "parcels", &doc_id)
                .await
                .unwrap(),
            expected
        );
    }
    let reader_access =
        ConfigAccess::local_managed_agent(node.clone(), reader_did.clone(), reader.as_ref())
            .unwrap();
    let reader = WriteTool::new(
        reader_access,
        BTreeSet::from(["Parcel".into()]),
        Some(reader_did),
    );
    let filter = json!({"reference":{"_eq":"PRIVATE"}});
    assert!(apply(
        &reader,
        call("update", json!({"status":"changed"}), Some(filter.clone()))
    )
    .await
    .is_err());
    assert!(apply(&reader, call("delete", Value::Null, Some(filter)))
        .await
        .is_err());
    let rows = owner.execute("{Parcel{reference status}}").await.unwrap();
    assert_eq!(rows["data"]["Parcel"][0]["status"], "queued");
    node.shutdown().await.expect("node shutdown");
}

async fn run_write_tool(tool: &WriteTool, args: Value) -> std::result::Result<Value, Value> {
    match Tool::call(
        tool,
        serde_json::from_value(args).unwrap(),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    {
        Ok(text) => Ok(serde_json::from_str(&text).unwrap()),
        Err(error) => Err(serde_json::from_str(&error.to_string()).unwrap()),
    }
}

#[nuclei::test]
async fn definition_documents_options_input_filter_max_targets_and_digest() {
    let (db, tool) = fixture().await;
    let node = db.node.clone();
    let db_tool = gents_tools::builtin::db::DbTool::for_mutate(std::sync::Arc::new(tool));
    let def = Tool::definition(&db_tool, String::new()).await;

    assert_eq!(def.name, "db");
    assert!(
        def.description.contains("mutate") && def.description.contains("help"),
        "{}",
        def.description
    );
    let all_help = ["create", "update", "delete"]
        .into_iter()
        .map(|verb| gents_tools::builtin::db::mutate_help(Some(verb), false, false).unwrap())
        .collect::<Vec<_>>()
        .join("\n");
    let unprivileged_overview = gents_tools::builtin::db::mutate_help(None, false, false).unwrap();
    assert!(!unprivileged_overview.contains("config"));
    assert!(!unprivileged_overview.contains("db schema"));
    for key in ["input", "filter", "max_targets", "digest", "1–100"] {
        assert!(
            all_help.contains(key),
            "mutate help must document {key}: {all_help}"
        );
    }
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn help_with_collection_and_fields_option_mistake_recover_cleanly() {
    let (db, tool) = fixture().await;
    let node = db.node.clone();

    for help_args in [
        json!({"argv": ["help"], "collection": "Parcel"}),
        json!({"argv": ["help", "create"], "collection": "Parcel"}),
        json!({"argv": ["preview", "create", "--help"], "collection": "Parcel", "options": {"fields": {"reference": "S0"}}}),
    ] {
        let ok = run_write_tool(&tool, help_args.clone()).await.unwrap();
        assert!(
            ok["help"].as_str().is_some_and(|s| !s.is_empty()),
            "{help_args}: {ok}"
        );
    }
    let err = run_write_tool(
        &tool,
        json!({"argv": ["help"], "options": {"input": {"reference": "S0"}}}),
    )
    .await
    .unwrap_err();
    assert_eq!(
        err["recovery"],
        json!({"tool": "db", "args": {"argv": ["help", "mutate"]}})
    );

    let err = run_write_tool(
        &tool,
        json!({"argv": ["preview", "create"], "collection": "Parcel", "options": {"fields": {"reference": "S1", "status": "queued"}}}),
    )
    .await
    .unwrap_err();
    assert!(
        err["error"]
            .as_str()
            .unwrap()
            .contains("use options.input (not \"fields\")"),
        "{err}"
    );
    assert_eq!(
        err["recovery"],
        json!({"tool": "db", "args": {"argv": ["mutate", "preview", "create"], "options": {"collection": "Parcel", "input": {"reference": "S1", "status": "queued"}}}})
    );
    let preview = run_write_tool(&tool, err["recovery"]["args"].clone())
        .await
        .unwrap();
    assert_eq!(preview["effect"]["operation"], "create");

    let err = run_write_tool(
        &tool,
        json!({"argv": ["create"], "collection": "Parcel", "options": {"fields": {"reference": "S2", "status": "queued"}}}),
    )
    .await
    .unwrap_err();
    assert_eq!(
        err["recovery"]["args"]["argv"],
        json!(["mutate", "preview", "create"])
    );
    assert_eq!(
        err["recovery"]["args"]["options"]["input"],
        json!({"reference": "S2", "status": "queued"})
    );
    run_write_tool(&tool, err["recovery"]["args"].clone())
        .await
        .unwrap();

    let conflict = run_write_tool(
        &tool,
        json!({"argv": ["preview", "create"], "collection": "Parcel", "options": {"fields": {"reference": "A"}, "input": {"reference": "B"}}}),
    )
    .await
    .unwrap_err();
    assert!(
        conflict["error"]
            .as_str()
            .unwrap()
            .contains("use options.input (not \"fields\")"),
        "{conflict}"
    );
    assert_eq!(
        conflict["recovery"],
        json!({"tool": "db", "args": {"argv": ["help", "mutate", "create"]}})
    );

    let positional = run_write_tool(
        &tool,
        json!({"argv": ["preview", "create", "Parcel"], "options": {"input": {"reference": "S3", "status": "queued"}}}),
    )
    .await
    .unwrap_err();
    assert!(
        positional["error"].as_str().unwrap().contains("collection"),
        "{positional}"
    );
    assert_eq!(
        positional["recovery"],
        json!({"tool": "db", "args": {"argv": ["mutate", "preview", "create"], "options": {"collection": "Parcel", "input": {"reference": "S3", "status": "queued"}}}})
    );
    run_write_tool(&tool, positional["recovery"]["args"].clone())
        .await
        .unwrap();

    let rows = ConfigAccess::local(node.clone())
        .execute("{Parcel{_docID}}")
        .await
        .unwrap();
    assert_eq!(rows["data"]["Parcel"], json!([]));

    // Alias options doc/values/data and delete doc_id/input rewrite cleanly into valid preview calls.
    for key in ["doc", "values", "data"] {
        let err = run_write_tool(
            &tool,
            json!({
                "argv": ["preview", "create"],
                "collection": "Parcel",
                "options": {key: {"reference": format!("alias-{key}"), "status": "queued"}}
            }),
        )
        .await
        .unwrap_err();
        assert!(
            err["error"].as_str().unwrap().contains("use options.input"),
            "{key}: {err}"
        );
        assert_eq!(
            err["recovery"]["args"]["argv"],
            json!(["mutate", "preview", "create"])
        );
        assert_eq!(
            err["recovery"]["args"]["options"]["input"]["reference"],
            json!(format!("alias-{key}"))
        );
    }

    let del_doc_id = run_write_tool(
        &tool,
        json!({
            "argv": ["preview", "delete"],
            "collection": "Parcel",
            "options": {"doc_id": "bae-123"}
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(
        del_doc_id["recovery"],
        json!({
            "tool": "db",
            "args": {
                "argv": ["mutate", "preview", "delete"],
                "options": {
                    "collection": "Parcel",
                    "filter": {"_docID": {"_eq": "bae-123"}},
                    "max_targets": 1
                }
            }
        })
    );

    let del_input = run_write_tool(
        &tool,
        json!({
            "argv": ["preview", "delete"],
            "collection": "Parcel",
            "options": {"input": {"reference": "S9"}}
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(
        del_input["recovery"],
        json!({
            "tool": "db",
            "args": {
                "argv": ["mutate", "preview", "delete"],
                "options": {
                    "collection": "Parcel",
                    "filter": {"reference": {"_eq": "S9"}},
                    "max_targets": 1
                }
            }
        })
    );

    // Write-only caller lists available non-internal schema fields on unknown field without
    // pointing to ungranted query/schema/tools commands.
    let write_only = WriteTool::new(
        ConfigAccess::local(node.clone()),
        BTreeSet::from(["Parcel".into()]),
        None,
    );
    let unknown_field = run_write_tool(
        &write_only,
        json!({
            "argv": ["preview", "create"],
            "collection": "Parcel",
            "options": {"input": {"bogus": "x"}}
        }),
    )
    .await
    .unwrap_err();
    let msg = unknown_field["error"].as_str().unwrap();
    assert!(
        msg.contains("available fields: payload, reference, status, tags"),
        "{msg}"
    );
    assert_eq!(
        unknown_field["recovery"],
        json!({"tool": "db", "args": {"argv": ["help", "mutate"]}})
    );

    let ungranted_col = run_write_tool(
        &write_only,
        json!({
            "argv": ["preview", "create"],
            "collection": "Other",
            "options": {"input": {"reference": "x"}}
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(
        ungranted_col["recovery"],
        json!({"tool": "db", "args": {"argv": ["help", "mutate"]}})
    );

    node.shutdown().await.expect("node shutdown");
}

mod plugin {
    use super::*;
    use crate::data::{OnConflict, Stamp, StampContext};
    use gents_pack::plugin::store::PluginData;
    use gents_protocol::job::{DataOp, DataWrite, PluginDataDeclaration};
    use std::collections::BTreeMap;

    struct Fixture {
        node: Arc<defra_node::Node>,
        runtime: identity::Did,
        agent: Arc<dyn gents_store::identity::NodeIdentity>,
        _db: gents_store::test_support::TestStore,
    }

    impl std::ops::Deref for Fixture {
        type Target = Arc<defra_node::Node>;
        fn deref(&self) -> &Self::Target {
            &self.node
        }
    }

    async fn node() -> Fixture {
        use gents_store::identity::NodeIdentity;
        let db = gents_store::test_support::TestStore::start(
            "application-write-plugin",
            gents_session::test_support::no_lifecycle_plugins(),
        )
        .await;
        let node = db.node.clone();
        let runtime = gents_store::test_support::held_runtime_identity(db.node_identity.did());
        let binding = gents_store::identity::provision_agent_identity(&runtime).unwrap();
        let agent = gents_store::identity::resolve_agent_identity(&runtime, &binding).unwrap();
        let runtime_did = identity::Did::new(runtime.did()).unwrap();
        let owner = ConfigAccess::local_as(node.clone(), runtime_did.clone());
        // Beyond the baseline, production Agents hold CollectionGet through datastore tools and
        // DocumentDelete through goal-create or self-config node operation sources.
        for permission in [
            acp::NodePermission::CollectionGet,
            acp::NodePermission::DocumentRead,
            acp::NodePermission::DocumentUpdate,
            acp::NodePermission::DocumentDelete,
        ] {
            owner
                .grant_node_permission(&identity::Did::new(agent.did()).unwrap(), permission)
                .await
                .unwrap();
        }
        node.add_collection("type Note { owner: String body: String tags: [String] }
             type Keyed { owner: String key: String @index(unique: true) body: String created_at: String }
             type Twin { owner: String key: String body: String created_at: String }",
        )
        .await
        .unwrap();
        Fixture {
            node,
            runtime: runtime_did,
            agent,
            _db: db,
        }
    }

    fn grant(collections: &[&str]) -> PluginData {
        PluginData {
            declaration: PluginDataDeclaration {
                collections: collections.iter().map(|c| (*c).into()).collect(),
                ops: vec!["insert".into(), "update".into(), "delete".into()],
                stamped: BTreeMap::from([("owner".to_owned(), Stamp::CallerDid)]),
            },
            collection_fields: collections
                .iter()
                .map(|c| ((*c).to_owned(), vec!["owner".to_owned(), "body".to_owned()]))
                .collect(),
            unique_keys: BTreeMap::new(),
        }
    }

    fn keyed_grant(collection: &str, keys: &[&[&str]]) -> PluginData {
        let mut grant = grant(&[collection]);
        grant.collection_fields.insert(
            collection.into(),
            ["owner", "key", "body", "created_at"]
                .map(String::from)
                .to_vec(),
        );
        grant.unique_keys.insert(
            collection.into(),
            keys.iter()
                .map(|key| key.iter().map(|f| (*f).to_owned()).collect())
                .collect(),
        );
        grant
    }

    fn insert_with(collection: &str, fields: Value, on_conflict: Option<OnConflict>) -> DataWrite {
        DataWrite {
            on_conflict,
            ..write(DataOp::Insert, collection, None, fields)
        }
    }

    fn stamps(node: &Fixture) -> StampContext {
        StampContext::Callback {
            caller_did: node.agent.did().into(),
        }
    }

    fn write(op: DataOp, collection: &str, doc_id: Option<&str>, fields: Value) -> DataWrite {
        DataWrite {
            op,
            collection: collection.into(),
            doc_id: doc_id.map(Into::into),
            fields: fields.as_object().cloned().unwrap(),
            on_conflict: None,
        }
    }

    async fn apply_all(
        node: &Fixture,
        grant: &PluginData,
        writes: Vec<DataWrite>,
    ) -> Result<Vec<Value>> {
        let actor = identity::Did::new(node.agent.did())?;
        let access = ConfigAccess::local_managed_agent(
            node.node.clone(),
            actor.clone(),
            node.agent.as_ref(),
        )?;
        let stamps = stamps(node);
        access
            .transact_write("plugin_writes_test", |txn| {
                let writes = writes.clone();
                let actor = actor.clone();
                let stamps = stamps.clone();
                Box::pin(async move {
                    apply_plugin_writes_in_txn(txn, &actor, grant, &stamps, writes).await
                })
            })
            .await
    }

    async fn notes(node: &Fixture) -> Value {
        ConfigAccess::local_as(node.node.clone(), node.runtime.clone())
            .execute("{Note{_docID owner body tags}}")
            .await
            .unwrap()["data"]["Note"]
            .clone()
    }

    #[nuclei::test]
    async fn plugin_insert_update_and_delete_commit() {
        let node = node().await;
        let grant = grant(&["Note"]);
        let receipts = apply_all(
            &node,
            &grant,
            vec![write(
                DataOp::Insert,
                "Note",
                None,
                json!({"body": "a \" } b", "tags": []}),
            )],
        )
        .await
        .unwrap();
        let doc_id = receipts[0]["_docID"].as_str().unwrap().to_owned();
        assert_eq!(notes(&node).await[0]["body"], "a \" } b");
        assert!(notes(&node).await[0]["tags"].is_null());
        apply_all(
            &node,
            &grant,
            vec![write(
                DataOp::Update,
                "Note",
                Some(&doc_id),
                json!({"body": "changed"}),
            )],
        )
        .await
        .unwrap();
        assert_eq!(notes(&node).await[0]["body"], "changed");
        apply_all(
            &node,
            &grant,
            vec![write(DataOp::Delete, "Note", Some(&doc_id), json!({}))],
        )
        .await
        .unwrap();
        assert_eq!(notes(&node).await, json!([]));
        node.shutdown().await.expect("node shutdown");
    }

    #[nuclei::test]
    async fn plugin_writes_to_protected_collections_follow_the_model() {
        let node = node().await;
        for case in gents_lean_vocab::families::datastore_protection_plugin_write::cases() {
            let collection = case.input.collection.as_str();
            let outcome = apply_all(
                &node,
                &grant(&[collection]),
                vec![write(
                    DataOp::Insert,
                    collection,
                    None,
                    json!({"body": "x"}),
                )],
            )
            .await;
            case.check(
                outcome.is_err_and(|error| error.to_string().contains("declared data grant")),
            );
        }
        node.shutdown().await.expect("node shutdown");
    }

    #[nuclei::test]
    async fn plugin_write_to_runtime_or_ungranted_collection_is_refused() {
        let node = node().await;
        for (granted, target) in [("AgentRequest", "AgentRequest"), ("Other", "Note")] {
            let error = apply_all(
                &node,
                &grant(&[granted]),
                vec![write(DataOp::Insert, target, None, json!({"body": "x"}))],
            )
            .await
            .unwrap_err();
            assert!(
                error.to_string().contains("declared data grant"),
                "{target}: {error:#}"
            );
        }
        assert_eq!(notes(&node).await, json!([]));
        node.shutdown().await.expect("node shutdown");
    }

    #[nuclei::test]
    async fn one_failing_plugin_write_commits_nothing() {
        let node = node().await;
        let error = apply_all(
            &node,
            &grant(&["Note"]),
            vec![
                write(DataOp::Insert, "Note", None, json!({"body": "kept?"})),
                write(DataOp::Insert, "Note", None, json!({"missing_field": "x"})),
            ],
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("missing_field"), "{error:#}");
        assert_eq!(notes(&node).await, json!([]));
        node.shutdown().await.expect("node shutdown");
    }

    #[nuclei::test]
    async fn stamped_values_come_from_host_facts() {
        let node = node().await;
        let grant = grant(&["Note"]);
        apply_all(
            &node,
            &grant,
            vec![write(DataOp::Insert, "Note", None, json!({"body": "x"}))],
        )
        .await
        .unwrap();
        assert_eq!(notes(&node).await[0]["owner"], node.agent.did());
        let forged = apply_all(
            &node,
            &grant,
            vec![write(
                DataOp::Insert,
                "Note",
                None,
                json!({"body": "y", "owner": "did:key:guest"}),
            )],
        )
        .await;
        assert!(forged.is_err());
        assert_eq!(notes(&node).await.as_array().unwrap().len(), 1);
        node.shutdown().await.expect("node shutdown");
    }
    async fn rows_under(node: &Fixture, collection: &str, key: &str) -> Vec<(String, String)> {
        let response = ConfigAccess::local_as(node.node.clone(), node.runtime.clone())
            .execute(&format!(
                "{{{collection}(filter: {{key: {{_eq: \"{}\"}}}}) {{_docID body}}}}",
                gents_store::graphql::escape_graphql_string(key)
            ))
            .await
            .unwrap();
        response["data"][collection]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| {
                (
                    row["_docID"].as_str().unwrap().to_owned(),
                    row["body"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    }

    #[nuclei::test]
    async fn on_conflict_inserts_resolve_as_the_lean_model() {
        use gents_lean_vocab::families::plugin_data_writes_conflict::{ConflictOutput, RowWire};
        let node = node().await;
        for case in
            gents_lean_vocab::families::plugin_data_writes_conflict::cases::<String, OnConflict>()
        {
            let i = &case.input;
            let seeding = keyed_grant(&i.collection, &[&["key"]]);
            for index in 0..i.stored.len() {
                apply_all(
                    &node,
                    &seeding,
                    vec![insert_with(
                        &i.collection,
                        json!({"key": i.key, "body": format!("s{index}")}),
                        None,
                    )],
                )
                .await
                .unwrap();
            }
            let mut stored = rows_under(&node, &i.collection, &i.key).await;
            stored.sort();
            for ((doc_id, _), created_at) in stored.iter().zip(&i.stored) {
                if let Some(month) = created_at {
                    apply_all(
                        &node,
                        &seeding,
                        vec![write(
                            DataOp::Update,
                            &i.collection,
                            Some(doc_id.as_str()),
                            json!({"created_at": format!("2026-{month:02}")}),
                        )],
                    )
                    .await
                    .unwrap();
                }
            }
            let mut fields = json!({
                "body": i.same_as.map_or("fresh".to_owned(), |rank| stored[rank as usize].1.clone())
            });
            if i.key_present {
                fields["key"] = json!(i.key);
            }
            let keys: &[&[&str]] = match i.unique_keys {
                0 => &[],
                1 => &[&["key"]],
                2 => &[&["key"], &["body"]],
                count => panic!("unmodelled unique-key count {count}"),
            };
            let result = apply_all(
                &node,
                &keyed_grant(&i.collection, keys),
                vec![insert_with(&i.collection, fields, Some(i.on_conflict))],
            )
            .await;
            let rank_of = |doc_id: &str| {
                stored
                    .iter()
                    .position(|(stored_id, _)| stored_id == doc_id)
                    .map(|rank| rank as u64)
            };
            let (receipt, existing, error) = match &result {
                Ok(receipts) if receipts[0] == json!({"duplicate": true}) => {
                    (Some("duplicate".to_owned()), None, None)
                }
                Ok(receipts) => {
                    let receipt = receipts[0].as_object().unwrap();
                    assert_eq!(receipt.len(), 1, "{:?}: {receipt:?}", case.input);
                    match rank_of(receipt["_docID"].as_str().unwrap()) {
                        Some(rank) => (Some("existing".to_owned()), Some(rank), None),
                        None => (Some("inserted".to_owned()), None, None),
                    }
                }
                Err(error) => (None, None, Some(error.root_cause().to_string())),
            };
            let mut rows: Vec<RowWire> = rows_under(&node, &i.collection, &i.key)
                .await
                .into_iter()
                .map(|(doc_id, body)| RowWire {
                    rank: rank_of(&doc_id),
                    body: stored
                        .iter()
                        .position(|(_, stored_body)| *stored_body == body)
                        .map(|rank| rank as u64),
                })
                .collect();
            rows.sort_by_key(|row| (row.rank.is_none(), row.rank));
            case.check(ConflictOutput {
                receipt,
                existing,
                error,
                rows,
            });
        }
        node.shutdown().await.expect("node shutdown");
    }

    #[nuclei::test]
    async fn db_advertised_verbs_conform_to_lean_with_real_write_tool() {
        use gents_lean_vocab::families::tool_policy_advertised_surface_db_advertised_verbs as family;
        use gents_tools::builtin::db::DbTool;

        let db = gents_store::test_support::TestStore::start(
            "db-advertised-verbs",
            gents_session::test_support::no_lifecycle_plugins(),
        )
        .await;
        let node = db.node.clone();
        node.add_collection("type Shipment { reference: String status: String }")
            .await
            .unwrap();
        let env = gents_loop::tool::ToolCallEnvelope::default();
        let cases = family::cases();
        assert_eq!(cases.len(), 16);

        let write_tool = Arc::new(
            WriteTool::new(
                ConfigAccess::local(node.clone()),
                BTreeSet::from(["Shipment".into()]),
                None,
            )
            .with_capabilities(gents_tools::plugin_host::DbWriteCapabilities {
                query_scope: CollectionScope::restricted(vec!["Other".into()]),
                has_schema: false,
                holds_tools: false,
            }),
        );

        // Zero-target and unknown-field write errors never recommend `db query` for a writable
        // collection excluded from `query_scope`.
        let scoped_db =
            DbTool::for_mutate(Arc::clone(&write_tool) as Arc<dyn gents_loop::tool::ToolDyn>);
        let unknown_field = scoped_db
            .call(
                serde_json::from_value(json!({
                    "argv": ["mutate", "preview", "create"],
                    "options": {"collection": "Shipment", "input": {"bogus": "x"}}
                }))
                .unwrap(),
                &env,
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(
            !unknown_field.contains("query"),
            "must not recommend unqueryable Shipment query: {unknown_field}"
        );
        assert!(
            unknown_field.contains("reference") && unknown_field.contains("status"),
            "unknown field must list schema fields inline: {unknown_field}"
        );

        let zero_targets = scoped_db
            .call(
                serde_json::from_value(json!({
                    "argv": ["mutate", "preview", "update"],
                    "options": {
                        "collection": "Shipment",
                        "filter": {"reference": {"_eq": "missing"}},
                        "max_targets": 1,
                        "input": {"status": "done"}
                    }
                }))
                .unwrap(),
                &env,
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(
            !zero_targets.contains(r#"["query","find"]"#),
            "must not recommend query find for unqueryable collection: {zero_targets}"
        );

        for case in cases {
            let mut tool = DbTool::new();
            if case.input.has_schema {
                tool = tool.with_schema(gents_tools::builtin::schema_help::SchemaTool::new(
                    node.clone(),
                ));
            }
            if case.input.has_query {
                tool = tool.with_query(
                    gents_session::defra_tools::defra_query::DefraQueryTool::new(
                        node.clone(),
                        CollectionScope::all(),
                    ),
                );
            }
            if case.input.has_mutate {
                tool =
                    tool.with_mutate(Arc::clone(&write_tool) as Arc<dyn gents_loop::tool::ToolDyn>);
            }
            if case.input.has_p2p {
                tool = tool.with_p2p(gents_tools::builtin::p2p::P2pTool::new(
                    node.clone(),
                    None,
                    None,
                    false,
                ));
            }

            let advertised = tool.advertised_verbs();
            case.check(advertised.iter().map(|verb| (*verb).to_owned()).collect());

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

            for domain in ["schema", "query", "mutate", "p2p"] {
                let expected = advertised.contains(&domain);
                let quoted = format!("\"{domain}\"");
                assert_eq!(
                    def.description.contains(domain),
                    expected,
                    "{domain} description mismatch for {:?}: {}",
                    case.input,
                    def.description
                );
                assert_eq!(
                    argv_desc.contains(&quoted),
                    expected,
                    "{domain} schema mismatch for {:?}: {argv_desc}",
                    case.input
                );
                assert_eq!(
                    top_help["granted"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|v| v == domain),
                    expected,
                    "{domain} granted array mismatch for {:?}: {top_help}",
                    case.input
                );
                assert_eq!(
                    top_help["examples"].get(domain).is_some(),
                    expected,
                    "{domain} examples mismatch for {:?}: {top_help}",
                    case.input
                );
                assert_eq!(
                    top_help_text.contains(domain),
                    expected,
                    "{domain} top help text mismatch for {:?}: {top_help_text}",
                    case.input
                );
                if !expected {
                    let empty_err = tool
                        .call(serde_json::from_value(json!({"argv": []})).unwrap(), &env)
                        .await
                        .unwrap_err()
                        .to_string();
                    assert!(
                        !empty_err.contains(domain),
                        "empty_err leaked {domain}: {empty_err}"
                    );
                    if domain == "mutate" {
                        let help_ok: Value = serde_json::from_str(
                            &tool
                                .call(
                                    serde_json::from_value(json!({"argv": ["help", "mutate"]}))
                                        .unwrap(),
                                    &env,
                                )
                                .await
                                .expect("mutate help should succeed read-only when ungranted"),
                        )
                        .unwrap();
                        assert_eq!(help_ok["granted"], json!(false), "{help_ok}");
                        assert!(
                            help_ok["grant_guidance"]
                                .as_str()
                                .unwrap()
                                .contains("not granted"),
                            "help mutate: {help_ok}"
                        );
                    } else {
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
            }
            assert!(def.description.contains("help"));
            assert!(argv_desc.contains("\"help\""));
        }

        node.shutdown().await.expect("node shutdown");
    }

    #[nuclei::test]
    async fn recreating_deleted_document_returns_actionable_tombstone_guidance() {
        let db = gents_store::test_support::TestStore::start(
            "mutate-tombstone-guidance",
            gents_session::test_support::no_lifecycle_plugins(),
        )
        .await;
        let node = db.node.clone();
        node.add_collection("type Parcel { code: String }")
            .await
            .unwrap();
        let tool = WriteTool::new(
            ConfigAccess::local(node.clone()),
            BTreeSet::from(["Parcel".into()]),
            None,
        );
        let env = gents_loop::tool::ToolCallEnvelope::default();

        let create_preview: Value = serde_json::from_str(
            &tool
                .call(
                    serde_json::from_value(json!({
                        "argv": ["mutate", "preview", "create"],
                        "options": {"collection": "Parcel", "input": {"code": "P-1"}}
                    }))
                    .unwrap(),
                    &env,
                )
                .await
                .unwrap(),
        )
        .unwrap();
        let created: Value = serde_json::from_str(
            &tool
                .call(
                    serde_json::from_value(create_preview["next_call"]["args"].clone()).unwrap(),
                    &env,
                )
                .await
                .unwrap(),
        )
        .unwrap();
        let doc_id = created["effect"]["documents"][0]["_docID"]
            .as_str()
            .unwrap()
            .to_owned();

        let del_preview: Value = serde_json::from_str(
            &tool
                .call(
                    serde_json::from_value(json!({
                        "argv": ["mutate", "preview", "delete"],
                        "options": {
                            "collection": "Parcel",
                            "filter": {"_docID": {"_eq": doc_id}},
                            "max_targets": 1
                        }
                    }))
                    .unwrap(),
                    &env,
                )
                .await
                .unwrap(),
        )
        .unwrap();
        tool.call(
            serde_json::from_value(del_preview["next_call"]["args"].clone()).unwrap(),
            &env,
        )
        .await
        .unwrap();

        let recreate_preview: Value = serde_json::from_str(
            &tool
                .call(
                    serde_json::from_value(json!({
                        "argv": ["mutate", "preview", "create"],
                        "options": {"collection": "Parcel", "input": {"code": "P-1"}}
                    }))
                    .unwrap(),
                    &env,
                )
                .await
                .unwrap(),
        )
        .unwrap();
        let err = tool
            .call(
                serde_json::from_value(recreate_preview["next_call"]["args"].clone()).unwrap(),
                &env,
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains(&doc_id), "{err}");
        assert!(
            err.contains("tombstone") && err.contains("Vary at least one field"),
            "{err}"
        );
        assert!(!err.contains("QueryResponseError"), "{err}");

        node.shutdown().await.expect("node shutdown");
    }
}
