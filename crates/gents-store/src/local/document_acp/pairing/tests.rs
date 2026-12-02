//! A device paired with a shared home's active device keeps what the pairing
//! gave it, among it the account-signed registration of its Node, starts as
//! a backup, catches up and verifies the active device's writes against its
//! own node; the active device keeps no copy of the joining device's key,
//! and only the account's own client, holding the account's key, pairs.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use acp::{DocumentPermission, Identity};
use defra_node::{Node, QueryRequest};
use gents_protocol::enrollment::EnrollmentRequestRecord;

use super::super::embedded_vera::load_held;
use super::super::{
    configure_fresh, created, record, recorded_deployment, recorded_devices, vera_dir, DevicePart,
    DocumentAcp, DocumentAcpError, SharedDevice, VeraConnection,
};
use super::pair_device;
use crate::config_client::ConfigAccess;
use crate::identity::{KeyIdentity, NodeIdentity};
use crate::local::backend_protection::BackendProtectionError;
use crate::local::store_key::StoreKey;
use crate::test_support::shared_home::{
    account_access, account_key, files_holding, free_listen, node_identity, DeviceHome,
};

/// A change to a home's record that its open must refuse.
type Tamper = fn(&mut serde_json::Value);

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
}

/// What the home at `data` keeps with its store key `key`.
fn held(
    data: &Path,
    key: &StoreKey,
) -> anyhow::Result<(
    vera_embedded::DeviceKey,
    Option<vera_embedded::SoloDeployment>,
)> {
    let keys = recorded_deployment(data)?
        .and_then(|deployment| deployment.keys)
        .expect("the home keeps keys");
    Ok(load_held(keys, key, &vera_dir(data))?)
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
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
    let listen = free_listen()?;
    let joining = request(joining_home.identity.did(), Some(listen));

    let (stranger, _) = account_key(directory.path(), "stranger.key").await?;
    let account_did = identity::Did::new(account.did())?;
    for without_the_key in [
        ConfigAccess::local_as(Arc::clone(&active), account_did.clone()),
        account_access(&url, &stranger, &active)?,
    ] {
        let refused = pair_device(
            &active_home.data,
            Arc::clone(&active),
            &without_the_key,
            &joining,
            dial,
            |_| async { Ok::<(), std::io::Error>(()) },
        )
        .await;
        assert!(
            matches!(refused, Err(DocumentAcpError::AccountKeyElsewhere)),
            "{refused:?}"
        );
        assert_eq!(recorded_devices(&active_home.data)?.len(), 1);
    }

    for unreachable in [None, Some("127.0.0.1:0"), Some("127.0.0.1")] {
        let mut named = joining.clone();
        named.candidate_listen = unreachable.map(str::to_owned);
        let refused = pair_device(
            &active_home.data,
            Arc::clone(&active),
            &owner,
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
    let refused = pair_device(
        &active_home.data,
        active,
        &owner,
        &joining,
        dial,
        |node| async {
            *kept.lock().expect("unpoisoned") = Some(node);
            Err::<(), _>(std::io::Error::other("the node did not start again"))
        },
    )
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

    let (pairing, (active, _)) = pair_device(
        &active_home.data,
        active,
        &owner,
        &joining,
        dial,
        |node| async {
            node.shutdown().await?;
            drop(node);
            active_home.serve().await
        },
    )
    .await?;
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

    let device_node = pairing.device_node().to_owned();
    joining_home.create_paired(pairing).await?;
    let (kept, takeover) = held(&joining_home.data, &joining_home.key)?;
    assert_eq!(&*kept.encode(), seed.as_slice());
    let takeover = takeover.expect("a paired backup keeps the takeover material");
    assert_eq!(takeover.record(), export.as_slice());
    assert_eq!(&*takeover.keys().validator_key(), validator_key.as_slice());

    let (own, _) = held(&active_home.data, &active_home.key)?;
    assert_ne!(
        &*own.encode(),
        seed.as_slice(),
        "the active device's keystore holds its own device key"
    );
    for data in [&active_home.data, &joining_home.data] {
        for secret in [&seed, &validator_key, &account_secret] {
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
        "the reopened backup verifies the active device's document",
        || async { reads_doc(&reopened, &owner, &policy, &doc).await },
    )
    .await?;
    reopened.shutdown().await?;
    drop(reopened);

    let tampered: [(&str, Tamper); 3] = [
        ("a missing registration", |record| {
            record["connection"]["device"]["registration"] = serde_json::Value::Null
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_shared_home_listens_where_its_first_start_bound() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let (account, _) = account_key(directory.path(), "account.key").await?;
    let home = DeviceHome::new(
        directory.path(),
        "active",
        37,
        node_identity(directory.path(), "active.key").await?,
    )
    .await?;
    home.create_active(&account).await?;
    let listen = home.listen()?;
    assert!(listen.ip().is_loopback() && listen.port() != 0, "{listen}");
    let listed = recorded_devices(&home.data)?;
    assert_eq!(
        listed
            .iter()
            .map(|device| device.address)
            .collect::<Vec<_>>(),
        [listen],
        "the home lists its device where its node bound"
    );

    let (node, _) = home.serve().await?;
    assert_eq!(node.embedded_vera_consensus_addr(), Some(listen));
    node.shutdown().await?;
    drop(node);

    let taken = std::net::TcpListener::bind(listen)?;
    let refused = home
        .serve()
        .await
        .err()
        .expect("a home whose port another program holds does not open");
    assert!(
        matches!(
            refused.downcast_ref::<BackendProtectionError>(),
            Some(BackendProtectionError::DocumentAcp(
                DocumentAcpError::ListenerTaken
            ))
        ),
        "{refused:?}"
    );
    drop(taken);

    let (node, _) = home.serve().await?;
    assert_eq!(
        node.embedded_vera_consensus_addr(),
        Some(listen),
        "a reopened home listens where it did"
    );
    node.shutdown().await?;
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
    let joining = request(home.identity.did(), Some(free_listen()?));
    let node = Arc::new(node);
    let (account, _) = account_key(directory.path(), "account.key").await?;
    let refused = pair_device(
        &home.data,
        Arc::clone(&node),
        &account_access("http://127.0.0.1:9/api/v0/graphql", &account, &node)?,
        &joining,
        "127.0.0.1:9".parse()?,
        |_| async { Ok::<(), std::io::Error>(()) },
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
