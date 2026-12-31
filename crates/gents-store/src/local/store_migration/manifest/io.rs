use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use nuclei::io::AsyncWriteExt;
use serde::Deserialize;

use super::{
    classify_contract_version, classify_lineage_rel, classify_manifest, ContractVersionRel,
    LegacyStoreManifest, LineageRel, MarkerAgreement, StorageBackendKind, StoreManifest,
    MIN_SUPPORTED_CONTRACT_VERSION,
};
use crate::local::store_migration::{
    sync_directory, ManifestState, Result, StoreMigrationError, STORAGE_BACKEND_REGOLITH,
    STORE_CONTRACT_VERSION, STORE_MANIFEST_FILE,
};

#[derive(Deserialize)]
struct ManifestHeader {
    contract_version: u32,
}

pub fn manifest_path(data: &Path) -> PathBuf {
    data.join(STORE_MANIFEST_FILE)
}

pub fn read_manifest(data: &Path) -> Result<Option<StoreManifest>> {
    let path = manifest_path(data);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(StoreMigrationError::ReadManifest { path, source }),
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|source| StoreMigrationError::InvalidManifest { path, source })
}

/// Peeks `contract_version` before strict decoding so future contracts fail closed.
pub fn read_versioned_manifest(data: &Path) -> Result<Option<LegacyStoreManifest>> {
    let path = manifest_path(data);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(StoreMigrationError::ReadManifest { path, source }),
    };
    let header: ManifestHeader =
        serde_json::from_slice(&bytes).map_err(|source| StoreMigrationError::InvalidManifest {
            path: path.clone(),
            source,
        })?;
    match classify_contract_version(
        header.contract_version,
        STORE_CONTRACT_VERSION,
        MIN_SUPPORTED_CONTRACT_VERSION,
    ) {
        ContractVersionRel::Current => {
            let strict: StoreManifest = serde_json::from_slice(&bytes).map_err(|source| {
                StoreMigrationError::InvalidManifest {
                    path: path.clone(),
                    source,
                }
            })?;
            let mut policy_ids = BTreeMap::new();
            policy_ids.insert("household".to_owned(), strict.policy_ids.household);
            policy_ids.insert(
                "client_journal".to_owned(),
                strict.policy_ids.client_journal,
            );
            policy_ids.insert(
                "tool_file_change".to_owned(),
                strict.policy_ids.tool_file_change,
            );
            Ok(Some(LegacyStoreManifest {
                contract_version: strict.contract_version,
                lineage: strict.lineage,
                storage_backend: strict.storage_backend,
                document_acp: strict.document_acp,
                policy_ids,
                schema_fingerprint: strict.schema_fingerprint,
                migrated_from: strict.migrated_from,
            }))
        }
        ContractVersionRel::OlderSupported => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|source| StoreMigrationError::InvalidManifest { path, source }),
        ContractVersionRel::ZeroInvalid | ContractVersionRel::NewerFuture => {
            Err(StoreMigrationError::UnsupportedManifestContract {
                path,
                contract_version: header.contract_version,
            })
        }
    }
}

pub fn write_manifest(data: &Path, manifest: &StoreManifest) -> Result<()> {
    let path = manifest_path(data);
    let staged = tempfile::NamedTempFile::new_in(data).map_err(|source| {
        StoreMigrationError::WriteManifest {
            path: path.clone(),
            source,
        }
    })?;
    serde_json::to_writer_pretty(staged.as_file(), manifest)?;
    staged
        .as_file()
        .sync_all()
        .map_err(|source| StoreMigrationError::WriteManifest {
            path: path.clone(),
            source,
        })?;
    staged.persist(&path)?;
    sync_directory(data)
}

pub async fn write_manifest_async(
    data: &Path,
    manifest: &StoreManifest,
    durability: storage::backends::DurabilityMode,
) -> Result<()> {
    let path = manifest_path(data);
    let staging = data.join(format!("{STORE_MANIFEST_FILE}.tmp"));
    let bytes = serde_json::to_vec_pretty(manifest)?;
    let mut file = nuclei::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&staging)
        .await
        .map_err(|source| StoreMigrationError::WriteManifest {
            path: staging.clone(),
            source,
        })?;
    file.write_all(&bytes)
        .await
        .map_err(|source| StoreMigrationError::WriteManifest {
            path: staging.clone(),
            source,
        })?;
    file.flush()
        .await
        .map_err(|source| StoreMigrationError::WriteManifest {
            path: staging.clone(),
            source,
        })?;
    if durability == storage::backends::DurabilityMode::Immediate {
        file.sync_all()
            .await
            .map_err(|source| StoreMigrationError::WriteManifest {
                path: staging.clone(),
                source,
            })?;
    }
    drop(file);
    nuclei::fs::rename(&staging, &path)
        .await
        .map_err(|source| StoreMigrationError::WriteManifest {
            path: path.clone(),
            source,
        })?;
    if durability == storage::backends::DurabilityMode::Immediate {
        let dir = data.to_path_buf();
        nuclei::task::spawn_blocking(move || sync_directory(&dir))
            .join()
            .await
            .map_err(|error| StoreMigrationError::Join(error.to_string()))??;
    }
    Ok(())
}

fn marker_agreement(
    observed_marker_lineage: Option<u64>,
    manifest_lineage: u64,
) -> MarkerAgreement {
    match observed_marker_lineage {
        None => MarkerAgreement::NoMarker,
        Some(marker) if marker == manifest_lineage => MarkerAgreement::MatchesManifest,
        Some(_) => MarkerAgreement::DisagreesWithManifest,
    }
}

pub fn inspect_manifest(
    data: &Path,
    current_lineage: u64,
    observed_marker_lineage: Option<u64>,
) -> Result<ManifestState> {
    let path = manifest_path(data);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ManifestState::Absent)
        }
        Err(source) => return Err(StoreMigrationError::ReadManifest { path, source }),
    };
    let Ok(header) = serde_json::from_slice::<ManifestHeader>(&bytes) else {
        return Ok(ManifestState::CorruptOrMismatched);
    };
    let contract_rel = classify_contract_version(
        header.contract_version,
        STORE_CONTRACT_VERSION,
        MIN_SUPPORTED_CONTRACT_VERSION,
    );
    match contract_rel {
        ContractVersionRel::NewerFuture => Ok(classify_manifest(
            contract_rel,
            false,
            StorageBackendKind::Regolith,
            LineageRel::Current,
            MarkerAgreement::NoMarker,
        )),
        ContractVersionRel::ZeroInvalid => Ok(classify_manifest(
            contract_rel,
            false,
            StorageBackendKind::Other,
            LineageRel::Current,
            MarkerAgreement::NoMarker,
        )),
        ContractVersionRel::OlderSupported => {
            let Ok(manifest) = serde_json::from_slice::<LegacyStoreManifest>(&bytes) else {
                return Ok(classify_manifest(
                    contract_rel,
                    false,
                    StorageBackendKind::Other,
                    LineageRel::Current,
                    MarkerAgreement::NoMarker,
                ));
            };
            let backend = if manifest.storage_backend == STORAGE_BACKEND_REGOLITH {
                StorageBackendKind::Regolith
            } else {
                StorageBackendKind::Other
            };
            Ok(classify_manifest(
                contract_rel,
                true,
                backend,
                classify_lineage_rel(manifest.lineage, current_lineage),
                marker_agreement(observed_marker_lineage, manifest.lineage),
            ))
        }
        ContractVersionRel::Current => {
            let Ok(manifest) = serde_json::from_slice::<StoreManifest>(&bytes) else {
                return Ok(classify_manifest(
                    contract_rel,
                    false,
                    StorageBackendKind::Other,
                    LineageRel::Current,
                    MarkerAgreement::NoMarker,
                ));
            };
            let backend = if manifest.storage_backend == STORAGE_BACKEND_REGOLITH {
                StorageBackendKind::Regolith
            } else {
                StorageBackendKind::Other
            };
            Ok(classify_manifest(
                contract_rel,
                true,
                backend,
                classify_lineage_rel(manifest.lineage, current_lineage),
                marker_agreement(observed_marker_lineage, manifest.lineage),
            ))
        }
    }
}
