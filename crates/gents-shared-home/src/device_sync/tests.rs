//! The devices a shared home's node admits follow the list the home stores:
//! across a restart, when the process ends before the node was asked, and
//! when the node does not answer a set in time.

use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use gents_store::local::document_acp::administration::retry_delay;
use gents_store::local::document_acp::embedded_vera::transport_key;
use vera_embedded::{DeviceKey, DeviceRefusal, HostError};
use vera_node::{EmbeddedConfig, EmbeddedNode, Switching};

use super::{admit, after_set, set_outcome, Next, SetOutcome};
use crate::test_support::shared_home::{account_key, free_listen, node_identity, DeviceHome};
use crate::{list_device, recorded_devices, DevicePart, HomeDevice};

fn backup_of(
    directory: &std::path::Path,
    record: Vec<u8>,
    active: SocketAddr,
    key: DeviceKey,
    active_key: &str,
) -> anyhow::Result<EmbeddedConfig> {
    use commonware_codec::DecodeExt as _;
    let mut settings = EmbeddedConfig::backup(
        directory,
        record,
        SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
        active,
    )?;
    settings.switching = Some(Switching::new(
        key,
        vec![vera_node::Device {
            key: vera_embedded::PublicKey::decode(commonware_codec::Copying(
                hex::decode(active_key)?.as_slice(),
            ))?,
            address: active,
        }],
    ));
    settings.catch_up_timeout = gents_store::test_support::STALL_CEILING;
    Ok(settings)
}

const BACKUP_NODE: &str = "did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK";

#[test]
fn what_follows_a_set_matches_the_lean_model() {
    gents_lean_vocab::families::device_list_after_set::replay::<Next, SetOutcome>(|input| {
        after_set(input.set_outcome)
    });
}

#[test]
fn the_delay_before_a_repeat_matches_the_lean_model() {
    gents_lean_vocab::families::device_list_retry_delay_ms::replay(|input| {
        u64::try_from(retry_delay(u32::try_from(input.attempt).expect("attempt")).as_millis())
            .expect("milliseconds")
    });
}

fn hosted(error: HostError) -> defra_node::Error {
    defra_node::Error::EmbeddedVera(error.into())
}

#[test]
fn a_nodes_answer_is_read_as_what_it_leaves_of_the_list() {
    let late = Duration::from_secs(60);
    for (error, outcome) in [
        (HostError::DevicesElapsed(late), SetOutcome::Elapsed),
        (
            HostError::Devices(DeviceRefusal::NotSwitching),
            SetOutcome::Refused,
        ),
        (
            HostError::Devices(DeviceRefusal::Capacity {
                devices: 9,
                capacity: 8,
            }),
            SetOutcome::Refused,
        ),
        (
            HostError::Devices(DeviceRefusal::Stopped),
            SetOutcome::Stopped,
        ),
        (HostError::NotRunning, SetOutcome::Stopped),
        (HostError::StopElapsed(late), SetOutcome::Stopped),
    ] {
        assert_eq!(set_outcome(&hosted(error)), outcome);
    }
}

async fn active_home(directory: &Path, store_key: u8) -> anyhow::Result<DeviceHome> {
    let (account, _) = account_key(directory, "account.key").await?;
    let home = DeviceHome::new(
        directory,
        "active",
        store_key,
        node_identity(directory, "active.key").await?,
    )
    .await?;
    home.create_active(&account).await?;
    Ok(home)
}

fn backup(key: &DeviceKey) -> anyhow::Result<HomeDevice> {
    Ok(HomeDevice {
        key: transport_key(key),
        address: free_listen()?,
        node: BACKUP_NODE.into(),
        part: DevicePart::Backup,
        hub: None,
        peer_address: None,
        peer_address_written: None,
        node_document: None,
        replaced: Vec::new(),
    })
}

/// Whether the running `node` of `home` admits a backup under `key`: one
/// started against it catches up.
async fn admits(
    home: &DeviceHome,
    node: &defra_node::Node,
    directory: &Path,
    key: DeviceKey,
) -> anyhow::Result<()> {
    let record = node
        .embedded_vera()
        .expect("the home runs its node")
        .record()
        .to_vec();
    let active_key = recorded_devices(&home.data)?
        .into_iter()
        .find(|listed| listed.part == DevicePart::Active)
        .expect("the home lists its active device")
        .key;
    EmbeddedNode::start(backup_of(
        directory,
        record,
        home.listen()?,
        key,
        &active_key,
    )?)
    .await?
    .stop()
    .await?;
    Ok(())
}

/// The process ends after the device was listed and before its node was
/// asked: the next start admits the device, and so does every later one.
#[nuclei::test(threads = 2)]
async fn a_listed_device_is_admitted_from_the_next_start_on() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let home = active_home(directory.path(), 43).await?;
    let key = DeviceKey::generate()?;
    let (node, _) = home.serve().await?;
    list_device(&home.data, backup(&key)?)?;
    node.shutdown().await?;
    drop(node);

    for start in ["first", "second"] {
        let (node, _) = home.serve().await?;
        assert_eq!(recorded_devices(&home.data)?.len(), 2);
        admits(&home, &node, &directory.path().join(start), key.clone()).await?;
        node.shutdown().await?;
        drop(node);
    }
    Ok(())
}

#[nuclei::test(threads = 2)]
async fn a_set_the_node_does_not_answer_in_time_is_asked_again() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let home = active_home(directory.path(), 45).await?;
    let key = DeviceKey::generate()?;
    let (node, _) = home.serve().await?;
    let asked = AtomicUsize::new(0);

    let listed = admit(&home.data, home.identity.did(), backup(&key)?, |devices| {
        let late = asked.fetch_add(1, Ordering::SeqCst) == 0;
        let node = Arc::clone(&node);
        async move {
            if late {
                return Err(hosted(HostError::DevicesElapsed(Duration::from_secs(60))));
            }
            node.set_embedded_vera_devices(devices).await
        }
    })
    .await?;

    assert_eq!(asked.load(Ordering::SeqCst), 2);
    assert_eq!(listed, recorded_devices(&home.data)?);
    assert_eq!(listed.len(), 2);
    admits(&home, &node, &directory.path().join("backup"), key).await?;
    node.shutdown().await?;
    Ok(())
}

#[nuclei::test(threads = 2)]
async fn a_list_the_node_does_not_take_is_stored_as_it_was() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let home = active_home(directory.path(), 47).await?;
    let before = recorded_devices(&home.data)?;
    let full = || {
        HostError::Devices(DeviceRefusal::Capacity {
            devices: 9,
            capacity: 8,
        })
    };
    let stopped = || HostError::NotRunning;

    for (answer, read) in [
        (
            &full as &dyn Fn() -> HostError,
            "this home already has as many devices as it can take",
        ),
        (
            &stopped,
            "this home stopped before the device was added; open it again and add the device",
        ),
    ] {
        let asked = AtomicUsize::new(0);
        let refused = admit(
            &home.data,
            home.identity.did(),
            backup(&DeviceKey::generate()?)?,
            |_| {
                asked.fetch_add(1, Ordering::SeqCst);
                let answer = hosted(answer());
                async move { Err(answer) }
            },
        )
        .await
        .expect_err("a list the node does not take is not kept");
        assert_eq!(refused.to_string(), read);
        assert_eq!(asked.load(Ordering::SeqCst), 1, "{read}: not asked again");
        assert_eq!(recorded_devices(&home.data)?, before);
    }
    Ok(())
}
