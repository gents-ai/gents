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
use vera_embedded::DeviceKey;
use zeroize::Zeroizing;

use crate::identity::NodeIdentity;
use crate::local::store_key::StoreKey;

mod held_keys;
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

fn deployment(node_did: &str, account: Option<&identity::Did>) -> EmbeddedVeraDeployment {
    let mut operator_keys = vec![node_did.to_owned()];
    if let Some(account) = account {
        operator_keys.push(account.to_string());
        operator_keys.sort_unstable();
    }
    EmbeddedVeraDeployment {
        chain_id: chain_id(node_did),
        threshold: if account.is_some() { 2 } else { 1 },
        operator_keys,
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
    ) -> defra_core::thread_bounds::MaybeBoxFuture<'a, std::result::Result<Vec<u8>, SignerError>>
    {
        Box::pin(async move {
            self.node.sign(signing_input).await.map_err(|error| {
                SignerError::Failed(gents_protocol::error_chain::ErrorChain(&error).to_string())
            })
        })
    }
}

/// Opened on first use. The store's data directory must hold nothing when
/// DefraDB creates the store in it, so nothing of the Vera node's may be
/// created before the node is built; DefraDB opens the store first and
/// reaches the worker's keyring afterwards.
struct WorkerKeyring {
    directory: PathBuf,
    password: Zeroizing<Vec<u8>>,
    opened: OnceLock<FileKeyring>,
}

impl WorkerKeyring {
    fn new(directory: PathBuf, key: &StoreKey) -> Self {
        let mut password = Zeroizing::new(vec![0_u8; 32]);
        key.with_secret(|secret| {
            hkdf::Hkdf::<Sha256>::new(None, secret)
                .expand(KEYRING_DOMAIN, &mut password)
                .expect("HKDF-SHA256 expands to 32 bytes")
        });
        Self {
            directory,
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
        defra_node::Error::EmbeddedVera(vera_embedded::HostError::Start(
            vera_node::EmbedError::Deployment(vera_node::SoloError::Mismatch(what)),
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
        let (account, expected_chain_id, consensus_key, rpc_urls) = match deployment.connection {
            super::VeraConnection::ExternalHost {
                rpc_urls,
                account,
                deployment: chain_id,
                consensus_key,
            } => {
                if deployment.consensus_key != consensus_key {
                    return Err(super::DocumentAcpError::DeploymentReplaced {
                        path: data.join(super::DEPLOYMENT_RECORD),
                    });
                }
                (account, chain_id, consensus_key, rpc_urls)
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
    Ok(builder.with_vera(defra_node::VeraConfig {
        rpc_address: target.rpc_url.to_owned(),
        consensus_key,
        deployment_id: target.deployment_id,
        genesis_id: target.genesis_id,
        actor: defra_node::VeraActor::Signer(Arc::new(NodeSigner {
            node: Arc::clone(node),
        })),
        worker_dir: root.join(WORKER_DIR_NAME),
        keyring: Arc::new(WorkerKeyring::new(root.join(KEYS_DIR_NAME), key)),
        tuning: vera::AcpTuning::default(),
    }))
}

/// Where the embedded node's signing material comes from.
pub(super) enum Keys {
    /// Dealt for a new home, and kept by [`keep_keys`] once the node runs.
    Deal,
    /// Read from where the home keeps it.
    Held(super::HeldKeys),
}

/// The part the embedded node takes in its home.
pub(super) enum Role {
    /// Validates the home with its signing material.
    Active(Keys),
    /// Follows the active device it reaches at `active`, from the home's
    /// genesis `record`, under the device key the home keeps in `keys`.
    Backup {
        record: Vec<u8>,
        active: SocketAddr,
        keys: super::HeldKeys,
    },
}

/// A new device key for a new home's device.
pub(super) fn new_device() -> Result<DeviceKey, super::DocumentAcpError> {
    DeviceKey::generate()
        .map_err(|source| super::DocumentAcpError::KeysNotCreated(Box::new(source)))
}

pub(super) fn configure(
    builder: defra_node::NodeBuilder,
    node_dir: &Path,
    root: &Path,
    account: Option<&identity::Did>,
    key: &StoreKey,
    node: &Arc<dyn NodeIdentity>,
    role: Role,
) -> Result<defra_node::NodeBuilder, super::DocumentAcpError> {
    let listen = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
    let identity = deployment(node.did(), account);
    let device = match role {
        Role::Active(Keys::Deal) => EmbeddedVeraDevice::Active {
            deployment: Box::new(
                identity
                    .deal(listen)
                    .map_err(|source| super::DocumentAcpError::KeysNotCreated(Box::new(source)))?,
            ),
            switching: None,
        },
        Role::Active(Keys::Held(held)) => EmbeddedVeraDevice::Active {
            deployment: Box::new(
                held_keys::load(held, key, root)?
                    .deployment
                    .ok_or(super::DocumentAcpError::KeysMissing)?,
            ),
            switching: None,
        },
        Role::Backup {
            record,
            active,
            keys,
        } => {
            held_keys::load(keys, key, root)?;
            EmbeddedVeraDevice::Backup {
                record,
                active,
                switching: None,
            }
        }
    };
    Ok(builder.with_embedded_vera(EmbeddedVeraConfig {
        data_dir: node_dir.to_path_buf(),
        deployment: identity,
        device,
        listen,
        dialable: None,
        start_deadline: START_DEADLINE,
        stop_deadline: STOP_DEADLINE,
        actor: EmbeddedVeraActor::Signer(Arc::new(NodeSigner {
            node: Arc::clone(node),
        })),
        rpc_listen: None,
        worker_dir: root.join(WORKER_DIR_NAME),
        keyring: Arc::new(WorkerKeyring::new(root.join(KEYS_DIR_NAME), key)),
        tuning: vera::AcpTuning::default(),
    }))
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
