#[cfg(feature = "http-server")]
pub mod rc8;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use aes_gcm::{
    aead::{Aead, KeyInit, Payload},
    Aes256Gcm, Key, Nonce,
};
use gents_protocol::operations::install_repair::{IncompatibleStore, IncompatibleStoreKind};
use nuclei::sync::{watch, Mutex};
use rand::TryRng as _;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::local::home::StoreLock;
use crate::local::store_key::StoreKey;

pub const CLIENT_JOURNAL_FILE_NAME: &str = "journal.enc";
pub const CLIENT_JOURNAL_FORMAT_VERSION: u32 = 1;

const MAGIC: &[u8; 8] = b"GENTSJRN";
const HEADER_LEN: usize = MAGIC.len() + std::mem::size_of::<u32>();
const NONCE_LEN: usize = 12;
const TAG_LEN: usize = 16;

#[derive(Debug, thiserror::Error)]
pub enum ClientJournalError {
    #[error("{0}")]
    Incompatible(#[from] IncompatibleStore),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error("encrypting the client journal")]
    Encrypt,
    #[error("decrypting the client journal")]
    Decrypt,
    #[error("the client journal is closed")]
    Closed,
    #[error("the client journal contains invalid state: {0}")]
    InvalidState(&'static str),
    #[error("client journal persistence task failed: {0}")]
    Task(String),
}

impl ClientJournalError {
    pub fn incompatible(&self) -> Option<&IncompatibleStore> {
        match self {
            Self::Incompatible(store) => Some(store),
            _ => None,
        }
    }
}

/// Inspects a client journal data directory without opening or mutating it.
/// Legacy embedded-DefraDB directories (`MANIFEST`, `CURRENT`, `data.lark`)
/// without `journal.enc` are refused cleanly and left untouched.
pub fn client_journal_incompatible_store_kind(
    data_path: &Path,
) -> std::io::Result<Option<IncompatibleStoreKind>> {
    if data_path.join("CURRENT").is_file() {
        return Ok(Some(IncompatibleStoreKind::LegacyRocksDb));
    }
    if data_path.join("data.lark").exists() {
        return Ok(Some(IncompatibleStoreKind::LegacyLark));
    }
    let journal_path = data_path.join(CLIENT_JOURNAL_FILE_NAME);
    if journal_path.is_file() {
        let mut file = std::fs::File::open(&journal_path)?;
        let mut header = [0_u8; HEADER_LEN];
        let read = file.read(&mut header)?;
        if read < HEADER_LEN || &header[..MAGIC.len()] != MAGIC {
            return Ok(Some(IncompatibleStoreKind::UnsupportedOrCorrupt));
        }
        let version = u32::from_be_bytes([header[8], header[9], header[10], header[11]]);
        return Ok(if version > CLIENT_JOURNAL_FORMAT_VERSION {
            Some(IncompatibleStoreKind::ForeignVersion)
        } else if version < CLIENT_JOURNAL_FORMAT_VERSION {
            Some(IncompatibleStoreKind::OtherVersionSchema)
        } else {
            None
        });
    }
    let manifest_path = data_path.join("MANIFEST");
    if manifest_path.is_file() {
        let mut manifest = std::fs::File::open(&manifest_path)?;
        let mut magic = [0_u8; 7];
        let read = manifest.read(&mut magic)?;
        if read == magic.len() && magic == *b"REGOMAN" {
            return Ok(Some(IncompatibleStoreKind::OtherVersionSchema));
        }
        return Ok(Some(IncompatibleStoreKind::UnsupportedOrCorrupt));
    }
    Ok(None)
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct JournalState {
    #[serde(default)]
    pub(crate) sequences: BTreeMap<String, i64>,
    #[serde(default)]
    pub(crate) authored: Vec<super::outbox::Record>,
    #[serde(default)]
    pub(crate) goals: BTreeMap<String, super::goal_delivery::Record>,
    #[serde(default)]
    pub(crate) publications: BTreeMap<String, super::records::publication::Record>,
}

impl JournalState {
    fn validate(&self, client_did: &str) -> Result<(), ClientJournalError> {
        let mut seen_ids = BTreeSet::new();
        let mut seen_ordinals = BTreeSet::new();
        for record in &self.authored {
            if record.client_did != client_did {
                return Err(ClientJournalError::InvalidState(
                    "authored submission belongs to another client",
                ));
            }
            if !seen_ids.insert((record.node_did.as_str(), record.submission_id.as_str())) {
                return Err(ClientJournalError::InvalidState(
                    "duplicate authored submission identity",
                ));
            }
            if !seen_ordinals.insert((record.node_did.as_str(), record.ordinal)) {
                return Err(ClientJournalError::InvalidState(
                    "duplicate authored submission ordinal",
                ));
            }
        }
        for (command_id, record) in &self.goals {
            if record.intent.command_id != *command_id
                || record.intent.client_did != client_did
                || record.decision() == super::goal_delivery::Decision::Refused
            {
                return Err(ClientJournalError::InvalidState(
                    "retained Goal caller binding is invalid",
                ));
            }
            if self.publications.contains_key(command_id) {
                return Err(ClientJournalError::InvalidState(
                    "retained submission identity is ambiguous",
                ));
            }
        }
        for (key, record) in &self.publications {
            if record.key() != *key || record.validate().is_err() {
                return Err(ClientJournalError::InvalidState(
                    "retained publication binding is invalid",
                ));
            }
        }
        Ok(())
    }
}

struct StoreInner {
    state: JournalState,
    closed: bool,
    lease: Option<StoreLock>,
}

/// Locked, AEAD-encrypted file-backed store for a desktop client's private
/// journal (`sequences`, `authored`, `goals`, `publications`).
pub struct ClientJournalStore {
    client_did: String,
    path: PathBuf,
    key: StoreKey,
    inner: Arc<Mutex<StoreInner>>,
    changes: watch::Sender<u64>,
}

impl std::fmt::Debug for ClientJournalStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientJournalStore")
            .field("client_did", &self.client_did)
            .field("path", &self.path)
            .finish()
    }
}

impl ClientJournalStore {
    pub async fn open(
        data_dir: &Path,
        client_did: impl Into<String>,
        key: StoreKey,
        lease: Option<StoreLock>,
    ) -> Result<Arc<Self>, ClientJournalError> {
        let client_did = client_did.into();
        if client_did.is_empty() {
            return Err(ClientJournalError::InvalidState(
                "client journal requires a non-empty client identity",
            ));
        }
        let data_dir = data_dir.to_path_buf();
        let path = data_dir.join(CLIENT_JOURNAL_FILE_NAME);
        let key_bytes = key.copy_bytes();
        let client = client_did.clone();
        let write_path = path.clone();
        let state =
            nuclei::task::spawn_blocking(move || -> Result<JournalState, ClientJournalError> {
                if let Some(kind) = client_journal_incompatible_store_kind(&data_dir)? {
                    return Err(IncompatibleStore {
                        kind,
                        data_path: data_dir,
                    }
                    .into());
                }
                match std::fs::read(&write_path) {
                    Ok(bytes) => decode_state(&bytes, &data_dir, &key_bytes, &client),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        std::fs::create_dir_all(&data_dir)?;
                        let state = JournalState::default();
                        let encoded = encode_state(&state, &key_bytes, &client)?;
                        persist_bytes_atomically(&write_path, &encoded)?;
                        Ok(state)
                    }
                    Err(error) => Err(error.into()),
                }
            })
            .join()
            .await
            .map_err(|error| ClientJournalError::Task(error.to_string()))??;
        let (changes, _) = watch::channel(0_u64);
        Ok(Arc::new(Self {
            client_did,
            path,
            key,
            inner: Arc::new(Mutex::new(StoreInner {
                state,
                closed: false,
                lease,
            })),
            changes,
        }))
    }

    /// Opens a real encrypted journal store in `data_dir` with a fresh key for
    /// tests that exercise production journal transitions without key custody.
    #[cfg(any(test, feature = "test-fixtures"))]
    pub async fn open_ephemeral(
        data_dir: &Path,
        client_did: impl Into<String>,
    ) -> Result<Arc<Self>, ClientJournalError> {
        let key = StoreKey::generate_for_test();
        Self::open(data_dir, client_did, key, None).await
    }

    pub fn client_did(&self) -> &str {
        &self.client_did
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.changes.subscribe()
    }

    pub async fn close(&self) {
        let mut inner = self.inner.lock().await;
        inner.closed = true;
        if let Some(lease) = &inner.lease {
            if let Err(error) = lease.declare_releasing() {
                tracing::warn!(
                    %error,
                    path = %self.path.display(),
                    "declaring client journal store release failed"
                );
            }
        }
    }

    pub(crate) async fn read<T>(
        &self,
        read: impl FnOnce(&JournalState) -> T,
    ) -> Result<T, ClientJournalError> {
        let inner = self.inner.lock().await;
        if inner.closed {
            return Err(ClientJournalError::Closed);
        }
        Ok(read(&inner.state))
    }

    pub(crate) async fn transact<T, E>(
        &self,
        edit: impl FnOnce(&mut JournalState) -> Result<(bool, T), E>,
    ) -> Result<T, E>
    where
        E: From<ClientJournalError>,
    {
        let mut inner = self.inner.lock().await;
        if inner.closed {
            return Err(ClientJournalError::Closed.into());
        }
        let mut next = inner.state.clone();
        let (changed, output) = edit(&mut next)?;
        if changed {
            let key_bytes = self.key.copy_bytes();
            let client = self.client_did.clone();
            let path = self.path.clone();
            let state_to_persist = next.clone();
            nuclei::task::spawn_blocking(move || -> Result<(), ClientJournalError> {
                let encoded = encode_state(&state_to_persist, &key_bytes, &client)?;
                persist_bytes_atomically(&path, &encoded)?;
                Ok(())
            })
            .join()
            .await
            .map_err(|error| ClientJournalError::Task(error.to_string()))??;
            inner.state = next;
            let revision = *self.changes.borrow() + 1;
            self.changes.send_replace(revision);
        }
        Ok(output)
    }
}

fn associated_data(version: u32, client_did: &str) -> Vec<u8> {
    let mut aad = Vec::with_capacity(HEADER_LEN + client_did.len());
    aad.extend_from_slice(MAGIC);
    aad.extend_from_slice(&version.to_be_bytes());
    aad.extend_from_slice(client_did.as_bytes());
    aad
}

fn encode_state(
    state: &JournalState,
    key_bytes: &[u8; 32],
    client_did: &str,
) -> Result<Vec<u8>, ClientJournalError> {
    let plaintext = Zeroizing::new(serde_json::to_vec(state)?);
    let key = Key::<Aes256Gcm>::try_from(key_bytes.as_slice())
        .map_err(|_| ClientJournalError::Encrypt)?;
    let cipher = Aes256Gcm::new(&key);
    let mut nonce_bytes = [0_u8; NONCE_LEN];
    rand::rngs::SysRng
        .try_fill_bytes(&mut nonce_bytes)
        .expect("OS CSPRNG unavailable");
    let nonce = Nonce::try_from(nonce_bytes.as_slice()).map_err(|_| ClientJournalError::Encrypt)?;
    let aad = associated_data(CLIENT_JOURNAL_FORMAT_VERSION, client_did);
    let ciphertext = cipher
        .encrypt(
            &nonce,
            Payload {
                msg: plaintext.as_slice(),
                aad: &aad,
            },
        )
        .map_err(|_| ClientJournalError::Encrypt)?;
    let mut encoded = Vec::with_capacity(HEADER_LEN + NONCE_LEN + ciphertext.len());
    encoded.extend_from_slice(MAGIC);
    encoded.extend_from_slice(&CLIENT_JOURNAL_FORMAT_VERSION.to_be_bytes());
    encoded.extend_from_slice(&nonce_bytes);
    encoded.extend_from_slice(&ciphertext);
    Ok(encoded)
}

fn decode_state(
    bytes: &[u8],
    data_path: &Path,
    key_bytes: &[u8; 32],
    client_did: &str,
) -> Result<JournalState, ClientJournalError> {
    if bytes.len() < HEADER_LEN || &bytes[..MAGIC.len()] != MAGIC {
        return Err(IncompatibleStore {
            kind: IncompatibleStoreKind::UnsupportedOrCorrupt,
            data_path: data_path.to_path_buf(),
        }
        .into());
    }
    let version = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    if version > CLIENT_JOURNAL_FORMAT_VERSION {
        return Err(IncompatibleStore {
            kind: IncompatibleStoreKind::ForeignVersion,
            data_path: data_path.to_path_buf(),
        }
        .into());
    }
    if version < CLIENT_JOURNAL_FORMAT_VERSION {
        return Err(IncompatibleStore {
            kind: IncompatibleStoreKind::OtherVersionSchema,
            data_path: data_path.to_path_buf(),
        }
        .into());
    }
    if bytes.len() < HEADER_LEN + NONCE_LEN + TAG_LEN {
        return Err(IncompatibleStore {
            kind: IncompatibleStoreKind::UnsupportedOrCorrupt,
            data_path: data_path.to_path_buf(),
        }
        .into());
    }
    let nonce_slice = &bytes[HEADER_LEN..HEADER_LEN + NONCE_LEN];
    let ciphertext = &bytes[HEADER_LEN + NONCE_LEN..];
    let key = Key::<Aes256Gcm>::try_from(key_bytes.as_slice())
        .map_err(|_| ClientJournalError::Decrypt)?;
    let cipher = Aes256Gcm::new(&key);
    let nonce = Nonce::try_from(nonce_slice).map_err(|_| ClientJournalError::Decrypt)?;
    let aad = associated_data(version, client_did);
    let plaintext = Zeroizing::new(
        cipher
            .decrypt(
                &nonce,
                Payload {
                    msg: ciphertext,
                    aad: &aad,
                },
            )
            .map_err(|_| ClientJournalError::Decrypt)?,
    );
    let state: JournalState = serde_json::from_slice(&plaintext)?;
    state.validate(client_did)?;
    Ok(state)
}

fn persist_bytes_atomically(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let mut staged = tempfile::NamedTempFile::new_in(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        staged
            .as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    staged.as_file_mut().write_all(bytes)?;
    staged.as_file().sync_all()?;
    staged.persist(path).map_err(|error| error.error)?;
    #[cfg(unix)]
    std::fs::File::open(parent)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[nuclei::test]
    async fn encrypted_journal_rejects_wrong_key_wrong_client_tampering_and_legacy_stores() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("node");
        let key = StoreKey::generate_for_test();
        let wrong_key = StoreKey::generate_for_test();
        let store = ClientJournalStore::open(&data, "did:key:client-a", key.clone_for_test(), None)
            .await
            .unwrap();
        store.close().await;
        assert!(data.join(CLIENT_JOURNAL_FILE_NAME).is_file());

        // Wrong key fails authentication.
        assert!(matches!(
            ClientJournalStore::open(&data, "did:key:client-a", wrong_key, None).await,
            Err(ClientJournalError::Decrypt)
        ));
        // Wrong client_did fails AAD authentication.
        assert!(matches!(
            ClientJournalStore::open(&data, "did:key:client-b", key.clone_for_test(), None).await,
            Err(ClientJournalError::Decrypt)
        ));
        // Tampering ciphertext fails authentication.
        let path = data.join(CLIENT_JOURNAL_FILE_NAME);
        let original = std::fs::read(&path).unwrap();
        let mut tampered = original.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0x01;
        std::fs::write(&path, &tampered).unwrap();
        assert!(matches!(
            ClientJournalStore::open(&data, "did:key:client-a", key.clone_for_test(), None).await,
            Err(ClientJournalError::Decrypt)
        ));
        // Foreign format version is refused as ForeignVersion without touching disk.
        let mut future = original.clone();
        future[8..12].copy_from_slice(&(CLIENT_JOURNAL_FORMAT_VERSION + 1).to_be_bytes());
        std::fs::write(&path, &future).unwrap();
        let err = ClientJournalStore::open(&data, "did:key:client-a", key.clone_for_test(), None)
            .await
            .unwrap_err();
        assert_eq!(
            err.incompatible().map(|store| store.kind),
            Some(IncompatibleStoreKind::ForeignVersion)
        );
        assert_eq!(std::fs::read(&path).unwrap(), future);

        // Legacy embedded-DefraDB Regolith directory without journal.enc is refused clearly and left untouched.
        let legacy = dir.path().join("legacy");
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("MANIFEST"), b"REGOMAN\x01legacy").unwrap();
        let err = ClientJournalStore::open(&legacy, "did:key:client-a", key, None)
            .await
            .unwrap_err();
        assert_eq!(
            err.incompatible().map(|store| store.kind),
            Some(IncompatibleStoreKind::OtherVersionSchema)
        );
        assert!(!legacy.join(CLIENT_JOURNAL_FILE_NAME).exists());
        assert_eq!(
            std::fs::read(legacy.join("MANIFEST")).unwrap(),
            b"REGOMAN\x01legacy"
        );
    }
}
