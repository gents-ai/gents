//! A device paired with a shared home's active device keeps what the pairing
//! gave it, among it the account-signed registration of its Node, starts as
//! a backup, catches up and verifies the active device's writes against its
//! own node; the active device keeps no copy of the joining device's key,
//! and only the account's own client, holding the account's key, pairs.

use std::path::Path;
use std::sync::Arc;

use acp::{DocumentPermission, Identity};
use anyhow::Context as _;
use defra_node::{Node, QueryRequest};
use gents_protocol::enrollment::EnrollmentRequestRecord;

use gents_store::config_client::ConfigAccess;
use gents_store::local::backend_protection::{BackendProtectionError, FreshBackendStore};
use gents_store::local::document_acp::embedded_vera;
use gents_store::local::document_acp::{
    recorded_deployment, DevicePart, DocumentAcp, DocumentAcpError, SharedDevice, VeraConnection,
};
use gents_store::local::store_key::StoreKey;
use gents_store::test_support::found_on_node;

use super::pair_device;
use crate::recorded_devices;
use crate::test_support::shared_home::{
    account_access, account_key, files_holding, free_listen, node_identity, DeviceHome,
};

/// A change to a home's record that its open must refuse.
type Tamper = fn(&mut serde_json::Value);

const STRANGER: &str = "did:key:z6MkfXG2FkNy3u7Eg3jm8e2YQpGz7Z1JqWgHDAP1hLk9r2bR";
pub(crate) const POLICY: &str = "\
name: paired
resources:
  - name: users
    permissions:
      - name: read
        expr: writer + reader
      - name: update
        expr: writer
      - name: delete
        expr: writer
    relations:
      - name: writer
        types:
          - actor
      - name: reader
        types:
          - actor
";

/// The transport key the home at `data` keeps with its store key `key`.
pub(crate) fn held(data: &Path, key: &StoreKey) -> anyhow::Result<vera_embedded::DeviceKey> {
    Ok(embedded_vera::held(data, key)?)
}

/// An account's shared home on two devices: the active device and a backup
/// paired with it, both running.
pub(crate) struct Paired {
    pub(crate) _directory: tempfile::TempDir,
    pub(crate) owner: ConfigAccess,
    pub(crate) active_home: DeviceHome,
    pub(crate) active: Arc<Node>,
    pub(crate) backup_home: DeviceHome,
    pub(crate) backup: Arc<Node>,
}

pub(crate) struct StoppedPair {
    directory: tempfile::TempDir,
    owner: ConfigAccess,
    active_home: DeviceHome,
    pub(crate) backup_home: DeviceHome,
}

impl StoppedPair {
    pub(crate) async fn open(self, moved: bool) -> anyhow::Result<Paired> {
        let (active, backup) = if moved {
            let (backup, _) = self
                .backup_home
                .serve()
                .await
                .context("open the successor home")?;
            let (former, _) = self
                .active_home
                .serve()
                .await
                .context("open the former holder's home")?;
            (former, backup)
        } else {
            let (active, _) = self.active_home.serve().await?;
            (active, self.backup_home.serve().await?.0)
        };
        Ok(Paired {
            _directory: self.directory,
            owner: self.owner,
            active_home: self.active_home,
            active,
            backup_home: self.backup_home,
            backup,
        })
    }
}

enum Enrollment {
    Manual,
    DeviceChannel,
    Unenrolled,
}

pub(crate) async fn announced_address(backup: &Node) -> anyhow::Result<std::net::SocketAddr> {
    let hosted = backup.embedded_vera().context("backup Vera")?;
    nuclei::time::timeout(
        gents_store::test_support::STALL_CEILING,
        hosted.wait_for_active_address(),
    )
    .await
    .context("the active device did not announce its address")?
    .context("the backup stopped before receiving an announcement")
}

impl Paired {
    /// Create the home on its active device, pair a second device with it
    /// and run both, the backup caught up with the block that listed it.
    pub(crate) async fn start() -> anyhow::Result<Self> {
        Self::start_with_bulletin(false).await
    }

    pub(crate) async fn start_with_bulletin(sealed_bulletin: bool) -> anyhow::Result<Self> {
        Self::start_variant(sealed_bulletin, Enrollment::Manual).await
    }

    pub(crate) async fn start_unenrolled() -> anyhow::Result<Self> {
        Self::start_variant(false, Enrollment::Unenrolled).await
    }

    async fn start_variant(sealed_bulletin: bool, enrollment: Enrollment) -> anyhow::Result<Self> {
        let completed_over_channel = matches!(enrollment, Enrollment::DeviceChannel);
        let directory = tempfile::tempdir()?;
        let (account, _) = account_key(directory.path(), "account.key").await?;
        let active_home = DeviceHome::new(
            directory.path(),
            "active",
            31,
            node_identity(directory.path(), "active.key").await?,
        )
        .await?;
        active_home
            .create_active_with_bulletin(&account, sealed_bulletin)
            .await?;
        let active_pinc = completed_over_channel.then(|| {
            gents_store::test_support::transport::test_p2p_config(
                &Default::default(),
                &active_home.data,
            )
        });
        let (active, url) = active_home.serve_with_pinc(active_pinc).await?;
        let owner = account_access(&url, &account, &active)?;
        let backup_home = DeviceHome::new(
            directory.path(),
            "backup",
            37,
            node_identity(directory.path(), "backup.key").await?,
        )
        .await?;
        let mut joining = request(
            backup_home.identity.did(),
            Some(backup_home.reserve_listen()?),
        );
        let backup_pinc = if completed_over_channel {
            let (config, peer, ticket) = joining_channel(&backup_home).await?;
            let active_ticket =
                gents_store::test_support::transport::wait_for_listen_addr(&active).await;
            let (active_peer, _) = defra_node::defra_pinc::parse_public_peer_addr(&active_ticket)?;
            joining.candidate_peer = peer;
            joining.candidate_ticket = ticket;
            signing_request(
                &mut joining,
                &active_home,
                &backup_home,
                active_peer.as_str(),
                active_ticket,
            )
            .await?;
            Some(config)
        } else {
            None
        };
        let pairing = pair_device(&active_home.data, &active, &owner, &joining).await?;
        let key = pairing.device_key();
        backup_home.create_paired(pairing).await?;
        let (backup, _) = backup_home.serve_with_pinc(backup_pinc).await?;
        let paired = Self {
            _directory: directory,
            owner,
            active_home,
            active,
            backup_home,
            backup,
        };
        paired.lists(&paired.backup, &key).await;
        if completed_over_channel {
            let device = <[u8; 32]>::try_from(hex::decode(&key)?).expect("device key");
            found_on_node(
                &paired.active,
                "the pairing completes the voter's enrollment",
                async || {
                    paired
                        .active
                        .embedded_vera()?
                        .device_voter(&device)
                        .await
                        .ok()?
                },
            )
            .await;
            paired.await_activation(&paired.backup).await?;
        } else if matches!(enrollment, Enrollment::Manual) {
            paired
                .enrolls_backup(&paired.backup_home, &paired.backup)
                .await?;
        }
        Ok(paired)
    }

    /// The account the home is shared by.
    pub(crate) fn account(&self) -> anyhow::Result<identity::Did> {
        Ok(recorded_deployment(&self.active_home.data)?
            .and_then(|deployment| deployment.connection.shared_account().cloned())
            .expect("a shared home"))
    }

    /// Waits until the state `node` has read lists the device with
    /// transport key `key`.
    pub(crate) async fn lists(&self, node: &Node, key: &str) {
        let listed =
            <[u8; 32]>::try_from(hex::decode(key).expect("hexadecimal")).expect("32 bytes");
        found_on_node(node, "the state lists the device", async || {
            node.embedded_vera()?
                .devices()
                .await
                .ok()?
                .listed()
                .any(|device| device == listed)
                .then_some(())
        })
        .await;
    }

    /// Waits until the active device has announced itself to the backup over
    /// a connection between them.
    pub(crate) async fn connected(&self) -> anyhow::Result<()> {
        let active = self.active_home.listen()?;
        assert_eq!(announced_address(&self.backup).await?, active);
        Ok(())
    }

    /// Has the account enrol the voter key the backup's node created in its
    /// own directory, and drives the active device's blocks into the next
    /// epoch, from which the key counts and the backup may take over.
    pub(crate) async fn enrolls_backup(
        &self,
        home: &DeviceHome,
        backup: &Arc<Node>,
    ) -> anyhow::Result<()> {
        let desk = super::super::HomeDesk::open(&home.data, &home.key)?.expect("a shared home");
        desk.attach(backup);
        let peer = crate::test_support::device_peers::HomePeer::new(desk);
        super::super::enroll_voter(&self.active, &self.owner, &self.account()?, &peer).await?;
        self.await_activation(backup).await
    }

    async fn await_activation(&self, backup: &Arc<Node>) -> anyhow::Result<()> {
        use acp::RemotePolicies as _;
        let hosted = self.active.embedded_vera().expect("the home runs its node");
        let epoch = hosted.home_trust_root()?.epoch_length.get();
        let provider = self.active.vera_acp().expect("the home verifies its node");
        let height = || provider.light_client_status().map(|status| status.height);
        let next = (height()? / epoch + 1) * epoch;
        let owner = provider.self_did().expect("the home's worker");
        while height()? <= next {
            provider.add_policy(&owner, POLICY, None).await?;
        }
        let reached = height()?;
        found_on_node(backup, "the backup reaches the next epoch", async || {
            let status = backup.vera_acp()?.light_client_status().ok()?;
            (status.height >= reached).then_some(())
        })
        .await;
        Ok(())
    }

    pub(crate) async fn enroll_transport(&self) -> anyhow::Result<()> {
        use super::super::device_transport::{
            enroll_local_validator_transport, enroll_validator_transport,
        };
        use acp::RemotePolicies as _;
        let active = super::super::HomeDesk::open(&self.active_home.data, &self.active_home.key)?
            .expect("a shared home");
        active.attach(&self.active);
        let backup = super::super::HomeDesk::open(&self.backup_home.data, &self.backup_home.key)?
            .expect("a shared home");
        backup.attach(&self.backup);
        let account = self.account()?;
        let enrolled =
            enroll_local_validator_transport(&self.active, &self.owner, &account, &active).await?;
        let retried =
            enroll_local_validator_transport(&self.active, &self.owner, &account, &active).await?;
        assert_eq!(retried.key_id, enrolled.key_id);
        enroll_validator_transport(
            &self.active,
            &self.owner,
            &account,
            &crate::test_support::device_peers::HomePeer::new(backup),
        )
        .await?;
        let height = self
            .active
            .vera_acp()
            .expect("active Vera ACP")
            .light_client_status()?
            .height;
        found_on_node(
            &self.backup,
            "the backup reaches the transport enrollment",
            async || {
                let status = self.backup.vera_acp()?.light_client_status().ok()?;
                (status.height >= height).then_some(())
            },
        )
        .await;
        Ok(())
    }

    /// The transport key the home lists `home`'s device under.
    pub(crate) fn key_of(&self, home: &DeviceHome) -> anyhow::Result<String> {
        Ok(recorded_devices(&self.active_home.data)?
            .into_iter()
            .find(|device| device.node == home.identity.did())
            .expect("a listed device")
            .key)
    }

    /// Stop both devices, release their stores and open them again as every
    /// open of a home does: first the home of the device that validates
    /// now, `backup_home`'s when `moved`, since a backup's open waits for
    /// the blocks of the device it follows.
    pub(crate) async fn restart(self, moved: bool) -> anyhow::Result<Self> {
        self.stop_both().await?.open(moved).await
    }

    pub(crate) async fn stop_both(self) -> anyhow::Result<StoppedPair> {
        self.backup.shutdown().await?;
        self.active.shutdown().await?;
        Ok(StoppedPair {
            directory: self._directory,
            owner: self.owner,
            active_home: self.active_home,
            backup_home: self.backup_home,
        })
    }

    pub(crate) async fn stop(self) -> anyhow::Result<()> {
        self.backup.shutdown().await?;
        self.active.shutdown().await?;
        Ok(())
    }
}

async fn joining_channel(
    home: &DeviceHome,
) -> anyhow::Result<(defra_node::PincConfig, String, String)> {
    let mut config =
        gents_store::test_support::transport::test_p2p_config(&Default::default(), &home.data);
    config.bind = std::net::UdpSocket::bind("127.0.0.1:0")?.local_addr()?;
    let path = home.data.parent().expect("home directory").join("pinc.key");
    config.secret_key_path = Some(path.clone());
    let seed = gents_store::test_support::test_edge()
        .spawn(async move { defra_node::defra_pinc::load_or_generate_seed(Some(&path)).await })
        .await??;
    let peer = defra_node::defra_pinc::peer_id_from_seed(&seed)?
        .as_str()
        .to_owned();
    let ticket = format!("{}@{}", peer, config.bind);
    Ok((config, peer, ticket))
}

async fn signing_request(
    joining: &mut EnrollmentRequestRecord,
    active: &DeviceHome,
    backup: &DeviceHome,
    active_peer: &str,
    active_ticket: String,
) -> anyhow::Result<()> {
    use gents_protocol::enrollment::{derive_enrollment_id, encode_offer, EnrollmentOfferRecord};
    joining.admin_did = active.identity.did().to_owned();
    joining.owner_node_did = joining.admin_did.clone();
    joining.server_peer = active_peer.to_owned();
    let mut offer = EnrollmentOfferRecord {
        version: joining.protocol_version,
        offer_id: joining.offer_id.clone(),
        challenge: joining.challenge.clone(),
        network_id: joining.network_id.clone(),
        admin_did: joining.admin_did.clone(),
        server_peer: joining.server_peer.clone(),
        server_ticket: active_ticket,
        owner_node_did: joining.owner_node_did.clone(),
        profile: joining.profile.clone(),
        schema_fingerprint: "pairing-test".into(),
        live_schema_digest: format!("sha256:{}", "01".repeat(32)),
        issued_at: joining.issued_at.clone(),
        expires_at: joining.expires_at.clone(),
        admin_sig: vec![],
    };
    offer.admin_sig = active.identity.sign(&offer.signing_payload()).await?;
    joining.offer_token = encode_offer(&offer)?;
    joining.request_id = format!(
        "enroll-{}",
        derive_enrollment_id(
            "gents-enrollment-request-id-v1",
            &[
                &joining.offer_id,
                &joining.candidate_did,
                &joining.candidate_peer,
                &joining.client_nonce
            ]
        )
    );
    joining.request_digest = joining.computed_digest();
    joining.candidate_sig = backup.identity.sign(&joining.signing_payload()).await?;
    joining.validate_against_offer(&offer)?;
    Ok(())
}

#[nuclei::test(threads = 4)]
async fn pairing_completes_validator_enrollment_over_the_device_channel_then_recovers(
) -> anyhow::Result<()> {
    let paired = Paired::start_variant(false, Enrollment::DeviceChannel).await?;
    // The embedded host loads its certified transport credentials at startup.
    let paired = paired.restart(false).await?;
    paired.connected().await?;
    let account = paired.account()?;
    let key = paired.key_of(&paired.backup_home)?;
    let hosted = paired.backup.embedded_vera().expect("backup Vera");
    let change = hosted.takeover_change().await?;
    let device = embedded_vera::device_key(&key)?;
    assert_eq!(
        hosted.successor_voter(&device, change.cut.height).await?,
        Some(true)
    );
    paired.active.shutdown().await?;
    let certificate = crate::take_over_alone(&paired.backup, (&paired.owner, &account)).await?;
    crate::take_over(&paired.backup_home.data, &paired.backup, certificate).await?;
    assert!(
        paired
            .backup
            .embedded_vera()
            .expect("backup Vera")
            .is_active()
            .await
    );
    paired.backup.shutdown().await?;
    Ok(())
}

async fn eventually<F>(node: &Node, what: &str, mut check: F) -> anyhow::Result<()>
where
    F: AsyncFnMut() -> bool,
{
    found_on_node(node, what, async || check().await.then_some(())).await;
    Ok(())
}

/// The pending request of the device with Node `node` that listens at
/// `listen`, as the active device holds it once verified.
pub(crate) fn request(node: &str, listen: Option<std::net::SocketAddr>) -> EnrollmentRequestRecord {
    EnrollmentRequestRecord {
        protocol_version: gents_protocol::enrollment::ENROLLMENT_PROTOCOL_VERSION,
        request_id: "enroll-request".into(),
        request_digest: "digest".into(),
        offer_id: "offer".into(),
        offer_token: "token".into(),
        challenge: "challenge".into(),
        network_id: "network".into(),
        admin_did: "did:key:admin".into(),
        server_peer: "server".into(),
        candidate_did: node.to_owned(),
        candidate_peer: "peer".into(),
        candidate_name: None,
        candidate_sealing_key: None,
        candidate_sealing_kem_key: None,
        candidate_listen: listen.map(|listen| listen.to_string()),
        candidate_ticket: "ticket".into(),
        owner_node_did: "did:key:admin".into(),
        profile: "client".into(),
        client_nonce: "nonce".into(),
        issued_at: "2030-01-01T00:00:00Z".into(),
        expires_at: "2030-01-01T01:00:00Z".into(),
        candidate_sig: vec![1; 64],
    }
}

pub(crate) fn users(policy: &str) -> String {
    format!("type Users @policy(id: \"{policy}\", resource: \"users\") {{ name: String }}")
}

async fn reads_doc(node: &Node, actor: &str, policy: &str, doc: &str) -> bool {
    node.document_acp()
        .check_doc_access(
            &Identity::Authenticated(identity::Did::new(actor).expect("DID")),
            DocumentPermission::Read,
            policy,
            "users",
            doc,
        )
        .await
        .unwrap_or(false)
}

#[nuclei::test(threads = 4)]
async fn a_paired_device_follows_the_active_device_and_verifies_its_writes() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let (account, account_secret) = account_key(directory.path(), "account.key").await?;
    let active_home = DeviceHome::new(
        directory.path(),
        "active",
        23,
        node_identity(directory.path(), "active.key").await?,
    )
    .await?;
    active_home.create_active(&account).await?;
    let (active, url) = active_home.serve().await?;
    let owner = account_access(&url, &account, &active)?;
    let joining_home = DeviceHome::new(
        directory.path(),
        "joining",
        29,
        node_identity(directory.path(), "joining.key").await?,
    )
    .await?;
    let dial = active_home.listen()?;
    assert_eq!(
        Some(dial),
        active.embedded_vera_consensus_addr(),
        "a shared home keeps the address its node bound"
    );
    let listen = joining_home.reserve_listen()?;
    let joining = request(joining_home.identity.did(), Some(listen));

    let (stranger, _) = account_key(directory.path(), "stranger.key").await?;
    let account_did = identity::Did::new(account.did())?;
    for without_the_key in [
        ConfigAccess::local_as(Arc::clone(&active), account_did.clone()),
        account_access(&url, &stranger, &active)?,
    ] {
        let refused = pair_device(&active_home.data, &active, &without_the_key, &joining).await;
        assert!(
            matches!(refused, Err(DocumentAcpError::AccountKeyElsewhere)),
            "{refused:?}"
        );
        assert_eq!(recorded_devices(&active_home.data)?.len(), 1);
    }

    for unreachable in [None, Some("127.0.0.1:0"), Some("127.0.0.1")] {
        let mut named = joining.clone();
        named.candidate_listen = unreachable.map(str::to_owned);
        let refused = pair_device(&active_home.data, &active, &owner, &named).await;
        assert!(
            matches!(refused, Err(DocumentAcpError::PairingWithoutAddress)),
            "{unreachable:?}: {refused:?}"
        );
        assert_eq!(recorded_devices(&active_home.data)?.len(), 1);
    }

    let mut itself = joining.clone();
    itself.candidate_did = active_home.identity.did().to_owned();
    let refused = pair_device(&active_home.data, &active, &owner, &itself).await;
    assert!(
        matches!(refused, Err(DocumentAcpError::PairingMismatch)),
        "{refused:?}"
    );
    assert_eq!(recorded_devices(&active_home.data)?.len(), 1);

    let pairing = pair_device(&active_home.data, &active, &owner, &joining).await?;
    assert_eq!(
        pairing.active(),
        dial,
        "the joining device dials the address the active device's node bound"
    );
    pairing.verified_registration(joining_home.identity.did())?;
    assert!(matches!(
        pairing.verified_registration(active_home.identity.did()),
        Err(DocumentAcpError::PairingNotRegistered)
    ));
    assert!(
        !encoding_holds(&pairing, &account_secret),
        "the pairing carries the account's signature, never its key"
    );
    let seed = pairing.device.encode().to_vec();
    let record = pairing.record.clone();
    assert_eq!(
        record,
        active.embedded_vera().expect("node").record(),
        "the pairing carries the home's genesis record and no validator key or share"
    );
    let listed = recorded_devices(&active_home.data)?;
    assert_eq!(listed, pairing.devices());
    assert!(
        listed
            .iter()
            .any(|device| device.key == pairing.device_key()
                && device.address == listen
                && device.node == joining_home.identity.did()),
        "the joining device is listed where its request says it listens: {listed:?}"
    );
    assert!(
        listed
            .iter()
            .any(|device| device.key == pairing.device_key() && device.part == DevicePart::Backup),
        "{listed:?}"
    );
    assert!(!format!("{pairing:?}").contains(&hex::encode(&seed)));

    let device_node = pairing.device_node().to_owned();
    joining_home.create_paired(pairing).await?;
    let kept = held(&joining_home.data, &joining_home.key)?;
    assert_eq!(&*kept.encode(), seed.as_slice());

    let own = held(&active_home.data, &active_home.key)?;
    assert_ne!(
        &*own.encode(),
        seed.as_slice(),
        "the active device's keystore holds its own device key"
    );
    for data in [&active_home.data, &joining_home.data] {
        for secret in [&seed, &account_secret] {
            let holding = files_holding(data, secret);
            assert!(
                holding.is_empty(),
                "key material in plain files: {holding:?}"
            );
        }
    }
    let recorded = recorded_deployment(&joining_home.data)?.expect("a paired home's record");
    let scope = recorded.transport.expect("a paired home's transport scope");
    assert_eq!(scope.account, account_did);
    assert_eq!(scope.device_node, device_node);
    assert!(matches!(
        recorded.connection,
        VeraConnection::Shared {
            device: SharedDevice::Backup { .. },
            ..
        }
    ));

    let (backup, _) = joining_home.serve().await?;
    let hosted = backup.embedded_vera().expect("the backup runs its node");
    assert!(!hosted.is_active().await);
    assert_eq!(
        hosted.record(),
        active.embedded_vera().expect("node").record()
    );

    let owner = active
        .vera_acp()
        .expect("Vera access control")
        .self_did()
        .expect("actor")
        .to_owned();
    let policy = active
        .vera_acp()
        .expect("Vera access control")
        .add_policy(&owner, POLICY, None)
        .await
        .map_err(anyhow::Error::msg)?;
    active.add_collection(&users(&policy)).await?;
    let response = active
        .execute_request(
            QueryRequest::new("mutation { add_Users(input: {name: \"first\"}) { _docID } }")
                .with_identity(Some(identity::Did::new(&owner)?)),
        )
        .await;
    anyhow::ensure!(!response.has_errors(), "{:?}", response.errors);
    let doc = response.data.expect("data")["add_Users"][0]["_docID"]
        .as_str()
        .expect("document ID")
        .to_owned();

    eventually(
        &backup,
        "the backup reads the active device's policy",
        async || backup.add_collection(&users(&policy)).await.is_ok(),
    )
    .await?;
    eventually(
        &backup,
        "the backup verifies the active device's document",
        async || reads_doc(&backup, &owner, &policy, &doc).await,
    )
    .await?;
    assert!(!reads_doc(&backup, STRANGER, &policy, &doc).await);
    backup.shutdown().await?;
    drop(backup);

    let (reopened, _) = joining_home.serve().await?;
    assert!(
        !reopened
            .embedded_vera()
            .expect("the backup runs its node")
            .is_active()
            .await
    );
    eventually(
        &reopened,
        "the reopened backup verifies the active device's document",
        async || reads_doc(&reopened, &owner, &policy, &doc).await,
    )
    .await?;
    reopened.shutdown().await?;
    drop(reopened);

    let tampered: [(&str, Tamper); 3] = [
        ("a missing registration", |record| {
            record["membership"]["registration"] = serde_json::Value::Null
        }),
        ("a registration of another Node", |record| {
            record["transport"]["device_node"] = "another-node".into()
        }),
        ("a scope of another account", |record| {
            record["transport"]["account"] = STRANGER.into()
        }),
    ];
    for (what, change) in tampered {
        let held = joining_home.change_record(change)?;
        let refused = joining_home.serve().await;
        joining_home.restore_record(&held)?;
        let refused = refused
            .err()
            .unwrap_or_else(|| panic!("a home with {what} opened"));
        assert!(
            matches!(
                refused.downcast_ref::<BackendProtectionError>(),
                Some(BackendProtectionError::InvalidProvenance | BackendProtectionError::Schema(_))
            ),
            "a home with {what} is refused by its registration check: {refused:?}"
        );
    }
    let (restored, _) = joining_home.serve().await?;
    restored.shutdown().await?;
    active.shutdown().await?;
    Ok(())
}

#[nuclei::test]
async fn only_a_shared_homes_active_device_pairs() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let identity = node_identity(directory.path(), "solo.key").await?;
    let home = DeviceHome::new(directory.path(), "solo", 31, identity).await?;
    let (account, _) = account_key(directory.path(), "account.key").await?;
    let owner_did = identity::Did::new(account.did())?;
    FreshBackendStore::observe(&home.data, &home.lock)
        .await?
        .initialize(&home.key, &home.identity, &owner_did, DocumentAcp::Vera)
        .await?;
    let (node, url) = home.serve().await?;
    let joining = request(home.identity.did(), Some(free_listen()?));
    let refused = pair_device(
        &home.data,
        &node,
        &account_access(&url, &account, &node)?,
        &joining,
    )
    .await;
    assert!(matches!(refused, Err(DocumentAcpError::NotShared)));
    node.shutdown().await?;
    Ok(())
}

fn encoding_holds(pairing: &super::Pairing, secret: &[u8]) -> bool {
    super::encoding::encode(pairing)
        .expect("a pairing encodes")
        .windows(secret.len())
        .any(|window| window == secret)
}

pub(crate) fn assert_no_legacy_validator_secrets(data: &std::path::Path) {
    let runtime = gents_store::local::document_acp::node_dir(data);
    for name in ["validator.key", "secrets.json"] {
        let error = runtime
            .join(name)
            .symlink_metadata()
            .expect_err("replacement has no historical validator secret");
        assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
    }
}

pub(crate) async fn hybrid_link(node: &Node, holder: &str) -> Option<()> {
    let status = node.embedded_vera()?.transport_status().await.ok()??;
    (status.hybrid_signer
        && status.peers.iter().any(|peer| {
            peer.peer == holder && peer.connected == Some(vera_embedded::TransportSuite::Hybrid)
        }))
    .then_some(())
}

pub(crate) async fn verify_encrypted_publication(paired: &Paired) -> anyhow::Result<()> {
    use acp::RemotePolicies;
    use gents_store::local::document_acp::sealed_bulletin::{BulletinKeyError, SealedBulletinKeys};
    use vera::vera_rs::SealedBulletinError;

    let publisher = SealedBulletinKeys::for_home(
        &paired.backup,
        &paired.backup_home.data,
        &paired.backup_home.key,
    )?;
    let reader = SealedBulletinKeys::for_home(
        &paired.active,
        &paired.active_home.data,
        &paired.active_home.key,
    )?;
    let device: [u8; 32] = hex::decode(paired.key_of(&paired.active_home)?)?
        .try_into()
        .expect("32-byte transport public key");
    let namespace = "recovered-bulletin";
    let version = std::num::NonZeroU64::MIN;
    let plaintext = b"bulletin payload after recovery";
    publisher.register_namespace(namespace).await?;
    publisher.enable_namespace(namespace).await?;
    let possession = found_on_node(
        &paired.active,
        "the former holder can stage a reader for the new namespace",
        async || {
            reader
                .stage_home_reader(
                    &paired.active_home.data,
                    &paired.active_home.key,
                    namespace,
                    version,
                )
                .await
                .ok()
        },
    )
    .await;
    publisher
        .set_reader_with_fence(namespace, device, Some(&possession))
        .await?;
    let holder = paired.key_of(&paired.backup_home)?;
    let publisher_device: [u8; 32] = hex::decode(&holder)?
        .try_into()
        .expect("32-byte transport public key");
    let publisher_possession = publisher
        .stage_home_reader(
            &paired.backup_home.data,
            &paired.backup_home.key,
            namespace,
            version,
        )
        .await?;
    let fence = publisher
        .set_reader_with_fence(namespace, publisher_device, Some(&publisher_possession))
        .await?;
    let post = publisher
        .prepare_post_after(namespace, &[device, publisher_device], plaintext, &fence)
        .await?;
    assert!(!post
        .encode()?
        .windows(plaintext.len())
        .any(|chunk| chunk == plaintext));
    let published = publisher.publish_with_revision(&post).await?;
    assert_eq!(publisher.publish_post(&post).await?, published.id);
    for (node, keys, recipient, remote, what) in [
        (
            &paired.backup,
            &publisher,
            &publisher_device,
            None,
            "the successor opens the certified post",
        ),
        (
            &paired.active,
            &reader,
            &device,
            Some(holder.as_str()),
            "the former holder opens the certified post",
        ),
    ] {
        // Applying a buffered block does not establish the live connection
        // needed for the holder-head challenge. Never retry the open itself.
        let observed = found_on_node(node, what, async || {
            let status = node.vera_acp()?.light_client_status().ok()?;
            (status.height >= published.fence.revision).then_some(())?;
            if let Some(peer) = remote {
                hybrid_link(node, peer).await?;
            }
            Some(status.height)
        })
        .await;
        let opened = keys
            .open_post_after(
                namespace,
                &published.id,
                recipient,
                version,
                &published.fence,
            )
            .await
            .unwrap_or_else(|error| {
                panic!(
                    "{what} at height {observed} (fence {}): {error}",
                    published.fence.revision
                )
            })
            .unwrap_or_else(|| panic!("{what}: missing post at the publication fence"));
        assert_eq!(opened, plaintext, "{what}");
    }

    let mut wrong_branch = published.fence.clone();
    wrong_branch.block_hash[0] ^= 1;
    assert!(matches!(
        reader.open_post_after(namespace, &published.id, &device, version, &wrong_branch).await,
        Err(BulletinKeyError::Bulletin(SealedBulletinError::DiscardedFence(revision)))
            if revision == wrong_branch.revision
    ));

    let withdrawal = publisher
        .set_reader_with_fence(namespace, device, None)
        .await?;
    assert!(matches!(
        publisher
            .prepare_post_after(namespace, &[device], plaintext, &withdrawal)
            .await,
        Err(BulletinKeyError::Bulletin(
            SealedBulletinError::InvalidRecipients
        ))
    ));
    Ok(())
}
