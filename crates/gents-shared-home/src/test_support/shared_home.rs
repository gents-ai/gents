//! A shared home's devices, as the account's first device creates its home
//! and a device paired with it joins, for tests that pair devices.

use std::fs::{File, OpenOptions, TryLockError};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

use gents_store::config_client::{ClientSigningCapability, ConfigAccess, GraphqlEndpoint};
use gents_store::identity::{KeyIdentity, NodeIdentity};
use gents_store::local::backend_protection::{FreshBackendStore, ProtectedBackendStore};
use gents_store::local::document_acp::{
    configure_with_hooks, node_delegation_audience, recorded_deployment, status_reports,
    update_deployment_if_present, DocumentAcp, ListenAsk, SharedDevice, VeraConnection,
    DEPLOYMENT_RECORD,
};
use gents_store::local::home::StoreLock;
use gents_store::local::store_key::StoreKey;
use gents_store::test_support::{test_edge, NoToolSources};
use rapidhash::RapidHashSet;

// Strictly below Linux (`32768..=60999`), macOS (`49152..=65535`), and Windows
// (`49152..=65535`) ephemeral port ranges so OS `:0` binds and outbound TCP
// connections never steal a test home's kept Vera port across restarts.
const RESERVED_PORT_START: u16 = 15_000;
const RESERVED_PORT_COUNT: u16 = 17_000;

static PROCESS_RESERVED_PORTS: LazyLock<Mutex<RapidHashSet<u16>>> =
    LazyLock::new(|| Mutex::new(RapidHashSet::default()));

struct PortLease {
    port: u16,
    _file: File,
}

impl PortLease {
    fn acquire() -> anyhow::Result<Self> {
        let dir = std::env::temp_dir().join("gents-shared-home-test-ports");
        std::fs::create_dir_all(&dir)?;
        let bytes = *uuid::Uuid::new_v4().as_bytes();
        let start = u16::from_le_bytes([bytes[0], bytes[1]]) % RESERVED_PORT_COUNT;
        for step in 0..RESERVED_PORT_COUNT {
            let port = RESERVED_PORT_START + ((start + step) % RESERVED_PORT_COUNT);
            {
                let mut held = PROCESS_RESERVED_PORTS
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if !held.insert(port) {
                    continue;
                }
            }
            let release_process = || {
                PROCESS_RESERVED_PORTS
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&port);
            };
            let path = dir.join(format!("port-{port}.lock"));
            let file = match OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(&path)
            {
                Ok(file) => file,
                Err(error) => {
                    release_process();
                    return Err(error.into());
                }
            };
            match file.try_lock() {
                Ok(()) => {}
                Err(TryLockError::WouldBlock) => {
                    release_process();
                    continue;
                }
                Err(TryLockError::Error(error)) => {
                    release_process();
                    return Err(error.into());
                }
            }
            if TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port)).is_err() {
                drop(file);
                release_process();
                continue;
            }
            return Ok(Self { port, _file: file });
        }
        anyhow::bail!(
            "no free non-ephemeral loopback port available in {}..{}",
            RESERVED_PORT_START,
            RESERVED_PORT_START + RESERVED_PORT_COUNT
        )
    }

    fn addr(&self) -> SocketAddr {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), self.port)
    }
}

impl Drop for PortLease {
    fn drop(&mut self) {
        PROCESS_RESERVED_PORTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.port);
    }
}

fn bind_http_listener(avoid: Option<u16>) -> anyhow::Result<TcpListener> {
    let mut skipped = Vec::new();
    loop {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        if Some(listener.local_addr()?.port()) != avoid {
            return Ok(listener);
        }
        skipped.push(listener);
    }
}

/// A device's home directory with its lock, store key and Node key;
/// nothing is created in it.
pub struct DeviceHome {
    pub data: PathBuf,
    pub lock: StoreLock,
    leases: Mutex<Vec<PortLease>>,
    moves: futures::channel::mpsc::UnboundedSender<SocketAddr>,
    pub kept_moves: futures::channel::mpsc::UnboundedReceiver<SocketAddr>,
    pub key: StoreKey,
    pub identity: Arc<dyn NodeIdentity>,
}

impl DeviceHome {
    /// A device home named `name` under `root`, whose Node is `identity`.
    pub async fn new(
        root: &Path,
        name: &str,
        store_key: u8,
        identity: Arc<dyn NodeIdentity>,
    ) -> anyhow::Result<Self> {
        let home = root.join(name);
        let data = home.join("data");
        let (lock_home, lock_data) = (home.clone(), data.clone());
        let lock = nuclei::task::spawn_blocking(move || -> anyhow::Result<_> {
            std::fs::create_dir_all(&lock_data)?;
            Ok(gents_store::local::home::lock_store(
                &lock_home, &lock_data,
            )?)
        })
        .await?;
        let (moves, kept_moves) = futures::channel::mpsc::unbounded();
        Ok(Self {
            leases: Mutex::new(Vec::new()),
            moves,
            kept_moves,
            data,
            lock,
            key: StoreKey::from_host(&[store_key; 32])?,
            identity,
        })
    }

    /// Reserve a loopback address outside the OS ephemeral port range, held
    /// exclusively for this [`DeviceHome`]'s lifetime across restarts.
    pub fn reserve_listen(&self) -> anyhow::Result<SocketAddr> {
        let lease = PortLease::acquire()?;
        let addr = lease.addr();
        self.leases
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(lease);
        Ok(addr)
    }

    /// Create the home as `account`'s shared home with this device active,
    /// as `gents init --shared` creates it.
    pub async fn create_active(&self, account: &ClientSigningCapability) -> anyhow::Result<()> {
        self.create_active_with_bulletin(account, false).await
    }

    pub async fn create_active_with_bulletin(
        &self,
        account: &ClientSigningCapability,
        sealed_bulletin: bool,
    ) -> anyhow::Result<()> {
        let did = identity::Did::new(account.did())?;
        FreshBackendStore::observe(&self.data, &self.lock)
            .await?
            .with_shared_sealed_bulletin(sealed_bulletin)
            .initialize_with_connection(
                &self.key,
                &self.identity,
                &did,
                DocumentAcp::Vera,
                &VeraConnection::Shared {
                    account: did.clone(),
                    device: SharedDevice::Active,
                },
                Some(account.clone()),
            )
            .await?;
        let reserved = self.reserve_listen()?;
        let data = self.data.clone();
        let own = self.identity.did().to_owned();
        nuclei::task::spawn_blocking(move || -> anyhow::Result<()> {
            update_deployment_if_present(&data, |deployment| {
                let bound = deployment
                    .listen
                    .filter(|addr| addr.ip().is_loopback() && addr.port() != 0)
                    .ok_or(gents_store::local::document_acp::DocumentAcpError::Unavailable)?;
                if !deployment
                    .devices
                    .iter()
                    .any(|device| device.node == own && device.address == bound)
                {
                    return Err(gents_store::local::document_acp::DocumentAcpError::DevicesDamaged);
                }
                crate::reach::follow(deployment, reserved, &own)?;
                Ok(Some(()))
            })?;
            Ok(())
        })
        .await?;
        Ok(())
    }

    /// Open the home with the checks every open of a home makes, and serve
    /// it over HTTP with the owner-staged route, as the runtime does.
    pub async fn serve(&self) -> anyhow::Result<(Arc<defra_node::Node>, String)> {
        self.serve_with_pinc(None).await
    }

    pub async fn serve_with_pinc(
        &self,
        pinc: Option<defra_node::PincConfig>,
    ) -> anyhow::Result<(Arc<defra_node::Node>, String)> {
        self.serve_with_extensions(pinc, gents_store::node_extension::Extensions::none())
            .await
    }

    pub async fn serve_with_extensions(
        &self,
        pinc: Option<defra_node::PincConfig>,
        mut extensions: gents_store::node_extension::Extensions,
    ) -> anyhow::Result<(Arc<defra_node::Node>, String)> {
        let desk = if pinc.is_some() {
            crate::HomeDesk::open_async(self.data.clone(), self.key.duplicate())
                .await?
                .map(Arc::new)
        } else {
            None
        };
        let handler = desk.as_ref().map(|desk| {
            Arc::new(crate::device_channel::DeviceChannelHandler::new(
                desk.clone(),
            ))
        });
        if let Some(desk) = &desk {
            extensions.attach(desk.clone())?;
        }
        let route = gents_store::config_client::OwnerStagedRoute::new();
        let fence_route = route.clone();
        let router = route.router();
        let router_transform: Arc<dyn Fn(axum::Router) -> axum::Router + Send + Sync> =
            Arc::new(move |router| fence_route.wrap_relationship_fence(router));
        let preflight = ProtectedBackendStore::open(&self.data, &self.key, &self.lock)
            .await?
            .with_shared_home(crate::lifecycle::observing_moves({
                let moves = self.moves.clone();
                move |address| {
                    let _ = moves.unbounded_send(address);
                }
            }))
            .preflight(&self.key, &self.identity, DocumentAcp::Vera)
            .await?;
        let keep_port = recorded_deployment(&self.data)?
            .and_then(|deployment| deployment.listen)
            .map(|addr| addr.port());
        let listener = bind_http_listener(keep_port)?;
        let url = format!("http://{}/api/v0/graphql", listener.local_addr()?);
        let (node, _admission) = preflight
            .start_node_with_projection(
                &self.key,
                self.identity.clone(),
                move |builder| {
                    let cloned = listener
                        .try_clone()
                        .expect("cloning bound loopback listener");
                    let http = defra_node::HttpConfig::with_listener(cloned)
                        .expect("building HTTP config from bound listener")
                        .with_authenticated_routes(router.clone())
                        .with_router_transform(router_transform.clone());
                    let mut builder = builder.with_edge(test_edge()).with_http(http);
                    if let Some(pinc) = pinc.clone() {
                        builder = builder.with_pinc(pinc);
                    }
                    if let Some(handler) = handler.clone() {
                        builder =
                            builder.with_stream_protocol(crate::device_channel::PROTOCOL, handler);
                    }
                    builder
                },
                Arc::new(NoToolSources),
                Vec::new(),
                &extensions,
            )
            .await?;
        route.serve(&node, self.identity.clone());
        if let Some(desk) = desk {
            desk.attach(&node);
        }
        Ok((node, url))
    }

    /// Where the account's other devices reach this home.
    pub fn listen(&self) -> anyhow::Result<SocketAddr> {
        listen(&self.data)
    }

    /// Create the home of a device paired with a shared home from what the
    /// active device's pairing gave it, as a new home is created.
    pub async fn create_paired(&self, pairing: crate::Pairing) -> anyhow::Result<()> {
        let fresh = FreshBackendStore::observe(&self.data, &self.lock).await?;
        crate::initialize_paired(fresh, &self.key, &self.identity, pairing).await?;
        Ok(())
    }

    /// Change the home's record with `change` and return what it held, for
    /// [`Self::restore_record`].
    pub fn change_record(
        &self,
        change: impl FnOnce(&mut serde_json::Value),
    ) -> anyhow::Result<Vec<u8>> {
        let path = self.data.join(DEPLOYMENT_RECORD);
        let held = std::fs::read(&path)?;
        let mut record: serde_json::Value = serde_json::from_slice(&held)?;
        change(&mut record);
        std::fs::write(&path, serde_json::to_vec(&record)?)?;
        Ok(held)
    }

    /// Put back the record [`Self::change_record`] returned.
    pub fn restore_record(&self, held: &[u8]) -> anyhow::Result<()> {
        std::fs::write(self.data.join(DEPLOYMENT_RECORD), held)?;
        Ok(())
    }
}

/// `account`'s own client acting on the home `node` serves at `url`.
pub fn account_access(
    url: &str,
    account: &ClientSigningCapability,
    node: &defra_node::Node,
) -> anyhow::Result<ConfigAccess> {
    Ok(ConfigAccess::Graphql(
        GraphqlEndpoint::as_principal(url, account.did())
            .with_client_signing_capability(account.clone())?
            .with_local_home_schema(node)?
            .with_client_signed_agent_creates()
            .with_reported_delegation_audience(status_reports(
                DocumentAcp::Vera,
                node_delegation_audience(node),
            ))?,
    ))
}

/// A key kept in a file under `root`, the signing capability a client holds
/// it in, and its raw private key, for a test to look for in files.
pub async fn account_key(
    root: &Path,
    name: &str,
) -> anyhow::Result<(ClientSigningCapability, Vec<u8>)> {
    let path = root.join(name);
    let raw = nuclei::task::spawn_blocking(move || {
        gents_store::identity::load_or_create_file_identity(&path)
    })
    .await?;
    let secret = raw.private_key_bytes().to_vec();
    Ok((ClientSigningCapability::from_ed25519_key(&secret)?, secret))
}

/// A Node key kept in a file under `root`.
pub async fn node_identity(root: &Path, name: &str) -> anyhow::Result<Arc<dyn NodeIdentity>> {
    let path = root.join(name);
    Ok(Arc::new(
        nuclei::task::spawn_blocking(move || KeyIdentity::load_or_create(path, None)).await?,
    ))
}

/// Run the node of the home at `data` as its record describes it, without
/// the checks a home's open makes.
pub async fn open(
    data: &Path,
    key: &StoreKey,
    node: &Arc<dyn NodeIdentity>,
) -> anyhow::Result<defra_node::Node> {
    let builder = defra_node::Node::builder().with_node_identity_did(node.did().to_owned());
    Ok(configure_with_hooks(
        builder,
        data,
        key,
        DocumentAcp::Vera,
        node,
        Some(crate::lifecycle().as_ref()),
        ListenAsk::Kept,
    )
    .await?
    .build()
    .await?)
}

/// Where the account's other devices reach the home at `data`.
pub fn listen(data: &Path) -> anyhow::Result<SocketAddr> {
    recorded_deployment(data)?
        .and_then(|deployment| deployment.listen)
        .ok_or_else(|| anyhow::anyhow!("a shared home keeps its listener"))
}

/// A loopback address free when this returns, for a device to listen at.
pub fn free_listen() -> anyhow::Result<SocketAddr> {
    Ok(std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?)
}

/// Every file under `directory` that holds `secret` as bytes or in
/// hexadecimal.
pub fn files_holding(directory: &Path, secret: &[u8]) -> Vec<PathBuf> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserved_ports_stay_outside_ephemeral_ranges_and_are_unique_while_held() {
        let first = PortLease::acquire().expect("first lease");
        let second = PortLease::acquire().expect("second lease");
        for lease in [&first, &second] {
            let port = lease.addr().port();
            assert!(
                (RESERVED_PORT_START..RESERVED_PORT_START + RESERVED_PORT_COUNT).contains(&port),
                "port {port} outside non-ephemeral test range"
            );
        }
        assert_ne!(first.addr(), second.addr());
        let released = first.addr().port();
        drop(first);
        assert!(
            !PROCESS_RESERVED_PORTS
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .contains(&released),
            "dropping a lease releases its in-process reservation"
        );
        drop(second);
    }

    #[test]
    fn http_listener_avoids_the_kept_vera_port() {
        let listener = bind_http_listener(None).expect("bind without avoidance");
        let port = listener.local_addr().expect("local addr").port();
        drop(listener);
        let other = bind_http_listener(Some(port)).expect("bind avoiding port");
        assert_ne!(other.local_addr().expect("other addr").port(), port);
    }
}
