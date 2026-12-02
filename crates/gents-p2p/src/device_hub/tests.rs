//! Two devices of an account that name only the hub a third, always-on
//! device lists complete the key exchange of an encrypted document through
//! it.

use std::net::{Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

use defra_node::Node;
use gents_store::local::document_acp::{DevicePart, HomeDevice};

use super::{node_hubs, run_device_hub, DeviceHubError, MAX_HUBS};
use crate::test_support::transport::{
    test_p2p_config, wait_for_connected_peer, wait_for_listen_addr, TestP2pAdmission,
};

const SCHEMA: &str = "type SecretNote { name: String age: Int }";

fn loopback() -> SocketAddr {
    SocketAddr::from((Ipv4Addr::LOCALHOST, 0))
}

fn device(port: u16, part: DevicePart, hub: Option<&str>) -> HomeDevice {
    HomeDevice {
        key: format!("{port:064x}"),
        address: SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
        node: format!("did:key:z6Mk{port}"),
        part,
        hub: hub.map(str::to_owned),
    }
}

#[test]
fn a_configured_hub_replaces_the_listed_ones() {
    let listed: Vec<String> = (0..6).map(|n| format!("hub{n}@127.0.0.1:9{n}")).collect();
    let mut twice = listed.clone();
    twice.insert(1, listed[0].clone());
    assert_eq!(node_hubs(&[], &twice), listed[..MAX_HUBS].to_vec());
    let configured = vec!["manual@127.0.0.1:1".to_owned()];
    assert_eq!(node_hubs(&configured, &listed), configured);
    assert!(node_hubs(&[], &[]).is_empty());
}

#[test]
fn what_a_person_reads_names_no_internals() {
    for text in [
        DeviceHubError::Runtime(edge::EdgeError::Closed).to_string(),
        DeviceHubError::Start(p2p::error::Error::Transport("bind".into())).to_string(),
    ] {
        let lowered = text.to_lowercase();
        for internal in ["vera", "defradb", "pinc", "hub", "edge"] {
            assert!(
                !lowered
                    .split(|c: char| !c.is_alphanumeric())
                    .any(|word| word == internal),
                "{text:?} names {internal:?}"
            );
        }
    }
}

async fn device_node(directory: &std::path::Path, hubs: Vec<String>) -> Node {
    let mut config = test_p2p_config(&TestP2pAdmission::default(), directory);
    config.load_persisted_collections = false;
    config.hubs = hubs;
    Node::builder()
        .with_pinc(config)
        .build()
        .await
        .expect("device node")
}

async fn replicate_one_way(sender: &Node, receiver: &Node) {
    let (sender_addr, receiver_addr) = (
        wait_for_listen_addr(sender).await,
        wait_for_listen_addr(receiver).await,
    );
    let (sender_p2p, receiver_p2p) = (
        sender.p2p().expect("sender P2P"),
        receiver.p2p().expect("receiver P2P"),
    );
    sender_p2p
        .connect_peer(&receiver_addr)
        .await
        .expect("connect");
    wait_for_connected_peer(sender).await;
    wait_for_connected_peer(receiver).await;
    let collections = vec!["SecretNote".to_owned()];
    for p2p in [&sender_p2p, &receiver_p2p] {
        p2p.add_collections(collections.clone())
            .await
            .expect("collections");
    }
    receiver_p2p
        .add_replicator(
            collections.clone(),
            Some(&sender_addr),
            Default::default(),
            Vec::new(),
            None,
        )
        .await
        .expect("receiver admits the sender");
    sender_p2p
        .add_replicator(
            collections,
            Some(&receiver_addr),
            Default::default(),
            Vec::new(),
            None,
        )
        .await
        .expect("sender replicates");
}

async fn decrypted(node: &Node) -> bool {
    let response = node.execute("query { SecretNote { name age } }").await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    response
        .data
        .as_ref()
        .and_then(|data| data["SecretNote"].as_array())
        .and_then(|notes| notes.first())
        .is_some_and(|note| note["name"] == "classified" && note["age"] == 7)
}

/// Whether `phone` reads the encrypted document `laptop` writes within
/// `patience`, both naming `hubs`.
async fn exchanges_keys(hubs: Vec<String>, patience: Duration) -> bool {
    let directory = tempfile::tempdir().expect("tempdir");
    let laptop = device_node(&directory.path().join("laptop"), hubs.clone()).await;
    let phone = device_node(&directory.path().join("phone"), hubs).await;
    for node in [&laptop, &phone] {
        node.add_collection(SCHEMA).await.expect("schema");
    }
    replicate_one_way(&laptop, &phone).await;
    let response = laptop
        .execute(r#"mutation { create_SecretNote(encrypt: true, input: {name: "classified", age: 7}) { _docID } }"#)
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    assert!(
        decrypted(&laptop).await,
        "the writer reads its own document"
    );

    let deadline = Instant::now() + patience;
    let mut read = decrypted(&phone).await;
    while !read && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(200)).await;
        read = decrypted(&phone).await;
    }
    laptop.shutdown().await.expect("laptop stops");
    phone.shutdown().await.expect("phone stops");
    read
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_devices_exchange_document_keys_through_the_always_on_devices_hub() {
    let directory = tempfile::tempdir().expect("tempdir");
    let hub = run_device_hub(&directory.path().join("hub.key"), loopback())
        .await
        .expect("the desktop runs its hub");
    let again = run_device_hub(&directory.path().join("hub.key"), loopback())
        .await
        .expect("a second hub under the same key");
    assert_eq!(
        hub.ticket().split_once('@').map(|(peer, _)| peer),
        again.ticket().split_once('@').map(|(peer, _)| peer),
        "the hub keeps its key across starts"
    );
    drop(again);

    let listed = [
        device(4000, DevicePart::Active, None),
        device(4001, DevicePart::Backup, Some(hub.ticket())),
        device(4002, DevicePart::Backup, None),
    ]
    .into_iter()
    .filter_map(|device| device.hub)
    .collect::<Vec<_>>();
    let hubs = node_hubs(&[], &listed);
    assert_eq!(hubs, vec![hub.ticket().to_owned()]);

    assert!(
        exchanges_keys(hubs, Duration::from_secs(20)).await,
        "the phone never read the laptop's encrypted document"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn without_a_hub_two_devices_exchange_no_document_keys() {
    assert!(
        !exchanges_keys(Vec::new(), Duration::from_secs(8)).await,
        "the phone read the laptop's encrypted document without a hub"
    );
}
