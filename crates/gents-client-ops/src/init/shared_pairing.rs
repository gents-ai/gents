use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use gents_service::network_settings::NetworkSettings;
use gents_store::local::backend_protection::{FreshBackendStore, ProtectedBackendStore};
use gents_store::local::document_acp::DocumentAcp;
use gents_store::local::home::{StoreLock, JOINING_MARKER_FILE_NAME};

use super::*;

const JOIN_STAGE: &str = ".joining-shared-home.store-";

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

fn require_fresh_home(home: &Path, node_name: &str, destination: &str) -> Result<()> {
    use gents_store::local::home::{
        is_legacy_peer_key_file, is_secret_key_tmp_file_name, P2P_SECRET_KEY_FILE_NAME,
        P2P_SECRET_KEY_LOCK_FILE_NAME,
    };
    let marker_staging = |path: &Path| {
        path.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with(".joining-shared-home.pending-"))
    };
    let p2p_key_tmp = |path: &Path| {
        path.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| is_secret_key_tmp_file_name(P2P_SECRET_KEY_FILE_NAME, name))
    };
    let metadata = match std::fs::symlink_metadata(home) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir_all(home)?;
            std::fs::symlink_metadata(home)?
        }
        Err(error) => return Err(error.into()),
    };
    let message =
        "joining requires a new or previously prepared home; existing files were left untouched";
    anyhow::ensure!(metadata.is_dir(), "{message}");
    let marker = home.join(JOINING_MARKER_FILE_NAME);
    match std::fs::symlink_metadata(&marker) {
        Ok(metadata) => {
            anyhow::ensure!(
                metadata.is_file() && std::fs::read_to_string(&marker)? == destination,
                "{message}"
            );
            let data = default_data_dir(home);
            let keys = gents_store::local::home::keys_dir(home);
            let key = default_key_path(home, node_name);
            let pending = home.join(gents_store::local::home::INIT_PENDING_FILE_NAME);
            let reserved = home.join(BOOTSTRAP_CONSUMED_FILE_NAME);
            let config_path = gents_store::local::home::init_config_path(home);
            let store_key = gents_store::local::store_key::home_key_file(home);
            let resuming_init = [&pending, &reserved].iter().all(|path| {
                std::fs::symlink_metadata(path)
                    .is_ok_and(|metadata| metadata.is_file() && metadata.len() == 0)
            });
            let recorded_init = resuming_init
                && std::fs::symlink_metadata(&config_path).is_ok_and(|metadata| metadata.is_file());
            for entry in std::fs::read_dir(home)? {
                let entry = entry?;
                let path = entry.path();
                let kind = entry.file_type()?;
                let allowed_file = path == marker
                    || path == home.join("data.lock")
                    || path == home.join(P2P_SECRET_KEY_FILE_NAME)
                    || path == home.join(P2P_SECRET_KEY_LOCK_FILE_NAME)
                    || p2p_key_tmp(&path)
                    || marker_staging(&path);
                if allowed_file {
                    anyhow::ensure!(kind.is_file(), "{message}");
                    if path == home.join(P2P_SECRET_KEY_FILE_NAME)
                        && is_legacy_peer_key_file(&path)?
                    {
                        return Err(
                            gents_protocol::operations::install_repair::IncompatibleStore {
                                kind: gents_protocol::operations::install_repair::IncompatibleStoreKind::LegacyPeerKey,
                                data_path: path,
                            }
                            .into(),
                        );
                    }
                } else if path == home.join(BOOTSTRAP_CONSUMED_FILE_NAME)
                    || path == home.join(gents_store::local::home::INIT_PENDING_FILE_NAME)
                {
                    anyhow::ensure!(kind.is_file() && entry.metadata()?.len() == 0, "{message}");
                } else if path == config_path && recorded_init {
                    anyhow::ensure!(kind.is_file(), "{message}");
                } else if recorded_init
                    && entry
                        .file_name()
                        .to_str()
                        .is_some_and(|name| name.starts_with(JOIN_STAGE))
                {
                    anyhow::ensure!(kind.is_dir(), "{message}");
                } else if recorded_init
                    && path == gents_service::network_settings::network_settings_path(home)
                {
                    anyhow::ensure!(kind.is_file(), "{message}");
                    let settings = NetworkSettings::read(home)?;
                    let address = SocketAddr::new(
                        settings.p2p_bind_addr.context(message)?,
                        settings.p2p_port.context(message)?,
                    );
                    anyhow::ensure!(settings == pairing_settings(address), "{message}");
                } else if path == data {
                    anyhow::ensure!(
                        kind.is_dir() && std::fs::read_dir(path)?.next().is_none(),
                        "{message}"
                    );
                } else if path == keys {
                    anyhow::ensure!(kind.is_dir(), "{message}");
                    for entry in std::fs::read_dir(path)? {
                        let entry = entry?;
                        anyhow::ensure!(
                            (entry.path() == key
                                || (recorded_init && entry.path() == store_key)
                                || entry
                                    .file_name()
                                    .to_str()
                                    .is_some_and(|name| name.starts_with(".identity-key-staging-")))
                                && entry.file_type()?.is_file(),
                            "{message}"
                        );
                    }
                } else {
                    anyhow::bail!("{message}");
                }
            }
            if recorded_init {
                let config = read_init_config(home)?.context(message)?;
                anyhow::ensure!(
                    config.home == home.to_string_lossy()
                        && config.node_name == node_name
                        && config.key_path.as_deref().map(Path::new) == Some(key.as_path())
                        && config.identity_backend.is_none()
                        && config.keychain_label.is_none()
                        && config.secure_enclave_label.is_none()
                        && config.document_acp == DocumentAcp::Vera
                        && config.store_encryption.is_some()
                        && config.client_identity.is_none()
                        && config.registry.is_none(),
                    "{message}"
                );
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            for entry in std::fs::read_dir(home)? {
                let entry = entry?;
                anyhow::ensure!(
                    marker_staging(&entry.path()) && entry.file_type()?.is_file(),
                    "{message}"
                );
            }
            use std::io::Write as _;
            let mut marker_file = tempfile::Builder::new()
                .prefix(".joining-shared-home.pending-")
                .tempfile_in(home)?;
            marker_file.write_all(destination.as_bytes())?;
            marker_file.as_file().sync_all()?;
            marker_file.persist_noclobber(marker)?;
            #[cfg(unix)]
            std::fs::File::open(home)?.sync_all()?;
        }
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

impl JoiningHome {
    /// Prepare the fresh home's persistent device identity without initializing
    /// a store. The pairing's one-time sealing key belongs to the joining client.
    pub async fn prepare(
        home: PathBuf,
        node_name: String,
        account: &identity::Did,
        active: &identity::Did,
    ) -> Result<Self> {
        anyhow::ensure!(
            !node_name.is_empty()
                && node_name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'),
            "invalid joining node name"
        );
        let home = absolutize(home)?;
        let destination = serde_json::to_string(&(&home, &node_name, account, active))?;
        nuclei::task::spawn_blocking({
            let home = home.clone();
            let node_name = node_name.clone();
            let destination = destination.clone();
            move || require_fresh_home(&home, &node_name, &destination)
        })
        .await?;
        let data = default_data_dir(&home);
        let lock = lock_init_store(&home, &data, false).await?;
        nuclei::task::spawn_blocking({
            let home = home.clone();
            let node_name = node_name.clone();
            let destination = destination.clone();
            move || require_fresh_home(&home, &node_name, &destination)
        })
        .await?;
        FreshBackendStore::observe(&data, &lock).await?;
        let home_for_identity = home.clone();
        let name = node_name.clone();
        let initialized = nuclei::task::spawn_blocking(move || {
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
        FreshBackendStore::observe(&self.data, &self.lock).await?;
        // The destination marker and empty data directory were verified while
        // holding this home lock. A crash immediately after reservation can
        // resume the same join without clearing that durable reservation.
        let bootstrap_reserved = nuclei::task::spawn_blocking({
            let marker = self.home.join(BOOTSTRAP_CONSUMED_FILE_NAME);
            move || marker.try_exists()
        })
        .await?;
        if !bootstrap_reserved {
            reserve_fresh_bootstrap(&self.home).await?;
        }
        let key = initialize_home_store(&self.home, &self.data, custody, &mut self.stored).await?;
        let mut builder = tempfile::Builder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let stage = Arc::new(builder.prefix(JOIN_STAGE).tempdir_in(&self.home)?);
        let staged = default_data_dir(stage.path());
        let mut stage_lock = lock_init_store(stage.path(), &staged, false).await?;
        stage_lock.hold_until_released(stage.clone());
        let fresh = FreshBackendStore::observe(&staged, &stage_lock).await?;
        gents_shared_home::initialize_paired(fresh, &key, &self.identity, pairing).await?;
        drop(stage_lock);
        let config_home = self.home.clone();
        let lock = self.lock;
        self.lock = nuclei::task::spawn_blocking(move || {
            publish_join(&config_home, stage.path(), listen).map(|()| lock)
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

fn pairing_settings(listen: SocketAddr) -> NetworkSettings {
    NetworkSettings {
        p2p_bind_addr: Some(listen.ip()),
        p2p_port: Some(listen.port()),
        ..Default::default()
    }
}

fn publish_join(home: &Path, stage: &Path, listen: SocketAddr) -> Result<()> {
    let data = default_data_dir(home);
    std::fs::remove_dir(&data)?;
    pairing_settings(listen).persist(home)?;
    std::fs::rename(default_data_dir(stage), data)?;
    #[cfg(unix)]
    std::fs::File::open(home)?.sync_all()?;
    clear_init_pending(home)?;
    std::fs::remove_file(home.join(JOINING_MARKER_FILE_NAME))?;
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[nuclei::test(threads = 2)]
    async fn joining_resumes_after_store_custody_is_recorded() -> Result<()> {
        use gents_store::local::store_key::StoreKeyCustodyChoice;
        let directory = tempfile::tempdir()?;
        let home = directory.path().join("joined");
        let account =
            identity::Did::new("did:key:z6MkfXG2FkNy3u7Eg3jm8e2YQpGz7Z1JqWgHDAP1hLk9r2bR")?;
        let active =
            identity::Did::new("did:key:z6MkfXG2FkNy3u7Eg3jm8e2YQpGz7Z1JqWgHDAP1hLk9r2bR")?;
        let mut joining =
            JoiningHome::prepare(home.clone(), "joining".to_owned(), &account, &active).await?;
        reserve_fresh_bootstrap(&joining.home).await?;
        let key = initialize_home_store(
            &joining.home,
            &joining.data,
            StoreKeyCustodyChoice::File,
            &mut joining.stored,
        )
        .await?;
        drop(key);
        let node = joining.identity.did().to_owned();
        drop(joining);
        let abandoned = tempfile::Builder::new()
            .prefix(JOIN_STAGE)
            .tempdir_in(&home)?
            .keep();
        std::fs::write(abandoned.join("partial"), b"partial")?;
        let listen = "127.0.0.1:8844".parse()?;
        pairing_settings(listen).persist(&home)?;
        let resumed =
            JoiningHome::prepare(home.clone(), "joining".to_owned(), &account, &active).await?;
        assert_eq!(resumed.identity.did(), node);
        assert_eq!(std::fs::read(abandoned.join("partial"))?, b"partial");
        let live = resumed.data.join("existing");
        std::fs::write(&live, b"existing")?;
        let stage = tempfile::tempdir_in(&home)?;
        std::fs::create_dir(default_data_dir(stage.path()))?;
        assert!(publish_join(&home, stage.path(), listen).is_err());
        assert_eq!(std::fs::read(&live)?, b"existing");
        std::fs::remove_file(live)?;
        std::fs::write(default_data_dir(stage.path()).join("complete"), b"ready")?;
        publish_join(&home, stage.path(), listen)?;
        assert_eq!(std::fs::read(resumed.data.join("complete"))?, b"ready");
        assert!(!home.join(JOINING_MARKER_FILE_NAME).exists());
        assert!(gents_service::home_state::read_finished_init_config(&home)?.is_some());
        Ok(())
    }

    #[test]
    fn destination_marker_resumes_after_reservation_or_a_staged_identity() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let home = directory.path().join("joined");
        require_fresh_home(&home, "joining", "destination")?;
        std::fs::write(home.join(BOOTSTRAP_CONSUMED_FILE_NAME), b"")?;
        mark_init_pending(&home)?;
        let keys = gents_store::local::home::keys_dir(&home);
        std::fs::create_dir(&keys)?;
        std::fs::write(keys.join(".identity-key-staging-abcd"), b"partial")?;
        std::fs::write(
            home.join(gents_store::local::home::P2P_SECRET_KEY_FILE_NAME),
            [0_u8; 64],
        )?;
        std::fs::write(
            home.join(gents_store::local::home::P2P_SECRET_KEY_LOCK_FILE_NAME),
            b"",
        )?;
        std::fs::write(
            home.join(format!(
                "{}.0123456789abcdef0123456789abcdef.tmp",
                gents_store::local::home::P2P_SECRET_KEY_FILE_NAME
            )),
            [0_u8; 64],
        )?;
        require_fresh_home(&home, "joining", "destination")?;
        std::fs::write(
            home.join(gents_store::local::home::P2P_SECRET_KEY_FILE_NAME),
            [0_u8; 32],
        )?;
        assert!(require_fresh_home(&home, "joining", "destination").is_err());
        std::fs::write(
            home.join(gents_store::local::home::P2P_SECRET_KEY_FILE_NAME),
            [0_u8; 64],
        )?;
        assert!(require_fresh_home(&home, "joining", "different").is_err());
        std::fs::write(keys.join("unexpected"), b"unrelated")?;
        assert!(require_fresh_home(&home, "joining", "destination").is_err());
        Ok(())
    }
}
