use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{ensure, Context, Result};
use gents_protocol::enrollment::EnrollmentRequestRecord;
use gents_store::identity::NodeIdentity;
use gents_store::local::backend_protection::{FreshBackendStore, ProtectedBackendStore};
use gents_store::local::document_acp::{
    recorded_device_group, recorded_shared_device_part, DevicePart, DocumentAcp, Pairing,
};
use gents_store::local::home::{
    acquire_store_at, wait_for_engine_release, StoreLock, BOOTSTRAP_CONSUMED_FILE_NAME,
    STORE_RELEASE_WAIT,
};
use gents_store::local::store_key::{home_key_file, StoreKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::super::{clear_init_pending, reserve_fresh_bootstrap};
use super::{JoinedSharedHome, StoredInitConfig};

const RECORD: &str = "pairing-install.json";
const READY: &str = ".pairing-backup-ready";

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Install {
    account: identity::Did,
    invite_digest: String,
    device: String,
    name: String,
    request_id: String,
    request_digest: String,
}

impl Install {
    pub(super) async fn load(
        home: &Path,
        account: &identity::Did,
        invitation: &str,
        name: &str,
    ) -> Result<Option<Self>> {
        let bytes = match tokio::fs::read(home.join(RECORD)).await {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).context("reading the backup installation record"),
        };
        let record: Self =
            serde_json::from_slice(&bytes).context("decoding the backup installation record")?;
        ensure!(
            record.account == *account
                && record.name == name
                && record.invite_digest == digest(invitation),
            "This backup was initialized for a different request, account, or device name."
        );
        Ok(Some(record))
    }

    pub(super) async fn record(
        previous: Option<Self>,
        home: &Path,
        account: &identity::Did,
        invitation: &str,
        name: &str,
        request: &EnrollmentRequestRecord,
    ) -> Result<Self> {
        let record = match previous {
            Some(record) => {
                ensure!(
                    record.device == request.candidate_did
                        && record.request_id == request.request_id
                        && record.request_digest == request.request_digest,
                    "The signed pairing request changed during backup installation."
                );
                record
            }
            None => {
                ensure!(
                    !home.join(BOOTSTRAP_CONSUMED_FILE_NAME).try_exists()?,
                    "This home has a previous installation that must be recovered first."
                );
                let record = Self {
                    account: account.clone(),
                    invite_digest: digest(invitation),
                    device: request.candidate_did.clone(),
                    name: name.to_owned(),
                    request_id: request.request_id.clone(),
                    request_digest: request.request_digest.clone(),
                };
                gents_service::native_service::atomic_write(
                    &home.join(RECORD),
                    &serde_json::to_vec(&record)?,
                )?;
                sync_directory(home)?;
                record
            }
        };
        if !home.join(BOOTSTRAP_CONSUMED_FILE_NAME).try_exists()? {
            reserve_fresh_bootstrap(home).await?;
        }
        Ok(record)
    }

    pub(super) async fn resume_ready(
        &self,
        home: &Path,
        data: &Path,
        lock: &StoreLock,
        stored: &StoredInitConfig,
        node: &Arc<dyn NodeIdentity>,
    ) -> Result<Option<JoinedSharedHome>> {
        ensure!(
            self.device == stored.node_did
                && self.device == node.did()
                && stored.document_acp == DocumentAcp::Vera,
            "The stored backup identity does not match its pairing request."
        );
        let ready = home.join(READY);
        let installed = tokio::fs::read_dir(data)
            .await?
            .next_entry()
            .await?
            .is_some();
        if !installed && !ready.try_exists()? {
            return Ok(None);
        }
        let source = if installed { data } else { &ready };
        let custody = stored
            .store_encryption
            .as_ref()
            .context("The paired backup has no recorded store key.")?;
        // A complete store already has a key. Never replace it during recovery.
        let key = custody.load(&home_key_file(home), source)?;
        if installed {
            self.verify_ready(source, lock, &key, node).await?;
        } else {
            let stage_lock = acquire_store_at(home, source, STORE_RELEASE_WAIT).await?;
            self.verify_ready(source, &stage_lock, &key, node).await?;
            wait_for_engine_release(source).await?;
            drop(stage_lock);
            publish(home, data)?;
        }
        Ok(Some(self.finish(home)?))
    }

    pub(super) async fn build(
        &self,
        home: &Path,
        data: &Path,
        key: &StoreKey,
        node: &Arc<dyn NodeIdentity>,
        pairing: Pairing,
    ) -> Result<JoinedSharedHome> {
        ensure!(
            self.device == node.did() && pairing.account() == &self.account,
            "The backup is outside the original pairing scope."
        );
        let scratch = tempfile::Builder::new()
            .prefix(".pairing-build-")
            .tempdir_in(home)?;
        let staged = scratch.path().join("store");
        tokio::fs::create_dir(&staged).await?;
        let stage_lock = acquire_store_at(scratch.path(), &staged, STORE_RELEASE_WAIT).await?;
        FreshBackendStore::observe(&staged, &stage_lock)
            .await?
            .initialize_paired(key, node, pairing)
            .await?;
        wait_for_engine_release(&staged).await?;
        drop(stage_lock);
        let ready = home.join(READY);
        ensure!(
            !ready.try_exists()?,
            "A prepared backup is already present."
        );
        // The protected store and its node are closed before either rename.
        std::fs::rename(&staged, &ready)?;
        sync_directory(scratch.path())?;
        sync_directory(home)?;
        publish(home, data)?;
        self.finish(home)
    }

    async fn verify_ready(
        &self,
        data: &Path,
        lock: &StoreLock,
        key: &StoreKey,
        node: &Arc<dyn NodeIdentity>,
    ) -> Result<()> {
        ensure!(
            recorded_shared_device_part(data)? == Some(DevicePart::Backup)
                && recorded_device_group(data)?.is_some_and(|(account, _)| account == self.account),
            "The prepared store does not belong to this account's backup."
        );
        ProtectedBackendStore::open(data, key, lock)
            .await?
            .preflight_with_account(key, node, DocumentAcp::Vera, Some(&self.account))
            .await?;
        Ok(())
    }

    fn finish(&self, home: &Path) -> Result<JoinedSharedHome> {
        clear_init_pending(home)?;
        sync_directory(home)?;
        Ok(JoinedSharedHome {
            home: PathBuf::from(home),
            account: self.account.to_string(),
            node_did: self.device.clone(),
            request_id: self.request_id.clone(),
            role: "backup",
        })
    }
}

fn publish(home: &Path, data: &Path) -> Result<()> {
    // Remove only an empty destination. The caller holds the final store
    // lock, and a retry can recreate the empty directory after a crash.
    std::fs::remove_dir(data)?;
    std::fs::rename(home.join(READY), data)?;
    sync_directory(home)
}

fn digest(invitation: &str) -> String {
    format!("{:x}", Sha256::digest(invitation.as_bytes()))
}

fn sync_directory(directory: &Path) -> Result<()> {
    #[cfg(unix)]
    std::fs::File::open(directory)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = directory;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publication_does_not_replace_existing_data() -> Result<()> {
        let home = tempfile::tempdir()?;
        let data = home.path().join("data");
        let ready = home.path().join(READY);
        std::fs::create_dir(&data)?;
        std::fs::write(data.join("owned"), b"existing data")?;
        std::fs::create_dir(&ready)?;
        std::fs::write(ready.join("staged"), b"closed backup")?;

        assert!(publish(home.path(), &data).is_err());
        assert_eq!(std::fs::read(data.join("owned"))?, b"existing data");
        assert_eq!(std::fs::read(ready.join("staged"))?, b"closed backup");
        Ok(())
    }

    #[test]
    fn prepared_backup_can_publish_after_interrupted_directory_replacement() -> Result<()> {
        let home = tempfile::tempdir()?;
        let data = home.path().join("data");
        let ready = home.path().join(READY);
        std::fs::create_dir(&ready)?;
        std::fs::write(ready.join("staged"), b"closed backup")?;
        // The next init acquires the target lock and recreates the empty
        // directory if the previous process stopped between remove and rename.
        std::fs::create_dir(&data)?;

        publish(home.path(), &data)?;
        assert_eq!(std::fs::read(data.join("staged"))?, b"closed backup");
        assert!(!ready.try_exists()?);
        Ok(())
    }
}
