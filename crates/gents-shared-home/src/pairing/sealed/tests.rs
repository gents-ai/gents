//! A sealed pairing opens only on the device that asked for it, for the
//! request it answers and the home it names, and reveals nothing without the
//! request's private key.

use std::net::{Ipv4Addr, SocketAddr};

use base64::Engine as _;
use gents_protocol::enrollment::{
    derive_decision_id, EnrollmentDecisionKind, EnrollmentDecisionRecord, EnrollmentRequestRecord,
    ENROLLMENT_PROTOCOL_VERSION, MAX_SEALED_ANSWER_CHARACTERS,
};
use vera_embedded::DeviceKey;

use gents_store::config_client::{signed_registration, ClientSigningCapability};
use gents_store::identity::{KeyIdentity, NodeIdentity};
use gents_store::local::document_acp::embedded_vera::{self, transport_key};
use gents_store::schema::catalog::SharedTransportHome;

use super::super::{encoding, DevicePart, DocumentAcpError, HomeDevice, Pairing};
use super::{open_ciphertext, open_pairing, seal_pairing, Header, PairingKey, Secret};

const OTHER_ACCOUNT: &str = "did:key:z6MkfXG2FkNy3u7Eg3jm8e2YQpGz7Z1JqWgHDAP1hLk9r2bR";

struct Devices {
    active: KeyIdentity,
    joining: KeyIdentity,
    account: ClientSigningCapability,
    account_secret: Vec<u8>,
}

impl Devices {
    fn new() -> Self {
        let account =
            identity::RawIdentity::from_private_key(crypto::generate_ed25519().unwrap()).unwrap();
        let account_secret = account.private_key_bytes().to_vec();
        Self {
            active: KeyIdentity::generate().unwrap(),
            joining: KeyIdentity::generate().unwrap(),
            account: ClientSigningCapability::from_ed25519_key(&account_secret).unwrap(),
            account_secret,
        }
    }

    fn account_did(&self) -> identity::Did {
        identity::Did::new(self.account.did()).unwrap()
    }

    /// What the active device would pair the joining device with.
    fn pairing(&self) -> Pairing {
        let device = DeviceKey::generate().unwrap();
        let deployment = embedded_vera::deployment(self.active.did(), None, None)
            .deal(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .unwrap();
        let (registration, device_node) = signed_registration(
            &self.account,
            &identity::Did::new(self.joining.did()).unwrap(),
        );
        Pairing {
            account: self.account_did(),
            consensus_key: "c0".repeat(48),
            devices: vec![
                HomeDevice {
                    key: "a1".repeat(32),
                    address: "127.0.0.1:4100".parse().unwrap(),
                    node: self.active.did().to_owned(),
                    part: DevicePart::Active,
                    hub: None,
                    peer_address: None,
                    peer_address_written: None,
                    node_document: None,
                    replaced: Vec::new(),
                },
                HomeDevice {
                    key: transport_key(&device),
                    address: "127.0.0.1:4200".parse().unwrap(),
                    node: self.joining.did().to_owned(),
                    part: DevicePart::Backup,
                    hub: None,
                    peer_address: None,
                    peer_address_written: None,
                    node_document: None,
                    replaced: Vec::new(),
                },
            ],
            device,
            deployment,
            active: "127.0.0.1:4100".parse().unwrap(),
            registration,
            transport: SharedTransportHome {
                account: self.account_did(),
                group: "group".into(),
                host_node: "host-node".into(),
                device_node,
            },
        }
    }

    /// The joining device's signed request, naming `key`.
    async fn request(&self, key: &PairingKey, nonce: &str) -> EnrollmentRequestRecord {
        let public_key = key.public_key();
        let mut request = EnrollmentRequestRecord {
            protocol_version: ENROLLMENT_PROTOCOL_VERSION,
            request_id: format!("enroll-{nonce}"),
            request_digest: String::new(),
            offer_id: "offer".into(),
            offer_token: "token".into(),
            challenge: "challenge".into(),
            network_id: "network".into(),
            admin_did: self.active.did().to_owned(),
            server_peer: "server".into(),
            candidate_did: self.joining.did().to_owned(),
            candidate_peer: "peer".into(),
            candidate_name: None,
            candidate_sealing_key: Some(public_key.x25519),
            candidate_sealing_kem_key: Some(public_key.ml_kem),
            candidate_listen: Some("127.0.0.1:4200".into()),
            candidate_ticket: "ticket".into(),
            owner_node_did: self.active.did().to_owned(),
            profile: "client".into(),
            client_nonce: nonce.into(),
            issued_at: "2030-01-01T00:00:00Z".into(),
            expires_at: "2030-01-01T01:00:00Z".into(),
            candidate_sig: Vec::new(),
        };
        request.request_digest = request.computed_digest();
        request.candidate_sig = self.joining.sign(&request.signing_payload()).await.unwrap();
        request
    }

    /// `signer`'s approval of `request` carrying `sealed`.
    async fn approval(
        &self,
        signer: &KeyIdentity,
        request: &EnrollmentRequestRecord,
        sealed: &str,
    ) -> EnrollmentDecisionRecord {
        let mut decision = EnrollmentDecisionRecord {
            protocol_version: ENROLLMENT_PROTOCOL_VERSION,
            decision_id: derive_decision_id(&request.request_id, &request.request_digest),
            request_id: request.request_id.clone(),
            request_digest: request.request_digest.clone(),
            network_id: request.network_id.clone(),
            admin_did: request.admin_did.clone(),
            candidate_did: request.candidate_did.clone(),
            candidate_peer: request.candidate_peer.clone(),
            owner_node_did: request.owner_node_did.clone(),
            decision: EnrollmentDecisionKind::Approved,
            authorization_sequence: 1,
            authorization_expires_at: "2030-01-02T00:00:00Z".into(),
            decided_at: "2030-01-01T00:01:00Z".into(),
            signer_did: request.admin_did.clone(),
            sealed_answer: Some(sealed.to_owned()),
            admin_sig: Vec::new(),
        };
        decision.admin_sig = signer.sign(&decision.signing_payload()).await.unwrap();
        decision
    }

    async fn open(
        &self,
        key: PairingKey,
        request: &EnrollmentRequestRecord,
        decision: &EnrollmentDecisionRecord,
    ) -> Result<Pairing, DocumentAcpError> {
        open_pairing(key, request, decision, &self.account_did(), &self.joining).await
    }
}

fn holds(haystack: &[u8], secret: &[u8]) -> bool {
    haystack
        .windows(secret.len())
        .any(|window| window == secret)
}

#[nuclei::test]
async fn the_requesting_device_opens_what_the_active_device_sealed() {
    let devices = Devices::new();
    let key = PairingKey::generate().unwrap();
    let request = devices.request(&key, "first").await;
    let pairing = devices.pairing();
    let seed = pairing.device.encode().to_vec();
    let validator_key = pairing.deployment.keys().validator_key().to_vec();
    let share = pairing.deployment.keys().share().to_vec();
    let record = pairing.deployment.record().to_vec();
    let listed = pairing.devices.clone();
    let (registration, transport) = (pairing.registration.clone(), pairing.transport.clone());

    let sealed = seal_pairing(pairing, &request).unwrap();
    assert!(sealed.len() <= MAX_SEALED_ANSWER_CHARACTERS);
    let wire = base64::engine::general_purpose::STANDARD
        .decode(&sealed)
        .unwrap();
    let (header, ciphertext) = Header::decode(&wire).unwrap();
    let classical_bytes =
        1 + 32 + 32 + 4 + header.account.len() + header.consensus_key.len() + ciphertext.len();
    assert_eq!(wire.len() - classical_bytes, 1088);
    assert!(matches!(
        sealed.len() - classical_bytes.div_ceil(3) * 4,
        1448 | 1452
    ));
    assert!(!record.is_empty());
    let decision = devices.approval(&devices.active, &request, &sealed).await;
    decision.validate_against_request(&request).unwrap();

    let opened = devices.open(key, &request, &decision).await.unwrap();
    assert_eq!(&*opened.device.encode(), seed.as_slice());
    assert_eq!(
        &*opened.deployment.keys().validator_key(),
        validator_key.as_slice()
    );
    assert_eq!(&*opened.deployment.keys().share(), share.as_slice());
    assert_eq!(opened.deployment.record(), record.as_slice());
    assert_eq!(opened.devices, listed);
    assert_eq!(opened.account, devices.account_did());
    assert_eq!(opened.registration, registration);
    assert_eq!(opened.transport, transport);
    opened.verified_registration(devices.joining.did()).unwrap();
    assert_eq!(opened.active, "127.0.0.1:4100".parse().unwrap());
}

#[nuclei::test]
async fn the_sealed_answer_alone_reveals_nothing() {
    let devices = Devices::new();
    let key = PairingKey::generate().unwrap();
    let request = devices.request(&key, "first").await;
    let pairing = devices.pairing();
    let secrets = [
        pairing.device.encode().to_vec(),
        pairing.deployment.keys().validator_key().to_vec(),
        pairing.deployment.keys().share().to_vec(),
        devices.account_secret.clone(),
    ];
    let plaintext = encoding::encode(&pairing).unwrap();
    assert!(
        !holds(&plaintext, &devices.account_secret),
        "the pairing carries the account's signature, never its key"
    );
    let debug = format!("{pairing:?}");
    for secret in &secrets {
        assert!(!holds(debug.as_bytes(), hex::encode(secret).as_bytes()));
    }
    let sealed = seal_pairing(pairing, &request).unwrap();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&sealed)
        .unwrap();
    for secret in &secrets {
        assert!(!holds(&bytes, secret));
        assert!(!holds(sealed.as_bytes(), hex::encode(secret).as_bytes()));
    }

    let debug = format!("{key:?}");
    assert!(!holds(
        debug.as_bytes(),
        hex::encode(key.x25519.expose()).as_bytes()
    ));
    assert!(debug.contains(&key.public_key().x25519));
}

#[nuclei::test]
async fn the_correct_x25519_key_requires_the_matching_ml_kem_key() {
    let devices = Devices::new();
    let key = PairingKey::generate().unwrap();
    let request = devices.request(&key, "first").await;
    let sealed = seal_pairing(devices.pairing(), &request).unwrap();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&sealed)
        .unwrap();
    let (header, ciphertext) = Header::decode(&bytes).unwrap();
    let other = PairingKey::generate().unwrap();
    assert!(matches!(
        open_ciphertext(&key.x25519, &other.kem, &request, &header, ciphertext),
        Err(DocumentAcpError::PairingNotOpened)
    ));
    let decision = devices.approval(&devices.active, &request, &sealed).await;
    devices.open(key, &request, &decision).await.unwrap();
}

fn tampered(sealed: &str) -> String {
    let mut bytes = base64::engine::general_purpose::STANDARD
        .decode(sealed)
        .unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 1;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn copy(key: &PairingKey) -> PairingKey {
    PairingKey {
        x25519: Secret::new(*key.x25519.expose()),
        kem: key.kem.clone(),
    }
}

#[nuclei::test]
async fn another_key_a_tampered_answer_or_another_request_is_refused() {
    let devices = Devices::new();
    let key = PairingKey::generate().unwrap();
    let request = devices.request(&key, "first").await;
    let sealed = seal_pairing(devices.pairing(), &request).unwrap();
    let decision = devices.approval(&devices.active, &request, &sealed).await;

    assert!(matches!(
        devices
            .open(PairingKey::generate().unwrap(), &request, &decision)
            .await,
        Err(DocumentAcpError::PairingWrongKey)
    ));

    let mut unsigned = decision.clone();
    unsigned.sealed_answer = Some(tampered(&sealed));
    assert!(matches!(
        devices.open(copy(&key), &request, &unsigned).await,
        Err(DocumentAcpError::PairingNotFromActive)
    ));

    let resigned = devices
        .approval(&devices.active, &request, &tampered(&sealed))
        .await;
    assert!(matches!(
        devices.open(copy(&key), &request, &resigned).await,
        Err(DocumentAcpError::PairingNotOpened)
    ));

    let mut unsupported = base64::engine::general_purpose::STANDARD
        .decode(&sealed)
        .unwrap();
    unsupported[0] = 1;
    let unsupported = base64::engine::general_purpose::STANDARD.encode(unsupported);
    let legacy = devices
        .approval(&devices.active, &request, &unsupported)
        .await;
    assert!(matches!(
        devices.open(copy(&key), &request, &legacy).await,
        Err(DocumentAcpError::PairingEnvelopeVersion { version: 1 })
    ));

    let second = devices.request(&key, "second").await;
    let replayed = devices.approval(&devices.active, &second, &sealed).await;
    assert!(matches!(
        devices.open(copy(&key), &second, &replayed).await,
        Err(DocumentAcpError::PairingNotOpened)
    ));
    assert!(matches!(
        devices.open(copy(&key), &second, &decision).await,
        Err(DocumentAcpError::PairingMismatch)
    ));

    devices.open(key, &request, &decision).await.unwrap();
}

#[nuclei::test]
async fn only_the_active_devices_answer_for_this_account_opens() {
    let devices = Devices::new();
    let key = PairingKey::generate().unwrap();
    let request = devices.request(&key, "first").await;
    let sealed = seal_pairing(devices.pairing(), &request).unwrap();

    let stranger = KeyIdentity::generate().unwrap();
    let forged = devices.approval(&stranger, &request, &sealed).await;
    assert!(matches!(
        devices.open(copy(&key), &request, &forged).await,
        Err(DocumentAcpError::PairingNotFromActive)
    ));

    let decision = devices.approval(&devices.active, &request, &sealed).await;
    assert!(matches!(
        open_pairing(
            copy(&key),
            &request,
            &decision,
            &identity::Did::new(OTHER_ACCOUNT).unwrap(),
            &devices.joining,
        )
        .await,
        Err(DocumentAcpError::PairingOtherAccount)
    ));

    let mut elsewhere = devices.request(&key, "second").await;
    elsewhere.admin_did = stranger.did().to_owned();
    assert!(matches!(
        seal_pairing(devices.pairing(), &elsewhere),
        Err(DocumentAcpError::PairingNotFromActive)
    ));

    let mut someone_else = devices.request(&key, "third").await;
    someone_else.candidate_did = stranger.did().to_owned();
    assert!(matches!(
        seal_pairing(devices.pairing(), &someone_else),
        Err(DocumentAcpError::PairingMismatch)
    ));

    let mut unkeyed = devices.request(&key, "fourth").await;
    unkeyed.candidate_sealing_kem_key = None;
    let error = seal_pairing(devices.pairing(), &unkeyed).unwrap_err();
    assert_eq!(
        error.to_string(),
        "enrollment request version 3 requires the ML-KEM-768 sealing key"
    );
    unkeyed.protocol_version = 2;
    let error = seal_pairing(devices.pairing(), &unkeyed).unwrap_err();
    assert_eq!(
        error.to_string(),
        "unsupported enrollment request version 2"
    );
}

#[test]
fn the_joining_device_keeps_only_a_registration_of_its_own_node_by_the_account() {
    let devices = Devices::new();
    let own = devices.joining.did().to_owned();
    devices.pairing().verified_registration(&own).unwrap();

    let refused = |pairing: Pairing, node: &str| {
        assert!(
            matches!(
                pairing.verified_registration(node),
                Err(DocumentAcpError::PairingNotRegistered)
            ),
            "{pairing:?}"
        );
    };
    refused(devices.pairing(), devices.active.did());

    let mut missing = devices.pairing();
    missing.registration = serde_json::Value::Null;
    refused(missing, &own);

    let mut by_another_account = devices.pairing();
    let other = Devices::new();
    by_another_account.registration =
        signed_registration(&other.account, &identity::Did::new(&own).unwrap()).0;
    refused(by_another_account, &own);

    let mut another_node = devices.pairing();
    another_node.transport.device_node = "another-node".into();
    refused(another_node, &own);

    let mut another_scope = devices.pairing();
    another_scope.transport.account = other.account_did();
    refused(another_scope, &own);
}

#[test]
fn a_pairing_encodes_its_registration_and_scope_and_refuses_the_first_version() {
    let devices = Devices::new();
    let pairing = devices.pairing();
    let mut encoded = encoding::encode(&pairing).unwrap();
    let decoded = encoding::decode(&encoded).unwrap();
    assert_eq!(decoded.registration, pairing.registration);
    assert_eq!(decoded.transport, pairing.transport);
    assert!(!encoded.is_empty());
    encoded[0] = 1;
    assert!(matches!(
        encoding::decode(&encoded),
        Err(DocumentAcpError::PairingDamaged)
    ));
}

#[nuclei::test]
async fn can_open_sealed_answer_matches_the_lean_model() {
    let devices = Devices::new();
    let other_signer = KeyIdentity::generate().unwrap();
    let cases = gents_lean_vocab::families::enrollment_candidate_sealing_keys_can_open::cases();
    for case in cases {
        let key = PairingKey::generate().unwrap();
        let request = devices.request(&key, "can-open").await;
        let sealed = seal_pairing(devices.pairing(), &request).unwrap();
        let approval_signer = if case.input.approval_matches {
            &devices.active
        } else {
            &other_signer
        };
        let mut decision = devices.approval(approval_signer, &request, &sealed).await;
        if !case.input.approval_matches {
            decision.signer_did = devices.active.did().to_owned();
        }
        let open_request = if case.input.request_matches {
            request.clone()
        } else {
            let mut other = request.clone();
            other.request_id = "other-request".into();
            other
        };
        let wrong_key = PairingKey::generate().unwrap();
        let open_key = PairingKey {
            x25519: if case.input.x25519 {
                key.x25519
            } else {
                wrong_key.x25519
            },
            kem: if case.input.ml_kem {
                key.kem
            } else {
                wrong_key.kem
            },
        };
        let opened = open_pairing(
            open_key,
            &open_request,
            &decision,
            &devices.account_did(),
            &devices.joining,
        )
        .await
        .is_ok();
        case.check(opened);
    }
}

#[nuclei::test]
async fn validate_sealing_request_rejects_missing_and_noncontributory_keys_before_mutation() {
    let devices = Devices::new();
    let key = PairingKey::generate().unwrap();
    let valid = devices.request(&key, "valid").await;
    super::validate_sealing_request(&valid).unwrap();

    let mut missing = valid.clone();
    missing.candidate_sealing_key = None;
    missing.candidate_sealing_kem_key = None;
    assert!(matches!(
        super::validate_sealing_request(&missing),
        Err(DocumentAcpError::PairingRequest(_))
    ));

    let mut noncontributory = valid.clone();
    noncontributory.candidate_sealing_key = Some("00".repeat(32));
    assert!(matches!(
        super::validate_sealing_request(&noncontributory),
        Err(DocumentAcpError::NotPaired(_))
    ));
}
