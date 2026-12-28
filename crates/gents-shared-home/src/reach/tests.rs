#[cfg(feature = "vera")]
mod home;
#[cfg(feature = "vera")]
mod moved;

use std::net::SocketAddr;

use gents_store::local::document_acp::{
    record, recorded_deployment, Deployment, DevicePart, DocumentAcpError, HeldKeys, HomeDevice,
    SharedDevice, VeraConnection,
};

use super::{
    dialed, follow, home_reach, listen_port, reach, restarts_fresh, state_reach, wait_delay,
    HomeReach, Host, Port, Reach, StatedReach,
};
use crate::recorded_devices;

const NODE: &str = "did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK";
const OTHER: &str = "did:key:z6MkfXG2FkNy3u7Eg3jm8e2YQpGz7Z1JqWgHDAP1hLk9r2bR";

fn at(port: u64) -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], u16::try_from(port).expect("port")))
}

fn device(node: &str, address: SocketAddr, part: DevicePart) -> HomeDevice {
    HomeDevice {
        key: format!("key of {node}"),
        address,
        node: node.into(),
        part,
        hub: None,
        peer_address: None,
        peer_address_written: None,
        node_document: None,
        replaced: Vec::new(),
    }
}

/// A shared home's record whose device listens at `listen`, is stated to be
/// dialed at `dialable` and is listed at `listed`, beside one other device.
fn shared(
    listen: Option<SocketAddr>,
    dialable: Option<SocketAddr>,
    listed: SocketAddr,
) -> Deployment {
    Deployment {
        consensus_key: "recorded".into(),
        keys: Some(HeldKeys::Sealed),
        joined: false,
        connection: VeraConnection::Shared {
            account: identity::Did::new("did:key:z6MkeXBLjYiSvqnhFb6D7sHm8yKm4jV45wwBFRaatf1cfZ76")
                .unwrap(),
            device: SharedDevice::Active,
        },
        transport: None,
        listen,
        interface: None,
        dialable,
        devices: vec![
            device(NODE, listed, DevicePart::Active),
            device(OTHER, at(4001), DevicePart::Backup),
        ],
        membership: None,
        pending: None,
        pending_handover: None,
        pending_device_add: None,
        pending_pairing_grants: Vec::new(),
    }
}

#[test]
fn the_port_a_start_listens_on_matches_the_lean_model() {
    gents_lean_vocab::families::home_reach_listen_port::replay::<Port>(|input| {
        listen_port(input.kept, input.free, input.dialed)
    });
}

#[test]
fn a_start_refused_its_listener_restarts_as_the_lean_model_decides() {
    gents_lean_vocab::families::home_reach_restarts_fresh::replay::<Port>(|input| {
        restarts_fresh(input.asked, input.dialed)
    });
}

#[test]
fn the_wait_for_a_held_port_matches_the_lean_model() {
    gents_lean_vocab::families::home_reach_wait_delay_ms::replay(|input| {
        u32::try_from(input.attempt)
            .ok()
            .and_then(wait_delay)
            .map(|delay| u64::try_from(delay.as_millis()).expect("milliseconds"))
    });
}

#[test]
fn only_the_active_device_of_a_home_that_lists_another_is_dialed() {
    let listing = shared(Some(at(4000)), None, at(4000));
    assert!(dialed(&listing, NODE));

    let mut alone = listing.clone();
    alone.devices.truncate(1);
    assert!(!dialed(&alone, NODE));

    let mut backup = listing.clone();
    backup.connection = VeraConnection::Shared {
        account: identity::Did::new("did:key:z6MkeXBLjYiSvqnhFb6D7sHm8yKm4jV45wwBFRaatf1cfZ76")
            .unwrap(),
        device: SharedDevice::Backup { active: at(4001) },
    };
    assert!(!dialed(&backup, NODE));

    let mut solo = listing;
    solo.connection = VeraConnection::default();
    assert!(!dialed(&solo, NODE));
}

#[test]
fn who_reaches_an_address_matches_the_lean_model() {
    gents_lean_vocab::families::home_reach_reach::replay::<Host, Reach>(|input| reach(input.host));
}

#[test]
fn what_a_home_keeps_of_its_listener_matches_the_lean_model() {
    use gents_lean_vocab::families::home_reach_follow as family;
    family::replay(|input| {
        let mut deployment = shared(input.listen.map(at), input.stated.map(at), at(input.listed));
        let before = deployment.clone();
        let changed = follow(&mut deployment, at(input.bound), NODE).expect("a listed device");
        assert_eq!(changed, deployment != before, "{input:?}");
        assert_eq!(deployment.devices[1], before.devices[1], "{input:?}");
        family::Kept {
            listen: deployment.listen.map(|listen| listen.port().into()),
            listed: deployment.devices[0].address.port().into(),
        }
    });
}

#[test]
fn a_home_whose_list_does_not_name_its_device_once_is_damaged() {
    let mut unlisted = shared(Some(at(4000)), None, at(4000));
    unlisted.devices.remove(0);
    let mut twice = shared(Some(at(4000)), None, at(4000));
    twice
        .devices
        .push(device(NODE, at(4002), DevicePart::Backup));
    for mut damaged in [unlisted, twice] {
        assert!(matches!(
            follow(&mut damaged, at(4000), NODE),
            Err(DocumentAcpError::DevicesDamaged)
        ));
    }
}

#[test]
fn a_stated_reach_is_kept_and_lists_the_device_where_it_is_dialed() {
    let data = tempfile::tempdir().unwrap();
    record(data.path(), &shared(Some(at(4000)), None, at(4000))).unwrap();
    let stated = StatedReach {
        interface: Some("192.0.2.4".parse().unwrap()),
        address: Some("203.0.113.9:7400".parse().unwrap()),
    };
    state_reach(data.path(), NODE, stated).unwrap();

    let kept = recorded_deployment(data.path()).unwrap().unwrap();
    assert_eq!(
        (kept.interface, kept.dialable),
        (stated.interface, stated.address)
    );
    assert_eq!(kept.listen, Some(at(4000)));
    let listed = recorded_devices(data.path()).unwrap();
    assert_eq!(listed[0].address, stated.address.unwrap());
    assert_eq!(listed[1].address, at(4001));
    assert_eq!(
        home_reach(data.path()).unwrap(),
        Some(HomeReach {
            listen: at(4000),
            listed: stated.address.unwrap(),
            reach: Reach::OtherMachines,
        })
    );

    state_reach(data.path(), NODE, StatedReach::default()).unwrap();
    let kept = recorded_deployment(data.path()).unwrap().unwrap();
    assert_eq!((kept.interface, kept.dialable), (None, None));
    assert_eq!(recorded_devices(data.path()).unwrap()[0].address, at(4000));
}

#[test]
fn a_home_on_one_device_states_no_reach() {
    let data = tempfile::tempdir().unwrap();
    let mut solo = shared(None, None, at(4000));
    solo.connection = VeraConnection::default();
    solo.devices.clear();
    record(data.path(), &solo).unwrap();
    state_reach(
        data.path(),
        NODE,
        StatedReach {
            interface: None,
            address: Some("203.0.113.9:7400".parse().unwrap()),
        },
    )
    .unwrap();
    assert_eq!(recorded_deployment(data.path()).unwrap().unwrap(), solo);
    assert_eq!(home_reach(data.path()).unwrap(), None);
    state_reach(
        tempfile::tempdir().unwrap().path(),
        NODE,
        StatedReach::default(),
    )
    .unwrap();
}

#[test]
fn an_address_that_names_no_host_reaches_nobody() {
    let data = tempfile::tempdir().unwrap();
    let everywhere: SocketAddr = "0.0.0.0:4000".parse().unwrap();
    record(data.path(), &shared(Some(everywhere), None, everywhere)).unwrap();
    assert_eq!(
        home_reach(data.path()).unwrap().map(|home| home.reach),
        Some(Reach::Nobody)
    );
}
