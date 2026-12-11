//! A shared home's devices, as the account's first device creates its home
//! and a device paired with it joins, for tests that pair devices.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::config_client::{ClientSigningCapability, ConfigAccess, GraphqlEndpoint};
use crate::identity::{KeyIdentity, NodeIdentity};
use crate::local::backend_protection::{FreshBackendStore, ProtectedBackendStore};
use crate::local::document_acp::{
    configure, node_delegation_audience, recorded_deployment, status_reports, DocumentAcp,
    SharedDevice, VeraConnection,
};
use crate::local::home::StoreLock;
use crate::local::store_key::StoreKey;

/// A device's home directory with its lock, store key and Node key;
/// nothing is created in it.
pub struct DeviceHome {
    pub data: PathBuf,
    pub lock: StoreLock,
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
            Ok(crate::local::home::lock_store(&lock_home, &lock_data)?)
        })
        .await?;
        Ok(Self {
            data,
            lock,
            key: StoreKey::from_host(&[store_key; 32])?,
            identity,
        })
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
        Ok(())
    }

    /// Open the home with the checks every open of a home makes, and serve
    /// it over HTTP with the owner-staged route, as the runtime does.
    pub async fn serve(&self) -> anyhow::Result<(Arc<defra_node::Node>, String)> {
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let url = format!("http://{}/api/v0/graphql", listener.local_addr()?);
        let route = crate::config_client::OwnerStagedRoute::new();
        let fence_route = route.clone();
        let router = route.router();
        let router_transform: Arc<dyn Fn(axum::Router) -> axum::Router + Send + Sync> =
            Arc::new(move |router| fence_route.wrap_relationship_fence(router));
        let (node, _admission) = ProtectedBackendStore::open(&self.data, &self.key, &self.lock)
            .await?
            .preflight(&self.key, &self.identity, DocumentAcp::Vera)
            .await?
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
                    builder.with_edge(super::test_edge()).with_http(http)
                },
                Arc::new(super::NoToolSources),
                Vec::new(),
                &crate::node_extension::Extensions::default(),
            )
            .await?;
        route.serve(&node, self.identity.clone());
        Ok((node, url))
    }

    /// Where the account's other devices reach this home.
    pub fn listen(&self) -> anyhow::Result<SocketAddr> {
        listen(&self.data)
    }

    /// Create the home of a device paired with a shared home from what the
    /// active device's pairing gave it, as a new home is created.
    pub async fn create_paired(
        &self,
        pairing: crate::local::document_acp::Pairing,
    ) -> anyhow::Result<()> {
        FreshBackendStore::observe(&self.data, &self.lock)
            .await?
            .initialize_paired(&self.key, &self.identity, pairing)
            .await?;
        Ok(())
    }

    /// Change the home's record with `change` and return what it held, for
    /// [`Self::restore_record`].
    pub fn change_record(
        &self,
        change: impl FnOnce(&mut serde_json::Value),
    ) -> anyhow::Result<Vec<u8>> {
        let path = self
            .data
            .join(crate::local::document_acp::DEPLOYMENT_RECORD);
        let held = std::fs::read(&path)?;
        let mut record: serde_json::Value = serde_json::from_slice(&held)?;
        change(&mut record);
        std::fs::write(&path, serde_json::to_vec(&record)?)?;
        Ok(held)
    }

    /// Put back the record [`Self::change_record`] returned.
    pub fn restore_record(&self, held: &[u8]) -> anyhow::Result<()> {
        std::fs::write(
            self.data
                .join(crate::local::document_acp::DEPLOYMENT_RECORD),
            held,
        )?;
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
    let raw =
        nuclei::task::spawn_blocking(move || crate::identity::load_or_create_file_identity(&path))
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
    Ok(configure(builder, data, key, DocumentAcp::Vera, node)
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
