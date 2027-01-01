//! Two devices exchange document keys directly or through their account's hub.

use std::net::{Ipv4Addr, SocketAddr};

use defra_node::Node;
use gents_store::local::document_acp::{DevicePart, HomeDevice};
use gents_store::test_support::found_on_node;

use super::{device_peer_id, node_hubs, run_device_hub, DeviceHubError, MAX_HUBS};
use gents_store::test_support::transport::{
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
        peer_address: None,
        peer_address_written: None,
        node_document: None,
        replaced: Vec::new(),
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
        DeviceHubError::Start(p2p::error::Error::Transport("bind".into()).into()).to_string(),
        DeviceHubError::LegacyPeerKey(std::path::PathBuf::from("/tmp/p2p-secret-key")).to_string(),
        DeviceHubError::InspectKey(std::io::Error::other("io")).to_string(),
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
        .is_some_and(|notes| {
            notes
                .iter()
                .any(|note| note["name"] == "classified" && note["age"] == 7)
        })
}

/// The two devices, both naming `hubs`, with `laptop`'s encrypted document
/// written and replicating one way to `phone`.
struct Exchange {
    _directory: tempfile::TempDir,
    laptop: Node,
    phone: Node,
}

impl Exchange {
    async fn start(directory: tempfile::TempDir, hubs: Vec<String>) -> Self {
        let laptop = device_node(&directory.path().join("laptop"), hubs.clone()).await;
        let phone = device_node(&directory.path().join("phone"), hubs).await;
        for node in [&laptop, &phone] {
            node.add_collection(SCHEMA).await.expect("schema");
        }
        replicate_one_way(&laptop, &phone).await;
        Self {
            _directory: directory,
            laptop,
            phone,
        }
    }

    async fn verify_exchange(self) {
        let response = self
            .laptop
            .execute(r#"mutation { create_SecretNote(encrypt: true, input: {name: "classified", age: 7}) { _docID } }"#)
            .await;
        assert!(response.errors.is_empty(), "{:?}", response.errors);
        assert!(
            decrypted(&self.laptop).await,
            "the writer reads its own document"
        );
        found_on_node(
            &self.phone,
            "the phone reads the laptop's encrypted document",
            async || decrypted(&self.phone).await.then_some(()),
        )
        .await;
        self.laptop.shutdown().await.expect("laptop stops");
        self.phone.shutdown().await.expect("phone stops");
    }
}

#[nuclei::test(threads = 4)]
async fn two_devices_exchange_document_keys_through_the_always_on_devices_hub() {
    let directory = tempfile::tempdir().expect("tempdir");
    let edge = gents_store::test_support::test_edge();
    let members = {
        let mut members = Vec::new();
        for device in ["laptop", "phone"] {
            let path = directory.path().join(device);
            std::fs::create_dir(&path).expect("device directory");
            members.push(
                device_peer_id(&edge, &path.join("p2p.key"))
                    .await
                    .expect("device key"),
            );
        }
        members
    };
    let hub = run_device_hub(
        &edge,
        &directory.path().join("hub.key"),
        loopback(),
        members.clone(),
    )
    .await
    .expect("the desktop runs its hub");
    let again = run_device_hub(
        &edge,
        &directory.path().join("hub.key"),
        loopback(),
        members,
    )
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

    Exchange::start(directory, hubs)
        .await
        .verify_exchange()
        .await;
}

#[nuclei::test(threads = 4)]
async fn directly_connected_devices_exchange_document_keys_without_a_hub() {
    Exchange::start(tempfile::tempdir().expect("tempdir"), Vec::new())
        .await
        .verify_exchange()
        .await;
}

#[nuclei::test(threads = 2)]
async fn stopping_a_hub_closes_its_scope_and_finishes_its_task() {
    let directory = tempfile::tempdir().expect("tempdir");
    let key = directory.path().join("hub.key");
    let edge = gents_store::test_support::test_edge();
    let hub = run_device_hub(&edge, &key, loopback(), [])
        .await
        .expect("first hub");
    assert!(hub.is_running(), "newly started hub should be running");
    hub.stop().await;
}

#[nuclei::test(threads = 4)]
async fn a_running_hub_admits_a_new_member_and_revokes_it_on_removal() -> anyhow::Result<()> {
    use defra_node::defra_pinc::{
        peer_id_from_seeds, spawn_endpoint, PeerSeeds, PincEndpointConfig,
    };
    use p2p::topics::DefraTopic;
    use p2p::transport::P2PTransport;
    let directory = tempfile::tempdir()?;
    let edge = gents_store::test_support::test_edge();
    let mut hub = run_device_hub(&edge, &directory.path().join("hub.key"), loopback(), []).await?;
    let ticket = hub.ticket().to_owned();
    let seeds = PeerSeeds::generate()?;
    let member = peer_id_from_seeds(&seeds)?.as_str().to_owned();
    hub.refresh([member.clone()]).await?;
    assert_eq!(hub.ticket(), ticket);
    let scope = edge.scope();
    let mut config = PincEndpointConfig::new(seeds, loopback());
    config.hubs = vec![ticket.clone()];
    let (transport, _, _, task) = spawn_endpoint(config, scope.edge().clone()).await?;
    assert!(transport.subscribe(DefraTopic::collection("first")).await?);
    hub.refresh([]).await?;
    assert_eq!(hub.ticket(), ticket);
    assert!(transport
        .subscribe(DefraTopic::collection("after-removal"))
        .await
        .is_err());
    scope.close();
    task.await?;
    hub.stop().await;
    Ok(())
}

#[nuclei::test(threads = 2)]
async fn legacy_32_byte_peer_key_is_refused_and_left_untouched() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let key = directory.path().join("p2p-secret-key");
    let original = [0x5a_u8; 32];
    std::fs::write(&key, original)?;
    let edge = gents_store::test_support::test_edge();

    let peer_error = device_peer_id(&edge, &key)
        .await
        .expect_err("legacy 32-byte key must be refused");
    assert!(
        matches!(peer_error, DeviceHubError::LegacyPeerKey(ref path) if path == &key),
        "{peer_error:?}"
    );

    let hub_error = run_device_hub(&edge, &key, loopback(), [])
        .await
        .expect_err("legacy 32-byte hub key must be refused");
    assert!(
        matches!(hub_error, DeviceHubError::LegacyPeerKey(ref path) if path == &key),
        "{hub_error:?}"
    );

    assert_eq!(std::fs::read(&key)?, original);
    assert!(
        !directory.path().join("p2p-secret-key.lock").exists(),
        "refusal must not create a lock file"
    );
    Ok(())
}
