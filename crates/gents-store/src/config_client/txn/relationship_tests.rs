use crate::node_scope::ContextCalls as _;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{Arc, Mutex};

use axum::{
    extract::State,
    http::{HeaderMap, Method},
    routing::post,
    Json, Router,
};
use serde_json::{json, Value};

use super::{ConfigAccess, ConfigApplyTxn, GraphqlEndpoint, TxnBackend};

#[nuclei::test]
async fn modeled_native_entity_sets_preserve_selection_sources() -> anyhow::Result<()> {
    use crate::identity::NodeIdentity;
    let directory = tempfile::tempdir()?;
    let root = crate::identity::KeyIdentity::load_or_create(directory.path().join("node"), None)?;
    let binding = crate::identity::provision_agent_identity(&root)?;
    let profile_owner = crate::identity::resolve_agent_identity(&root, &binding)?;
    let agent = crate::identity::KeyIdentity::load_or_create(directory.path().join("agent"), None)?;
    let sibling =
        crate::identity::KeyIdentity::load_or_create(directory.path().join("sibling"), None)?;
    let runtime_path = directory.path().join("runtime");
    let runtime = nuclei::task::spawn_blocking(move || {
        crate::identity::KeyIdentity::load_or_create(runtime_path, None)
    })
    .await?;
    let node = Arc::new(
        defra_node::Node::builder()
            .with_node_identity_did(root.did())
            .with_node_acp_owner(root.did().to_owned())
            .build()
            .await?,
    );
    let context = defra_core::RequestContext::default().with_identity(Some(root.did().to_owned()));
    let policy = node
        .add_dac_policy_with_counter_as(
            &context,
            gents_protocol::schemas::AGENT_OWNERSHIP_POLICY,
            0,
        )
        .await?;
    for did in [
        profile_owner.did(),
        agent.did(),
        sibling.did(),
        runtime.did(),
    ] {
        for permission in [
            acp::nac::NodePermission::DocumentRead,
            acp::nac::NodePermission::DocumentUpdate,
            acp::nac::NodePermission::CollectionGet,
        ] {
            node.add_nac_actor_relationship_as(&context, permission.as_str(), did)
                .await?;
        }
    }
    for permission in [
        acp::nac::NodePermission::DocumentUpdate,
        acp::nac::NodePermission::DacRelationAdd,
        acp::nac::NodePermission::DacRelationDelete,
    ] {
        node.add_nac_actor_relationship_as(&context, permission.as_str(), profile_owner.did())
            .await?;
    }
    node.add_collection(&gents_protocol::schemas::HomePolicyIds::node_store().render(&format!("type SetAgent @policy(id: \"{policy}\", resource: \"agents\") {{ label: String }}\ntype SetProfile @policy(id: \"{policy}\", resource: \"configuration\") {{ label: String }}\ntype SetBackendMetadata @policy(id: \"{policy}\", resource: \"configuration\") {{ label: String }}\ntype SetBackendObservation @policy(id: \"{policy}\", resource: \"configuration\") {{ label: String }}\ntype SetSampling @policy(id: \"{policy}\", resource: \"configuration\") {{ label: String }}\ntype SetExecution @policy(id: \"{policy}\", resource: \"configuration\") {{ label: String }}\ntype SetRetry @policy(id: \"{policy}\", resource: \"configuration\") {{ label: String }}"))).await?;
    let owner = ConfigAccess::local_as(node.clone(), identity::Did::new(root.did())?);
    let profile_access = ConfigAccess::local_managed_agent(
        node.clone(),
        identity::Did::new(profile_owner.did())?,
        profile_owner.as_ref(),
    )?;
    let create =
        |name: &str| format!("mutation {{ create_{name}(input: {{label: \"test\"}}) {{_docID}} }}");
    let agent_doc = crate::graphql::created_doc_id(
        &owner
            .write("test.userset.agent", &create("SetAgent"))
            .await?,
        "SetAgent",
    )?;
    let profile_doc = crate::graphql::created_doc_id(
        &profile_access
            .write("test.userset.profile", &create("SetProfile"))
            .await?,
        "SetProfile",
    )?;
    let sampling_doc = crate::graphql::created_doc_id(
        &owner
            .write("test.userset.sampling", &create("SetSampling"))
            .await?,
        "SetSampling",
    )?;
    let backend_doc = crate::graphql::created_doc_id(
        &owner
            .write("test.userset.backend", &create("SetBackendMetadata"))
            .await?,
        "SetBackendMetadata",
    )?;
    let execution_doc = crate::graphql::created_doc_id(
        &owner
            .write("test.userset.execution", &create("SetExecution"))
            .await?,
        "SetExecution",
    )?;
    let retry_doc = crate::graphql::created_doc_id(
        &owner
            .write("test.userset.retry", &create("SetRetry"))
            .await?,
        "SetRetry",
    )?;
    owner
        .add_actor_relationship(
            "SetAgent",
            &agent_doc,
            "executor",
            &identity::Did::new(agent.did())?,
        )
        .await?;
    owner
        .transact_write("test.userset.retry_links", |txn| {
            let (execution_doc, retry_doc, profile_doc) =
                (&execution_doc, &retry_doc, &profile_doc);
            Box::pin(async move {
                txn.add_entity_set_relationship(
                    "SetExecution",
                    execution_doc,
                    "selected_by",
                    "configuration",
                    profile_doc,
                    "selected_by",
                )
                .await?;
                txn.add_entity_set_relationship(
                    "SetRetry",
                    retry_doc,
                    "selected_by",
                    "configuration",
                    execution_doc,
                    "selected_by",
                )
                .await
            })
        })
        .await?;
    profile_access
        .transact_write("test.userset.profile_link", |txn| {
            let (profile_doc, agent_doc) = (&profile_doc, &agent_doc);
            Box::pin(async move {
                txn.add_entity_set_relationship(
                    "SetProfile",
                    profile_doc,
                    "selected_by",
                    "agents",
                    agent_doc,
                    "executor",
                )
                .await
            })
        })
        .await?;
    owner
        .transact_write("test.userset.sampling_link", |txn| {
            let (sampling_doc, profile_doc) = (&sampling_doc, &profile_doc);
            Box::pin(async move {
                txn.add_entity_set_relationship(
                    "SetSampling",
                    sampling_doc,
                    "selected_by",
                    "configuration",
                    profile_doc,
                    "selected_by",
                )
                .await
            })
        })
        .await?;
    let agent_did = identity::Did::new(agent.did())?;
    owner
        .transact_write("test.userset.backend_link", |txn| {
            let (backend_doc, profile_doc) = (&backend_doc, &profile_doc);
            Box::pin(async move {
                txn.add_entity_set_relationship(
                    "SetBackendMetadata",
                    backend_doc,
                    "selected_by",
                    "configuration",
                    profile_doc,
                    "selected_by",
                )
                .await
            })
        })
        .await?;
    let observation_doc = crate::graphql::created_doc_id(
        &owner
            .write(
                "test.userset.backend_observation",
                &create("SetBackendObservation"),
            )
            .await?,
        "SetBackendObservation",
    )?;
    owner
        .add_actor_relationship(
            "SetBackendObservation",
            &observation_doc,
            "writer",
            &identity::Did::new(runtime.did())?,
        )
        .await?;
    owner
        .transact_write("test.userset.observation_link", |txn| {
            let (observation_doc, backend_doc) = (&observation_doc, &backend_doc);
            Box::pin(async move {
                txn.add_entity_set_relationship(
                    "SetBackendObservation",
                    observation_doc,
                    "selected_by",
                    "configuration",
                    backend_doc,
                    "selected_by",
                )
                .await
            })
        })
        .await?;
    for case in gents_lean_vocab::families::household_backend_observation_authority::cases() {
        let item = &case.input;
        let actor = match item.actor.as_str() {
            "runtime" => runtime.did(),
            "backend-owner" => root.did(),
            "agent" => agent.did(),
            "sibling" => sibling.did(),
            other => anyhow::bail!("unknown modeled actor {other}"),
        };
        let (collection, doc) = match item.object.as_str() {
            "backend-metadata" => ("SetBackendMetadata", &backend_doc),
            "backend-observation" => ("SetBackendObservation", &observation_doc),
            other => anyhow::bail!("unknown modeled object {other}"),
        };
        let permission = item.permission.as_str();
        let observed = owner
            .transact_readonly("test.observation.authority", |txn| {
                Box::pin(async move {
                    txn.observe_document_access(
                        &identity::Did::new(actor)?,
                        collection,
                        std::slice::from_ref(doc),
                        defra_node::DocumentAccessMode::Named {
                            permission: permission.into(),
                            node_permission: if permission == "read" {
                                acp::nac::NodePermission::DocumentRead
                            } else {
                                acp::nac::NodePermission::DocumentUpdate
                            },
                        },
                    )
                    .await
                    .map_err(anyhow::Error::from)
                })
            })
            .await?;
        case.check(matches!(
            observed.as_slice(),
            [defra_node::DocumentAccessDecision::Visible]
        ));
    }
    for case in gents_lean_vocab::families::household_backend_metadata_selection::cases() {
        let item = &case.input;
        let direct = item.direct;
        let revoked = item.revoked;
        if direct {
            owner
                .add_actor_relationship("SetBackendMetadata", &backend_doc, "reader", &agent_did)
                .await?;
        }
        if revoked {
            owner
                .transact_write("test.userset.backend_revoke", |txn| {
                    let (backend_doc, profile_doc) = (&backend_doc, &profile_doc);
                    Box::pin(async move {
                        txn.delete_entity_set_relationship(
                            "SetBackendMetadata",
                            backend_doc,
                            "selected_by",
                            "configuration",
                            profile_doc,
                            "selected_by",
                        )
                        .await
                    })
                })
                .await?;
        }
        let actor = match item.actor.as_str() {
            "agent" => agent.did(),
            "sibling" => sibling.did(),
            other => anyhow::bail!("unknown modeled actor {other}"),
        };
        let response = ConfigAccess::local_as(node.clone(), identity::Did::new(actor)?)
            .execute("{ SetBackendMetadata { _docID } }")
            .await?;
        let visible = response["data"]["SetBackendMetadata"]
            .as_array()
            .is_some_and(|rows| {
                rows.iter()
                    .any(|row| row["_docID"].as_str() == Some(backend_doc.as_str()))
            });
        let update = owner
            .transact_readonly("test.userset.backend_update", |txn| {
                let backend_doc = &backend_doc;
                Box::pin(async move {
                    txn.actor_holds_document_permission(
                        &identity::Did::new(actor)?,
                        "SetBackendMetadata",
                        std::slice::from_ref(backend_doc),
                        defra_node::DocumentAccessMode::Named {
                            permission: "update".into(),
                            node_permission: acp::nac::NodePermission::DocumentUpdate,
                        },
                    )
                    .await
                    .map_err(anyhow::Error::from)
                })
            })
            .await?;
        if revoked {
            owner
                .transact_write("test.userset.backend_restore", |txn| {
                    let (backend_doc, profile_doc) = (&backend_doc, &profile_doc);
                    Box::pin(async move {
                        txn.add_entity_set_relationship(
                            "SetBackendMetadata",
                            backend_doc,
                            "selected_by",
                            "configuration",
                            profile_doc,
                            "selected_by",
                        )
                        .await
                    })
                })
                .await?;
        }
        if direct {
            owner
                .delete_actor_relationship("SetBackendMetadata", &backend_doc, "reader", &agent_did)
                .await?;
        }
        case.check(
            gents_lean_vocab::families::household_backend_metadata_selection::BackendMetadataAccess {
                read: visible,
                update,
            },
        );
    }
    let aborted: anyhow::Result<()> = owner
        .transact_write("test.userset.abort", |txn| {
            let (sampling_doc, profile_doc) = (&sampling_doc, &profile_doc);
            Box::pin(async move {
                txn.delete_entity_set_relationship(
                    "SetSampling",
                    sampling_doc,
                    "selected_by",
                    "configuration",
                    profile_doc,
                    "selected_by",
                )
                .await?;
                anyhow::bail!("abort after staged removal")
            })
        })
        .await;
    assert!(aborted.is_err());
    let after_abort = ConfigAccess::local_as(node.clone(), agent_did.clone())
        .execute("{ SetSampling { _docID } }")
        .await?;
    assert!(after_abort["data"]["SetSampling"]
        .as_array()
        .is_some_and(|rows| rows.iter().any(|row| row["_docID"] == sampling_doc)));
    for case in gents_lean_vocab::families::household_userset_native_visibility::cases() {
        let item = &case.input;
        let direct = item.direct;
        let revoked = item.revoked.as_str();
        if direct {
            owner
                .add_actor_relationship("SetSampling", &sampling_doc, "reader", &agent_did)
                .await?;
        }
        match revoked {
            "profile" => {
                profile_access
                    .transact_write("test.userset.remove_profile", |txn| {
                        let (profile_doc, agent_doc) = (&profile_doc, &agent_doc);
                        Box::pin(async move {
                            txn.delete_entity_set_relationship(
                                "SetProfile",
                                profile_doc,
                                "selected_by",
                                "agents",
                                agent_doc,
                                "executor",
                            )
                            .await
                        })
                    })
                    .await?
            }
            "sampling" => {
                owner
                    .transact_write("test.userset.remove_sampling", |txn| {
                        let (sampling_doc, profile_doc) = (&sampling_doc, &profile_doc);
                        Box::pin(async move {
                            txn.delete_entity_set_relationship(
                                "SetSampling",
                                sampling_doc,
                                "selected_by",
                                "configuration",
                                profile_doc,
                                "selected_by",
                            )
                            .await
                        })
                    })
                    .await?
            }
            "executor" => {
                owner
                    .delete_actor_relationship("SetAgent", &agent_doc, "executor", &agent_did)
                    .await?;
            }
            "execution" => {
                owner
                    .transact_write("test.userset.remove_execution", |txn| {
                        let (execution_doc, profile_doc) = (&execution_doc, &profile_doc);
                        Box::pin(async move {
                            txn.delete_entity_set_relationship(
                                "SetExecution",
                                execution_doc,
                                "selected_by",
                                "configuration",
                                profile_doc,
                                "selected_by",
                            )
                            .await
                        })
                    })
                    .await?
            }
            _ => {}
        }
        let actor = match item.actor.as_str() {
            "agent" => agent.did(),
            "sibling" => sibling.did(),
            "profile-owner" => profile_owner.did(),
            other => anyhow::bail!("unknown modeled actor {other}"),
        };
        let (name, doc) = if item.document == "retry" {
            ("SetRetry", &retry_doc)
        } else {
            ("SetSampling", &sampling_doc)
        };
        let response = ConfigAccess::local_as(node.clone(), identity::Did::new(actor)?)
            .execute(&format!("{{ {name} {{ _docID }} }}"))
            .await?;
        let visible = response["data"][name].as_array().is_some_and(|rows| {
            rows.iter()
                .any(|row| row["_docID"].as_str() == Some(doc.as_str()))
        });
        match revoked {
            "profile" => {
                profile_access
                    .transact_write("test.userset.restore_profile", |txn| {
                        let (profile_doc, agent_doc) = (&profile_doc, &agent_doc);
                        Box::pin(async move {
                            txn.add_entity_set_relationship(
                                "SetProfile",
                                profile_doc,
                                "selected_by",
                                "agents",
                                agent_doc,
                                "executor",
                            )
                            .await
                        })
                    })
                    .await?
            }
            "sampling" => {
                owner
                    .transact_write("test.userset.restore_sampling", |txn| {
                        let (sampling_doc, profile_doc) = (&sampling_doc, &profile_doc);
                        Box::pin(async move {
                            txn.add_entity_set_relationship(
                                "SetSampling",
                                sampling_doc,
                                "selected_by",
                                "configuration",
                                profile_doc,
                                "selected_by",
                            )
                            .await
                        })
                    })
                    .await?
            }
            "executor" => {
                owner
                    .add_actor_relationship("SetAgent", &agent_doc, "executor", &agent_did)
                    .await?;
            }
            "execution" => {
                owner
                    .transact_write("test.userset.restore_execution", |txn| {
                        let (execution_doc, profile_doc) = (&execution_doc, &profile_doc);
                        Box::pin(async move {
                            txn.add_entity_set_relationship(
                                "SetExecution",
                                execution_doc,
                                "selected_by",
                                "configuration",
                                profile_doc,
                                "selected_by",
                            )
                            .await
                        })
                    })
                    .await?
            }
            _ => {}
        }
        if direct {
            owner
                .delete_actor_relationship("SetSampling", &sampling_doc, "reader", &agent_did)
                .await?;
        }
        case.check(visible);
    }
    let delegate = identity::Did::new(profile_owner.did())?;
    owner
        .add_actor_relationship("SetSampling", &sampling_doc, "reader", &delegate)
        .await?;
    for case in gents_lean_vocab::families::household_selection_manager::cases() {
        let item = &case.input;
        if item.grant {
            owner
                .add_actor_relationship(
                    "SetSampling",
                    &sampling_doc,
                    "selection_manager",
                    &delegate,
                )
                .await?;
        }
        if item.revoke {
            owner
                .delete_actor_relationship(
                    "SetSampling",
                    &sampling_doc,
                    "selection_manager",
                    &delegate,
                )
                .await?;
        }
        let result = profile_access
            .transact_write("test.userset.delegate", |txn| {
                let (sampling_doc, profile_doc) = (&sampling_doc, &profile_doc);
                Box::pin(async move {
                    txn.add_entity_set_relationship(
                        "SetSampling",
                        sampling_doc,
                        "selected_by",
                        "configuration",
                        profile_doc,
                        "selected_by",
                    )
                    .await
                })
            })
            .await;
        let reader = profile_access
            .transact_write("test.userset.delegate_reader", |txn| {
                let (sampling_doc, delegate) = (&sampling_doc, &delegate);
                Box::pin(async move {
                    txn.add_actor_relationship("SetSampling", sampling_doc, "reader", delegate)
                        .await
                })
            })
            .await;
        let changed = match profile_access.write("test.userset.delegate_update", &format!(
            "mutation {{ update_SetSampling(docID: \"{}\", input: {{label:\"changed\"}}) {{_docID}} }}",
            crate::graphql::escape_graphql_string(&sampling_doc))).await {
            Ok(update) => update["data"]["update_SetSampling"]
                .as_array()
                .is_some_and(|rows| !rows.is_empty()),
            Err(error) if error.is_graphql_rejection() => false,
            Err(error) => return Err(error.into()),
        };
        case.check(
            gents_lean_vocab::families::household_selection_manager::SelectionManagerAccess {
                selection: result.is_ok(),
                reader: reader.is_ok(),
                update: changed,
            },
        );
    }
    node.shutdown().await?;
    Ok(())
}

#[nuclei::test]
async fn http_relationships_and_ownership_use_the_transaction_actor() {
    type Requests = Arc<Mutex<Vec<(Method, HeaderMap, Value)>>>;
    async fn relationship(
        State(requests): State<Requests>,
        method: Method,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> Json<Value> {
        requests.lock().unwrap().push((method, headers, body));
        Json(json!({}))
    }
    async fn ownership(
        State(requests): State<Requests>,
        method: Method,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> Json<Value> {
        let malformed = body["doc_ids"] == json!(["malformed"]);
        requests.lock().unwrap().push((method, headers, body));
        if malformed {
            return Json(json!({"documents": [
                {"doc_id": "malformed", "visible": false, "is_owner": true}
            ]}));
        }
        Json(json!({"documents": [
            {"doc_id": "owned", "visible": true, "is_owner": true, "owner_registered": true},
            {"doc_id": "other", "visible": true, "is_owner": false, "owner_registered": true},
            {"doc_id": "hidden", "visible": false, "is_owner": false, "owner_registered": false}
        ]}))
    }
    async fn collections(
        State(requests): State<Requests>,
        method: Method,
        headers: HeaderMap,
    ) -> Json<Value> {
        requests
            .lock()
            .unwrap()
            .push((method, headers, Value::Null));
        Json(json!([{"Name":"Parcel", "IsActive":true}]))
    }
    let (listener, address) = crate::http_server::bind_loopback().await.unwrap();
    let url = format!("http://{address}/api/v0/graphql");
    let requests: Requests = Arc::default();
    let app = Router::new()
        .route(
            "/api/v0/acp/document/relationship",
            post(relationship).delete(relationship),
        )
        .route("/api/v0/acp/document/is-owner", post(ownership))
        .route("/api/v0/collections", axum::routing::get(collections))
        .with_state(requests.clone());
    let server = crate::test_support::spawn_test_router_on(listener, app);
    let actor = identity::Did::new("did:key:actor").unwrap();
    let other = identity::Did::new("did:key:other").unwrap();
    let endpoint =
        GraphqlEndpoint::with_authenticated_delegation(url, "Bearer signed-token", actor.clone())
            .unwrap();
    let txn = ConfigApplyTxn {
        backend: TxnBackend::Http {
            endpoint: &endpoint,
            id: "42".into(),
            client: net::http::Client::new(crate::test_support::test_edge()),
        },
        rollback_on_drop: None,
        affected_documents: AtomicU64::new(0),
        operation: None,
        contends_with_request_siblings: AtomicBool::new(false),
        client_signed_write_dispatched: AtomicBool::new(false),
        changed_relationships: AtomicBool::new(false),
        relationship_fence_epoch: 0,
        relationship_grant_seq: 0,
        relationship_grants: Mutex::new(Vec::new()),
        revoked_relationships: Mutex::new(Vec::new()),
        owed_deliveries: Mutex::new(Vec::new()),
        rerun_notes: Vec::new(),
        prior_commit_unconfirmed: false,
        owner_staged_revocations: Mutex::new(super::OwnerStagedRevocations::Send),
        agent_proof: None,
        client_authorization: None,
        planned_replay_authorized: std::sync::atomic::AtomicBool::new(false),
        publication_observer: None,
        pack_approval: None,
        loopback_node: None,
        presented_delegation: None,
        stored_creates: Default::default(),
    };
    txn.add_resource_relationship("Agent", "owned", "parent", "nodes", "node")
        .await
        .unwrap();
    txn.add_actor_relationship("Agent", "owned", "reader", &other)
        .await
        .unwrap();
    txn.delete_actor_relationship("Agent", "owned", "reader", &other)
        .await
        .unwrap();
    txn.add_entity_set_relationship(
        "Agent",
        "owned",
        "selected_by",
        "agents",
        "agent:1",
        "executor",
    )
    .await
    .unwrap();
    txn.delete_entity_set_relationship(
        "Agent",
        "owned",
        "selected_by",
        "agents",
        "agent:1",
        "executor",
    )
    .await
    .unwrap();
    txn.delete_resource_relationship("Agent", "owned", "parent", "nodes", "node")
        .await
        .unwrap();
    let ids = vec!["owned".into(), "other".into(), "hidden".into()];
    let owners = txn.document_owners("Agent", &ids).await.unwrap();
    assert_eq!(owners[0].owner.as_ref(), Some(&actor));
    assert!(owners[0].visible);
    assert!(owners[1].visible && owners[1].owner.is_none());
    assert!(!owners[2].visible && owners[2].owner.is_none());
    let registrations = txn
        .document_owner_registration("Agent", &ids)
        .await
        .unwrap();
    assert!(registrations[0].registered);
    assert!(registrations[1].visible && registrations[1].registered);
    assert!(!registrations[2].visible && !registrations[2].registered);
    assert!(txn.document_owners_as(&other, "Agent", &ids).await.is_err());
    assert!(matches!(
        txn.document_owners("Agent", &["malformed".into()]).await,
        Err(super::ConfigClientError::InvalidOwnerObservation)
    ));
    assert_eq!(
        txn.collection_version("Parcel").await.unwrap().unwrap()["Name"],
        "Parcel"
    );
    let entries = requests.lock().unwrap();
    assert_eq!(entries.len(), 10);
    assert_eq!(entries[0].2["target_actor"], "nodes:\"node\"");
    assert_eq!(entries[1].2["target_actor"], other.as_str());
    assert_eq!(entries[2].0, Method::DELETE);
    assert_eq!(entries[3].0, Method::POST);
    assert_eq!(entries[3].2["target_actor"], "agents:\"agent:1\"#executor");
    assert_eq!(entries[4].0, Method::DELETE);
    assert_eq!(entries[4].2["target_actor"], "agents:\"agent:1\"#executor");
    assert_eq!(entries[5].0, Method::DELETE);
    assert_eq!(entries[5].2["target_actor"], "nodes:\"node\"");
    assert_eq!(entries[6].2, json!({"collection":"Agent", "doc_ids": ids}));
    for (_, headers, _) in entries.iter() {
        assert_eq!(headers["authorization"], "Bearer signed-token");
        assert_eq!(headers["x-defradb-tx"], "42");
    }
    server.abort();
}

#[nuclei::test]
async fn embedded_relationship_grants_and_revocations_follow_transaction_finality() {
    const READER: &str = "did:key:z6MkfXG2FkNy3u7Eg3jm8e2YQpGz7Z1JqWgHDAP1hLk9r2bR";
    let node = Arc::new(crate::test_support::node_builder().build().await.unwrap());
    let owner_did = node
        .node_identity_did()
        .expect("fixture node has an identity")
        .to_owned();
    let policy = node.add_dac_policy_as(
        &defra_core::RequestContext::default().with_identity(Some(owner_did.clone())),
        "name: TxnRelationships\nresources:\n  - name: rows\n    relations:\n      - name: reader\n    permissions:\n      - name: read\n        expr: reader\n      - name: update\n      - name: delete\n",
    ).await.unwrap();
    node.add_collection(
        &gents_protocol::schemas::HomePolicyIds::node_store().render(&format!(
        "type TxnRelationshipRow @policy(id: \"{policy}\", resource: \"rows\") {{ value: String }}"
    )),
    )
    .await
    .unwrap();
    let owner = identity::Did::new(owner_did.as_str()).unwrap();
    let reader = identity::Did::new(READER).unwrap();
    let created = ConfigAccess::local_as(node.clone(), owner.clone())
        .write(
            "test.txn_relationship_create",
            "mutation { add_TxnRelationshipRow(input: {value: \"secret\"}) { _docID } }",
        )
        .await
        .unwrap();
    let doc = created["data"]["add_TxnRelationshipRow"][0]["_docID"]
        .as_str()
        .unwrap();
    let reader_access = ConfigAccess::local_as(node.clone(), reader.clone());
    for commit in [false, true] {
        let txn = ConfigApplyTxn::begin_local(&node, Some(owner.clone()))
            .await
            .unwrap();
        txn.add_actor_relationship("TxnRelationshipRow", doc, "reader", &reader)
            .await
            .unwrap();
        let visible = reader_access
            .execute("{ TxnRelationshipRow { _docID } }")
            .await
            .unwrap();
        assert!(visible["data"]["TxnRelationshipRow"]
            .as_array()
            .unwrap()
            .is_empty());
        if commit {
            txn.commit().await.unwrap();
        } else {
            txn.discard().await.unwrap();
        }
    }
    let visible = reader_access
        .execute("{ TxnRelationshipRow { _docID } }")
        .await
        .unwrap();
    assert_eq!(
        visible["data"]["TxnRelationshipRow"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let txn = ConfigApplyTxn::begin_local(&node, Some(owner))
        .await
        .unwrap();
    txn.delete_actor_relationship("TxnRelationshipRow", doc, "reader", &reader)
        .await
        .unwrap();
    txn.commit().await.unwrap();
    let visible = reader_access
        .execute("{ TxnRelationshipRow { _docID } }")
        .await
        .unwrap();
    assert!(visible["data"]["TxnRelationshipRow"]
        .as_array()
        .unwrap()
        .is_empty());
    node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn modeled_node_owners_and_administrators_manage_only_their_selected_relations(
) -> anyhow::Result<()> {
    use crate::identity::NodeIdentity;
    let directory = tempfile::tempdir()?;
    let user = crate::identity::KeyIdentity::load_or_create(directory.path().join("user"), None)?;
    let admin = crate::identity::KeyIdentity::load_or_create(directory.path().join("admin"), None)?;
    let other = crate::identity::KeyIdentity::load_or_create(directory.path().join("other"), None)?;
    let runtime =
        crate::identity::KeyIdentity::load_or_create(directory.path().join("runtime"), None)?;
    let creator_binding = crate::identity::provision_agent_identity(&runtime)?;
    let selected_binding = crate::identity::provision_agent_identity(&runtime)?;
    let creator = crate::identity::resolve_agent_identity(&runtime, &creator_binding)?;
    let selected = crate::identity::resolve_agent_identity(&runtime, &selected_binding)?;
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let endpoint = format!("http://{}/api/v0/graphql", listener.local_addr()?);
    let runtime = Arc::new(runtime);
    let grants = crate::config_client::OwnerStagedRoute::new();
    let fence_route = grants.clone();
    let node = Arc::new(
        defra_node::Node::builder()
            .enable_signing()
            .with_node_identity_did(runtime.did())
            .with_node_acp_owner(user.did().to_owned())
            .with_http(
                defra_node::HttpConfig::with_listener(listener)?
                    .with_authenticated_routes(grants.router())
                    .with_router_transform(Arc::new(move |router| {
                        fence_route.wrap_relationship_fence(router)
                    })),
            )
            .build()
            .await?,
    );
    grants.serve(&node, runtime.clone());
    let owner_context =
        defra_core::RequestContext::default().with_identity(Some(user.did().to_owned()));
    let policy = node
        .add_dac_policy_with_counter_as(
            &owner_context,
            gents_protocol::schemas::AGENT_OWNERSHIP_POLICY,
            0,
        )
        .await?;
    for actor in [admin.did(), other.did(), creator.did(), selected.did()] {
        for permission in [
            acp::nac::NodePermission::CollectionGet,
            acp::nac::NodePermission::DocumentRead,
            acp::nac::NodePermission::DocumentUpdate,
            acp::nac::NodePermission::DacRelationAdd,
            acp::nac::NodePermission::DacRelationDelete,
        ] {
            node.add_nac_actor_relationship_as(&owner_context, permission.as_str(), actor)
                .await?;
        }
    }
    node.add_collection_as(
        &owner_context,
        &gents_protocol::schemas::HomePolicyIds::node_store().render(gents_protocol::schemas::NODE),
    )
    .await?;
    node.add_collection_as(&owner_context, &gents_protocol::schemas::HomePolicyIds::node_store().render(&format!(
        "type ManagerConfig @policy(id: \"{policy}\", resource: \"configuration\") {{ label: String }}\ntype ManagerRoot @policy(id: \"{policy}\", resource: \"workspace_roots\") {{ label: String }}\ntype ManagerAgent @policy(id: \"{policy}\", resource: \"agents\") {{ label: String }}"
    ))).await?;
    let client = |key: &dyn NodeIdentity| -> anyhow::Result<ConfigAccess> {
        Ok(ConfigAccess::Graphql(
            GraphqlEndpoint::as_principal(&endpoint, key.did())
                .with_client_signing_capability(key.client_signing_capability()?)?
                .with_client_signed_agent_creates(),
        ))
    };
    let owner = client(&user)?;
    let admin_access = client(&admin)?;
    let other_access = client(&other)?;
    let creator_access =
        ConfigAccess::local_managed_agent(node.clone(), creator.did().parse()?, creator.as_ref())?;
    let node_doc = owner
        .transact_write("test.manager.node", |txn| {
            Box::pin(async {
                let response = txn.execute_client_signed_create(
            "mutation($input: NodeMutationInputArg!) { create_Node(input: $input) { _docID } }",
            &json!({"input":{"node_did":runtime.did()}}), gents_protocol::schemas::NODE,
        ).await?;
                let doc = crate::graphql::created_doc_id(&response, "Node")?;
                txn.add_actor_relationship(
                    "Node",
                    &doc,
                    "administrator",
                    &identity::Did::new(admin.did())?,
                )
                .await?;
                Ok::<_, anyhow::Error>(doc)
            })
        })
        .await?;
    let other_node = owner
        .transact_write("test.manager.other_node", |txn| {
            Box::pin(async {
                let response = txn.execute_client_signed_create(
            "mutation($input: NodeMutationInputArg!) { create_Node(input: $input) { _docID } }",
            &json!({"input":{"node_did":other.did()}}), gents_protocol::schemas::NODE,
        ).await?;
                let doc = crate::graphql::created_doc_id(&response, "Node")?;
                txn.add_actor_relationship(
                    "Node",
                    &doc,
                    "administrator",
                    &identity::Did::new(other.did())?,
                )
                .await?;
                Ok::<_, anyhow::Error>(doc)
            })
        })
        .await?;
    assert_ne!(node_doc, other_node);
    let (config_doc, root_doc, selected_doc) = creator_access.transact_write("test.manager.children", |txn| {
        let node_doc = &node_doc;
        let selected = &selected;
        Box::pin(async move {
            let mut docs = Vec::new();
            for (collection, manager) in [("ManagerConfig", "selection_manager"), ("ManagerRoot", "reader_manager"), ("ManagerAgent", "administrator")] {
                let response = txn.execute(&format!("mutation {{ create_{collection}(input: {{label: \"one\"}}) {{_docID}} }}")).await?;
                let doc = crate::graphql::created_doc_id(&response, collection)?;
                txn.add_resource_relationship(collection, &doc, "parent", "nodes", node_doc).await?;
                if !manager.is_empty() {
                    crate::config_client::publish_node_managers_in_txn(txn, collection, &doc, manager, node_doc).await?;
                }
                docs.push(doc);
            }
            txn.add_actor_relationship("ManagerAgent", &docs[2], "executor", &identity::Did::new(selected.did())?).await?;
            Ok::<_, anyhow::Error>((docs.remove(0), docs.remove(0), docs.remove(0)))
        })
    }).await?;
    for case in gents_lean_vocab::families::household_node_manager::cases() {
        let actor = match case.input.actor.as_str() {
            "user" => &owner,
            "admin" => &admin_access,
            "other-admin" => &other_access,
            "creator-agent" => &creator_access,
            other => panic!("unknown modeled manager {other}"),
        };
        let admin_did = identity::Did::new(admin.did())?;
        if case.input.revoke_admin {
            owner
                .delete_actor_relationship("Node", &node_doc, "administrator", &admin_did)
                .await?;
        } else {
            owner
                .add_actor_relationship("Node", &node_doc, "administrator", &admin_did)
                .await?;
        }
        let collection = case.input.resource.as_str();
        let relation = case.input.relation.as_str();
        let (name, doc) = match collection {
            "configuration" => ("ManagerConfig", &config_doc),
            "workspace_roots" => ("ManagerRoot", &root_doc),
            "agents" => ("ManagerAgent", &selected_doc),
            other => panic!("unknown modeled resource {other}"),
        };
        let selected_did = identity::Did::new(selected.did())?;
        let result = actor
            .transact_write("test.manager.add", |txn| {
                let selected_doc = &selected_doc;
                let selected_did = &selected_did;
                Box::pin(async move {
                    if relation == "selected_by" {
                        txn.add_entity_set_relationship(
                            name,
                            doc,
                            relation,
                            "agents",
                            selected_doc,
                            "executor",
                        )
                        .await?;
                    } else {
                        txn.add_actor_relationship(name, doc, relation, selected_did)
                            .await?;
                    }
                    Ok::<_, anyhow::Error>(())
                })
            })
            .await;
        if result.is_ok() {
            actor
                .transact_write("test.manager.remove", |txn| {
                    let selected_doc = &selected_doc;
                    let selected_did = &selected_did;
                    Box::pin(async move {
                        if relation == "selected_by" {
                            txn.delete_entity_set_relationship(
                                name,
                                doc,
                                relation,
                                "agents",
                                selected_doc,
                                "executor",
                            )
                            .await?;
                        } else {
                            txn.delete_actor_relationship(name, doc, relation, selected_did)
                                .await?;
                        }
                        Ok::<_, anyhow::Error>(())
                    })
                })
                .await?;
        }
        case.check(result.is_ok());
    }
    let owners = creator_access
        .transact_readonly("test.manager.agent_owner", |txn| {
            let selected_doc = &selected_doc;
            Box::pin(async move {
                txn.document_owners("ManagerAgent", std::slice::from_ref(selected_doc))
                    .await
                    .map_err(anyhow::Error::from)
            })
        })
        .await?;
    assert_eq!(
        owners[0].owner.as_ref().map(|did| did.as_str()),
        Some(creator.did())
    );
    assert_ne!(creator.did(), user.did());
    let reader = identity::Did::new(other.did())?;
    owner
        .add_actor_relationship("ManagerAgent", &selected_doc, "session_writer", &reader)
        .await?;
    for case in gents_lean_vocab::families::household_agent_manager_invoke_native::cases() {
        let phase = case.input.phase.as_str();
        if phase == "after" {
            owner
                .delete_actor_relationship("ManagerAgent", &selected_doc, "session_writer", &reader)
                .await?;
        }
        let observed = creator_access
            .transact_readonly("test.manager.invoke", |txn| {
                let (selected_doc, reader) = (&selected_doc, &reader);
                Box::pin(async move {
                    txn.observe_document_access(
                        reader,
                        "ManagerAgent",
                        std::slice::from_ref(selected_doc),
                        defra_node::DocumentAccessMode::Named {
                            permission: "invoke".into(),
                            node_permission: acp::nac::NodePermission::DocumentUpdate,
                        },
                    )
                    .await
                    .map_err(anyhow::Error::from)
                })
            })
            .await?;
        case.check(matches!(
            observed.as_slice(),
            [defra_node::DocumentAccessDecision::Visible]
        ));
    }
    let admin_did = identity::Did::new(admin.did())?;
    owner
        .add_actor_relationship("Node", &node_doc, "administrator", &admin_did)
        .await?;
    creator_access
        .transact_write("test.manager.revoke_source", |txn| {
            let (config_doc, node_doc) = (&config_doc, &node_doc);
            Box::pin(async move {
                txn.delete_entity_set_relationship(
                    "ManagerConfig",
                    config_doc,
                    "selection_manager",
                    "nodes",
                    node_doc,
                    "administrator",
                )
                .await?;
                Ok::<_, anyhow::Error>(())
            })
        })
        .await?;
    creator_access
        .write(
            "test.manager.unrelated_update",
            &format!(
                "mutation {{ update_ManagerConfig(docID: \"{}\", input: {{label: \"updated\"}}) {{_docID}} }}",
                crate::graphql::escape_graphql_string(&config_doc)
            ),
        )
        .await?;
    for case in gents_lean_vocab::families::household_node_manager_link_revocation::cases() {
        let actor = match case.input.actor.as_str() {
            "admin" => &admin_access,
            "user" => &owner,
            other => panic!("unknown modeled manager {other}"),
        };
        let result = actor
            .transact_write("test.manager.after_source_revocation", |txn| {
                let (config_doc, selected_doc) = (&config_doc, &selected_doc);
                Box::pin(async move {
                    txn.add_entity_set_relationship(
                        "ManagerConfig",
                        config_doc,
                        "selected_by",
                        "agents",
                        selected_doc,
                        "executor",
                    )
                    .await?;
                    Ok::<_, anyhow::Error>(())
                })
            })
            .await;
        case.check(result.is_ok());
    }
    creator_access
        .transact_write("test.agent_manager.revoke_source", |txn| {
            let (selected_doc, node_doc) = (&selected_doc, &node_doc);
            Box::pin(async move {
                txn.delete_entity_set_relationship(
                    "ManagerAgent",
                    selected_doc,
                    "administrator",
                    "nodes",
                    node_doc,
                    "administrator",
                )
                .await?;
                Ok::<_, anyhow::Error>(())
            })
        })
        .await?;
    creator_access
        .write(
            "test.agent_manager.unrelated_update",
            &format!(
                "mutation {{ update_ManagerAgent(docID: \"{}\", input: {{label: \"updated\"}}) {{_docID}} }}",
                crate::graphql::escape_graphql_string(&selected_doc)
            ),
        )
        .await?;
    for case in gents_lean_vocab::families::household_agent_manager_link_revocation::cases() {
        let actor = match case.input.actor.as_str() {
            "admin" => &admin_access,
            "user" => &owner,
            other => panic!("unknown modeled manager {other}"),
        };
        let result = actor
            .add_actor_relationship("ManagerAgent", &selected_doc, "reader", &reader)
            .await;
        case.check(result.is_ok());
    }
    node.shutdown().await?;
    Ok(())
}

#[nuclei::test]
async fn client_signed_create_batch_and_batched_resource_relationships_work_over_http(
) -> anyhow::Result<()> {
    use crate::identity::{KeyIdentity, NodeIdentity};
    let dir = tempfile::tempdir()?;
    let runtime = Arc::new(KeyIdentity::load_or_create(
        dir.path().join("runtime.key"),
        None,
    )?);
    let user = KeyIdentity::load_or_create(dir.path().join("user.key"), None)?;
    let reader = KeyIdentity::load_or_create(dir.path().join("reader.key"), None)?;
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let endpoint = format!("http://{}/api/v0/graphql", listener.local_addr()?);
    let grants = crate::config_client::OwnerStagedRoute::new();
    let fence_route = grants.clone();
    let upgrades = Arc::new(AtomicU64::new(0));
    let observed = upgrades.clone();
    let node = Arc::new(
        defra_node::Node::builder()
            .enable_signing()
            .with_node_identity_did(runtime.did())
            .with_node_acp_owner(user.did().to_owned())
            .with_http(
                defra_node::HttpConfig::with_listener(listener)?
                    .with_authenticated_routes(grants.router())
                    .with_router_transform(Arc::new(move |router| {
                        let observed = observed.clone();
                        fence_route.wrap_relationship_fence(router).layer(
                            axum::middleware::map_request(
                                move |request: axum::extract::Request| {
                                    if request.uri().path().ends_with("/client-sign") {
                                        observed.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                    }
                                    std::future::ready(request)
                                },
                            ),
                        )
                    })),
            )
            .build()
            .await?,
    );
    grants.serve(&node, runtime.clone());
    let owner_context =
        defra_core::RequestContext::default().with_identity(Some(user.did().to_owned()));
    node.add_dac_policy_with_counter_as(
        &owner_context,
        gents_protocol::schemas::AGENT_OWNERSHIP_POLICY,
        0,
    )
    .await?;
    for permission in [
        acp::nac::NodePermission::CollectionGet,
        acp::nac::NodePermission::DocumentRead,
    ] {
        node.add_nac_actor_relationship_as(&owner_context, permission.as_str(), reader.did())
            .await?;
    }
    let ids = gents_protocol::schemas::HomePolicyIds::node_store();
    for sdl in [
        gents_protocol::schemas::AGENT,
        gents_protocol::schemas::AGENT_SESSION,
        gents_protocol::schemas::SESSION_SEARCH_CHUNK,
    ] {
        node.add_collection_as(&owner_context, &ids.render(sdl))
            .await?;
    }

    let owner = ConfigAccess::Graphql(
        GraphqlEndpoint::as_principal(&endpoint, user.did())
            .with_client_signing_capability(user.client_signing_capability()?)?
            .with_client_signed_agent_creates(),
    );
    let reader_access = ConfigAccess::Graphql(
        GraphqlEndpoint::as_principal(&endpoint, reader.did())
            .with_client_signing_capability(reader.client_signing_capability()?)?,
    );

    let session_doc = owner
        .transact_write("test.batch.session", |txn| {
            let runtime_did = runtime.did().to_owned();
            let user_did = user.did().to_owned();
            let reader_did = identity::Did::new(reader.did()).unwrap();
            Box::pin(async move {
                let input = crate::test_support::filed_input_in_txn(
                    txn,
                    "AgentSession",
                    json!({
                        "session_id": "batch-rel-session",
                        "node_did": runtime_did,
                        "requester_did": user_did,
                        "agent_did": "did:key:agent",
                        "created_at": "2026-12-04T00:00:00Z"
                    }),
                )
                .await;
                let resp = txn
                    .execute_client_signed_create(
                        "mutation($input: AgentSessionMutationInputArg!) { create_AgentSession(input: $input) { _docID } }",
                        &json!({ "input": input }),
                        gents_protocol::schemas::AGENT_SESSION,
                    )
                    .await?;
                let doc = crate::graphql::created_doc_id(&resp, "AgentSession")?;
                txn.add_actor_relationship("AgentSession", &doc, "reader", &reader_did)
                    .await?;
                Ok::<_, anyhow::Error>(doc)
            })
        })
        .await?;

    let chunk_inputs: Vec<serde_json::Value> = (0..5)
        .map(|i| {
            json!({
                "chunk_key": format!("batch-rel-session:chunk:{i}"),
                "session_id": "batch-rel-session",
                "_filed_underID": session_doc,
                "session_doc_id": session_doc,
                "node_did": runtime.did(),
                "agent_did": "did:key:agent",
                "requester_did": user.did(),
                "creator_did": user.did(),
                "parent_linked": true,
                "chunk_index": i,
                "turn_start": i,
                "turn_end": i,
                "text": format!("batch chunk {i}"),
                "embedding": vec![0.0f32; 256],
                "embed_model_id": "test-model",
                "content_hash": format!("hash-{i}"),
                "created_at": "2026-12-04T00:00:00Z"
            })
        })
        .collect();

    let before = upgrades.load(std::sync::atomic::Ordering::Relaxed);
    let created_ids = owner
        .transact_write("test.batch.chunks", |txn| {
            let inputs = chunk_inputs.clone();
            let session_doc = session_doc.clone();
            Box::pin(async move {
                let ids = txn
                    .execute_client_signed_create_batch(
                        "mutation($input: [SessionSearchChunkMutationInputArg!]!) { create_SessionSearchChunk(input: $input) { _docID } }",
                        "mutation($input: SessionSearchChunkMutationInputArg!) { create_SessionSearchChunk(input: $input) { _docID } }",
                        inputs,
                        gents_protocol::schemas::SESSION_SEARCH_CHUNK,
                    )
                    .await?;
                let links: Vec<crate::config_client::ResourceRelationship<'_>> = ids
                    .iter()
                    .map(|doc_id| crate::config_client::ResourceRelationship {
                        collection: "SessionSearchChunk",
                        doc_id,
                        relation: "parent",
                        target_resource: "sessions",
                        target_doc_id: &session_doc,
                    })
                    .collect();
                txn.add_resource_relationships(&links).await?;
                Ok::<_, anyhow::Error>(ids)
            })
        })
        .await?;

    assert_eq!(created_ids.len(), 5);
    assert_eq!(
        upgrades.load(std::sync::atomic::Ordering::Relaxed) - before,
        1,
        "one signing handshake for the whole batch"
    );
    let visible = reader_access
        .transact_readonly("test.batch.verify_reader", |txn| {
            Box::pin(async move {
                let resp = txn
                    .execute(
                        r#"{ SessionSearchChunk(filter: { session_id: { _eq: "batch-rel-session" } }) { _docID chunk_key } }"#,
                    )
                    .await?;
                Ok::<_, anyhow::Error>(
                    resp["data"]["SessionSearchChunk"]
                        .as_array()
                        .map_or(0, Vec::len),
                )
            })
        })
        .await?;
    assert_eq!(
        visible, 5,
        "reader granted access on parent session must read all 5 batch-created, batch-linked chunks"
    );

    node.shutdown().await?;
    Ok(())
}
