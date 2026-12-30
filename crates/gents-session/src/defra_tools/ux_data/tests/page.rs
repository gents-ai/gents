//! The document door of the data path: a `Page` document's own `data` is the
//! declaration, read from the node the call names.

use super::*;

const PAGE: &str = "page/board";

impl Fixture {
    fn board_page(&self, enabled: bool) -> Value {
        json!({
            "page_id": "board",
            "node_did": self.node_did,
            "display_name": "Board",
            "module": "export default { id: 'board', register() {} }",
            "data": [{"surface": "board", "tools": ["list_tasks", "add_task"]}],
            "enabled": enabled,
        })
    }
}

#[test]
fn page_data_admission_matches_lean() {
    gents_lean_vocab::families::plugin_job_page_data_call_allowed::replay(|input| {
        page_data_call_allowed(input.declared, input.enabled)
    });
    gents_lean_vocab::families::plugin_job_page_loadable::replay(|input| {
        let page: gents_documents::PageDocument = serde_json::from_value(json!({
            "page_id": "board", "node_did": NODE, "module": "export default {}",
            "enabled": input.enabled,
        }))
        .unwrap();
        gents_documents::ux_page::load(&page).is_ok()
    });
}

#[nuclei::test]
async fn a_page_document_calls_only_what_it_declares_while_enabled() {
    let fixture = Fixture::new().await;
    fixture.write_page(fixture.board_page(true)).await;

    let listings = gents_documents::ux_page::list(&fixture.access, &fixture.node_did)
        .await
        .unwrap();
    assert_eq!(listings.len(), 2);
    let board = listings.iter().find(|item| item.id == PAGE).unwrap();
    assert_eq!(board.default_enabled, Some(true));

    let created = fixture
        .call_as(
            PAGE,
            &fixture.node_did,
            "board",
            "add_task",
            json!({"title": "Ship the page", "lane": "doing"}),
        )
        .await
        .unwrap();
    assert_eq!(created["kind"], "create");
    let listed = fixture
        .call_as(PAGE, &fixture.node_did, "board", "list_tasks", json!({}))
        .await
        .unwrap();
    assert_eq!(
        listed["output"]["results"],
        json!([{"title": "Ship the page", "lane": "doing"}])
    );

    let undeclared = fixture
        .call_as(PAGE, &fixture.node_did, "archive", "list_tasks", json!({}))
        .await
        .unwrap_err();
    assert!(
        format!("{undeclared:#}").contains("not declared"),
        "{undeclared:#}"
    );
    let listed = surfaces(&fixture.access, PAGE, &fixture.node_did)
        .await
        .unwrap();
    assert_eq!(listed["surfaces"][0]["surface"], "board");
    assert_eq!(listed["surfaces"][0]["tools"].as_array().unwrap().len(), 2);

    fixture.write_page(fixture.board_page(false)).await;
    let disabled = fixture
        .call_as(PAGE, &fixture.node_did, "board", "list_tasks", json!({}))
        .await
        .unwrap_err();
    assert!(
        format!("{disabled:#}").contains("is disabled"),
        "{disabled:#}"
    );
    let disabled = surfaces(&fixture.access, PAGE, &fixture.node_did)
        .await
        .unwrap_err();
    assert!(
        format!("{disabled:#}").contains("is disabled"),
        "{disabled:#}"
    );

    let missing = fixture
        .call_as(
            "page/absent",
            &fixture.node_did,
            "board",
            "list_tasks",
            json!({}),
        )
        .await
        .unwrap_err();
    assert!(format!("{missing:#}").contains("no page"), "{missing:#}");
    fixture.node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn a_page_document_is_read_under_the_callers_own_access() {
    let fixture = Fixture::new().await;
    fixture.write_page(fixture.board_page(true)).await;
    let stranger = gents_store::identity::KeyIdentity::load_or_create(
        fixture.home.path().join("stranger.key"),
        None,
    )
    .unwrap();
    use gents_store::identity::NodeIdentity as _;
    let access = ConfigAccess::local_as(
        fixture.node.clone(),
        identity::Did::new(stranger.did()).unwrap(),
    );
    let seen = gents_documents::ux_page::list(&access, &fixture.node_did).await;
    assert!(
        seen.map_or(true, |pages| pages.is_empty()),
        "an identity with no grant sees no page"
    );
    fixture.node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn a_page_document_creates_through_the_desktops_remote_access() {
    let fixture = Fixture::new().await;
    fixture.write_page(fixture.board_page(true)).await;
    let page = fixture
        .access
        .execute("{ Page(filter: {page_id: {_eq: \"board\"}}) { _docID } }")
        .await
        .unwrap();
    fixture
        .access
        .add_actor_relationship(
            "Page",
            page["data"]["Page"][0]["_docID"].as_str().unwrap(),
            "reader",
            &fixture.client_did,
        )
        .await
        .unwrap();
    let request = |tool: &str, args: Value| UxDataCall {
        ux: PAGE.into(),
        node_did: fixture.node_did.clone(),
        surface: "board".into(),
        tool: tool.into(),
        args,
    };
    let created = call(
        &fixture.client_access,
        request(
            "add_task",
            json!({"title": "From the desktop", "lane": "doing"}),
        ),
    )
    .await
    .unwrap();
    assert_eq!(created["kind"], "create");
    let listed = call(&fixture.client_access, request("list_tasks", json!({})))
        .await
        .unwrap();
    assert_eq!(
        listed["output"]["results"],
        json!([{"title": "From the desktop", "lane": "doing"}])
    );

    fixture.write_page(fixture.board_page(false)).await;
    let disabled = call(
        &fixture.client_access,
        request(
            "add_task",
            json!({"title": "After disable", "lane": "doing"}),
        ),
    )
    .await
    .unwrap_err();
    assert!(
        format!("{disabled:#}").contains("is disabled"),
        "{disabled:#}"
    );
    fixture.node.shutdown().await.expect("node shutdown");
}

/// The core collection a page may list, never write: open questions put to
/// the person reading the page.
mod questions {
    use super::*;
    use gents_loop::tool::{AdmittedClientContext, ToolCallEnvelope, ToolRequestContext};
    use gents_store::identity::NodeIdentity as _;

    const INBOX: &str = "page/inbox";
    const AGENT_NONCE: &str = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";
    const FIELDS: [&str; 7] = [
        "title",
        "question",
        "status",
        "asker_did",
        "session_id",
        "created_at",
        "updated_at",
    ];

    fn list_questions() -> Value {
        json!({
            "kind": "query",
            "tool_name": "list_questions",
            "collection": "Question",
            "description": "The questions put to the reader, optionally only those in one status.",
            "fields": FIELDS,
            "filter_fields": [{"name": "status"}],
        })
    }

    fn inbox_surface(node_did: &str, entries: Vec<Value>) -> Value {
        json!({
            "surface_id": "inbox-page",
            "node_did": node_did,
            "enabled": true,
            "entries": {"entries": entries},
        })
    }

    fn inbox_page(node_did: &str, tools: &[&str]) -> Value {
        json!({
            "page_id": "inbox",
            "node_did": node_did,
            "display_name": "Inbox",
            "module": "export default { id: 'inbox', register() {} }",
            "data": [{"surface": "inbox-page", "tools": tools}],
            "enabled": true,
        })
    }

    impl Fixture {
        /// `did` may read the Inbox page and its surface, as a person of the
        /// node may; what it reads through them is up to each row's policy.
        async fn let_read_the_inbox(&self, did: &identity::Did) {
            for permission in [NodePermission::DocumentRead, NodePermission::CollectionGet] {
                self.access
                    .grant_node_permission(did, permission)
                    .await
                    .unwrap();
            }
            for (collection, filter) in [
                ("Page", "page_id: {_eq: \"inbox\"}"),
                ("DatastoreToolSurface", "surface_id: {_eq: \"inbox-page\"}"),
            ] {
                let row = self
                    .access
                    .execute(&format!(
                        "{{ {collection}(filter: {{{filter}}}) {{ _docID }} }}"
                    ))
                    .await
                    .unwrap();
                let doc = row["data"][collection][0]["_docID"].as_str().unwrap();
                self.access
                    .add_actor_relationship(collection, doc, "reader", did)
                    .await
                    .unwrap();
            }
        }

        /// An Agent of this node asks the person `addressee` one question
        /// with the core `ask` tool, from session `inbox-session`.
        async fn ask(&self, addressee: &str) -> Value {
            let agent = gents_store::test_support::fixture_agent(AGENT_NONCE);
            let agent_did = identity::Did::new(agent.did()).unwrap();
            for permission in [
                NodePermission::DocumentRead,
                NodePermission::DocumentUpdate,
                NodePermission::CollectionGet,
                NodePermission::DacRelationAdd,
            ] {
                self.access
                    .grant_node_permission(&agent_did, permission)
                    .await
                    .unwrap();
            }
            let tool = crate::session::question::AskTool::new(
                self.node.clone(),
                gents_store::test_support::fixture_agent_access(&self.node, AGENT_NONCE),
            );
            let request = ToolRequestContext {
                request_id: "inbox-request".into(),
                request_doc_id: "inbox-request-doc".into(),
                node_did: self.node_did.clone(),
                agent_did: agent.did().to_owned(),
                session_id: "inbox-session".into(),
                caused_by_source_doc_id: None,
                admitted_client: Some(AdmittedClientContext {
                    signer_did: addressee.to_owned(),
                    request_doc_id: "inbox-request-doc".into(),
                    session_doc_id: "inbox-session-doc".into(),
                    agent_doc_id: "inbox-agent-doc".into(),
                }),
                withhold_ask: false,
            };
            let params = serde_json::from_value(json!({
                "title": "Release channel",
                "question": {
                    "prompt": "Which channel ships first?",
                    "options": [{"id": "beta", "label": "Beta"}, {"id": "stable", "label": "Stable"}],
                },
            }))
            .unwrap();
            let receipt: Value = serde_json::from_str(
                &tool
                    .call_with_request(params, &ToolCallEnvelope::default(), &request)
                    .await
                    .unwrap(),
            )
            .unwrap();
            assert_eq!(receipt["outcome"], "asked", "{receipt}");
            assert_eq!(receipt["question"]["addressee_did"], addressee);
            json!({"asker_did": agent.did()})
        }
    }

    fn open_questions(node_did: &str, tool: &str) -> UxDataCall {
        UxDataCall {
            ux: INBOX.into(),
            node_did: node_did.into(),
            surface: "inbox-page".into(),
            tool: tool.into(),
            args: json!({"status": "open"}),
        }
    }

    #[nuclei::test]
    async fn a_page_lists_the_open_questions_put_to_its_reader_and_never_writes_one() {
        let fixture = Fixture::with_fixture_root().await;
        fixture
            .write_surface(inbox_surface(&fixture.node_did, vec![list_questions()]))
            .await;
        fixture
            .write_page(inbox_page(&fixture.node_did, &["list_questions"]))
            .await;
        fixture.let_read_the_inbox(&fixture.client_did).await;
        let other = gents_store::identity::KeyIdentity::load_or_create(
            fixture.home.path().join("other-person.key"),
            None,
        )
        .unwrap();
        let other_did = identity::Did::new(other.did()).unwrap();
        fixture.let_read_the_inbox(&other_did).await;
        let asked = fixture.ask(fixture.client_did.as_str()).await;

        let addressee_local =
            ConfigAccess::local_as(fixture.node.clone(), fixture.client_did.clone());
        for access in [&addressee_local, &fixture.client_access] {
            let listed = call(access, open_questions(&fixture.node_did, "list_questions"))
                .await
                .unwrap();
            assert_eq!(listed["kind"], "query");
            let rows = listed["output"]["results"].as_array().unwrap();
            assert_eq!(rows.len(), 1, "{listed}");
            let row = rows[0].as_object().unwrap();
            let mut keys: Vec<&str> = row.keys().map(String::as_str).collect();
            keys.sort_unstable();
            let mut want = FIELDS.to_vec();
            want.sort_unstable();
            assert_eq!(keys, want, "{listed}");
            assert_eq!(row["title"], "Release channel");
            assert_eq!(row["status"], "open");
            assert_eq!(row["asker_did"], asked["asker_did"]);
            assert_eq!(row["session_id"], "inbox-session");
            let question: Value = serde_json::from_str(row["question"].as_str().unwrap()).unwrap();
            assert_eq!(question["prompt"], "Which channel ships first?");
        }

        let other_access = ConfigAccess::local_as(fixture.node.clone(), other_did.clone());
        let listed = call(
            &other_access,
            open_questions(&fixture.node_did, "list_questions"),
        )
        .await
        .unwrap();
        assert_eq!(listed["kind"], "query");
        assert_eq!(listed["output"]["results"], json!([]), "{listed}");

        for write in [
            json!({
                "tool_name": "answer_question",
                "collection": "Question",
                "description": "Close a question.",
                "fields": [{"name": "status", "required": true}],
            }),
            json!({
                "kind": "upsert",
                "tool_name": "answer_question",
                "collection": "Question",
                "description": "Close a question.",
                "fields": [{"name": "title", "required": true}, {"name": "status", "required": true}],
                "key_fields": ["title"],
            }),
        ] {
            let refused = fixture
                .try_write_surface(inbox_surface(
                    &fixture.node_did,
                    vec![list_questions(), write.clone()],
                ))
                .await
                .unwrap_err();
            assert!(
                format!("{refused:#}").contains("managed by Gents"),
                "{write}: {refused:#}"
            );
        }
        fixture
            .write_page(inbox_page(
                &fixture.node_did,
                &["list_questions", "answer_question"],
            ))
            .await;
        for access in [&addressee_local, &fixture.client_access] {
            let mut request = open_questions(&fixture.node_did, "answer_question");
            request.args = json!({"title": "Release channel", "status": "answered"});
            let refused = call(access, request).await.unwrap_err();
            assert!(
                format!("{refused:#}").contains("has no tool"),
                "{refused:#}"
            );
            let listed = call(access, open_questions(&fixture.node_did, "list_questions"))
                .await
                .unwrap();
            assert_eq!(listed["output"]["results"].as_array().unwrap().len(), 1);
        }
        let rows = addressee_local
            .execute("{ Question { status } }")
            .await
            .unwrap();
        assert_eq!(
            rows["data"]["Question"],
            json!([{"status": "open"}]),
            "{rows}"
        );
        fixture.node.shutdown().await.expect("node shutdown");
    }
}
