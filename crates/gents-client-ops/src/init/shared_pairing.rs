use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use gents_service::network_settings::NetworkSettings;
use gents_store::local::backend_protection::{FreshBackendStore, ProtectedBackendStore};
use gents_store::local::document_acp::DocumentAcp;
use gents_store::local::home::StoreLock;

use super::*;

pub struct JoiningHome {
    home: PathBuf,
    data: PathBuf,
    lock: StoreLock,
    identity: Arc<dyn NodeIdentity>,
    stored: StoredInitConfig,
}

pub struct JoinedHome {
    pub node: Arc<gents::defra_node::Node>,
    home: PathBuf,
    data: PathBuf,
    key: gents_store::local::store_key::StoreKey,
    identity: Arc<dyn NodeIdentity>,
    listen: SocketAddr,
    lock: StoreLock,
}

fn require_fresh_home(home: &Path) -> Result<()> {
    match std::fs::symlink_metadata(home) {
        Ok(metadata) => {
            anyhow::ensure!(metadata.is_dir() && std::fs::read_dir(home)?.next().is_none(), "joining requires a new or empty home directory; existing files were left untouched");
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

impl JoiningHome {
    /// Prepare the fresh home's persistent device identity without initializing
    /// a store. The pairing's one-time sealing key belongs to the joining client.
    pub async fn prepare(home: PathBuf, node_name: String) -> Result<Self> {
        anyhow::ensure!(
            !node_name.is_empty()
                && node_name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'),
            "invalid joining node name"
        );
        let home = absolutize(home)?;
        nuclei::task::spawn_blocking({
            let home = home.clone();
            move || require_fresh_home(&home)
        })
        .await?;
        let data = default_data_dir(&home);
        let lock = lock_init_store(&home, &data, false).await?;
        FreshBackendStore::observe(&data, &lock).await?;
        let home_for_identity = home.clone();
        let name = node_name.clone();
        let initialized = nuclei::task::spawn_blocking(move || {
            anyhow::ensure!(
                read_init_config(&home_for_identity)?.is_none(),
                "joining requires a fresh home"
            );
            load_or_create_home_identity(HomeIdentityOptions {
                home: &home_for_identity,
                node_name: &name,
                key_path: None,
                identity_backend: IdentityBackendArg::File,
                keychain_label: None,
                secure_enclave_label: None,
            })
        })
        .await?;
        let stored = StoredInitConfig {
            home: home.to_string_lossy().into_owned(),
            node_name,
            node_did: initialized.identity.did().to_owned(),
            key_path: initialized.key_path,
            identity_backend: initialized.identity_backend,
            keychain_label: initialized.keychain_label,
            secure_enclave_label: initialized.secure_enclave_label,
            tool_package: Some(ToolPackageArg::Minimal),
            tool_ceiling: ToolCeilingArg::MetaOnly,
            tool_root: None,
            store_encryption: None,
            document_acp: DocumentAcp::Vera,
            client_identity: None,
            registry: None,
        };
        Ok(Self {
            home,
            data,
            lock,
            identity: initialized.identity,
            stored,
        })
    }

    pub fn identity(&self) -> &dyn NodeIdentity {
        self.identity.as_ref()
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    pub async fn initialize(
        mut self,
        pairing: gents_shared_home::Pairing,
        listen: SocketAddr,
        custody: gents_store::local::store_key::StoreKeyCustodyChoice,
    ) -> Result<JoinedHome> {
        let fresh = FreshBackendStore::observe(&self.data, &self.lock).await?;
        reserve_fresh_bootstrap(&self.home).await?;
        let key = initialize_home_store(&self.home, &self.data, custody, &mut self.stored).await?;
        gents_shared_home::initialize_paired(fresh, &key, &self.identity, pairing).await?;
        let config_home = self.home.clone();
        nuclei::task::spawn_blocking(move || {
            retain_pairing_address(&config_home, listen)?;
            clear_init_pending(&config_home)
        })
        .await?;
        let node = start_joined(
            &self.home,
            &self.data,
            &self.lock,
            &key,
            &self.identity,
            listen,
        )
        .await?;
        Ok(JoinedHome {
            node,
            home: self.home,
            data: self.data,
            key,
            identity: self.identity,
            listen,
            lock: self.lock,
        })
    }
}

impl JoinedHome {
    pub fn identity(&self) -> &dyn NodeIdentity {
        self.identity.as_ref()
    }

    /// Load the validator transport binding that the first open installed.
    pub async fn restart(self) -> Result<Self> {
        let Self {
            node,
            home,
            data,
            key,
            identity,
            listen,
            lock,
        } = self;
        node.shutdown().await?;
        drop(node);
        gents_store::local::home::wait_for_engine_release(&data).await?;
        let node = start_joined(&home, &data, &lock, &key, &identity, listen).await?;
        Ok(Self {
            node,
            home,
            data,
            key,
            identity,
            listen,
            lock,
        })
    }
}

async fn start_joined(
    home: &Path,
    data: &Path,
    lock: &StoreLock,
    key: &gents_store::local::store_key::StoreKey,
    identity: &Arc<dyn NodeIdentity>,
    listen: SocketAddr,
) -> Result<Arc<gents::defra_node::Node>> {
    let config_home = home.to_owned();
    let config_data = data.to_owned();
    let config = nuclei::task::spawn_blocking(move || {
        gents_host::serve::offline_pairing_channel_config(&config_home, &config_data, listen)
    })
    .await?;
    let preflight = ProtectedBackendStore::open(data, key, lock)
        .await?
        .with_shared_home(gents_shared_home::lifecycle())
        .preflight(key, identity, DocumentAcp::Vera)
        .await?;
    let (node, _) = gents::runtime::node_start::start_node(
        preflight,
        key,
        identity.clone(),
        None,
        Some(config),
        gents_tools::surface::ToolCeiling::meta_only(),
        home,
    )
    .await?;
    Ok(node)
}

pub fn retain_pairing_address(home: &Path, listen: SocketAddr) -> Result<()> {
    let mut settings = NetworkSettings::read(home)?;
    settings.p2p_bind_addr = Some(listen.ip());
    settings.p2p_port = Some(listen.port());
    settings
        .persist(home)
        .context("keeping the paired device's PINC address")?;
    Ok(())
}
