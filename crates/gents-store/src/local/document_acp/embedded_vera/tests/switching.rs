//! A shared home's device list decides which backups its active device
//! admits, under the device keys the home keeps.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt as _;
use vera::vera_rs::RpcTransport as _;
use vera_embedded::{DeviceKey, DeviceRefusal, HostError};
use vera_node::{EmbedError, EmbeddedConfig, EmbeddedNode, Switching};

use super::super::{config, switching, transport_key, Keys, Place, Role};
use crate::identity::{KeyIdentity, NodeIdentity};
use crate::local::document_acp::{DevicePart, DocumentAcpError, HomeDevice};
use crate::local::store_key::StoreKey;

const ACCOUNT: &str = "did:key:z6MkeXBLjYiSvqnhFb6D7sHm8yKm4jV45wwBFRaatf1cfZ76";

fn listed(key: &DeviceKey, address: SocketAddr, part: DevicePart) -> HomeDevice {
    HomeDevice {
        key: transport_key(key),
        address,
        node: "did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK".into(),
        part,
        hub: None,
        peer_address: None,
        peer_address_written: None,
        node_document: None,
        replaced: Vec::new(),
    }
}

fn loopback(port: u16) -> SocketAddr {
    SocketAddr::from((Ipv4Addr::LOCALHOST, port))
}

#[test]
fn a_device_switches_between_the_other_listed_devices() {
    let (own, other) = (
        DeviceKey::generate().unwrap(),
        DeviceKey::generate().unwrap(),
    );
    for alone in [
        Vec::new(),
        vec![listed(&own, loopback(1), DevicePart::Active)],
    ] {
        let configured = switching(own.clone(), &alone).unwrap();
        assert_eq!(configured.device_key.public_key(), own.public_key());
        assert!(
            configured.devices.is_empty(),
            "a device listed alone switches, to no other device yet"
        );
    }

    let devices = [
        listed(&own, loopback(1), DevicePart::Active),
        listed(&other, loopback(2), DevicePart::Backup),
    ];
    let configured = switching(own.clone(), &devices).unwrap();
    assert_eq!(configured.device_key.public_key(), own.public_key());
    assert_eq!(configured.devices.len(), 1);
    assert_eq!(configured.devices[0].key, other.public_key());
    assert_eq!(configured.devices[0].address, loopback(2));
}

#[test]
fn a_list_without_this_device_or_with_a_bad_key_is_damaged() {
    let (own, other) = (
        DeviceKey::generate().unwrap(),
        DeviceKey::generate().unwrap(),
    );
    assert!(matches!(
        switching(
            own.clone(),
            &[listed(&other, loopback(2), DevicePart::Active)]
        ),
        Err(DocumentAcpError::DevicesDamaged)
    ));
    let mut bad = listed(&other, loopback(2), DevicePart::Backup);
    bad.key = "not hex".into();
    assert!(matches!(
        switching(
            own.clone(),
            &[listed(&own, loopback(1), DevicePart::Active), bad]
        ),
        Err(DocumentAcpError::DevicesDamaged)
    ));
}

/// The active device of a home, started as the home starts it: shared
/// under `account` with a list naming `backups`, or on this device alone.
async fn start_active(
    directory: &std::path::Path,
    account: Option<&identity::Did>,
    backups: &[&DeviceKey],
) -> anyhow::Result<(defra_node::Node, String)> {
    let identity_path = directory.join("node.key");
    let node: Arc<dyn NodeIdentity> = nuclei::task::spawn_blocking(move || {
        Ok::<_, anyhow::Error>(Arc::new(KeyIdentity::load_or_create(identity_path, None)?))
    })
    .await?;
    let own = DeviceKey::generate()?;
    let own_key = transport_key(&own);
    let mut devices = Vec::new();
    if account.is_some() {
        devices.push(listed(&own, loopback(8), DevicePart::Active));
    }
    for backup in backups {
        devices.push(listed(backup, loopback(9), DevicePart::Backup));
    }
    let config = config(
        &Place {
            node_dir: &directory.join("vera/node"),
            root: &directory.join("vera"),
            listen: None,
            dialable: None,
        },
        account,
        false,
        &StoreKey::from_host(&[23; 32])?,
        &node,
        Role::Active {
            keys: Keys::New(Box::new(own)),
            record: None,
        },
        &devices,
    )?;
    let builder = defra_node::Node::builder()
        .with_node_identity_did(node.did().to_owned())
        .with_embedded_vera(config);
    Ok((builder.build().await?, own_key))
}

/// The active device of a shared home whose list names `backups`, started
/// as the home starts it, and its genesis record.
async fn active_home(
    directory: &std::path::Path,
    backups: &[&DeviceKey],
) -> anyhow::Result<(defra_node::Node, Vec<u8>, SocketAddr, String)> {
    let account = identity::Did::new(ACCOUNT)?;
    let (active, own_key) = start_active(directory, Some(&account), backups).await?;
    let listen = super::super::bound_listen(&active)?;
    let record = active
        .embedded_vera()
        .expect("the home runs its node")
        .record()
        .to_vec();
    Ok((active, record, listen, own_key))
}

fn other_device() -> anyhow::Result<vera_node::Device> {
    Ok(vera_node::Device {
        key: DeviceKey::generate()?.public_key(),
        address: loopback(9),
    })
}

async fn assert_idle_height(node: &defra_node::Node) {
    let hosted = node.embedded_vera().expect("the home runs its node");
    let transport = hosted.transport(Duration::from_secs(10));
    let height = async || {
        let status = transport
            .call("vera_nodeStatus", serde_json::json!([]), 1 << 20)
            .await
            .expect("the node serves on");
        status["finalizedHeight"]
            .as_u64()
            .expect("finalized height")
    };
    let mut headers = vera::vera_rs::AcpTransport::subscribe_headers(&transport)
        .await
        .expect("subscribe to finalized headers");
    let idle = height().await;
    assert!(idle > 0);
    // The subscription can begin with the current head.
    let next = async {
        loop {
            let header = headers
                .next()
                .await
                .expect("header stream closed")
                .expect("finalized header");
            if header.height > idle {
                return header.height;
            }
        }
    };
    if let Ok(revision) = nuclei::time::timeout(Duration::from_secs(12), next).await {
        panic!("idle home advanced from {idle} to {revision}");
    }
    assert_eq!(height().await, idle, "idle home finalized an empty block");
}

/// A home on one device starts its node without switching, as before homes
/// could be shared: it takes no device while it runs, and goes on serving.
#[nuclei::test(threads = 2)]
async fn a_home_on_one_device_starts_its_node_without_switching() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let (solo, _) = start_active(directory.path(), None, &[]).await?;
    let refused = solo
        .set_embedded_vera_devices(vec![other_device()?])
        .await
        .expect_err("a node without switching takes no device");
    assert!(
        matches!(
            refused,
            defra_node::Error::EmbeddedVera(vera_embedded::Error::Host(HostError::Devices(
                DeviceRefusal::NotSwitching
            )))
        ),
        "{refused}"
    );
    assert_idle_height(&solo).await;
    solo.shutdown().await?;
    Ok(())
}

/// A shared home's active device that lists no other device yet starts
/// with switching, so it takes a device paired later while it runs.
#[nuclei::test(threads = 2)]
async fn a_shared_home_listing_no_other_device_takes_one_later() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let account = identity::Did::new(ACCOUNT)?;
    let (shared, _) = start_active(directory.path(), Some(&account), &[]).await?;
    shared
        .set_embedded_vera_devices(vec![other_device()?])
        .await?;
    shared.shutdown().await?;
    Ok(())
}

/// A backup of the home with genesis `record`, under device key `key`,
/// following the active device with transport key `active_key` at `active`.
pub(in crate::local::document_acp) fn backup_of(
    directory: &std::path::Path,
    record: Vec<u8>,
    active: SocketAddr,
    key: DeviceKey,
    active_key: &str,
) -> anyhow::Result<EmbeddedConfig> {
    use commonware_codec::DecodeExt as _;
    let mut settings = EmbeddedConfig::backup(directory, record, loopback(0), active)?;
    settings.switching = Some(Switching::new(
        key,
        vec![vera_node::Device {
            key: vera_embedded::PublicKey::decode(commonware_codec::Copying(
                hex::decode(active_key)?.as_slice(),
            ))?,
            address: active,
        }],
    ));
    settings.demand_driven = true;
    settings.catch_up_timeout = crate::test_support::STALL_CEILING;
    Ok(settings)
}

#[nuclei::test(threads = 2)]
async fn the_active_device_admits_the_backups_its_home_lists() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let backup = DeviceKey::generate()?;
    let (active, record, listen, active_key) = active_home(directory.path(), &[&backup]).await?;

    let listed = EmbeddedNode::start(backup_of(
        &directory.path().join("listed"),
        record.clone(),
        listen,
        backup,
        &active_key,
    )?)
    .await;
    let mut stranger_config = backup_of(
        &directory.path().join("stranger"),
        record,
        listen,
        DeviceKey::generate()?,
        &active_key,
    )?;
    // Intentional negative path: an unlisted backup never completes catch-up.
    stranger_config.catch_up_timeout = Duration::from_secs(5);
    let stranger = EmbeddedNode::start(stranger_config).await;

    let listed = listed?;
    assert_idle_height(&active).await;
    listed.stop().await?;
    assert!(
        matches!(&stranger, Err(EmbedError::Stopped(_))),
        "{:?}",
        stranger.as_ref().err()
    );
    active.shutdown().await?;
    Ok(())
}
