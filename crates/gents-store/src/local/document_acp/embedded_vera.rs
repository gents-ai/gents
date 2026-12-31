use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use defra_node::keyring::{self, FileKeyring, Keyring};

use defra_node::{
    EmbeddedVeraActor, EmbeddedVeraConfig, EmbeddedVeraDeployment, EmbeddedVeraDevice,
};
use sha2::{Digest as _, Sha256};
use vera::vera_rs::{DelegationAlgorithm, DelegationSigner, SignerError};
use vera_embedded::{Device, DeviceKey, Switching};
use zeroize::Zeroizing;

use super::HomeDevice;
use crate::identity::NodeIdentity;
use crate::local::store_key::StoreKey;

mod held_keys;
#[cfg(test)]
pub(super) mod tests;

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

/// `DocumentAcpChoice.Administrator`: the key a new deployment's operator
/// policy names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Administrator {
    Node,
    Account,
}

/// `DocumentAcpChoice.Administration`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Administration {
    pub(super) administrator: Administrator,
    pub(super) threshold: u16,
    pub(super) lists_own_device: bool,
}

/// `DocumentAcpChoice.initialAdministration`.
pub(super) fn initial_administration(shared: bool) -> Administration {
    if shared {
        Administration {
            administrator: Administrator::Account,
            threshold: 1,
            lists_own_device: true,
        }
    } else {
        Administration {
            administrator: Administrator::Node,
            threshold: 1,
            lists_own_device: false,
        }
    }
}

/// The deployment a home's device creates: administered as
/// [`initial_administration`] decides, with `creator`, the transport key of
/// the device that creates it, in a shared home's genesis device list.
pub fn deployment(
    node_did: &str,
    account: Option<&identity::Did>,
    creator: Option<&DeviceKey>,
    sealed_bulletin: bool,
) -> EmbeddedVeraDeployment {
    let administration = initial_administration(account.is_some());
    let operator = match (administration.administrator, account) {
        (Administrator::Account, Some(account)) => account.to_string(),
        _ => node_did.to_owned(),
    };
    EmbeddedVeraDeployment {
        chain_id: chain_id(node_did),
        threshold: administration.threshold,
        operator_keys: vec![operator],
        devices: creator
            .filter(|_| administration.lists_own_device)
            .map(|device| vec![device.public_key()])
            .unwrap_or_default(),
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

#[cfg(any(test, feature = "test-fixtures"))]
pub async fn journal_policy_create(
    data: &Path,
    store_key: &StoreKey,
    identity: Arc<dyn NodeIdentity>,
    deployment: u64,
    policy: &str,
    nonce: acp::PolicyNonce,
) -> anyhow::Result<(String, u64)> {
    use vera_delegation::{
        abi::{create_policy_calldata, ACP_ADDRESS},
        bearer::create_scoped_bearer_token,
    };

    let signer = NodeSigner { node: identity };
    let actor = vera::vera_rs::did_spelling::wire(signer.did());
    let root = super::vera_dir(data);
    let keyring = WorkerKeyring::for_home(&root, store_key);
    let mut worker = vera::vera_rs::NativeWorker::open(&root.join("worker"), &keyring, deployment)?;
    anyhow::ensure!(
        worker.pending().is_none(),
        "the fixture worker has a pending request"
    );
    let sequence = worker.next_sequence();
    let token = create_scoped_bearer_token(
        &signer,
        &actor,
        worker.did(),
        deployment,
        300,
        vera_crypto::jwt::DelegationScope::CreatePolicy,
    )
    .await?;
    worker.prepare(ACP_ADDRESS, create_policy_calldata(token, policy, nonce.0))?;
    Ok((
        vera::vera_rs::predict_policy_id(policy, nonce, &actor)?,
        sequence,
    ))
}

/// Opened on first use. The store's data directory must hold nothing when
/// DefraDB creates the store in it, so nothing of the Vera node's may be
/// created before the node is built; DefraDB opens the store first and
/// reaches the worker's keyring afterwards.
pub struct WorkerKeyring {
    directory: PathBuf,
    password: Zeroizing<Vec<u8>>,
    opened: OnceLock<FileKeyring>,
}

impl WorkerKeyring {
    pub fn for_home(root: &Path, key: &StoreKey) -> Self {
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
    /// Read the locally verified genesis of the external cluster this device
    /// bootstrapped the home on, for exporting a follower anchor; other homes
    /// return `Ok(None)`.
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
                super::VeraConnection::Shared {
                    account,
                    device:
                        super::SharedDevice::ExternalHost {
                            rpc_urls,
                            deployment: chain_id,
                            consensus_key,
                            finality_transition,
                        },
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
}

pub(super) struct ExternalVeraTarget<'a> {
    pub rpc_url: &'a str,
    pub consensus_key: &'a str,
    pub deployment_id: u64,
    pub genesis_id: Option<[u8; 32]>,
    pub finality_transition: Option<&'a super::VeraFinalityCheckpoint>,
}

/// What the node of a home that hosts no Vera node verifies a deployment's
/// finality under.
enum Verified {
    /// An external cluster's consensus key and, when pinned, its genesis.
    Cluster {
        consensus_key: String,
        genesis_id: Option<[u8; 32]>,
    },
    /// The trust root of the embedded home another node hosts.
    Home(vera::vera_rs::HomeTrust),
}

/// The provider of a home that hosts no Vera node: it reaches `rpc_url` and
/// acts as the home's Node, whose worker journal and keyring stay in the
/// home's own Vera directory.
fn remote(
    rpc_url: &str,
    deployment_id: u64,
    verified: Verified,
    data: &Path,
    key: &StoreKey,
    node: &Arc<dyn NodeIdentity>,
) -> Result<defra_node::VeraConfig, super::DocumentAcpError> {
    if !super::signs_for_vera(node.as_ref()) {
        return Err(super::DocumentAcpError::NodeKeyCannotSign {
            node: node.did().to_owned(),
        });
    }
    let (consensus_key, genesis_id, home) = match verified {
        Verified::Cluster {
            consensus_key,
            genesis_id,
        } => (consensus_key, genesis_id, None),
        Verified::Home(home) => (String::new(), None, Some(home)),
    };
    let root = super::vera_dir(data);
    Ok(defra_node::VeraConfig {
        rpc_address: rpc_url.to_owned(),
        consensus_key,
        deployment_id,
        genesis_id,
        actor: defra_node::VeraActor::Signer(Arc::new(NodeSigner {
            node: Arc::clone(node),
        })),
        worker_dir: root.join(WORKER_DIR_NAME),
        keyring: Arc::new(WorkerKeyring::for_home(&root, key)),
        tuning: vera::AcpTuning::default(),
        home,
    })
}

/// The builder of a client of the embedded home another node hosts and
/// serves at `rpc_url`. External premise: with a home trust root the
/// provider verifies under the home's committees from epoch 0 and ignores
/// the consensus key and the genesis identifier (`defra_node::VeraConfig`).
pub(super) fn configure_home_client(
    builder: defra_node::NodeBuilder,
    rpc_url: &str,
    deployment_id: u64,
    home: vera::vera_rs::HomeTrust,
    data: &Path,
    key: &StoreKey,
    node: &Arc<dyn NodeIdentity>,
) -> Result<defra_node::NodeBuilder, super::DocumentAcpError> {
    Ok(builder.with_vera(remote(
        rpc_url,
        deployment_id,
        Verified::Home(home),
        data,
        key,
        node,
    )?))
}

/// What a client home keeps of the embedded home `node` hosts and serves
/// over JSON-RPC: none for a node that hosts no home or serves no JSON-RPC.
pub fn client_connection(node: &defra_node::Node) -> Option<super::VeraConnection> {
    let trust = node.embedded_vera_trust()?;
    Some(super::VeraConnection::Client {
        rpc_url: super::home_client::served_at(node.embedded_vera_rpc_addr()?).ok()?,
        deployment: trust.chain_id,
        home: super::VeraHomeTrust::from(&trust.home),
    })
}

pub(super) fn configure_external(
    builder: defra_node::NodeBuilder,
    target: ExternalVeraTarget<'_>,
    data: &Path,
    key: &StoreKey,
    node: &Arc<dyn NodeIdentity>,
) -> Result<defra_node::NodeBuilder, super::DocumentAcpError> {
    let config = remote(
        target.rpc_url,
        target.deployment_id,
        Verified::Cluster {
            consensus_key: super::validate_consensus_key(target.consensus_key)?,
            genesis_id: target.genesis_id,
        },
        data,
        key,
        node,
    )?;
    let root = super::vera_dir(data);
    Ok(match target.finality_transition {
        Some(pins) => builder.with_vera_transition(
            config,
            defra_node::Mldsa65FinalityConfig {
                scheme: vera_crypto::committee_scheme::CommitteeScheme::MlDsa65,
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

/// Where this device's key, its name among the account's devices, comes
/// from.
pub(crate) enum Keys {
    /// Given to the device as its home is created, and kept by
    /// [`keep_device`] once the node runs.
    New(Box<DeviceKey>),
    /// Read from where the home keeps it.
    Held(super::HeldKeys),
}

/// The part the embedded node takes in its home. No part holds another
/// device's key: the node votes under the voter key it generated in its own
/// directory.
pub(crate) enum Role {
    /// Validates the home. `record` is the home's genesis record on a device
    /// that joined the home by pairing; the device that created the home
    /// passes none and its node reopens what it created.
    Active { keys: Keys, record: Option<Vec<u8>> },
    /// Follows the active device it reaches at `active`, from the home's
    /// genesis `record`, under its device key.
    Backup {
        record: Vec<u8>,
        active: SocketAddr,
        keys: Keys,
    },
}

/// Where a home's node keeps its state and listens.
pub(crate) struct Place<'a> {
    pub(crate) node_dir: &'a Path,
    /// The home's Vera directory.
    pub(crate) root: &'a Path,
    /// The consensus listener a shared home's device asks for
    /// (`reach::listener`). Without one the node listens on loopback at a
    /// port the system picks.
    pub(crate) listen: Option<SocketAddr>,
    /// The address the account's other devices reach this device at, when
    /// it is not the listener's own, as through a forwarder. `None`
    /// announces the listener's address.
    pub(crate) dialable: Option<SocketAddr>,
    /// Where the node serves its JSON-RPC methods to the clients of its
    /// home; none for a home no other node verifies against.
    pub(crate) rpc_listen: Option<SocketAddr>,
}

/// The address `node`'s consensus listener bound, with the port the system
/// chose for port 0. A shared home keeps it, so the address its other
/// devices list stays valid across restarts.
pub fn bound_listen(node: &defra_node::Node) -> Result<SocketAddr, super::DocumentAcpError> {
    node.embedded_vera_consensus_addr()
        .ok_or(super::DocumentAcpError::Unavailable)
}

/// Whether `node` did not start because its consensus listener could not bind.
///
/// External premise: `vera_embedded::HostError::is_p2p_bind` classifies only
/// consensus listener bind failures from the embedded Vera host.
pub(super) fn listener_taken(error: &defra_node::Error) -> bool {
    matches!(
        error,
        defra_node::Error::EmbeddedVera(vera_embedded::Error::Host(hosted)) if hosted.is_p2p_bind()
    )
}

/// What a person reads when the home's node did not take a new device list.
pub fn devices_refused(error: defra_node::Error) -> super::DocumentAcpError {
    use super::DocumentAcpError;
    use vera_embedded::{DeviceRefusal, HostError};
    match error {
        defra_node::Error::EmbeddedVera(vera_embedded::Error::Host(HostError::Devices(
            refusal,
        ))) => match refusal {
            DeviceRefusal::Capacity { .. } => DocumentAcpError::TooManyDevices,
            DeviceRefusal::Holder(_) | DeviceRefusal::Successor(_) => DocumentAcpError::HomeMoving,
            DeviceRefusal::Stopped => DocumentAcpError::HomeStopped,
            refusal => DocumentAcpError::NotPaired(Box::new(HostError::Devices(refusal))),
        },
        defra_node::Error::EmbeddedVera(vera_embedded::Error::Host(HostError::NotRunning)) => {
            DocumentAcpError::HomeStopped
        }
        error => DocumentAcpError::NotPaired(Box::new(error)),
    }
}

/// The transport key of `device` as a home's device list names it.
pub fn transport_key(device: &DeviceKey) -> String {
    use commonware_codec::Encode as _;
    hex::encode(device.public_key().encode())
}

/// The account's devices, under this device's `device` key, as its node
/// switches between them: the listed devices other than this one. A list
/// that does not name this device, or names a key that does not decode, is
/// damaged. A shared home that lists no other device yet switches to none.
fn switching(
    device: DeviceKey,
    devices: &[HomeDevice],
) -> Result<Switching, super::DocumentAcpError> {
    if devices.is_empty() {
        return Ok(Switching::new(device, Vec::new()));
    }
    let own = transport_key(&device);
    if !devices.iter().any(|listed| listed.key == own) {
        return Err(super::DocumentAcpError::DevicesDamaged);
    }
    let others = devices
        .iter()
        .filter(|listed| listed.key != own)
        .map(listed_device)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Switching::new(device, others))
}

/// The devices of `devices` other than the one whose Node is `own`, as the
/// running node of that device admits them. A list that names `own` other
/// than once, or names a key that does not decode, is damaged.
pub fn others(devices: &[HomeDevice], own: &str) -> Result<Vec<Device>, super::DocumentAcpError> {
    if devices.iter().filter(|listed| listed.node == own).count() != 1 {
        return Err(super::DocumentAcpError::DevicesDamaged);
    }
    devices
        .iter()
        .filter(|listed| listed.node != own)
        .map(listed_device)
        .collect()
}

fn listed_device(listed: &HomeDevice) -> Result<Device, super::DocumentAcpError> {
    Ok(Device {
        key: device_key(&listed.key)?,
        address: listed.address,
    })
}

/// The transport key a home's device list names as `key`.
pub fn device_key(key: &str) -> Result<vera_embedded::PublicKey, super::DocumentAcpError> {
    use commonware_codec::DecodeExt as _;
    hex::decode(key)
        .ok()
        .and_then(|bytes| {
            vera_embedded::PublicKey::decode(commonware_codec::Copying(bytes.as_slice())).ok()
        })
        .ok_or(super::DocumentAcpError::DevicesDamaged)
}

/// A new device key for a new home's device.
pub fn new_device() -> Result<DeviceKey, super::DocumentAcpError> {
    DeviceKey::generate()
        .map_err(|source| super::DocumentAcpError::KeysNotCreated(Box::new(source)))
}

pub fn sealed_bulletin(record: &[u8]) -> super::Result<bool> {
    #[derive(serde::Deserialize)]
    struct Genesis {
        #[serde(default)]
        sealed_bulletin: bool,
    }

    serde_json::from_slice::<Genesis>(record)
        .map(|genesis| genesis.sealed_bulletin)
        .map_err(|_| super::DocumentAcpError::PairingDamaged)
}

/// `devices` is the home's device list: the node of a device that validates
/// the home admits every other listed device as a backup, and a backup
/// follows the listed active device under its own device key. A shared home
/// (one with an `account`) starts its active device with switching, even
/// while it lists no other device, so a device paired later is admitted
/// without a restart; a home on one device starts its node without
/// switching, as a node with no peers.
pub(crate) fn config(
    place: &Place<'_>,
    account: Option<&identity::Did>,
    sealed_bulletin: bool,
    key: &StoreKey,
    node: &Arc<dyn NodeIdentity>,
    role: Role,
    devices: &[HomeDevice],
) -> Result<EmbeddedVeraConfig, super::DocumentAcpError> {
    let (node_dir, root) = (place.node_dir, place.root);
    let listen = place
        .listen
        .unwrap_or(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)));
    let shared = account.is_some();
    let own = |keys: Keys| -> Result<DeviceKey, super::DocumentAcpError> {
        Ok(match keys {
            Keys::New(device) => *device,
            Keys::Held(held) => held_keys::load(held, key, root)?.device,
        })
    };
    let (identity, device) = match role {
        Role::Active { keys, record } => {
            let own = own(keys)?;
            let creator = record.is_none().then_some(&own);
            (
                deployment(node.did(), account, creator, sealed_bulletin),
                EmbeddedVeraDevice::Active {
                    record,
                    switching: if shared {
                        Some(switching(own, devices)?)
                    } else {
                        None
                    },
                },
            )
        }
        Role::Backup {
            record,
            active,
            keys,
        } => (
            deployment(node.did(), account, None, sealed_bulletin),
            EmbeddedVeraDevice::Backup {
                record,
                active,
                switching: Some(
                    Some(switching(own(keys)?, devices)?)
                        .filter(|switching| !switching.devices.is_empty())
                        .ok_or(super::DocumentAcpError::DevicesDamaged)?,
                ),
            },
        ),
    };
    let switching = match &device {
        EmbeddedVeraDevice::Active { switching, .. }
        | EmbeddedVeraDevice::Backup { switching, .. } => switching.as_ref(),
        EmbeddedVeraDevice::Alone => None,
    };
    let transport = if let Some(switching) = switching {
        super::device_transport::DeviceTransportKeys::for_root(root, key)
            .installed(node_dir, switching.device_key.public_key().as_ref())
            .map_err(|error| super::DocumentAcpError::KeysUnreadable(Box::new(error)))?
            .map(defra_node::EmbeddedVeraTransport::Provided)
            .unwrap_or_default()
    } else {
        defra_node::EmbeddedVeraTransport::default()
    };
    Ok(EmbeddedVeraConfig {
        data_dir: node_dir.to_path_buf(),
        deployment: identity,
        device,
        transport,
        listen,
        dialable: place.dialable,
        start_deadline: START_DEADLINE,
        stop_deadline: STOP_DEADLINE,
        actor: EmbeddedVeraActor::Signer(Arc::new(NodeSigner {
            node: Arc::clone(node),
        })),
        rpc_listen: place.rpc_listen,
        worker_dir: root.join(WORKER_DIR_NAME),
        keyring: Arc::new(WorkerKeyring::for_home(root, key)),
        tuning: vera::AcpTuning::default(),
    })
}

/// Keep this device's `device` key where the home keeps its store key.
pub async fn keep_device(
    device: DeviceKey,
    key: &StoreKey,
    root: &Path,
) -> Result<super::HeldKeys, super::DocumentAcpError> {
    let held = held_keys::Held { device };
    let place = held_keys::Place::of(key, root)?;
    nuclei::task::spawn_blocking(move || place.keep(&held))
        .join()
        .await
        .map_err(|source| {
            super::DocumentAcpError::KeysNotKept(Box::new(std::io::Error::other(
                source.to_string(),
            )))
        })?
}

/// The device key the home at `data` keeps with its store key `key`.
pub fn held(data: &Path, key: &StoreKey) -> Result<DeviceKey, super::DocumentAcpError> {
    super::ensure_compatible_key_format(data)?;
    let held = super::recorded_deployment(data)?
        .and_then(|deployment| deployment.keys)
        .ok_or(super::DocumentAcpError::KeysMissing)?;
    Ok(held_keys::load(held, key, &super::vera_dir(data))?.device)
}
