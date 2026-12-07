use std::{path::Path, sync::Arc, time::Duration};

use crate::identity::{KeyIdentity, NodeIdentity as _};
use commonware_codec::{Copying, DecodeExt as _};
use defra_node::{EmbeddedVeraActor, EmbeddedVeraConfig, EmbeddedVeraDeployment, Node};
use vera_embedded::{
    AdministrativeRequest, ConsensusPublicKey, DeviceChange, OperatorApproval, PublicKey,
    SignedAdministrativeRequest,
};

use super::*;

#[test]
fn retry_recovers_the_staged_key_and_readmission_gets_a_new_key() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let store_key = StoreKey::from_host(&[19; 32])?;
    let genesis_id = [1; 32];
    let keys = DeviceTransportKeys::for_home(directory.path(), &store_key);
    let device = keys.stage_identity(&genesis_id)?;
    let mut context = DeviceTransportEnrollmentContext {
        genesis_id,
        device,
        admission: 5,
        sequence: 7,
    };
    let initial = keys.stage(&context)?;
    let keys = DeviceTransportKeys::for_home(directory.path(), &store_key);
    assert_eq!(keys.stage_identity(&genesis_id)?, device);
    context.sequence += 1;
    let retry = keys.stage(&context)?;
    assert_eq!(retry.key, initial.key);
    assert!(initial.verify_possession(context.sequence).is_err());
    retry.verify_possession(context.sequence)?;
    context.admission += 1;
    assert_ne!(keys.stage(&context)?.key.public_key, retry.key.public_key);
    context.device = [3; 32];
    assert!(matches!(
        keys.stage(&context),
        Err(DeviceTransportError::WrongDevice)
    ));
    Ok(())
}

#[tokio::test]
async fn joining_device_follows_using_its_own_certified_transport_keys() -> anyhow::Result<()> {
    let home = tempfile::tempdir()?;
    let active_dir = home.path().join("active");
    let backup_dir = home.path().join("backup");
    let listen = "127.0.0.1:0".parse()?;
    let account = KeyIdentity::generate()?;
    let deployment = EmbeddedVeraDeployment {
        sealed_bulletin: false,
        chain_id: 9371,
        threshold: 1,
        operator_keys: vec![account.did().to_owned()],
        created: chrono::Utc::now().timestamp().try_into()?,
        policies: Vec::new(),
        devices: Vec::new(),
    };
    let seed = TransportSeed::generate()?;
    let active_key = DeviceKey::generate()?;
    let dealt = deployment.deal_with_transport(listen, Some(&seed))?;
    let active = start(
        &active_dir,
        deployment.clone(),
        HostDevice::Active {
            deployment: Box::new(dealt.clone()),
            switching: Some(Switching::new(active_key.clone(), Vec::new())),
        },
        HostTransport {
            validator: Some(seed),
            ..Default::default()
        },
        Some(listen),
    )
    .await?;
    let hosted = active.embedded_vera().unwrap();
    let expires = crate::test_support::unreached_deadline_at()
        .timestamp()
        .try_into()?;
    let store_key = StoreKey::from_host(&[19; 32])?;
    let keys = DeviceTransportKeys::for_home(&backup_dir, &store_key);
    let device = keys.stage_identity(&hosted.genesis_id())?;
    let identity = PublicKey::decode(Copying(device.as_slice()))?;
    let request = hosted
        .device_request(DeviceChange::Add(identity.clone()), expires)
        .await?;
    hosted
        .administer(&approve(&account, request).await?)
        .await?;
    let first = hosted.device_transport_context(device).await?;
    let enrollment = keys.stage(&first)?;
    let competing = hosted
        .device_request(
            DeviceChange::Add(DeviceKey::generate()?.public_key()),
            expires,
        )
        .await?;
    hosted
        .administer(&approve(&account, competing).await?)
        .await?;
    assert!(hosted
        .device_transport_request(&enrollment, expires)
        .await
        .is_err());

    let keys = DeviceTransportKeys::for_home(&backup_dir, &store_key);
    let context = hosted.device_transport_context(device).await?;
    let retry = keys.stage(&context)?;
    assert_eq!(retry.key, enrollment.key);
    let request = hosted
        .device_transport_request(
            &DeviceTransportEnrollment::decode(&retry.encode())?,
            expires,
        )
        .await?;
    hosted
        .administer(&approve(&account, request).await?)
        .await?;
    let trusted =
        ConsensusPublicKey::decode(Copying(hex::decode(hosted.consensus_key())?.as_slice()))?;
    let proof = hosted
        .device_transport_evidence(&device, 0, &trusted)
        .await?;
    let prepare_backup = || {
        keys.certified_backup(
            DeviceTransportAnchor {
                genesis_id: context.genesis_id,
                device: context.device,
                admission: context.admission,
                minimum_height: proof.height(),
            },
            &proof,
            &trusted,
            BackupRoute {
                record: dealt.record().to_vec(),
                active: hosted.consensus_addr(),
                peers: vec![Device {
                    key: active_key.public_key(),
                    address: hosted.consensus_addr(),
                }],
                proof_rpc: format!("http://{}", hosted.rpc_addr().unwrap()),
            },
        )
    };
    let (role, mut transport) = prepare_backup()?;
    transport.device_anchor.as_mut().unwrap().admission += 1;
    let refused = start(&backup_dir, deployment.clone(), role, transport, None)
        .await
        .err()
        .expect("an authenticated proof for another admission must be refused");
    assert!(format!("{refused:#}").contains("device transport proof has a different admission"));

    use super::super::{
        check_started, configure, configure_fresh, created, record, DocumentAcp, VeraBackup,
        VeraBackupPeer, VeraConnection, VeraDeploymentAnchor,
    };
    let data = backup_dir.join("data");
    std::fs::create_dir(&data)?;
    let joining: Arc<dyn crate::identity::NodeIdentity> = Arc::new(KeyIdentity::generate()?);
    let connection = VeraConnection::EmbeddedBackup {
        anchor: VeraDeploymentAnchor {
            host_node: account.did().to_owned(),
            group: "test-device-group".into(),
            account: identity::Did::new(account.did())?,
            deployment: hosted.chain_id(),
            consensus_key: hosted.consensus_key().to_owned(),
            genesis_id: hosted.genesis_id(),
            finality_transition: None,
            rpc_urls: Vec::new(),
        },
        backup: Box::new(VeraBackup {
            record: dealt.record().to_vec(),
            active: hosted.consensus_addr(),
            listen,
            peers: vec![VeraBackupPeer {
                key: device_id(&active_key),
                address: hosted.consensus_addr(),
            }],
            proof_rpc: format!("http://{}", hosted.rpc_addr().unwrap()),
            device,
            admission: context.admission,
            evidence: serde_json::to_value(&proof)?,
        }),
        // Device-group registration is exercised by protected-home initialization.
        device_registration: serde_json::Value::Null,
        rpc_listen: None,
    };
    let connection: VeraConnection = serde_json::from_str(&serde_json::to_string(&connection)?)?;
    let VeraConnection::EmbeddedBackup { anchor, backup, .. } = &connection else {
        anyhow::bail!("expected a paired backup");
    };
    let mut transitioned = anchor.clone();
    transitioned.finality_transition = Some(super::super::VeraFinalityCheckpoint {
        activation_commitment: [0x87; 32],
        activation_epoch: std::num::NonZeroU64::new(3).unwrap(),
        epoch_length: std::num::NonZeroU64::new(8).unwrap(),
        required_through: std::num::NonZeroU64::new(3).unwrap(),
    });
    let Err(error) = super::super::embedded_vera::prepare_backup(
        &data,
        &store_key,
        &joining,
        &transitioned,
        backup,
        false,
    )
    .await
    else {
        anyhow::bail!("a transitioning admission must verify its archive");
    };
    assert!(matches!(
        error,
        super::super::DocumentAcpError::BackupFinality { .. }
    ));
    assert!(error
        .to_string()
        .contains("ML-DSA archive has no proof for epoch 3"));
    assert!(std::fs::read_dir(&data)?.next().is_none());

    let mut unverified = super::super::embedded_vera::prepare_backup(
        &data, &store_key, &joining, anchor, backup, false,
    )
    .await?;
    unverified.data_dir = backup_dir.join("missing-checkpoint");
    let defra_node::EmbeddedVeraTransport::PairedBackup { finality, .. } =
        &mut unverified.transport
    else {
        anyhow::bail!("expected paired backup credentials");
    };
    *finality = Some(defra_node::Mldsa65FinalityConfig {
        activation_commitment: [0x87; 32],
        activation_epoch: std::num::NonZeroU64::new(3).unwrap(),
        epoch_length: std::num::NonZeroU64::new(8).unwrap(),
        required_through: std::num::NonZeroU64::new(3).unwrap(),
        evidence_dir: backup_dir.join("missing-checkpoint-consumer-evidence"),
    });
    let Err(error) = Node::builder().with_embedded_vera(unverified).build().await else {
        anyhow::bail!("backup started without the pinned checkpoint");
    };
    assert!(
        format!("{error:#}").contains("ML-DSA archive has no proof for epoch 3"),
        "{error:#}"
    );

    let mut policy: Option<String> = None;
    for fresh in [true, false] {
        let builder = Node::builder();
        let builder = if fresh {
            configure_fresh(
                builder,
                &data,
                &store_key,
                DocumentAcp::Vera,
                &joining,
                &connection,
            )
            .await?
        } else {
            configure(builder, &data, &store_key, DocumentAcp::Vera, &joining).await?
        };
        let backup = builder.build().await?;
        let following = backup.embedded_vera().unwrap();
        assert_eq!(following.genesis_id(), hosted.genesis_id());
        assert_eq!(following.identity().await?, identity);
        let observed = following
            .device_transport_evidence(&device, proof.height(), &trusted)
            .await?;
        assert!(observed.height() >= proof.height());
        let provider = backup.vera_acp().unwrap();
        if policy.is_none() {
            policy = Some(
                provider
                    .add_policy(joining.did(), BACKUP_POLICY, None)
                    .await?,
            );
        }
        assert!(provider
            .get_policy(policy.as_ref().unwrap())
            .await?
            .is_some());
        if fresh {
            record(
                &data,
                &created(&backup, DocumentAcp::Vera, &connection)?.unwrap(),
            )?;
        }
        check_started(&backup, &data, DocumentAcp::Vera)?;
        backup.shutdown().await?;
    }
    let node_dir = super::super::node_dir(&data);
    assert!(!node_dir.join("transport.key").exists());
    assert!(!node_dir.join("mldsa65-transport").exists());
    let remove = hosted
        .device_request(DeviceChange::Remove(identity), expires)
        .await?;
    hosted.administer(&approve(&account, remove).await?).await?;
    assert!(hosted
        .device_transport_evidence(&device, proof.height(), &trusted)
        .await
        .is_err());
    active.shutdown().await?;
    Ok(())
}

const BACKUP_POLICY: &str = "\
name: backup
resources:
  - name: document
    permissions:
      - name: read
        expr: reader
    relations:
      - name: reader
        types:
          - actor
";

async fn approve(
    account: &KeyIdentity,
    request: AdministrativeRequest,
) -> anyhow::Result<SignedAdministrativeRequest> {
    let signature = account.sign(&request.signing_digest()?).await?;
    Ok(SignedAdministrativeRequest {
        request,
        approvals: vec![OperatorApproval {
            signer: 0,
            signature: hex::encode(signature),
            webauthn: None,
        }],
    })
}

async fn start(
    directory: &Path,
    deployment: EmbeddedVeraDeployment,
    device: HostDevice,
    transport: HostTransport,
    rpc_listen: Option<SocketAddr>,
) -> anyhow::Result<Node> {
    let keyring = Arc::new(WorkerKeyring::for_home(
        directory,
        &StoreKey::from_host(&[19; 32])?,
    ));
    Ok(Node::builder()
        .with_embedded_vera(EmbeddedVeraConfig {
            transport: defra_node::EmbeddedVeraTransport::Provided(transport),
            data_dir: directory.join("vera"),
            deployment,
            device,
            listen: "127.0.0.1:0".parse()?,
            dialable: None,
            start_deadline: Duration::from_secs(30),
            stop_deadline: Duration::from_secs(20),
            actor: EmbeddedVeraActor::Secp256k1Key(vec![5; 32]),
            rpc_listen,
            worker_dir: directory.join("worker"),
            keyring,
            tuning: Default::default(),
        })
        .build()
        .await?)
}

#[tokio::test]
#[ignore = "requires the local embedded Vera activation fixture on stdin"]
async fn transitioned_backup_relays_writes_reads_and_reopens() -> anyhow::Result<()> {
    use super::super::{
        check_started, configure, configure_fresh, created, record, DocumentAcp, VeraBackup,
        VeraConnection, VeraDeploymentAnchor,
    };

    #[derive(serde::Deserialize)]
    struct Fixture {
        anchor: VeraDeploymentAnchor,
        backup: VeraBackup,
        identity_seed: Vec<u8>,
        transport_seed: Vec<u8>,
    }

    let fixture: Fixture = serde_json::from_reader(std::io::stdin().lock())?;
    let home = tempfile::tempdir()?;
    let data = home.path().join("data");
    std::fs::create_dir(&data)?;
    let key = StoreKey::from_host(&[20; 32])?;
    let keys = DeviceTransportKeys::for_home(home.path(), &key);
    keys.0.create(
        &identity_name(&fixture.anchor.genesis_id),
        &Zeroizing::new(fixture.identity_seed),
    )?;
    keys.0.create(
        &key_name(
            &fixture.anchor.genesis_id,
            &fixture.backup.device,
            fixture.backup.admission,
        ),
        &Zeroizing::new(fixture.transport_seed),
    )?;
    let identity: Arc<dyn crate::identity::NodeIdentity> = Arc::new(KeyIdentity::generate()?);
    let rpc_listen = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?;
    let connection = VeraConnection::EmbeddedBackup {
        anchor: fixture.anchor,
        backup: Box::new(fixture.backup),
        device_registration: serde_json::Value::Null,
        rpc_listen: Some(rpc_listen),
    };
    let builder = configure_fresh(
        Node::builder(),
        &data,
        &key,
        DocumentAcp::Vera,
        &identity,
        &connection,
    )
    .await?;
    let backup = builder.build().await?;
    assert_eq!(backup.embedded_vera_rpc_addr(), Some(rpc_listen));
    record(
        &data,
        &created(&backup, DocumentAcp::Vera, &connection)?.unwrap(),
    )?;
    check_started(&backup, &data, DocumentAcp::Vera)?;
    let provider = backup.vera_acp().unwrap();
    let policy = provider
        .add_policy(identity.did(), BACKUP_POLICY, None)
        .await?;
    assert!(provider.get_policy(&policy).await?.is_some());
    backup.shutdown().await?;
    drop(backup);

    let builder = configure(Node::builder(), &data, &key, DocumentAcp::Vera, &identity).await?;
    let restarted = builder.build().await?;
    assert_eq!(restarted.embedded_vera_rpc_addr(), Some(rpc_listen));
    check_started(&restarted, &data, DocumentAcp::Vera)?;
    let provider = restarted.vera_acp().unwrap();
    assert!(provider.get_policy(&policy).await?.is_some());
    restarted.shutdown().await?;
    Ok(())
}
