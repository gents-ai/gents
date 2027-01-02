use std::sync::Arc;

use identity::{Identity as _, RawIdentity};
use serde::{Deserialize, Serialize};

use super::{admit, enter, record, Deployment, DocumentAcp, DocumentAcpError};
use crate::identity::{KeyIdentity, NodeIdentity, RegisteredIdentity};
use crate::local::home::StoredInitConfig;

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Record {
    Fresh,
    CreatedOnNodeStore,
    CreatedOnEmbeddedVera,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Provider {
    NodeStore,
    EmbeddedVera,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Admission {
    NodeStore,
    EmbeddedVera,
    SwitchRefused,
    VeraUnavailable,
    NodeKeyCannotSign,
}

fn document_acp(provider: Provider) -> DocumentAcp {
    match provider {
        Provider::NodeStore => DocumentAcp::Local,
        Provider::EmbeddedVera => DocumentAcp::Vera,
    }
}

fn enclave_like_identity() -> Arc<dyn NodeIdentity> {
    let raw = RawIdentity::from_secp256r1(crypto::generate_secp256r1().unwrap()).unwrap();
    let did = raw.did().unwrap().to_string();
    defra_core::signing::store_identity(
        &did,
        defra_core::signing::SigningConfig {
            key_type: defra_core::signing::SigningKeyType::Secp256r1,
            private_key_bytes: defra_core::signing::SigningConfig::private_key_bytes_from_vec(
                raw.private_key_bytes(),
            ),
            public_key_bytes: raw.public_key_bytes(),
            public_key_hex: String::new(),
            remote_signer: None,
            signing_authorization: None,
        },
    )
    .unwrap();
    Arc::new(RegisteredIdentity::from_registered_did(&did, None).unwrap())
}

#[test]
fn admission_matches_the_lean_model() {
    let keys = tempfile::tempdir().unwrap();
    let signing: Arc<dyn NodeIdentity> =
        Arc::new(KeyIdentity::load_or_create(keys.path().join("node.key"), None).unwrap());
    let enclave_like = enclave_like_identity();
    gents_lean_vocab::families::document_acp_choice_admit::replay::<Admission, Provider, Record>(
        |input| {
            let store = tempfile::tempdir().unwrap();
            if matches!(input.store, Record::CreatedOnEmbeddedVera) {
                record(
                    store.path(),
                    &Deployment {
                        consensus_key: "recorded".into(),
                        keys: Some(super::HeldKeys::Sealed),
                        joined: false,
                        connection: Default::default(),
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
            let node = if input.node_key_signs {
                &signing
            } else {
                &enclave_like
            };
            let admitted = admit(
                store.path(),
                matches!(input.store, Record::Fresh),
                document_acp(input.requested),
                node.as_ref(),
                input.available,
            );
            let entered = enter(
                match input.store {
                    Record::Fresh => None,
                    Record::CreatedOnNodeStore => Some(DocumentAcp::Local),
                    Record::CreatedOnEmbeddedVera => Some(DocumentAcp::Vera),
                },
                document_acp(input.requested),
                input.available,
                input.node_key_signs,
            );
            let [admitted, entered] = [admitted, entered].map(|decided| match decided {
                Ok(DocumentAcp::Local) => Admission::NodeStore,
                Ok(DocumentAcp::Vera) => Admission::EmbeddedVera,
                Err(DocumentAcpError::Switch { .. }) => Admission::SwitchRefused,
                Err(DocumentAcpError::Unavailable) => Admission::VeraUnavailable,
                Err(DocumentAcpError::NodeKeyCannotSign { .. }) => Admission::NodeKeyCannotSign,
                Err(error) => panic!("{input:?}: {error}"),
            });
            assert_eq!(
                admitted, entered,
                "{input:?}: the init config's choice is entered as its store admits it"
            );
            admitted
        },
    );
}

#[test]
fn the_choice_round_trips_through_the_init_config() {
    let unrecorded = serde_json::json!({
        "home": "/home",
        "node_name": "node",
        "node_did": "did:key:node",
        "key_path": null,
        "tool_ceiling": "meta-only",
        "tool_root": null,
    });
    let config: StoredInitConfig = serde_json::from_value(unrecorded.clone()).unwrap();
    assert_eq!(config.document_acp, DocumentAcp::Local);
    assert_eq!(serde_json::to_value(&config).unwrap(), unrecorded);

    let mut recorded = unrecorded;
    recorded["document_acp"] = "vera".into();
    let config: StoredInitConfig = serde_json::from_value(recorded.clone()).unwrap();
    assert_eq!(config.document_acp, DocumentAcp::Vera);
    assert_eq!(serde_json::to_value(&config).unwrap(), recorded);
}

#[test]
fn embedded_vera_deployment_records_preserve_sealed_bulletin_opt_in() {
    use super::{recorded_deployment, VeraConnection};

    let ordinary = serde_json::json!({"role": "solo"});
    let connection: VeraConnection = serde_json::from_value(ordinary.clone()).unwrap();
    assert_eq!(
        connection,
        VeraConnection::Solo {
            sealed_bulletin: false
        }
    );
    assert_eq!(serde_json::to_value(&connection).unwrap(), ordinary);

    let mut sealed = ordinary;
    sealed["sealed_bulletin"] = true.into();
    let deployment = Deployment {
        consensus_key: "recorded".into(),
        keys: Some(super::HeldKeys::Sealed),
        joined: false,
        connection: serde_json::from_value(sealed.clone()).unwrap(),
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
    };
    let store = tempfile::tempdir().unwrap();
    record(store.path(), &deployment).unwrap();
    let reopened = recorded_deployment(store.path()).unwrap().unwrap();
    assert_eq!(reopened, deployment);
    assert_eq!(serde_json::to_value(&reopened.connection).unwrap(), sealed);
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Reported {
    Absent,
    Named,
    Unavailable,
}

#[test]
fn the_reported_delegation_audience_matches_the_lean_model() {
    use gents_protocol::delegation_audience::{DelegationAudience, ReportedDelegationAudience};
    gents_lean_vocab::families::identity_user_delegation_status_reports::replay::<Provider, Reported>(
        |input| {
            let audience = input.node_reports_audience.then(|| DelegationAudience {
                worker: "did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK".into(),
                deployment: 7,
                genesis_id: None,
            });
            match super::status_reports(document_acp(input.provider), audience.clone()) {
                ReportedDelegationAudience::Absent => Reported::Absent,
                ReportedDelegationAudience::Named(named) => {
                    assert_eq!(Some(named), audience);
                    Reported::Named
                }
                ReportedDelegationAudience::Unavailable => Reported::Unavailable,
            }
        },
    );
}

#[test]
fn signing_with_a_held_user_key_matches_the_lean_model() {
    gents_lean_vocab::families::identity_user_delegation_runtime_signs_with_held_user_key::replay::<
        Provider,
    >(
        |input| match super::runtime_signs_with_held_user_key(document_acp(input.provider)) {
            Ok(()) => true,
            Err(DocumentAcpError::HeldUserKey) => false,
            Err(error) => panic!("{error}"),
        },
    );
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Author {
    User,
    Node,
    Agent,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Presented {
    IdentityToken,
    Delegation,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Edge {
    Unchanged,
    DelegationRequired,
}

#[test]
fn the_http_edge_matches_the_lean_model() {
    use crate::config_client::user_write::Author as Caller;
    gents_lean_vocab::families::identity_user_delegation_edge::replay::<
        Author,
        Edge,
        Presented,
        Provider,
    >(|input| {
        let caller = match input.author {
            Author::User => Caller::User,
            Author::Node => Caller::Node,
            Author::Agent => Caller::Agent,
        };
        let presented = match input.presented {
            Presented::IdentityToken => super::Presented::IdentityToken,
            Presented::Delegation => super::Presented::Delegation,
        };
        match super::edge(document_acp(input.provider), caller, presented) {
            Ok(()) => Edge::Unchanged,
            Err(DocumentAcpError::DelegationRequired) => Edge::DelegationRequired,
            Err(error) => panic!("{error}"),
        }
    });
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Publication {
    Proceeds,
    AwaitsTransportGrants,
}

#[test]
fn node_publication_matches_the_lean_model() {
    gents_lean_vocab::families::identity_node_publication_publication::replay::<
        Provider,
        Publication,
    >(|input| {
        match super::publication_with_admission(document_acp(input.provider), input.admitted) {
            super::Publication::Proceeds => Publication::Proceeds,
            super::Publication::AwaitsTransportGrants => Publication::AwaitsTransportGrants,
        }
    });
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Route {
    Direct,
    OwnerStaged,
}

#[test]
fn configuration_grant_route_matches_the_lean_model() {
    gents_lean_vocab::families::identity_owner_staged_configuration_grant_route::replay::<
        Provider,
        Route,
    >(|input| {
        match super::configuration_grant_route(document_acp(input.provider), input.actor_owns) {
            super::ConfigurationGrantRoute::Direct => Route::Direct,
            super::ConfigurationGrantRoute::OwnerStaged => Route::OwnerStaged,
        }
    });
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Periodic {
    RegistryHeartbeat,
    EndpointHeartbeat,
    Directory,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Loop {
    Beats,
    Idle,
}

#[test]
fn access_wakes_match_the_lean_model() {
    gents_lean_vocab::families::access_wake_listens::replay::<Provider>(|input| {
        super::access_wakes(document_acp(input.provider))
    });
}

#[test]
fn periodic_publication_matches_the_lean_model() {
    gents_lean_vocab::families::identity_node_publication_periodic::replay::<
        Loop,
        Periodic,
        Provider,
    >(|input| {
        let periodic = match input.periodic {
            Periodic::RegistryHeartbeat => super::Periodic::RegistryHeartbeat,
            Periodic::EndpointHeartbeat => super::Periodic::EndpointHeartbeat,
            Periodic::Directory => super::Periodic::Directory,
        };
        match super::periodic(document_acp(input.provider), periodic) {
            super::PeriodicLoop::Beats => Loop::Beats,
            super::PeriodicLoop::Idle => Loop::Idle,
        }
    });
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Root {
    Created,
    Absent,
}

#[test]
fn enrollment_root_matches_the_lean_model() {
    gents_lean_vocab::families::identity_node_publication_enrollment_root::replay::<Provider, Root>(
        |input| match super::enrollment_root(document_acp(input.provider)) {
            super::EnrollmentRoot::Created => Root::Created,
            super::EnrollmentRoot::Absent => Root::Absent,
        },
    );
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum EnrollmentRequest {
    Offer,
    Request,
    Decision,
    Pending,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Answer {
    Served,
    PeerNetworkingUnavailable,
}

#[test]
fn enrollment_matches_the_lean_model() {
    gents_lean_vocab::families::identity_node_publication_enrollment::replay::<
        Answer,
        EnrollmentRequest,
        Provider,
    >(|input| {
        let request = match input.enrollment_request {
            EnrollmentRequest::Offer => super::EnrollmentRequest::Offer,
            EnrollmentRequest::Request => super::EnrollmentRequest::Request,
            EnrollmentRequest::Decision => super::EnrollmentRequest::Decision,
            EnrollmentRequest::Pending => super::EnrollmentRequest::Pending,
        };
        match super::enrollment(document_acp(input.provider), request) {
            super::EnrollmentAnswer::Served => Answer::Served,
            super::EnrollmentAnswer::PeerNetworkingUnavailable => Answer::PeerNetworkingUnavailable,
        }
    });
}

#[test]
fn what_a_person_reads_names_no_internals() {
    let path = std::path::PathBuf::from("/home/data/vera/node");
    let refusals = [
        DocumentAcpError::Switch {
            recorded: DocumentAcp::Local,
            requested: DocumentAcp::Vera,
        },
        DocumentAcpError::Unavailable,
        DocumentAcpError::NodeKeyCannotSign {
            node: "did:key:z6Mk".into(),
        },
        DocumentAcpError::HeldUserKey,
        DocumentAcpError::DelegationRequired,
        DocumentAcpError::TransportGrantsAwaitProvider,
        DocumentAcpError::DeploymentDiffers {
            what: "consensus key",
        },
        DocumentAcpError::DeploymentMissing { path: path.clone() },
        DocumentAcpError::DeploymentReplaced { path: path.clone() },
        DocumentAcpError::OldEmbeddedHome { path },
        DocumentAcpError::KeysLocked { code: -25308 },
        DocumentAcpError::KeysUnreadable("unreadable".into()),
        DocumentAcpError::KeysMissing,
        DocumentAcpError::PairingRequired,
        DocumentAcpError::NotShared,
        DocumentAcpError::NotActive,
        DocumentAcpError::AccountKeyElsewhere,
        DocumentAcpError::PairingNotRegistered,
        DocumentAcpError::NotPaired("restart failed".into()),
        DocumentAcpError::PairingDamaged,
        DocumentAcpError::PairingUnsealed,
        DocumentAcpError::PairingWrongKey,
        DocumentAcpError::PairingNotOpened,
        DocumentAcpError::PairingMismatch,
        DocumentAcpError::PairingNotFromActive,
        DocumentAcpError::PairingOtherAccount,
        DocumentAcpError::PairingTooLarge,
        DocumentAcpError::PairingWithoutAddress,
        DocumentAcpError::DevicesDamaged,
        DocumentAcpError::ListenerTaken,
        DocumentAcpError::PortHeld { port: 7001 },
        DocumentAcpError::TooManyDevices,
        DocumentAcpError::HomeMoving,
        DocumentAcpError::HomeStopped,
        DocumentAcpError::KeysDamaged,
        DocumentAcpError::KeysNotKept("not kept".into()),
        DocumentAcpError::KeysNotCreated("not created".into()),
    ];
    let delegation = [crate::config_client::DelegationError::AudienceUnavailable];
    let read = refusals
        .iter()
        .map(ToString::to_string)
        .chain(delegation.iter().map(ToString::to_string))
        .chain([
            gents_protocol::failure_text::REFUSED_FOR_A_PERSON.to_owned(),
            crate::config_client::owed::OWED_FAILED_FOR_A_PERSON.to_owned(),
        ]);
    for text in read {
        let lowered = text.replace("/home/data/vera/node", "").to_lowercase();
        let words: Vec<&str> = lowered
            .split(|c: char| !c.is_alphanumeric())
            .filter(|word| !word.is_empty())
            .collect();
        for internal in [
            "vera",
            "defradb",
            "pinc",
            "acp",
            "delegation",
            "audience",
            "registration",
            "deployment",
            "credential",
            "chain",
        ] {
            assert!(!words.contains(&internal), "{text:?} names {internal:?}");
        }
        assert!(!lowered.contains("access control"), "{text:?}");
    }
}

#[test]
fn started_node_acceptance_matches_the_lean_model() {
    gents_lean_vocab::families::document_acp_choice_accepts_deployment::replay(|input| {
        super::accepts_deployment(input.external, input.hosted, input.same_deployment)
    });
}

#[test]
fn policy_ids_match_the_lean_model() {
    gents_lean_vocab::families::document_acp_choice_policy_ids::replay::<super::PolicyIds, Provider>(
        |input| super::policy_ids(document_acp(input.provider)),
    );
}

#[test]
fn the_built_in_definer_matches_the_lean_model() {
    gents_lean_vocab::families::document_acp_choice_built_in_definer::replay(|input| {
        super::built_in_definer(input.client)
    });
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum RecordLayout {
    Current,
    OldExternalHost,
    OldExternalFollower,
    OldEmbeddedRole,
    OldSoloMissingKeys,
    DamagedSharedMissingKeys,
    Malformed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum RecordCompatibility {
    Compatible,
    OtherVersion,
    Corrupt,
}

#[test]
fn record_compatibility_matches_the_lean_model() {
    use gents_protocol::operations::install_repair::IncompatibleStoreKind;
    gents_lean_vocab::families::document_acp_choice_record_compatibility::replay::<
        RecordCompatibility,
        RecordLayout,
    >(|input| {
        let store = tempfile::tempdir().unwrap();
        let bytes = match input.record_layout {
            RecordLayout::Current => serde_json::to_vec(&Deployment {
                consensus_key: "recorded".into(),
                keys: Some(super::HeldKeys::Sealed),
                joined: false,
                connection: Default::default(),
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
            })
            .unwrap(),
            RecordLayout::OldExternalHost => serde_json::to_vec(&serde_json::json!({
                "consensus_key": "recorded",
                "connection": {
                    "role": "externalhost",
                    "rpc_urls": ["http://127.0.0.1:26657"],
                    "deployment": 1,
                    "consensus_key": "recorded"
                }
            }))
            .unwrap(),
            RecordLayout::OldExternalFollower => serde_json::to_vec(&serde_json::json!({
                "consensus_key": "recorded",
                "connection": {
                    "role": "externalfollower",
                    "rpc_urls": ["http://127.0.0.1:26657"]
                }
            }))
            .unwrap(),
            RecordLayout::OldEmbeddedRole => serde_json::to_vec(&serde_json::json!({
                "consensus_key": "recorded",
                "connection": {
                    "role": "host",
                    "account": "did:key:z6MkAccount"
                }
            }))
            .unwrap(),
            RecordLayout::OldSoloMissingKeys => serde_json::to_vec(&serde_json::json!({
                "consensus_key": "recorded",
                "connection": { "role": "solo" }
            }))
            .unwrap(),
            RecordLayout::DamagedSharedMissingKeys => serde_json::to_vec(&serde_json::json!({
                "consensus_key": "recorded",
                "connection": {
                    "role": "shared",
                    "account": "did:key:z6MkAccount",
                    "device": { "part": "active" }
                }
            }))
            .unwrap(),
            RecordLayout::Malformed => b"{not-valid-json".to_vec(),
        };
        let path = store.path().join(super::DEPLOYMENT_RECORD);
        std::fs::write(&path, &bytes).unwrap();
        let before_entries: std::collections::BTreeSet<_> = std::fs::read_dir(store.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        let outcome = match super::recorded_deployment(store.path()) {
            Ok(Some(_)) => RecordCompatibility::Compatible,
            Ok(None) => panic!("{input:?}: expected a recorded deployment"),
            Err(error) => match error.refusal() {
                Some(IncompatibleStoreKind::OtherVersionSchema) => {
                    RecordCompatibility::OtherVersion
                }
                Some(IncompatibleStoreKind::UnsupportedOrCorrupt) => RecordCompatibility::Corrupt,
                other => panic!("{input:?}: unexpected refusal {other:?} ({error})"),
            },
        };
        if outcome != RecordCompatibility::Compatible {
            assert!(super::update_deployment_if_present(store.path(), |_| Ok(Some(()))).is_err());
        }
        let after_entries: std::collections::BTreeSet<_> = std::fs::read_dir(store.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(
            after_entries, before_entries,
            "compatibility refusal must not create lock or staging files"
        );
        assert_eq!(
            std::fs::read(&path).unwrap(),
            bytes,
            "refusal leaves the home record untouched"
        );
        outcome
    });
}

#[test]
fn concurrent_deployment_updates_lose_no_fields_or_corrupt_record() {
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};

    let store = tempfile::tempdir().unwrap();
    let initial_listen = SocketAddr::from((Ipv4Addr::LOCALHOST, 4100));
    let account =
        identity::Did::new("did:key:z6MkoAccount0000000000000000000000000000000000000").unwrap();
    let own_device = super::HomeDevice {
        key: "00".repeat(32),
        address: initial_listen,
        peer_address: None,
        peer_address_written: None,
        node: "did:key:z6MkOwn".into(),
        node_document: None,
        part: super::DevicePart::Active,
        hub: None,
        replaced: Vec::new(),
    };
    record(
        store.path(),
        &Deployment {
            consensus_key: "recorded".into(),
            keys: Some(super::HeldKeys::Sealed),
            joined: false,
            connection: super::VeraConnection::Shared {
                account,
                device: super::SharedDevice::Active,
            },
            transport: None,
            listen: Some(initial_listen),
            interface: None,
            dialable: None,
            devices: vec![own_device],
            membership: None,
            pending: None,
            pending_handover: None,
            pending_device_add: None,
            pending_pairing_grants: Vec::new(),
        },
    )
    .unwrap();

    let data = store.path().to_path_buf();
    let dialable = SocketAddr::from((Ipv4Addr::new(203, 0, 113, 9), 7400));
    let hub = "peer1@203.0.113.9:9172".to_owned();
    std::thread::scope(|scope| {
        let data_a = data.clone();
        let a = scope.spawn(move || {
            for index in 1..=20u16 {
                super::update_deployment(&data_a, |deployment| {
                    deployment.devices.push(super::HomeDevice {
                        key: format!("{index:064x}"),
                        address: SocketAddr::from((Ipv4Addr::LOCALHOST, 5000 + index)),
                        peer_address: None,
                        peer_address_written: None,
                        node: format!("did:key:z6MkBackup{index}"),
                        node_document: None,
                        part: super::DevicePart::Backup,
                        hub: None,
                        replaced: Vec::new(),
                    });
                    Ok(Some(()))
                })
                .unwrap();
            }
        });
        let data_b = data.clone();
        let b = scope.spawn(move || {
            for _ in 0..20 {
                super::update_deployment_if_present(&data_b, |deployment| {
                    deployment.interface = Some(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)));
                    deployment.dialable = Some(dialable);
                    if let Some(own) = deployment
                        .devices
                        .iter_mut()
                        .find(|device| device.node == "did:key:z6MkOwn")
                    {
                        own.address = dialable;
                    }
                    Ok(Some(()))
                })
                .unwrap();
            }
        });
        let data_c = data.clone();
        let hub_c = hub.clone();
        let c = scope.spawn(move || {
            for _ in 0..20 {
                let hub_c = hub_c.clone();
                super::update_deployment(&data_c, |deployment| {
                    if let Some(own) = deployment
                        .devices
                        .iter_mut()
                        .find(|device| device.node == "did:key:z6MkOwn")
                    {
                        own.hub = Some(hub_c);
                    }
                    Ok(Some(()))
                })
                .unwrap();
            }
        });
        a.join().unwrap();
        b.join().unwrap();
        c.join().unwrap();
    });

    let final_record = super::recorded_deployment(store.path()).unwrap().unwrap();
    assert_eq!(final_record.dialable, Some(dialable));
    assert_eq!(final_record.devices.len(), 21);
    let own = final_record
        .devices
        .iter()
        .find(|device| device.node == "did:key:z6MkOwn")
        .unwrap();
    assert_eq!(own.address, dialable);
    assert_eq!(own.hub.as_deref(), Some(hub.as_str()));
}

fn home_entries(data: &std::path::Path) -> std::collections::BTreeSet<std::ffi::OsString> {
    std::fs::read_dir(data)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect()
}

#[test]
fn probe_held_keys_finds_nothing_in_a_home_without_a_deployment_record() {
    let home = tempfile::tempdir().unwrap();
    let key = crate::local::store_key::StoreKey::from_host(&[3; 32]).unwrap();
    let before = home_entries(home.path());

    super::probe_held_keys(home.path(), &key).unwrap();

    assert_eq!(
        home_entries(home.path()),
        before,
        "the probe creates nothing in the home"
    );
}

#[test]
fn probe_held_keys_skips_keys_sealed_under_the_store_key() {
    let home = tempfile::tempdir().unwrap();
    record(
        home.path(),
        &Deployment {
            consensus_key: "recorded".into(),
            keys: Some(super::HeldKeys::Sealed),
            joined: false,
            connection: Default::default(),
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
    let key = crate::local::store_key::StoreKey::from_host(&[3; 32]).unwrap();
    let record_path = home.path().join(super::DEPLOYMENT_RECORD);
    let record_bytes = std::fs::read(&record_path).unwrap();
    let before = home_entries(home.path());

    super::probe_held_keys(home.path(), &key).unwrap();

    assert_eq!(
        home_entries(home.path()),
        before,
        "the probe creates nothing in the home"
    );
    assert_eq!(
        std::fs::read(&record_path).unwrap(),
        record_bytes,
        "the probe leaves the deployment record untouched"
    );
    assert!(
        !home.path().join("vera").exists(),
        "keys sealed under the store key are read from no keyring"
    );
}
