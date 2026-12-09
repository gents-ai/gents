use super::*;
use gents_lean_vocab::families::file_inventory_contracts_shared_reader_snapshot as shared_reader;

type Observations = std::collections::BTreeMap<
    &'static str,
    Vec<
        shared_reader::SharedReaderOutput<
            gents_protocol::file_inventory::FileInventoryRefusalReason,
        >,
    >,
>;

fn observe(
    observed: &mut Observations,
    name: &'static str,
    result: Result<FileInventorySnapshot>,
) -> Option<FileInventorySnapshot> {
    let (output, snapshot) = match result {
        Ok(snapshot) => (
            shared_reader::SharedReaderOutput {
                refusal: None,
                coverage: Some(shared_reader::Coverage {
                    entries: snapshot.binding.coverage.entries,
                    pending: snapshot.binding.coverage.pending,
                    unknown: snapshot.binding.coverage.unknown,
                }),
            },
            Some(snapshot),
        ),
        Err(error) => (
            shared_reader::SharedReaderOutput {
                refusal: Some(refusal_reason(&error)),
                coverage: None,
            },
            None,
        ),
    };
    observed.entry(name).or_default().push(output);
    snapshot
}

#[tokio::test]
async fn shared_reader_metadata_preserves_canonical_authorship_and_image_privacy() {
    let mut observed = Observations::new();
    let (fixture, _request) = published_admission_with_owner(PublishedAdmissionOptions {
        name: "inventory-independent-reader".into(),
        real_identity: true,
        composition: gents_automation::lifecycle_hooks::composition(),
        ..Default::default()
    })
    .await
    .unwrap();
    let node = fixture.node;
    let mut tool = fixture.tool;
    grant_session_reader(
        &fixture.client,
        &fixture.node_did,
        tool.session_id(),
        &fixture.node_did,
    )
    .await;
    tool.complete("source terminal").await.unwrap();
    let key_path = fixture.path.join("independent-reader.key");
    let reader = tokio::task::spawn_blocking(move || {
        gents_store::identity::KeyIdentity::load_or_create(key_path, None)
    })
    .await
    .unwrap()
    .unwrap();
    let reader_did: identity::Did = reader.did().parse().unwrap();
    // A shared reader holds a document relation and the node's read permission;
    // native ACP observes both, with no Node fallback.
    for permission in [
        gents_store::config_client::NodePermission::CollectionGet,
        gents_store::config_client::NodePermission::DocumentRead,
    ] {
        ConfigAccess::local_as(node.clone(), fixture.node_did.parse().unwrap())
            .grant_node_permission(&reader_did, permission)
            .await
            .unwrap();
    }
    grant_session_reader(
        &fixture.client,
        &fixture.node_did,
        tool.session_id(),
        reader.did(),
    )
    .await;
    let session_id = tool.session_id().to_owned();
    let session =
        ConfigAccess::transact_local_readonly(&node, None, "test.inventory.shared_root", |txn| {
            let (did, session_id, reader_did) = (&fixture.node_did, &session_id, &reader_did);
            Box::pin(async move {
                let session =
                    gents_store::config_client::agent_session::load_agent_session_owner_in_txn(
                        txn, did, session_id,
                    )
                    .await?
                    .unwrap();
                let observed = txn
                    .document_owners_as(
                        reader_did,
                        "AgentSession",
                        std::slice::from_ref(&session.doc_id),
                    )
                    .await?;
                assert!(observed[0].visible);
                // The requester owns its session; a shared reader observes
                // that canonical owner and holds no ownership itself.
                assert_eq!(
                    observed[0].owner.as_ref().map(|owner| owner.as_str()),
                    session.session.requester_did.as_deref()
                );
                assert_ne!(observed[0].owner.as_ref(), Some(reader_did));
                Ok::<_, anyhow::Error>(session)
            })
        })
        .await
        .unwrap();
    let mut admission = FileInventoryAdmission {
        session_doc_id: session.doc_id,
        request: FileInventoryRequest {
            request_key: "shared-reader-inventory".into(),
            requester_did: reader.did().into(),
            node_did: fixture.node_did.clone(),
            session_id,
        },
    };
    observe(
        &mut observed,
        "shared_missing_capture_is_not_empty_complete",
        FileInventorySnapshot::load(&node, &admission).await,
    );
    retain_fork_fixture_capture(&node, &tool, "src/1.rs").await;
    let source = ConfigAccess::transact_local_readonly(
        &node,
        None,
        "test.inventory.shared_capture",
        |txn| {
            let tool = &tool;
            Box::pin(async move {
                let rows = txn
                    .cursor_rows(
                        "ToolFileInventory",
                        "_docID observation_doc_id",
                        &format!(
                            r#"tool_call_doc_id: {{_eq: "{}"}}"#,
                            escape_graphql_string(tool.doc_id().unwrap())
                        ),
                    )
                    .await?;
                assert_eq!(rows.len(), 1);
                Ok::<_, anyhow::Error>(rows[0].clone())
            })
        },
    )
    .await
    .unwrap();
    let projection = source["_docID"].as_str().unwrap();
    let image = source["observation_doc_id"].as_str().unwrap().to_owned();
    // The owning Agent toggles the reader on its projection. Its baseline
    // grant set adds relationships; revoking one needs the node's relation
    // delete permission, which the node admin grants for this toggle.
    let owning_agent: identity::Did = tool.access().unwrap().actor_did().unwrap().parse().unwrap();
    ConfigAccess::local_as(node.clone(), fixture.node_did.parse().unwrap())
        .grant_node_permission(
            &owning_agent,
            gents_store::config_client::NodePermission::DacRelationDelete,
        )
        .await
        .unwrap();
    for step in 0..4 {
        let permitted = step % 2 == 1;
        if step > 0 {
            gents_store::test_support::relationships::actor_in_txn(
                &tool.access().unwrap(),
                "ToolFileInventory",
                projection,
                "reader",
                &reader_did,
                !permitted,
            )
            .await
            .unwrap();
        }
        let name = if permitted {
            "shared_native_root_read"
        } else {
            "shared_unreadable_projection_owner_is_not_trusted"
        };
        let snapshot = observe(
            &mut observed,
            name,
            FileInventorySnapshot::load(&node, &admission).await,
        );
        if let Some(snapshot) = snapshot {
            assert_eq!(snapshot.binding.admission, admission);
            for entry in snapshot.entries {
                assert_eq!(entry.scope.requester_did, tool.requester_did().unwrap());
                assert_ne!(entry.scope.requester_did, reader.did());
                assert_eq!(entry.tool_call_doc_id, tool.doc_id().unwrap());
                assert_eq!(entry.request_doc_id, tool.request_doc_id().unwrap());
                assert_eq!(entry.observation_doc_id, image);
            }
        }
        ConfigAccess::transact_local_readonly(
            &node,
            None,
            "test.inventory.no_shared_image_read",
            |txn| {
                let (reader, image) = (&reader_did, &image);
                Box::pin(async move {
                    let observed = txn
                        .document_owners_as(reader, "ToolFileChange", std::slice::from_ref(image))
                        .await?;
                    assert!(!observed[0].visible);
                    assert!(observed[0].owner.is_none());
                    Ok::<_, anyhow::Error>(())
                })
            },
        )
        .await
        .unwrap();
    }
    let real_session = std::mem::replace(
        &mut admission.session_doc_id,
        "another-physical-root".into(),
    );
    observe(
        &mut observed,
        "shared_root_physical_identity_changed",
        FileInventorySnapshot::load(&node, &admission).await,
    );
    admission.session_doc_id = real_session;
    reserve_inventory_session(
        &fixture.client,
        &fixture.node_did,
        tool.actor().as_str(),
        "empty-shared-inventory",
        "2026-10-28T00:00:00Z",
    )
    .await;
    grant_session_reader(
        &fixture.client,
        &fixture.node_did,
        "empty-shared-inventory",
        reader.did(),
    )
    .await;
    admission.request.session_id = "empty-shared-inventory".into();
    admission.session_doc_id = ConfigAccess::transact_local_readonly(
        &node,
        None,
        "test.inventory.shared_empty_root",
        |txn| {
            let request = &admission.request;
            Box::pin(async move {
                Ok::<_, anyhow::Error>(
                    gents_store::config_client::agent_session::load_agent_session_owner_in_txn(
                        txn,
                        &request.node_did,
                        &request.session_id,
                    )
                    .await?
                    .unwrap()
                    .doc_id,
                )
            })
        },
    )
    .await
    .unwrap();
    observe(
        &mut observed,
        "shared_authorized_empty_root",
        FileInventorySnapshot::load(&node, &admission).await,
    );
    for case in gents_lean_vocab::families::file_inventory_contracts_shared_reader_snapshot::cases::<
        gents_protocol::file_inventory::FileInventoryRefusalReason,
    >() {
        let outputs = observed
            .remove(case.input.name.as_str())
            .unwrap_or_else(|| panic!("the walk never reached {}", case.input.name));
        let first = serde_json::to_value(&outputs[0]).unwrap();
        for output in &outputs[1..] {
            assert_eq!(
                serde_json::to_value(output).unwrap(),
                first,
                "{}",
                case.input.name
            );
        }
        case.check(outputs.into_iter().next().unwrap());
    }
    assert!(observed.is_empty(), "{:?}", observed.keys());
    node.shutdown().await.expect("node shutdown");
    tokio::fs::remove_dir_all(fixture.path).await.unwrap();
}
