use super::*;

#[nuclei::test]
async fn canonical_selection_reuses_the_callers_read_snapshot() {
    let builder = nuclei::task::spawn_blocking(gents_store::test_support::node_builder).await;
    let node = Arc::new(builder.build().await.unwrap());
    gents_store::schema::ensure_runtime_schemas(&node)
        .await
        .unwrap();
    let did = node.node_identity_did().unwrap().to_owned();
    let request = FileInventoryRequest {
        request_key: "atomic-peer:atomic-session".into(),
        requester_did: did.clone(),
        node_did: did,
        session_id: "atomic-session".into(),
    };
    ConfigAccess::transact_local_readonly(&node, None, "test.hydration.atomic_selection", |txn| {
        let request = &request;
        let writer = Arc::clone(&node);
        Box::pin(async move {
            let before = load_session_selection_in_txn(txn, request).await?;
            assert!(before.documents.is_empty());
            let did = escape_graphql_string(&request.node_did);
            nuclei::spawn(async move {
                ConfigAccess::write_local(
                    &writer,
                    "test.hydration.concurrent_selection",
                    &gents_store::test_support::filed_rows(
                        &writer,
                        &format!(
                            r#"mutation {{ create_CompactionEntry(input: {{
                    compaction_key: "atomic-compaction", session_id: "atomic-session",
                    node_did: "{did}", requester_did: "{did}", sequence: 1
                    }}) {{ _docID }} }}"#,
                        ),
                    )
                    .await,
                )
                .await
            })
            .await?;
            let after = load_session_selection_in_txn(txn, request).await?;
            assert_eq!(
                after.documents, before.documents,
                "a concurrent commit must not change the selected read snapshot"
            );
            Ok::<_, anyhow::Error>(())
        })
    })
    .await
    .unwrap();
    let fresh = load_session_selection(&node, &request).await.unwrap();
    assert_eq!(fresh.documents.len(), 1);
    assert!(fresh
        .documents
        .iter()
        .all(|document| document.collection
            == crate::file_inventory::SessionCollection::CompactionEntry));
    node.shutdown().await.expect("node shutdown");
}

#[test]
fn missing_authorized_roots_do_not_certify_empty_selection() {
    let omitted = defra_node::QueryResponse::success(serde_json::json!({}));
    assert!(required_rows::<serde_json::Value>(&omitted, "AgentToolCall").is_err());
    let explicit = defra_node::QueryResponse::success(serde_json::json!({"AgentToolCall": []}));
    assert!(
        required_rows::<serde_json::Value>(&explicit, "AgentToolCall")
            .unwrap()
            .is_empty()
    );
}

#[nuclei::test]
async fn canonical_selection_enumerates_multiple_native_cursor_pages() {
    use crate::file_inventory::SessionCollection;
    let builder = nuclei::task::spawn_blocking(gents_store::test_support::node_builder).await;
    let node = Arc::new(builder.build().await.unwrap());
    gents_store::schema::ensure_runtime_schemas(&node)
        .await
        .unwrap();
    let did = node.node_identity_did().unwrap().to_owned();
    let request = FileInventoryRequest {
        request_key: "paged-peer:paged-session".into(),
        requester_did: did.clone(),
        node_did: did,
        session_id: "paged-session".into(),
    };
    let expected = ConfigAccess::transact_local_write(
        &node,
        None,
        "test.hydration.seed_cursor_pages",
        |txn| {
            let request = &request;
            Box::pin(async move {
                let mut expected = BTreeSet::new();
                let did = escape_graphql_string(&request.node_did);
                for index in 0..132 {
                    let session = if index < 129 {
                        "paged-session"
                    } else {
                        "other-session"
                    };
                    let response = txn
                        .execute_local_response(
                            &gents_store::test_support::filed_rows_in_txn(
                                txn,
                                &format!(
                                    r#"mutation {{ create_CompactionEntry(input: {{
                        compaction_key: "paged-{index}", session_id: "{session}",
                        node_did: "{did}", requester_did: "{did}", sequence: {index}
                        }}) {{ _docID }} }}"#
                                ),
                            )
                            .await,
                        )
                        .await?;
                    let row = gents_store::graphql::single_mutation_document(
                        &response,
                        "create_CompactionEntry",
                    )?
                    .context("expected one created compaction")?;
                    if index < 129 {
                        expected.insert(row["_docID"].as_str().unwrap().to_owned());
                    }
                }
                let misfiled = gents_store::test_support::filed_input_in_txn(
                    txn,
                    "CompactionEntry",
                    serde_json::json!({
                        "node_did": request.node_did, "session_id": "other-session",
                    }),
                )
                .await;
                let mut row = serde_json::json!({
                    "compaction_key": "misfiled", "session_id": request.session_id,
                    "node_did": request.node_did, "requester_did": request.requester_did,
                    "sequence": 132,
                });
                row["_filed_underID"] = misfiled["_filed_underID"].clone();
                txn.execute(&format!(
                    "mutation {{ create_CompactionEntry(input: {}) {{ _docID }} }}",
                    gents_protocol::graphql::graphql_input_literal(&row)?
                ))
                .await?;
                Ok::<_, anyhow::Error>(expected)
            })
        },
    )
    .await
    .unwrap();
    ConfigAccess::transact_local_readonly(
        &node,
        None,
        "test.hydration.enumerate_cursor_pages",
        |txn| {
            let request = &request;
            let expected = &expected;
            Box::pin(async move {
                let filter = gents_protocol::session::filed_session_scope_filter(
                    &request.node_did,
                    &request.session_id,
                    Some(&request.requester_did),
                );
                let response = txn
                    .execute_local_response(&pages::page_query(
                        SessionCollection::CompactionEntry,
                        &filter,
                        None,
                    ))
                    .await?;
                let (first, next) = gents_store::graphql::cursor_page::<serde_json::Value>(
                    &response,
                    "CompactionEntry",
                )?;
                assert_eq!(first.len(), pages::PAGE_SIZE);
                assert!(next.is_some());
                let selected = load_session_selection_in_txn(txn, request).await?;
                assert!(selected
                    .documents
                    .iter()
                    .all(|document| document.collection == SessionCollection::CompactionEntry));
                let actual = selected
                    .documents
                    .iter()
                    .map(|document| document.doc_id.clone())
                    .collect::<BTreeSet<_>>();
                assert_eq!(&actual, expected);
                assert_eq!(actual.len(), 129);
                Ok::<_, anyhow::Error>(())
            })
        },
    )
    .await
    .unwrap();
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn hydration_segment_selection_uses_the_session_index() {
    use crate::file_inventory::SessionCollection;
    let builder = nuclei::task::spawn_blocking(gents_store::test_support::node_builder).await;
    let node = Arc::new(builder.build().await.unwrap());
    gents_store::schema::ensure_runtime_schemas(&node)
        .await
        .unwrap();
    let request = FileInventoryRequest {
        request_key: "plan-test".into(),
        session_id: "session-1".into(),
        node_did: "did:key:agent-1".into(),
        requester_did: "did:key:requester-1".into(),
    };
    let collection = SessionCollection::AgentOutputSegment;
    let scope = gents_protocol::session::SessionScope {
        node_did: request.node_did,
        session_id: request.session_id,
        requester_did: Some(request.requester_did),
    };
    let filter = pages::session_filter(collection, &scope).unwrap();
    let query = pages::page_query(collection, &filter, None);
    let plan = ConfigAccess::local(node.clone())
        .execute(&format!("query @explain {query}"))
        .await
        .unwrap()
        .to_string();
    assert!(plan.contains("AgentOutputSegment_session_id_ASC"), "{plan}");
    assert!(!plan.contains("AgentOutputSegment_node_did_ASC"), "{plan}");
    node.shutdown().await.expect("node shutdown");
}

fn terminal_output(
    selection: &gents_lean_vocab::families::contracts_terminal_selection_hydration::Selection,
) -> gents_protocol::output::TerminalOutput {
    match (selection.kind.as_str(), &selection.message_doc_id) {
        ("message", Some(message_doc_id)) => gents_protocol::output::TerminalOutput::Message {
            message_doc_id: message_doc_id.clone(),
        },
        ("no_message", None) => gents_protocol::output::TerminalOutput::NoMessage,
        _ => panic!("terminal selection {selection:?} has no production form"),
    }
}

#[nuclei::test]
async fn generated_terminal_selections_preserve_superseded_requests() -> Result<()> {
    let db = gents_store::test_support::TestStore::start(
        "generated-terminal-selections",
        gents_session::test_support::no_lifecycle_plugins(),
    )
    .await;
    let node = db.node.clone();
    let did = node.node_identity_did().unwrap().to_owned();
    let access = ConfigAccess::local(node.clone());
    let cases = gents_lean_vocab::families::contracts_terminal_selection_hydration::cases::<
        gents_protocol::request_lifecycle::RequestLifecycleState,
    >();
    for (index, case) in cases.iter().enumerate() {
        let session = format!("terminal-case-{index}");
        let selection = case.input.selection.as_ref().map(terminal_output);
        let value = serde_json::json!({
            "request_id":format!("terminal-request-{index}"), "purpose":"normal",
            "node_did":did, "requester_did":did, "session_id":session,
            "lifecycle_state":case.input.state, "terminal_output":selection,
        });
        let response = access
            .write(
                "test.hydration.terminal_selection",
                &gents_store::test_support::filed_rows_as(
                    &access,
                    &format!(
                        "mutation {{ create_AgentRequest(input: {}) {{ _docID }} }}",
                        gents_protocol::graphql::graphql_input_literal(&value)?
                    ),
                )
                .await,
            )
            .await?;
        let physical = gents_protocol::graphql::extract_mutation_doc_id(&response, "AgentRequest")?;
        let request = FileInventoryRequest {
            request_key: format!("peer:{session}"),
            requester_did: did.clone(),
            node_did: did.clone(),
            session_id: session,
        };
        let mut row: gents_protocol::row::AgentRequestRow = serde_json::from_value(value.clone())?;
        row.doc_id = Some(physical.clone());
        if row.is_terminal() {
            let observed = gents_session::session::observe_request_output(&access, &row).await?;
            if row.observed_terminal_output()
                == Some(&gents_protocol::output::TerminalOutput::NoMessage)
            {
                assert!(matches!(
                    observed,
                    gents_session::session::CanonicalRequestOutput::TerminalNoMessage
                ));
            } else {
                assert!(matches!(
                    observed,
                    gents_session::session::CanonicalRequestOutput::Loading
                ));
            }
        }
        let retained = access
            .execute(&format!(
                "{{ AgentRequest(docIDs: [\"{}\"]) {{ terminal_output }} }}",
                escape_graphql_string(&physical),
            ))
            .await?;
        assert_eq!(
            gents_protocol::graphql::first_graphql_row(&retained, "AgentRequest")?
                ["terminal_output"],
            value["terminal_output"],
            "observing output must not rewrite its durable selection"
        );
        let selected = load_session_selection(&node, &request).await;
        if let Ok(selected) = &selected {
            assert!(selected.documents.iter().any(|document| document.collection
                == crate::file_inventory::SessionCollection::AgentRequest
                && document.doc_id == physical));
            assert!(
                selected.headers.is_empty(),
                "no terminal header is invented or borrowed"
            );
        }
        case.check(selected.is_ok());
    }
    node.shutdown().await.expect("node shutdown");
    Ok(())
}
