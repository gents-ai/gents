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
    let data = recorded(VeraConnection::Solo, Vec::new());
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
    list_own_hub(data.path(), Some(hub.clone())).unwrap();
    assert_eq!(listed_hubs(data.path()).unwrap(), vec![hub.clone()]);
    let listed = recorded_devices(data.path()).unwrap();
    assert_eq!(listed[0].hub.as_deref(), Some(hub.as_str()));
    assert_eq!(listed[1].hub, None);

    list_own_hub(data.path(), None).unwrap();
    assert!(listed_hubs(data.path()).unwrap().is_empty());
    let solo = recorded(VeraConnection::Solo, Vec::new());
    assert!(matches!(
        list_own_hub(solo.path(), Some(hub)),
        Err(DocumentAcpError::NotShared)
    ));
}
