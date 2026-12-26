//! Run against the Vera fixture that drives validator committee rotation.
//! Set `GENTS_VERA_ROTATION_FIXTURE` to a fresh directory with `deployment.json`.
//! The test creates both homes and a private worker journal there. It writes
//! `reader-device.bin` and `classical.bin` before publishing the enrollment as
//! `ready`. The fixture then sends the certified enrollment height as eight
//! big-endian bytes on stdin. Discard the directory after the run.

use std::io::Read as _;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use acp::RemotePolicies as _;
use defra_node::Node;
use events::EventName;
use serde::Deserialize;

use crate::identity::{KeyIdentity, NodeIdentity};
use crate::local::document_acp::{
    check_started, configure, configure_fresh, embedded_vera::WorkerKeyring, record,
    sealed_bulletin::SealedBulletinKeys, stage_node_hybrid_worker, vera_dir, Deployment,
    DocumentAcp, SharedDevice, VeraClusterTrust, VeraConnection, VeraDeploymentAnchor,
};
use crate::local::store_key::StoreKey;
use crate::test_support::{observe_until, STALL_CEILING};

#[derive(Deserialize)]
struct Fixture {
    rpc_url: String,
    trust: VeraClusterTrust,
    successor_epoch: NonZeroU64,
    classical_target: [u8; 20],
    classical_calldata: Vec<u8>,
}

async fn open(
    home: &Path,
    key: &StoreKey,
    identity: &Arc<dyn NodeIdentity>,
    initial: Option<&VeraConnection>,
) -> Node {
    let data = home.join("data");
    std::fs::create_dir_all(&data).unwrap();
    let builder = Node::builder().data_path(&data);
    let builder = match initial {
        Some(connection) => {
            configure_fresh(builder, &data, key, DocumentAcp::Vera, identity, connection)
                .await
                .unwrap()
                .0
        }
        None => configure(builder, &data, key, DocumentAcp::Vera, identity)
            .await
            .unwrap(),
    };
    let node = builder.build().await.expect("open the Vera-backed home");
    if let Some(connection) = initial {
        let consensus_key = match connection {
            VeraConnection::Shared {
                device: SharedDevice::ExternalHost { consensus_key, .. },
                ..
            } => consensus_key.clone(),
            VeraConnection::Shared {
                device: SharedDevice::ExternalFollower { anchor, .. },
                ..
            } => anchor.consensus_key.clone(),
            _ => panic!("expected an external connection"),
        };
        record(
            &data,
            &Deployment {
                consensus_key,
                keys: None,
                joined: false,
                connection: connection.clone(),
                transport: None,
                listen: None,
                interface: None,
                dialable: None,
                devices: Vec::new(),
                membership: None,
                pending: None,
                pending_handover: None,
                pending_device_add: None,
                pending_pairing_grants: Vec::new(),
            },
        )
        .unwrap();
    }
    check_started(&node, &data, DocumentAcp::Vera).unwrap();
    node
}

async fn await_height(node: &Node, height: u64) {
    let mut subscription = node.subscribe(&[EventName::AcpHeightAdvanced]);
    let provider = node.vera_acp().unwrap();
    observe_until(
        STALL_CEILING,
        async || {
            subscription.recv().await.expect("ACP subscription closed");
        },
        async || {
            let status = provider.light_client_status().unwrap();
            if status.height >= height {
                Ok(())
            } else {
                Err(status.height)
            }
        },
    )
    .await
    .unwrap_or_else(|last| {
        panic!("waiting for certified height {height}: last height {last} after {STALL_CEILING:?} without progress")
    });
}

#[nuclei::test]
#[ignore = "requires the external Vera rotation fixture and enrollment height on stdin"]
async fn external_homes_follow_finality_rotation_and_reopen() {
    let root = PathBuf::from(std::env::var_os("GENTS_VERA_ROTATION_FIXTURE").unwrap());
    let fixture: Fixture =
        serde_json::from_slice(&std::fs::read(root.join("deployment.json")).unwrap()).unwrap();
    let trust = fixture.trust.into_validated().unwrap();
    let pins = trust.finality_transition.as_ref().unwrap();
    let start = pins.checkpoint.activation_epoch.get() * pins.checkpoint.epoch_length.get() + 1;
    let rotated = fixture.successor_epoch.get() * pins.checkpoint.epoch_length.get() + 1;

    let host_home = root.join("host");
    let follower_home = root.join("follower");
    std::fs::create_dir(&host_home).unwrap();
    std::fs::create_dir(&follower_home).unwrap();
    let host_key = StoreKey::from_host(&[101; 32]).unwrap();
    let follower_key = StoreKey::from_host(&[102; 32]).unwrap();
    let host_identity: Arc<dyn NodeIdentity> =
        Arc::new(KeyIdentity::load_or_create(host_home.join("node.key"), None).unwrap());
    let follower_key_identity =
        KeyIdentity::load_or_create(follower_home.join("node.key"), None).unwrap();
    let reader_seed = follower_key_identity.ed25519_seed();
    let follower_identity: Arc<dyn NodeIdentity> = Arc::new(follower_key_identity);
    let account = identity::Did::new(host_identity.did()).unwrap();
    let rpc_urls = vec![fixture.rpc_url];
    let anchor = VeraDeploymentAnchor {
        host_node: host_identity.did().into(),
        group: "rotation-fixture".into(),
        account: account.clone(),
        deployment: trust.chain_id,
        consensus_key: trust.consensus_key.clone(),
        genesis_id: pins.genesis_id,
        finality_transition: Some(pins.checkpoint.clone()),
        rpc_urls: rpc_urls.clone(),
    };
    let follower_profile = VeraConnection::Shared {
        account: account.clone(),
        device: SharedDevice::ExternalFollower {
            rpc_urls: rpc_urls.clone(),
            anchor: Box::new(anchor),
            device_registration: None,
        },
    };
    let host_profile = VeraConnection::Shared {
        account,
        device: SharedDevice::ExternalHost {
            rpc_urls,
            deployment: trust.chain_id,
            consensus_key: trust.consensus_key,
            finality_transition: trust.finality_transition,
        },
    };
    let host = open(&host_home, &host_key, &host_identity, Some(&host_profile)).await;
    let follower = open(
        &follower_home,
        &follower_key,
        &follower_identity,
        Some(&follower_profile),
    )
    .await;
    for (node, home) in [(&host, &host_home), (&follower, &follower_home)] {
        await_height(node, start).await;
        let evidence = vera_dir(&home.join("data")).join("finality-evidence");
        assert!(evidence.join("activation.json").is_file());
        assert!(!evidence
            .join(format!("epoch-{:020}.json", fixture.successor_epoch))
            .exists());
    }
    let (kind, public_key) = crypto::parse_did_key(follower_identity.did()).unwrap();
    assert!(matches!(kind, crypto::KeyType::Ed25519));
    let reader: [u8; 32] = public_key.try_into().unwrap();
    std::fs::write(root.join("reader-device.bin"), reader).unwrap();
    let enrollment = stage_node_hybrid_worker(&host).await.unwrap();
    let worker_root = vera_dir(&host_home.join("data"));
    let classical_journal = root.join("classical-worker");
    std::fs::create_dir(&classical_journal).unwrap();
    // Sign the negative control from a copy so it cannot change the live outbox.
    std::fs::copy(
        worker_root.join("worker/state.json"),
        classical_journal.join("state.json"),
    )
    .unwrap();
    let keyring = WorkerKeyring::for_home(&worker_root, &host_key);
    let mut classical =
        vera::vera_rs::NativeWorker::open(&classical_journal, &keyring, trust.chain_id).unwrap();
    assert_eq!(classical.public_key(), &enrollment.signer);
    let wire = classical
        .prepare(
            fixture.classical_target.into(),
            fixture.classical_calldata.into(),
        )
        .unwrap();
    std::fs::write(root.join("classical.bin"), wire).unwrap();
    std::fs::write(root.join("enrollment.tmp"), enrollment.encode()).unwrap();
    std::fs::rename(root.join("enrollment.tmp"), root.join("ready")).unwrap();

    // A stalled fixture must not leave a blocking runtime worker waiting on stdin.
    let (send, receive) = futures::channel::oneshot::channel();
    std::thread::spawn(move || {
        let mut height = [0_u8; 8];
        let result = std::io::stdin().lock().read_exact(&mut height);
        let _ = send.send(result.map(|()| u64::from_be_bytes(height)));
    });
    let enrolled_at = nuclei::time::timeout(STALL_CEILING, receive)
        .await
        .unwrap_or_else(|_| {
            panic!("fixture did not send enrollment height within {STALL_CEILING:?} after ready")
        })
        .expect("enrollment height reader stopped")
        .expect("read eight-byte enrollment height from fixture");
    await_height(&host, enrolled_at).await;
    host.shutdown().await.unwrap();
    drop(host);
    let host = open(&host_home, &host_key, &host_identity, None).await;

    await_height(&host, rotated).await;
    await_height(&follower, rotated).await;
    let policy_id = host
        .vera_acp()
        .unwrap()
        .add_policy(
            host_identity.did(),
            "name: consumerRotation\nresources:\n  - name: file\n",
            None,
        )
        .await
        .expect("create a policy and authenticate its receipt after rotation");
    assert!(follower
        .vera_acp()
        .unwrap()
        .get_policy(&policy_id)
        .await
        .unwrap()
        .is_some());

    let namespace = "bulletin/gents-hybrid";
    let version = NonZeroU64::MIN;
    let plaintext = b"from the hybrid worker";
    let post_id = {
        let host_data = host_home.join("data");
        let follower_data = follower_home.join("data");
        let writer = SealedBulletinKeys::for_home(&host, &host_data, &host_key).unwrap();
        let reader_keys =
            SealedBulletinKeys::for_home(&follower, &follower_data, &follower_key).unwrap();
        writer.register_namespace(namespace).await.unwrap();
        writer.enable_namespace(namespace).await.unwrap();
        let reader_key = reader_keys
            .stage_reader(namespace, &reader_seed, version)
            .await
            .unwrap();
        writer
            .set_reader(namespace, reader, Some(&reader_key))
            .await
            .unwrap();
        let post = writer
            .prepare_post(namespace, &[reader], plaintext)
            .await
            .unwrap();
        writer.publish_post(&post).await.unwrap()
    };
    follower.shutdown().await.unwrap();
    drop(follower);
    let reopened = open(&follower_home, &follower_key, &follower_identity, None).await;
    await_height(&reopened, rotated).await;
    assert!(reopened
        .vera_acp()
        .unwrap()
        .get_policy(&policy_id)
        .await
        .unwrap()
        .is_some());
    let follower_data = follower_home.join("data");
    let reader_keys =
        SealedBulletinKeys::for_home(&reopened, &follower_data, &follower_key).unwrap();
    assert_eq!(
        reader_keys
            .open_post(namespace, &post_id, &reader, version)
            .await
            .unwrap()
            .as_deref(),
        Some(plaintext.as_slice())
    );
    reopened.shutdown().await.unwrap();
    host.shutdown().await.unwrap();
}
