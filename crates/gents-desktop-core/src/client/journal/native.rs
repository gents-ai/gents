use super::*;
use gents_protocol::operations::install_repair::IncompatibleStoreKind;
use gents_store::local::store_key::StoreKeyCustodyChoice;

#[nuclei::test]
async fn journal_reopens_with_the_same_user_and_refuses_legacy_defradb_store() -> anyhow::Result<()>
{
    let directory = tempfile::tempdir()?;
    let paths = DesktopPaths::from_root(directory.path());
    let options = JournalOptions {
        store_key_custody: StoreKeyCustodyChoice::File,
        ..Default::default()
    };
    let journal = ClientJournal::open(paths.clone(), options.clone()).await?;
    let client = journal.identity().did().to_owned();
    assert!(paths.journal_path().is_file());
    assert!(ClientJournal::open(paths.clone(), options.clone())
        .await
        .is_err());
    let released = journal.store_release();
    journal.shutdown().await?;
    drop(journal);
    released.released().await;
    let reopened = ClientJournal::open(paths, options.clone()).await?;
    assert_eq!(reopened.identity().did(), client);
    reopened.shutdown().await?;

    let legacy_dir = tempfile::tempdir()?;
    let legacy_paths = DesktopPaths::from_root(legacy_dir.path());
    std::fs::create_dir_all(legacy_paths.node_data_dir())?;
    std::fs::write(
        legacy_paths.node_data_dir().join("MANIFEST"),
        b"REGOMAN\x01old-defradb-journal",
    )?;
    let error = match ClientJournal::open(legacy_paths.clone(), options).await {
        Ok(_) => anyhow::bail!("legacy embedded-DefraDB desktop journal must be refused"),
        Err(error) => error,
    };
    let incompatible = gents_store::local::storage_backend::incompatible_store(
        &error,
        legacy_paths.node_data_dir(),
    )
    .expect("typed IncompatibleStore refusal");
    assert_eq!(incompatible.kind, IncompatibleStoreKind::OtherVersionSchema);
    assert!(!legacy_paths.journal_path().exists());
    assert_eq!(
        std::fs::read(legacy_paths.node_data_dir().join("MANIFEST"))?,
        b"REGOMAN\x01old-defradb-journal"
    );
    Ok(())
}
