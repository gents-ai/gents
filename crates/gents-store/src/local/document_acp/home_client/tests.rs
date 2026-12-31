#[cfg(all(feature = "vera", feature = "http-server"))]
mod shared_host;

use std::num::NonZeroU64;

use gents_protocol::schemas::HomePolicyIds;

use super::VeraHomeTrust;
use crate::local::document_acp::{
    policy_ids_for_connection, DocumentAcpError, SharedDevice, VeraConnection,
};
use crate::local::store_migration::DeploymentMode;

fn home() -> VeraHomeTrust {
    VeraHomeTrust {
        genesis: [1; 32],
        epoch_length: NonZeroU64::new(64).unwrap(),
        historical_key: "0a".repeat(crate::local::document_acp::CONSENSUS_KEY_BYTES),
        activation_commitment: [2; 32],
        committee: "c0ffee".into(),
        creator: [3; 32],
    }
}

fn client() -> VeraConnection {
    VeraConnection::Client {
        rpc_url: "http://127.0.0.1:26657".into(),
        deployment: 9403,
        home: home(),
    }
}

#[test]
fn a_client_connection_round_trips_and_hosts_no_node() {
    let connection = client();
    connection.validate().unwrap();
    let json = serde_json::to_value(&connection).unwrap();
    assert_eq!(json["role"], "client");
    assert_eq!(json["rpc_url"], "http://127.0.0.1:26657");
    assert_eq!(
        serde_json::from_value::<VeraConnection>(json).unwrap(),
        connection
    );
    assert!(connection.is_external());
    assert!(!connection.is_creator());
    assert_eq!(connection.shared_account(), None);
    assert_eq!(
        connection.rpc_urls(),
        Some(["http://127.0.0.1:26657".to_owned()].as_slice())
    );
}

#[test]
fn a_client_names_the_policies_its_host_is_seeded_with() {
    assert_eq!(
        policy_ids_for_connection(Some(&client())),
        policy_ids_for_connection(Some(&VeraConnection::default())),
    );
    assert_eq!(
        policy_ids_for_connection(Some(&client())),
        HomePolicyIds::embedded_vera()
    );
}

#[test]
fn a_client_record_reopens_without_held_keys() {
    let store = tempfile::tempdir().unwrap();
    let deployment = crate::local::document_acp::Deployment {
        consensus_key: home().historical_key,
        keys: None,
        connection: client(),
        transport: None,
        listen: None,
        interface: None,
        dialable: None,
        devices: Vec::new(),
        membership: None,
        joined: false,
        pending: None,
        pending_handover: None,
        pending_device_add: None,
        pending_pairing_grants: Vec::new(),
    };
    crate::local::document_acp::record(store.path(), &deployment).unwrap();
    assert_eq!(
        crate::local::document_acp::recorded_deployment(store.path()).unwrap(),
        Some(deployment.clone())
    );
    assert_eq!(
        crate::local::store_migration::deployment_mode_of(&deployment),
        DeploymentMode::VeraHomeClient
    );
}

#[test]
fn a_damaged_client_connection_is_refused() {
    let refused = |connection: VeraConnection| connection.validate().unwrap_err();
    let with = |change: &dyn Fn(&mut String, &mut u64, &mut VeraHomeTrust)| {
        let VeraConnection::Client {
            mut rpc_url,
            mut deployment,
            mut home,
        } = client()
        else {
            unreachable!()
        };
        change(&mut rpc_url, &mut deployment, &mut home);
        VeraConnection::Client {
            rpc_url,
            deployment,
            home,
        }
    };
    assert!(matches!(
        refused(with(&|url, _, _| *url = "ftp://127.0.0.1".into())),
        DocumentAcpError::InvalidRpcUrl { .. }
    ));
    assert!(matches!(
        refused(with(&|url, _, _| *url = "HTTP://127.0.0.1:1/".into())),
        DocumentAcpError::InvalidRpcUrl { .. }
    ));
    for damaged in [
        with(&|_, deployment, _| *deployment = 0),
        with(&|_, _, home| home.historical_key = "0a".into()),
        with(&|_, _, home| home.historical_key = home.historical_key.to_uppercase()),
        with(&|_, _, home| home.historical_key = format!("0x{}", home.historical_key)),
    ] {
        assert!(matches!(
            refused(damaged),
            DocumentAcpError::InvalidClusterTrust { .. }
        ));
    }
    for damaged in [
        with(&|_, _, home| home.committee.clear()),
        with(&|_, _, home| home.committee = "C0FFEE".into()),
    ] {
        assert!(matches!(
            refused(damaged),
            DocumentAcpError::InvalidHomeTrust {
                what: "committee",
                ..
            }
        ));
    }
    let undecodable = refused(with(&|_, _, home| home.committee = "xyz".into()));
    assert!(matches!(
        std::error::Error::source(&undecodable)
            .and_then(|source| source.downcast_ref::<hex::FromHexError>()),
        Some(hex::FromHexError::OddLength)
    ));
    assert!(!VeraConnection::Shared {
        account: identity::Did::new("did:key:z6MkeXBLjYiSvqnhFb6D7sHm8yKm4jV45wwBFRaatf1cfZ76")
            .unwrap(),
        device: SharedDevice::Active,
    }
    .is_external());
}

#[test]
fn a_served_address_is_kept_in_the_spelling_validation_takes() {
    for (address, url) in [
        ("127.0.0.1:80", "http://127.0.0.1"),
        ("127.0.0.1:26657", "http://127.0.0.1:26657"),
        ("[::1]:26657", "http://[::1]:26657"),
    ] {
        let rpc_url = super::served_at(address.parse().unwrap()).unwrap();
        assert_eq!(rpc_url, url);
        VeraConnection::Client {
            rpc_url,
            deployment: 9403,
            home: home(),
        }
        .validate()
        .unwrap();
    }
}

#[cfg(feature = "vera")]
#[test]
fn a_home_trust_that_does_not_verify_keeps_the_provider_refusal() {
    let refused = home().verified().unwrap_err();
    assert!(matches!(
        refused,
        DocumentAcpError::InvalidHomeTrust {
            what: "committee schedule",
            ..
        }
    ));
    assert!(std::error::Error::source(&refused).is_some());
}
