use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub use super::fs_ops::{compute_source_digest, copy_store_tree, copy_store_tree_scratch};
pub(crate) use super::fs_ops::{exists_no_symlink, sync_directory};
use super::{
    change_rule, may_finish, migration_step, ChangeHandling, ChangeKind, MigrationAction,
    MigrationPhase, Result, StoreMigrationError, MIGRATION_JOURNAL_VERSION,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StagedMigrationJournal {
    pub version: u32,
    pub from_lineage: u64,
    pub to_lineage: u64,
    pub change_kind: ChangeKind,
    pub phase: MigrationPhase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_digest: Option<String>,
}

fn sibling(data: &Path, suffix: &str) -> PathBuf {
    let mut name = data.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    data.with_file_name(name)
}

pub fn journal_path(data: &Path) -> PathBuf {
    sibling(data, ".migration.json")
}

pub fn staging_path(data: &Path) -> PathBuf {
    sibling(data, ".migration-stage")
}

pub fn retired_path(data: &Path) -> PathBuf {
    sibling(data, ".migration-source")
}

pub fn export_scratch_path(data: &Path) -> PathBuf {
    sibling(data, ".migration-export")
}

pub fn spill_file_path(data: &Path) -> PathBuf {
    sibling(data, ".migration-spill")
}

fn parent_dir(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

pub fn load_journal(data: &Path) -> Result<Option<StagedMigrationJournal>> {
    let path = journal_path(data);
    if !exists_no_symlink(&path)? {
        return Ok(None);
    }
    let journal: StagedMigrationJournal =
        serde_json::from_slice(&fs::read(&path)?).map_err(|source| {
            StoreMigrationError::ReadJournal {
                path: path.clone(),
                source,
            }
        })?;
    if journal.version != MIGRATION_JOURNAL_VERSION {
        return Err(StoreMigrationError::UnsupportedJournalVersion {
            version: journal.version,
        });
    }
    Ok(Some(journal))
}

pub(crate) fn save_journal(
    data: &Path,
    journal: &StagedMigrationJournal,
    initial: bool,
) -> Result<()> {
    let path = journal_path(data);
    let parent = parent_dir(&path);
    let staged = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(staged.as_file(), journal)?;
    staged.as_file().sync_all()?;
    if initial {
        staged.persist_noclobber(&path)?;
    } else {
        staged.persist(&path)?;
    }
    sync_directory(parent)
}

fn remove_spill_artifact(data: &Path) -> Result<()> {
    let spill = spill_file_path(data);
    if !exists_no_symlink(&spill)? {
        return Ok(());
    }
    let meta = fs::symlink_metadata(&spill)?;
    if meta.is_dir() {
        fs::remove_dir_all(&spill)?;
    } else if meta.is_file() {
        fs::remove_file(&spill)?;
    } else {
        return Err(StoreMigrationError::SpecialFile { path: spill });
    }
    Ok(())
}

pub(crate) fn rebind_staging_journal(
    data: &Path,
    from_lineage: u64,
    to_lineage: u64,
    change_kind: ChangeKind,
) -> Result<()> {
    let Some(mut journal) = load_journal(data)? else {
        return Err(StoreMigrationError::NotBegun {
            data: data.to_path_buf(),
        });
    };
    if journal.phase != MigrationPhase::Staging {
        return Err(StoreMigrationError::JournalMismatch {
            data: data.to_path_buf(),
        });
    }
    if journal.from_lineage != from_lineage
        || journal.to_lineage != to_lineage
        || journal.change_kind != change_kind
        || journal.source_digest.is_some()
    {
        journal.from_lineage = from_lineage;
        journal.to_lineage = to_lineage;
        journal.change_kind = change_kind;
        journal.source_digest = None;
        save_journal(data, &journal, false)?;
    }
    Ok(())
}

pub fn abort_staging_clean(data: &Path) -> Result<()> {
    let Some(journal) = load_journal(data)? else {
        return Ok(());
    };
    if journal.phase != MigrationPhase::Staging || exists_no_symlink(&retired_path(data))? {
        return Err(StoreMigrationError::InconsistentPaths {
            data: data.to_path_buf(),
        });
    }
    let stage = staging_path(data);
    if exists_no_symlink(&stage)? {
        fs::remove_dir_all(&stage)?;
        sync_directory(parent_dir(&stage))?;
    }
    let export_scratch = export_scratch_path(data);
    if exists_no_symlink(&export_scratch)? {
        let _ = fs::remove_dir_all(&export_scratch);
    }
    let _ = remove_spill_artifact(data);
    fs::remove_file(journal_path(data))?;
    sync_directory(parent_dir(data))
}

pub fn begin_staged_migration(
    data: &Path,
    from_lineage: u64,
    to_lineage: u64,
    change_kind: ChangeKind,
) -> Result<StagedMigrationJournal> {
    let rule = change_rule(change_kind);
    if rule.handling != ChangeHandling::StagedMigration {
        return Err(StoreMigrationError::ChangeNotStaged { kind: change_kind });
    }
    if let Some(existing) = load_journal(data)? {
        if existing.from_lineage != from_lineage
            || existing.to_lineage != to_lineage
            || existing.change_kind != change_kind
        {
            return Err(StoreMigrationError::JournalMismatch {
                data: data.to_path_buf(),
            });
        }
        return Ok(existing);
    }
    if data.file_name().is_none() {
        return Err(StoreMigrationError::UnnamedDataDirectory);
    }
    if !(exists_no_symlink(data)? && data.join("MANIFEST").is_file()) {
        return Err(StoreMigrationError::SourceStoreAbsent {
            path: data.to_path_buf(),
        });
    }
    let export_scratch = export_scratch_path(data);
    if exists_no_symlink(&export_scratch)? {
        fs::remove_dir_all(&export_scratch)?;
    }
    remove_spill_artifact(data)?;
    if exists_no_symlink(&staging_path(data))? || exists_no_symlink(&retired_path(data))? {
        return Err(StoreMigrationError::UnrecordedArtifacts {
            data: data.to_path_buf(),
        });
    }
    crate::local::storage_backend::reject_legacy_store(data)?;
    let journal = StagedMigrationJournal {
        version: MIGRATION_JOURNAL_VERSION,
        from_lineage,
        to_lineage,
        change_kind,
        phase: MigrationPhase::Staging,
        source_digest: None,
    };
    save_journal(data, &journal, true)?;
    Ok(journal)
}

fn next_action(data: &Path, phase: MigrationPhase) -> Result<MigrationAction> {
    let stage = exists_no_symlink(&staging_path(data))?;
    let retired = exists_no_symlink(&retired_path(data))?;
    let source = exists_no_symlink(data)?;
    let empty_placeholder = phase == MigrationPhase::Verified
        && source
        && stage
        && retired
        && fs::read_dir(data)?.next().is_none();
    Ok(migration_step(
        phase,
        source && !empty_placeholder,
        stage,
        retired,
    ))
}

pub async fn run_staged_migration<F, Fut, E>(
    data: &Path,
    mut stage_and_verify: F,
) -> std::result::Result<(), E>
where
    F: FnMut(PathBuf, PathBuf) -> Fut,
    Fut: Future<Output = std::result::Result<(), E>>,
    E: From<StoreMigrationError>,
{
    let mut journal = load_journal(data)?.ok_or_else(|| StoreMigrationError::NotBegun {
        data: data.to_path_buf(),
    })?;
    let mut stale_resets = 0u8;
    loop {
        match next_action(data, journal.phase)? {
            MigrationAction::StageAndTransform => {
                let stage = staging_path(data);
                let stage_clean = stage.clone();
                nuclei::task::spawn_blocking(move || -> Result<()> {
                    if exists_no_symlink(&stage_clean)? {
                        fs::remove_dir_all(&stage_clean)?;
                    }
                    fs::create_dir(&stage_clean)?;
                    Ok(())
                })
                .join()
                .await
                .map_err(|e| StoreMigrationError::Join(e.to_string()))??;
                if let Err(error) = stage_and_verify(data.to_path_buf(), stage.clone()).await {
                    let stage_drop = stage.clone();
                    let _ = nuclei::task::spawn_blocking(move || {
                        if exists_no_symlink(&stage_drop).unwrap_or(false) {
                            let _ = fs::remove_dir_all(&stage_drop);
                        }
                    })
                    .join()
                    .await;
                    return Err(error);
                }
                let data_check = data.to_path_buf();
                let stage_sync = stage.clone();
                let digest_after = nuclei::task::spawn_blocking(move || -> Result<String> {
                    sync_directory(&stage_sync)?;
                    sync_directory(parent_dir(&stage_sync))?;
                    compute_source_digest(&data_check)
                })
                .join()
                .await
                .map_err(|e| StoreMigrationError::Join(e.to_string()))??;
                journal.phase = MigrationPhase::Verified;
                journal.source_digest = Some(digest_after);
                save_journal(data, &journal, false)?;
            }
            MigrationAction::RetireSource => {
                if let Some(expected_digest) = journal.source_digest.as_deref() {
                    let data_check = data.to_path_buf();
                    let observed =
                        nuclei::task::spawn_blocking(move || compute_source_digest(&data_check))
                            .join()
                            .await
                            .map_err(|e| StoreMigrationError::Join(e.to_string()))??;
                    if observed != expected_digest {
                        if stale_resets >= 1 {
                            return Err(StoreMigrationError::InconsistentPaths {
                                data: data.to_path_buf(),
                            }
                            .into());
                        }
                        stale_resets += 1;
                        journal.phase = MigrationPhase::Staging;
                        journal.source_digest = None;
                        save_journal(data, &journal, false)?;
                        let stage_wipe = staging_path(data);
                        nuclei::task::spawn_blocking(move || -> Result<()> {
                            if exists_no_symlink(&stage_wipe)? {
                                fs::remove_dir_all(&stage_wipe)?;
                                sync_directory(parent_dir(&stage_wipe))?;
                            }
                            Ok(())
                        })
                        .join()
                        .await
                        .map_err(|e| StoreMigrationError::Join(e.to_string()))??;
                        continue;
                    }
                }
                fs::rename(data, retired_path(data)).map_err(StoreMigrationError::from)?;
                sync_directory(parent_dir(data))?;
            }
            MigrationAction::PromoteStage => {
                if exists_no_symlink(data)? {
                    fs::remove_dir(data).map_err(StoreMigrationError::from)?;
                }
                fs::rename(staging_path(data), data).map_err(StoreMigrationError::from)?;
                sync_directory(parent_dir(data))?;
            }
            MigrationAction::RecordPromoted => {
                journal.phase = MigrationPhase::Promoted;
                save_journal(data, &journal, false)?;
            }
            MigrationAction::VerifyAndFinish => return Ok(()),
            MigrationAction::Refuse => {
                return Err(StoreMigrationError::InconsistentPaths {
                    data: data.to_path_buf(),
                }
                .into());
            }
        }
    }
}

pub fn finish_staged_migration(data: &Path, target_accepted: bool) -> Result<()> {
    let Some(journal) = load_journal(data)? else {
        return Ok(());
    };
    if !may_finish(journal.phase, target_accepted)
        || next_action(data, journal.phase)? != MigrationAction::VerifyAndFinish
    {
        return Err(StoreMigrationError::CannotFinish {
            data: data.to_path_buf(),
        });
    }
    let retired = retired_path(data);
    if exists_no_symlink(&retired)? {
        fs::remove_dir_all(&retired)?;
        sync_directory(parent_dir(&retired))?;
    }
    let export_scratch = export_scratch_path(data);
    if exists_no_symlink(&export_scratch)? {
        let _ = fs::remove_dir_all(&export_scratch);
    }
    let _ = remove_spill_artifact(data);
    fs::remove_file(journal_path(data))?;
    sync_directory(parent_dir(data))
}
