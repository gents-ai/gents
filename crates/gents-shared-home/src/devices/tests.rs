use std::net::SocketAddr;

use super::{list_device, list_own_hub, listed_hubs, recorded_devices, HomeDevice};
use gents_store::local::document_acp::{
    record, Deployment, DevicePart, DocumentAcpError, HeldKeys, SharedDevice, VeraConnection,
    DEPLOYMENT_RECORD,
};

fn device(key: &str, port: u16, part: DevicePart) -> HomeDevice {
    HomeDevice {
        key: key.into(),
        address: SocketAddr::from(([127, 0, 0, 1], port)),
        node: format!("did:key:z6Mk{key}"),
        part,
        hub: None,
        peer_address: None,
        peer_address_written: None,
        node_document: None,
        replaced: Vec::new(),
    }
}

fn recorded(connection: VeraConnection, devices: Vec<HomeDevice>) -> tempfile::TempDir {
    let data = tempfile::tempdir().unwrap();
    record(
        data.path(),
        &Deployment {
            consensus_key: "recorded".into(),
            keys: Some(HeldKeys::Sealed),
            joined: false,
            connection,
            transport: None,
            listen: devices.first().map(|device| device.address),
            interface: None,
            dialable: None,
            devices,
            membership: None,
            pending: None,
            pending_handover: None,
            pending_device_add: None,
            pending_pairing_grants: Vec::new(),
        },
    )
    .unwrap();
    data
}

#[test]
fn a_shared_home_lists_each_device_once() {
    let data = recorded(
        VeraConnection::Shared {
            account: identity::Did::new("did:key:z6MkeXBLjYiSvqnhFb6D7sHm8yKm4jV45wwBFRaatf1cfZ76")
                .unwrap(),
            device: SharedDevice::Active,
        },
        vec![device("aa", 4000, DevicePart::Active)],
    );
    list_device(data.path(), device("bb", 4001, DevicePart::Backup)).unwrap();
    list_device(data.path(), device("bb", 4002, DevicePart::Backup)).unwrap();

    assert_eq!(
        recorded_devices(data.path()).unwrap(),
        vec![
            device("aa", 4000, DevicePart::Active),
            device("bb", 4002, DevicePart::Backup),
        ]
    );
    assert!(std::fs::read_dir(data.path()).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".new")
    }));
}

#[test]
fn a_home_on_one_device_lists_none() {
    let data = recorded(VeraConnection::default(), Vec::new());
    assert!(recorded_devices(data.path()).unwrap().is_empty());
    assert!(matches!(
        list_device(data.path(), device("bb", 4001, DevicePart::Backup)),
        Err(DocumentAcpError::NotShared)
    ));
    assert!(recorded_devices(tempfile::tempdir().unwrap().path())
        .unwrap()
        .is_empty());
}

#[test]
fn an_always_on_device_lists_its_hub_for_the_others() {
    let data = recorded(
        VeraConnection::Shared {
            account: identity::Did::new("did:key:z6MkeXBLjYiSvqnhFb6D7sHm8yKm4jV45wwBFRaatf1cfZ76")
                .unwrap(),
            device: SharedDevice::Active,
        },
        vec![device("aa", 4000, DevicePart::Active)],
    );
    list_device(data.path(), device("bb", 4001, DevicePart::Backup)).unwrap();
    assert!(listed_hubs(data.path()).unwrap().is_empty());

    let hub = "6Bz9@127.0.0.1:9172".to_owned();
    list_own_hub(data.path(), "did:key:z6Mkaa", Some(hub.clone())).unwrap();
    assert_eq!(listed_hubs(data.path()).unwrap(), vec![hub.clone()]);
    let listed = recorded_devices(data.path()).unwrap();
    assert_eq!(listed[0].hub.as_deref(), Some(hub.as_str()));
    assert_eq!(listed[1].hub, None);

    list_own_hub(data.path(), "did:key:z6Mkaa", None).unwrap();
    assert!(listed_hubs(data.path()).unwrap().is_empty());
    let solo = recorded(VeraConnection::default(), Vec::new());
    assert!(matches!(
        list_own_hub(solo.path(), "did:key:z6Mkaa", Some(hub)),
        Err(DocumentAcpError::NotShared)
    ));
}

#[cfg(feature = "vera")]
#[test]
fn address_refresh_acceptance_matches_the_lean_model() {
    gents_lean_vocab::families::device_list_accepts_peer_address::replay(|input| {
        super::accepts_peer_address(input.listed, input.bound, input.written, input.previous)
    });
}

#[cfg(feature = "vera")]
#[test]
fn relayed_address_acceptance_matches_the_lean_model() {
    gents_lean_vocab::families::device_list_accepts_relayed_address::replay(|input| {
        super::accepts_relayed_address(input.listed, input.same_peer, input.newer)
    });
}

#[test]
fn shared_home_device_admission_cap_matches_the_lean_model() {
    gents_lean_vocab::families::device_list_can_admit_device::replay(|input| {
        super::can_admit_device(
            usize::try_from(input.current_count).expect("small device count"),
            input.already_listed,
        )
    });
}

#[cfg(feature = "vera")]
#[test]
fn a_peer_address_and_its_signed_time_are_kept_together() {
    let mut active = device("aa", 4000, DevicePart::Active);
    active.peer_address = Some("first".into());
    let data = recorded(
        VeraConnection::Shared {
            account: identity::Did::new("did:key:z6MkeXBLjYiSvqnhFb6D7sHm8yKm4jV45wwBFRaatf1cfZ76")
                .unwrap(),
            device: SharedDevice::Active,
        },
        vec![active, device("bb", 4001, DevicePart::Backup)],
    );
    super::DeviceList::of(data.path())
        .refresh_peer_address("aa", true, "second".into(), None, 20, |old| old == "first")
        .unwrap();

    let book = super::DeviceList::of(data.path());
    for (key, listed, written) in [
        ("aa", true, 19),
        ("aa", true, 20),
        ("aa", false, 21),
        ("bb", true, 21),
    ] {
        assert!(matches!(
            book.refresh_peer_address(key, listed, "different".into(), None, written, |_| true),
            Err(DocumentAcpError::DeviceAddressRefused)
        ));
    }
    assert!(matches!(
        book.refresh_peer_address("aa", true, "different".into(), None, 21, |_| false),
        Err(DocumentAcpError::DeviceAddressRefused)
    ));
    let saved = book.read().unwrap();
    assert_eq!(saved[0].peer_address.as_deref(), Some("second"));
    assert_eq!(saved[0].peer_address_written, Some(20));
    assert_eq!(saved[1].peer_address, None);
}

/// The record of one device of a three-device home, listing every device
/// with its peer address at version 1.
#[cfg(feature = "vera")]
fn three_devices(part: SharedDevice) -> tempfile::TempDir {
    let listed = [
        ("aa", 4000, DevicePart::Active),
        ("b1", 4001, DevicePart::Backup),
        ("b2", 4002, DevicePart::Backup),
    ]
    .map(|(key, port, part)| HomeDevice {
        peer_address: Some(format!("peer-{key}@v1")),
        peer_address_written: Some(1),
        ..device(key, port, part)
    });
    recorded(
        VeraConnection::Shared {
            account: identity::Did::new("did:key:z6MkeXBLjYiSvqnhFb6D7sHm8yKm4jV45wwBFRaatf1cfZ76")
                .unwrap(),
            device: part,
        },
        listed.to_vec(),
    )
}

#[cfg(feature = "vera")]
fn peer_of(address: &str) -> &str {
    address.split('@').next().unwrap()
}

#[cfg(feature = "vera")]
fn same_peer(held: &str, relayed: &str) -> bool {
    peer_of(held) == peer_of(relayed)
}

#[cfg(feature = "vera")]
fn held(data: &std::path::Path, key: &str) -> (Option<String>, Option<u64>) {
    let device = recorded_devices(data)
        .unwrap()
        .into_iter()
        .find(|device| device.key == key)
        .unwrap();
    (device.peer_address, device.peer_address_written)
}

#[cfg(feature = "vera")]
#[test]
fn two_backups_that_both_moved_find_each_other_through_the_active_device() {
    use super::DeviceList;
    let backup = || SharedDevice::Backup {
        active: SocketAddr::from(([127, 0, 0, 1], 4000)),
    };
    let active = three_devices(SharedDevice::Active);
    let first = three_devices(backup());
    let second = three_devices(backup());
    let listed = |key: &str| ["aa", "b1", "b2"].contains(&key);

    // Each backup moves and refreshes its address at the active device, the
    // one device both still reach.
    let refresh = |key: &str, written| {
        DeviceList::of(active.path())
            .refresh_peer_address(
                key,
                true,
                format!("peer-{key}@v{written}"),
                None,
                written,
                |_| true,
            )
            .unwrap();
    };
    refresh("b1", 5);
    let answer = DeviceList::of(active.path())
        .relayable("b1", "did:key:z6Mkaa")
        .unwrap();
    assert!(DeviceList::of(first.path())
        .take_relayed("did:key:z6Mkb1", &answer, listed, same_peer)
        .is_ok());
    refresh("b2", 7);
    let answer = DeviceList::of(active.path())
        .relayable("b2", "did:key:z6Mkaa")
        .unwrap();
    assert!(
        answer
            .iter()
            .all(|entry| entry.key != "b2" && entry.key != "aa"),
        "an answer relays neither the asker nor the device answering: {answer:?}"
    );
    DeviceList::of(second.path())
        .take_relayed("did:key:z6Mkb2", &answer, listed, same_peer)
        .unwrap();
    assert_eq!(
        held(second.path(), "b1"),
        (Some("peer-b1@v5".into()), Some(5))
    );

    // The first backup asks again and learns where the second moved.
    let late = DeviceList::of(active.path())
        .relayable("b1", "did:key:z6Mkaa")
        .unwrap();
    assert!(DeviceList::of(first.path())
        .take_relayed("did:key:z6Mkb1", &late, listed, same_peer)
        .unwrap());
    assert_eq!(
        held(first.path(), "b2"),
        (Some("peer-b2@v7".into()), Some(7))
    );

    // The answer from before the second backup moved, delivered late, does
    // not bring its old address back.
    assert!(!DeviceList::of(first.path())
        .take_relayed("did:key:z6Mkb1", &answer_before(&answer), listed, same_peer)
        .unwrap());
    assert_eq!(
        held(first.path(), "b2"),
        (Some("peer-b2@v7".into()), Some(7))
    );
}

/// `answer` as a device that held every address at version 1 gave it.
#[cfg(feature = "vera")]
fn answer_before(answer: &[super::RelayedAddress]) -> Vec<super::RelayedAddress> {
    answer
        .iter()
        .map(|entry| super::RelayedAddress {
            address: format!("{}@v1", peer_of(&entry.address)),
            written: 1,
            ..entry.clone()
        })
        .chain(std::iter::once(super::RelayedAddress {
            key: "b2".into(),
            address: "peer-b2@v1".into(),
            vera_address: SocketAddr::from(([127, 0, 0, 1], 4002)),
            written: 1,
        }))
        .collect()
}

#[cfg(feature = "vera")]
#[test]
fn a_relayed_address_of_an_unlisted_key_another_peer_or_this_device_is_not_kept() {
    use super::{DeviceList, RelayedAddress};
    let backup = three_devices(SharedDevice::Backup {
        active: SocketAddr::from(([127, 0, 0, 1], 4000)),
    });
    let relayed = |key: &str, address: &str| RelayedAddress {
        key: key.into(),
        address: address.into(),
        vera_address: SocketAddr::from(([127, 0, 0, 1], 4999)),
        written: 9,
    };
    let only_listed = |key: &str| ["aa", "b1", "b2", "unheld"].contains(&key);
    let before = recorded_devices(backup.path()).unwrap();
    let changed = DeviceList::of(backup.path())
        .take_relayed(
            "did:key:z6Mkb1",
            &[
                relayed("cc", "peer-cc@v9"),
                relayed("unheld", "intruder@v9"),
                relayed("b2", "intruder@v9"),
                relayed("b1", "peer-b1@v9"),
            ],
            only_listed,
            same_peer,
        )
        .unwrap();
    assert!(!changed);
    assert_eq!(recorded_devices(backup.path()).unwrap(), before);
}

/// A home on an external cluster runs no node: it lists no devices, so no
/// device is paired with it or listed in it.
#[test]
fn a_home_on_an_external_cluster_lists_and_takes_no_devices() {
    let consensus_key = "ab".repeat(96);
    let account = identity::Did::new("did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK")
        .expect("valid did");
    let dir = tempfile::tempdir().unwrap();
    record(
        dir.path(),
        &Deployment {
            consensus_key: consensus_key.clone(),
            keys: None,
            joined: false,
            connection: VeraConnection::Shared {
                account,
                device: SharedDevice::ExternalHost {
                    rpc_urls: vec!["http://minisforum-1:9845".to_owned()],
                    deployment: 42,
                    consensus_key,
                    finality_transition: None,
                },
            },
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
    assert!(recorded_devices(dir.path()).unwrap().is_empty());
    assert!(listed_hubs(dir.path()).unwrap().is_empty());
    assert!(crate::home_reach(dir.path()).unwrap().is_none());
    assert!(matches!(
        list_own_hub(dir.path(), "did:key:z6MkOwn", None),
        Err(DocumentAcpError::OnExternalCluster)
    ));
    let before = std::fs::read(dir.path().join(DEPLOYMENT_RECORD)).unwrap();
    crate::state_reach(
        dir.path(),
        "did:key:z6MkOwn",
        crate::StatedReach {
            interface: Some("100.64.0.7".parse().unwrap()),
            address: Some("203.0.113.9:7400".parse().unwrap()),
        },
    )
    .unwrap();
    assert_eq!(
        std::fs::read(dir.path().join(DEPLOYMENT_RECORD)).unwrap(),
        before,
        "a home on an external cluster keeps no reach"
    );
}
