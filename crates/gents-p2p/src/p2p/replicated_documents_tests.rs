use std::sync::Arc;

use gents_store::config_client::ConfigAccess;
use gents_store::node_extension::Extensions;
use gents_store::test_support::transport::{
    test_p2p_config, wait_for_listen_addr, TestP2pAdmission,
};
use gents_store::test_support::{rows_when, TestStore};

const NOTE: &str = "type ReplicatedNote { text: String }";

fn node_access(store: &TestStore) -> ConfigAccess {
    let node = identity::Did::new(store.node.node_identity_did().unwrap()).unwrap();
    ConfigAccess::local_as(store.node.clone(), node)
}

async fn peer(name: &str) -> TestStore {
    let store = TestStore::start_configured(
        name,
        Extensions::none(),
        Arc::new(|home, builder| {
            builder.with_pinc(test_p2p_config(&TestP2pAdmission::default(), home))
        }),
    )
    .await;
    store.node.add_collection(NOTE).await.unwrap();
    store
}

/// A home keeps a peer's documents only in replicated and application
/// collections: application notes arrive and a session message does not.
#[nuclei::test]
async fn a_message_another_peer_sends_is_not_kept() -> anyhow::Result<()> {
    let home = peer("replicated-documents-home").await;
    let sender = peer("replicated-documents-sender").await;
    let node_did = home.node.node_identity_did().unwrap().to_owned();
    let session = gents_store::test_support::bare_session(&sender.node, &node_did, "session").await;
    gents_store::node_access::operations(&sender.node)
        .unwrap()
        .add_replicator(
            vec!["AgentMessage".into(), "ReplicatedNote".into()],
            Some(&wait_for_listen_addr(&home.node).await),
            Default::default(),
            Vec::new(),
            None,
        )
        .await?;
    let access = node_access(&sender);
    let filed = access
        .write(
            "test.replicated_message",
            &format!(
                r#"mutation {{ create_AgentMessage(input: {{ _filed_underID: "{session}", session_id: "session", node_did: "{node_did}", message_key: "replicated", sequence: 0 }}) {{ _docID }} }}"#
            ),
        )
        .await?;
    gents_store::graphql::created_doc_id(&filed, "AgentMessage")?;

    for note in 0.. {
        access
            .write(
                "test.replicated_note",
                &format!(
                    r#"mutation {{ create_ReplicatedNote(input: {{ text: "note-{note}" }}) {{ _docID }} }}"#
                ),
            )
            .await?;
        rows_when(
            &home.node,
            "ReplicatedNote",
            "{ ReplicatedNote { text } }",
            |data| {
                data["ReplicatedNote"]
                    .as_array()
                    .is_some_and(|rows| rows.len() > note)
            },
        )
        .await;
        let refusals = super::observability::observe_embedded_sync_status(&home.node)
            .await?
            .receive_gate_refusals;
        if refusals > 0 {
            break;
        }
    }
    let kept = node_access(&home)
        .execute("{ AgentMessage { _docID } }")
        .await?;
    assert_eq!(kept["data"]["AgentMessage"], serde_json::json!([]));
    sender.node.shutdown().await?;
    home.node.shutdown().await?;
    Ok(())
}
