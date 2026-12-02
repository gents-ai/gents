//! A device paired with a shared home's active device keeps what the pairing
//! gave it, starts as a backup, catches up and verifies the active device's
//! writes against its own node; the active device keeps no copy of the
//! joining device's key.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use acp::{DocumentPermission, Identity};
use defra_node::{Node, QueryRequest};
use gents_protocol::enrollment::EnrollmentRequestRecord;

use super::super::embedded_vera::{load_held, reserve_listen};
use super::super::{
    configure, configure_fresh, created, record, recorded_deployment, recorded_devices, vera_dir,
    DevicePart, DocumentAcp, DocumentAcpError, SharedDevice, VeraConnection,
};
use super::{join_shared_home, pair_device};
use crate::identity::{KeyIdentity, NodeIdentity};
use crate::local::store_key::StoreKey;

const ACCOUNT: &str = "did:key:z6MkeXBLjYiSvqnhFb6D7sHm8yKm4jV45wwBFRaatf1cfZ76";
const STRANGER: &str = "did:key:z6MkfXG2FkNy3u7Eg3jm8e2YQpGz7Z1JqWgHDAP1hLk9r2bR";
const PATIENCE: Duration = Duration::from_secs(150);
const POLICY: &str = "\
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

struct Home {
    data: PathBuf,
    key: StoreKey,
    identity: Arc<dyn NodeIdentity>,
}

impl Home {
    async fn new(directory: &Path, name: &str, store_key: u8) -> anyhow::Result<Self> {
        let data = directory.join(name);
        std::fs::create_dir_all(&data)?;
        let path = directory.join(format!("{name}.key"));
        let identity: Arc<dyn NodeIdentity> = tokio::task::spawn_blocking(move || {
            Ok::<_, anyhow::Error>(Arc::new(KeyIdentity::load_or_create(path, None)?))
        })
        .await??;
        Ok(Self {
            data,
            key: StoreKey::from_host(&[store_key; 32])?,
            identity,
        })
    }

    fn builder(&self) -> defra_node::NodeBuilder {
        Node::builder().with_node_identity_did(self.identity.did().to_owned())
    }

    /// The home's node, as its record describes it.
    async fn open(&self) -> anyhow::Result<Node> {
        Ok(configure(
            self.builder(),
            &self.data,
            &self.key,
            DocumentAcp::Vera,
            &self.identity,
        )?
        .build()
        .await?)
    }

    /// Create the home as a shared home's active device and run its node.
    async fn create_active(&self) -> anyhow::Result<Node> {
        let connection = VeraConnection::Shared {
            account: identity::Did::new(ACCOUNT)?,
            device: SharedDevice::Active,
        };
        let (builder, device) = configure_fresh(
            self.builder(),
            &self.data,
            &self.key,
            DocumentAcp::Vera,
            &self.identity,
            &connection,
        )?;
        let node = builder.build().await?;
        let deployment = created(
            &node,
            DocumentAcp::Vera,
            &connection,
            &self.data,
            &self.key,
            device,
        )
        .await?
        .expect("a Vera home has a deployment");
        record(&self.data, &deployment)?;
        Ok(node)
    }

    fn held(
        &self,
    ) -> anyhow::Result<(
        vera_embedded::DeviceKey,
        Option<vera_embedded::SoloDeployment>,
    )> {
        let keys = recorded_deployment(&self.data)?
            .and_then(|deployment| deployment.keys)
            .expect("the home keeps keys");
        Ok(load_held(keys, &self.key, &vera_dir(&self.data))?)
    }
}

async fn eventually<F, Fut>(what: &str, mut check: F) -> anyhow::Result<()>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = Instant::now() + PATIENCE;
    while !check().await {
        anyhow::ensure!(Instant::now() < deadline, "{what} within {PATIENCE:?}");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    Ok(())
}

/// The pending request of the device with Node `node` that listens at
/// `listen`, as the active device holds it once verified.
fn request(node: &str, listen: Option<std::net::SocketAddr>) -> EnrollmentRequestRecord {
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

fn users(policy: &str) -> String {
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

/// Every file under `directory` that holds `secret` as bytes or in
/// hexadecimal.
fn files_holding(directory: &Path, secret: &[u8]) -> Vec<PathBuf> {
    let hex = hex::encode(secret);
    let mut found = Vec::new();
    let mut pending = vec![directory.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in std::fs::read_dir(&next).expect("readable directory") {
            let path = entry.expect("directory entry").path();
            if path.is_dir() {
                pending.push(path);
                continue;
            }
            let bytes = std::fs::read(&path).unwrap_or_default();
            if bytes.windows(secret.len()).any(|window| window == secret)
                || bytes
                    .windows(hex.len())
                    .any(|window| window.eq_ignore_ascii_case(hex.as_bytes()))
            {
                found.push(path);
            }
        }
    }
    found
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_paired_device_follows_the_active_device_and_verifies_its_writes() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let active_home = Home::new(directory.path(), "active", 23).await?;
    let joining_home = Home::new(directory.path(), "joining", 29).await?;
    let active = active_home.create_active().await?;
    let dial = recorded_deployment(&active_home.data)?
        .and_then(|deployment| deployment.listen)
        .expect("a shared home keeps its listener");
    let listen = reserve_listen()?;
    let joining = request(joining_home.identity.did(), Some(listen));

    let active = Arc::new(active);
    for unreachable in [None, Some("127.0.0.1:0"), Some("127.0.0.1")] {
        let mut named = joining.clone();
        named.candidate_listen = unreachable.map(str::to_owned);
        let refused = pair_device(
            &active_home.data,
            Arc::clone(&active),
            &named,
            dial,
            |_| async { Ok::<(), std::io::Error>(()) },
        )
        .await;
        assert!(
            matches!(refused, Err(DocumentAcpError::PairingWithoutAddress)),
            "{unreachable:?}: {refused:?}"
        );
        assert_eq!(recorded_devices(&active_home.data)?.len(), 1);
    }

    let kept = std::sync::Mutex::new(None);
    let refused = pair_device(&active_home.data, active, &joining, dial, |node| async {
        *kept.lock().expect("unpoisoned") = Some(node);
        Err::<(), _>(std::io::Error::other("the node did not start again"))
    })
    .await;
    let active = kept
        .into_inner()
        .expect("unpoisoned")
        .expect("the refused restart kept the node");
    assert!(matches!(refused, Err(DocumentAcpError::NotPaired(_))));
    assert_eq!(
        recorded_devices(&active_home.data)?.len(),
        1,
        "a pairing whose restart failed lists no device"
    );

    let (pairing, active) = pair_device(&active_home.data, active, &joining, dial, |node| async {
        node.shutdown().await?;
        drop(node);
        active_home.open().await
    })
    .await?;
    let seed = pairing.device.encode().to_vec();
    let validator_key = pairing.deployment.keys().validator_key().to_vec();
    let export = pairing.deployment.record().to_vec();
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

    join_shared_home(
        &joining_home.data,
        &joining_home.key,
        pairing,
        serde_json::Value::Null,
    )
    .await?;
    let (kept, takeover) = joining_home.held()?;
    assert_eq!(&*kept.encode(), seed.as_slice());
    let takeover = takeover.expect("a paired backup keeps the takeover material");
    assert_eq!(takeover.record(), export.as_slice());
    assert_eq!(&*takeover.keys().validator_key(), validator_key.as_slice());

    let (own, _) = active_home.held()?;
    assert_ne!(
        &*own.encode(),
        seed.as_slice(),
        "the active device's keystore holds its own device key"
    );
    for home in [&active_home, &joining_home] {
        for secret in [&seed, &validator_key] {
            let holding = files_holding(&home.data, secret);
            assert!(
                holding.is_empty(),
                "key material in plain files: {holding:?}"
            );
        }
    }
    assert!(matches!(
        recorded_deployment(&joining_home.data)?.map(|deployment| deployment.connection),
        Some(VeraConnection::Shared {
            device: SharedDevice::Backup { .. },
            ..
        })
    ));

    let backup = joining_home.open().await?;
    let hosted = backup.embedded_vera().expect("the backup runs its node");
    assert!(!hosted.is_active().await);
    assert_eq!(
        hosted.consensus_key(),
        active.embedded_vera().expect("node").consensus_key()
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

    eventually("the backup reads the active device's policy", || async {
        backup.add_collection(&users(&policy)).await.is_ok()
    })
    .await?;
    eventually(
        "the backup verifies the active device's document",
        || async { reads_doc(&backup, &owner, &policy, &doc).await },
    )
    .await?;
    assert!(!reads_doc(&backup, STRANGER, &policy, &doc).await);

    backup.shutdown().await?;
    active.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn only_a_shared_homes_active_device_pairs() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let home = Home::new(directory.path(), "solo", 31).await?;
    let (builder, device) = configure_fresh(
        home.builder(),
        &home.data,
        &home.key,
        DocumentAcp::Vera,
        &home.identity,
        &VeraConnection::Solo,
    )
    .await?;
    let node = builder.build().await?;
    let deployment = created(
        &node,
        DocumentAcp::Vera,
        &VeraConnection::Solo,
        &home.data,
        &home.key,
        device,
    )
    .await?
    .expect("deployment");
    record(&home.data, &deployment)?;
    let joining = request(home.identity.did(), Some(reserve_listen()?));
    let node = Arc::new(node);
    let refused = pair_device(
        &home.data,
        Arc::clone(&node),
        &joining,
        "127.0.0.1:9".parse()?,
        |_| async { Ok::<(), std::io::Error>(()) },
    )
    .await;
    assert!(matches!(refused, Err(DocumentAcpError::NotShared)));
    node.shutdown().await?;
    Ok(())
}
