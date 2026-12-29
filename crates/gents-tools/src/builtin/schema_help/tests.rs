use super::*;
use crate::builtin::db::DbTool;
use crate::surface::{AgentToolSurfaceConfig, ResolvedToolSelection, ToolCeiling};
use gents_loop::tool::Tool;
use gents_protocol::tool_names::DB_TOOL_NAME;

mod views;

fn args(value: Value) -> SchemaParams {
    serde_json::from_value(value).unwrap()
}

async fn call_raw(tool: &SchemaTool, value: Value) -> std::result::Result<String, String> {
    let is_db = value
        .get("argv")
        .and_then(Value::as_array)
        .is_some_and(|argv| {
            argv.first().and_then(Value::as_str) == Some("schema")
                || (argv.first().and_then(Value::as_str) == Some("help")
                    && argv.get(1).and_then(Value::as_str) == Some("schema"))
        });
    if is_db {
        Tool::call(
            &DbTool::for_schema(tool.clone()),
            serde_json::from_value(value).unwrap(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .map_err(|error| error.to_string())
    } else {
        tool.call_schema(args(value), &gents_loop::tool::ToolCallEnvelope::default())
            .await
            .map_err(|error| error.to_string())
    }
}

#[test]
fn concept_help_examples_use_supported_native_sdl() {
    let paths = help::PATHS;
    for path in paths {
        let words: Vec<_> = path.split_whitespace().map(str::to_owned).collect();
        let page = help::page(&words).unwrap_or_else(|error| panic!("{path}: {error}"));
        assert!(
            page.len() <= 2_600,
            "{path}: {} bytes; split into subtopics",
            page.len()
        );
        for fenced in page.split("```graphql\n").skip(1) {
            let (sdl, _) = fenced.split_once("```").expect("closed SDL example");
            let parsed = query::sdl_parse::parse_sdl_with_warnings(sdl)
                .unwrap_or_else(|error| panic!("{path}: {error}\n{sdl}"));
            assert!(parsed.warnings.is_empty(), "{path}: {:?}", parsed.warnings);
            schema::definition_validation::validate_new_collections(&parsed.collections)
                .unwrap_or_else(|error| panic!("{path}: {error}\n{sdl}"));
            schema::definition_validation::validate_new_collections_with_existing(
                &parsed.collections,
                &[],
            )
            .unwrap_or_else(|error| panic!("{path}: {error}\n{sdl}"));
        }
    }
    assert!(help::page(&[]).unwrap().len() < 2_000);
}

#[test]
fn branchable_help_records_the_operator_create_limit() {
    let page = help::page(&["collections".to_owned(), "branchable".to_owned()]).unwrap();
    assert!(
        page.contains("No operator route creates a document"),
        "{page}"
    );
    assert!(page.contains("client-signed and is refused"), "{page}");
    assert!(page.contains("Agent on the node"), "{page}");
}

#[test]
fn schema_help_explains_content_addressed_doc_id_and_field_removal() {
    let collections = help::page(&["collections".to_owned()]).unwrap();
    assert!(
        collections.contains("content-addressed")
            && collections.contains("DOCUMENT_ALREADY_EXISTS")
            && collections.contains("DOCUMENT_DELETED"),
        "{collections}"
    );

    let evolution = help::page(&["evolution".to_owned()]).unwrap();
    assert!(
        evolution.contains("cannot shift surviving field positions")
            && evolution.contains("leave obsolete fields unused"),
        "{evolution}"
    );
}

#[test]
fn concept_discovery_resolves_inventory_topics_without_failed_calls() {
    for (requested, canonical) in [
        ("collections fields", "fields"),
        ("collection fields types", "fields types"),
        ("collections relationships", "relationships"),
        ("collections indexes fulltext", "indexes fulltext"),
        ("collections create", "collection create"),
        ("fulltext", "indexes fulltext"),
        ("unique", "indexes unique"),
        ("index", "indexes"),
        ("index vector hnsw", "indexes vector hnsw"),
        ("diskann", "indexes vector diskann"),
        ("concepts SDL", ""),
    ] {
        let words = |text: &str| {
            text.split_whitespace()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            help::page(&words(requested)).unwrap(),
            help::page(&words(canonical)).unwrap()
        );
    }
    for path in help::PATHS {
        let words: Vec<_> = path.split_whitespace().map(str::to_owned).collect();
        assert_eq!(help::resolve(&words).unwrap(), words, "{path}");
    }
}

#[test]
fn discovery_does_not_guess_ambiguous_topics_or_arbitrary_plurals() {
    for topic in ["create", "get", "indexess", "collectionss"] {
        let path = vec![topic.to_owned()];
        assert!(help::resolve(&path).is_none(), "{topic}");
        assert!(help::page(&path).is_err(), "{topic}");
        assert!(help::recovery_path(&path).is_empty());
    }
}

#[test]
fn argument_recovery_does_not_choose_between_conflicting_sdl_inputs() {
    let request = args(
        json!({"argv":["collection","preview","create"],"options":{"schema":"type A { name: String }","sdl":"type B { name: String }"}}),
    );
    assert!(argument_correction(&request).is_none());
    let read = args(
        json!({"argv":["version","preview","get","exact-version"],"options":{"digest":"old"}}),
    );
    let (_, next) = argument_correction(&read).unwrap();
    assert_eq!(next.argv, ["version", "get", "exact-version"]);
    assert!(next.options.is_empty());
}

async fn call(tool: &SchemaTool, value: Value) -> Value {
    serde_json::from_str(&call_raw(tool, value).await.unwrap()).unwrap()
}
async fn apply(tool: &SchemaTool, mut value: Value) -> Value {
    value["argv"]
        .as_array_mut()
        .unwrap()
        .insert(1, json!("preview"));
    let preview = call(tool, value).await;
    call(tool, preview["next_call"]["args"].clone()).await
}
async fn node() -> gents_store::test_support::TestStore {
    gents_store::test_support::TestStore::start(
        "schema-help",
        gents_session::test_support::no_lifecycle_plugins(),
    )
    .await
}

/// Schema tool acting as a live Agent whose household owner's Tools select
/// the schema tool, on a node whose projector uses the runtime's tool ceiling.
async fn schema_agent_node() -> (gents_store::test_support::TestStore, SchemaTool) {
    use gents_documents::{DesiredStateApplyDocument, DesiredStateApplyPlan};
    use gents_store::identity::NodeIdentity;
    let db = gents_store::test_support::TestStore::start_with_tool_policy(
        "schema-help-agent",
        gents_session::test_support::no_lifecycle_plugins(),
        Arc::new(crate::surface::ToolCeiling::meta_only()),
    )
    .await;
    let signed_home =
        gents_documents::test_support::SignedHome::enroll(db, "schema-help-agent").await;
    let binding = gents_inference::test_support::default_agent(&signed_home).await;
    let (db, user, access) = signed_home.into_parts();
    let runtime = gents_store::test_support::held_runtime_identity(db.node_identity.did());
    // Selecting the schema tool projects schema permissions only an owner
    // holds; init makes the installing User the household owner.
    gents_store::identity::GrantSet::HouseholdOwner
        .grant(
            &ConfigAccess::local_as(db.node.clone(), identity::Did::new(runtime.did()).unwrap()),
            &identity::Did::new(user.did()).unwrap(),
        )
        .await
        .unwrap();
    let tools = json!({
        "node_did": runtime.did(),
        "tools_id": format!("{}:tools", binding.agent_did),
        "built_ins": {"enable_schema_tool": true}
    });
    let plan = DesiredStateApplyPlan::new(vec![DesiredStateApplyDocument {
        collection: gents_store::collection::Collection::Tools,
        add: tools.clone(),
        update: tools,
    }])
    .unwrap();
    access
        .transact_write("test.schema_agent.tools", |txn| {
            let plan = &plan;
            Box::pin(async move {
                gents_documents::apply_desired_state_plan(
                    txn,
                    plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
            })
        })
        .await
        .unwrap();
    let agent = gents_store::identity::resolve_agent_identity(&runtime, &binding).unwrap();
    let agent_did = identity::Did::new(agent.did()).unwrap();
    let tool = SchemaTool {
        node_did: runtime.did().to_owned(),
        access: ConfigAccess::local_managed_agent(db.node.clone(), agent_did, agent.as_ref())
            .unwrap(),
        home: None,
        caller: None,
        skill_pointers: Arc::default(),
    };
    (db, tool)
}

/// Schema tool acting as the node's runtime owner, the signed actor for the
/// node-owned collections these fixtures create and migrate.
fn runtime_owned_tool(node: &Arc<EmbeddedNode>) -> SchemaTool {
    let runtime = identity::Did::new(node.node_identity_did().unwrap()).unwrap();
    SchemaTool {
        node_did: runtime.to_string(),
        access: ConfigAccess::local_as(node.clone(), runtime),
        home: None,
        caller: None,
        skill_pointers: Arc::default(),
    }
}

#[nuclei::test]
async fn contracts_runtime_schema_publication_matches_lean() {
    for case in gents_lean_vocab::families::contracts_runtime_schema_publication::cases() {
        let db = node().await;
        let node = db.node.clone();
        let tool = SchemaTool::new(node.clone());
        let access = ConfigAccess::local(node.clone());
        let grant = case.input.grant;
        let compatible = case.input.compatible;
        let artifact = case.input.artifact;
        if !compatible {
            access
                .add_collection("type Probe { value: Int }")
                .await
                .unwrap();
        }
        let before = access.collection_version("Probe").await.unwrap();
        let surface = AgentToolSurfaceConfig::from_selection(
            "worker",
            ResolvedToolSelection {
                enable_schema_tool: grant,
                ..Default::default()
            },
            &ToolCeiling::meta_only(),
            Vec::new(),
        )
        .unwrap()
        .resolve(
            &node,
            node.node_identity_did().unwrap(),
            &crate::plugin_host::NoPluginHost,
        )
        .await
        .unwrap();
        let mut intent = json!({"argv":["collection","preview","create"],"options":{"sdl":"type Probe { value: String }"}});
        let preview = call_raw(&tool, intent.clone()).await;
        intent["argv"].as_array_mut().unwrap().remove(1);
        intent["options"]["digest"] = if artifact {
            preview
                .as_ref()
                .ok()
                .and_then(|v| serde_json::from_str::<Value>(v).ok())
                .map(|v| v["next_call"]["args"]["options"]["digest"].clone())
                .unwrap_or(json!("unavailable"))
        } else {
            json!("wrong")
        };
        let accepted = if surface.tool_names().contains(&DB_TOOL_NAME.to_owned()) {
            call_raw(&tool, intent).await.is_ok()
        } else {
            false
        };
        let installed = before != access.collection_version("Probe").await.unwrap();
        assert!(!surface.tool_names().contains(&"config".to_owned()));
        case.check(
            gents_lean_vocab::families::contracts_runtime_schema_publication::SchemaPublicationOutput {
                accepted,
                installed,
            },
        );
    }
}

#[nuclei::test]
async fn schema_publication_uses_agent_native_authority() {
    use gents_store::config_client::NodePermission;
    use gents_store::identity::{KeyIdentity, NodeIdentity};

    for case in gents_lean_vocab::families::contracts_schema_publication::cases() {
        let home = tempfile::tempdir().unwrap();
        let db = gents_store::test_support::TestStore::start(
            "schema-help-publication",
            gents_session::test_support::no_lifecycle_plugins(),
        )
        .await;
        let node = db.node.clone();
        let runtime = gents_store::test_support::held_runtime_identity(db.node_identity.did());
        let binding = gents_store::identity::provision_agent_identity(&runtime).unwrap();
        let agent = gents_store::identity::resolve_agent_identity(&runtime, &binding).unwrap();
        let agent_did = identity::Did::new(agent.did()).unwrap();
        let did_only =
            gents_store::identity::RegisteredIdentity::from_registered_did(agent.did(), None)
                .unwrap();
        assert!(matches!(
            SchemaTool::for_managed_agent(
                node.clone(),
                node.node_identity_did().unwrap(),
                None,
                &did_only
            ),
            Err(SchemaIdentityError::ConfigClient(
                gents_store::config_client::ConfigClientError::ManagedAgentSignerRequired
            ))
        ));
        let foreign_root =
            KeyIdentity::load_or_create(home.path().join("foreign.key"), None).unwrap();
        let foreign_binding =
            gents_store::identity::provision_agent_identity(&foreign_root).unwrap();
        let foreign_agent =
            gents_store::identity::resolve_agent_identity(&foreign_root, &foreign_binding).unwrap();
        assert!(matches!(
            SchemaTool::for_managed_agent(
                node.clone(),
                node.node_identity_did().unwrap(),
                None,
                foreign_agent.as_ref(),
            ),
            Err(SchemaIdentityError::ConfigClient(
                gents_store::config_client::ConfigClientError::TransactionActorMismatch
            ))
        ));
        let tool = SchemaTool::for_managed_agent(
            node.clone(),
            node.node_identity_did().unwrap(),
            None,
            agent.as_ref(),
        )
        .unwrap();
        assert!(
            call_raw(&tool, json!({"argv":["collection","list"]}))
                .await
                .is_err(),
            "collection discovery must honor the agent's native node permission"
        );
        let admin =
            ConfigAccess::local_as(node.clone(), identity::Did::new(runtime.did()).unwrap());
        admin
            .grant_node_permission(&agent_did, NodePermission::CollectionGet)
            .await
            .unwrap();
        if case.input.native_allowed {
            admin
                .grant_node_permission(&agent_did, NodePermission::CollectionPatch)
                .await
                .unwrap();
        }
        if !case.input.compatible {
            admin
                .add_collection("type AgentSchemaProbe { value: Int }")
                .await
                .unwrap();
        }
        let surface = AgentToolSurfaceConfig::from_selection(
            "worker",
            ResolvedToolSelection {
                enable_schema_tool: case.input.grant,
                ..Default::default()
            },
            &ToolCeiling::meta_only(),
            Vec::new(),
        )
        .unwrap()
        .resolve(
            &node,
            node.node_identity_did().unwrap(),
            &crate::plugin_host::NoPluginHost,
        )
        .await
        .unwrap();
        let before = ConfigAccess::local(node.clone())
            .collection_version("AgentSchemaProbe")
            .await
            .unwrap();
        let mut intent = json!({"argv":["collection","preview","create"],"options":{"sdl":"type AgentSchemaProbe { value: String }"}});
        let preview = call_raw(&tool, intent.clone()).await;
        intent["argv"].as_array_mut().unwrap().remove(1);
        intent["options"]["digest"] = if case.input.artifact {
            preview
                .as_ref()
                .ok()
                .and_then(|v| serde_json::from_str::<Value>(v).ok())
                .map(|v| v["next_call"]["args"]["options"]["digest"].clone())
                .unwrap_or(json!("unavailable"))
        } else {
            json!("wrong")
        };
        let accepted = if surface.tool_names().contains(&DB_TOOL_NAME.to_owned()) {
            call_raw(&tool, intent).await.is_ok()
        } else {
            false
        };
        let installed = before
            != ConfigAccess::local(node.clone())
                .collection_version("AgentSchemaProbe")
                .await
                .unwrap();
        node.shutdown().await.unwrap();
        case.check(
            gents_lean_vocab::families::contracts_schema_publication::SchemaPublicationOutput {
                accepted,
                installed,
            },
        );
    }
}

#[nuclei::test]
async fn schema_view_and_materialization_use_managed_agent_authority() {
    use gents_store::config_client::NodePermission;
    use gents_store::identity::NodeIdentity;

    let db = gents_store::test_support::TestStore::start(
        "schema-help-managed-agent",
        gents_session::test_support::no_lifecycle_plugins(),
    )
    .await;
    let node = db.node.clone();
    let runtime = gents_store::test_support::held_runtime_identity(db.node_identity.did());
    let binding = gents_store::identity::provision_agent_identity(&runtime).unwrap();
    let agent = gents_store::identity::resolve_agent_identity(&runtime, &binding).unwrap();
    let owner = ConfigAccess::local_as(node.clone(), identity::Did::new(runtime.did()).unwrap());
    owner
        .add_collection("type AgentViewInput { name: String }")
        .await
        .unwrap();
    for scratch in ["AgentScratch", "AgentScratchKept"] {
        owner
            .add_collection(
                &gents_protocol::schemas::HomePolicyIds::node_store()
                    .render(&format!("type {scratch} {{ name: String }}")),
            )
            .await
            .unwrap();
        owner
            .write(
                "schema_test.seed",
                &format!(r#"mutation {{ create_{scratch}(input:{{name:"row"}}) {{ _docID }} }}"#),
            )
            .await
            .unwrap();
    }
    for scratch in ["AgentScratch", "AgentScratchKept"] {
        let result = owner
            .execute(&format!("{{ {scratch} {{ _docID name }} }}"))
            .await
            .unwrap();
        assert_eq!(
            result["data"][scratch].as_array().unwrap().len(),
            1,
            "{result}"
        );
    }
    let actor_did = identity::Did::new(agent.did()).unwrap();
    let access =
        ConfigAccess::local_managed_agent(node.clone(), actor_did.clone(), agent.as_ref()).unwrap();
    assert!(access
        .add_schema_view(
            "AgentViewInput { name }",
            "type AgentViewDenied { name: String }"
        )
        .await
        .is_err());
    assert!(access
        .materialize_schema_collection("AgentViewInput")
        .await
        .is_err());
    assert!(access.truncate_collection("AgentScratch").await.is_err());
    assert!(access
        .remove_collections(&["AgentScratch".to_owned()])
        .await
        .is_err());

    let mut schema_surface = crate::surface::ToolPolicySurface::secure_minimal();
    schema_surface.schema_management = true;
    let permissions: Vec<_> = schema_surface
        .covered_node_operation_sources(false)
        .into_iter()
        .filter(|source| source.purpose == "schema")
        .map(|source| source.permission)
        .collect();
    for permission in &permissions {
        owner
            .grant_node_permission(&actor_did, *permission)
            .await
            .unwrap();
    }
    access
        .add_schema_view(
            "AgentViewInput { name }",
            "type AgentViewAllowed { name: String }",
        )
        .await
        .unwrap();
    access
        .materialize_schema_collection("AgentViewInput")
        .await
        .unwrap();
    assert!(permissions.contains(&NodePermission::CollectionTruncate));
    let kept_before_truncate = owner
        .execute("{ AgentScratchKept { _docID name } }")
        .await
        .unwrap();
    assert_eq!(
        kept_before_truncate["data"]["AgentScratchKept"]
            .as_array()
            .unwrap()
            .len(),
        1,
        "before truncate: {kept_before_truncate}"
    );
    access.truncate_collection("AgentScratch").await.unwrap();
    let kept_after_truncate = owner
        .execute("{ AgentScratchKept { _docID name } }")
        .await
        .unwrap();
    assert_eq!(
        kept_after_truncate["data"]["AgentScratchKept"]
            .as_array()
            .unwrap()
            .len(),
        1,
        "{kept_after_truncate}"
    );
    access
        .remove_collections(&["AgentScratch".to_owned()])
        .await
        .unwrap();
    assert!(owner
        .collection_version("AgentScratch")
        .await
        .unwrap()
        .is_none());
    for permission in &permissions {
        owner
            .revoke_node_permission(&actor_did, *permission)
            .await
            .unwrap();
    }
    assert!(access
        .truncate_collection("AgentScratchKept")
        .await
        .is_err());
    assert_eq!(
        owner
            .execute("{ AgentScratchKept { name } }")
            .await
            .unwrap()["data"]["AgentScratchKept"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(access
        .add_schema_view(
            "AgentViewInput { name }",
            "type AgentViewRevoked { name: String }"
        )
        .await
        .is_err());
    assert!(access
        .materialize_schema_collection("AgentViewInput")
        .await
        .is_err());
    node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn additive_recovery_preserves_documents_and_rejects_stale_preview() {
    let (db, tool) = schema_agent_node().await;
    let node = db.node.clone();
    let access = ConfigAccess::local(node.clone());
    let installed = apply(
        &tool,
        json!({"argv":["collection","create"],"options":{"sdl":"type WorkItem { title: String }"}}),
    )
    .await;
    assert_eq!(
        installed,
        json!({"committed":true,"result":{"collections":["WorkItem"]}})
    );
    ConfigAccess::write_local(
        &node,
        "schema_test.seed",
        r#"mutation { create_WorkItem(input:{title:"keep me"}) { _docID } }"#,
    )
    .await
    .unwrap();
    let original = access
        .collection_version("WorkItem")
        .await
        .unwrap()
        .unwrap();
    let intent = json!({"argv":["collection","preview","update"],"target_id":"WorkItem","options":{"patch":[{"op":"add","path":"/WorkItem/Fields/-","value":{"Name":"handoff_id","Kind":"String"}}]}});
    let preview = call(&tool, intent.clone()).await;
    assert_eq!(
        original,
        access
            .collection_version("WorkItem")
            .await
            .unwrap()
            .unwrap()
    );
    let applied = call(&tool, preview["next_call"]["args"].clone()).await;
    assert_eq!(applied["committed"], true);
    assert!(call_raw(&tool, preview["next_call"]["args"].clone())
        .await
        .unwrap_err()
        .contains("stale digest"));
    let rows = access
        .execute("{ WorkItem { title handoff_id } }")
        .await
        .unwrap();
    assert_eq!(rows["data"]["WorkItem"][0]["title"], "keep me");
    assert!(rows["data"]["WorkItem"][0]["handoff_id"].is_null());
    let versions = call(
        &tool,
        json!({"argv":["version","list"],"target_id":"WorkItem"}),
    )
    .await;
    assert_eq!(versions["versions"].as_array().unwrap().len(), 2);
    let current = access
        .collection_version("WorkItem")
        .await
        .unwrap()
        .unwrap();
    assert_ne!(original["VersionID"], current["VersionID"]);
    apply(
        &tool,
        json!({"argv":["collection","materialize"],"target_id":"WorkItem"}),
    )
    .await;
    apply(
        &tool,
        json!({"argv":["version","activate"],"target_id":original["VersionID"]}),
    )
    .await;
    assert_eq!(
        access
            .collection_version("WorkItem")
            .await
            .unwrap()
            .unwrap()["VersionID"],
        original["VersionID"]
    );
}

#[nuclei::test]
async fn schema_recovery_help_and_grant_are_independent_of_config() {
    let db = node().await;
    let node = db.node.clone();
    let tool = SchemaTool::new(node.clone());
    for path in [
        vec!["help"],
        vec!["help", "collection"],
        vec!["help", "version"],
        vec!["help", "migration"],
        vec!["help", "view"],
        vec!["help", "indexes", "vector", "hnsw"],
    ] {
        assert!(!call_raw(&tool, json!({"argv":path}))
            .await
            .unwrap()
            .is_empty());
    }
    for intent in [
        json!({"argv":["collection","preview","create"],"options":{"sdl":"type Bad { value: Bool }"}}),
        json!({"argv":["collection","get"],"target_id":"Missing"}),
    ] {
        let error = call_raw(&tool, intent).await.unwrap_err();
        let body: Value = serde_json::from_str(&error).unwrap();
        assert!(call_raw(&tool, body["recovery"]["args"].clone())
            .await
            .is_ok());
    }
    for missing_intent in [
        json!({"argv":["collection","get"],"target_id":"Missing"}),
        json!({"argv":["collection","preview","update"],"target_id":"Missing","options":{"patch":[{"op":"add","path":"/Missing/Fields/-","value":{"Name":"x","Kind":"String"}}]}}),
        json!({"argv":["collection","preview","empty"],"target_id":"Missing"}),
        json!({"argv":["collection","preview","remove"],"target_id":"Missing"}),
    ] {
        let error = call_raw(&tool, missing_intent.clone()).await.unwrap_err();
        let body: Value = serde_json::from_str(&error).unwrap();
        let msg = body["error"].as_str().unwrap();
        assert!(
            msg.contains("Missing") && msg.contains("not found"),
            "{missing_intent}: {body}"
        );
        assert_eq!(
            body["recovery"]["args"],
            json!({"argv": ["schema", "collection", "list"]}),
            "{missing_intent}: {body}"
        );
        assert!(call_raw(&tool, body["recovery"]["args"].clone())
            .await
            .is_ok());
    }
    let unknown_inventory_msg = collection_not_found_message("Missing", None);
    assert!(
        unknown_inventory_msg.contains("Missing")
            && !unknown_inventory_msg.contains("no application collections are installed"),
        "{unknown_inventory_msg}"
    );
    let truncated_msg = collection_not_found_message("Missing", Some((&["Alpha".to_owned()], 3)));
    assert!(
        truncated_msg.contains("Alpha") && truncated_msg.contains("(and 3 more)"),
        "{truncated_msg}"
    );
    let selection = ResolvedToolSelection {
        enable_self_config: true,
        self_config_categories: Some(vec!["automation".into()]),
        ..Default::default()
    };
    let surface = AgentToolSurfaceConfig::from_selection(
        "setup",
        selection,
        &ToolCeiling::meta_only(),
        Vec::new(),
    )
    .unwrap()
    .resolve(
        &node,
        node.node_identity_did().unwrap(),
        &crate::plugin_host::NoPluginHost,
    )
    .await
    .unwrap();
    assert!(!surface.tool_names().contains(&DB_TOOL_NAME.to_owned()));
    let error = call_raw(&tool, json!({"argv":["collection","preview","update"],"target_id":"Tools","options":{"patch":[{"op":"add","path":"/Tools/Fields/-","value":{"Name":"bad","Kind":"String"}}]}})).await.unwrap_err();
    assert!(error.contains("Gents-managed"));
}

/// A lens module whose `transform` returns `lens.next()`, so every record
/// passes through the host's lens path unchanged; `alloc` always answers
/// offset 1024 of its one page of memory.
const IDENTITY_LENS_WASM: &[u8] = &[
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x0a, 0x02, 0x60, 0x00, 0x01, 0x7f, 0x60,
    0x01, 0x7f, 0x01, 0x7f, 0x02, 0x0d, 0x01, 0x04, b'l', b'e', b'n', b's', 0x04, b'n', b'e', b'x',
    b't', 0x00, 0x00, 0x03, 0x03, 0x02, 0x01, 0x00, 0x05, 0x03, 0x01, 0x00, 0x01, 0x07, 0x1e, 0x03,
    0x06, b'm', b'e', b'm', b'o', b'r', b'y', 0x02, 0x00, 0x05, b'a', b'l', b'l', b'o', b'c', 0x00,
    0x01, 0x09, b't', b'r', b'a', b'n', b's', b'f', b'o', b'r', b'm', 0x00, 0x02, 0x0a, 0x0c, 0x02,
    0x05, 0x00, 0x41, 0x80, 0x08, 0x0b, 0x04, 0x00, 0x10, 0x00, 0x0b,
];

#[nuclei::test]
async fn inline_lens_migration_carries_existing_rows_through_native_owner() {
    let db = node().await;
    let node = db.node.clone();
    let tool = runtime_owned_tool(&node);
    let access = ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(node.node_identity_did().unwrap()).unwrap(),
    );
    apply(&tool,json!({"argv":["collection","create"],"options":{"sdl":"type FixtureDoc { name: String }"}})).await;
    access
        .write(
            "schema_test.lens_seed",
            r#"mutation { create_FixtureDoc(input:{name:"alice"}) { _docID } }"#,
        )
        .await
        .unwrap();
    let source = access
        .collection_version("FixtureDoc")
        .await
        .unwrap()
        .unwrap()["VersionID"]
        .as_str()
        .unwrap()
        .to_owned();
    let patch=apply(&tool,json!({"argv":["collection","update"],"target_id":"FixtureDoc","options":{"patch":[{"op":"add","path":"/FixtureDoc/Fields/-","value":{"Name":"label","Kind":"String"}},{"op":"replace","path":"/FixtureDoc/IsActive","value":false}]}})).await;
    assert!(patch["committed"].as_bool().unwrap_or(false), "{patch}");
    // The patch publishes an inactive version; collection_version names the
    // active one, so the destination is discovered through version list.
    let versions = call(
        &tool,
        json!({"argv":["version","list"],"target_id":"FixtureDoc"}),
    )
    .await;
    let dest = versions["versions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|version| version["IsActive"] == false && version["VersionID"] != source.as_str())
        .unwrap_or_else(|| panic!("patched inactive FixtureDoc version: {versions}"))["VersionID"]
        .as_str()
        .unwrap()
        .to_owned();
    let lens = defra_node::LensConfig::new(
        &source,
        &dest,
        defra_node::LensModule::from_bytes(IDENTITY_LENS_WASM.to_vec()),
    );
    let registered = apply(
        &tool,
        json!({"argv":["migration","set"],"options":{"config":lens}}),
    )
    .await;
    assert!(registered["result"]["lensId"].is_string(), "{registered}");
    apply(
        &tool,
        json!({"argv":["version","activate"],"target_id":dest}),
    )
    .await;
    let active = access
        .collection_version("FixtureDoc")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(active["VersionID"], dest.as_str(), "{active}");
    apply(
        &tool,
        json!({"argv":["collection","materialize"],"target_id":"FixtureDoc"}),
    )
    .await;
    let rows = access
        .execute("{ FixtureDoc { name label } }")
        .await
        .unwrap();
    assert_eq!(
        rows["data"]["FixtureDoc"],
        json!([{"name": "alice", "label": null}]),
        "{rows}"
    );
    let path_lens = defra_node::LensConfig::new(
        &source,
        &dest,
        defra_node::LensModule::from_path("/tmp/forbidden.wasm"),
    );
    assert!(call_raw(
        &tool,
        json!({"argv":["migration","preview","set"],"options":{"config":path_lens}}),
    )
    .await
    .unwrap_err()
    .contains("file path"));
}

#[nuclei::test]
async fn view_creation_is_previewed_and_discoverable() {
    let (_db, tool) = schema_agent_node().await;
    apply(&tool,json!({"argv":["collection","create"],"options":{"sdl":"type ViewInput { title: String }"}})).await;
    apply(&tool,json!({"argv":["view","create"],"options":{"query":"ViewInput { title }","sdl":"type Titles { title: String }"}})).await;
    let found = call(
        &tool,
        json!({"argv":["collection","get"],"target_id":"Titles"}),
    )
    .await;
    assert_eq!(found["collection"]["Name"], "Titles");
}

#[nuclei::test]
async fn batch_retains_prior_commit_and_does_not_attempt_later_calls() {
    let db = node().await;
    let node = db.node.clone();
    let tool = SchemaTool::new(node.clone());
    let access = ConfigAccess::local(node);
    let first=call(&tool,json!({"argv":["collection","preview","create"],"options":{"sdl":"type BatchFirst { title: String }"}})).await;
    let last=call(&tool,json!({"argv":["collection","preview","create"],"options":{"sdl":"type BatchLast { title: String }"}})).await;
    let result = call_raw(&tool, json!({"argv":["batch"],"options":{"operations":[first["next_call"]["args"],{"argv":["collection","get"],"target_id":"Missing"},last["next_call"]["args"]]}})).await.unwrap_err();
    let failure: Value = serde_json::from_str(&result).unwrap();
    assert_eq!(failure["unattempted"], 1);
    assert_eq!(failure["results"][0]["ok"], true);
    assert!(access
        .collection_version("BatchFirst")
        .await
        .unwrap()
        .is_some());
    assert!(access
        .collection_version("BatchLast")
        .await
        .unwrap()
        .is_none());
}

#[nuclei::test]
async fn malformed_schema_previews_return_executable_help_without_publication() {
    let db = node().await;
    let node = db.node.clone();
    let tool = SchemaTool::new(node.clone());
    apply(
        &tool,
        json!({"argv":["collection","create"],"options":{"sdl":"type Shape { title: String }"}}),
    )
    .await;
    let before = ConfigAccess::local(node.clone())
        .collection_versions()
        .await
        .unwrap();
    for value in [
        json!({"argv":["view","preview","create"],"options":{"sdl":"type Titles { title: String }"}}),
        json!({"argv":["collection","preview","update"],"target_id":"Shape","options":{"patch":[{"op":"add","path":"/Shape/Fields/-"}]}}),
        json!({"argv":["unknown","create"]}),
    ] {
        let error = call_raw(&tool, value).await.unwrap_err();
        let error: Value = serde_json::from_str(&error).unwrap();
        call_raw(&tool, error["recovery"]["args"].clone())
            .await
            .unwrap();
    }
    assert_eq!(
        before,
        ConfigAccess::local(node)
            .collection_versions()
            .await
            .unwrap()
    );
}

#[nuclei::test]
async fn config_shaped_schema_calls_preview_then_apply_without_rewriting_the_receipt() {
    let db = node().await;
    let node = db.node.clone();
    let tool = SchemaTool::new(node.clone());
    let access = ConfigAccess::local(node);
    let help = call_raw(&tool, json!({"argv":["collection","create","--help"]}))
        .await
        .unwrap();
    assert_eq!(
        help,
        call_raw(&tool, json!({"argv":["help","collection","create"]}))
            .await
            .unwrap()
    );
    let request = json!({"argv":["collection","create"],"options":{"sdl":"type CallShape { value: String }"}});
    let error: Value = serde_json::from_str(&call_raw(&tool, request).await.unwrap_err()).unwrap();
    assert_eq!(
        error["recovery"]["args"]["argv"],
        json!(["schema", "collection", "preview", "create"])
    );
    let text = call_raw(&tool, error["recovery"]["args"].clone())
        .await
        .unwrap();
    assert!(text.find("\"effect\"").unwrap() < text.find("\"next_call\"").unwrap());
    assert!(text.find("\"next_call\"").unwrap() < text.find("\"metadata\"").unwrap());
    let preview: Value = serde_json::from_str(&text).unwrap();
    assert!(access
        .collection_version("CallShape")
        .await
        .unwrap()
        .is_none());
    assert!(preview["next_call"]["args"]["options"]["digest"].is_string());
    call(&tool, preview["next_call"]["args"].clone()).await;
    let positional = call(&tool, json!({"argv":["collection","get","CallShape"]})).await;
    let named = call(
        &tool,
        json!({"argv":["collection","get"],"target_id":"CallShape"}),
    )
    .await;
    assert_eq!(positional, named);
    assert!(call_raw(
        &tool,
        json!({"argv":["collection","get","CallShape"],"target_id":"Other"}),
    )
    .await
    .unwrap_err()
    .contains("conflicts"));
}

#[nuclei::test]
async fn misplaced_preview_returns_the_corrected_call_without_publishing() {
    let db = node().await;
    let node = db.node.clone();
    let tool = SchemaTool::new(node.clone());
    let request = json!({"argv":["collection","create"],"options":{"preview":true,"sdl":"type RecoveryShape { value: String }"}});
    let error: Value = serde_json::from_str(&call_raw(&tool, request).await.unwrap_err()).unwrap();
    assert_eq!(
        error["recovery"]["args"]["argv"],
        json!(["schema", "collection", "preview", "create"])
    );
    assert!(error["recovery"]["args"]["options"]
        .get("preview")
        .is_none());
    let preview = call(&tool, error["recovery"]["args"].clone()).await;
    assert!(ConfigAccess::local(node.clone())
        .collection_version("RecoveryShape")
        .await
        .unwrap()
        .is_none());
    call(&tool, preview["next_call"]["args"].clone()).await;
    assert!(ConfigAccess::local(node)
        .collection_version("RecoveryShape")
        .await
        .unwrap()
        .is_some());
}

#[nuclei::test]
async fn schema_argument_recovery_preserves_intent_without_publishing() {
    let db = node().await;
    let node = db.node.clone();
    let tool = SchemaTool::new(node.clone());
    let sdl = "type SyntaxProbe { title: String }";
    for request in [
        json!({"argv":["collection","create","SyntaxProbe"],"options":{"schema":sdl}}),
        json!({"argv":["collection","create"],"target_id":"SyntaxProbe","options":{"sdl":sdl,"digest":"old"}}),
    ] {
        let error = call_raw(&tool, request).await.unwrap_err();
        let error: Value = serde_json::from_str(&error).unwrap();
        let next = &error["recovery"]["args"];
        assert_eq!(
            next["argv"],
            json!(["schema", "collection", "preview", "create"])
        );
        assert!(next.get("target_id").is_none());
        assert_eq!(next["options"]["sdl"], sdl);
        assert!(next["options"].get("digest").is_none());
        assert!(next["options"].get("schema").is_none());
        call(&tool, next.clone()).await;
        assert!(ConfigAccess::local(node.clone())
            .collection_version("SyntaxProbe")
            .await
            .unwrap()
            .is_none());
    }
}

#[nuclei::test]
async fn schema_help_with_command_context_does_not_mutate() {
    let db = node().await;
    let node = db.node.clone();
    let tool = SchemaTool::new(node.clone());
    let help = call_raw(&tool, json!({"argv":["collection","update","--help"],"target_id":"Absent","options":{"patch":[{"op":"remove","path":"/Absent/Fields/0"}]}})).await.unwrap();
    assert!(help.starts_with("collection preview update"));
    let error = call_raw(
        &tool,
        json!({"argv":["help","indexes","vector","imaginary"]}),
    )
    .await
    .unwrap_err();
    let error: Value = serde_json::from_str(&error).unwrap();
    assert_eq!(
        error["recovery"]["args"]["argv"],
        json!(["help", "schema", "indexes", "vector"])
    );
    call_raw(&tool, error["recovery"]["args"].clone())
        .await
        .unwrap();
    assert!(ConfigAccess::local(node)
        .collection_version("Absent")
        .await
        .unwrap()
        .is_none());
}

#[nuclei::test]
async fn invalid_sdl_points_to_its_concept_without_rewriting_it() {
    let db = node().await;
    let node = db.node.clone();
    let tool = SchemaTool::new(node.clone());
    for (sdl, expected) in [
        (
            "type BadScalar { active: Bool }",
            vec!["help", "schema", "fields", "types"],
        ),
        (
            "type BadText { body: String } @fulltext(fields: [body]) type BadText",
            vec!["help", "schema", "indexes", "fulltext"],
        ),
    ] {
        let error = call_raw(
            &tool,
            json!({"argv":["collection","preview","create"],"options":{"sdl":sdl}}),
        )
        .await
        .unwrap_err();
        let error: Value = serde_json::from_str(&error).unwrap();
        assert_eq!(error["recovery"]["args"]["argv"], json!(expected));
        let page = call_raw(&tool, error["recovery"]["args"].clone())
            .await
            .unwrap();
        assert!(page.contains("```graphql"));
    }
    for name in ["BadScalar", "BadText"] {
        assert!(ConfigAccess::local(node.clone())
            .collection_version(name)
            .await
            .unwrap()
            .is_none());
    }
}

async fn refusal(tool: &SchemaTool, value: Value) -> Value {
    serde_json::from_str(&call_raw(tool, value).await.unwrap_err()).unwrap()
}

async fn scratch_rows(node: &Arc<EmbeddedNode>) -> usize {
    ConfigAccess::local(node.clone())
        .execute("{ Scratch { title } }")
        .await
        .unwrap()["data"]["Scratch"]
        .as_array()
        .unwrap()
        .len()
}

async fn seed_scratch(node: &Arc<EmbeddedNode>, title: &str) {
    ConfigAccess::write_local(
        node,
        "schema_test.seed",
        &format!(r#"mutation {{ create_Scratch(input:{{title:"{title}"}}) {{ _docID }} }}"#),
    )
    .await
    .unwrap();
}

const SCRATCH_SDL: &str = "type Scratch { title: String @index }";

#[nuclei::test]
async fn collection_cleanup_empties_removes_and_frees_the_name() {
    let db = node().await;
    let node = db.node.clone();
    let tool = SchemaTool::new(node.clone());
    let access = ConfigAccess::local(node.clone());
    apply(
        &tool,
        json!({"argv":["collection","create"],"options":{"sdl":SCRATCH_SDL}}),
    )
    .await;
    seed_scratch(&node, "one").await;
    seed_scratch(&node, "two").await;

    let full = refusal(
        &tool,
        json!({"argv":["collection","preview","remove","Scratch"]}),
    )
    .await;
    assert!(
        full["error"].as_str().unwrap().contains("2 document(s)"),
        "{full}"
    );
    assert_eq!(
        full["recovery"]["args"]["argv"],
        json!(["schema", "collection", "preview", "empty", "Scratch"])
    );

    let preview = call(&tool, full["recovery"]["args"].clone()).await;
    assert_eq!(preview["loss"]["documents"], 2);
    assert_eq!(preview["loss"]["indexes"].as_array().unwrap().len(), 1);
    assert_eq!(preview["loss"]["views_reading_it"], json!([]));
    assert_eq!(scratch_rows(&node).await, 2);

    seed_scratch(&node, "three").await;
    assert!(call_raw(&tool, preview["next_call"]["args"].clone())
        .await
        .unwrap_err()
        .contains("stale digest"));
    assert_eq!(scratch_rows(&node).await, 3);

    let emptied = apply(&tool, json!({"argv":["collection","empty","Scratch"]})).await;
    assert_eq!(
        emptied,
        json!({"committed":true,"result":{"collection":"Scratch","documents_removed":3}})
    );
    assert_eq!(scratch_rows(&node).await, 0);
    assert!(access
        .collection_version("Scratch")
        .await
        .unwrap()
        .is_some());

    let removal = call(
        &tool,
        json!({"argv":["collection","preview","remove","Scratch"]}),
    )
    .await;
    assert_eq!(removal["loss"]["documents"], 0);
    assert_eq!(removal["loss"]["versions"], 1);
    let removed = call(&tool, removal["next_call"]["args"].clone()).await;
    assert_eq!(
        removed,
        json!({"committed":true,"result":{"collection":"Scratch","removed":true}})
    );
    assert!(access
        .collection_version("Scratch")
        .await
        .unwrap()
        .is_none());
    assert!(!access.collection_names().await.unwrap().contains("Scratch"));
    assert!(access
        .collection_versions()
        .await
        .unwrap()
        .iter()
        .all(|version| version["Name"] != "Scratch"));

    apply(
        &tool,
        json!({"argv":["collection","create"],"options":{"sdl":SCRATCH_SDL}}),
    )
    .await;
    assert_eq!(scratch_rows(&node).await, 0);
    seed_scratch(&node, "one").await;
    let rows = access
        .execute(r#"{ Scratch(filter: {title: {_eq: "one"}}) { title } }"#)
        .await
        .unwrap();
    assert_eq!(rows["data"]["Scratch"].as_array().unwrap().len(), 1);
    assert_eq!(scratch_rows(&node).await, 1);
    node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn collection_cleanup_refuses_managed_and_referenced_collections() {
    use gents_pack::pack::HomePackInstall;

    let db = node().await;
    let node = db.node.clone();
    let node_did = node.node_identity_did().unwrap().to_owned();
    let home = tempfile::tempdir().unwrap();
    let tool = SchemaTool {
        home: Some(home.path().to_owned()),
        ..SchemaTool::new(node.clone())
    };
    let access =
        ConfigAccess::local_as(node.clone(), identity::Did::new(node_did.as_str()).unwrap());
    apply(
        &tool,
        json!({"argv":["collection","create"],"options":{"sdl":SCRATCH_SDL}}),
    )
    .await;
    seed_scratch(&node, "kept").await;

    for verb in ["empty", "remove"] {
        for managed in ["AgentSession", "DatastoreToolSurface", "PackInstallation"] {
            let refused =
                refusal(&tool, json!({"argv":["collection","preview",verb,managed]})).await;
            assert!(
                refused["error"].as_str().unwrap().contains("Gents-managed"),
                "{verb} {managed}: {refused}"
            );
        }
    }

    let users = |refused: &Value| -> Vec<String> {
        refused["recovery"]["release_first"]
            .as_array()
            .unwrap_or_else(|| panic!("{refused}"))
            .iter()
            .map(|user| {
                assert!(!user["release_with"].as_str().unwrap().is_empty());
                user["user"].as_str().unwrap().to_owned()
            })
            .collect()
    };
    let write = |mutation: String| {
        let node = node.clone();
        async move {
            let response = ConfigAccess::write_local(&node, "schema_test.reference", &mutation)
                .await
                .unwrap();
            let data = response.get("data").unwrap_or(&response);
            let (_, rows) = data.as_object().unwrap().iter().next().unwrap();
            rows[0]["_docID"].as_str().unwrap().to_owned()
        }
    };
    let delete = |collection: &'static str, id: String| {
        let node = node.clone();
        async move {
            ConfigAccess::write_local(
                &node,
                "schema_test.release",
                &format!(r#"mutation {{ delete_{collection}(docID: "{id}") {{ _docID }} }}"#),
            )
            .await
            .unwrap();
        }
    };
    let did = gents_store::graphql::escape_graphql_string(&node_did);
    let entries = gents_protocol::graphql::graphql_input_literal(&json!({"entries": [
        {"kind":"query","tool_name":"find_scratch","collection":"Scratch",
         "description":"Find scratch rows","fields":["title"]}
    ]}))
    .unwrap();
    let references = [
        (
            "DatastoreToolSurface",
            format!(
                r#"mutation {{ create_DatastoreToolSurface(input: {{node_did:"{did}",surface_id:"scratch-tools",enabled:true,entries:{entries}}}) {{_docID}} }}"#
            ),
            "datastore surface \"scratch-tools\"",
        ),
        (
            "EventSource",
            format!(
                r#"mutation {{ create_EventSource(input: {{node_did:"{did}",event_source_id:"scratch-events",source_collection:"Scratch",event_kind:"created"}}) {{_docID}} }}"#
            ),
            "event source \"scratch-events\"",
        ),
        (
            "PeerPairingDesired",
            format!(
                r#"mutation {{ create_PeerPairingDesired(input: {{peer_id:"peer-a",node_did:"{did}",actor_did:"{did}",source:"manual",template:"client",replicator_addresses:["addr"],collections:["Scratch"]}}) {{_docID}} }}"#
            ),
            "P2P pairing with peer \"peer-a\"",
        ),
    ];
    for (collection, mutation, expected) in references {
        let id = write(mutation).await;
        let refused = refusal(
            &tool,
            json!({"argv":["collection","preview","remove","Scratch"]}),
        )
        .await;
        assert!(
            refused["error"].as_str().unwrap().contains("still in use"),
            "{refused}"
        );
        let users = users(&refused);
        assert_eq!(users.len(), 1, "{refused}");
        assert!(users[0].contains(expected), "{refused}");
        assert_eq!(
            refused["recovery"]["then"]["args"]["argv"],
            json!(["schema", "collection", "preview", "remove"])
        );
        let preview = call(
            &tool,
            json!({"argv":["collection","preview","empty","Scratch"]}),
        )
        .await;
        assert_eq!(preview["loss"]["documents"], 1);
        let listed = preview["loss"]["still_used_by"].as_array().unwrap();
        assert_eq!(listed.len(), 1, "{preview}");
        assert!(listed[0]["user"].as_str().unwrap().contains(expected));
        delete(collection, id).await;
    }

    let surface = write(format!(
        r#"mutation {{ create_DatastoreToolSurface(input: {{node_did:"{did}",surface_id:"scratch-board",enabled:true,entries:{entries}}}) {{_docID}} }}"#
    ))
    .await;
    let page_data = gents_protocol::graphql::graphql_input_literal(&json!([
        {"surface": "scratch-board", "tools": ["find_scratch"]}
    ]))
    .unwrap();
    let page = write(format!(
        r#"mutation {{ create_Page(input: {{node_did:"{did}",page_id:"board",module:"export default {{}}",enabled:true,data:{page_data}}}) {{_docID}} }}"#
    ))
    .await;
    let pack_home = home.path().to_owned();
    nuclei::task::spawn_blocking(move || {
        let source = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(source.path().join("schemas")).unwrap();
        std::fs::write(source.path().join("README.md"), "# Board").unwrap();
        std::fs::write(source.path().join("schemas/scratch.graphql"), SCRATCH_SDL).unwrap();
        std::fs::write(source.path().join("config.json"), "{}").unwrap();
        let manifest = json!({"manifest_version":1,"name":"board","namespace":"acme",
            "version":"1.0.0","description":"cleanup fixture",
            "authors":["Fixture"],"assets":["README.md","schemas/scratch.graphql","config.json"],
            "config":"config.json","schemas":["schemas/scratch.graphql"]});
        std::fs::write(
            source.path().join("manifest.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        let (bytes, header) = gents_pack::pack::archive::pack_dir(source.path()).unwrap();
        gents_pack::pack::store::PackStore::new(&pack_home)
            .import(bytes.as_slice(), Some(&header.digest))
            .unwrap();
        gents_pack::pack::write_home_install(
            &pack_home,
            &HomePackInstall {
                coordinate: "acme/board".into(),
                version: "1.0.0".into(),
                digest: header.digest,
                has_documents: true,
                assets: "packs/.materialized/acme/board/fixture".into(),
                plugins: vec![],
                dependency_assets: Vec::new(),
                installed_via: None,
                installed_at: "2026-01-01T00:00:00Z".into(),
                source: None,
                source_history: Vec::new(),
                created_collections: Vec::new(),
                pack_identity: Default::default(),
            },
        )
        .unwrap();
    })
    .await;
    let refused = refusal(
        &tool,
        json!({"argv":["collection","preview","remove","Scratch"]}),
    )
    .await;
    let found = users(&refused);
    assert_eq!(found.len(), 3, "{refused}");
    assert!(found[0].contains("page page/board data grant"), "{refused}");
    assert!(
        found[1].contains("installed pack acme/board declares it"),
        "{refused}"
    );
    assert!(found[2].contains("datastore surface"), "{refused}");

    let preview = call(
        &tool,
        json!({"argv":["collection","preview","empty","Scratch"]}),
    )
    .await;
    assert_eq!(
        preview["loss"]["still_used_by"].as_array().unwrap().len(),
        3
    );
    assert_eq!(scratch_rows(&node).await, 1);
    let emptied = call(&tool, preview["next_call"]["args"].clone()).await;
    assert_eq!(emptied["result"]["documents_removed"], 1);
    assert_eq!(scratch_rows(&node).await, 0);
    let refused = refusal(
        &tool,
        json!({"argv":["collection","preview","remove","Scratch"]}),
    )
    .await;
    assert_eq!(users(&refused).len(), 3, "{refused}");
    seed_scratch(&node, "again").await;

    let pack = |created: &[&str]| gents_pack::pack::collection_ownership::PackCollections {
        coordinate: "acme/board".into(),
        declared: ["Scratch", "AgentSession", "Absent"]
            .into_iter()
            .map(str::to_owned)
            .collect(),
        created: created.iter().map(|name| (*name).to_owned()).collect(),
    };
    let created = pack(&["Scratch", "AgentSession", "Absent"]);
    let kept = gents_pack::pack::collection_ownership::remove_unused_collections(
        &access,
        Some(home.path()),
        &node_did,
        &created,
    )
    .await
    .unwrap();
    assert_eq!(kept.len(), 1);
    assert!(!kept[0].removed);
    assert_eq!(kept[0].kept_for.len(), 2, "{kept:?}");
    assert!(kept[0].kept_for[0]
        .user
        .contains("page page/board data grant"));
    assert!(kept[0].kept_for[1].user.contains("datastore surface"));
    assert_eq!(scratch_rows(&node).await, 1);

    delete("Page", page).await;
    delete("DatastoreToolSurface", surface).await;
    gents_pack::pack::forget_home_install(home.path(), "acme/board").unwrap();

    // A collection the pack found on the node is not the pack's to remove.
    let adopted = gents_pack::pack::collection_ownership::remove_unused_collections(
        &access,
        Some(home.path()),
        &node_did,
        &pack(&[]),
    )
    .await
    .unwrap();
    assert!(!adopted[0].removed);
    assert!(
        adopted[0].kept_for[0].user.contains("did not create it"),
        "{adopted:?}"
    );
    assert_eq!(scratch_rows(&node).await, 1);

    // A collection that stays and relates to it refuses the removal before
    // anything is emptied.
    access
        .add_collection("type ScratchHolder { note: String scratch: Scratch }")
        .await
        .unwrap();
    let plan = gents_pack::pack::collection_ownership::collection_cleanup_plan(
        &access,
        Some(home.path()),
        &node_did,
        &created,
    )
    .await
    .unwrap();
    assert_eq!(plan.len(), 1);
    assert!(!plan[0].removable, "{plan:?}");
    assert_eq!(plan[0].documents, 1);
    assert!(
        plan[0].kept_for[0].user.contains("ScratchHolder"),
        "{plan:?}"
    );
    let held = gents_pack::pack::collection_ownership::remove_unused_collections(
        &access,
        Some(home.path()),
        &node_did,
        &created,
    )
    .await
    .unwrap();
    assert!(!held[0].removed);
    assert_eq!(
        scratch_rows(&node).await,
        1,
        "a refused removal keeps the data"
    );
    access
        .remove_collections(&["ScratchHolder".to_owned()])
        .await
        .unwrap();

    let cleaned = gents_pack::pack::collection_ownership::remove_unused_collections(
        &access,
        Some(home.path()),
        &node_did,
        &created,
    )
    .await
    .unwrap();
    assert_eq!(cleaned.len(), 1);
    assert!(cleaned[0].removed);
    assert_eq!(cleaned[0].documents_removed, Some(1));
    assert!(access
        .collection_version("Scratch")
        .await
        .unwrap()
        .is_none());
    assert!(access
        .collection_version("AgentSession")
        .await
        .unwrap()
        .is_some());
    node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn schema_preview_and_publication_expose_ignored_native_directives() {
    use gents_store::config_client::NodePermission;

    let db = gents_documents::test_support::SignedHome::start(
        "schema-native-warnings",
        gents_session::test_support::no_lifecycle_plugins(),
    )
    .await;
    let binding = gents_inference::test_support::default_agent(&db).await;
    let agent =
        gents_store::identity::resolve_agent_identity(db.node_identity.as_ref(), &binding).unwrap();
    let admin = ConfigAccess::local_as(
        db.node.clone(),
        identity::Did::new(db.node_identity.did()).unwrap(),
    );
    let agent_did = identity::Did::new(agent.did()).unwrap();
    for permission in [
        NodePermission::CollectionGet,
        NodePermission::CollectionPatch,
    ] {
        admin
            .grant_node_permission(&agent_did, permission)
            .await
            .unwrap();
    }
    let tool = SchemaTool::for_managed_agent(
        db.node.clone(),
        db.node_identity.did(),
        None,
        agent.as_ref(),
    )
    .unwrap();
    let preview = call(
        &tool,
        json!({"argv":["collection","preview","create"],"options":{
            "sdl":"type WarningProbe { code: String @unique }"
        }}),
    )
    .await;
    let warnings = preview["warnings"]
        .as_array()
        .expect("native warnings in preview");
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0]
        .as_str()
        .unwrap()
        .contains("unknown directive @unique"));
    assert!(warnings[0].as_str().unwrap().contains("ignored"));
    let result = call(&tool, preview["next_call"]["args"].clone()).await;
    assert_eq!(result["committed"], true);
    assert_eq!(result["warnings"], preview["warnings"]);
    let access = &result["result"]["write_access"];
    assert_eq!(access["writable"], false, "{result}");
    assert!(access.get("next_call").is_none(), "{result}");
    let how = access["how"].as_str().unwrap();
    assert!(
        how.contains("db mutate")
            && how.contains("datastore.write_collections")
            && how.contains("WarningProbe")
            && how.contains("cannot be self-widened"),
        "{result}"
    );
    let holder = tool.clone().with_tools_category(true);
    let created = call(
        &holder,
        json!({"argv":["collection","preview","create"],"options":{
            "sdl":"type GrantProbe { code: String }"
        }}),
    )
    .await;
    let created = call(&holder, created["next_call"]["args"].clone()).await;
    let access = &created["result"]["write_access"];
    assert_eq!(access["writable"], false, "{created}");
    assert!(access.get("next_call").is_none(), "{created}");
    assert!(
        access["how"]
            .as_str()
            .unwrap()
            .contains("cannot be self-widened"),
        "{created}"
    );

    let valid = call(
        &tool,
        json!({"argv":["collection","preview","create"],"options":{
            "sdl":"type IndexedProbe { code: String @index(ordered: {unique: true}) }"
        }}),
    )
    .await;
    assert!(valid.get("warnings").is_none(), "{valid}");
    db.node.shutdown().await.unwrap();
}

#[test]
fn collection_listing_matches_lean() {
    gents_lean_vocab::families::schema_collections_listed::replay(|i| {
        lists_collection(i.include_runtime, i.runtime_managed)
    });
}

#[nuclei::test]
async fn collection_list_names_application_collections_unless_all_are_asked_for() {
    let db = node().await;
    let node = db.node.clone();
    let tool = SchemaTool::new(node.clone());
    ConfigAccess::local(node.clone())
        .add_collection("type ListedProbe { value: Int }")
        .await
        .unwrap();
    let runtime = gents_store::schema::catalog::runtime_collection_names()
        .next()
        .unwrap();

    let apps = call(&tool, json!({"argv":["collection","list"]})).await;
    let listed = apps["collections"].as_array().unwrap();
    assert!(listed.contains(&json!("ListedProbe")), "{apps}");
    assert!(!listed.contains(&json!(runtime)), "{apps}");
    assert!(
        apps["runtime_collections_hidden"].as_u64().unwrap() > 0,
        "{apps}"
    );
    assert_eq!(
        apps["next_call"],
        json!({"tool":"db","args":{"argv":["schema","collection","list"],"options":{"scope":"all"}}})
    );

    let all = call(&tool, apps["next_call"]["args"].clone()).await;
    let listed = all["collections"].as_array().unwrap();
    assert!(
        listed.contains(&json!("ListedProbe")) && listed.contains(&json!(runtime)),
        "{all}"
    );
    assert!(all.get("next_call").is_none(), "{all}");
    node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn schema_definition_names_resources_and_verbs() {
    let db = node().await;
    let tool = DbTool::for_schema(SchemaTool::new(db.node.clone()));
    let def = Tool::definition(&tool, String::new()).await;
    assert_eq!(def.name, DB_TOOL_NAME);
    assert!(
        def.description.contains("schema"),
        "missing \"schema\" in description: {}",
        def.description
    );
    for ungranted in ["query", "mutate", "p2p"] {
        assert!(
            !def.description.contains(ungranted),
            "ungranted {ungranted:?} leaked in schema-only description: {}",
            def.description
        );
    }
    let argv_desc = def.parameters["properties"]["argv"]["description"]
        .as_str()
        .unwrap();
    assert!(
        argv_desc.contains("schema") && argv_desc.contains("help"),
        "{argv_desc}"
    );
    db.node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn schema_command_mistakes_return_executable_recovery() {
    let db = node().await;
    let node = db.node.clone();
    let tool = SchemaTool::new(node.clone());
    for sdl in [
        "type ScanDelivery { reference: String status: String priority: Int }",
        "type IndexedDelivery { reference: String status: String @index priority: Int }",
    ] {
        ConfigAccess::local(node.clone())
            .add_collection(sdl)
            .await
            .unwrap();
    }

    for (bad, expected_name) in [
        (
            json!({"argv": ["IndexedDelivery", "get"]}),
            "IndexedDelivery",
        ),
        (json!({"argv": ["ScanDelivery", "get"]}), "ScanDelivery"),
        (
            json!({"argv": ["IndexedDelivery", "describe"]}),
            "IndexedDelivery",
        ),
        (
            json!({"argv": ["IndexedDelivery", "inspect"]}),
            "IndexedDelivery",
        ),
        (json!({"argv": ["IndexedDelivery"]}), "IndexedDelivery"),
        (
            json!({"argv": ["get", "IndexedDelivery"]}),
            "IndexedDelivery",
        ),
        (
            json!({"argv": ["describe", "IndexedDelivery"]}),
            "IndexedDelivery",
        ),
        (
            json!({"argv": ["get"], "target_id": "IndexedDelivery"}),
            "IndexedDelivery",
        ),
        (
            json!({"argv": ["collection", "inspect", "IndexedDelivery"]}),
            "IndexedDelivery",
        ),
    ] {
        let refused = refusal(&tool, bad.clone()).await;
        assert_eq!(
            refused["recovery"],
            json!({"tool": "db", "args": {"argv": ["schema", "collection", "get", expected_name]}}),
            "{bad}: {refused}"
        );
        let recovered = call(&tool, refused["recovery"]["args"].clone()).await;
        assert_eq!(recovered["collection"]["Name"], expected_name, "{bad}");
    }

    // explain on schema points to both schema collection get and query explain, and replays cleanly.
    for bad in [
        json!({"argv": ["explain", "IndexedDelivery"]}),
        json!({"argv": ["IndexedDelivery", "explain"]}),
        json!({"argv": ["collection", "explain", "IndexedDelivery"]}),
    ] {
        let refused = refusal(&tool, bad.clone()).await;
        let msg = refused["error"].as_str().unwrap();
        assert!(
            msg.contains("\"argv\":[\"query\",\"explain\"]")
                && msg.contains("\"collection\":\"IndexedDelivery\""),
            "{bad}: {refused}"
        );
        assert_eq!(
            refused["recovery"],
            json!({"tool": "db", "args": {"argv": ["schema", "collection", "get", "IndexedDelivery"]}})
        );
        let recovered = call(&tool, refused["recovery"]["args"].clone()).await;
        assert_eq!(recovered["collection"]["Name"], "IndexedDelivery");
    }

    // List mistakes and bare explain return executable collection list calls.
    for bad in [
        json!({"argv": ["list"]}),
        json!({"argv": ["list", "collections"]}),
        json!({"argv": ["explain"]}),
    ] {
        let refused = refusal(&tool, bad.clone()).await;
        if bad == json!({"argv": ["explain"]}) {
            let msg = refused["error"].as_str().unwrap();
            assert!(
                msg.contains("{\"argv\":[\"query\",\"explain\"],\"options\":{\"collection\":NAME,\"fields\":[...]}}")
                    && !msg.contains("{{"),
                "{bad}: {refused}"
            );
        }
        assert_eq!(
            refused["recovery"],
            json!({"tool": "db", "args": {"argv": ["schema", "collection", "list"]}}),
            "{bad}: {refused}"
        );
        let recovered = call(&tool, refused["recovery"]["args"].clone()).await;
        let listed = recovered["collections"].as_array().unwrap();
        assert!(
            listed.contains(&json!("IndexedDelivery")),
            "{bad}: {recovered}"
        );
    }

    // Plural create with SDL previews without publishing; missing patch/evolve points to help.
    let refused = refusal(
        &tool,
        json!({"argv": ["collections", "create"], "options": {"sdl": "type PluralProbe { title: String }"}}),
    )
    .await;
    assert_eq!(
        refused["recovery"]["args"]["argv"],
        json!(["schema", "collection", "preview", "create"])
    );
    let preview = call(&tool, refused["recovery"]["args"].clone()).await;
    assert_eq!(preview["metadata"]["committed"], false);
    assert!(ConfigAccess::local(node.clone())
        .collection_version("PluralProbe")
        .await
        .unwrap()
        .is_none());

    for bad in [
        json!({"argv": ["collections", "evolve", "IndexedDelivery"]}),
        json!({"argv": ["IndexedDelivery", "update"]}),
    ] {
        let refused = refusal(&tool, bad.clone()).await;
        assert_eq!(
            refused["recovery"]["args"]["argv"],
            json!(["help", "schema", "collection", "update"]),
            "{bad}: {refused}"
        );
        let page = call_raw(&tool, refused["recovery"]["args"].clone())
            .await
            .unwrap();
        assert!(page.starts_with("collection preview update"));
    }

    // Collection-first versions lists versions for that collection.
    let refused = refusal(&tool, json!({"argv": ["IndexedDelivery", "versions"]})).await;
    assert_eq!(
        refused["recovery"]["args"],
        json!({"argv": ["schema", "version", "list", "IndexedDelivery"]})
    );
    let versions = call(&tool, refused["recovery"]["args"].clone()).await;
    assert_eq!(versions["versions"].as_array().unwrap().len(), 1);

    node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn schema_help_topics_and_dash_help_recover_cleanly() {
    let db = node().await;
    let tool = SchemaTool::new(db.node.clone());

    // ["help", "collections", "update", "--help"] resolves directly instead of failing.
    let update_help = call_raw(
        &tool,
        json!({"argv": ["help", "collections", "update", "--help"]}),
    )
    .await
    .unwrap();
    assert!(
        update_help.starts_with("collection preview update"),
        "{update_help}"
    );

    // ["help", "collections", "evolve"] and ["help", "evolve"] resolve to evolution.
    for argv in [
        json!(["help", "collections", "evolve"]),
        json!(["help", "evolve"]),
    ] {
        let page = call_raw(&tool, json!({"argv": argv})).await.unwrap();
        assert!(page.contains("collection update"), "{argv}: {page}");
    }

    // Unknown collections subtopic names valid collection verbs and recovers to help collection.
    let refused = refusal(&tool, json!({"argv": ["help", "collections", "add"]})).await;
    let msg = refused["error"].as_str().unwrap();
    assert!(
        msg.contains("list, get, create, update, materialize, empty, remove"),
        "{refused}"
    );
    assert_eq!(
        refused["recovery"],
        json!({"tool": "db", "args": {"argv": ["help", "schema", "collection"]}})
    );
    let page = call_raw(&tool, refused["recovery"]["args"].clone())
        .await
        .unwrap();
    assert!(page.contains("list and get inspect definitions"), "{page}");

    // help explain points to db query explain and recovers to root help.
    let refused = refusal(&tool, json!({"argv": ["help", "explain"]})).await;
    assert!(
        refused["error"].as_str().unwrap().contains("db query"),
        "{refused}"
    );
    assert_eq!(
        refused["recovery"],
        json!({"tool": "db", "args": {"argv": ["help", "schema"]}})
    );
    assert!(call_raw(&tool, refused["recovery"]["args"].clone())
        .await
        .is_ok());

    // Ambiguous topic names matching topics without guessing.
    let refused = refusal(&tool, json!({"argv": ["help", "get"]})).await;
    let msg = refused["error"].as_str().unwrap();
    assert!(
        msg.contains("collection get") && msg.contains("version get"),
        "{refused}"
    );
    assert_eq!(
        refused["recovery"],
        json!({"tool": "db", "args": {"argv": ["help", "schema"]}})
    );

    db.node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn collection_create_constraint_mismatches_name_the_constraint_and_never_advise_update() {
    let db = node().await;
    let tool = SchemaTool::new(db.node.clone());
    let create_base = call_raw(
        &tool,
        json!({
            "argv": ["collection", "preview", "create"],
            "options": {"sdl": "type ConstraintNote { title: String }"}
        }),
    )
    .await
    .unwrap();
    let preview: Value = serde_json::from_str(&create_base).unwrap();
    call_raw(&tool, preview["next_call"]["args"].clone())
        .await
        .unwrap();

    // Index mismatch: names indexes, never says "use collection update".
    let index_refused = refusal(
        &tool,
        json!({
            "argv": ["collection", "preview", "create"],
            "options": {"sdl": "type ConstraintNote { title: String @index }"}
        }),
    )
    .await;
    let index_msg = index_refused["error"].as_str().unwrap();
    assert!(
        index_msg.contains("indexes") && index_msg.contains("collection update cannot change"),
        "{index_refused}"
    );
    assert!(
        !index_msg.contains("use collection update"),
        "{index_refused}"
    );
    assert_eq!(
        index_refused["recovery"],
        json!({"tool": "db", "args": {"argv": ["schema", "collection", "get", "ConstraintNote"]}})
    );

    // Branchable mismatch: names @branchable, never says "use collection update".
    let branchable_refused = refusal(
        &tool,
        json!({
            "argv": ["collection", "preview", "create"],
            "options": {"sdl": "type ConstraintNote @branchable { title: String }"}
        }),
    )
    .await;
    let branchable_msg = branchable_refused["error"].as_str().unwrap();
    assert!(
        branchable_msg.contains("@branchable")
            && branchable_msg.contains("collection update cannot change"),
        "{branchable_refused}"
    );
    assert!(
        !branchable_msg.contains("use collection update"),
        "{branchable_refused}"
    );

    // Policy mismatch: names @policy, never says "use collection update".
    let policy_refused = refusal(
        &tool,
        json!({
            "argv": ["collection", "preview", "create"],
            "options": {
                "sdl": "type ConstraintNote @policy(id: \"deadbeef\", resource: \"notes\") { title: String }"
            }
        }),
    )
    .await;
    let policy_msg = policy_refused["error"].as_str().unwrap();
    assert!(
        policy_msg.contains("@policy") && policy_msg.contains("collection update cannot change"),
        "{policy_refused}"
    );
    assert!(
        !policy_msg.contains("use collection update"),
        "{policy_refused}"
    );

    // Additive missing field still advises collection update.
    let pending_refused = refusal(
        &tool,
        json!({
            "argv": ["collection", "preview", "create"],
            "options": {"sdl": "type ConstraintNote { title: String body: String }"}
        }),
    )
    .await;
    let pending_msg = pending_refused["error"].as_str().unwrap();
    assert!(
        pending_msg.contains("use collection update"),
        "{pending_refused}"
    );

    db.node.shutdown().await.unwrap();
}

#[test]
fn schema_read_aliases_conform_to_lean() {
    gents_lean_vocab::families::tool_policy_command_verbs_schema_read_aliases::replay(|argv| {
        gents_protocol::tool_names::normalize_schema_read_alias(argv)
    });
}

#[nuclei::test]
async fn schema_read_only_aliases_execute_while_mutations_stay_strict() {
    let db = node().await;
    let node = db.node.clone();
    let tool = SchemaTool::new(node.clone());
    let db_tool = DbTool::for_schema(tool.clone());
    let env = gents_loop::tool::ToolCallEnvelope::default();

    ConfigAccess::local(node.clone())
        .add_collection("type AliasDelivery { reference: String status: String }")
        .await
        .unwrap();

    // Every alias spelling is replayed by schema_read_aliases_conform_to_lean;
    // this is the live wiring check for one read alias per surface.
    let listed = call(&tool, json!({"argv": ["collections"]})).await;
    assert!(
        listed["collections"]
            .as_array()
            .unwrap()
            .contains(&json!("AliasDelivery")),
        "{listed}"
    );

    let via_db: Value = serde_json::from_str(
        &db_tool
            .call(
                serde_json::from_value(json!({
                    "argv": ["schema", "collections", "describe", "AliasDelivery"]
                }))
                .unwrap(),
                &env,
            )
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(via_db["collection"]["Name"], "AliasDelivery");

    let create_sdl = "type StrictMutation { title: String }";
    let create_preview = call(
        &tool,
        json!({"argv": ["collection", "preview", "create"], "options": {"sdl": create_sdl}}),
    )
    .await;
    let create_digest = create_preview["next_call"]["args"]["options"]["digest"]
        .as_str()
        .expect("create preview digest")
        .to_owned();

    // A mutation spelling stays strict even with a fresh preview digest: the
    // call is corrected, never executed.
    for mutation in [
        json!({"argv": ["collections", "create"], "options": {"sdl": create_sdl, "digest": create_digest}}),
        json!({"argv": ["collections", "materialize", "AliasDelivery"]}),
    ] {
        let refused = refusal(&tool, mutation.clone()).await;
        let msg = refused["error"].as_str().unwrap_or_default();
        assert!(
            !msg.is_empty() && !msg.contains("missing or stale digest"),
            "{mutation}: {refused}"
        );
    }

    assert!(ConfigAccess::local(node.clone())
        .collection_version("StrictMutation")
        .await
        .unwrap()
        .is_none());
    assert!(
        ConfigAccess::local(node.clone())
            .collection_version("AliasDelivery")
            .await
            .unwrap()
            .is_some(),
        "AliasDelivery must not be removed"
    );

    // view list works read-only and lists active views; plural views list self-corrects cleanly.
    let _ = apply(
        &tool,
        json!({"argv":["view","create"],"options":{"query":"AliasDelivery { reference }","sdl":"type AliasView @materialized(if: false) { reference: String }"}}),
    )
    .await;
    let listed_views = call(&tool, json!({"argv": ["view", "list"]})).await;
    let views = listed_views["views"].as_array().unwrap();
    assert!(
        views
            .iter()
            .any(|v| v["Name"] == "AliasView" && v["SourceCollection"] == "AliasDelivery"),
        "{listed_views}"
    );
    let plural_views = refusal(&tool, json!({"argv": ["views", "list"]})).await;
    assert_eq!(
        plural_views["recovery"]["args"]["argv"],
        json!(["schema", "view", "list"]),
        "{plural_views}"
    );
    let recovered_views = call(&tool, plural_views["recovery"]["args"].clone()).await;
    assert!(
        recovered_views["views"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["Name"] == "AliasView"),
        "{recovered_views}"
    );

    // collection get with scope/sdl does not falsely blame missing positional NAME.
    for opt in [json!({"scope": "all"}), json!({"sdl": true})] {
        let refused = refusal(
            &tool,
            json!({"argv": ["collection", "get", "AliasDelivery"], "options": opt}),
        )
        .await;
        let msg = refused["error"].as_str().unwrap();
        assert!(
            msg.contains("takes no options") && !msg.contains("Pass the target name positionally"),
            "{opt}: {refused}"
        );
    }

    // collection fields preserves options.collection and --flags are corrected cleanly.
    let fields_refused = refusal(
        &tool,
        json!({"argv": ["collection", "fields"], "options": {"collection": "AliasDelivery"}}),
    )
    .await;
    assert_eq!(
        fields_refused["recovery"]["args"]["argv"],
        json!(["schema", "collection", "get", "AliasDelivery"]),
        "{fields_refused}"
    );
    let flag_refused = refusal(
        &tool,
        json!({"argv": ["collection", "get", "AliasDelivery", "--scope", "all"]}),
    )
    .await;
    assert_eq!(
        flag_refused["recovery"]["args"]["argv"],
        json!(["schema", "collection", "get", "AliasDelivery"]),
        "{flag_refused}"
    );

    // Flag correction preserves --patch and --sdl payloads and never turns failed
    // preview update calls into collection list.
    let patch_flag = refusal(
        &tool,
        json!({
            "argv": [
                "collection",
                "preview",
                "update",
                "AliasDelivery",
                "--patch",
                r#"[{"op":"add","path":"/AliasDelivery/Fields/-","value":{"Name":"note","Kind":"String"}}]"#
            ]
        }),
    )
    .await;
    assert_eq!(
        patch_flag["recovery"]["args"]["argv"],
        json!(["schema", "collection", "preview", "update", "AliasDelivery"]),
        "{patch_flag}"
    );
    assert!(
        patch_flag["recovery"]["args"]["options"]["patch"].is_array(),
        "expected preserved JSON patch option: {patch_flag}"
    );

    let sdl_flag = refusal(
        &tool,
        json!({
            "argv": ["collection", "preview", "create", "--sdl", "type FlagNote { body: String }"]
        }),
    )
    .await;
    assert_eq!(
        sdl_flag["recovery"]["args"],
        json!({
            "argv": ["schema", "collection", "preview", "create"],
            "options": {"sdl": "type FlagNote { body: String }"}
        }),
        "{sdl_flag}"
    );

    let missing_patch_flag = refusal(
        &tool,
        json!({"argv": ["collection", "preview", "update", "AliasDelivery", "--dry-run"]}),
    )
    .await;
    assert_eq!(
        missing_patch_flag["recovery"]["args"]["argv"],
        json!(["help", "schema", "collection", "update"]),
        "{missing_patch_flag}"
    );

    // Non-trailing --help and -h return the requested help page directly.
    for help_argv in [
        json!(["--help", "collection", "update"]),
        json!(["collection", "--help", "update"]),
        json!(["-h", "collection", "update"]),
    ] {
        let page = call_raw(&tool, json!({"argv": help_argv})).await.unwrap();
        assert!(
            page.starts_with("collection preview update"),
            "{help_argv}: {page}"
        );
    }

    node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn collection_preview_remove_detects_soft_deleted_tombstones_and_arrays_help_documents_null_coercion(
) {
    let db = node().await;
    let node = db.node.clone();
    let tool = SchemaTool::new(node.clone());
    let arrays_help = call_raw(&tool, json!({"argv": ["help", "fields", "arrays"]}))
        .await
        .unwrap();
    assert!(
        arrays_help.contains("[]") && arrays_help.contains("null"),
        "arrays help should document empty array -> null coercion: {arrays_help}"
    );

    apply(
        &tool,
        json!({"argv":["collection","create"],"options":{"sdl":"type TombstoneProbe { title: String }"}}),
    )
    .await;
    let created = ConfigAccess::write_local(
        &node,
        "schema_test.tombstone_seed",
        r#"mutation { create_TombstoneProbe(input: {title: "gone"}) { _docID } }"#,
    )
    .await
    .unwrap();
    let doc_id = created["data"]["create_TombstoneProbe"][0]["_docID"]
        .as_str()
        .unwrap()
        .to_owned();
    ConfigAccess::write_local(
        &node,
        "schema_test.tombstone_delete",
        &format!(
            r#"mutation {{ delete_TombstoneProbe(docID: "{}") {{ _docID }} }}"#,
            gents_store::graphql::escape_graphql_string(&doc_id)
        ),
    )
    .await
    .unwrap();

    let refused = refusal(
        &tool,
        json!({"argv":["collection","preview","remove","TombstoneProbe"]}),
    )
    .await;
    assert!(
        refused["error"].as_str().unwrap().contains("tombstone"),
        "{refused}"
    );
    assert_eq!(
        refused["recovery"]["args"]["argv"],
        json!(["schema", "collection", "preview", "empty", "TombstoneProbe"]),
        "{refused}"
    );

    let empty_preview = call(&tool, refused["recovery"]["args"].clone()).await;
    assert_eq!(empty_preview["loss"]["documents"], 1, "{empty_preview}");
    assert_eq!(
        empty_preview["loss"]["deleted_documents"], 1,
        "{empty_preview}"
    );
    call(&tool, empty_preview["next_call"]["args"].clone()).await;

    let remove_preview = call(
        &tool,
        json!({"argv":["collection","preview","remove","TombstoneProbe"]}),
    )
    .await;
    let removed = call(&tool, remove_preview["next_call"]["args"].clone()).await;
    assert_eq!(removed["result"]["removed"], json!(true), "{removed}");
    node.shutdown().await.unwrap();
}
