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

/// The deployment a home's device deals: administered as
/// [`initial_administration`] decides, with `dealer`, the transport key of
/// the device that deals it, in a shared home's genesis device list.
pub(super) fn deployment(
    node_did: &str,
    account: Option<&identity::Did>,
    dealer: Option<&DeviceKey>,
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
        devices: dealer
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

/// Where the embedded node's signing material comes from.
pub(super) enum Keys {
    /// Dealt for a new home, whose device was given `device`, and kept by
    /// [`keep_keys`] once the node runs.
    Deal(Box<DeviceKey>),
    /// Read from where the home keeps it.
    Held(super::HeldKeys),
}

/// Where a backup's device key comes from.
pub(super) enum BackupKeys {
    /// Carried by the pairing that creates the home, and kept by
    /// [`keep_paired`] once the node runs.
    Given(Box<DeviceKey>),
    /// Read from where the home keeps it.
    Held(super::HeldKeys),
}

/// The part the embedded node takes in its home.
pub(super) enum Role {
    /// Validates the home with its signing material.
    Active(Keys),
    /// Follows the active device it reaches at `active`, from the home's
    /// genesis `record`, under its device key.
    Backup {
        record: Vec<u8>,
        active: SocketAddr,
        keys: BackupKeys,
    },
}

/// Where a home's node keeps its state and listens.
pub(super) struct Place<'a> {
    pub(super) node_dir: &'a Path,
    /// The home's Vera directory.
    pub(super) root: &'a Path,
    /// The consensus listener a shared home's device asks for
    /// (`reach::listener`). Without one the node listens on loopback at a
    /// port the system picks.
    pub(super) listen: Option<SocketAddr>,
    /// The address the account's other devices reach this device at, when
    /// it is not the listener's own, as through a forwarder. `None`
    /// announces the listener's address.
    pub(super) dialable: Option<SocketAddr>,
}

/// The address `node`'s consensus listener bound, with the port the system
/// chose for port 0. A shared home keeps it, so the address its other
/// devices list stays valid across restarts.
pub(super) fn bound_listen(node: &defra_node::Node) -> Result<SocketAddr, super::DocumentAcpError> {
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

/// How the home's node answered a new device list.
///
/// External premise: `HostError::DevicesElapsed` is a set the node did not
/// answer within its deadline, after which it may hold either list and
/// asking again sets it; `HostError::Devices` leaves the list the node held;
/// every other error of the call is of a node that no longer runs.
pub(super) fn set_outcome(error: &defra_node::Error) -> super::device_sync::SetOutcome {
    use super::device_sync::SetOutcome;
    use vera_embedded::{DeviceRefusal, Error, HostError};
    match error {
        defra_node::Error::EmbeddedVera(vera_embedded::Error::Host(HostError::DevicesElapsed(
            _,
        ))) => SetOutcome::Elapsed,
        defra_node::Error::EmbeddedVera(vera_embedded::Error::Host(HostError::Devices(
            DeviceRefusal::Stopped,
        ))) => SetOutcome::Stopped,
        defra_node::Error::EmbeddedVera(vera_embedded::Error::Host(HostError::Devices(_))) => {
            SetOutcome::Refused
        }
        _ => SetOutcome::Stopped,
    }
}

/// What a person reads when the home's node did not take a new device list.
pub(super) fn devices_refused(error: defra_node::Error) -> super::DocumentAcpError {
    use super::DocumentAcpError;
    use vera_embedded::{DeviceRefusal, Error, HostError};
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
pub(super) fn transport_key(device: &DeviceKey) -> String {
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
pub(super) fn others(
    devices: &[HomeDevice],
    own: &str,
) -> Result<Vec<Device>, super::DocumentAcpError> {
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
pub(super) fn device_key(key: &str) -> Result<vera_embedded::PublicKey, super::DocumentAcpError> {
    use commonware_codec::DecodeExt as _;
    hex::decode(key)
        .ok()
        .and_then(|bytes| {
            vera_embedded::PublicKey::decode(commonware_codec::Copying(bytes.as_slice())).ok()
        })
        .ok_or(super::DocumentAcpError::DevicesDamaged)
}

/// A new device key for a new home's device.
pub(super) fn new_device() -> Result<DeviceKey, super::DocumentAcpError> {
    DeviceKey::generate()
        .map_err(|source| super::DocumentAcpError::KeysNotCreated(Box::new(source)))
}

/// `devices` is the home's device list: the node of a device that validates
/// the home admits every other listed device as a backup, and a backup
/// follows the listed active device under its own device key. A shared home
/// (one with an `account`) starts its active device with switching, even
/// while it lists no other device, so a device paired later is admitted
/// without a restart; a home on one device starts its node without
/// switching, as a node with no peers.
pub(super) fn config(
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
    let dealer = match &role {
        Role::Active(Keys::Deal(device)) => Some(device.as_ref()),
        _ => None,
    };
    let identity = deployment(node.did(), account, dealer, sealed_bulletin);
    let shared = account.is_some();
    let active_switching =
        |device: DeviceKey| -> Result<Option<Switching>, super::DocumentAcpError> {
            shared.then(|| switching(device, devices)).transpose()
        };
    let device = match role {
        Role::Active(Keys::Deal(device)) => EmbeddedVeraDevice::Active {
            deployment: Box::new(
                identity
                    .deal(listen)
                    .map_err(|source| super::DocumentAcpError::KeysNotCreated(Box::new(source)))?,
            ),
            switching: active_switching(*device)?,
        },
        Role::Active(Keys::Held(held)) => {
            let held = held_keys::load(held, key, root)?;
            let stored = held
                .deployment
                .ok_or(super::DocumentAcpError::KeysMissing)?;
            check_held_identity(&stored, &identity, shared)?;
            EmbeddedVeraDevice::Active {
                deployment: Box::new(stored),
                switching: active_switching(held.device)?,
            }
        }
        Role::Backup {
            record,
            active,
            keys,
        } => EmbeddedVeraDevice::Backup {
            record,
            active,
            switching: Some(
                Some(switching(
                    match keys {
                        BackupKeys::Given(device) => *device,
                        BackupKeys::Held(held) => held_keys::load(held, key, root)?.device,
                    },
                    devices,
                )?)
                .filter(|switching| !switching.devices.is_empty())
                .ok_or(super::DocumentAcpError::DevicesDamaged)?,
            ),
        },
    };
    Ok(EmbeddedVeraConfig {
        data_dir: node_dir.to_path_buf(),
        deployment: identity,
        device,
        transport: defra_node::EmbeddedVeraTransport::default(),
        listen,
        dialable: place.dialable,
        start_deadline: START_DEADLINE,
        stop_deadline: STOP_DEADLINE,
        actor: EmbeddedVeraActor::Signer(Arc::new(NodeSigner {
            node: Arc::clone(node),
        })),
        rpc_listen: None,
        worker_dir: root.join(WORKER_DIR_NAME),
        keyring: Arc::new(WorkerKeyring::for_home(root, key)),
        tuning: vera::AcpTuning::default(),
    })
}

/// Verify that a reopened held deployment matches this build's seeded policies
/// and, for a solo home, this node's chain identifier (`DocumentAcpChoice.reopen`).
fn check_held_identity(
    stored: &vera_embedded::SoloDeployment,
    expected: &EmbeddedVeraDeployment,
    shared: bool,
) -> Result<(), super::DocumentAcpError> {
    let actual = stored
        .identity()
        .map_err(|_| super::DocumentAcpError::KeysDamaged)?;
    if !shared && actual.chain_id != expected.chain_id {
        return Err(super::DocumentAcpError::DeploymentDiffers {
            what: "the home's stored identity belongs to another node",
        });
    }
    let policies_match = actual.policies.len() == expected.policies.len()
        && actual
            .policies
            .iter()
            .zip(&expected.policies)
            .all(|(actual, expected)| {
                actual.definition == expected.definition
                    && actual.nonce.0 == expected.nonce.0
                    && actual.owner == expected.creator
            });
    if !policies_match {
        return Err(super::DocumentAcpError::DeploymentDiffers {
            what: "the home's seeded policies differ from this build",
        });
    }
    Ok(())
}

/// Keep what this device holds of the home `node` runs: its new `device`
/// key and, on a device that validates the home, the signing material
/// [`Keys::Deal`] dealt, where the home keeps its store key.
pub(super) async fn keep_keys(
    node: &defra_node::Node,
    device: DeviceKey,
    validates: bool,
    key: &StoreKey,
    root: &Path,
) -> Result<super::HeldKeys, super::DocumentAcpError> {
    let hosted = node
        .embedded_vera()
        .ok_or(super::DocumentAcpError::Unavailable)?;
    let deployment = if validates {
        Some(
            hosted
                .export()
                .await
                .map_err(|source| super::DocumentAcpError::KeysNotKept(Box::new(source)))?,
        )
    } else {
        None
    };
    let held = held_keys::Held { device, deployment };
    let place = held_keys::Place::of(key, root)?;
    tokio::task::spawn_blocking(move || place.keep(&held))
        .await
        .map_err(|source| super::DocumentAcpError::KeysNotKept(Box::new(source)))?
}

/// Keep what a paired backup holds of its home: its `device` key and the
/// home's `deployment`, so it can take the home over later.
pub(super) async fn keep_paired(
    device: DeviceKey,
    deployment: vera_embedded::SoloDeployment,
    key: &StoreKey,
    root: &Path,
) -> Result<super::HeldKeys, super::DocumentAcpError> {
    let held = held_keys::Held {
        device,
        deployment: Some(deployment),
    };
    let place = held_keys::Place::of(key, root)?;
    tokio::task::spawn_blocking(move || place.keep(&held))
        .await
        .map_err(|source| super::DocumentAcpError::KeysNotKept(Box::new(source)))?
}

/// What the home at `data` keeps with its store key `key`: its device key
/// and the deployment's signing material, which a backup keeps for a
/// takeover.
pub(super) fn held(
    data: &Path,
    key: &StoreKey,
) -> Result<(DeviceKey, Option<vera_embedded::SoloDeployment>), super::DocumentAcpError> {
    let held = super::recorded_deployment(data)?
        .and_then(|deployment| deployment.keys)
        .ok_or(super::DocumentAcpError::KeysMissing)?;
    let held = held_keys::load(held, key, &super::vera_dir(data))?;
    Ok((held.device, held.deployment))
}

/// What the home keeps in `held`, as [`keep_keys`] or [`keep_paired`] kept it.
#[cfg(test)]
pub(super) fn load_held(
    held: super::HeldKeys,
    key: &StoreKey,
    root: &Path,
) -> Result<(DeviceKey, Option<vera_embedded::SoloDeployment>), super::DocumentAcpError> {
    let held = held_keys::load(held, key, root)?;
    Ok((held.device, held.deployment))
}
