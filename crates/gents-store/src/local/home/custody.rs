use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::{
    read_init_config, HOME_NODE_KEY_FILE_NAME, KEYCHAIN_IDENTITY_BACKEND,
    SYSTEM_KEYCHAIN_IDENTITY_BACKEND,
};
use crate::identity::{IdentityError, KeyIdentity};

/// The custody an initialized home records, as its `init.json` names it.
pub struct RecordedCustody<'a> {
    pub node_did: &'a str,
    pub key_path: Option<&'a str>,
    pub identity_backend: Option<&'a str>,
    pub keychain_label: Option<&'a str>,
    pub secure_enclave_label: Option<&'a str>,
}

/// Why a home's recorded node identity could not be loaded. Only
/// [`Self::NoHomeNode`] says the home legitimately holds no node; every other
/// variant leaves an identity the home records unloadable, which a caller that
/// needs one must refuse rather than treat as absent.
#[derive(Debug, thiserror::Error)]
pub enum HomeNodeIdentityError {
    #[error("home {} holds no node identity", .home.display())]
    NoHomeNode { home: PathBuf },
    #[error("reading the node identity {} records", .home.display())]
    ReadInitConfig {
        home: PathBuf,
        #[source]
        source: super::HomeError,
    },
    #[error("initialized home {} has no node DID", .home.display())]
    NoNodeDid { home: PathBuf },
    #[error("initialized home node DID {did} requires identity key {} to already exist", .path.display())]
    KeyMissing { did: String, path: PathBuf },
    #[error("loading identity key {}", .path.display())]
    LoadKey {
        path: PathBuf,
        #[source]
        source: Box<IdentityError>,
    },
    #[error("initialized home {} uses {backend} but has no keychain_label", .home.display())]
    KeychainLabelMissing { home: PathBuf, backend: String },
    #[error("loading {backend} identity {label}")]
    LoadKeychain {
        backend: String,
        label: String,
        #[source]
        source: Box<IdentityError>,
    },
    #[error("initialized home {} uses macos-secure-enclave but has no secure_enclave_label", .home.display())]
    SecureEnclaveLabelMissing { home: PathBuf },
    #[error("loading macOS Secure Enclave identity {label}")]
    LoadSecureEnclave {
        label: String,
        #[source]
        source: Box<IdentityError>,
    },
    #[error("initialized home {} has no key_path and unsupported identity_backend {backend:?}", .home.display())]
    UnsupportedBackend { home: PathBuf, backend: String },
    #[error("initialized home node DID {did} does not match loaded identity DID {loaded}")]
    DidMismatch { did: String, loaded: String },
}

type Result<T, E = HomeNodeIdentityError> = std::result::Result<T, E>;

/// The node identity a home records, loaded through the custody its `init.json`
/// names: a key file, the macOS Keychain, or the Secure Enclave. A home opened
/// without an `init.json` — a trial or embedded home — holds its key at
/// [`HOME_NODE_KEY_FILE_NAME`].
pub fn load_home_node_identity(home: &Path) -> Result<Arc<dyn crate::identity::NodeIdentity>> {
    let config =
        read_init_config::<serde_json::Value, serde_json::Value>(home).map_err(|source| {
            HomeNodeIdentityError::ReadInitConfig {
                home: home.to_path_buf(),
                source,
            }
        })?;
    let Some(config) = config else {
        let key_path = home.join(HOME_NODE_KEY_FILE_NAME);
        return if key_path.exists() {
            Ok(Arc::new(
                KeyIdentity::load_existing(&key_path, None).map_err(|source| {
                    HomeNodeIdentityError::LoadKey {
                        path: key_path.clone(),
                        source: Box::new(source),
                    }
                })?,
            ))
        } else {
            Err(HomeNodeIdentityError::NoHomeNode {
                home: home.to_path_buf(),
            })
        };
    };
    load_recorded_home_identity(
        home,
        RecordedCustody {
            node_did: &config.node_did,
            key_path: config.key_path.as_deref(),
            identity_backend: config.identity_backend.as_deref(),
            keychain_label: config.keychain_label.as_deref(),
            secure_enclave_label: config.secure_enclave_label.as_deref(),
        },
    )
}

/// [`load_home_node_identity`] for a caller that already read the home's
/// `init.json`, which every embedded-node entry point does before serving it.
pub fn load_recorded_home_identity(
    home: &Path,
    custody: RecordedCustody<'_>,
) -> Result<Arc<dyn crate::identity::NodeIdentity>> {
    let RecordedCustody {
        node_did,
        key_path,
        identity_backend,
        keychain_label,
        secure_enclave_label,
    } = custody;
    let expected_did = node_did.trim();
    if expected_did.is_empty() {
        return Err(HomeNodeIdentityError::NoNodeDid {
            home: home.to_path_buf(),
        });
    }
    let identity: Arc<dyn crate::identity::NodeIdentity> =
        if let Some(key_path) = key_path.map(str::trim).filter(|value| !value.is_empty()) {
            let key_path = PathBuf::from(key_path);
            if !key_path.exists() {
                return Err(HomeNodeIdentityError::KeyMissing {
                    did: expected_did.to_owned(),
                    path: key_path,
                });
            }
            Arc::new(
                KeyIdentity::load_existing(&key_path, None).map_err(|source| {
                    HomeNodeIdentityError::LoadKey {
                        path: key_path.clone(),
                        source: Box::new(source),
                    }
                })?,
            )
        } else {
            match identity_backend
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                Some(backend)
                    if backend == KEYCHAIN_IDENTITY_BACKEND
                        || backend == SYSTEM_KEYCHAIN_IDENTITY_BACKEND =>
                {
                    let label = keychain_label
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                        .ok_or_else(|| HomeNodeIdentityError::KeychainLabelMissing {
                            home: home.to_path_buf(),
                            backend: backend.to_owned(),
                        })?;
                    let loaded = match backend {
                        SYSTEM_KEYCHAIN_IDENTITY_BACKEND => {
                            crate::identity::load_macos_system_keychain_identity(label, None)
                        }
                        _ => crate::identity::load_macos_keychain_identity(label, None),
                    };
                    Arc::new(
                        loaded.map_err(|source| HomeNodeIdentityError::LoadKeychain {
                            backend: backend.to_owned(),
                            label: label.to_owned(),
                            source: Box::new(source),
                        })?,
                    )
                }
                Some("macos-secure-enclave") => {
                    let label = secure_enclave_label
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                        .ok_or_else(|| HomeNodeIdentityError::SecureEnclaveLabelMissing {
                            home: home.to_path_buf(),
                        })?;
                    Arc::new(
                        crate::identity::load_macos_secure_enclave_identity(label, None).map_err(
                            |source| HomeNodeIdentityError::LoadSecureEnclave {
                                label: label.to_owned(),
                                source: Box::new(source),
                            },
                        )?,
                    )
                }
                backend => {
                    return Err(HomeNodeIdentityError::UnsupportedBackend {
                        home: home.to_path_buf(),
                        backend: backend.unwrap_or_default().to_owned(),
                    })
                }
            }
        };
    let loaded = identity.did();
    if loaded != expected_did {
        return Err(HomeNodeIdentityError::DidMismatch {
            did: expected_did.to_owned(),
            loaded: loaded.to_owned(),
        });
    }
    Ok(identity)
}
