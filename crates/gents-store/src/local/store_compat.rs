use std::path::{Path, PathBuf};

#[cfg(feature = "embedded-node")]
use futures::FutureExt as _;
use gents_protocol::operations::install_repair::{IncompatibleStore, IncompatibleStoreKind};
use sha2::{Digest as _, Sha256};

use crate::local::home::{
    default_data_dir, keys_dir, legacy_peer_key_in_home, read_init_config, HomeError,
};
#[cfg(feature = "embedded-node")]
use crate::local::storage_backend::incompatible_store;
use crate::local::storage_backend::incompatible_store_kind;
use crate::local::store_key::{home_key_file, StoreKeyError};

/// Written by a node that opened and validated its store with this build's
/// collections and policies. Its content is [`fingerprint`]; a
/// store whose stamp matches is not checked again.
pub const COMPATIBILITY_STAMP: &str = ".gents-store-compatibility";

/// What a read-only look at a home's store found. `Absent` is a home with no
/// store yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreCompatibility {
    Absent,
    Compatible,
    Refused(IncompatibleStore),
}

#[derive(Debug, thiserror::Error)]
pub enum StoreCompatibilityError {
    #[error("reading {}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error(fmt = gents_protocol::error_chain::held)]
    Home(#[from] HomeError),
    #[error(fmt = gents_protocol::error_chain::held)]
    Key(#[from] StoreKeyError),
    #[cfg(feature = "embedded-node")]
    #[error("opening a copy of {} to check it", path.display())]
    Open {
        path: PathBuf,
        #[source]
        source: Box<defra_node::Error>,
    },
    /// The store holds values of the custom CRDT type `name`, which this
    /// program does not register. The store is whole; the program that
    /// registers the type reads it.
    #[error(
        "{} holds values of the custom CRDT type '{name}', which this program does not \
         register; open it with the program that does",
        path.display()
    )]
    UnregisteredCrdt { path: PathBuf, name: String },
    #[error("checking a copy of {}", path.display())]
    Check {
        path: PathBuf,
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
}

impl StoreCompatibilityError {
    pub(crate) fn unregistered_crdt(error: &(dyn std::error::Error + 'static)) -> Option<String> {
        gents_protocol::error_chain::find_map_source(error, |cause| {
            match gents_protocol::error_chain::as_owner::<Self>(cause)? {
                Self::UnregisteredCrdt { name, .. } => Some(name.clone()),
                _ => None,
            }
        })
    }
}

/// The collections and access policies this build serves. Any change to them
/// changes the fingerprint, and the next start checks the store again.
pub fn fingerprint(ids: &gents_protocol::schemas::HomePolicyIds) -> String {
    use gents_protocol::schemas::BuiltInPolicy;
    let mut digest = Sha256::new();
    for policy in [
        BuiltInPolicy::Household,
        BuiltInPolicy::ClientJournal,
        BuiltInPolicy::ToolFileChange,
    ] {
        digest.update(ids.id(policy).as_bytes());
        digest.update([0]);
    }
    for collection in crate::schema::catalog::baseline(ids) {
        digest.update(collection.name.as_bytes());
        digest.update([0]);
        digest.update(ids.render(collection.sdl).as_bytes());
        digest.update([0]);
        digest.update(collection.expected_version.unwrap_or_default().as_bytes());
        digest.update([0]);
    }
    digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn stamp_path(data: &Path) -> PathBuf {
    data.join(COMPATIBILITY_STAMP)
}

pub(crate) fn stamped(data: &Path, ids: &gents_protocol::schemas::HomePolicyIds) -> bool {
    std::fs::read_to_string(stamp_path(data)).is_ok_and(|stamp| stamp.trim() == fingerprint(ids))
}

/// Records that this build opened and validated the store at `data`. Called
/// only by the owner holding the store's lock after its own checks passed.
pub fn record_compatible(
    data: &Path,
    ids: &gents_protocol::schemas::HomePolicyIds,
) -> std::io::Result<()> {
    use std::io::Write as _;
    let path = stamp_path(data);
    let staging = data.join(format!("{COMPATIBILITY_STAMP}.tmp"));
    let mut file = std::fs::File::create(&staging)?;
    file.write_all(fingerprint(ids).as_bytes())?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&staging, &path)?;
    #[cfg(unix)]
    std::fs::File::open(data)?.sync_all()?;
    Ok(())
}

fn refused(kind: IncompatibleStoreKind, data_path: PathBuf) -> StoreCompatibility {
    StoreCompatibility::Refused(IncompatibleStore { kind, data_path })
}

/// The verdict available from the store markers and key permissions alone.
/// A current backend needs further inspection, which status polling must avoid.
pub fn store_compatibility_from_files(
    home: &Path,
) -> Result<Option<StoreCompatibility>, StoreCompatibilityError> {
    if let Some(key) = insecure_key_file(home)? {
        return Ok(Some(refused(IncompatibleStoreKind::InsecureKey, key)));
    }
    let data = default_data_dir(home);
    if let Some(kind) = incompatible_store_kind(&data).map_err(|error| match error {
        crate::local::storage_backend::StorageBackendError::Io(source) => {
            StoreCompatibilityError::Io {
                path: data.clone(),
                source,
            }
        }
        error => StoreCompatibilityError::Check {
            path: data.clone(),
            source: Box::new(error),
        },
    })? {
        return Ok(Some(refused(kind, data)));
    }
    if !data.join("MANIFEST").is_file() {
        if let Some(key) = legacy_peer_key_file(home)? {
            return Ok(Some(refused(IncompatibleStoreKind::LegacyPeerKey, key)));
        }
        return Ok(Some(StoreCompatibility::Absent));
    }
    Ok(None)
}

/// Decides, without writing to `home`, whether this build can open its
/// store: the backend's own markers, the lineage marker, the encryption
/// record, the modes of its key files, then the collections' policies and
/// schema on a copy of the store taken outside the home. A store this build
/// already stamped is not copied. A copy that cannot be opened is returned as
/// an error: it does not show that the store is incompatible.
pub async fn check_home_store(home: &Path) -> Result<StoreCompatibility, StoreCompatibilityError> {
    if let Some(verdict) = store_compatibility_from_files(home)? {
        return Ok(verdict);
    }
    let data = default_data_dir(home);
    let io = |path: &Path| {
        let path = path.to_path_buf();
        move |source| StoreCompatibilityError::Io { path, source }
    };
    {
        use crate::local::store_migration::{inspect_store_refusal, StoreMigrationError};
        match inspect_store_refusal(&data, false) {
            Ok(None) => {}
            Ok(Some(kind)) => return Ok(refused(kind, data)),
            Err(StoreMigrationError::Io(source))
            | Err(StoreMigrationError::ReadManifest { source, .. }) => {
                return Err(io(&data)(source))
            }
            Err(_) => {
                return Ok(refused(IncompatibleStoreKind::UnsupportedOrCorrupt, data));
            }
        }
    }
    if let Some(key) = legacy_peer_key_file(home)? {
        return Ok(refused(IncompatibleStoreKind::LegacyPeerKey, key));
    }
    let ids = crate::local::document_acp::recorded_policy_ids(&data).map_err(|error| {
        StoreCompatibilityError::Check {
            path: data.clone(),
            source: Box::new(error),
        }
    })?;
    if stamped(&data, ids) {
        return Ok(StoreCompatibility::Compatible);
    }
    let Some(config) = read_init_config::<serde_json::Value, serde_json::Value>(home)? else {
        return Ok(StoreCompatibility::Compatible);
    };
    let Some(record) = config.store_encryption.as_ref() else {
        return Ok(refused(IncompatibleStoreKind::UnencryptedStore, data));
    };
    let key = match record.load(&home_key_file(home), &data) {
        Ok(key) => key,
        Err(error) => {
            return match error.incompatible() {
                Some(store) => Ok(StoreCompatibility::Refused(store.clone())),
                None => Err(error.into()),
            }
        }
    };
    #[cfg(feature = "embedded-node")]
    {
        Ok(match check_copy(&data, &key, ids).await? {
            None => StoreCompatibility::Compatible,
            Some(kind) => refused(kind, data),
        })
    }
    #[cfg(not(feature = "embedded-node"))]
    {
        let _ = key;
        Ok(StoreCompatibility::Compatible)
    }
}

/// Opens a copy of the store at `data`, taken outside its home, and asks the
/// owners of the collection bindings and the schema whether this build can
/// open it. The store itself is never opened.
#[cfg(feature = "embedded-node")]
pub(crate) async fn check_copy(
    data: &Path,
    key: &crate::local::store_key::StoreKey,
    ids: &gents_protocol::schemas::HomePolicyIds,
) -> Result<Option<IncompatibleStoreKind>, StoreCompatibilityError> {
    let data = data.to_path_buf();
    let io = |path: &Path| {
        let path = path.to_path_buf();
        move |source| StoreCompatibilityError::Io { path, source }
    };
    let copy = tempfile::Builder::new()
        .prefix("gents-store-check-")
        .tempdir()
        .map_err(io(&std::env::temp_dir()))?;
    let copied = copy.path().join("data");
    let (from, to) = (data.clone(), copied.clone());
    let skipped = crate::local::document_acp::vera_dir(&data);
    nuclei::task::spawn_blocking(move || copy_tree(&from, &to, &skipped))
        .join()
        .await
        .map_err(|source| StoreCompatibilityError::Check {
            path: data.clone(),
            source: Box::new(std::io::Error::other(source.to_string())),
        })?
        .map_err(io(&data))?;
    crate::local::backend_protection::with_default_pool_held(
        async {
            let opened = |source| StoreCompatibilityError::Open {
                path: data.clone(),
                source: Box::new(source),
            };
            let node = crate::local::backend_protection::configure_temporary_node(
                crate::local::store_key::persistent_builder(
                    &copied,
                    key,
                    crate::local::storage_backend::StoreMemory::SERVER,
                )?,
                "defra-temp-compat",
            )
            .build()
            .await
            .map_err(|source| {
                match crate::local::crdt_extension::unregistered_stored_crdt(&source) {
                    // The copy holds values of a type this build lacks; the store itself
                    // is whole (Lean `CustomCrdts.a_store_needing_an_unregistered_type_is_refused`).
                    Some(name) => StoreCompatibilityError::UnregisteredCrdt {
                        path: data.clone(),
                        name,
                    },
                    None => opened(source),
                }
            })?;
            let verdict = match crate::local::backend_protection::validate_policy_binding(&node, ids)
                .await
            {
                Err(crate::local::backend_protection::BackendProtectionError::InvalidBinding) => {
                    Ok(Some(IncompatibleStoreKind::OtherVersionSchema))
                }
                Err(error) => Err(StoreCompatibilityError::Check {
                    path: data.clone(),
                    source: Box::new(error),
                }),
                Ok(()) => match crate::schema::catalog::validate_existing_schema(&node, ids).await {
                    Ok(()) => Ok(None),
                    Err(source) => match incompatible_store(&source, &data) {
                        Some(store) => Ok(Some(store.kind)),
                        None => Err(StoreCompatibilityError::Check {
                            path: data.clone(),
                            source: Box::new(source),
                        }),
                    },
                },
            };
            if let Err(error) = node.shutdown().await {
                tracing::debug!(error = %gents_protocol::error_chain::ErrorChain(&error), "closing the store check's copy");
            }
            drop(copy);
            verdict
        }
        .boxed(),
        |source| StoreCompatibilityError::Check {
            path: data.clone(),
            source: Box::new(std::io::Error::other(source.to_string())),
        },
        |source| StoreCompatibilityError::Check {
            path: data.clone(),
            source: Box::new(std::io::Error::other(source.to_string())),
        },
    )
    .await
}

fn legacy_peer_key_file(home: &Path) -> Result<Option<PathBuf>, StoreCompatibilityError> {
    legacy_peer_key_in_home(home).map_err(|source| StoreCompatibilityError::Io {
        path: home.to_path_buf(),
        source,
    })
}

/// A key file in the home's key folder that other users can read: a node
/// refuses to load one, and the user restores its mode.
fn insecure_key_file(home: &Path) -> Result<Option<PathBuf>, StoreCompatibilityError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let keys = keys_dir(home);
        let entries = match std::fs::read_dir(&keys) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(source) => return Err(StoreCompatibilityError::Io { path: keys, source }),
        };
        let mut found: Vec<PathBuf> = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|source| StoreCompatibilityError::Io {
                path: keys.clone(),
                source,
            })?;
            let metadata = entry
                .metadata()
                .map_err(|source| StoreCompatibilityError::Io {
                    path: entry.path(),
                    source,
                })?;
            if metadata.is_file() && metadata.permissions().mode() & 0o077 != 0 {
                found.push(entry.path());
            }
        }
        found.sort();
        Ok(found.into_iter().next())
    }
    #[cfg(not(unix))]
    {
        let _ = home;
        Ok(None)
    }
}

/// `skipped` is the embedded Vera node's directory: the copy is opened to
/// read collection bindings and schema only, which never reach it.
#[cfg(feature = "embedded-node")]
fn copy_tree(from: &Path, to: &Path, skipped: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        if entry.path() == skipped {
            continue;
        }
        let kind = entry.file_type()?;
        let target = to.join(entry.file_name());
        if kind.is_dir() {
            copy_tree(&entry.path(), &target, skipped)?;
        } else if kind.is_file() {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}
