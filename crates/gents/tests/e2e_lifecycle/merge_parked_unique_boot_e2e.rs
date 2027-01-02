//! External premises: DefraDB's merge path keeps the unique-index entry for
//! the lexicographically smallest docID and persists the loser unindexed.

use std::sync::Arc;
use std::time::Duration;

use gents::defra_node::Node as EmbeddedNode;
use gents_p2p::p2p_reconcile::{EmbeddedRemoteP2pAdmin, PairingFilters, RemoteP2pAdmin};
use gents_store::graphql::escape_graphql_string;

use crate::support::{publish_enrollment_request_to, test_p2p_db};
use gents_store::test_support::snapshot_reader::SnapshotReader;
use gents_store::test_support::transport::{wait_for_connected_peer, wait_for_listen_addr};
use gents_store::test_support::{TestStore, STALL_CEILING};

const CONFLICT_REQUEST: &str = "984-conflicting-request";

async fn create_request(
    node: &std::sync::Arc<EmbeddedNode>,
    reader: &TestStore,
    ticket: &str,
) -> String {
    let doc =
        publish_enrollment_request_to(node, reader.node_identity.did(), CONFLICT_REQUEST, ticket)
            .await;
    assert_eq!(
        indexed_request_doc_ids(node).await,
        vec![doc.clone()],
        "freshly created request must be indexed"
    );
    doc
}

async fn indexed_request_doc_ids(node: &std::sync::Arc<EmbeddedNode>) -> Vec<String> {
    let request_id = escape_graphql_string(CONFLICT_REQUEST);
    let resp = gents_store::graphql::graphql_with_transaction_retry(
        node,
        &format!(
            r#"{{ NetworkEnrollmentRequest(filter: {{ request_id: {{ _eq: "{request_id}" }} }}) {{ _docID }} }}"#
        ),
        "test.p2p_observation",
    )
    .await
    .expect("P2P document access");
    scan_request_doc_ids(&resp)
}

fn scan_request_doc_ids(resp: &gents::defra_node::QueryResponse) -> Vec<String> {
    assert!(!resp.has_errors(), "scan failed: {:?}", resp.errors);
    resp.data
        .as_ref()
        .and_then(|d| d.get("NetworkEnrollmentRequest"))
        .and_then(|rows| rows.as_array())
        .map(|rows| {
            rows.iter()
                .filter_map(|r| r.get("_docID").and_then(|v| v.as_str()))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

async fn scan_requests(node: &std::sync::Arc<EmbeddedNode>) -> Vec<String> {
    let resp = gents_store::graphql::graphql_with_transaction_retry(
        node,
        r#"{ NetworkEnrollmentRequest { _docID request_id candidate_ticket } }"#,
        "test.p2p_observation",
    )
    .await
    .expect("P2P document access");
    scan_request_doc_ids(&resp)
}

async fn install_replicator(sender: &Arc<EmbeddedNode>, receiver: &Arc<EmbeddedNode>) {
    let receiver_addr = wait_for_listen_addr(receiver).await;
    let sender_addr = wait_for_listen_addr(sender).await;
    let collections = vec!["NetworkEnrollmentRequest".to_string()];

    // Transport administration runs as each Node's own identity.
    let sender_p2p = gents_store::node_access::operations(sender).expect("sender p2p");
    let receiver_p2p = gents_store::node_access::operations(receiver).expect("receiver p2p");
    sender_p2p
        .connect_peer(&receiver_addr)
        .await
        .expect("connect sender to receiver");
    wait_for_connected_peer(sender).await;
    wait_for_connected_peer(receiver).await;

    sender_p2p
        .add_collections(collections.clone())
        .await
        .expect("sender p2p collections");
    receiver_p2p
        .add_collections(collections.clone())
        .await
        .expect("receiver p2p collections");
    receiver_p2p
        .add_replicator(
            collections.clone(),
            Some(&sender_addr),
            Default::default(),
            Vec::new(),
            None,
        )
        .await
        .expect("authorize sender as receiver-side replicator");

    let sender_admin = EmbeddedRemoteP2pAdmin::new(Arc::clone(sender));
    sender_admin
        .add_replicator(&[receiver_addr], &collections, &PairingFilters::new())
        .await
        .expect("install sender to receiver replicator");
}

#[nuclei::test(threads = 4)]
async fn merge_parked_unique_conflict_does_not_brick_boot() {
    let mut home = test_p2p_db("984-home").await;
    let client = test_p2p_db("984-client").await;

    let home_doc = create_request(&home.node, &client, "/ip4/127.0.0.1/tcp/4001").await;
    let client_doc = create_request(&client.node, &home, "/ip4/127.0.0.1/tcp/4002").await;
    assert_ne!(home_doc, client_doc, "conflict requires distinct docIDs");

    install_replicator(&client.node, &home.node).await;

    let mut changes = home
        .node
        .subscribe_changes("NetworkEnrollmentRequest")
        .await;
    loop {
        let docs = scan_requests(&home.node).await;
        if docs.len() == 2 {
            break;
        }
        if nuclei::time::timeout(STALL_CEILING, changes.recv())
            .await
            .is_err()
        {
            panic!("home never persisted the conflicting request; NetworkEnrollmentRequest stalled for {STALL_CEILING:?}; scan={docs:?}");
        }
    }

    let winner = std::cmp::min(home_doc.clone(), client_doc.clone());
    assert_eq!(
        indexed_request_doc_ids(&home.node).await,
        vec![winner.clone()],
        "unique index must resolve to the deterministic winner"
    );

    client.node.shutdown().await.expect("node shutdown");

    drop(changes);
    nuclei::time::timeout(Duration::from_secs(90), home.node.shutdown())
        .await
        .expect("node shutdown deadline")
        .expect("node shutdown");
    nuclei::time::timeout(Duration::from_secs(90), home.simulate_process_crash())
        .await
        .expect("reopen deadline")
        .expect("boot after a merge-parked unique-index conflict");

    gents_store::schema::ensure_runtime_schemas(&home.node)
        .await
        .expect("ensure runtime schemas after boot");

    let mut docs = scan_requests(&home.node).await;
    docs.sort();
    let mut expected = vec![home_doc, client_doc];
    expected.sort();
    assert_eq!(docs, expected, "parked doc must survive boot");
    assert_eq!(
        indexed_request_doc_ids(&home.node).await,
        vec![winner],
        "boot must not flip the deterministic winner"
    );
}
