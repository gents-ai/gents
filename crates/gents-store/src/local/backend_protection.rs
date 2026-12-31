#[cfg(feature = "http-server")]
use crate::node_scope::ContextCalls as _;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use futures::FutureExt as _;
use hmac::{Hmac, KeyInit, Mac};
#[cfg(feature = "http-server")]
use nuclei::io::AsyncWriteExt;
use sha2::Sha256;

use super::{
    document_acp::{self, DocumentAcp, DocumentAcpError},
    home::StoreLock,
    postponed_device_group::{self, Owing, PostponedDeviceGroup},
    store_key::StoreKey,
};
use crate::config_client::transport_replica::TransportGate;
use crate::identity::NodeIdentity;

/// This build's lineage marker (Lean `BackendPreflight.markerPrefix`):
/// [`MARKER_PREFIX`] followed by [`VERSION`]. A new lineage bumps this name,
/// [`VERSION`] and [`DOMAIN`] together.
const MARKER: &str = ".gents-private-backend-v7";
pub(crate) use super::store_migration::MARKER_PREFIX;
const VERSION: u64 = super::store_migration::LINEAGE_VERSION;
pub const LINEAGE_VERSION: u64 = VERSION;
pub const PROVENANCE_MARKER: &str = MARKER;
const DOMAIN: &[u8] = b"gents private backend fresh store v7\0";
type MarkerMac = Hmac<Sha256>;

#[derive(Debug, thiserror::Error)]
pub enum BackendProtectionError {
    #[error("backend protection requires the matching held store lock")]
    LockMismatch,
    #[error("backend protection requires an empty fresh store")]
    NotFresh,
    #[error("fresh backend protection provenance is absent or invalid")]
    InvalidProvenance,
    /// An existing store carries no marker of this version's lineage: it was
    /// created by a release from before backend protection or under an
    /// earlier lineage version, which this release does not convert.
    #[error(
        "this home was created by an older Gents version, which this \
         release cannot open or convert. Back up or move the home aside, then run `gents` to set \
         up a fresh one. This release cannot carry the older home's documents into the fresh home."
    )]
    MissingProvenance,
    /// An existing store carries a later lineage's marker, or one whose
    /// version this release cannot read, and not this version's: a newer
    /// release made it and may still want it.
    #[error(
        "this home was created by a newer Gents version, which this release cannot open. \
         Nothing in it was changed. Open it with that newer version of Gents."
    )]
    NewerLineage,
    #[error("legacy backend policy binding is missing or incompatible")]
    InvalidBinding,
    /// Decided on a copy before the store itself was opened, so nothing in
    /// the home was written.
    #[error("the store was checked on a copy and not opened")]
    Incompatible(#[source] gents_protocol::operations::install_repair::IncompatibleStore),
    #[error("backend protection refers to a different native node")]
    WrongNode,
    #[error(
        "node access control is {status}; the runtime operates only with NAC enabled, so \
         re-enable NAC as the node owner or an admin before starting"
    )]
    NodeAcpNotEnabled { status: String },
    #[error(
        "the runtime's Node identity reads past document access control: it owns node access \
         control, is a node admin or holds bypass-dac, so it would read every actor's documents. \
         A home set up before its User owned node access control cannot be converted: back it up \
         or delete it, then run `gents` to set up a fresh one. Otherwise revoke the Node's admin \
         or bypass-dac as the home's User."
    )]
    NodeReadsPastDocumentAcp,
    #[error("node access control could not be read")]
    NodeAcpRead(#[source] db::Error),
    #[error("node access control must be owned by the home's User, not its Node")]
    NodeOwnedNodeAcp,
    #[error("the requested transport account differs from the shared home’s account")]
    WrongTransportAccount,
    #[error("the shared Vera operator must be the home’s account")]
    WrongVeraAccount,
    #[error(
        "a home on another node's Vera home is created with its owner's key, which defines \
         its built-in collections"
    )]
    OwnerKeyRequired,
    #[error("admitted device requires the signed registration returned by admit-device")]
    MissingPublisherNode,
    #[error("the store could not be checked on a copy; the original was not opened")]
    CopyCheck(#[source] Box<super::store_compat::StoreCompatibilityError>),
    #[error("backend protection storage operation failed")]
    Io(#[from] std::io::Error),
    #[error("backend protection native operation failed")]
    Node(#[from] defra_node::Error),
    /// This program does not register the custom field CRDT type `name`, and
    /// the store holds values of it. The store is whole: the program that
    /// registers the type reads it. Reported in the operator's terms instead
    /// of the node build's, which addresses a developer
    /// (`CustomCrdts.a_store_needing_an_unregistered_type_is_refused`,
    /// `CustomCrdts.this_refusal_never_offers_a_fresh_start`).
    #[error(
        "this home's store holds values of the custom CRDT type '{name}', which this program \
         does not register. Nothing in it was changed; open it with the program that registers \
         that type"
    )]
    UnregisteredStoredCrdt { name: String },
    #[error(transparent)]
    Home(#[from] super::home::HomeError),
    #[error("backend protection schema initialization failed")]
    Schema(#[source] anyhow::Error),
    #[error("backend protection durable sync failed: {0}")]
    Join(String),
    #[error("the started node could not take its composition root's attachments")]
    Composition(#[from] crate::node_extension::ExtensionError),
    #[error("this device has no certified group assignment from transport account {0}")]
    DeviceNotAdmitted(identity::Did),
    #[error("reading the account device group during preflight")]
    DeviceGroup(#[source] Box<crate::config_client::DeviceGroupReadError>),
    #[error(transparent)]
    DocumentAcp(#[from] DocumentAcpError),
    #[error("reconciling deferred tool permissions during startup failed")]
    ToolPermissionReconciliation(#[source] Box<crate::config_client::ConfigClientError>),
}

impl From<crate::config_client::DeviceGroupReadError> for BackendProtectionError {
    fn from(error: crate::config_client::DeviceGroupReadError) -> Self {
        Self::DeviceGroup(Box::new(error))
    }
}

impl BackendProtectionError {
    pub(crate) fn in_chain<'a>(error: &'a (dyn std::error::Error + 'static)) -> Option<&'a Self> {
        gents_protocol::error_chain::find_source::<Self>(error)
    }

    pub fn incompatible(
        &self,
    ) -> Option<&gents_protocol::operations::install_repair::IncompatibleStore> {
        match self {
            Self::Incompatible(store) => Some(store),
            _ => None,
        }
    }
}

type Result<T> = std::result::Result<T, BackendProtectionError>;

/// Lean `BackendPreflight.refusal` of `BackendPreflight.lineage`: what the
/// lineage markers among a store directory's `names` refuse it as, for a build
/// of lineage `current`, read before the store lock (`before_lock`) or not.
pub fn lineage_refusal(
    current: u64,
    names: &[String],
    before_lock: bool,
) -> Option<BackendProtectionError> {
    use super::store_migration::{classify_markers, Lineage};
    match classify_markers(current, names).0 {
        Lineage::Current => None,
        Lineage::Newer => Some(BackendProtectionError::NewerLineage),
        Lineage::Older => Some(BackendProtectionError::MissingProvenance),
        Lineage::Unmarked if before_lock => None,
        Lineage::Unmarked => Some(BackendProtectionError::MissingProvenance),
    }
}

/// Refuses the store at `data` by its lineage markers and typed store manifest,
/// reading only directory names and `.gents-store-manifest.json` without
/// writing a byte.
pub(crate) fn refuse_lineage(data: &Path, before_lock: bool) -> Result<()> {
    use super::store_migration::{inspect_store_refusal, StoreMigrationError};
    use gents_protocol::operations::install_repair::{IncompatibleStore, IncompatibleStoreKind};

    let refusal = match inspect_store_refusal(data, before_lock) {
        Ok(disposition) => disposition,
        Err(StoreMigrationError::Io(source))
        | Err(StoreMigrationError::ReadManifest { source, .. }) => {
            return Err(BackendProtectionError::Io(source))
        }
        Err(_) => {
            return Err(BackendProtectionError::Incompatible(IncompatibleStore {
                kind: IncompatibleStoreKind::UnsupportedOrCorrupt,
                data_path: data.to_path_buf(),
            }))
        }
    };
    match refusal {
        None => Ok(()),
        Some(IncompatibleStoreKind::UnknownLineage) => {
            Err(BackendProtectionError::MissingProvenance)
        }
        Some(IncompatibleStoreKind::ForeignVersion) => Err(BackendProtectionError::NewerLineage),
        Some(kind) => Err(BackendProtectionError::Incompatible(IncompatibleStore {
            kind,
            data_path: data.to_path_buf(),
        })),
    }
}

/// Refuses a store that carries another lineage's marker and not this
/// version's. It runs before the store lock is taken, because taking the lock
/// rewrites the lock file and a refused home is left byte-identical.
pub fn refuse_other_lineage(data: &Path) -> Result<()> {
    refuse_lineage(data, true)
}

fn node_did(node: &Arc<dyn NodeIdentity>) -> Result<String> {
    let did = node.did();
    if did.is_empty() {
        return Err(BackendProtectionError::InvalidProvenance);
    }
    Ok(did.to_owned())
}

/// The account's `registration` of this device's Node names the Node the
/// home's transport records are published under.
fn ensure_registered(
    node: &defra_node::Node,
    registration: serde_json::Value,
    account: &identity::Did,
    scope: &crate::schema::catalog::SharedTransportHome,
) -> Result<()> {
    let device = identity::Did::new(
        node.node_identity_did()
            .ok_or(BackendProtectionError::WrongNode)?,
    )
    .map_err(|_| BackendProtectionError::WrongNode)?;
    let registered = crate::config_client::verified_publisher_node(registration, &device, account)
        .map_err(|error| BackendProtectionError::Schema(error.into()))?;
    if registered != scope.device_node {
        return Err(BackendProtectionError::InvalidProvenance);
    }
    Ok(())
}

/// Builds the node over the store at `data`, whose lock the caller holds,
/// once the engine of any node it built there before has released the
/// directory (`home::wait_for_engine_release`).
pub async fn build_configured(
    builder: defra_node::NodeBuilder,
    data: &Path,
    document_acp: DocumentAcp,
) -> Result<Arc<defra_node::Node>> {
    build_configured_with_hooks(builder, data, document_acp, None).await
}

/// [`build_configured`] with optional shared-home lifecycle hooks.
pub async fn build_configured_with_hooks(
    builder: defra_node::NodeBuilder,
    data: &Path,
    document_acp: DocumentAcp,
    shared_home: Option<&dyn document_acp::SharedHomeLifecycle>,
) -> Result<Arc<defra_node::Node>> {
    build_configured_within(
        builder,
        data,
        document_acp,
        shared_home,
        super::home::STORE_RELEASE_WAIT,
    )
    .await
}

async fn build_configured_within(
    builder: defra_node::NodeBuilder,
    data: &Path,
    document_acp: DocumentAcp,
    shared_home: Option<&dyn document_acp::SharedHomeLifecycle>,
    release_wait: std::time::Duration,
) -> Result<Arc<defra_node::Node>> {
    let record = document_acp::recorded_deployment(data)?;
    let ids =
        document_acp::policy_ids_for_connection(record.as_ref().map(|record| &record.connection));
    super::home::wait_for_engine_release_within(data, release_wait).await?;
    let node = Arc::new(start(builder).await?);
    let configure = || -> Result<()> {
        document_acp::check_started(&node, data, document_acp)?;
        crate::subscription_source::attach_local_auth_rev(&node);
        let mut extensions =
            crate::node_extension::Extensions::of(Arc::new(document_acp::BoundPolicyIds(ids)));
        if let Some(record) = record {
            use document_acp::{SharedDevice, VeraConnection};
            match (record.connection, record.transport, record.membership) {
                (VeraConnection::Solo { .. }, None, None) => {}
                (VeraConnection::Client { .. }, None, None) => {
                    extensions.attach(Arc::new(crate::schema::catalog::OwnerDefines))?;
                }
                (
                    VeraConnection::Shared {
                        account,
                        device: SharedDevice::ExternalHost { .. },
                    },
                    Some(scope),
                    None,
                ) if scope.account == account && scope.host_node == scope.device_node => {
                    extensions.attach(Arc::new(scope))?;
                }
                (
                    VeraConnection::Shared {
                        account,
                        device: SharedDevice::Active | SharedDevice::Backup { .. },
                    },
                    Some(scope),
                    Some(membership),
                ) if scope.account == account => {
                    ensure_registered(&node, membership.registration, &account, &scope)?;
                    extensions.attach(Arc::new(scope))?;
                }
                (
                    VeraConnection::Shared {
                        account,
                        device:
                            SharedDevice::ExternalFollower {
                                anchor,
                                device_registration: Some(registration),
                                ..
                            },
                    },
                    Some(scope),
                    None,
                ) if scope.account == account
                    && scope.account == anchor.account
                    && scope.host_node == anchor.host_node
                    && scope.group == anchor.group =>
                {
                    ensure_registered(&node, registration, &account, &scope)?;
                    extensions.attach(Arc::new(scope))?;
                }
                _ => return Err(BackendProtectionError::InvalidProvenance),
            }
        }
        crate::node_extension::attach_all(&node, &extensions)?;
        Ok(())
    };
    if let Err(error) = configure() {
        let _ = close_temporary_node(node, data, release_wait).await;
        return Err(error);
    }
    if let Some(hooks) = shared_home {
        if let Err(error) = hooks.on_node_started(data, &node).await {
            let _ = close_temporary_node(node, data, release_wait).await;
            return Err(error.into());
        }
    }
    Ok(node)
}

/// Whether an open of the home at `data` whose start asked for `asked` and
/// failed with `error` starts its node once more on a port the system picks:
/// the start was refused the kept port and `hooks` decide so
/// (`HomeReach.restartsFresh`).
pub async fn restarts_fresh(
    error: &BackendProtectionError,
    hooks: Option<&dyn document_acp::SharedHomeLifecycle>,
    data: &Path,
    own_node: &str,
    asked: document_acp::ListenAsk,
) -> Result<bool> {
    let Some(hooks) = hooks.filter(|_| refused_kept_port(error, asked)) else {
        return Ok(false);
    };
    let data = data.to_path_buf();
    let recorded = nuclei::task::spawn_blocking(move || document_acp::recorded_deployment(&data))
        .join()
        .await
        .map_err(|error| BackendProtectionError::Join(error.to_string()))??;
    Ok(recorded.is_some_and(|deployment| hooks.restarts_fresh(&deployment, own_node)))
}

fn refused_kept_port(error: &BackendProtectionError, asked: document_acp::ListenAsk) -> bool {
    asked == document_acp::ListenAsk::Kept
        && matches!(
            error,
            BackendProtectionError::DocumentAcp(document_acp::DocumentAcpError::ListenerTaken)
        )
}

async fn close_temporary_node(
    node: Arc<defra_node::Node>,
    data: &Path,
    release_wait: std::time::Duration,
) -> Result<()> {
    let shutdown = node.shutdown().await;
    drop(node);
    if let Err(error) = super::home::wait_for_engine_release_within(data, release_wait).await {
        tracing::warn!(%error, data_dir = %data.display(), "waiting for the storage engine to release the data directory failed");
    }
    shutdown?;
    Ok(())
}

pub(crate) fn temporary_node_workers(name: &str) -> workers::Config {
    workers::Config {
        thread_name: name.to_owned(),
        ..workers::Config::unplaced(1)
    }
}

pub(crate) fn configure_temporary_node(
    builder: defra_node::NodeBuilder,
    name: &str,
) -> defra_node::NodeBuilder {
    builder
        .with_workers(temporary_node_workers(name))
        .with_compiled_queries(false)
}

pub(crate) fn migration_worker_count() -> usize {
    std::thread::available_parallelism().map_or(4, |n| n.get().max(2))
}

pub(crate) fn migration_node_workers(name: &str) -> workers::Config {
    workers::Config {
        thread_name: name.to_owned(),
        ..workers::Config::unplaced(migration_worker_count())
    }
}

pub(crate) fn migration_regolith_options() -> storage::RegolithStoreOptions {
    let mut options =
        super::storage_backend::regolith_options(super::storage_backend::StoreMemory::SERVER);
    let compactions = (migration_worker_count() / 2).clamp(4, 16);
    options.engine = options
        .engine
        .max_write_buffer_number(6)
        .max_background_compactions(compactions);
    options
}

pub(crate) fn configure_migration_node(
    builder: defra_node::NodeBuilder,
    name: &str,
) -> defra_node::NodeBuilder {
    builder
        .with_workers(migration_node_workers(name))
        .with_compiled_queries(false)
        .with_query_timeout(std::time::Duration::ZERO)
}

/// A temporary node makes its own pool the process default and stops it
/// through that default. Keep an earlier default registered across the node,
/// then stop it without using the default path that started this behavior.
pub(crate) fn with_default_pool_held<'a, T, E>(
    operation: futures::future::BoxFuture<'a, std::result::Result<T, E>>,
    pool_error: impl Fn(defra_node::Error) -> E + Send + 'a,
    join_error: impl Fn(nuclei::task::JoinError) -> E + Send + 'a,
) -> futures::future::BoxFuture<'a, std::result::Result<T, E>>
where
    T: Send + 'a,
    E: Send + 'a,
{
    async move {
        let default_pool = storage::start_pool(temporary_node_workers("defra-temp-default"), None)
            .map_err(|error| pool_error(defra_node::Error::WorkerPoolStart(error)))?;
        let outcome = operation.await;
        let stopped = nuclei::task::spawn_blocking(move || {
            default_pool
                .shutdown_blocking()
                .map_err(defra_node::Error::WorkerPoolCall)
        })
        .join()
        .await
        .map_err(join_error)?;
        match stopped {
            Ok(()) => outcome,
            Err(_) if outcome.is_err() => outcome,
            Err(error) => Err(pool_error(error)),
        }
    }
    .boxed()
}

/// The name the store's error reports for "this store holds values of a custom
/// field CRDT type this build does not register".
///
/// This is the node build's own sentence, which tells a developer to call
/// `NodeBuilder::with_crdt`; the operator needs the store-whole, open-it-with-
/// that-program text this module's `UnregisteredStoredCrdt` carries. The
/// variant that says it is private to defradb.rs, so the fact is read from the
/// text of the error that refused the build, and only when it carries the
/// marker; the name is the backticked word that sentence puts first.
///
/// External premise: defradb.rs's `db::Error::UnregisteredStoredCrdt` display
/// keeps the phrase "register it with `NodeBuilder::with_crdt`" and names the
/// type in backticks; `a_store_holding_a_custom_value_opens_only_with_its_type`
/// fails if a build's own refusal stops matching.
pub fn unregistered_stored_crdt(error: &(dyn std::error::Error + 'static)) -> Option<String> {
    if let Some(name) = super::store_compat::StoreCompatibilityError::unregistered_crdt(error) {
        return Some(name);
    }
    gents_protocol::error_chain::find_map_source(error, |cause| {
        if let Some(BackendProtectionError::UnregisteredStoredCrdt { name }) =
            gents_protocol::error_chain::as_owner::<BackendProtectionError>(cause)
        {
            return Some(name.clone());
        }
        let text = cause.to_string();
        (text.contains(UNREGISTERED_STORED_CRDT_MARKER) && text.contains("`"))
            .then(|| text.split('`').nth(1).map(str::to_owned))
            .flatten()
    })
}

const UNREGISTERED_STORED_CRDT_MARKER: &str =
    "which this node does not register: register it with `NodeBuilder::with_crdt`";

async fn start(builder: defra_node::NodeBuilder) -> Result<defra_node::Node> {
    builder
        .build()
        .await
        .map_err(|error| match unregistered_stored_crdt(&error) {
            // The node build's own text tells a developer to call
            // `NodeBuilder::with_crdt`; the operator needs to know the store is
            // whole and which program opens it.
            Some(name) => BackendProtectionError::UnregisteredStoredCrdt { name },
            None => match document_acp::refused(&error) {
                Some(refused) => refused.into(),
                None => error.into(),
            },
        })
}

pub(crate) fn checked_copy(
    data: &Path,
    verdict: std::result::Result<
        Option<gents_protocol::operations::install_repair::IncompatibleStoreKind>,
        super::store_compat::StoreCompatibilityError,
    >,
) -> Result<()> {
    match verdict {
        Ok(None) => Ok(()),
        Ok(Some(kind)) => Err(BackendProtectionError::Incompatible(
            gents_protocol::operations::install_repair::IncompatibleStore {
                kind,
                data_path: data.to_path_buf(),
            },
        )),
        Err(error) => Err(BackendProtectionError::CopyCheck(Box::new(error))),
    }
}

async fn check_lock(data: &Path, lock: &StoreLock) -> Result<PathBuf> {
    let path = nuclei::fs::canonicalize(data).await?;
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(BackendProtectionError::LockMismatch);
    };
    let expected = parent.join(format!("{}.lock", name.to_string_lossy()));
    if lock.path() != expected {
        return Err(BackendProtectionError::LockMismatch);
    }
    Ok(path)
}

/// Inputs for initializing a fresh store as a paired backup of a shared home.
#[cfg(feature = "vera")]
pub struct PairedDeployment {
    pub account: identity::Did,
    pub deployment: document_acp::Deployment,
    pub device: vera_embedded::DeviceKey,
}

/// A fresh origin is observed while the caller holds the store's actual lock.
/// The caller retains that lock through initialization and subsequent use.
pub struct FreshBackendStore<'a> {
    data: PathBuf,
    _lock: &'a StoreLock,
    durability: storage::backends::DurabilityMode,
    shared_sealed_bulletin: bool,
    release_wait: std::time::Duration,
    edge: Option<edge::Edge>,
}

impl<'a> FreshBackendStore<'a> {
    pub async fn observe(data: &Path, lock: &'a StoreLock) -> Result<Self> {
        let data = check_lock(data, lock).await?;
        if nuclei::fs::read_dir(&data)
            .await?
            .next_entry()
            .await?
            .is_some()
        {
            return Err(BackendProtectionError::NotFresh);
        }
        Ok(Self {
            data,
            _lock: lock,
            durability: storage::backends::DurabilityMode::Immediate,
            shared_sealed_bulletin: false,
            release_wait: super::home::STORE_RELEASE_WAIT,
            edge: None,
        })
    }

    /// Run the initializing node's network work on the caller's network
    /// runtime; without one the node starts its own when it has any.
    #[must_use]
    pub fn with_edge(mut self, edge: edge::Edge) -> Self {
        self.edge = Some(edge);
        self
    }

    #[must_use]
    pub fn with_durability(mut self, durability: storage::backends::DurabilityMode) -> Self {
        self.durability = durability;
        self
    }

    /// Enable encrypted bulletin in a newly created shared Vera home's genesis.
    #[must_use]
    pub fn with_shared_sealed_bulletin(mut self, enabled: bool) -> Self {
        self.shared_sealed_bulletin = enabled;
        self
    }

    #[must_use]
    pub fn with_release_wait(mut self, wait: std::time::Duration) -> Self {
        self.release_wait = wait;
        self
    }

    /// The temporary native Node has no HTTP or P2P transport. An interrupted
    /// initialization or partial marker is never promoted on a later open.
    #[cfg(feature = "http-server")]
    pub async fn initialize(
        self,
        key: &StoreKey,
        node: &Arc<dyn NodeIdentity>,
        nac_owner: &identity::Did,
        document_acp: DocumentAcp,
    ) -> Result<()> {
        self.initialize_with_connection(
            key,
            node,
            nac_owner,
            document_acp,
            &document_acp::VeraConnection::default(),
            None,
        )
        .await
    }

    #[cfg(feature = "http-server")]
    pub async fn initialize_with_connection(
        self,
        key: &StoreKey,
        node: &Arc<dyn NodeIdentity>,
        nac_owner: &identity::Did,
        document_acp: DocumentAcp,
        connection: &document_acp::VeraConnection,
        account_key: Option<crate::config_client::ClientSigningCapability>,
    ) -> Result<()> {
        let did = node_did(node)?;
        if nac_owner.as_str() == did {
            return Err(BackendProtectionError::NodeOwnedNodeAcp);
        }
        if connection.is_creator() && connection.shared_account() != Some(nac_owner) {
            return Err(BackendProtectionError::WrongVeraAccount);
        }
        if document_acp::defined_by_owner(document_acp, connection)
            && account_key.as_ref().map(|key| key.did()) != Some(nac_owner.as_str())
        {
            return Err(BackendProtectionError::OwnerKeyRequired);
        }
        with_default_pool_held(
            self.initialize_with_connection_held(
                key,
                node,
                nac_owner,
                document_acp,
                connection,
                account_key,
            )
            .boxed(),
            BackendProtectionError::Node,
            |error| BackendProtectionError::Join(error.to_string()),
        )
        .await
    }

    #[cfg(feature = "http-server")]
    async fn initialize_with_connection_held(
        self,
        key: &StoreKey,
        node: &Arc<dyn NodeIdentity>,
        nac_owner: &identity::Did,
        document_acp: DocumentAcp,
        connection: &document_acp::VeraConnection,
        account_key: Option<crate::config_client::ClientSigningCapability>,
    ) -> Result<()> {
        let did = node_did(node)?;
        let builder = configure_temporary_node(
            super::store_key::persistent_builder(
                &self.data,
                key,
                crate::local::storage_backend::StoreMemory::SERVER,
            )
            .map_err(|error| BackendProtectionError::Schema(error.into()))?,
            "defra-temp-init",
        )
        .with_storage_durability(self.durability)
        .with_node_identity_did(did.clone())
        .with_node_acp_owner(nac_owner.as_str());
        let builder = match &self.edge {
            Some(edge) => builder.with_edge(edge.clone()),
            None => builder,
        };
        let (builder, new_device) = document_acp::configure_fresh_with_bulletin(
            builder,
            &self.data,
            key,
            document_acp,
            node,
            connection,
            self.shared_sealed_bulletin,
        )
        .await?;
        let defining_owner = document_acp::defined_by_owner(document_acp, connection)
            .then(|| account_key.clone())
            .flatten();
        let (builder, host_setup) = if let document_acp::VeraConnection::Shared {
            account,
            device:
                document_acp::SharedDevice::Active | document_acp::SharedDevice::ExternalHost { .. },
        } = connection
        {
            let signer = account_key
                .filter(|key| key.did() == account.as_str())
                .ok_or(BackendProtectionError::WrongVeraAccount)?;
            let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
            let url = format!("http://{}/api/v0/graphql", listener.local_addr()?);
            let route = crate::config_client::OwnerStagedRoute::new();
            let fence_route = route.clone();
            let http = defra_node::HttpConfig::with_listener(listener)?
                .with_authenticated_routes(route.router())
                .with_router_transform(Arc::new(move |router| {
                    fence_route.wrap_relationship_fence(router)
                }));
            (
                builder.with_http(http),
                Some((url, signer, route, node.clone())),
            )
        } else {
            (builder, None)
        };
        let node = Arc::new(start(builder).await?);
        let result: Result<_> = async {
            let ids = document_acp::policy_ids_for_connection(
                (document_acp == DocumentAcp::Vera).then_some(connection),
            );
            let mut extensions =
                crate::node_extension::Extensions::of(Arc::new(document_acp::BoundPolicyIds(ids)));
            let owner_delegation = match &defining_owner {
                Some(owner) => {
                    extensions.attach(Arc::new(crate::schema::catalog::OwnerDefines))?;
                    let audience = document_acp::node_delegation_audience(&node)
                        .ok_or(DocumentAcpError::Unavailable)?;
                    Some(
                        crate::config_client::mint_beside_node(owner, &audience)
                            .map_err(|error| BackendProtectionError::Schema(error.into()))?,
                    )
                }
                None => None,
            };
            crate::node_extension::attach_all(&node, &extensions)?;
            crate::subscription_source::attach_local_auth_rev(&node);
            let mut deployment =
                document_acp::created(&node, document_acp, connection, &self.data, key, new_device)
                    .await?;
            grant_node_runtime(&node, nac_owner, &did).await?;
            if let document_acp::VeraConnection::Shared {
                device: document_acp::SharedDevice::ExternalFollower { anchor, .. },
                ..
            } = connection
            {
                postponed_device_group::admit(&node, &did, &anchor.account, false).await?;
            }
            if matches!(connection, document_acp::VeraConnection::Shared { .. }) {
                crate::schema::catalog::ensure_admission_schema(&node)
                    .await
                    .map_err(|error| BackendProtectionError::Schema(error.into()))?;
                let scope = match (connection, host_setup) {
                    (
                        document_acp::VeraConnection::Shared { account, device },
                        Some((url, signer, route, runtime)),
                    ) => {
                        route.serve(&node, runtime);
                        let account_signer = signer.clone();
                        let scope =
                            Box::pin(crate::schema::catalog::SharedTransportHome::create_host(
                                &node, url, signer, account,
                            ))
                            .await
                            .map_err(|error| BackendProtectionError::Schema(error.into()))?;
                        #[cfg(feature = "vera")]
                        if matches!(device, document_acp::SharedDevice::Active) {
                            let registration = crate::config_client::registration_evidence(
                                account_signer,
                                &identity::Did::new(&did)
                                    .map_err(|_| BackendProtectionError::WrongNode)?,
                                &scope.device_node,
                            )
                            .await
                            .map_err(|error| BackendProtectionError::Schema(error.into()))?;
                            deployment
                                .as_mut()
                                .ok_or(BackendProtectionError::InvalidProvenance)?
                                .membership =
                                Some(document_acp::membership_of(&node, registration)?);
                        }
                        #[cfg(not(feature = "vera"))]
                        let _ = (account_signer, device);
                        scope
                    }
                    (
                        document_acp::VeraConnection::Shared {
                            device:
                                document_acp::SharedDevice::ExternalFollower {
                                    anchor,
                                    device_registration,
                                    ..
                                },
                            ..
                        },
                        None,
                    ) => crate::schema::catalog::SharedTransportHome {
                        account: anchor.account.clone(),
                        group: anchor.group.clone(),
                        host_node: anchor.host_node.clone(),
                        device_node: crate::config_client::verified_publisher_node(
                            device_registration
                                .clone()
                                .ok_or(BackendProtectionError::MissingPublisherNode)?,
                            &identity::Did::new(&did)
                                .map_err(|_| BackendProtectionError::WrongNode)?,
                            &anchor.account,
                        )
                        .map_err(|error| BackendProtectionError::Schema(error.into()))?,
                    },
                    _ => return Err(BackendProtectionError::InvalidProvenance),
                };
                deployment
                    .as_mut()
                    .ok_or(BackendProtectionError::InvalidProvenance)?
                    .keep_transport(&did, scope.clone());
                crate::node_extension::attach_all(
                    &node,
                    &crate::node_extension::Extensions::of(Arc::new(scope)),
                )?;
            }
            crate::schema::ensure_runtime_schemas_with_owner_delegation(
                &node,
                owner_delegation.as_deref(),
            )
            .await
            .map_err(BackendProtectionError::Schema)?;
            validate_binding(&node).await?;
            Ok((deployment, ids))
        }
        .await;
        let closed = close_temporary_node(node, &self.data, self.release_wait).await;
        let (deployment, ids) = result?;
        closed?;
        self.finish(key, deployment, ids, document_acp).await
    }

    /// The home's data directory.
    pub fn data_path(&self) -> &Path {
        &self.data
    }

    /// Initialize a fresh home as a paired device of a shared home, delegating
    /// pairing-specific key persistence and listener recording to `keep`.
    #[cfg(feature = "vera")]
    pub async fn initialize_paired_with<F>(
        self,
        key: &StoreKey,
        node: &Arc<dyn NodeIdentity>,
        paired: PairedDeployment,
        hooks: &dyn document_acp::SharedHomeLifecycle,
        keep: F,
    ) -> Result<()>
    where
        F: FnOnce(
            document_acp::Deployment,
            &defra_node::Node,
        ) -> futures::future::BoxFuture<
            '_,
            std::result::Result<document_acp::Deployment, DocumentAcpError>,
        >,
    {
        let did = node_did(node)?;
        if paired.account.as_str() == did {
            return Err(BackendProtectionError::NodeOwnedNodeAcp);
        }
        let scope = paired
            .deployment
            .transport
            .clone()
            .ok_or(BackendProtectionError::InvalidProvenance)?;
        let ids = document_acp::policy_ids_for_connection(Some(&paired.deployment.connection));
        let mut listen = document_acp::ListenAsk::Kept;
        let started = loop {
            let builder = configure_temporary_node(
                super::store_key::persistent_builder(
                    &self.data,
                    key,
                    crate::local::storage_backend::StoreMemory::SERVER,
                )
                .map_err(|error| BackendProtectionError::Schema(error.into()))?,
                "defra-temp-paired",
            )
            .with_storage_durability(self.durability)
            .with_node_identity_did(did.clone())
            .with_node_acp_owner(paired.account.as_str());
            let builder = document_acp::configure_paired(
                builder, &self.data, key, node, &paired, hooks, listen,
            )
            .await?;
            match start(builder).await {
                Ok(started) => break Arc::new(started),
                Err(error)
                    if refused_kept_port(&error, listen)
                        && hooks.restarts_fresh(&paired.deployment, &did) =>
                {
                    super::home::wait_for_engine_release_within(&self.data, self.release_wait)
                        .await?;
                    listen = document_acp::ListenAsk::Fresh;
                }
                Err(error) => return Err(error),
            }
        };
        let PairedDeployment {
            account,
            deployment,
            ..
        } = paired;
        let result: Result<_> = async {
            let deployment = keep(deployment, &started).await?;
            let mut extensions =
                crate::node_extension::Extensions::of(Arc::new(document_acp::BoundPolicyIds(ids)));
            extensions.attach(Arc::new(scope))?;
            crate::node_extension::attach_all(&started, &extensions)?;
            crate::subscription_source::attach_local_auth_rev(&started);
            grant_node_runtime(&started, &account, &did).await?;
            crate::schema::catalog::ensure_admission_schema(&started)
                .await
                .map_err(|error| BackendProtectionError::Schema(error.into()))?;
            crate::schema::ensure_runtime_schemas(&started)
                .await
                .map_err(BackendProtectionError::Schema)?;
            validate_binding(&started).await?;
            Ok(deployment)
        }
        .await;
        let closed = close_temporary_node(started, &self.data, self.release_wait).await;
        let deployment = result?;
        closed?;
        self.finish(key, Some(deployment), ids, DocumentAcp::Vera)
            .await
    }

    /// Record a new home once its node has closed: its deployment, its
    /// compatibility stamp, its manifest and, last, its lineage marker.
    #[cfg(feature = "http-server")]
    async fn finish(
        self,
        key: &StoreKey,
        deployment: Option<document_acp::Deployment>,
        ids: &'static gents_protocol::schemas::HomePolicyIds,
        document_acp: DocumentAcp,
    ) -> Result<()> {
        if let Some(deployment) = deployment {
            let data = self.data.clone();
            nuclei::task::spawn_blocking(move || document_acp::record(&data, &deployment))
                .join()
                .await
                .map_err(|error| BackendProtectionError::Join(error.to_string()))??;
        }
        super::store_compat::record_compatible(&self.data, ids)?;
        let manifest = super::store_migration::StoreManifest::for_fresh_store(
            VERSION,
            document_acp,
            ids,
            super::store_compat::fingerprint(ids),
        );
        super::store_migration::write_manifest_async(&self.data, &manifest, self.durability)
            .await
            .map_err(|error| BackendProtectionError::Schema(error.into()))?;
        write_provenance_marker_for_lineage(&self.data, key, VERSION, self.durability).await
    }
}

#[cfg(feature = "http-server")]
pub(crate) async fn write_provenance_marker_for_lineage(
    data: &Path,
    key: &StoreKey,
    lineage: u64,
    durability: storage::backends::DurabilityMode,
) -> Result<()> {
    let marker_name = format!("{MARKER_PREFIX}{lineage}");
    let domain_owned = format!("gents private backend fresh store v{lineage}\0");
    let domain = if lineage == VERSION {
        DOMAIN
    } else {
        domain_owned.as_bytes()
    };
    let nonce = *uuid::Uuid::new_v4().as_bytes();
    let mut mac =
        key.with_secret(|secret| MarkerMac::new_from_slice(secret).expect("HMAC accepts any key"));
    mac.update(domain);
    mac.update(&nonce);
    let mut bytes = Vec::from(domain);
    bytes.extend_from_slice(&nonce);
    bytes.extend_from_slice(&mac.finalize().into_bytes());
    let mut file = nuclei::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(data.join(marker_name))
        .await?;
    file.write_all(&bytes).await?;
    file.flush().await?;
    if durability == storage::backends::DurabilityMode::Immediate {
        file.sync_all().await?;
        // A directory handle is unix-only: Windows refuses `File::open` on a
        // directory (os error 5), and NTFS journals the new entry itself.
        #[cfg(unix)]
        {
            let data = data.to_path_buf();
            nuclei::task::spawn_blocking(move || std::fs::File::open(data)?.sync_all())
                .join()
                .await
                .map_err(|error| BackendProtectionError::Join(error.to_string()))??;
        }
    }
    Ok(())
}

pub(crate) async fn verify_provenance_marker_for_lineage(
    data: &Path,
    key: &StoreKey,
    lineage: u64,
) -> Result<()> {
    let marker_name = format!("{MARKER_PREFIX}{lineage}");
    let domain_owned = format!("gents private backend fresh store v{lineage}\0");
    let domain = if lineage == VERSION {
        DOMAIN
    } else {
        domain_owned.as_bytes()
    };
    let bytes = nuclei::fs::read(data.join(marker_name))
        .await
        .map_err(|_| BackendProtectionError::InvalidProvenance)?;
    if bytes.len() != domain.len() + 16 + 32 || !bytes.starts_with(domain) {
        return Err(BackendProtectionError::InvalidProvenance);
    }
    let mut mac =
        key.with_secret(|secret| MarkerMac::new_from_slice(secret).expect("HMAC accepts any key"));
    mac.update(&bytes[..domain.len() + 16]);
    mac.verify_slice(&bytes[domain.len() + 16..])
        .map_err(|_| BackendProtectionError::InvalidProvenance)?;
    Ok(())
}

/// Trusted local storage must retain this marker with the same encrypted data
/// directory. Replacing individual store files is outside that premise.
pub struct ProtectedBackendStore<'a> {
    data: PathBuf,
    _lock: &'a StoreLock,
    durability: storage::backends::DurabilityMode,
    release_wait: std::time::Duration,
    owing: Owing,
    shared_home: Option<Arc<dyn document_acp::SharedHomeLifecycle>>,
    copy_checked: bool,
}

impl<'a> ProtectedBackendStore<'a> {
    pub fn data_path(&self) -> &Path {
        &self.data
    }
    pub async fn open(data: &Path, key: &StoreKey, lock: &'a StoreLock) -> Result<Self> {
        let data = check_lock(data, lock).await?;
        let listed = data.clone();
        nuclei::task::spawn_blocking(move || refuse_lineage(&listed, false))
            .join()
            .await
            .map_err(|error| BackendProtectionError::Join(error.to_string()))??;
        verify_provenance_marker_for_lineage(&data, key, VERSION).await?;
        Ok(Self {
            data,
            _lock: lock,
            durability: storage::backends::DurabilityMode::Immediate,
            release_wait: super::home::STORE_RELEASE_WAIT,
            owing: Owing::default(),
            shared_home: None,
            copy_checked: false,
        })
    }

    #[must_use]
    pub fn with_durability(mut self, durability: storage::backends::DurabilityMode) -> Self {
        self.durability = durability;
        self
    }

    #[must_use]
    pub fn with_release_wait(mut self, wait: std::time::Duration) -> Self {
        self.release_wait = wait;
        self
    }

    /// Attach shared-home lifecycle hooks for opening a shared embedded-Vera
    /// home.
    #[must_use]
    pub fn with_shared_home(
        mut self,
        lifecycle: Arc<dyn document_acp::SharedHomeLifecycle>,
    ) -> Self {
        self.shared_home = Some(lifecycle);
        self
    }

    /// State whether the node is a backup that owes requests instead of
    /// asking the node.
    #[cfg(any(test, feature = "test-fixtures"))]
    #[must_use]
    pub fn owing_requests(mut self, owing: Arc<std::sync::atomic::AtomicBool>) -> Self {
        self.owing = Owing::stated(owing);
        self
    }

    /// Read-only store compatibility check on a temporary copy outside the
    /// home, writing nothing to `self.data`. Callers that update persistent
    /// deployment metadata (such as shared-home reachability) run this first
    /// so any incompatible home is refused cleanly and left byte-untouched.
    pub async fn check_compatibility(
        mut self,
        key: &StoreKey,
        account: Option<&identity::Did>,
    ) -> Result<Self> {
        let connection = document_acp::recorded_connection(&self.data)?;
        let shared_account = connection
            .as_ref()
            .and_then(document_acp::VeraConnection::shared_account);
        if matches!((account, shared_account), (Some(requested), Some(bound)) if requested != bound)
        {
            return Err(BackendProtectionError::WrongTransportAccount);
        }
        let ids = document_acp::policy_ids_for_connection(connection.as_ref());
        if !self.copy_checked && !super::store_compat::stamped(&self.data, ids) {
            checked_copy(
                &self.data,
                super::store_compat::check_copy(&self.data, key, ids).await,
            )?;
            self.copy_checked = true;
        }
        Ok(self)
    }

    /// Check the current binding before opening any network listener.
    pub async fn preflight(
        self,
        key: &StoreKey,
        node: &Arc<dyn NodeIdentity>,
        document_acp: DocumentAcp,
    ) -> Result<PreflightProtectedBackendStore<'a>> {
        self.preflight_with_account(key, node, document_acp, None)
            .await
    }

    /// Use the expected account's certified group when configuring a Vera
    /// receiver. Complete the lookup before opening any network listener,
    /// unless the node is a backup that owes requests: its lookup is
    /// postponed, and the node starts with everything the group gates closed.
    pub async fn preflight_with_account(
        self,
        key: &StoreKey,
        node: &Arc<dyn NodeIdentity>,
        document_acp: DocumentAcp,
        account: Option<&identity::Did>,
    ) -> Result<PreflightProtectedBackendStore<'a>> {
        let did = node_did(node)?;
        let connection = document_acp::recorded_connection(&self.data)?;
        let shared_account = connection
            .as_ref()
            .and_then(document_acp::VeraConnection::shared_account);
        if matches!((account, shared_account), (Some(requested), Some(bound)) if requested != bound)
        {
            return Err(BackendProtectionError::WrongTransportAccount);
        }
        let account = shared_account.or(account);
        let ids = document_acp::policy_ids_for_connection(connection.as_ref());
        let stamped = super::store_compat::stamped(&self.data, ids);
        if !stamped && !self.copy_checked {
            checked_copy(
                &self.data,
                super::store_compat::check_copy(&self.data, key, ids).await,
            )?;
        }
        let identity = node;
        let operation = async {
            let node = self
                .start_preflight(key, identity, &did, document_acp)
                .await?;
            let checked = async {
                validate_binding(&node).await?;
                match account {
                    None => Ok(None),
                    Some(_) if self.owing.owes(&node).await => Ok(Some(TransportGate::default())),
                    Some(account) => {
                        let shared = shared_account.is_some();
                        match postponed_device_group::admit(&node, &did, account, shared).await {
                            Ok(group) => Ok(Some(TransportGate::open(group))),
                            // Demoted while the lookup ran.
                            Err(_) if self.owing.owes(&node).await => {
                                Ok(Some(TransportGate::default()))
                            }
                            Err(error) => Err(error),
                        }
                    }
                }
            }
            .await;
            let closed = close_temporary_node(node, &self.data, self.release_wait).await;
            let transport = checked.map_err(|error| match error {
                BackendProtectionError::InvalidBinding => BackendProtectionError::Incompatible(
                    gents_protocol::operations::install_repair::IncompatibleStore {
                        kind: gents_protocol::operations::install_repair::IncompatibleStoreKind::OtherVersionSchema,
                        data_path: self.data.clone(),
                    },
                ),
                error => error,
            })?;
            closed?;
            if document_acp == DocumentAcp::Vera {
                if let Some(hooks) = self.shared_home.as_deref() {
                    hooks
                        .settle_learned_holder(&self.data, key, identity)
                        .await?;
                }
            }
            if !stamped {
                super::store_compat::record_compatible(&self.data, ids)?;
            }
            let finish_data = self.data.clone();
            let finished = nuclei::task::spawn_blocking(
                move || -> std::result::Result<bool, super::store_migration::StoreMigrationError> {
                    let Some(journal) = super::store_migration::load_journal(&finish_data)? else {
                        return Ok(false);
                    };
                    let manifest_matches = super::store_migration::read_manifest(&finish_data)?
                        .is_some_and(|manifest| {
                            super::store_migration::manifest_matches_promoted_journal(
                                manifest.lineage,
                                manifest.migrated_from,
                                journal.from_lineage,
                                journal.to_lineage,
                            )
                        });
                    if !super::store_migration::may_finish(journal.phase, manifest_matches) {
                        if !manifest_matches {
                            tracing::warn!(
                                data_dir = %finish_data.display(),
                                from_lineage = journal.from_lineage,
                                to_lineage = journal.to_lineage,
                                "skipping staged-migration finish because store manifest lineage does not match promoted journal"
                            );
                        }
                        return Ok(false);
                    }
                    super::store_migration::finish_staged_migration(&finish_data, true)?;
                    Ok(true)
                },
            )
            .join()
            .await
            .map_err(|error| BackendProtectionError::Join(error.to_string()))?;
            match finished {
                Ok(true) => {
                    tracing::info!(
                        data_dir = %self.data.display(),
                        "reclaimed retired staged-migration source store after verified preflight"
                    );
                }
                Ok(false) => {}
                Err(error) => {
                    tracing::warn!(
                        data_dir = %self.data.display(),
                        %error,
                        "could not reclaim retired staged-migration source store; will retry on next boot"
                    );
                }
            }
            let postponed = match (&transport, account) {
                (Some(gate), Some(account)) if gate.admitted().is_none() => {
                    tracing::info!(
                        "this backup owes requests; its device group check waits for them"
                    );
                    Some(Arc::new(PostponedDeviceGroup {
                        gate: gate.clone(),
                        device: did.clone(),
                        account: account.clone(),
                        shared: shared_account.is_some(),
                        owing: self.owing.clone(),
                    }))
                }
                _ => None,
            };
            Ok::<_, BackendProtectionError>(PreflightProtectedBackendStore {
                store: self,
                transport,
                postponed,
                node_did: did,
                document_acp,
                memory: crate::local::storage_backend::StoreMemory::SERVER,
                edge: None,
            })
        }
        .boxed();
        with_default_pool_held(operation, BackendProtectionError::Node, |error| {
            BackendProtectionError::Join(error.to_string())
        })
        .await
    }
}

impl ProtectedBackendStore<'_> {
    /// The preflight node of the home, started in the part its record
    /// names. A shared home whose node refuses that part for the term it
    /// holds has its record settled and starts once more in the part it
    /// then names (`DeviceRole.settle`).
    async fn start_preflight(
        &self,
        key: &StoreKey,
        node: &Arc<dyn NodeIdentity>,
        did: &str,
        document_acp: DocumentAcp,
    ) -> Result<Arc<defra_node::Node>> {
        let hooks = self.shared_home.as_deref();
        let mut settled = false;
        let mut listen = document_acp::ListenAsk::Kept;
        loop {
            let builder = configure_temporary_node(
                super::store_key::persistent_builder(
                    &self.data,
                    key,
                    crate::local::storage_backend::StoreMemory::SERVER,
                )
                .map_err(|error| BackendProtectionError::Schema(error.into()))?,
                "defra-temp-preflight",
            )
            .with_storage_durability(self.durability)
            .with_compiled_queries(false)
            .with_node_identity_did(did.to_owned())
            .with_node_acp_enabled();
            let builder = match gents_protocol::graphql::process_edge() {
                Ok(edge) => builder.with_edge(edge),
                Err(_) => builder,
            };
            if let Some(hooks) = hooks {
                hooks.await_port(&self.data, did).await?;
            }
            let builder = document_acp::configure_preflight(
                builder,
                &self.data,
                key,
                document_acp,
                node,
                hooks,
                listen,
            )
            .await?;
            match build_configured_within(
                builder,
                &self.data,
                document_acp,
                hooks,
                self.release_wait,
            )
            .await
            {
                Err(BackendProtectionError::Node(error)) if !settled => {
                    let retry = match hooks {
                        Some(hooks) => hooks.settle_refused(&self.data, key, node, &error).await?,
                        None => false,
                    };
                    if retry {
                        settled = true;
                    } else {
                        return Err(BackendProtectionError::Node(error));
                    }
                }
                Ok(started) => {
                    if let Some(hooks) = hooks {
                        if let Err(error) = hooks.settle_started(&self.data).await {
                            let _ =
                                close_temporary_node(started, &self.data, self.release_wait).await;
                            return Err(error.into());
                        }
                    }
                    return Ok(started);
                }
                Err(error) => {
                    if !restarts_fresh(&error, hooks, &self.data, did, listen).await? {
                        return Err(error);
                    }
                    listen = document_acp::ListenAsk::Fresh;
                }
            }
        }
    }
}

pub struct PreflightProtectedBackendStore<'a> {
    store: ProtectedBackendStore<'a>,
    transport: Option<TransportGate>,
    postponed: Option<Arc<PostponedDeviceGroup>>,
    node_did: String,
    document_acp: DocumentAcp,
    memory: crate::local::storage_backend::StoreMemory,
    edge: Option<edge::Edge>,
}

impl PreflightProtectedBackendStore<'_> {
    pub fn data_path(&self) -> &Path {
        &self.store.data
    }

    pub fn document_acp(&self) -> DocumentAcp {
        self.document_acp
    }

    /// Size the served node's store memory; the preflight check itself
    /// always opens with the server preset.
    #[must_use]
    pub fn with_store_memory(mut self, memory: crate::local::storage_backend::StoreMemory) -> Self {
        self.memory = memory;
        self
    }

    #[must_use]
    pub fn with_edge(mut self, edge: edge::Edge) -> Self {
        self.edge = Some(edge);
        self
    }

    /// Construct the served node from the same locked data directory whose
    /// provenance was checked. Callers cannot substitute another native node.
    /// The caller reads `plugins` from its plugin store while it holds that
    /// store's lease, and keeps the lease until this returns. The node is
    /// returned already carrying `composition`, so no caller can serve
    /// requests from a node its lifecycle points cannot find.
    pub async fn start_node_with_projection<F>(
        self,
        key: &StoreKey,
        runtime: Arc<dyn crate::identity::NodeIdentity>,
        configure: F,
        policy: Arc<dyn super::ToolSourcePolicy>,
        plugins: Vec<super::ProjectedPlugin>,
        composition: &crate::node_extension::Extensions,
    ) -> Result<(Arc<defra_node::Node>, BackendAdmission)>
    where
        F: FnMut(defra_node::NodeBuilder) -> defra_node::NodeBuilder + Send,
    {
        if runtime.did() != self.node_did {
            return Err(BackendProtectionError::WrongNode);
        }
        let mut extensions = composition.clone();
        if let Some(gate) = &self.transport {
            extensions.attach(Arc::new(gate.clone()))?;
        }
        if let Some(postponed) = &self.postponed {
            extensions.attach(postponed.clone())?;
        }
        if let Some(edge) = &self.edge {
            extensions.attach(Arc::new(edge.clone()))?;
        }
        let release_wait = self.store.release_wait;
        let data = self.store.data.clone();
        let started = self
            .start_node_with_plugins(key, runtime.clone(), configure, policy, plugins)
            .await?;
        if let Err(error) = crate::node_extension::attach_all(&started.0, &extensions) {
            let _ = close_temporary_node(started.0, &data, release_wait).await;
            return Err(error.into());
        }
        if let Err(error) =
            crate::config_client::reconcile_tool_permissions_as_node(&started.0, runtime.as_ref())
                .await
        {
            let _ = close_temporary_node(started.0, &data, release_wait).await;
            return Err(BackendProtectionError::ToolPermissionReconciliation(
                Box::new(error),
            ));
        }
        Ok(started)
    }

    async fn start_node_with_plugins<F>(
        self,
        key: &StoreKey,
        runtime: Arc<dyn crate::identity::NodeIdentity>,
        mut configure: F,
        policy: Arc<dyn super::ToolSourcePolicy>,
        plugins: Vec<super::ProjectedPlugin>,
    ) -> Result<(Arc<defra_node::Node>, BackendAdmission)>
    where
        F: FnMut(defra_node::NodeBuilder) -> defra_node::NodeBuilder + Send,
    {
        let hooks = self.store.shared_home.as_deref();
        let mut settled = false;
        let mut listen = document_acp::ListenAsk::Kept;
        loop {
            let projection = super::document_projector_with_installed_plugins(
                runtime.clone(),
                policy.clone(),
                plugins.clone(),
                self.transport.clone(),
                document_acp::recorded_policy_ids(&self.store.data)?,
            )
            .map_err(|error| BackendProtectionError::Schema(error.into()))?;
            let builder = super::store_key::persistent_builder(&self.store.data, key, self.memory)
                .map_err(|error| BackendProtectionError::Schema(error.into()))?
                .with_storage_durability(self.store.durability)
                .with_document_projector(projection)
                .with_node_identity_did(self.node_did.clone())
                .with_node_acp_enabled();
            let builder = match self.memory.defradb_workers {
                Some(count) => builder.with_workers(workers::Config {
                    thread_name: "defra-eval-worker".to_owned(),
                    ..workers::Config::unplaced(count)
                }),
                None => builder,
            };
            let builder = match self.edge.clone() {
                Some(edge) => builder.with_edge(edge),
                None => builder,
            };
            if let Some(hooks) = hooks {
                hooks.await_port(&self.store.data, runtime.did()).await?;
            }
            let builder = document_acp::configure_with_hooks(
                builder,
                &self.store.data,
                key,
                self.document_acp,
                &runtime,
                hooks,
                listen,
            )
            .await?;
            let builder = configure(builder).with_replication_filter(Arc::new(
                super::replicated_documents::ReplicatedDocuments,
            ));
            let builder = match &self.transport {
                Some(gate) => builder.with_replica_registration(gate.registration()),
                None => builder,
            };
            match build_configured_within(
                builder,
                &self.store.data,
                self.document_acp,
                hooks,
                self.store.release_wait,
            )
            .await
            {
                Err(BackendProtectionError::Node(error)) if !settled => {
                    let retry = match hooks {
                        Some(hooks) => {
                            hooks
                                .settle_refused(&self.store.data, key, &runtime, &error)
                                .await?
                        }
                        None => false,
                    };
                    if retry {
                        settled = true;
                    } else {
                        return Err(BackendProtectionError::Node(error));
                    }
                }
                Ok(node) => {
                    if let Some(hooks) = hooks {
                        if let Err(error) = hooks.settle_started(&self.store.data).await {
                            let _ = close_temporary_node(
                                node,
                                &self.store.data,
                                self.store.release_wait,
                            )
                            .await;
                            return Err(error.into());
                        }
                    }
                    if let Err(error) = validate_binding(&node).await {
                        let _ =
                            close_temporary_node(node, &self.store.data, self.store.release_wait)
                                .await;
                        return Err(error);
                    }
                    let admission = BackendAdmission {
                        node: Arc::downgrade(&node),
                    };
                    return Ok((node, admission));
                }
                Err(error) => {
                    if !restarts_fresh(&error, hooks, &self.store.data, runtime.did(), listen)
                        .await?
                    {
                        return Err(error);
                    }
                    listen = document_acp::ListenAsk::Fresh;
                }
            }
        }
    }
}

#[derive(Clone)]
pub struct BackendAdmission {
    node: std::sync::Weak<defra_node::Node>,
}

impl BackendAdmission {
    pub async fn validate(&self, node: &Arc<defra_node::Node>) -> Result<()> {
        if !self
            .node
            .upgrade()
            .is_some_and(|bound| Arc::ptr_eq(&bound, node))
        {
            return Err(BackendProtectionError::WrongNode);
        }
        validate_binding(node).await
    }
}

/// The owner grants the Node `Identity.GrantSets.nodeRuntimePermissions` once,
/// when the fresh store is first opened and before anything else is written.
#[cfg(feature = "http-server")]
pub(crate) async fn grant_node_runtime(
    node: &defra_node::Node,
    owner: &identity::Did,
    node_did: &str,
) -> Result<()> {
    let context = defra_core::RequestContext::default().with_identity(Some(owner.to_string()));
    for permission in crate::identity::node_runtime_permissions() {
        node.add_nac_actor_relationship_as(&context, permission.as_str(), node_did)
            .await?;
    }
    Ok(())
}

/// `Identity.NodeProvisioning.runtimeMayStart`: every authorization decision
/// assumes NAC is enabled and that the Node reads only what document ACP
/// grants it. Native treats every actor as admin while NAC is off, and lets
/// the NAC owner and every `bypass-dac` holder read past document ACP, so a
/// node observed either way is refused before it serves or admits work. This
/// is the one runtime check of that invariant.
pub(crate) async fn require_runtime_may_start(node: &defra_node::Node) -> Result<()> {
    let nac = Arc::clone(node.nac_manager());
    let did = node
        .node_identity_did()
        .and_then(|did| identity::Did::new(did).ok());
    crate::node_scope::on_pool(node, move || async move {
        if !nac.is_enabled().await {
            return Err(BackendProtectionError::NodeAcpNotEnabled {
                status: nac.info().await.status,
            });
        }
        let did = did.ok_or(BackendProtectionError::InvalidProvenance)?;
        if nac
            .check_permission(&did, acp::nac::NodePermission::DacBypass)
            .await
            .map_err(BackendProtectionError::NodeAcpRead)?
        {
            return Err(BackendProtectionError::NodeReadsPastDocumentAcp);
        }
        Ok(())
    })
    .await?
}

async fn validate_binding(node: &defra_node::Node) -> Result<()> {
    require_runtime_may_start(node).await?;
    crate::schema::catalog::verify_owner_holds_built_ins(node)
        .await
        .map_err(|error| BackendProtectionError::Schema(error.into()))?;
    validate_policy_binding(node, document_acp::node_policy_ids(node)).await
}

/// The collection binding alone, against the home's policy `ids`, for a copy
/// of a store opened without its node's identity, which
/// [`require_runtime_may_start`] needs.
pub(crate) async fn validate_policy_binding(
    node: &defra_node::Node,
    ids: &gents_protocol::schemas::HomePolicyIds,
) -> Result<()> {
    use gents_protocol::schemas::{BuiltInPolicy, INFERENCE_BACKEND_NAME};
    let current = node
        .get_collection(INFERENCE_BACKEND_NAME)?
        .ok_or(BackendProtectionError::InvalidBinding)?;
    let versions = node.get_all_collection_versions().await?;
    let mut matched = false;
    for version in versions.iter().filter(|version| {
        version.name == INFERENCE_BACKEND_NAME || version.collection_id == current.collection_id
    }) {
        matched = true;
        if version.is_branchable
            || !version.policy.as_ref().is_some_and(|policy| {
                policy.id == ids.id(BuiltInPolicy::Household)
                    && policy.resource_name == "secret_configuration"
            })
        {
            return Err(BackendProtectionError::InvalidBinding);
        }
    }
    if !matched {
        return Err(BackendProtectionError::InvalidBinding);
    }
    Ok(())
}
