use super::fixtures::{
    collection_id, runtime_test_node, signed_p2p_node_with_projector,
    signed_p2p_node_without_schemas, test_node, wait_for_active_peer, wait_for_peer_info,
};
use super::*;
use gents_store::node_scope::ContextCalls as _;

async fn document_permission(
    node: &Arc<defra_node::Node>,
    actor: &identity::Did,
    collection: &str,
    doc: &str,
    permission: &str,
) -> anyhow::Result<bool> {
    use anyhow::Context;
    let observed = gents_store::identity::observe_document_permissions(
        node,
        node.node_identity_did().context("node identity missing")?,
        actor,
        Some((collection, doc)),
        &[permission.to_owned()],
    )
    .await?
    .context("document permission observation missing")?;
    Ok(observed.held[0])
}

#[nuclei::test]
async fn exact_enrollment_push_does_not_itself_propagate_native_reader_grants() -> anyhow::Result<()>
{
    use anyhow::Context;
    use gents_store::config_client::{ConfigAccess, GraphqlEndpoint, NodePermission};
    let receiver_cases = gents_lean_vocab::families::identity_receiver_grant::cases();
    let directory = tempfile::tempdir()?;
    let candidate_path = directory.path().join("candidate");
    let admin_path = directory.path().join("admin");
    let candidate = KeyIdentity::load_or_create(&candidate_path, None)?;
    let admin = KeyIdentity::load_or_create(&admin_path, None)?;
    let user = KeyIdentity::load_or_create(directory.path().join("user"), None)?;
    let agent = KeyIdentity::load_or_create(directory.path().join("agent"), None)?;
    let sibling = KeyIdentity::load_or_create(directory.path().join("sibling"), None)?;
    let outsider = KeyIdentity::load_or_create(directory.path().join("outsider"), None)?;
    let candidate_key =
        gents_store::identity::load_file_identity(&candidate_path)?.private_key_bytes();
    let admin_key = gents_store::identity::load_file_identity(&admin_path)?.private_key_bytes();
    let candidate_listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let candidate_address = candidate_listener.local_addr()?;
    let admin_listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let admin_address = admin_listener.local_addr()?;
    let candidate_test =
        signed_p2p_node_without_schemas(&candidate, candidate_key, candidate_listener).await;
    let admin_test = signed_p2p_node_with_projector(
        Arc::new(KeyIdentity::load_or_create(&admin_path, None)?),
        admin_key,
        admin_listener,
    )
    .await;
    let candidate_node = &candidate_test.node;
    let admin_node = &admin_test.node;
    let schema = gents_protocol::schemas::NETWORK_ENROLLMENT_REQUEST;
    for (node, actor) in [(candidate_node, &candidate), (admin_node, &admin)] {
        node.add_dac_policy_with_counter_as(
            &defra_core::RequestContext::default().with_identity(Some(actor.did().to_owned())),
            gents_protocol::schemas::AGENT_OWNERSHIP_POLICY,
            0,
        )
        .await?;
        node.add_collection(&gents_protocol::schemas::HomePolicyIds::node_store().render(schema))
            .await?;
        node.add_collection(
            &gents_protocol::schemas::HomePolicyIds::node_store()
                .render(gents_protocol::schemas::NETWORK_ENROLLMENT_DECISION),
        )
        .await?;
    }
    for node in [candidate_node, admin_node] {
        node.add_collection(
            &gents_protocol::schemas::HomePolicyIds::node_store()
                .render(gents_protocol::schemas::AGENT_SESSION),
        )
        .await?;
        node.add_collection(
            &gents_protocol::schemas::HomePolicyIds::node_store()
                .render(gents_protocol::schemas::PEER_REGISTRY),
        )
        .await?;
    }
    admin_node
        .add_collection(
            &gents_protocol::schemas::HomePolicyIds::node_store()
                .render(gents_protocol::schemas::NODE),
        )
        .await?;
    let candidate_local =
        ConfigAccess::local_as(candidate_node.clone(), identity::Did::new(candidate.did())?);
    let admin_local = ConfigAccess::local_as(admin_node.clone(), identity::Did::new(admin.did())?);
    for (access, other) in [
        (&candidate_local, &admin),
        (&admin_local, &candidate),
        (&admin_local, &user),
        (&admin_local, &agent),
        (&admin_local, &sibling),
        (&admin_local, &outsider),
    ] {
        for permission in [NodePermission::DocumentRead, NodePermission::CollectionGet] {
            access
                .grant_node_permission(&identity::Did::new(other.did())?, permission)
                .await?;
        }
    }
    for actor in [&user, &candidate] {
        for permission in [
            NodePermission::DocumentUpdate,
            NodePermission::DacRelationAdd,
            NodePermission::DacRelationDelete,
        ] {
            admin_local
                .grant_node_permission(&identity::Did::new(actor.did())?, permission)
                .await?;
        }
    }
    let mut replica_reads = std::collections::BTreeMap::new();
    let reader = identity::Did::new(admin.did())?;
    let issuer = crate::p2p_reconcile::EnrollmentOfferIssuer::new(
        admin_node.clone(),
        Arc::new(KeyIdentity::load_or_create(&admin_path, None)?),
        gents_store::node_access::operations(admin_node).context("admin P2P unavailable")?,
        "transport-test".into(),
        admin.did().to_owned(),
        "client".into(),
    );
    let candidate_admin = EmbeddedRemoteP2pAdmin::new(candidate_node.clone());
    let receiving_admin = EmbeddedRemoteP2pAdmin::new(admin_node.clone());
    let _ = wait_for_peer_info(&candidate_admin).await;
    let addresses = wait_for_peer_info(&receiving_admin).await;
    let offer = issuer.mint().await?;
    let candidate_p2p = gents_store::node_access::operations(candidate_node)
        .context("candidate P2P unavailable")?;
    let candidate_peer = candidate_p2p
        .local_peer_id()
        .await
        .map_err(anyhow::Error::msg)?;
    let candidate_ticket = crate::p2p_reconcile::enrollment_candidate::local_enrollment_ticket(
        &candidate_p2p,
        &candidate_peer,
    )
    .await?;
    let request = crate::p2p_reconcile::enrollment_candidate::sign_enrollment_request(
        &candidate,
        &offer.offer,
        &offer.token,
        candidate_peer.clone(),
        candidate_ticket.clone(),
    )
    .await?;
    anyhow::ensure!(
        candidate
            .verify(
                candidate.did(),
                &request.signing_payload(),
                &request.candidate_sig
            )
            .await?,
        "candidate request signature must be valid"
    );
    anyhow::ensure!(
        admin
            .verify(
                admin.did(),
                &offer.offer.signing_payload(),
                &offer.offer.admin_sig
            )
            .await?,
        "admin offer signature must be valid"
    );
    let input =
        crate::p2p_reconcile::enrollment_candidate::enrollment_request_input(&request, None);
    let mutation =
        format!("mutation {{ create_NetworkEnrollmentRequest(input: {input}) {{_docID}} }}");
    let doc = candidate_local
        .transact_write("test.enrollment_native.create", |txn| {
            let mutation = &mutation;
            let reader = &reader;
            Box::pin(async move {
                let response = txn.execute(mutation).await?;
                let doc = gents_protocol::graphql::extract_mutation_doc_id(
                    &response,
                    "NetworkEnrollmentRequest",
                )?;
                txn.add_actor_relationship("NetworkEnrollmentRequest", &doc, "reader", reader)
                    .await?;
                Ok::<_, anyhow::Error>(doc)
            })
        })
        .await?;
    let mut enrollment = std::collections::BTreeMap::new();
    let enrollment_case = async |node: &Arc<defra_node::Node>,
                                 actor: &KeyIdentity,
                                 collection: &str,
                                 doc: &str,
                                 permission: &str| {
        document_permission(
            node,
            &identity::Did::new(actor.did())?,
            collection,
            doc,
            permission,
        )
        .await
    };
    let request_collection = "NetworkEnrollmentRequest";
    for (name, actor, permission) in [
        ("thin-client-write", &candidate, "update"),
        ("thin-admin-read", &admin, "read"),
        ("thin-admin-write", &admin, "update"),
        ("thin-user-read", &user, "read"),
        ("thin-agent-read", &agent, "read"),
        ("thin-outsider-read", &outsider, "read"),
    ] {
        enrollment.insert(
            name,
            enrollment_case(candidate_node, actor, request_collection, &doc, permission).await?,
        );
    }
    let http = |address, actor: &KeyIdentity| -> anyhow::Result<ConfigAccess> {
        Ok(ConfigAccess::Graphql(
            GraphqlEndpoint::as_principal(format!("http://{address}/api/v0/graphql"), actor.did())
                .with_client_signing_capability(actor.client_signing_capability()?)?,
        ))
    };
    let query = format!(
        r#"{{ NetworkEnrollmentRequest(filter: {{_docID: {{_eq:"{}"}}}}) {{_docID offer_token}} }}"#,
        escape_graphql_string(&doc)
    );
    let count = |value: &serde_json::Value| {
        gents_protocol::graphql::graphql_rows_from_response(value, "NetworkEnrollmentRequest").len()
    };
    assert_eq!(
        count(&http(candidate_address, &admin)?.execute(&query).await?),
        1
    );
    candidate_admin.connect(&addresses).await?;
    wait_for_active_peer(&candidate_admin).await;
    let mut arrivals = gents_store::subscription_source::subscribe_collections(
        admin_node,
        ["NetworkEnrollmentRequest"],
    )?;
    let filters = [(
        "NetworkEnrollmentRequest".to_owned(),
        equality_filter("request_id", &request.request_id),
    )]
    .into_iter()
    .collect();
    candidate_admin
        .add_replicator(
            &addresses,
            &["NetworkEnrollmentRequest".to_owned()],
            &filters,
        )
        .await?;
    let peer = gents_store::node_access::operations(admin_node)
        .context("admin has no P2P")?
        .local_peer_id()
        .await
        .map_err(anyhow::Error::msg)?;
    push_documents_to_peer(
        candidate_node,
        &peer,
        vec![P2pDocumentRequest {
            collection: "NetworkEnrollmentRequest".into(),
            doc_id: doc.clone(),
        }],
    )
    .await?;
    nuclei::time::timeout(Duration::from_secs(20), arrivals.recv())
        .await?
        .context("replicated enrollment notification closed")?;
    assert_eq!(
        count(&http(admin_address, &candidate)?.execute(&query).await?),
        1,
        "candidate-owned genesis must arrive and be visible to its actual author"
    );
    let granted_undelivered = {
        let http_sees = count(&http(admin_address, &admin)?.execute(&query).await?) != 0;
        let embedded_sees = count(&admin_local.execute(&query).await?) != 0;
        assert_eq!(
            http_sees, embedded_sees,
            "receiver surfaces must agree: source reader tuple must not be assumed"
        );
        embedded_sees
    };
    assert_eq!(
        count(&http(admin_address, &outsider)?.execute(&query).await?),
        0
    );
    let receiver_author =
        ConfigAccess::local_as(admin_node.clone(), identity::Did::new(candidate.did())?);
    assert_eq!(
        count(&receiver_author.execute(&query).await?),
        1,
        "signed genesis must retain its actual creator on the receiver"
    );
    assert_eq!(
        gents_store::provenance::document_signers(&receiver_author, &doc).await?,
        gents_store::provenance::DocumentSigners {
            created: Some(candidate.did().to_owned()),
            latest: Some(candidate.did().to_owned()),
            writers: std::collections::BTreeSet::from([candidate.did().to_owned()]),
            unsigned: false,
        },
        "the receiver must name the writer from the synced signature"
    );
    let session = http(admin_address, &candidate)?.write(
        "test.transport.private_session",
        &format!(r#"mutation {{ create_AgentSession(input:{{session_id:"private",node_did:"{}",agent_did:"{}"}}) {{_docID}} }}"#,
            escape_graphql_string(candidate.did()), escape_graphql_string(agent.did())),
    ).await?;
    let session = gents_protocol::graphql::extract_mutation_doc_id(&session, "AgentSession")?;
    let session_query = format!(
        r#"{{ AgentSession(filter: {{_docID: {{_eq: "{}"}}}}) {{_docID}} }}"#,
        escape_graphql_string(&session)
    );
    let forged_request = format!(
        r#"mutation {{ update_NetworkEnrollmentRequest(docID: "{}", input: {{offer_token:"forged"}}) {{_docID}} }}"#,
        escape_graphql_string(&doc)
    );
    let replica_grant = async || -> anyhow::Result<
        gents_lean_vocab::families::identity_operations_replica_grant_scenario::ReplicaGrant,
    > {
        let read = async |actor: &KeyIdentity, query: &str, collection: &str| {
            Ok::<_, anyhow::Error>(
                !gents_protocol::graphql::graphql_rows_from_response(
                    &http(admin_address, actor)?.execute(query).await?,
                    collection,
                )
                .is_empty(),
            )
        };
        let request = "NetworkEnrollmentRequest";
        let user_write = http(admin_address, &user)?
            .write("test.transport.replica_user_write", &forged_request)
            .await;
        Ok(
            gents_lean_vocab::families::identity_operations_replica_grant_scenario::ReplicaGrant {
                runtime_read: read(&admin, &query, request).await?,
                user_read: read(&user, &query, request).await?,
                user_write: user_write.as_ref().is_ok_and(|response| {
                    !gents_protocol::graphql::graphql_rows_from_response(
                        response,
                        "update_NetworkEnrollmentRequest",
                    )
                    .is_empty()
                }),
                agent_read: read(&agent, &query, request).await?,
                outsider_read: read(&outsider, &query, request).await?,
                app_read: read(&admin, &session_query, "AgentSession").await?,
                pending: {
                    use gents_store::config_client::transport_publication::{publication_state, PublicationState};
                    let txn = admin_node.database().new_txn(true).await?;
                    let state = publication_state(&txn.datastore()?, request, &doc.parse()?, &reader).await?;
                    txn.discard()?;
                    state == Some(PublicationState::PendingParent)
                },
            },
        )
    };
    replica_reads.insert("before", replica_grant().await?);
    let offer_b = issuer.mint().await?;
    let request_b = crate::p2p_reconcile::enrollment_candidate::sign_enrollment_request(
        &candidate,
        &offer_b.offer,
        &offer_b.token,
        candidate_peer.clone(),
        candidate_ticket.clone(),
    )
    .await?;
    let input_b =
        crate::p2p_reconcile::enrollment_candidate::enrollment_request_input(&request_b, None);
    let mutation_b =
        format!("mutation {{ create_NetworkEnrollmentRequest(input: {input_b}) {{_docID}} }}");
    let doc_b = candidate_local
        .transact_write("test.enrollment_native.create_ungranted", |txn| {
            let mutation_b = &mutation_b;
            Box::pin(async move {
                let response = txn.execute(mutation_b).await?;
                let doc = gents_protocol::graphql::extract_mutation_doc_id(
                    &response,
                    "NetworkEnrollmentRequest",
                )?;
                Ok::<_, anyhow::Error>(doc)
            })
        })
        .await?;
    let query_b = format!(
        r#"{{ NetworkEnrollmentRequest(filter: {{_docID: {{_eq:"{}"}}}}) {{_docID offer_token}} }}"#,
        escape_graphql_string(&doc_b)
    );
    push_documents_to_peer(
        candidate_node,
        &peer,
        vec![P2pDocumentRequest {
            collection: "NetworkEnrollmentRequest".into(),
            doc_id: doc_b.clone(),
        }],
    )
    .await?;
    nuclei::time::timeout(Duration::from_secs(20), arrivals.recv())
        .await?
        .context("replicated ungranted enrollment notification closed")?;
    assert_eq!(
        count(&http(admin_address, &candidate)?.execute(&query_b).await?),
        1,
        "ungranted genesis must arrive and be visible to its actual author"
    );
    let ungranted_undelivered = {
        let http_sees = count(&http(admin_address, &admin)?.execute(&query_b).await?) != 0;
        let embedded_sees = count(&admin_local.execute(&query_b).await?) != 0;
        assert_eq!(
            http_sees, embedded_sees,
            "receiver surfaces must agree without a sender grant"
        );
        embedded_sees
    };
    let reproject_request = format!(
        r#"mutation {{ update_NetworkEnrollmentRequest(docID:"{}",input:{{offer_token:"{}"}}) {{_docID}} }}"#,
        escape_graphql_string(&doc),
        escape_graphql_string(&offer.token)
    );
    assert_eq!(
        admin_node
            .document_acp()
            .get_doc_owner(
                gents_protocol::schemas::HomePolicyIds::node_store()
                    .id(gents_protocol::schemas::BuiltInPolicy::Household),
                "enrollment_records",
                &doc
            )
            .await?,
        Some(identity::Did::new(candidate.did())?)
    );
    http(admin_address, &candidate)?
        .write("test.transport.publish_request", &reproject_request)
        .await?;
    {
        use gents_store::config_client::transport_publication::{
            publication_state, PublicationState,
        };
        let txn = admin_node.database().new_txn(true).await?;
        let state = publication_state(
            &txn.datastore()?,
            "NetworkEnrollmentRequest",
            &doc.parse()?,
            &reader,
        )
        .await?;
        txn.discard()?;
        assert_eq!(state, Some(PublicationState::PendingParent));
    }
    http(admin_address, &candidate)?
        .add_actor_relationship("NetworkEnrollmentRequest", &doc, "reader", &reader)
        .await?;
    let granted_delivered = {
        let http_sees = count(&http(admin_address, &admin)?.execute(&query).await?) != 0;
        let embedded_sees = count(&admin_local.execute(&query).await?) != 0;
        assert_eq!(
            http_sees, embedded_sees,
            "receiver surfaces must agree once the relationship is delivered"
        );
        embedded_sees
    };
    for receiver_case in &receiver_cases {
        assert!(
            receiver_case.input.receiver_hosts_node,
            "the observed receiver is the receiving node's own key"
        );
        let observed = match (
            receiver_case.input.sender_granted,
            receiver_case.input.delivered,
        ) {
            (false, false) => ungranted_undelivered,
            (true, false) => granted_undelivered,
            (true, true) => granted_delivered,
            (false, true) => {
                panic!("receiver grant family delivered a relationship the sender never granted")
            }
        };
        receiver_case.check(observed);
    }
    replica_reads.insert("pending", replica_grant().await?);
    for (name, actor, permission) in [
        ("candidate-request-write", &candidate, "update"),
        ("admin-request-read", &admin, "read"),
        ("admin-request-write", &admin, "update"),
        ("user-request-before-parent", &user, "read"),
    ] {
        enrollment.insert(
            name,
            enrollment_case(admin_node, actor, request_collection, &doc, permission).await?,
        );
    }
    let node = http(admin_address, &user)?
        .write(
            "test.transport.create_node",
            &format!(
                r#"mutation {{ create_Node(input: {{node_did: "{}"}}) {{_docID}} }}"#,
                escape_graphql_string(admin.did())
            ),
        )
        .await?;
    let parent = gents_protocol::graphql::extract_mutation_doc_id(&node, "Node")?;
    http(admin_address, &candidate)?
        .write("test.transport.link_request", &reproject_request)
        .await?;
    replica_reads.insert("linked", replica_grant().await?);
    for (name, actor) in [
        ("user-request-after-parent", &user),
        ("outsider-request", &outsider),
    ] {
        enrollment.insert(
            name,
            enrollment_case(admin_node, actor, request_collection, &doc, "read").await?,
        );
    }
    http(admin_address, &candidate)?
        .delete_actor_relationship(request_collection, &doc, "reader", &reader)
        .await?;
    enrollment.insert(
        "revoked-admin",
        enrollment_case(admin_node, &admin, request_collection, &doc, "read").await?,
    );
    http(admin_address, &candidate)?
        .add_actor_relationship(request_collection, &doc, "reader", &reader)
        .await?;
    let terminal_collection = "NetworkEnrollmentDecision";
    let terminal = crate::p2p_reconcile::enrollment_store::GraphqlEnrollmentStore::new(
        admin_node.clone(),
        Arc::new(KeyIdentity::load_or_create(&admin_path, None)?),
    )
    .publish_records(
        "test.transport.terminal_decision",
        &format!(
            r#"mutation {{ create_NetworkEnrollmentDecision(input: {{ decision_id:"terminal", request_id:"{}", initial_reader_did:"{}" }}) {{ _docID }} }}"#,
            escape_graphql_string(&request.request_id),
            escape_graphql_string(candidate.did())
        ),
        &[terminal_collection],
        candidate.did(),
        None,
    )
    .await?;
    let terminal =
        gents_protocol::graphql::extract_mutation_doc_id(&terminal, terminal_collection)?;
    for (name, actor, permission) in [
        ("admin-terminal-write", &admin, "update"),
        ("candidate-terminal-read", &candidate, "read"),
        ("candidate-terminal-write", &candidate, "update"),
        ("user-terminal-read", &user, "read"),
        ("outsider-terminal", &outsider, "read"),
    ] {
        enrollment.insert(
            name,
            enrollment_case(
                admin_node,
                actor,
                terminal_collection,
                &terminal,
                permission,
            )
            .await?,
        );
    }
    for actor in [&agent, &sibling, &outsider] {
        assert_eq!(
            count(&http(admin_address, actor)?.execute(&query).await?),
            0
        );
    }
    http(admin_address, &candidate)?
        .delete_resource_relationship("NetworkEnrollmentRequest", &doc, "parent", "nodes", &parent)
        .await?;
    replica_reads.insert("revoked", replica_grant().await?);
    http(admin_address, &candidate)?
        .write("test.transport.revisit_request", &reproject_request)
        .await?;
    let repaired = replica_grant().await?;
    replica_reads.insert("after-repair", repaired.clone());
    for case in gents_lean_vocab::families::identity_native_read::cases() {
        let actor = if case.input.bypass { &admin } else { &outsider };
        assert_eq!(
            document_permission(
                admin_node,
                &identity::Did::new(actor.did())?,
                "AgentSession",
                &session,
                "read"
            )
            .await?,
            case.input.document_acp
        );
        let response = http(admin_address, actor)?.execute(&session_query).await?;
        case.check(
            !gents_protocol::graphql::graphql_rows_from_response(&response, "AgentSession")
                .is_empty(),
        );
    }

    let collection = "NetworkEnrollmentDecision";
    let decision = candidate_local.write("test.transport.addressed_decision", &format!(
        r#"mutation {{ create_NetworkEnrollmentDecision(input: {{ decision_id:"decision", request_id:"request", initial_reader_did:"{}" }}) {{ _docID }} }}"#,
        escape_graphql_string(admin.did())
    )).await?;
    let decision_id = gents_protocol::graphql::extract_mutation_doc_id(&decision, collection)?;
    let mut decisions =
        gents_store::subscription_source::subscribe_collections(admin_node, [collection])?;
    push_documents_to_peer(
        candidate_node,
        &peer,
        vec![P2pDocumentRequest {
            collection: collection.into(),
            doc_id: decision_id.clone(),
        }],
    )
    .await?;
    nuclei::time::timeout(Duration::from_secs(20), decisions.recv())
        .await?
        .context("decision subscription closed")?;
    drop(decisions);
    let decision_query = format!(
        r#"{{ NetworkEnrollmentDecision(filter: {{_docID: {{_eq:"{}"}}}}) {{_docID}} }}"#,
        escape_graphql_string(&decision_id)
    );
    for case in gents_lean_vocab::families::client_transport_decision_access::cases() {
        let actor = match case.input.actor.as_str() {
            "server" => &candidate,
            "client" => &admin,
            "user" => &user,
            "agent" => &agent,
            "outsider" => &outsider,
            other => anyhow::bail!("unknown decision actor {other}"),
        };
        let observed = gents_store::identity::observe_document_permissions(
            admin_node,
            admin.did(),
            &identity::Did::new(actor.did())?,
            Some((collection, &decision_id)),
            std::slice::from_ref(&case.input.permission),
        )
        .await?
        .context("decision permission missing")?;
        let graphql_visible = if case.input.permission == "read"
            && matches!(case.input.actor.as_str(), "user" | "agent" | "outsider")
        {
            Some(
                !gents_protocol::graphql::graphql_rows_from_response(
                    &http(admin_address, actor)?.execute(&decision_query).await?,
                    collection,
                )
                .is_empty(),
            )
        } else {
            None
        };
        case.check(
            gents_lean_vocab::families::client_transport_decision_access::DecisionAccessOutput {
                allowed: observed.held[0],
                graphql_visible,
            },
        );
    }
    http(admin_address, &candidate)?
        .delete_actor_relationship(collection, &decision_id, "reader", &reader)
        .await?;
    let observe_revoked = async |node: &Arc<defra_node::Node>, address| -> anyhow::Result<_> {
        Ok(
            gents_lean_vocab::families::client_transport_revoked_reader::RevokedReaderOutput {
                document_acp: document_permission(node, &reader, collection, &decision_id, "read")
                    .await?,
                host_read: !gents_protocol::graphql::graphql_rows_from_response(
                    &http(address, &admin)?.execute(&decision_query).await?,
                    collection,
                )
                .is_empty(),
            },
        )
    };
    let before_reopen = observe_revoked(admin_node, admin_address).await?;

    let public_mutation = format!(
        r#"mutation {{ create_PeerRegistry(input:{{peer_id:"{}",node_did:"{}",addresses:["{}"]}}) {{_docID}} }}"#,
        escape_graphql_string(&candidate_peer),
        escape_graphql_string(candidate.did()),
        escape_graphql_string(&candidate_ticket),
    );
    let public_doc = candidate_local
        .transact_write("test.transport.public_registry", |txn| {
            let public_mutation = &public_mutation;
            Box::pin(async move {
                let response = txn.execute(public_mutation).await?;
                let doc =
                    gents_protocol::graphql::extract_mutation_doc_id(&response, "PeerRegistry")?;
                txn.add_actor_relationship(
                    "PeerRegistry",
                    &doc,
                    "reader",
                    &identity::Did::wildcard(),
                )
                .await?;
                Ok::<_, anyhow::Error>(doc)
            })
        })
        .await?;
    let mut public_arrivals =
        gents_store::subscription_source::subscribe_collections(admin_node, ["PeerRegistry"])?;
    candidate_admin
        .add_replicator(
            &addresses,
            &["PeerRegistry".to_owned()],
            &Default::default(),
        )
        .await?;
    push_documents_to_peer(
        candidate_node,
        &peer,
        vec![P2pDocumentRequest {
            collection: "PeerRegistry".into(),
            doc_id: public_doc.clone(),
        }],
    )
    .await?;
    nuclei::time::timeout(Duration::from_secs(20), public_arrivals.recv())
        .await?
        .context("replicated public registry notification closed")?;
    http(admin_address, &candidate)?
        .write(
            "test.transport.publish_registry",
            &format!(r#"mutation {{ update_PeerRegistry(docID:"{}",input:{{status:"published"}}) {{_docID}} }}"#, escape_graphql_string(&public_doc)),
        )
        .await?;
    let public_query = format!(
        r#"{{ PeerRegistry(filter: {{_docID: {{_eq: "{}"}}}}) {{peer_id addresses}} }}"#,
        escape_graphql_string(&public_doc)
    );
    let public = http(admin_address, &outsider)?
        .execute(&public_query)
        .await?;
    let mut discovery = std::collections::BTreeMap::new();
    let mut writers = std::collections::BTreeMap::new();
    discovery.insert(
        "outsider-read",
        !gents_protocol::graphql::graphql_rows_from_response(&public, "PeerRegistry").is_empty(),
    );
    assert_eq!(public["data"]["PeerRegistry"][0]["peer_id"], candidate_peer);
    let runtime_registry = admin_local.write(
        "test.transport.runtime_registry",
        &format!(r#"mutation {{ create_PeerRegistry(input: {{peer_id:"runtime-owned",node_did:"{}",addresses:["local"]}}) {{_docID}} }}"#, escape_graphql_string(admin.did())),
    ).await?;
    let runtime_registry =
        gents_protocol::graphql::extract_mutation_doc_id(&runtime_registry, "PeerRegistry")?;
    let registry_mutation = |id: &str| {
        format!(
            r#"mutation {{ update_PeerRegistry(docID:"{}",input:{{status:"updated"}}) {{_docID}} }}"#,
            escape_graphql_string(id)
        )
    };
    let user_write = http(admin_address, &user)?
        .write(
            "test.transport.user_registry",
            &registry_mutation(&runtime_registry),
        )
        .await;
    let user_wrote = user_write.as_ref().is_ok_and(|value| {
        gents_protocol::graphql::extract_mutation_doc_id(value, "PeerRegistry").is_ok()
    });
    discovery.insert("local-user-write", user_wrote);
    writers.insert("runtime-owner", user_wrote.then(|| "user".to_owned()));

    let user_registry = http(admin_address, &user)?.write(
        "test.transport.user_registry_create",
        &format!(r#"mutation {{ create_PeerRegistry(input: {{peer_id:"user-owned",node_did:"{}",addresses:["local"]}}) {{_docID}} }}"#, escape_graphql_string(admin.did())),
    ).await?;
    let user_registry =
        gents_protocol::graphql::extract_mutation_doc_id(&user_registry, "PeerRegistry")?;
    let runtime_write = admin_local
        .write(
            "test.transport.runtime_registry_update",
            &registry_mutation(&user_registry),
        )
        .await;
    writers.insert(
        "user-owner",
        runtime_write
            .as_ref()
            .is_ok_and(|value| {
                gents_protocol::graphql::extract_mutation_doc_id(value, "PeerRegistry").is_ok()
            })
            .then(|| "runtime".to_owned()),
    );
    let other_node_registry = http(admin_address, &user)?.write(
        "test.transport.other_node_registry_create",
        &format!(r#"mutation {{ create_PeerRegistry(input: {{peer_id:"other-node",node_did:"{}",addresses:["remote"]}}) {{_docID}} }}"#, escape_graphql_string(candidate.did())),
    ).await?;
    let other_node_registry =
        gents_protocol::graphql::extract_mutation_doc_id(&other_node_registry, "PeerRegistry")?;
    let other_node_write = admin_local
        .write(
            "test.transport.other_node_registry_update",
            &registry_mutation(&other_node_registry),
        )
        .await;
    writers.insert(
        "other-node",
        other_node_write
            .as_ref()
            .is_ok_and(|value| {
                gents_protocol::graphql::extract_mutation_doc_id(value, "PeerRegistry").is_ok()
            })
            .then(|| "runtime".to_owned()),
    );
    let foreign_write = http(admin_address, &user)?
        .write(
            "test.transport.foreign_registry_update",
            &registry_mutation(&public_doc),
        )
        .await;
    writers.insert(
        "foreign-owner",
        foreign_write
            .as_ref()
            .is_ok_and(|value| {
                gents_protocol::graphql::extract_mutation_doc_id(value, "PeerRegistry").is_ok()
            })
            .then(|| "user".to_owned()),
    );
    let outsider_write = http(admin_address, &outsider)?
        .write(
            "test.transport.outsider_registry_update",
            &registry_mutation(&public_doc),
        )
        .await;
    discovery.insert(
        "outsider-write",
        outsider_write.as_ref().is_ok_and(|value| {
            gents_protocol::graphql::extract_mutation_doc_id(value, "PeerRegistry").is_ok()
        }),
    );
    admin_local
        .delete_actor_relationship(
            "PeerRegistry",
            &runtime_registry,
            "writer",
            &identity::Did::new(user.did())?,
        )
        .await?;
    admin_local
        .write(
            "test.transport.revisit_registry",
            &registry_mutation(&runtime_registry),
        )
        .await?;
    let revoked_write = http(admin_address, &user)?
        .write(
            "test.transport.revoked_registry_update",
            &registry_mutation(&runtime_registry),
        )
        .await;
    let revoked_wrote = revoked_write.as_ref().is_ok_and(|value| {
        gents_protocol::graphql::extract_mutation_doc_id(value, "PeerRegistry").is_ok()
    });

    candidate_local
        .delete_actor_relationship("NetworkEnrollmentRequest", &doc, "reader", &reader)
        .await?;
    assert_eq!(
        count(&http(candidate_address, &admin)?.execute(&query).await?),
        0
    );
    candidate_node.shutdown().await?;
    admin_node.shutdown().await?;
    // The store's directory lock is released only when its last handle drops,
    // so every holder of the admin node goes before the reopen.
    drop((
        admin_local,
        receiver_author,
        receiving_admin,
        issuer,
        arrivals,
        public_arrivals,
    ));
    let super::fixtures::TestNode {
        node: admin_handle,
        _tempdir: admin_directory,
    } = admin_test;
    drop(admin_handle);
    let reopened_listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let reopened_address = reopened_listener.local_addr()?;
    let reopened_key = gents_store::identity::load_file_identity(&admin_path)?.private_key_bytes();
    let reopened = Arc::new(
        EmbeddedNode::builder()
            .data_path(admin_directory.path())
            .with_node_identity_did(admin.did())
            .with_signing_key(defra_node::SigningKey::Ed25519(reopened_key))
            .with_node_acp_enabled()
            .with_document_projector(gents_store::local::document_projector(
                Arc::new(KeyIdentity::load_or_create(&admin_path, None)?),
                super::fixtures::no_tool_sources(),
                gents_protocol::schemas::HomePolicyIds::node_store(),
            )?)
            .with_http(defra_node::HttpConfig::with_listener(reopened_listener)?)
            .build()
            .await?,
    );
    assert_eq!(
        count(&http(reopened_address, &admin)?.execute(&query).await?) != 0,
        repaired.runtime_read,
        "a restart must not change the runtime's read of the repaired request"
    );
    assert_eq!(
        count(&http(reopened_address, &user)?.execute(&query).await?) != 0,
        repaired.user_read,
        "a restart must not change the user's read of the repaired request"
    );
    let reopened_write = http(reopened_address, &user)?
        .write(
            "test.transport.revoked_registry_after_restart",
            &registry_mutation(&runtime_registry),
        )
        .await;
    assert_eq!(
        reopened_write.as_ref().is_ok_and(|value| {
            gents_protocol::graphql::extract_mutation_doc_id(value, "PeerRegistry").is_ok()
        }),
        revoked_wrote,
        "a restart must not change the revoked writer's access"
    );
    discovery.insert("revoked-user-write", revoked_wrote);
    assert_eq!(
        !gents_protocol::graphql::graphql_rows_from_response(
            &http(reopened_address, &admin)?
                .execute(&session_query)
                .await?,
            "AgentSession"
        )
        .is_empty(),
        repaired.app_read,
        "a restart must not change the runtime's read of the application session"
    );
    let after_reopen = observe_revoked(&reopened, reopened_address).await?;
    for case in gents_lean_vocab::families::client_transport_revoked_reader::cases() {
        case.check(if case.input.reopened {
            after_reopen.clone()
        } else {
            before_reopen.clone()
        });
    }
    reopened.shutdown().await?;
    for case in gents_lean_vocab::families::identity_operations_replica_grant_scenario::cases() {
        let observed = replica_reads
            .remove(case.input.name.as_str())
            .unwrap_or_else(|| panic!("the replica scenario never reached {}", case.input.name));
        case.check(observed);
    }
    assert!(
        replica_reads.is_empty(),
        "unmodeled replica observations: {:?}",
        replica_reads.keys().collect::<Vec<_>>()
    );
    for case in gents_lean_vocab::families::identity_operations_enrollment_policy::cases() {
        let allowed = enrollment
            .remove(case.input.name.as_str())
            .unwrap_or_else(|| panic!("the enrollment scenario never reached {}", case.input.name));
        case.check(
            gents_lean_vocab::families::identity_operations_enrollment_policy::Allowed { allowed },
        );
    }
    assert!(
        enrollment.is_empty(),
        "unmodeled enrollment observations: {enrollment:?}"
    );
    for case in gents_lean_vocab::families::identity_operations_discovery::cases() {
        let allowed = discovery
            .remove(case.input.name.as_str())
            .unwrap_or_else(|| panic!("the registry scenario never reached {}", case.input.name));
        case.check(gents_lean_vocab::families::identity_operations_discovery::Allowed { allowed });
    }
    assert!(
        discovery.is_empty(),
        "unmodeled discovery observations: {discovery:?}"
    );
    for case in gents_lean_vocab::families::identity_operations_registry_writer_scenario::cases() {
        let writer = writers
            .remove(case.input.name.as_str())
            .unwrap_or_else(|| panic!("the registry scenario never reached {}", case.input.name));
        case.check(
            gents_lean_vocab::families::identity_operations_registry_writer_scenario::Writer {
                writer,
            },
        );
    }
    assert!(
        writers.is_empty(),
        "unmodeled registry writer observations: {writers:?}"
    );
    Ok(())
}

#[test]
fn adapter_preserves_conjunctive_filters_as_conditions() {
    let filters = [(
        "AgentRequest".to_string(),
        combine_filters(
            equality_filter("requester_did", "did:key:phone"),
            equality_filter("lifecycle_state", "pending"),
        )
        .expect("predicates combine"),
    )]
    .into_iter()
    .collect();

    let converted = to_replication_filters(&filters).expect("supported filters");
    assert_eq!(
        converted["AgentRequest"].conditions.as_ref(),
        serde_json::json!({
            "_and": [
                { "requester_did": { "_eq": "did:key:phone" } },
                { "lifecycle_state": { "_eq": "pending" } }
            ]
        })
        .as_object()
    );
}

#[nuclei::test]
async fn collection_name_resolution_accepts_names_and_ids() {
    let test = test_node().await;
    let definition = test
        .node
        .get_collection("P2pReconcileThing")
        .expect("collection lookup")
        .expect("observed fixture schema");
    let admin = EmbeddedRemoteP2pAdmin::new(Arc::clone(&test.node));

    assert_eq!(
        admin
            .resolve_collection_name("P2pReconcileThing")
            .await
            .expect("resolve name token"),
        Some("P2pReconcileThing".to_string())
    );
    assert_eq!(
        admin
            .resolve_collection_name(&definition.collection_id)
            .await
            .expect("resolve id token"),
        Some("P2pReconcileThing".to_string())
    );
}

/// Every builtin template's filter fields must be `@immutable` in the
/// target collection's schema, or `add_replicator` rejects the install at
/// pairing time.
#[nuclei::test]
async fn embedded_all_builtin_template_filters_pass_replicator_validation() {
    let local_test = runtime_test_node().await;
    let remote_test = runtime_test_node().await;
    let local = Arc::clone(&local_test.node);
    let remote = Arc::clone(&remote_test.node);
    let local_admin = EmbeddedRemoteP2pAdmin::new(Arc::clone(&local));
    let remote_admin = EmbeddedRemoteP2pAdmin::new(Arc::clone(&remote));
    let remote_addresses = wait_for_peer_info(&remote_admin).await;
    local_admin
        .connect(&remote_addresses)
        .await
        .expect("connect remote");
    wait_for_active_peer(&local_admin).await;
    wait_for_active_peer(&remote_admin).await;

    for template in crate::p2p_reconcile::templates::builtin_templates() {
        if template.collections.is_empty() {
            continue;
        }
        let filters = match &template.scope {
            Scope::ClientRoute => crate::p2p_reconcile::policy::resolve_template_filters(
                template,
                crate::p2p_reconcile::policy::PairingDirection::ClientToRuntime,
                "did:key:z6MkPeerForFilterValidation",
                "did:key:z6MkSelfForFilterValidation",
            ),
            _ => crate::p2p_reconcile::templates::scope_filter(
                &template.scope,
                "did:key:z6MkSelfForFilterValidation",
            ),
        };
        match &template.scope {
            Scope::PerCollection(rules) => {
                let filter_collections =
                    filters.keys().map(String::as_str).collect::<BTreeSet<_>>();
                let scoped_collections = rules
                    .iter()
                    .map(|rule| rule.collection)
                    .collect::<BTreeSet<_>>();
                assert_eq!(
                    filter_collections, scoped_collections,
                    "per-collection template '{}' must filter every scoped collection",
                    template.id
                );
            }
            Scope::ClientRoute => assert!(!filters.is_empty()),
        }
        // Register the same collection set production installs: a client
        // route carries a direction-specific set, not the template's.
        let outbound_collections = match &template.scope {
            Scope::ClientRoute => crate::p2p_reconcile::policy::client_route_collections(
                crate::p2p_reconcile::policy::PairingDirection::ClientToRuntime,
            ),
            _ => template.collections,
        };
        local_admin
            .add_replicator(
                &remote_addresses,
                &outbound_collections
                    .iter()
                    .map(|c| (*c).to_string())
                    .collect::<Vec<_>>(),
                &filters,
            )
            .await
            .unwrap_or_else(|error| {
                panic!(
                    "template '{}' filter set rejected by add_replicator: {error:#}",
                    template.id
                )
            });
        if matches!(&template.scope, Scope::ClientRoute) {
            let returning = crate::p2p_reconcile::policy::resolve_template_filters(
                template,
                crate::p2p_reconcile::policy::PairingDirection::RuntimeToClient,
                "did:key:z6MkPeerForFilterValidation",
                "did:key:z6MkSelfForFilterValidation",
            );
            local_admin
                .add_replicator(
                    &remote_addresses,
                    &crate::p2p_reconcile::policy::client_route_collections(
                        crate::p2p_reconcile::policy::PairingDirection::RuntimeToClient,
                    )
                    .iter()
                    .map(|c| (*c).to_string())
                    .collect::<Vec<_>>(),
                    &returning,
                )
                .await
                .expect("client return route filters must pass replicator validation");
        }
    }

    let collection_name = gents_protocol::schemas::NODE_DIRECTORY_ENTRY_NAME.to_string();
    let expected_collection_id =
        collection_id(&local, gents_protocol::schemas::NODE_DIRECTORY_ENTRY_NAME);
    local_admin
        .add_replicator(
            &remote_addresses,
            std::slice::from_ref(&collection_name),
            &PairingFilters::default(),
        )
        .await
        .expect("add replicator");
    let replicators = local_admin
        .list_replicators()
        .await
        .expect("list replicators");
    assert!(
        replicators
            .iter()
            .any(|r| r.collections.contains(&expected_collection_id)),
        "replicators={replicators:?}"
    );

    local.shutdown().await.expect("node shutdown");
    remote.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn embedded_p2p_refuses_runtime_local_and_app_collections_before_transport() {
    let sender_test = runtime_test_node().await;
    let receiver_test = runtime_test_node().await;
    let sender = Arc::clone(&sender_test.node);
    let receiver = Arc::clone(&receiver_test.node);
    for node in [&sender, &receiver] {
        node.add_collection("type PacedDeliveryProbe { value: Int }")
            .await
            .unwrap();
    }
    let sender_admin = EmbeddedRemoteP2pAdmin::new(Arc::clone(&sender));
    let receiver_admin = EmbeddedRemoteP2pAdmin::new(Arc::clone(&receiver));
    let sender_addresses = wait_for_peer_info(&sender_admin).await;
    let receiver_addresses = wait_for_peer_info(&receiver_admin).await;
    sender_admin
        .connect(&receiver_addresses)
        .await
        .expect("connect sender to receiver");
    wait_for_active_peer(&sender_admin).await;
    wait_for_active_peer(&receiver_admin).await;

    let mut filters = PairingFilters::new();
    filters.insert(
        "AgentRequest".to_string(),
        equality_filter("requester_did", "did:key:coord"),
    );
    filters.insert(
        "AgentToolCall".to_string(),
        equality_filter("requester_did", "did:key:host"),
    );
    for (admin, peer_addresses, collections, applied_filters, expected) in [
        (
            &receiver_admin,
            &sender_addresses,
            vec!["AgentRequest".to_string(), "AgentToolCall".to_string()],
            &filters,
            "AgentRequest",
        ),
        (
            &sender_admin,
            &receiver_addresses,
            vec!["AgentRequest".to_string(), "AgentToolCall".to_string()],
            &filters,
            "AgentRequest",
        ),
        (
            &receiver_admin,
            &sender_addresses,
            vec!["FileInventoryRequest".to_string()],
            &PairingFilters::default(),
            "FileInventoryRequest",
        ),
        (
            &receiver_admin,
            &sender_addresses,
            vec!["PeerPairingApplied".to_string()],
            &PairingFilters::default(),
            "PeerPairingApplied",
        ),
    ] {
        let refused = admin
            .add_replicator(peer_addresses, &collections, applied_filters)
            .await;
        assert!(
            matches!(
                refused,
                Err(RemoteP2pAdminError::RuntimeLocalCollection(ref name)) if name == expected
            ),
            "{expected}: {refused:?}"
        );
    }

    let written = gents_store::config_client::ConfigAccess::write_local(
        &sender,
        "test.paced_delivery.seed",
        "mutation { create_PacedDeliveryProbe(input: [{value: 1}]) { _docID } }",
    )
    .await
    .unwrap();
    let probe_doc_id =
        gents_store::graphql::created_doc_id(&written, "PacedDeliveryProbe").unwrap();
    let peer_id = receiver.p2p().unwrap().local_peer_id().await.unwrap();
    for (collection, doc_id) in [
        ("ToolFileChange", "unselected-image".to_owned()),
        ("PacedDeliveryProbe", probe_doc_id),
    ] {
        let pushed = push_documents_to_peer(
            &sender,
            &peer_id,
            vec![P2pDocumentRequest {
                collection: collection.into(),
                doc_id,
            }],
        )
        .await;
        assert!(
            pushed.is_err(),
            "{collection} must be refused before P2P transport"
        );
    }
    for node in [&sender, &receiver] {
        assert!(gents_store::node_access::operations(node)
            .unwrap()
            .get_collections()
            .await
            .unwrap()
            .is_empty());
    }

    sender.shutdown().await.expect("node shutdown");
    receiver.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn runtime_writing_past_topic_limit_keeps_broadcasting_and_replicates_every_document() {
    use defra_node::defra_pinc::{generate_seed, PincAllowlistConfig};
    use defra_node::{spawn_pinc_hub, PincHubConfig};
    use gents_store::test_support::transport::{wait_for_connected_peer, wait_for_listen_addr};
    use gents_store::test_support::STALL_CEILING;

    const TOPIC_LIMIT: usize = 16;
    const DOC_COUNT: usize = 64;
    const PRIMARY_SCHEMA: &str = "type TopicBoundNote { seq: Int }";
    const LATER_SCHEMA: &str = "type TopicBoundLater { tag: String }";

    let hub_scope = gents_store::test_support::test_edge().scope();
    let mut hub_config = PincHubConfig::new(
        generate_seed().expect("hub seed"),
        SocketAddr::from(([127, 0, 0, 1], 0)),
    );
    hub_config.members = PincAllowlistConfig::AcceptAll;
    let (hub_ticket, _hub_handle, hub_task) = spawn_pinc_hub(hub_config, hub_scope.edge().clone())
        .await
        .expect("spawn pinc hub");

    let sender_dir = tempfile::tempdir().expect("sender tempdir");
    let receiver_dir = tempfile::tempdir().expect("receiver tempdir");

    let node_config = |dir: &std::path::Path| PincConfig {
        bind: SocketAddr::from(([127, 0, 0, 1], 0)),
        secret_key_path: Some(dir.join("p2p.key")),
        peer_key: defra_node::PeerKeySource::File,
        load_persisted_collections: false,
        max_topics: TOPIC_LIMIT,
        hubs: vec![hub_ticket.clone()],
        sync: defra_node::SyncTuning {
            publish_document_topics: crate::p2p::broadcast_policy::GENTS_BROADCAST_TOPIC_POLICY
                .publishes_document_topics(),
            ..Default::default()
        },
        ..Default::default()
    };

    let sender = Arc::new(
        EmbeddedNode::builder()
            .data_path(sender_dir.path())
            .with_pinc(node_config(sender_dir.path()))
            .build()
            .await
            .expect("sender node"),
    );
    let receiver = Arc::new(
        EmbeddedNode::builder()
            .data_path(receiver_dir.path())
            .with_pinc(node_config(receiver_dir.path()))
            .build()
            .await
            .expect("receiver node"),
    );

    for node in [&sender, &receiver] {
        node.add_collection(PRIMARY_SCHEMA)
            .await
            .expect("add TopicBoundNote");
    }

    let sender_addr = wait_for_listen_addr(&sender).await;
    let receiver_addr = wait_for_listen_addr(&receiver).await;
    let sender_p2p = gents_store::node_access::operations(&sender).expect("sender p2p");
    let receiver_p2p = gents_store::node_access::operations(&receiver).expect("receiver p2p");

    sender_p2p
        .connect_peer(&receiver_addr)
        .await
        .expect("connect sender to receiver");
    wait_for_connected_peer(&sender).await;
    wait_for_connected_peer(&receiver).await;

    let primary = vec!["TopicBoundNote".to_owned()];
    for p2p in [&sender_p2p, &receiver_p2p] {
        p2p.add_collections(primary.clone())
            .await
            .expect("subscribe TopicBoundNote");
    }
    receiver_p2p
        .add_replicator(
            primary.clone(),
            Some(&sender_addr),
            Default::default(),
            Vec::new(),
            None,
        )
        .await
        .expect("receiver admits sender");
    sender_p2p
        .add_replicator(
            primary,
            Some(&receiver_addr),
            Default::default(),
            Vec::new(),
            None,
        )
        .await
        .expect("sender replicates to receiver");

    let mut arrivals =
        gents_store::subscription_source::subscribe_collections(&receiver, ["TopicBoundNote"])
            .expect("subscribe receiver changes");

    for seq in 0..DOC_COUNT {
        let mutation =
            format!("mutation {{ create_TopicBoundNote(input: [{{seq: {seq}}}]) {{ _docID }} }}");
        gents_store::config_client::ConfigAccess::write_local(
            &sender,
            "test.topic_limit.create",
            &mutation,
        )
        .await
        .expect("create TopicBoundNote");
    }

    let count_primary = || async {
        let resp = gents_store::graphql::graphql_with_transaction_retry(
            &receiver,
            "{ TopicBoundNote { seq } }",
            "test.topic_limit.read_receiver",
        )
        .await
        .expect("query receiver");
        resp.data
            .as_ref()
            .and_then(|data| data["TopicBoundNote"].as_array())
            .map_or(0, Vec::len)
    };
    while count_primary().await < DOC_COUNT {
        nuclei::time::timeout(STALL_CEILING, arrivals.recv())
            .await
            .unwrap_or_else(|_| panic!("receiver stalled before receiving all {DOC_COUNT} docs"))
            .expect("change subscription open");
    }
    assert_eq!(count_primary().await, DOC_COUNT);

    let sender_status = crate::p2p::observability::observe_embedded_sync_status(&sender)
        .await
        .expect("sender sync status");
    assert_eq!(
        sender_status.broadcast_failed_total, 0,
        "writing {DOC_COUNT} docs past topic limit {TOPIC_LIMIT} must not fail broadcasts"
    );

    // Adding a brand-new collection AFTER writing 4x past the topic limit must
    // still have topic room and replicate cleanly.
    for node in [&sender, &receiver] {
        node.add_collection(LATER_SCHEMA)
            .await
            .expect("add TopicBoundLater");
    }
    let later = vec!["TopicBoundLater".to_owned()];
    for p2p in [&sender_p2p, &receiver_p2p] {
        p2p.add_collections(later.clone())
            .await
            .expect("subscribe TopicBoundLater");
    }
    receiver_p2p
        .add_replicator(
            later.clone(),
            Some(&sender_addr),
            Default::default(),
            Vec::new(),
            None,
        )
        .await
        .expect("receiver admits later collection");
    sender_p2p
        .add_replicator(
            later,
            Some(&receiver_addr),
            Default::default(),
            Vec::new(),
            None,
        )
        .await
        .expect("sender replicates later collection");

    let mut later_arrivals =
        gents_store::subscription_source::subscribe_collections(&receiver, ["TopicBoundLater"])
            .expect("subscribe later changes");
    gents_store::config_client::ConfigAccess::write_local(
        &sender,
        "test.topic_limit.create_later",
        r#"mutation { create_TopicBoundLater(input: [{tag: "after-burst"}]) { _docID } }"#,
    )
    .await
    .expect("create TopicBoundLater");

    let has_later = || async {
        let resp = gents_store::graphql::graphql_with_transaction_retry(
            &receiver,
            "{ TopicBoundLater { tag } }",
            "test.topic_limit.read_later",
        )
        .await
        .expect("query later");
        resp.data
            .as_ref()
            .and_then(|data| data["TopicBoundLater"].as_array())
            .is_some_and(|rows| rows.iter().any(|row| row["tag"] == "after-burst"))
    };
    while !has_later().await {
        nuclei::time::timeout(STALL_CEILING, later_arrivals.recv())
            .await
            .expect("receiver stalled waiting for post-burst collection")
            .expect("later change subscription open");
    }

    let sender_status_after = crate::p2p::observability::observe_embedded_sync_status(&sender)
        .await
        .expect("sender sync status after later collection");
    assert_eq!(sender_status_after.broadcast_failed_total, 0);

    sender.shutdown().await.expect("sender shutdown");
    receiver.shutdown().await.expect("receiver shutdown");
    hub_scope.close();
    let _ = hub_task.await;
}

#[nuclei::test]
async fn dropped_broadcast_triggers_catch_up_so_peer_receives_every_document() {
    use gents_store::test_support::transport::{wait_for_connected_peer, wait_for_listen_addr};
    use gents_store::test_support::STALL_CEILING;

    const SCHEMA: &str = "type CatchUpProbe { label: String }";
    let sender_dir = tempfile::tempdir().expect("sender tempdir");
    let receiver_dir = tempfile::tempdir().expect("receiver tempdir");

    // Park the normal replicator retry ladder for 1 hour so the missed document
    // cannot be delivered by the periodic retry loop; only `run_broadcast_catch_up`
    // resolving `collection_id -> "CatchUpProbe"` can deliver it during this test.
    let sender = Arc::new(
        EmbeddedNode::builder()
            .data_path(sender_dir.path())
            .with_pinc(PincConfig {
                bind: SocketAddr::from(([127, 0, 0, 1], 0)),
                secret_key_path: None,
                load_persisted_collections: false,
                sync: defra_node::SyncTuning {
                    replicator_retry_intervals: Some(vec![3600]),
                    publish_document_topics:
                        crate::p2p::broadcast_policy::GENTS_BROADCAST_TOPIC_POLICY
                            .publishes_document_topics(),
                    ..Default::default()
                },
                ..Default::default()
            })
            .build()
            .await
            .expect("sender node"),
    );
    let receiver = Arc::new(
        EmbeddedNode::builder()
            .data_path(receiver_dir.path())
            .with_pinc(PincConfig {
                bind: SocketAddr::from(([127, 0, 0, 1], 0)),
                secret_key_path: None,
                load_persisted_collections: false,
                sync: defra_node::SyncTuning {
                    publish_document_topics:
                        crate::p2p::broadcast_policy::GENTS_BROADCAST_TOPIC_POLICY
                            .publishes_document_topics(),
                    ..Default::default()
                },
                ..Default::default()
            })
            .build()
            .await
            .expect("receiver node"),
    );

    for node in [&sender, &receiver] {
        node.add_collection(SCHEMA).await.expect("add CatchUpProbe");
    }

    let sender_addr = wait_for_listen_addr(&sender).await;
    let receiver_addr = wait_for_listen_addr(&receiver).await;
    let sender_p2p = gents_store::node_access::operations(&sender).expect("sender p2p");
    let receiver_p2p = gents_store::node_access::operations(&receiver).expect("receiver p2p");

    sender_p2p
        .connect_peer(&receiver_addr)
        .await
        .expect("connect");
    wait_for_connected_peer(&sender).await;
    wait_for_connected_peer(&receiver).await;

    // Install sender replicator BEFORE receiver admits sender so the initial push
    // is refused and parked on the 1-hour retry ladder.
    let collections = vec!["CatchUpProbe".to_owned()];
    sender_p2p
        .add_replicator(
            collections.clone(),
            Some(&receiver_addr),
            Default::default(),
            Vec::new(),
            None,
        )
        .await
        .expect("sender installs replicator");

    let created = gents_store::config_client::ConfigAccess::write_local(
        &sender,
        "test.catch_up.create",
        r#"mutation { create_CatchUpProbe(input: [{label: "caught-up"}]) { _docID } }"#,
    )
    .await
    .expect("create CatchUpProbe");
    let doc_id = gents_store::graphql::created_doc_id(&created, "CatchUpProbe").expect("doc_id");

    // Wait until sender has recorded the failed initial push on its retry ladder.
    let wait_retry_marker = async {
        loop {
            let status = crate::p2p::observability::observe_embedded_sync_status(&sender)
                .await
                .expect("sender status");
            if status.push_retry_markers.document_markers > 0
                && status.push_retry_markers.scheduled_peers > 0
            {
                break;
            }
            nuclei::task::yield_now().await;
        }
    };
    nuclei::time::timeout(STALL_CEILING, wait_retry_marker)
        .await
        .expect("sender parked failed initial push on retry ladder");

    let read_labels = || async {
        let resp = gents_store::graphql::graphql_with_transaction_retry(
            &receiver,
            "{ CatchUpProbe { label } }",
            "test.catch_up.read_receiver",
        )
        .await
        .expect("query receiver");
        resp.data
            .as_ref()
            .and_then(|data| data["CatchUpProbe"].as_array())
            .map(|rows| {
                rows.iter()
                    .filter_map(|row| row["label"].as_str().map(str::to_owned))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    };
    assert!(
        read_labels().await.is_empty(),
        "receiver must not have the doc before catch-up"
    );

    // Now admit sender on receiver; sender's retry ladder remains parked for 1 hour.
    receiver_p2p
        .add_replicator(
            collections,
            Some(&sender_addr),
            Default::default(),
            Vec::new(),
            None,
        )
        .await
        .expect("receiver admits sender");

    let (ready_tx, ready_rx) = futures::channel::oneshot::channel();
    let cancel = nuclei::sync::CancellationToken::new();
    let catch_up_task = nuclei::spawn(
        crate::p2p::broadcast_policy::run_broadcast_catch_up_with_ready(
            sender.clone(),
            cancel.clone(),
            Some(ready_tx),
        ),
    );
    ready_rx.await.expect("catch-up subscription armed");

    let mut arrivals =
        gents_store::subscription_source::subscribe_collections(&receiver, ["CatchUpProbe"])
            .expect("subscribe receiver");
    let col_id = collection_id(&sender, "CatchUpProbe");
    assert_ne!(
        col_id, "CatchUpProbe",
        "event must carry a real DefraDB collection ID distinct from the collection name"
    );
    sender.database().event_bus().expect("event bus").publish(
        events::Message::p2p_broadcast_dropped(events::P2PBroadcastDroppedData {
            cid: Default::default(),
            doc_id,
            collection_id: col_id,
        }),
    );

    while !read_labels().await.iter().any(|label| label == "caught-up") {
        nuclei::time::timeout(STALL_CEILING, arrivals.recv())
            .await
            .expect("receiver stalled waiting for caught-up doc")
            .expect("change subscription open");
    }

    cancel.cancel();
    nuclei::time::timeout(STALL_CEILING, catch_up_task)
        .await
        .expect("catch-up task cancelled promptly");
    sender.shutdown().await.expect("sender shutdown");
    receiver.shutdown().await.expect("receiver shutdown");
}

#[nuclei::test]
async fn dropped_broadcast_catch_up_preserves_replicator_filters() {
    use defra_p2p_adapter::{ReplicationFilter, ReplicationFilters};
    use gents_store::test_support::transport::{wait_for_connected_peer, wait_for_listen_addr};
    use gents_store::test_support::STALL_CEILING;

    const SCHEMA: &str = "type CatchUpFiltered { scope: String @immutable label: String }";
    let sender_dir = tempfile::tempdir().expect("sender tempdir");
    let receiver_dir = tempfile::tempdir().expect("receiver tempdir");

    let sender = Arc::new(
        EmbeddedNode::builder()
            .data_path(sender_dir.path())
            .with_pinc(PincConfig {
                bind: SocketAddr::from(([127, 0, 0, 1], 0)),
                secret_key_path: None,
                load_persisted_collections: false,
                sync: defra_node::SyncTuning {
                    replicator_retry_intervals: Some(vec![3600]),
                    publish_document_topics:
                        crate::p2p::broadcast_policy::GENTS_BROADCAST_TOPIC_POLICY
                            .publishes_document_topics(),
                    ..Default::default()
                },
                ..Default::default()
            })
            .build()
            .await
            .expect("sender node"),
    );
    let receiver = Arc::new(
        EmbeddedNode::builder()
            .data_path(receiver_dir.path())
            .with_pinc(PincConfig {
                bind: SocketAddr::from(([127, 0, 0, 1], 0)),
                secret_key_path: None,
                load_persisted_collections: false,
                sync: defra_node::SyncTuning {
                    publish_document_topics:
                        crate::p2p::broadcast_policy::GENTS_BROADCAST_TOPIC_POLICY
                            .publishes_document_topics(),
                    ..Default::default()
                },
                ..Default::default()
            })
            .build()
            .await
            .expect("receiver node"),
    );

    for node in [&sender, &receiver] {
        node.add_collection(SCHEMA)
            .await
            .expect("add CatchUpFiltered");
    }

    let sender_addr = wait_for_listen_addr(&sender).await;
    let receiver_addr = wait_for_listen_addr(&receiver).await;
    let sender_p2p = gents_store::node_access::operations(&sender).expect("sender p2p");
    let receiver_p2p = gents_store::node_access::operations(&receiver).expect("receiver p2p");

    sender_p2p
        .connect_peer(&receiver_addr)
        .await
        .expect("connect");
    wait_for_connected_peer(&sender).await;
    wait_for_connected_peer(&receiver).await;

    let collections = vec!["CatchUpFiltered".to_owned()];
    let mut filters = ReplicationFilters::new();
    filters.insert(
        "CatchUpFiltered".to_owned(),
        ReplicationFilter::eq("scope", serde_json::json!("allowed")),
    );
    sender_p2p
        .add_replicator(
            collections.clone(),
            Some(&receiver_addr),
            filters,
            Vec::new(),
            None,
        )
        .await
        .expect("sender installs filtered replicator");

    let blocked_created = gents_store::config_client::ConfigAccess::write_local(
        &sender,
        "test.catch_up_filter.create_blocked",
        r#"mutation { create_CatchUpFiltered(input: [{scope: "blocked", label: "secret"}]) { _docID } }"#,
    )
    .await
    .expect("create blocked doc");
    let blocked_id =
        gents_store::graphql::created_doc_id(&blocked_created, "CatchUpFiltered").expect("id");

    let allowed_created = gents_store::config_client::ConfigAccess::write_local(
        &sender,
        "test.catch_up_filter.create_allowed",
        r#"mutation { create_CatchUpFiltered(input: [{scope: "allowed", label: "visible"}]) { _docID } }"#,
    )
    .await
    .expect("create allowed doc");
    let allowed_id =
        gents_store::graphql::created_doc_id(&allowed_created, "CatchUpFiltered").expect("id");

    let wait_retry_marker = async {
        loop {
            let status = crate::p2p::observability::observe_embedded_sync_status(&sender)
                .await
                .expect("sender status");
            if status.push_retry_markers.document_markers > 0
                && status.push_retry_markers.scheduled_peers > 0
            {
                break;
            }
            nuclei::task::yield_now().await;
        }
    };
    nuclei::time::timeout(STALL_CEILING, wait_retry_marker)
        .await
        .expect("sender parked failed initial filtered push on retry ladder");

    receiver_p2p
        .add_replicator(
            collections,
            Some(&sender_addr),
            Default::default(),
            Vec::new(),
            None,
        )
        .await
        .expect("receiver admits sender");

    let (ready_tx, ready_rx) = futures::channel::oneshot::channel();
    let cancel = nuclei::sync::CancellationToken::new();
    let catch_up_task = nuclei::spawn(
        crate::p2p::broadcast_policy::run_broadcast_catch_up_with_ready(
            sender.clone(),
            cancel.clone(),
            Some(ready_tx),
        ),
    );
    ready_rx.await.expect("catch-up subscription armed");

    let mut arrivals =
        gents_store::subscription_source::subscribe_collections(&receiver, ["CatchUpFiltered"])
            .expect("subscribe receiver");
    let col_id = collection_id(&sender, "CatchUpFiltered");
    let bus = sender.database().event_bus().expect("event bus");
    // Emit both blocked and allowed docs in the same drop burst: blocked must
    // be filtered out while allowed is delivered by catch-up.
    for doc_id in [blocked_id, allowed_id] {
        bus.publish(events::Message::p2p_broadcast_dropped(
            events::P2PBroadcastDroppedData {
                cid: Default::default(),
                doc_id,
                collection_id: col_id.clone(),
            },
        ));
    }

    let read_labels = || async {
        let resp = gents_store::graphql::graphql_with_transaction_retry(
            &receiver,
            "{ CatchUpFiltered { scope label } }",
            "test.catch_up_filter.read_receiver",
        )
        .await
        .expect("query receiver");
        resp.data
            .as_ref()
            .and_then(|data| data["CatchUpFiltered"].as_array())
            .map(|rows| {
                rows.iter()
                    .filter_map(|row| row["label"].as_str().map(str::to_owned))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    };
    while !read_labels().await.iter().any(|label| label == "visible") {
        nuclei::time::timeout(STALL_CEILING, arrivals.recv())
            .await
            .expect("receiver stalled waiting for allowed caught-up doc")
            .expect("change subscription open");
    }
    assert_eq!(
        read_labels().await,
        vec!["visible".to_owned()],
        "catch-up must never push a document outside the replicator's filter"
    );

    cancel.cancel();
    nuclei::time::timeout(STALL_CEILING, catch_up_task)
        .await
        .expect("catch-up task cancelled promptly");
    sender.shutdown().await.expect("sender shutdown");
    receiver.shutdown().await.expect("receiver shutdown");
}
