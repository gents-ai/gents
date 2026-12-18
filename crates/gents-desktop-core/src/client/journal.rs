use std::sync::Arc;

use anyhow::Result;
use gents_store::client_journal::paths::DesktopPaths;
use gents_store::client_journal::principal_identity::PrincipalIdentity;
use gents_store::client_journal::store::{ClientJournalError, ClientJournalStore};

pub mod keys;

pub const CLIENT_START_STALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

#[derive(Clone, Debug, Default)]
pub struct JournalOptions {
    pub store_key_custody: gents_store::local::store_key::StoreKeyCustodyChoice,
    pub store_key_provider: Option<Arc<dyn ClientStoreKeyProvider>>,
}

/// Only a trusted native host may supply store keys. It must bind its lookup
/// to this exact custody record. Native custody remains the durable owner;
/// a host cache must never be the only copy. Keys never enter product messages or logs.
#[async_trait::async_trait]
pub trait ClientStoreKeyProvider: std::fmt::Debug + Send + Sync {
    /// Bootstrap invokes creation only while holding the store lock, after
    /// preparing new custody for a home without metadata or an existing store.
    /// Retained stores and pending upgrades always use `load`.
    async fn create(
        &self,
        record: &gents_store::local::store_key::StoreEncryption,
        key_file: &std::path::Path,
        data_path: &std::path::Path,
    ) -> Result<gents_store::local::store_key::StoreKey>;

    async fn load(
        &self,
        record: &gents_store::local::store_key::StoreEncryption,
        key_file: &std::path::Path,
        data_path: &std::path::Path,
    ) -> Result<gents_store::local::store_key::StoreKey>;
}

#[derive(Debug, thiserror::Error)]
pub enum JournalError {
    #[error("preparing the encrypted client journal")]
    Prepare(#[source] anyhow::Error),
    #[error(transparent)]
    Store(#[from] ClientJournalError),
}

pub struct ClientJournal {
    paths: DesktopPaths,
    identity: PrincipalIdentity,
    store: Arc<ClientJournalStore>,
    store_release: gents_store::local::home::StoreRelease,
}

impl ClientJournal {
    pub async fn open(
        paths: DesktopPaths,
        options: JournalOptions,
    ) -> std::result::Result<Arc<Self>, JournalError> {
        let prepared: Result<_> = async {
            paths.ensure_root_dirs().await?;
            let owned = paths.clone();
            nuclei::task::spawn_blocking(move || -> Result<()> {
                if let Some(kind) =
                    gents_store::client_journal::store::client_journal_incompatible_store_kind(
                        owned.node_data_dir(),
                    )?
                {
                    return Err(
                        gents_protocol::operations::install_repair::IncompatibleStore {
                            kind,
                            data_path: owned.node_data_dir().to_path_buf(),
                        }
                        .into(),
                    );
                }
                Ok(())
            })
            .await?;
            let lease = gents_store::local::home::acquire_store(
                paths.root(),
                paths.node_data_dir(),
                CLIENT_START_STALL_TIMEOUT,
            )
            .await?;
            let key = keys::open_or_create_client_store_key(&paths, &options).await?;
            let identity = PrincipalIdentity::load_or_create(&paths).await?;
            Ok((lease, identity, key))
        }
        .await;
        let (lease, identity, key) = prepared.map_err(JournalError::Prepare)?;
        let store_release = lease.release_notice();
        let store =
            ClientJournalStore::open(paths.node_data_dir(), identity.did(), key, Some(lease))
                .await?;
        Ok(Arc::new(Self {
            paths,
            identity,
            store,
            store_release,
        }))
    }

    pub fn paths(&self) -> &DesktopPaths {
        &self.paths
    }
    pub fn identity(&self) -> &PrincipalIdentity {
        &self.identity
    }
    pub fn store(&self) -> &Arc<ClientJournalStore> {
        &self.store
    }

    pub fn store_release(&self) -> gents_store::local::home::StoreRelease {
        self.store_release.clone()
    }

    pub async fn shutdown(&self) -> std::result::Result<(), JournalError> {
        self.store.close().await;
        Ok(())
    }
}

#[cfg(test)]
mod native;
