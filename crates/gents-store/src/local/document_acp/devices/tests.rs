use std::net::SocketAddr;

use super::{list_device, list_own_hub, listed_hubs, recorded_devices, DevicePart, HomeDevice};
use crate::local::document_acp::{
    record, Deployment, DocumentAcpError, SharedDevice, VeraConnection,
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
            keys: Some(crate::local::document_acp::HeldKeys::Sealed),
            connection,
            transport: None,
            listen: devices.first().map(|device| device.address),
            interface: None,
            dialable: None,
            devices,
            membership: None,
            pending: None,
            pending_handover: None,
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
    assert!(std::fs::read_dir(data.path()).unwrap().all(|entry| !entry
        .unwrap()
        .file_name()
        .to_string_lossy()
        .ends_with(".new")));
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
