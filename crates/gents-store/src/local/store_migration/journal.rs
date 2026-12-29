use std::fs::{self, File};
use std::future::Future;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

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

fn parent_dir(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

pub(crate) fn sync_directory(path: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(path)
        .and_then(|file| file.sync_all())
        .map_err(|source| StoreMigrationError::SyncDirectory {
            path: path.to_path_buf(),
            source,
        })?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

pub(crate) fn exists_no_symlink(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() {
                return Err(StoreMigrationError::SymlinkPath {
                    path: path.to_path_buf(),
                });
            }
            Ok(true)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(StoreMigrationError::Inspect {
            path: path.to_path_buf(),
            source,
        }),
    }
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
    loop {
        match next_action(data, journal.phase)? {
            MigrationAction::StageAndTransform => {
                let stage = staging_path(data);
                if exists_no_symlink(&stage)? {
                    fs::remove_dir_all(&stage).map_err(StoreMigrationError::from)?;
                }
                fs::create_dir(&stage).map_err(StoreMigrationError::from)?;
                if let Err(error) = stage_and_verify(data.to_path_buf(), stage.clone()).await {
                    if exists_no_symlink(&stage).unwrap_or(false) {
                        let _ = fs::remove_dir_all(&stage);
                    }
                    return Err(error);
                }
                sync_directory(&stage)?;
                sync_directory(parent_dir(&stage))?;
                journal.phase = MigrationPhase::Verified;
                save_journal(data, &journal, false)?;
            }
            MigrationAction::RetireSource => {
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
    fs::remove_file(journal_path(data))?;
    sync_directory(parent_dir(data))
}

pub fn copy_store_tree(source: &Path, destination: &Path) -> Result<()> {
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let target = destination.join(entry.file_name());
        let metadata = fs::symlink_metadata(entry.path())?;
        if metadata.is_dir() {
            fs::create_dir(&target)?;
            copy_store_tree(&entry.path(), &target)?;
            fs::set_permissions(&target, metadata.permissions())?;
            sync_directory(&target)?;
        } else if metadata.is_file() {
            fs::copy(entry.path(), &target)?;
            File::open(&target)?.sync_all()?;
        } else {
            return Err(StoreMigrationError::SpecialFile { path: entry.path() });
        }
    }
    sync_directory(destination)
}
