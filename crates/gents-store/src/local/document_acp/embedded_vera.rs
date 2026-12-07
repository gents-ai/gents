use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use defra_node::keyring::{self, FileKeyring, Keyring};

use defra_node::{
    EmbeddedVeraActor, EmbeddedVeraConfig, EmbeddedVeraDeployment, EmbeddedVeraTransport,
};
use sha2::{Digest as _, Sha256};
use vera::vera_rs::{DelegationAlgorithm, DelegationSigner, SignerError};
use zeroize::Zeroizing;

use crate::identity::NodeIdentity;
use crate::local::store_key::StoreKey;

#[cfg(test)]
mod tests;

const WORKER_DIR_NAME: &str = "worker";
const KEYS_DIR_NAME: &str = "keys";
const START_DEADLINE: Duration = Duration::from_secs(60);
const STOP_DEADLINE: Duration = Duration::from_secs(10);
const CHAIN_ID_DOMAIN: &[u8] = b"gents embedded vera deployment v1\0";
const KEYRING_DOMAIN: &[u8] = b"gents embedded vera worker keyring v1";

/// A deployment's chain identifier is fixed when its directory is first used
/// and checked on every reopen, so it is a function of the node's DID alone.
/// It stays below 2^53 so that a client reading it as a JSON number keeps it
/// exact.
fn chain_id(node_did: &str) -> u64 {
    let digest = Sha256::new()
        .chain_update(CHAIN_ID_DOMAIN)
        .chain_update(node_did.as_bytes())
        .finalize();
    let mut bytes = [0_u8; 8];
    bytes.copy_from_slice(&digest[..8]);
    (u64::from_be_bytes(bytes) & ((1 << 53) - 1)).max(1)
}

pub(super) fn deployment(
    node_did: &str,
    account: Option<&identity::Did>,
    sealed_bulletin: bool,
) -> EmbeddedVeraDeployment {
    let mut operator_keys = vec![node_did.to_owned()];
    if let Some(account) = account {
        operator_keys.push(account.to_string());
        operator_keys.sort_unstable();
    }
    EmbeddedVeraDeployment {
        chain_id: chain_id(node_did),
        threshold: if account.is_some() { 2 } else { 1 },
        operator_keys,
        devices: Vec::new(),
        sealed_bulletin,
        created: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs()),
        policies: gents_protocol::schemas::BuiltInPolicy::ALL
            .iter()
            .map(if account.is_some() {
                crate::schema::catalog::vera_seed::seed_transport_v2
            } else {
                crate::schema::catalog::vera_seed::seed
            })
            .collect(),
    }
}

struct NodeSigner {
    node: Arc<dyn NodeIdentity>,
}

impl DelegationSigner for NodeSigner {
    fn did(&self) -> &str {
        self.node.did()
    }

    fn algorithm(&self) -> DelegationAlgorithm {
        DelegationAlgorithm::EdDsa
    }

    fn sign<'a>(
        &'a self,
        signing_input: &'a [u8],
    ) -> defra_core::thread_bounds::MaybeBoxFuture<'a, vera_delegation::Result<Vec<u8>>> {
        Box::pin(async move {
            self.node.sign(signing_input).await.map_err(|error| {
                SignerError::Failed(gents_protocol::error_chain::ErrorChain(&error).to_string())
                    .into()
            })
        })
    }
}

/// Opened on first use. The store's data directory must hold nothing when
/// DefraDB creates the store in it, so nothing of the Vera node's may be
/// created before the node is built; DefraDB opens the store first and
/// reaches the worker's keyring afterwards.
pub(super) struct WorkerKeyring {
    directory: PathBuf,
    password: Zeroizing<Vec<u8>>,
    opened: OnceLock<FileKeyring>,
}

impl WorkerKeyring {
    pub(super) fn for_home(root: &Path, key: &StoreKey) -> Self {
        let mut password = Zeroizing::new(vec![0_u8; 32]);
        key.with_secret(|secret| {
            hkdf::Hkdf::<Sha256>::new(None, secret)
                .expand(KEYRING_DOMAIN, &mut password)
                .expect("HKDF-SHA256 expands to 32 bytes")
        });
        Self {
            directory: root.join(KEYS_DIR_NAME),
            password,
            opened: OnceLock::new(),
        }
    }

    fn opened(&self) -> keyring::Result<&FileKeyring> {
        if let Some(opened) = self.opened.get() {
            return Ok(opened);
        }
        let opened = FileKeyring::open(&self.directory, self.password.to_vec())?;
        Ok(self.opened.get_or_init(|| opened))
    }

    pub(super) fn open_existing(&self) -> keyring::Result<FileKeyring> {
        #[cfg(unix)]
        {
            FileKeyring::open_existing(&self.directory, self.password.to_vec())
        }
        #[cfg(not(unix))]
        {
            Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "read-only Vera device keyring preflight requires Unix permissions",
            )
            .into())
        }
    }
}

impl Keyring for WorkerKeyring {
    fn set(&self, name: &str, key: &[u8]) -> keyring::Result<()> {
        self.opened()?.set(name, key)
    }

    fn create(&self, name: &str, key: &[u8]) -> keyring::Result<()> {
        self.opened()?.create(name, key)
    }

    fn get(&self, name: &str) -> keyring::Result<Zeroizing<Vec<u8>>> {
        self.opened()?.get(name)
    }

    fn delete(&self, name: &str) -> keyring::Result<()> {
        self.opened()?.delete(name)
    }

    fn list(&self) -> keyring::Result<Vec<String>> {
        self.opened()?.list()
    }
}

pub(super) fn deployment_differs(error: &defra_node::Error) -> Option<&'static str> {
    match error {
        defra_node::Error::EmbeddedVera(vera_embedded::Error::Host(
            vera_embedded::HostError::Start(vera_node::EmbedError::Deployment(
                vera_node::SoloError::Mismatch(what),
            )),
        )) => Some(what),
        _ => None,
    }
}

pub(super) fn provider_time(node: &defra_node::Node) -> Option<u64> {
    use acp::RemotePolicies as _;
    node.vera_acp()?.light_client_status().ok()?.chain_time
}

pub(super) fn delegation_audience(
    node: &defra_node::Node,
) -> Option<gents_protocol::delegation_audience::DelegationAudience> {
    use acp::RemotePolicies as _;
    let audience = node.vera_acp()?.light_client_status().ok()?.delegation?;
    Some(gents_protocol::delegation_audience::DelegationAudience {
        worker: audience.worker,
        deployment: audience.deployment,
        genesis_id: audience
            .genesis_id
            .map(|genesis| format!("0x{}", hex::encode(genesis))),
    })
}

impl super::VeraDeploymentAnchor {
    /// Read the host's locally verified genesis for exporting a follower anchor.
    /// Both embedded (`Host`) and standalone (`ExternalHost`) hosts may export an
    /// anchor; followers and solo homes return `Ok(None)`.
    pub fn from_host(
        node: &defra_node::Node,
        data: &Path,
    ) -> Result<Option<Self>, super::DocumentAcpError> {
        use acp::RemotePolicies as _;
        let Some(deployment) = super::recorded_deployment(data)? else {
            return Ok(None);
        };
        let Some(scope) = deployment.transport else {
            return Ok(None);
        };
        let (account, expected_chain_id, consensus_key, rpc_urls, transition) =
            match deployment.connection {
                super::VeraConnection::Host { account, .. } => {
                    let Some(hosted) = node.embedded_vera_trust() else {
                        return Ok(None);
                    };
                    if deployment.consensus_key != hosted.consensus_key {
                        return Err(super::DocumentAcpError::DeploymentReplaced {
                            path: data.join(super::DEPLOYMENT_RECORD),
                        });
                    }
                    (
                        account,
                        hosted.chain_id,
                        hosted.consensus_key.clone(),
                        Vec::new(),
                        None,
                    )
                }
                super::VeraConnection::ExternalHost {
                    rpc_urls,
                    account,
                    deployment: chain_id,
                    consensus_key,
                    finality_transition,
                } => {
                    if deployment.consensus_key != consensus_key {
                        return Err(super::DocumentAcpError::DeploymentReplaced {
                            path: data.join(super::DEPLOYMENT_RECORD),
                        });
                    }
                    (
                        account,
                        chain_id,
                        consensus_key,
                        rpc_urls,
                        finality_transition,
                    )
                }
                _ => return Ok(None),
            };
        if scope.account != account || scope.host_node != scope.device_node {
            return Err(super::DocumentAcpError::DeploymentReplaced {
                path: data.join(super::DEPLOYMENT_RECORD),
            });
        }
        let audience = node
            .vera_acp()
            .and_then(|provider| provider.light_client_status().ok()?.delegation);
        Ok(audience.and_then(|audience| {
            let genesis_id = audience.genesis_id?;
            (audience.deployment == expected_chain_id).then_some(Self {
                account,
                host_node: scope.host_node,
                group: scope.group,
                deployment: expected_chain_id,
                consensus_key,
                genesis_id,
                finality_transition: transition.map(|pins| pins.checkpoint),
                rpc_urls,
            })
        }))
    }

    /// Configure the paired device's own signer, worker journal and encrypted
    /// keyring. The local port terminates a private route to the active device.
    pub fn configure_follower(
        &self,
        builder: defra_node::NodeBuilder,
        local_port: std::num::NonZeroU16,
        data: &Path,
        key: &StoreKey,
        node: &Arc<dyn NodeIdentity>,
    ) -> Result<defra_node::NodeBuilder, super::DocumentAcpError> {
        let rpc_url = format!("http://{}:{local_port}", Ipv4Addr::LOCALHOST);
        configure_external(
            builder,
            ExternalVeraTarget {
                rpc_url: &rpc_url,
                consensus_key: &self.consensus_key,
                deployment_id: self.deployment,
                genesis_id: Some(self.genesis_id),
                finality_transition: self.finality_transition.as_ref(),
            },
            data,
            key,
            node,
        )
    }
}

pub(super) struct ExternalVeraTarget<'a> {
    pub rpc_url: &'a str,
    pub consensus_key: &'a str,
    pub deployment_id: u64,
    pub genesis_id: Option<[u8; 32]>,
    pub finality_transition: Option<&'a super::VeraFinalityCheckpoint>,
}

pub(super) fn configure_external(
    builder: defra_node::NodeBuilder,
    target: ExternalVeraTarget<'_>,
    data: &Path,
    key: &StoreKey,
    node: &Arc<dyn NodeIdentity>,
) -> Result<defra_node::NodeBuilder, super::DocumentAcpError> {
    if !super::signs_for_vera(node.as_ref()) {
        return Err(super::DocumentAcpError::NodeKeyCannotSign {
            node: node.did().to_owned(),
        });
    }
    let consensus_key = super::validate_consensus_key(target.consensus_key)?;
    let root = super::vera_dir(data);
    let config = defra_node::VeraConfig {
        rpc_address: target.rpc_url.to_owned(),
        consensus_key,
        deployment_id: target.deployment_id,
        genesis_id: target.genesis_id,
        actor: defra_node::VeraActor::Signer(Arc::new(NodeSigner {
            node: Arc::clone(node),
        })),
        worker_dir: root.join(WORKER_DIR_NAME),
        keyring: Arc::new(WorkerKeyring::for_home(&root, key)),
        tuning: vera::AcpTuning::default(),
    };
    Ok(match target.finality_transition {
        Some(pins) => builder.with_vera_transition(
            config,
            defra_node::Mldsa65FinalityConfig {
                activation_commitment: pins.activation_commitment,
                activation_epoch: pins.activation_epoch,
                epoch_length: pins.epoch_length,
                required_through: pins.required_through,
                evidence_dir: root.join("finality-evidence"),
            },
        ),
        None => builder.with_vera(config),
    })
}

pub(super) async fn prepare_backup(
    data: &Path,
    key: &StoreKey,
    node: &Arc<dyn NodeIdentity>,
    anchor: &super::VeraDeploymentAnchor,
    backup: &super::VeraBackup,
    recorded: bool,
) -> super::Result<EmbeddedVeraConfig> {
    use commonware_codec::{Copying, DecodeExt as _};
    use vera_embedded::{
        BlockId, ConsensusPublicKey, Device, DeviceTransportAnchor, DeviceTransportEvidence,
        LightBlockError, Mldsa65EvidenceStore, Mldsa65LiveFinality, Mldsa65ScheduleAnchor,
        PublicKey, VeraClient,
    };

    use super::device_transport::{BackupRoute, DeviceTransportError, DeviceTransportKeys};

    let public = super::validate_consensus_key(&anchor.consensus_key)?;
    let public = hex::decode(public).map_err(|_| super::DocumentAcpError::BackupRecord)?;
    let trust = ConsensusPublicKey::decode(Copying(public.as_slice()))
        .map_err(|_| super::DocumentAcpError::BackupRecord)?;
    let evidence: DeviceTransportEvidence = serde_json::from_value(backup.evidence.clone())
        .map_err(|_| super::DocumentAcpError::BackupRecord)?;
    let peers = backup
        .peers
        .iter()
        .map(|peer| {
            Ok(Device {
                key: PublicKey::decode(Copying(peer.key.as_slice()))
                    .map_err(|_| super::DocumentAcpError::BackupRecord)?,
                address: peer.address,
            })
        })
        .collect::<super::Result<Vec<_>>>()?;
    let home = data.parent().ok_or(super::DocumentAcpError::BackupRecord)?;
    let keys = DeviceTransportKeys::for_home(home, key);
    let route = BackupRoute {
        record: backup.record.clone(),
        active: backup.active,
        peers,
        proof_rpc: super::parse_rpc_url(&backup.proof_rpc)?,
    };
    let backup_finality = |reason| super::DocumentAcpError::BackupFinality { reason };
    let mut minimum_height = evidence.height();
    let (schedule, finality) = match &anchor.finality_transition {
        Some(pins) => {
            let floor = pins
                .required_through
                .get()
                .checked_mul(pins.epoch_length.get())
                .ok_or_else(|| {
                    backup_finality("required epoch exceeds the block height range".into())
                })?;
            minimum_height = minimum_height.max(floor);
            let archive = Arc::new(VeraClient::new(&route.proof_rpc));
            let evidence_dir = super::vera_dir(data).join("finality-evidence");
            let staging = if recorded {
                None
            } else {
                Some(tempfile::tempdir().map_err(|error| backup_finality(error.to_string()))?)
            };
            let store = Mldsa65EvidenceStore::new(
                staging
                    .as_ref()
                    .map_or(evidence_dir.as_path(), |dir| dir.path()),
            );
            let schedule_anchor = Mldsa65ScheduleAnchor {
                genesis: BlockId(anchor.genesis_id.into()),
                epoch_length: pins.epoch_length,
                historical_key: trust,
                activation_commitment: pins.activation_commitment.into(),
            };
            let (schedule, required_through) = tokio::time::timeout(START_DEADLINE, async {
                let schedule = archive
                    .restore_mldsa65_from_archive(
                        &store,
                        &schedule_anchor,
                        pins.activation_epoch.get(),
                        pins.required_through.get(),
                    )
                    .await
                    .map_err(|error| backup_finality(error.to_string()))?;
                let live = Mldsa65LiveFinality::new(schedule, archive, store);
                let verify =
                    || evidence.verify(&anchor.genesis_id, &backup.device, minimum_height, &live);
                let mut required_through = pins.required_through;
                if let Err(error) = verify() {
                    let Some(LightBlockError::UntrustedFinalityEpoch(epoch)) =
                        gents_protocol::error_chain::find_source(&error)
                    else {
                        return Err(backup_finality(error.to_string()));
                    };
                    if !live
                        .refresh_through(*epoch)
                        .await
                        .map_err(|error| backup_finality(error.to_string()))?
                    {
                        return Err(backup_finality(
                            "checkpoint proof exceeds the recovery window".into(),
                        ));
                    }
                    verify().map_err(|error| backup_finality(error.to_string()))?;
                    if let Some(epoch) = std::num::NonZeroU64::new(*epoch) {
                        required_through = required_through.max(epoch);
                    }
                }
                Ok::<_, super::DocumentAcpError>((live, required_through))
            })
            .await
            .map_err(|_| backup_finality("archive request timed out".into()))??;
            let finality = defra_node::Mldsa65FinalityConfig {
                activation_commitment: pins.activation_commitment,
                activation_epoch: pins.activation_epoch,
                epoch_length: pins.epoch_length,
                required_through,
                evidence_dir,
            };
            (Some(schedule), Some(finality))
        }
        None => (None, None),
    };
    let pin = DeviceTransportAnchor {
        genesis_id: anchor.genesis_id,
        device: backup.device,
        admission: backup.admission,
        minimum_height,
    };
    let (role, mut transport) = tokio::task::spawn_blocking(move || match schedule {
        Some(schedule) => keys.certified_backup(pin, &evidence, &schedule, route),
        None => keys.certified_backup(pin, &evidence, &trust, route),
    })
    .await
    .map_err(|error| {
        super::DocumentAcpError::BackupCredentials(DeviceTransportError::Runtime(error))
    })?
    .map_err(super::DocumentAcpError::BackupCredentials)?;
    if recorded {
        let scope = transport
            .device_anchor
            .ok_or(super::DocumentAcpError::BackupRecord)?;
        let keyring = WorkerKeyring::for_home(&super::vera_dir(data), key);
        transport.validator = tokio::task::spawn_blocking(move || {
            super::transport_staging::load_seed(&keyring, scope)
        })
        .await
        .map_err(|error| super::DocumentAcpError::BackupValidatorTransport(Box::new(error)))?
        .map_err(|error| super::DocumentAcpError::BackupValidatorTransport(error.into()))?;
    }
    let deployment = deployment(node.did(), Some(&anchor.account), false);
    let mut config = configuration(
        data,
        None,
        deployment,
        EmbeddedVeraTransport::PairedBackup {
            transport,
            finality,
        },
        key,
        node,
    );
    config.device = role;
    config.listen = backup.listen;
    Ok(config)
}

pub(super) fn configuration(
    data: &Path,
    port: Option<std::num::NonZeroU16>,
    deployment: EmbeddedVeraDeployment,
    transport: EmbeddedVeraTransport,
    key: &StoreKey,
    node: &Arc<dyn NodeIdentity>,
) -> EmbeddedVeraConfig {
    let root = super::vera_dir(data);
    EmbeddedVeraConfig {
        transport,
        device: defra_node::EmbeddedVeraDevice::Alone,
        dialable: None,
        data_dir: super::node_dir(data),
        deployment,
        listen: SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
        start_deadline: START_DEADLINE,
        stop_deadline: STOP_DEADLINE,
        actor: EmbeddedVeraActor::Signer(Arc::new(NodeSigner {
            node: Arc::clone(node),
        })),
        rpc_listen: port.map(|port| SocketAddr::from((Ipv4Addr::LOCALHOST, port.get()))),
        worker_dir: root.join(WORKER_DIR_NAME),
        keyring: Arc::new(WorkerKeyring::for_home(&root, key)),
        tuning: vera::AcpTuning::default(),
    }
}
