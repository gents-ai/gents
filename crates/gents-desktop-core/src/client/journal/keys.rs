use anyhow::{Context, Result};
use gents_store::client_journal::paths::DesktopPaths;
use gents_store::client_journal::store::client_journal_incompatible_store_kind;

pub(super) async fn open_or_create_client_store_key(
    paths: &DesktopPaths,
    options: &super::JournalOptions,
) -> Result<gents_store::local::store_key::StoreKey> {
    use gents_protocol::operations::install_repair::{IncompatibleStore, IncompatibleStoreKind};
    use gents_store::local::store_key::{upgrade, StoreEncryption};
    let choice = options.store_key_custody;
    let record = read_client_store_record(paths).await?;
    let data = paths.node_data_dir().to_owned();
    let (pending, incompatible) = nuclei::task::spawn_blocking(move || -> Result<_> {
        let pending = upgrade::pending_record(&data)?;
        let incompatible = client_journal_incompatible_store_kind(&data)?;
        Ok((pending, incompatible))
    })
    .await?;
    if let (Some(record), Some(pending)) = (&record, &pending) {
        anyhow::ensure!(
            record == pending,
            "client encryption metadata does not match its pending upgrade"
        );
    }
    if let Some(kind) = incompatible {
        return Err(IncompatibleStore {
            kind,
            data_path: paths.node_data_dir().to_path_buf(),
        }
        .into());
    }
    if pending.is_some() || (record.is_none() && paths.journal_path().exists()) {
        return Err(IncompatibleStore {
            kind: IncompatibleStoreKind::UnencryptedStore,
            data_path: paths.node_data_dir().to_path_buf(),
        }
        .into());
    }
    let record = match record {
        Some(record) => record,
        None => {
            let owned = paths.clone();
            let record = nuclei::task::spawn_blocking(move || {
                let record = StoreEncryption::prepare(
                    choice,
                    owned.store_key_path(),
                    owned.node_data_dir(),
                )?;
                write_client_store_record(&owned, &record)?;
                Ok::<_, anyhow::Error>(record)
            })
            .await?;
            return match &options.store_key_provider {
                Some(provider) => {
                    provider
                        .create(&record, paths.store_key_path(), paths.node_data_dir())
                        .await
                }
                None => {
                    let owned = paths.clone();
                    Ok(nuclei::task::spawn_blocking(move || {
                        record.initialize(owned.store_key_path(), owned.node_data_dir())
                    })
                    .await?)
                }
            };
        }
    };
    client_store_key(
        options,
        &record,
        paths.store_key_path(),
        paths.node_data_dir(),
    )
    .await
}

/// Whether the client store has data but its key is gone. Never creates a key.
pub async fn client_store_key_missing(paths: &DesktopPaths) -> Result<bool> {
    use gents_protocol::operations::install_repair::IncompatibleStoreKind;
    use gents_store::local::store_key::StoreKeyError;
    let Some(record) = read_client_store_record(paths).await? else {
        return Ok(false);
    };
    let has_store = nuclei::fs::try_exists(paths.journal_path()).await?
        || nuclei::fs::try_exists(paths.node_data_dir().join("MANIFEST")).await?;
    if !has_store {
        return Ok(false);
    }
    let key_file = paths.store_key_path().to_path_buf();
    let data_path = paths.node_data_dir().to_path_buf();
    match nuclei::task::spawn_blocking(move || record.load(&key_file, &data_path)).await {
        Ok(_) => Ok(false),
        Err(StoreKeyError::Incompatible(store))
            if store.kind == IncompatibleStoreKind::MissingStoreKey =>
        {
            Ok(true)
        }
        Err(error) => Err(error).context("reading the client store key"),
    }
}

/// Whether the client store was written by another Gents version whose format
/// this build cannot take (including legacy embedded-DefraDB `MANIFEST` client
/// journals). A held store, a newer version's store, a missing key and an I/O
/// failure are never reported as one: each keeps its own outcome.
pub async fn client_store_from_other_version(paths: &DesktopPaths) -> Result<bool> {
    use gents_protocol::operations::install_repair::IncompatibleStoreKind;
    let data_path = paths.node_data_dir().to_path_buf();
    let inspect_path = data_path.clone();
    let kind =
        nuclei::task::spawn_blocking(move || client_journal_incompatible_store_kind(&inspect_path))
            .await?;
    if kind == Some(IncompatibleStoreKind::ForeignVersion) {
        return Ok(false);
    }
    let has_journal = nuclei::fs::try_exists(paths.journal_path()).await?;
    let has_legacy = kind == Some(IncompatibleStoreKind::OtherVersionSchema);
    if !has_journal && !has_legacy {
        return Ok(false);
    }
    let _store_lock = match gents_store::local::home::lock_store(paths.root(), &data_path) {
        Ok(lock) => lock,
        Err(error) if error.lock_held().is_some() => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    let record = read_client_store_record(paths).await?;
    if let Some(record) = &record {
        use gents_store::local::store_key::StoreKeyError;
        let record = record.clone();
        let key_file = paths.store_key_path().to_path_buf();
        let key_data_path = data_path.clone();
        match nuclei::task::spawn_blocking(move || record.load(&key_file, &key_data_path)).await {
            Ok(_) => {}
            Err(StoreKeyError::Incompatible(store))
                if store.kind == IncompatibleStoreKind::MissingStoreKey =>
            {
                return Ok(false);
            }
            Err(error) => return Err(error).context("reading the client store key"),
        }
    }
    if has_legacy {
        return Ok(true);
    }
    match record {
        None => Ok(true),
        Some(_) => {
            let pending = nuclei::task::spawn_blocking(move || {
                gents_store::local::store_key::upgrade::pending_record(&data_path)
            })
            .await?;
            Ok(pending.is_some())
        }
    }
}

async fn read_client_store_record(
    paths: &DesktopPaths,
) -> Result<Option<gents_store::local::store_key::StoreEncryption>> {
    let record_path = paths.store_encryption_path();
    match nuclei::fs::read(record_path).await {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .with_context(|| format!("decoding {}", record_path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("reading {}", record_path.display())),
    }
}

async fn client_store_key(
    options: &super::JournalOptions,
    record: &gents_store::local::store_key::StoreEncryption,
    key_file: &std::path::Path,
    data_path: &std::path::Path,
) -> Result<gents_store::local::store_key::StoreKey> {
    if let Some(provider) = &options.store_key_provider {
        provider.load(record, key_file, data_path).await
    } else {
        let record = record.clone();
        let key_file = key_file.to_owned();
        let data_path = data_path.to_owned();
        Ok(nuclei::task::spawn_blocking(move || record.initialize(&key_file, &data_path)).await?)
    }
}

pub(crate) fn write_client_store_record(
    paths: &DesktopPaths,
    record: &gents_store::local::store_key::StoreEncryption,
) -> Result<()> {
    let record_path = paths.store_encryption_path();
    let staged = tempfile::NamedTempFile::new_in(paths.root())
        .with_context(|| format!("staging {}", record_path.display()))?;
    serde_json::to_writer(staged.as_file(), record)?;
    staged.as_file().sync_all()?;
    staged
        .persist(record_path)
        .with_context(|| format!("writing {}", record_path.display()))?;
    #[cfg(unix)]
    std::fs::File::open(paths.root())?.sync_all()?;
    Ok(())
}
