use gents_p2p::p2p_reconcile::{EmbeddedRemoteP2pAdmin, PairingFilters, RemoteP2pAdmin};
use gents_protocol::document_query::{fields, Create, Input, Rendered, Selection};
use gents_protocol::schemas::{QUESTION_ANSWER_NAME, QUESTION_NAME};
use gents_store::config_client::{ConfigAccess, NodePermission};
use gents_store::identity::{KeyIdentity, NodeIdentity};
use gents_store::node_scope::ContextCalls as _;
use std::{sync::Arc, time::Duration};

async fn node(identity: Arc<KeyIdentity>, directory: &std::path::Path) -> Arc<defra_node::Node> {
    let node = Arc::new(
        defra_node::Node::builder()
            .enable_signing()
            .data_path(directory)
            .with_node_identity_did(identity.did())
            .with_node_acp_enabled()
            .with_document_projector(
                gents_store::local::document_projector(
                    identity.clone(),
                    std::sync::Arc::new(gents_tools::surface::ToolCeiling::meta_only()),
                    gents_protocol::schemas::HomePolicyIds::node_store(),
                )
                .unwrap(),
            )
            .with_pinc(gents_store::test_support::transport::test_p2p_config(
                &Default::default(),
                directory,
            ))
            .build()
            .await
            .unwrap(),
    );
    gents_store::schema::ensure_runtime_schemas(&node)
        .await
        .unwrap();
    node
}

const NOW: &str = "2026-12-16T00:00:00Z";

fn by_doc_id(collection: &str, doc_id: &str) -> String {
    let doc = gents_store::graphql::escape_graphql_string(doc_id);
    format!("{{ {collection}(filter: {{_docID: {{_eq: \"{doc}\"}}}}) {{ _docID _version {{ cid }} }} }}")
}

async fn rows(access: &ConfigAccess, collection: &str, doc_id: &str) -> usize {
    access
        .execute(&by_doc_id(collection, doc_id))
        .await
        .unwrap()["data"][collection]
        .as_array()
        .unwrap()
        .len()
}

fn asked(node_did: &str, asker_did: &str, recipient_did: &str) -> Rendered {
    use fields::question as field;
    Create::new(
        Input::new()
            .set(field::QUESTION_KEY, "p2p-question")
            .set(field::NODE_DID, node_did)
            .set(field::ASKER_DID, asker_did)
            .set(field::ADDRESSEE_DID, recipient_did)
            .set(field::STATUS, "open")
            .set(field::TITLE, "Private plan")
            .set(
                field::QUESTION,
                serde_json::json!({"prompt": "Which plan?", "options": [
                    {"id": "small", "label": "Small"},
                    {"id": "large", "label": "Large"}
                ]})
                .to_string(),
            )
            .set(field::CREATED_AT, NOW)
            .set(field::UPDATED_AT, NOW),
    )
    .returning(Selection::doc_id())
    .render()
}

fn answered(question_doc_id: &str, recipient_did: &str) -> Rendered {
    use fields::question_answer as field;
    Create::new(
        Input::new()
            .set(field::QUESTION_ID, question_doc_id)
            .set(field::QUESTION_DOC_ID, question_doc_id)
            .set(field::ANSWERER_DID, recipient_did)
            .set(field::ANSWER, r#"{"option_ids":["small"]}"#)
            .set(field::QUESTION_HASH, "hash")
            .set(field::REPLY_REQUEST_DOC_ID, "reply")
            .set(field::CREATED_AT, NOW),
    )
    .returning(Selection::doc_id())
    .render()
}

async fn recipient_access_and_unrelated_exact_peer_pull(collection: &'static str) {
    let keys = tempfile::tempdir().unwrap();
    let source_key =
        Arc::new(KeyIdentity::load_or_create(keys.path().join("source.key"), None).unwrap());
    let recipient = KeyIdentity::load_or_create(keys.path().join("recipient.key"), None).unwrap();
    let outsider =
        Arc::new(KeyIdentity::load_or_create(keys.path().join("outsider.key"), None).unwrap());
    let source_dir = tempfile::tempdir().unwrap();
    let receiver_dir = tempfile::tempdir().unwrap();
    let source = node(source_key.clone(), source_dir.path()).await;
    let receiver = node(outsider.clone(), receiver_dir.path()).await;
    let binding = gents_store::identity::provision_agent_identity(source_key.as_ref()).unwrap();
    let agent =
        gents_store::identity::resolve_agent_identity(source_key.as_ref(), &binding).unwrap();
    let admin = ConfigAccess::local_as(source.clone(), source_key.did().parse().unwrap());
    for actor in [agent.did(), recipient.did(), outsider.did()] {
        for permission in [
            NodePermission::DocumentRead,
            NodePermission::DocumentUpdate,
            NodePermission::DacRelationAdd,
            NodePermission::CollectionGet,
        ] {
            admin
                .grant_node_permission(&actor.parse().unwrap(), permission)
                .await
                .unwrap();
        }
    }
    let access = ConfigAccess::local_managed_agent(
        source.clone(),
        agent.did().parse().unwrap(),
        agent.as_ref(),
    )
    .unwrap();
    let ask_mutation = asked(source_key.did(), agent.did(), recipient.did());
    let recipient_did: identity::Did = recipient.did().parse().unwrap();
    let doc_id = access
        .transact_write("test.question.p2p", |txn| {
            let ask_mutation = &ask_mutation;
            let recipient_did = &recipient_did;
            Box::pin(async move {
                let value = txn.run(ask_mutation).await?;
                let question_doc = gents_store::graphql::created_doc_id(&value, QUESTION_NAME)?;
                let doc = if collection == QUESTION_NAME {
                    question_doc
                } else {
                    let answer_mutation = answered(&question_doc, recipient_did.as_str());
                    let answer_value = txn.run(&answer_mutation).await?;
                    gents_store::graphql::created_doc_id(&answer_value, QUESTION_ANSWER_NAME)?
                };
                txn.add_actor_relationship(collection, &doc, "recipient", recipient_did)
                    .await?;
                Ok::<_, anyhow::Error>(doc)
            })
        })
        .await
        .unwrap();
    let owned = access
        .execute(&by_doc_id(collection, &doc_id))
        .await
        .unwrap();
    let cid = owned["data"][collection][0]["_version"][0]["cid"]
        .as_str()
        .unwrap();
    assert_eq!(
        gents_store::test_support::verified_block_signer_as(&source, agent.did(), cid).await,
        agent.did()
    );
    let reader = ConfigAccess::local_as(source.clone(), recipient.did().parse().unwrap());
    assert_eq!(rows(&reader, collection, &doc_id).await, 1);
    let bystander = ConfigAccess::local_as(source.clone(), outsider.did().parse().unwrap());
    assert_eq!(
        rows(&bystander, collection, &doc_id).await,
        0,
        "a signer with no relation read {collection}"
    );

    for store in [&source, &receiver] {
        store
            .add_collection("type QuestionPublicProbe { label: String }")
            .await
            .unwrap();
    }
    let public = admin
        .write(
            "test.question.public_probe",
            r#"mutation { create_QuestionPublicProbe(input: {label: "probe"}) { _docID } }"#,
        )
        .await
        .unwrap();
    let public_id = gents_store::graphql::created_doc_id(&public, "QuestionPublicProbe").unwrap();
    let source_admin = EmbeddedRemoteP2pAdmin::new(source.clone());
    let receiver_admin = EmbeddedRemoteP2pAdmin::new(receiver.clone());
    let (_, source_address) =
        gents_p2p::test_support::enrollment::wait_for_peer_identity(&source).await;
    let (_, receiver_address) =
        gents_p2p::test_support::enrollment::wait_for_peer_identity(&receiver).await;
    receiver_admin.connect(&[source_address]).await.unwrap();
    gents_store::test_support::transport::wait_for_connected_peer(&receiver).await;
    source_admin
        .add_replicator(
            &[receiver_address],
            &["QuestionPublicProbe".into()],
            &PairingFilters::default(),
        )
        .await
        .unwrap();
    gents_store::node_access::operations(&receiver)
        .unwrap()
        .sync_documents(
            "QuestionPublicProbe",
            vec![public_id.clone()],
            Some(Duration::from_secs(5)),
        )
        .await
        .unwrap();
    let peer = ConfigAccess::local_as(receiver.clone(), outsider.did().parse().unwrap());
    assert_eq!(rows(&peer, "QuestionPublicProbe", &public_id).await, 1);
    let pull = gents_store::node_access::operations(&receiver)
        .unwrap()
        .sync_documents(
            collection,
            vec![doc_id.clone()],
            Some(Duration::from_secs(5)),
        )
        .await;
    assert_eq!(
        rows(&peer, collection, &doc_id).await,
        0,
        "unrelated peer saw {collection} row: {pull:?}"
    );
    assert!(
        receiver
            .authorized_signed_block_bytes_by(cid, agent.did())
            .await
            .is_err(),
        "unrelated peer obtained {collection} block: {pull:?}"
    );
    source.shutdown().await.unwrap();
    receiver.shutdown().await.unwrap();
}

#[nuclei::test]
async fn question_recipient_access_and_unrelated_exact_peer_pull() {
    recipient_access_and_unrelated_exact_peer_pull(QUESTION_NAME).await;
}

#[nuclei::test]
async fn question_answer_recipient_access_and_unrelated_exact_peer_pull() {
    recipient_access_and_unrelated_exact_peer_pull(QUESTION_ANSWER_NAME).await;
}
