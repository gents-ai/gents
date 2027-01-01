use std::sync::Arc;

use defra_node::Node as EmbeddedNode;
use serde_json::{json, Value};

use super::*;
use crate::defra_tools::defra_write::{BoundedWriteParams, BoundedWriteTool};
use gents_documents::apply_desired_state_plan;
use gents_documents::{
    DesiredStateApplyDocument, DesiredStateApplyPlan, PageDocument, UxDataSurface,
};
use gents_store::collection::Collection;
use gents_store::config_client::{ConfigAccess, NodePermission};

mod page;

const NODE: &str = "did:key:z";
const BOARD: &str = "page/board";

fn board_page_doc(node_did: &str, data: Vec<UxDataSurface>, enabled: bool) -> PageDocument {
    serde_json::from_value(json!({
        "page_id": "board",
        "node_did": node_did,
        "display_name": "Board",
        "module": "export default { id: 'board', register() {} }",
        "data": data,
        "enabled": enabled,
    }))
    .unwrap()
}

#[test]
fn operator_ux_surface_checks_follow_model() {
    let initial: DatastoreToolSurfaceDocument =
        serde_json::from_value(board_surface(NODE, "board", true)).unwrap();
    let expected = initial
        .entries
        .as_ref()
        .unwrap()
        .iter()
        .find(|entry| entry.tool_name() == "list_tasks")
        .unwrap()
        .clone();
    gents_lean_vocab::families::household_ux_datastore::replay(|case| {
        let tools = if case.declared {
            vec!["list_tasks"]
        } else {
            vec!["add_task"]
        };
        let page = board_page_doc(NODE, vec![declared("board", &tools)], true);
        let listing = gents_documents::ux_page::listing(&page).unwrap();
        let allowed = manifest_allows_tool(&listing, "board", "list_tasks");
        let mut surface = initial.clone();
        surface.enabled = case.enabled;
        if !case.unchanged {
            surface
                .entries
                .as_mut()
                .unwrap()
                .retain(|entry| entry.tool_name() != "list_tasks");
        }
        let visible = case.visible.then_some(&surface);
        allowed && gents_documents::confirm_visible_datastore_tool(visible, &expected).is_ok()
    });
}

struct Fixture {
    home: tempfile::TempDir,
    node: Arc<EmbeddedNode>,
    access: ConfigAccess,
    client_access: ConfigAccess,
    client_did: identity::Did,
    node_did: String,
    other_node_did: String,
    _db: gents_store::test_support::TestStore,
}

impl Fixture {
    async fn new() -> Self {
        Self::over(
            gents_store::test_support::TestStore::start(
                "ux-data",
                gents_session::test_support::no_lifecycle_plugins(),
            )
            .await,
        )
        .await
    }

    /// A fixture whose node runs as the fixture root, so the root's managed
    /// Agents (`gents_store::test_support::fixture_agent`) can sign on it.
    async fn with_fixture_root() -> Self {
        use gents_store::identity::NodeIdentity as _;
        Self::over(
            gents_store::test_support::TestStore::start_as(
                "ux-data",
                gents_store::test_support::fixture_root().did(),
                gents_session::test_support::no_lifecycle_plugins(),
            )
            .await,
        )
        .await
    }

    async fn over(db: gents_store::test_support::TestStore) -> Self {
        let home = tempfile::tempdir().unwrap();
        let node = db.node.clone();
        let other =
            gents_store::identity::KeyIdentity::load_or_create(home.path().join("other.key"), None)
                .unwrap();
        let client = gents_store::identity::KeyIdentity::load_or_create(
            home.path().join("client.key"),
            None,
        )
        .unwrap();
        use gents_store::identity::NodeIdentity as _;
        let node_did = db.node_identity.did().to_owned();
        let other_node_did = other.did().to_owned();
        node.add_collection("type BoardTask { title: String lane: String }")
            .await
            .unwrap();
        let access = ConfigAccess::local_as(node.clone(), identity::Did::new(&node_did).unwrap());
        let client_did = identity::Did::new(client.did()).unwrap();
        access
            .grant_node_permission(&client_did, NodePermission::CollectionGet)
            .await
            .unwrap();
        access
            .grant_node_permission(&client_did, NodePermission::DocumentRead)
            .await
            .unwrap();
        access
            .grant_node_permission(&client_did, NodePermission::DocumentUpdate)
            .await
            .unwrap();
        access
            .grant_node_permission(&client_did, NodePermission::CollectionGet)
            .await
            .unwrap();
        let client_access = db.client_access(&client);
        let nodes = [&node_did, &other_node_did]
            .into_iter()
            .map(|did| {
                let value = json!({"node_did":did, "enabled":true});
                DesiredStateApplyDocument {
                    collection: Collection::Node,
                    add: value.clone(),
                    update: value,
                }
            })
            .collect();
        let plan = DesiredStateApplyPlan::new(nodes).unwrap();
        access
            .transact_write("test.ux_data.nodes", |txn| {
                let plan = &plan;
                Box::pin(async move {
                    apply_desired_state_plan(
                        txn,
                        plan,
                        &gents_inference::resolved::ProviderProfilePolicy,
                    )
                    .await
                })
            })
            .await
            .unwrap();
        let fixture = Self {
            home,
            node,
            access,
            client_access,
            client_did,
            node_did,
            other_node_did,
            _db: db,
        };
        fixture
            .write_board_page(vec![
                declared("board", &["list_tasks", "add_task"]),
                declared("archive", &["list_tasks"]),
                declared("foreign", &["list_tasks"]),
                declared("filled", &["add_note"]),
                declared("nowhere", &["list_tasks"]),
            ])
            .await;
        fixture
            .write_page(json!({
                "page_id": "empty",
                "node_did": fixture.node_did,
                "display_name": "Empty",
                "module": "export default {}",
                "enabled": true,
            }))
            .await;
        fixture
            .write_surface(board_surface(&fixture.node_did, "board", true))
            .await;
        let row = fixture
            .access
            .execute("{ DatastoreToolSurface(filter: {surface_id: {_eq: \"board\"}}) { _docID } }")
            .await
            .unwrap();
        let board_doc = row["data"]["DatastoreToolSurface"][0]["_docID"]
            .as_str()
            .unwrap();
        fixture
            .access
            .add_actor_relationship(
                "DatastoreToolSurface",
                board_doc,
                "reader",
                &fixture.client_did,
            )
            .await
            .unwrap();
        fixture
            .write_surface(board_surface(&fixture.node_did, "archive", false))
            .await;
        fixture
            .write_surface(board_surface(&fixture.other_node_did, "foreign", true))
            .await;
        fixture
            .write_surface(json!({
                "surface_id": "filled",
                "node_did": fixture.node_did,
                "entries": {"entries": [{
                    "tool_name": "add_note",
                    "collection": "BoardTask",
                    "description": "Add one note under the current run.",
                    "fields": [
                        {"name": "title", "required": true},
                        {"name": "lane", "required": false, "fill": "correlation"},
                    ],
                }]},
            }))
            .await;
        fixture
    }

    async fn write_page(&self, page: Value) {
        let document: PageDocument = serde_json::from_value(page).unwrap();
        let value = serde_json::to_value(document).unwrap();
        let plan = DesiredStateApplyPlan::new(vec![DesiredStateApplyDocument {
            collection: Collection::Page,
            add: value.clone(),
            update: value,
        }])
        .unwrap();
        self.access
            .transact_write("test.ux_data.page", |txn| {
                let plan = &plan;
                Box::pin(async move {
                    apply_desired_state_plan(
                        txn,
                        plan,
                        &gents_inference::resolved::ProviderProfilePolicy,
                    )
                    .await
                })
            })
            .await
            .unwrap();
    }

    async fn write_board_page(&self, data: Vec<UxDataSurface>) {
        let page = serde_json::to_value(board_page_doc(&self.node_did, data, true)).unwrap();
        self.write_page(page).await;
        let row = self
            .access
            .execute("{ Page(filter: {page_id: {_eq: \"board\"}}) { _docID } }")
            .await
            .unwrap();
        let page_doc = row["data"]["Page"][0]["_docID"].as_str().unwrap();
        let _ = self
            .access
            .add_actor_relationship("Page", page_doc, "reader", &self.client_did)
            .await;
    }

    async fn write_surface(&self, surface: Value) {
        self.try_write_surface(surface).await.unwrap();
    }

    async fn try_write_surface(&self, surface: Value) -> Result<()> {
        let document: DatastoreToolSurfaceDocument = serde_json::from_value(surface).unwrap();
        let value = serde_json::to_value(document).unwrap();
        let plan = DesiredStateApplyPlan::new(vec![DesiredStateApplyDocument {
            collection: Collection::DatastoreToolSurface,
            add: value.clone(),
            update: value,
        }])
        .unwrap();
        self.access
            .transact_write("test.ux_data.surface", |txn| {
                let plan = &plan;
                Box::pin(async move {
                    apply_desired_state_plan(
                        txn,
                        plan,
                        &gents_inference::resolved::ProviderProfilePolicy,
                    )
                    .await
                })
            })
            .await?;
        Ok(())
    }

    async fn call(&self, surface: &str, tool: &str, args: Value) -> Result<Value> {
        self.call_as(BOARD, &self.node_did, surface, tool, args)
            .await
    }

    async fn call_as(
        &self,
        ux: &str,
        node_did: &str,
        surface: &str,
        tool: &str,
        args: Value,
    ) -> Result<Value> {
        call(
            &self.access,
            UxDataCall {
                ux: ux.into(),
                node_did: node_did.into(),
                surface: surface.into(),
                tool: tool.into(),
                args,
            },
        )
        .await
    }

    async fn refusal(&self, surface: &str, tool: &str) -> String {
        format!(
            "{:#}",
            self.call(surface, tool, json!({})).await.unwrap_err()
        )
    }
}

fn declared(surface: &str, tools: &[&str]) -> UxDataSurface {
    UxDataSurface {
        surface: surface.into(),
        tools: tools.iter().map(|tool| (*tool).to_owned()).collect(),
    }
}

fn board_surface(node_did: &str, surface_id: &str, enabled: bool) -> Value {
    json!({
        "surface_id": surface_id,
        "node_did": node_did,
        "enabled": enabled,
        "entries": {"entries": [
            {
                "kind": "query",
                "tool_name": "list_tasks",
                "collection": "BoardTask",
                "description": "Every task on the board.",
                "fields": ["title", "lane"],
            },
            {
                "tool_name": "add_task",
                "collection": "BoardTask",
                "description": "Add one task to the board.",
                "fields": [
                    {"name": "title", "required": true},
                    {"name": "lane", "required": true},
                ],
            },
        ]},
    })
}

#[nuclei::test]
async fn watch_emits_declared_query_snapshots_for_writes_and_deletes() {
    let fixture = Fixture::new().await;
    let did = fixture.node.node_identity_did().unwrap().to_owned();
    fixture
        .write_surface(board_surface(&did, "board", true))
        .await;
    let request = UxDataCall {
        ux: BOARD.into(),
        node_did: did.clone(),
        surface: "board".into(),
        tool: "list_tasks".into(),
        args: json!({}),
    };
    let mut watch = watch_local(
        fixture.node.clone(),
        fixture.access.clone(),
        request.clone(),
    )
    .await
    .unwrap();
    assert_eq!(watch.initial()["output"]["count"], 0);
    fixture
        .access
        .write(
            "test.ux_watch.create",
            r#"mutation { create_BoardTask(input: {title:"first", lane:"todo"}) { _docID } }"#,
        )
        .await
        .unwrap();
    let updated = nuclei::time::timeout(std::time::Duration::from_secs(5), watch.next())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(updated["output"]["count"], 1);
    fixture
        .access
        .write(
            "test.ux_watch.delete",
            r#"mutation { delete_BoardTask(filter: {title:{_eq:"first"}}) { _docID } }"#,
        )
        .await
        .unwrap();
    let deleted = nuclei::time::timeout(std::time::Duration::from_secs(5), watch.next())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(deleted["output"]["count"], 0);
    let reopened = watch_local(fixture.node.clone(), fixture.access.clone(), request)
        .await
        .unwrap();
    assert_eq!(reopened.initial()["output"]["count"], 0);
}

#[nuclei::test]
async fn watch_refuses_foreign_nodes_undeclared_and_mutating_tools() {
    let fixture = Fixture::new().await;
    let did = fixture.node.node_identity_did().unwrap().to_owned();
    fixture
        .write_surface(board_surface(&did, "board", true))
        .await;
    let request = UxDataCall {
        ux: BOARD.into(),
        node_did: did,
        surface: "board".into(),
        tool: "list_tasks".into(),
        args: json!({}),
    };
    let mut other = request.clone();
    other.node_did = fixture.other_node_did.clone();
    assert!(
        watch_local(fixture.node.clone(), fixture.access.clone(), other)
            .await
            .is_err()
    );
    let mut other = request.clone();
    other.tool = "add_task".into();
    assert!(
        watch_local(fixture.node.clone(), fixture.access.clone(), other)
            .await
            .is_err()
    );
    let mut other = request;
    other.tool = "undeclared".into();
    assert!(
        watch_local(fixture.node.clone(), fixture.access.clone(), other)
            .await
            .is_err()
    );
}

#[nuclei::test]
async fn watch_stops_when_the_declared_surface_is_disabled() {
    let fixture = Fixture::new().await;
    let did = fixture.node.node_identity_did().unwrap().to_owned();
    fixture
        .write_surface(board_surface(&did, "board", true))
        .await;
    let request = UxDataCall {
        ux: BOARD.into(),
        node_did: did.clone(),
        surface: "board".into(),
        tool: "list_tasks".into(),
        args: json!({}),
    };
    let mut watch = watch_local(fixture.node.clone(), fixture.access.clone(), request)
        .await
        .unwrap();
    fixture
        .write_surface(board_surface(&did, "board", false))
        .await;
    let error = nuclei::time::timeout(std::time::Duration::from_secs(5), watch.next())
        .await
        .unwrap()
        .unwrap_err();
    assert!(format!("{error:#}").contains("disabled"));
    fixture
        .write_surface(board_surface(&did, "board", true))
        .await;
    assert!(watch
        .next()
        .await
        .unwrap_err()
        .to_string()
        .contains("closed"));
}

#[nuclei::test]
async fn watch_stops_when_the_query_projection_changes() {
    let fixture = Fixture::new().await;
    let did = fixture.node.node_identity_did().unwrap().to_owned();
    fixture
        .write_surface(board_surface(&did, "board", true))
        .await;
    let request = UxDataCall {
        ux: BOARD.into(),
        node_did: did.clone(),
        surface: "board".into(),
        tool: "list_tasks".into(),
        args: json!({}),
    };
    let mut watch = watch_local(fixture.node.clone(), fixture.access.clone(), request)
        .await
        .unwrap();
    let mut surface = board_surface(&did, "board", true);
    surface["entries"]["entries"][0]["fields"] = json!(["title"]);
    fixture.write_surface(surface).await;
    let error = nuclei::time::timeout(std::time::Duration::from_secs(5), watch.next())
        .await
        .unwrap()
        .unwrap_err();
    assert!(format!("{error:#}").contains("declaration changed"));
}

#[nuclei::test]
async fn a_page_creates_through_the_declared_create_tool_and_reads_it_back() {
    let fixture = Fixture::new().await;
    let mut created = None;
    for case in gents_lean_vocab::families::household_ux_create_embedded::cases() {
        let outcome = fixture
            .call(
                "board",
                "add_task",
                json!({"title": "Write the tests", "lane": "doing"}),
            )
            .await;
        case.check(outcome.is_ok());
        created = outcome.ok();
    }
    let created = created.unwrap();
    assert_eq!(created["kind"], "create");
    assert_eq!(created["output"]["collection"], "BoardTask");
    let doc_id = created["output"]["document_id"].as_str().unwrap();
    assert!(!doc_id.is_empty());
    assert_eq!(created["output"]["document"]["title"], "Write the tests");
    assert_eq!(created["output"]["document"]["lane"], "doing");
    assert_eq!(created["output"]["document"]["_docID"], doc_id);

    let listed = fixture
        .call("board", "list_tasks", json!({}))
        .await
        .unwrap();
    assert_eq!(listed["kind"], "query");
    assert_eq!(listed["output"]["collection"], "BoardTask");
    assert_eq!(listed["output"]["count"], 1);
    assert_eq!(listed["output"]["returned_count"], 1);
    assert_eq!(listed["output"]["truncated"], false);
    assert_eq!(
        listed["output"]["results"],
        json!([{"title": "Write the tests", "lane": "doing"}])
    );

    let absent = fixture
        .call("board", "list_tasks", Value::Null)
        .await
        .unwrap();
    assert_eq!(
        absent["output"]["count"], 1,
        "absent args mean no arguments"
    );
    let projected = fixture
        .call("board", "list_tasks", json!({"fields": ["title"]}))
        .await
        .unwrap();
    assert_eq!(
        projected["output"]["results"],
        json!([{"title": "Write the tests"}])
    );
    fixture.node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn cached_operator_tools_recheck_current_source_and_roll_back() {
    let fixture = Fixture::new().await;
    let surface = find_surface(&fixture.access, &fixture.node_did, "board")
        .await
        .unwrap()
        .unwrap();
    let entries = surface.entries.as_ref().unwrap();
    let query = entries
        .iter()
        .find_map(|entry| match entry {
            SurfaceToolDecl::Query(decl) if decl.tool_name == "list_tasks" => Some(decl.clone()),
            _ => None,
        })
        .unwrap();
    let write = entries
        .iter()
        .find_map(|entry| match entry {
            SurfaceToolDecl::Create(decl) if decl.tool_name == "add_task" => Some(decl.clone()),
            _ => None,
        })
        .unwrap();
    let query = BoundedQueryTool::new(fixture.access.clone(), query)
        .declared_by(Some("board".into()))
        .with_visible_surface_owner(fixture.node_did.clone());
    let write = BoundedWriteTool::new(fixture.access.clone(), write)
        .declared_by(Some("board".into()))
        .with_data_scope(gents_documents::DatastoreSurfaceScope::VisibleCaller(
            fixture.node_did.clone(),
        ));
    let initial = query
        .call(
            BoundedQueryParams(Map::new()),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap();
    assert!(initial.contains("BoardTask"));
    let successful = write
        .call(
            BoundedWriteParams(
                serde_json::from_value(json!({"title":"kept", "lane":"doing"})).unwrap(),
            ),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap();
    assert!(successful.contains("kept"));
    let before = fixture
        .access
        .execute("{ BoardTask { _docID title lane } }")
        .await
        .unwrap();
    let (failed, mutations) =
        gents_store::config_client::ConfigApplyTxn::with_successful_mutation_failure_at(
            Some(1),
            write.call(
                BoundedWriteParams(
                    serde_json::from_value(json!({"title":"rolled-back", "lane":"doing"})).unwrap(),
                ),
                &gents_loop::tool::ToolCallEnvelope::default(),
            ),
        )
        .await;
    assert!(failed.is_err());
    assert_eq!(mutations, 1);
    assert_eq!(
        fixture
            .access
            .execute("{ BoardTask { _docID title lane } }")
            .await
            .unwrap(),
        before
    );
    fixture
        .write_surface(board_surface(&fixture.node_did, "board", false))
        .await;
    assert!(query
        .call(
            BoundedQueryParams(Map::new()),
            &gents_loop::tool::ToolCallEnvelope::default()
        )
        .await
        .is_err());
    assert!(write
        .call(
            BoundedWriteParams(
                serde_json::from_value(json!({"title":"denied", "lane":"doing"})).unwrap()
            ),
            &gents_loop::tool::ToolCallEnvelope::default()
        )
        .await
        .is_err());
    assert_eq!(
        fixture
            .access
            .execute("{ BoardTask { _docID title lane } }")
            .await
            .unwrap(),
        before
    );
    fixture.node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn http_operator_signs_ux_create_from_page_document() {
    let fixture = Fixture::new().await;
    let mut approved = None;
    for case in gents_lean_vocab::families::household_ux_create_remote::cases() {
        let unsigned;
        let access = if case.input.signed_graph {
            &fixture.client_access
        } else {
            unsigned =
                ConfigAccess::Graphql(gents_store::config_client::GraphqlEndpoint::as_principal(
                    fixture._db.graphql_endpoint(),
                    fixture.client_did.as_str(),
                ));
            &unsigned
        };
        let request = UxDataCall {
            ux: BOARD.into(),
            node_did: fixture.node_did.clone(),
            surface: "board".into(),
            tool: "add_task".into(),
            args: json!({"title": format!("client-{}", case.input.name), "lane":"doing"}),
        };
        let outcome = call(access, request).await;
        case.check(outcome.is_ok());
        if case.input.signed_graph {
            approved = outcome.ok();
        }
    }
    let outcome = approved.unwrap();
    let doc_id = outcome["output"]["document_id"].as_str().unwrap();
    let history = fixture
        .client_access
        .execute(&format!(
        "{{ _commits(docID: \"{}\") {{ cid height fieldName signature {{ identity type }} }} }}",
        gents_store::graphql::escape_graphql_string(doc_id),
    ))
        .await
        .unwrap();
    let commits =
        gents_store::graphql::composite_commits_at(history["data"].get("_commits"), "_commits")
            .unwrap();
    let genesis = commits.iter().min_by_key(|commit| commit.height).unwrap();
    let signer =
        gents_store::identity::commit_signer_identity_for_did(fixture.client_did.as_str()).unwrap();
    assert_eq!(
        genesis
            .signature
            .as_ref()
            .map(|signature| signature.identity.as_str()),
        Some(signer.as_str())
    );
    assert_ne!(fixture.client_did.as_str(), fixture.node_did);
    let before = fixture
        .client_access
        .execute("{ BoardTask { _docID title lane } }")
        .await
        .unwrap();
    let rollback_request = UxDataCall {
        ux: BOARD.into(),
        node_did: fixture.node_did.clone(),
        surface: "board".into(),
        tool: "add_task".into(),
        args: json!({"title":"rolled-back-client", "lane":"doing"}),
    };
    let (failed, mutations) =
        gents_store::config_client::ConfigApplyTxn::with_successful_mutation_failure_at(
            Some(1),
            call(&fixture.client_access, rollback_request),
        )
        .await;
    assert!(failed.is_err());
    assert_eq!(mutations, 1);
    assert_eq!(
        fixture
            .client_access
            .execute("{ BoardTask { _docID title lane } }")
            .await
            .unwrap(),
        before
    );
    fixture.node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn the_tools_own_refusals_reach_the_page() {
    let fixture = Fixture::new().await;
    let error = fixture
        .call("board", "add_task", json!({"title": "no lane"}))
        .await
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("lane"),
        "the bounded write tool's own refusal: {error:#}"
    );
    let error = fixture
        .call("board", "list_tasks", json!({"fields": ["_docID"]}))
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("allowlist"), "{error:#}");
    let error = fixture
        .call("board", "list_tasks", json!(["title"]))
        .await
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("args must be a JSON object"),
        "{error:#}"
    );
    fixture.node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn an_undeclared_tool_or_surface_is_refused_before_the_node_is_asked() {
    let fixture = Fixture::new().await;
    let error = fixture.refusal("board", "delete_task").await;
    assert!(error.contains("not declared"), "{error}");
    assert!(
        error.contains("may not call tool \"delete_task\" of surface \"board\""),
        "{error}"
    );
    let error = fixture.refusal("notes", "list_tasks").await;
    assert!(error.contains("not declared"), "{error}");
    assert!(error.contains("surface \"notes\""), "{error}");
    fixture.node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn a_disabled_missing_or_foreign_surface_is_refused() {
    let fixture = Fixture::new().await;
    let error = fixture.refusal("archive", "list_tasks").await;
    assert_eq!(error, "surface \"archive\" is disabled");
    let error = fixture.refusal("nowhere", "list_tasks").await;
    assert_eq!(
        error,
        format!(
            "surface \"nowhere\" is not installed on node {}",
            fixture.node_did
        )
    );
    let error = fixture.refusal("foreign", "list_tasks").await;
    assert_eq!(
        error,
        format!(
            "surface \"foreign\" is not installed on node {}",
            fixture.node_did
        )
    );
    let error = format!(
        "{:#}",
        fixture
            .call_as(
                BOARD,
                &fixture.other_node_did,
                "board",
                "list_tasks",
                json!({})
            )
            .await
            .unwrap_err()
    );
    assert!(error.contains("no page"), "{error}");
    fixture.node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn a_surface_without_the_tool_is_refused() {
    let fixture = Fixture::new().await;
    fixture
        .write_board_page(vec![declared(
            "board",
            &["list_tasks", "add_task", "rename_task"],
        )])
        .await;
    let error = fixture.refusal("board", "rename_task").await;
    assert_eq!(error, "surface \"board\" has no tool \"rename_task\"");
    fixture.node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn a_page_without_data_grants_or_missing_page_is_refused() {
    let fixture = Fixture::new().await;
    let error = format!(
        "{:#}",
        fixture
            .call_as(
                "page/empty",
                &fixture.node_did,
                "board",
                "list_tasks",
                json!({})
            )
            .await
            .unwrap_err()
    );
    assert_eq!(error, "page \"page/empty\" declares no data surfaces");
    let error = format!(
        "{:#}",
        surfaces(&fixture.access, "page/empty", &fixture.node_did)
            .await
            .unwrap_err()
    );
    assert_eq!(error, "page \"page/empty\" declares no data surfaces");
    let error = format!(
        "{:#}",
        fixture
            .call_as(
                "page/nope",
                &fixture.node_did,
                "board",
                "list_tasks",
                json!({})
            )
            .await
            .unwrap_err()
    );
    assert!(error.contains("no page"), "{error}");
    fixture.node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn a_tool_with_a_runtime_filled_field_is_not_callable_from_a_page() {
    let fixture = Fixture::new().await;
    let error = fixture.refusal("filled", "add_note").await;
    assert_eq!(
        error,
        "tool \"add_note\" has runtime-filled fields and is not callable from a page"
    );
    fixture.node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn surfaces_lists_each_declared_surface_with_its_callable_tools() {
    let fixture = Fixture::new().await;
    let listed = surfaces(&fixture.access, BOARD, &fixture.node_did)
        .await
        .unwrap();
    let listed = listed["surfaces"].as_array().unwrap();
    assert_eq!(listed.len(), 5);

    let board = &listed[0];
    assert_eq!(board["surface"], "board");
    assert_eq!(board["enabled"], true);
    assert!(board.get("missing").is_none());
    let tools = board["tools"].as_array().unwrap();
    assert_eq!(
        tools
            .iter()
            .map(|tool| (
                tool["tool_name"].as_str().unwrap(),
                tool["kind"].as_str().unwrap()
            ))
            .collect::<Vec<_>>(),
        vec![("list_tasks", "query"), ("add_task", "create")]
    );
    assert_eq!(tools[0]["fields"], json!(["title", "lane"]));
    assert_eq!(tools[0]["collection"], "BoardTask");
    assert_eq!(
        tools[1]["fields"],
        json!([{"name": "title", "required": true}, {"name": "lane", "required": true}])
    );

    let archive = &listed[1];
    assert_eq!(archive["surface"], "archive");
    assert_eq!(archive["enabled"], false);
    assert_eq!(
        archive["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["tool_name"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["list_tasks"],
        "only the tools the page names are listed"
    );

    let foreign = &listed[2];
    assert_eq!(foreign["surface"], "foreign");
    assert_eq!(foreign["missing"], true);
    assert_eq!(foreign["enabled"], false);
    assert_eq!(foreign["tools"], json!([]));

    assert_eq!(listed[3]["surface"], "filled");
    assert_eq!(listed[3]["tools"][0]["kind"], "create");
    assert_eq!(
        listed[3]["tools"][0]["fields"][1],
        json!({"name": "lane", "required": false, "fill": "correlation"}),
        "the page sees the fill and can expect the refusal"
    );

    assert_eq!(
        listed[4],
        json!({"surface": "nowhere", "enabled": false, "missing": true, "tools": []})
    );
    fixture.node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn a_page_upserts_its_own_document_and_never_one_another_identity_signed() {
    let fixture = Fixture::new().await;
    fixture
        .write_board_page(vec![declared(
            "board",
            &["list_tasks", "add_task", "move_task"],
        )])
        .await;
    let mut surface = board_surface(&fixture.node_did, "board", true);
    surface["entries"]["entries"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "kind": "upsert",
            "tool_name": "move_task",
            "collection": "BoardTask",
            "description": "Put a task in a lane.",
            "fields": [
                {"name": "title", "required": true},
                {"name": "lane", "required": true},
            ],
            "key_fields": ["title"],
        }));
    fixture.write_surface(surface).await;
    let upsert = |access: ConfigAccess, lane: &'static str| {
        let node_did = fixture.node_did.clone();
        async move {
            call(
                &access,
                UxDataCall {
                    ux: BOARD.into(),
                    node_did,
                    surface: "board".into(),
                    tool: "move_task".into(),
                    args: json!({"title": "page-owned", "lane": lane}),
                },
            )
            .await
        }
    };
    let created = upsert(fixture.client_access.clone(), "doing")
        .await
        .unwrap();
    assert_eq!(created["kind"], "upsert");
    assert_eq!(created["output"]["written"], "created");
    let doc_id = created["output"]["document_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let updated = upsert(fixture.client_access.clone(), "done").await.unwrap();
    assert_eq!(updated["output"]["written"], "updated");
    assert_eq!(updated["output"]["document_id"], doc_id.as_str());
    let signers = gents_store::provenance::document_signers(&fixture.access, &doc_id)
        .await
        .unwrap();
    assert!(!signers.unsigned, "{signers:?}");
    assert_eq!(
        signers.writers,
        std::collections::BTreeSet::from([fixture.client_did.as_str().to_owned()])
    );

    let refused = upsert(fixture.access.clone(), "todo").await.unwrap_err();
    assert!(
        format!("{refused:#}").contains("updates only a document its writer signed"),
        "{refused:#}"
    );
    let rows = fixture
        .access
        .execute("{ BoardTask(filter: {title: {_eq: \"page-owned\"}}) { _docID lane } }")
        .await
        .unwrap();
    assert_eq!(
        rows["data"]["BoardTask"],
        json!([{"_docID": doc_id, "lane": "done"}])
    );
    fixture.node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn a_page_updates_across_writers_with_literal_fill_and_queries_with_literal_filter() {
    let fixture = Fixture::new().await;
    fixture
        .write_board_page(vec![declared(
            "board",
            &["list_tasks", "add_task", "complete_task", "list_done"],
        )])
        .await;
    let mut surface = board_surface(&fixture.node_did, "board", true);
    let entries = surface["entries"]["entries"].as_array_mut().unwrap();
    entries.push(json!({
        "kind": "update",
        "tool_name": "complete_task",
        "collection": "BoardTask",
        "description": "Mark any readable task done.",
        "key_fields": ["title"],
        "fields": [
            {"name": "lane", "fill": {"literal": "done"}},
        ],
    }));
    entries.push(json!({
        "kind": "query",
        "tool_name": "list_done",
        "collection": "BoardTask",
        "description": "Only completed tasks.",
        "fields": ["title", "lane"],
        "filter_fields": [
            {"name": "lane", "fill": {"literal": "done"}},
        ],
    }));
    fixture.write_surface(surface).await;

    // Created by node identity (NOT client_access).
    fixture
        .call("board", "add_task", json!({"title": "t1", "lane": "todo"}))
        .await
        .unwrap();
    fixture
        .call("board", "add_task", json!({"title": "t2", "lane": "doing"}))
        .await
        .unwrap();

    // Page updates the node-signed document via kind: "update" (literal stamps lane = "done").
    let updated = call(
        &fixture.client_access,
        UxDataCall {
            ux: BOARD.into(),
            node_did: fixture.node_did.clone(),
            surface: "board".into(),
            tool: "complete_task".into(),
            args: json!({"title": "t1"}),
        },
    )
    .await
    .unwrap();
    assert_eq!(updated["kind"], "update");
    assert_eq!(updated["output"]["written"], "updated");
    assert_eq!(updated["output"]["document"]["lane"], "done");

    // Page queries with literal filter: only "done" tasks are returned, and caller cannot override.
    let done = call(
        &fixture.client_access,
        UxDataCall {
            ux: BOARD.into(),
            node_did: fixture.node_did.clone(),
            surface: "board".into(),
            tool: "list_done".into(),
            args: json!({}),
        },
    )
    .await
    .unwrap();
    assert_eq!(done["kind"], "query");
    assert_eq!(done["output"]["count"], 1);
    assert_eq!(done["output"]["results"][0]["title"], "t1");

    let override_err = call(
        &fixture.client_access,
        UxDataCall {
            ux: BOARD.into(),
            node_did: fixture.node_did.clone(),
            surface: "board".into(),
            tool: "list_done".into(),
            args: json!({"lane": "doing"}),
        },
    )
    .await
    .unwrap_err();
    assert!(
        format!("{override_err:#}").contains("is fixed by the surface"),
        "{override_err:#}"
    );

    let mut watch = watch_local(
        fixture.node.clone(),
        fixture.client_access.clone(),
        UxDataCall {
            ux: BOARD.into(),
            node_did: fixture.node_did.clone(),
            surface: "board".into(),
            tool: "list_done".into(),
            args: json!({}),
        },
    )
    .await
    .unwrap();
    assert_eq!(watch.initial()["output"]["count"], 1);
    assert_eq!(watch.initial()["output"]["results"][0]["title"], "t1");

    fixture
        .call("board", "add_task", json!({"title": "t3", "lane": "todo"}))
        .await
        .unwrap();
    call(
        &fixture.client_access,
        UxDataCall {
            ux: BOARD.into(),
            node_did: fixture.node_did.clone(),
            surface: "board".into(),
            tool: "complete_task".into(),
            args: json!({"title": "t2"}),
        },
    )
    .await
    .unwrap();
    let updated_watch = watch.next().await.unwrap();
    assert_eq!(updated_watch["output"]["count"], 2);
    let titles: std::collections::BTreeSet<_> = updated_watch["output"]["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["title"].as_str().unwrap())
        .collect();
    assert_eq!(titles, std::collections::BTreeSet::from(["t1", "t2"]));
    drop(watch);

    fixture.node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn a_page_deletes_through_declared_delete_tool_and_revalidates_page_grant() {
    use crate::defra_tools::defra_write::{BoundedDeleteParams, BoundedDeleteTool};

    let fixture = Fixture::new().await;
    fixture
        .access
        .grant_node_permission(&fixture.client_did, NodePermission::DocumentDelete)
        .await
        .unwrap();
    fixture
        .write_board_page(vec![declared(
            "board",
            &[
                "list_tasks",
                "add_task",
                "delete_task_by_id",
                "delete_task_by_title",
                "delete_task_filled",
            ],
        )])
        .await;
    let mut surface = board_surface(&fixture.node_did, "board", true);
    let entries = surface["entries"]["entries"].as_array_mut().unwrap();
    entries.push(json!({
        "kind": "delete",
        "tool_name": "delete_task_by_id",
        "collection": "BoardTask",
        "description": "Delete a task by _docID."
    }));
    entries.push(json!({
        "kind": "delete",
        "tool_name": "delete_task_by_title",
        "collection": "BoardTask",
        "description": "Delete a task by title.",
        "key_fields": ["title"]
    }));
    entries.push(json!({
        "kind": "delete",
        "tool_name": "delete_task_filled",
        "collection": "BoardTask",
        "description": "Delete with runtime fill.",
        "key_fields": ["title"],
        "fields": [{"name": "title", "fill": "correlation"}]
    }));
    fixture.write_surface(surface).await;

    let created_local = fixture
        .call(
            "board",
            "add_task",
            json!({"title": "local-del", "lane": "todo"}),
        )
        .await
        .unwrap();
    let local_doc_id = created_local["output"]["document_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let deleted_local = fixture
        .call(
            "board",
            "delete_task_by_id",
            json!({"_docID": local_doc_id}),
        )
        .await
        .unwrap();
    assert_eq!(deleted_local["kind"], "delete");
    assert_eq!(deleted_local["output"]["deleted"], true);
    assert_eq!(deleted_local["output"]["document_id"], local_doc_id);

    // Client-signed HTTP path via `client_access` (exercises `client_schema` + `delete_document_with_schema`).
    let created_http = call(
        &fixture.client_access,
        UxDataCall {
            ux: BOARD.into(),
            node_did: fixture.node_did.clone(),
            surface: "board".into(),
            tool: "add_task".into(),
            args: json!({"title": "http-del", "lane": "todo"}),
        },
    )
    .await
    .unwrap();
    let http_doc_id = created_http["output"]["document_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let deleted_http = call(
        &fixture.client_access,
        UxDataCall {
            ux: BOARD.into(),
            node_did: fixture.node_did.clone(),
            surface: "board".into(),
            tool: "delete_task_by_title".into(),
            args: json!({"title": "http-del"}),
        },
    )
    .await
    .unwrap();
    assert_eq!(deleted_http["kind"], "delete");
    assert_eq!(deleted_http["output"]["deleted"], true);
    assert_eq!(deleted_http["output"]["document_id"], http_doc_id);

    // Runtime-filled delete tool is refused from a page.
    let fill_err = fixture.refusal("board", "delete_task_filled").await;
    assert_eq!(
        fill_err,
        "tool \"delete_task_filled\" has runtime-filled fields and is not callable from a page"
    );

    // Direct in-transaction Page revalidation: build a cached BoundedDeleteTool while granted,
    // then strip the grant and verify the transaction itself refuses before deleting!
    let created_guard = fixture
        .call(
            "board",
            "add_task",
            json!({"title": "guard-task", "lane": "todo"}),
        )
        .await
        .unwrap();
    let guard_doc_id = created_guard["output"]["document_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let cached_delete = BoundedDeleteTool::new(
        fixture.access.clone(),
        gents_documents::DeleteToolDecl {
            tool_name: "delete_task_by_id".into(),
            collection: "BoardTask".into(),
            description: "Delete a task by _docID.".into(),
            key_fields: None,
            fields: Vec::new(),
        },
    )
    .declared_by(Some("board".into()))
    .with_visible_page_owner(fixture.node_did.clone(), "board".into());

    // Revoke tool grant from the page document.
    fixture
        .write_board_page(vec![declared("board", &["list_tasks", "add_task"])])
        .await;
    let revoked_err = Tool::call(
        &cached_delete,
        BoundedDeleteParams(serde_json::from_value(json!({"_docID": guard_doc_id})).unwrap()),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .expect_err("revoked page grant must refuse inside delete transaction");
    assert!(
        revoked_err
            .to_string()
            .contains("not declared in its data grants"),
        "{revoked_err}"
    );

    // Re-grant tool, then disable the page document.
    fixture
        .write_page(json!({
            "page_id": "board",
            "node_did": fixture.node_did,
            "display_name": "Board",
            "module": "export default {}",
            "data": [{"surface": "board", "tools": ["delete_task_by_id"]}],
            "enabled": false,
        }))
        .await;
    let disabled_err = Tool::call(
        &cached_delete,
        BoundedDeleteParams(serde_json::from_value(json!({"_docID": guard_doc_id})).unwrap()),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .expect_err("disabled page must refuse inside delete transaction");
    assert!(
        disabled_err.to_string().contains("is disabled"),
        "{disabled_err}"
    );

    let surviving = fixture
        .access
        .execute(&format!(
            r#"{{ BoardTask(docID: "{guard_doc_id}") {{ _docID title }} }}"#
        ))
        .await
        .unwrap();
    assert_eq!(
        surviving["data"]["BoardTask"].as_array().map(Vec::len),
        Some(1),
        "guarded row must survive revoked/disabled page deletes: {surviving}"
    );

    fixture.node.shutdown().await.expect("node shutdown");
}
