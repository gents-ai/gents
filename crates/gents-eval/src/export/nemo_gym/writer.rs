use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use gents_documents::EvalSplit;
use rapidhash::RapidHashMap;
use thiserror::Error;

use super::{
    build_metadata_from_model, NemoGymCellExport, NemoGymMetadata, NemoGymRollout,
    DEFAULT_MODEL_FALLBACK,
};
use crate::runner::validate_directory_name;

#[derive(Debug, Error)]
pub enum NemoGymExportError {
    #[error("cell id {cell_id:?} is not a safe directory name")]
    UnsafeCellId { cell_id: String },
    #[error("cell ids {first:?} and {second:?} collide on case-insensitive filesystems")]
    CollidingCellIds { first: String, second: String },
    #[error("single-cell layout cannot export {count} cells into one directory")]
    MultipleCellsInSingleLayout { count: usize },
    #[error("output directory {} already exists and is not empty", path.display())]
    NonEmptyOutputDir { path: PathBuf },
    #[error("output path {} exists and is not a directory", path.display())]
    OutputPathNotDir { path: PathBuf },
    #[error("output path {} is a symbolic link", path.display())]
    SymlinkOutputPath { path: PathBuf },
    #[error("unknown cell id {cell_id:?} for export writer")]
    UnknownCell { cell_id: String },
    #[error("creating directory {}: {source}", path.display())]
    CreateDir {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("writing {}: {source}", path.display())]
    WriteFile {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("serializing {}: {source}", path.display())]
    Serialize {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("publishing {}: {source}", path.display())]
    Publish {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

#[derive(Clone, Debug)]
pub struct CellWriteSummary {
    pub cell_id: String,
    pub output_dir: PathBuf,
    pub rollout_count: usize,
    pub metadata: NemoGymMetadata,
}

struct StagedCellWriter {
    cell_id: String,
    fallback_model: Option<String>,
    observed_model: Option<String>,
    staged_dir: PathBuf,
    final_dir: PathBuf,
    rollouts_path: PathBuf,
    writer: Option<BufWriter<std::fs::File>>,
    rollout_count: usize,
}

/// Streams rollouts into a private staging directory beside `output_dir` and
/// publishes only after every cell's `rollouts.jsonl` and `eval_metadata.json`
/// have flushed cleanly.
pub struct NemoGymExportWriter {
    output_dir: PathBuf,
    definition_id: String,
    comparability_version: i64,
    split: EvalSplit,
    staging: tempfile::TempDir,
    cell_order: Vec<String>,
    cells: RapidHashMap<String, StagedCellWriter>,
}

impl NemoGymExportWriter {
    pub fn create(
        output_dir: &Path,
        single_cell_layout: bool,
        definition_id: &str,
        comparability_version: i64,
        split: EvalSplit,
        cells: &[(&str, Option<&str>)],
    ) -> Result<Self, NemoGymExportError> {
        let output_dir = normalize_output_dir(output_dir);
        validate_output_dir(&output_dir)?;
        validate_cell_ids(single_cell_layout, cells.iter().map(|(id, _)| *id))?;

        let parent = staging_parent(&output_dir);
        std::fs::create_dir_all(&parent).map_err(|source| NemoGymExportError::CreateDir {
            path: parent.clone(),
            source,
        })?;
        let staging = tempfile::Builder::new()
            .prefix(".nemo-gym-export-")
            .tempdir_in(&parent)
            .map_err(|source| NemoGymExportError::CreateDir {
                path: parent,
                source,
            })?;

        let mut cell_order = Vec::with_capacity(cells.len());
        let mut cell_map = RapidHashMap::default();
        for &(cell_id, fallback_model) in cells {
            let staged_dir = if single_cell_layout {
                staging.path().to_path_buf()
            } else {
                staging.path().join(cell_id)
            };
            let final_dir = if single_cell_layout {
                output_dir.clone()
            } else {
                output_dir.join(cell_id)
            };
            cell_order.push(cell_id.to_owned());
            cell_map.insert(
                cell_id.to_owned(),
                StagedCellWriter {
                    cell_id: cell_id.to_owned(),
                    fallback_model: fallback_model.map(str::to_owned),
                    observed_model: None,
                    rollouts_path: staged_dir.join("rollouts.jsonl"),
                    staged_dir,
                    final_dir,
                    writer: None,
                    rollout_count: 0,
                },
            );
        }

        Ok(Self {
            output_dir,
            definition_id: definition_id.to_owned(),
            comparability_version,
            split,
            staging,
            cell_order,
            cells: cell_map,
        })
    }

    pub fn write_rollout(
        &mut self,
        cell_id: &str,
        rollout: &NemoGymRollout,
        observed_model: Option<&str>,
    ) -> Result<(), NemoGymExportError> {
        let cell = self
            .cells
            .get_mut(cell_id)
            .ok_or_else(|| NemoGymExportError::UnknownCell {
                cell_id: cell_id.to_owned(),
            })?;
        if cell.observed_model.is_none() {
            if let Some(model) = observed_model
                .map(str::trim)
                .filter(|name| !name.is_empty() && *name != DEFAULT_MODEL_FALLBACK)
            {
                cell.observed_model = Some(model.to_owned());
            }
        }
        let rollouts_path = cell.rollouts_path.clone();
        let writer = ensure_rollout_writer(cell)?;
        serde_json::to_writer(&mut *writer, rollout).map_err(|source| {
            NemoGymExportError::Serialize {
                path: rollouts_path.clone(),
                source,
            }
        })?;
        writer
            .write_all(b"\n")
            .map_err(|source| NemoGymExportError::WriteFile {
                path: rollouts_path,
                source,
            })?;
        cell.rollout_count += 1;
        Ok(())
    }

    pub fn finish(mut self) -> Result<Vec<CellWriteSummary>, NemoGymExportError> {
        let mut summaries = Vec::new();
        for cell_id in &self.cell_order {
            let Some(cell) = self.cells.get_mut(cell_id) else {
                continue;
            };
            if cell.rollout_count == 0 {
                continue;
            }
            if let Some(mut writer) = cell.writer.take() {
                writer
                    .flush()
                    .map_err(|source| NemoGymExportError::WriteFile {
                        path: cell.rollouts_path.clone(),
                        source,
                    })?;
            }
            let metadata = build_metadata_from_model(
                &self.definition_id,
                self.comparability_version,
                self.split,
                &cell.cell_id,
                cell.observed_model.as_deref(),
                cell.fallback_model.as_deref(),
            );
            write_metadata_file(&cell.staged_dir, &metadata)?;
            summaries.push(CellWriteSummary {
                cell_id: cell.cell_id.clone(),
                output_dir: cell.final_dir.clone(),
                rollout_count: cell.rollout_count,
                metadata,
            });
        }
        publish_staging(self.staging, &self.output_dir)?;
        Ok(summaries)
    }
}

pub fn write_nemo_gym_export(
    output_dir: &Path,
    single_cell_layout: bool,
    cells: &[NemoGymCellExport],
) -> Result<Vec<PathBuf>, NemoGymExportError> {
    let output_dir = normalize_output_dir(output_dir);
    validate_output_dir(&output_dir)?;
    validate_cell_ids(single_cell_layout, cells.iter().map(|c| c.cell_id.as_str()))?;

    let parent = staging_parent(&output_dir);
    std::fs::create_dir_all(&parent).map_err(|source| NemoGymExportError::CreateDir {
        path: parent.clone(),
        source,
    })?;
    let staging = tempfile::Builder::new()
        .prefix(".nemo-gym-export-")
        .tempdir_in(&parent)
        .map_err(|source| NemoGymExportError::CreateDir {
            path: parent,
            source,
        })?;

    let mut written = Vec::with_capacity(cells.len());
    for cell in cells {
        let (staged_dir, final_dir) = if single_cell_layout {
            (staging.path().to_path_buf(), output_dir.clone())
        } else {
            (
                staging.path().join(&cell.cell_id),
                output_dir.join(&cell.cell_id),
            )
        };
        write_cell_files(&staged_dir, &cell.metadata, &cell.rollouts)?;
        written.push(final_dir);
    }
    publish_staging(staging, &output_dir)?;
    Ok(written)
}

fn normalize_output_dir(output_dir: &Path) -> PathBuf {
    let normalized: PathBuf = output_dir.components().collect();
    if normalized.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        normalized
    }
}

fn ensure_rollout_writer(
    cell: &mut StagedCellWriter,
) -> Result<&mut BufWriter<std::fs::File>, NemoGymExportError> {
    if cell.writer.is_none() {
        std::fs::create_dir_all(&cell.staged_dir).map_err(|source| {
            NemoGymExportError::CreateDir {
                path: cell.staged_dir.clone(),
                source,
            }
        })?;
        let file = std::fs::File::create(&cell.rollouts_path).map_err(|source| {
            NemoGymExportError::WriteFile {
                path: cell.rollouts_path.clone(),
                source,
            }
        })?;
        cell.writer = Some(BufWriter::new(file));
    }
    Ok(cell.writer.as_mut().expect("writer initialized above"))
}

fn write_cell_files(
    dir: &Path,
    metadata: &NemoGymMetadata,
    rollouts: &[NemoGymRollout],
) -> Result<(), NemoGymExportError> {
    std::fs::create_dir_all(dir).map_err(|source| NemoGymExportError::CreateDir {
        path: dir.to_path_buf(),
        source,
    })?;
    write_metadata_file(dir, metadata)?;

    let rollouts_path = dir.join("rollouts.jsonl");
    let file =
        std::fs::File::create(&rollouts_path).map_err(|source| NemoGymExportError::WriteFile {
            path: rollouts_path.clone(),
            source,
        })?;
    let mut writer = BufWriter::new(file);
    for rollout in rollouts {
        serde_json::to_writer(&mut writer, rollout).map_err(|source| {
            NemoGymExportError::Serialize {
                path: rollouts_path.clone(),
                source,
            }
        })?;
        writer
            .write_all(b"\n")
            .map_err(|source| NemoGymExportError::WriteFile {
                path: rollouts_path.clone(),
                source,
            })?;
    }
    writer
        .flush()
        .map_err(|source| NemoGymExportError::WriteFile {
            path: rollouts_path,
            source,
        })?;
    Ok(())
}

fn write_metadata_file(dir: &Path, metadata: &NemoGymMetadata) -> Result<(), NemoGymExportError> {
    let meta_path = dir.join("eval_metadata.json");
    let mut meta_bytes =
        serde_json::to_vec_pretty(metadata).map_err(|source| NemoGymExportError::Serialize {
            path: meta_path.clone(),
            source,
        })?;
    meta_bytes.push(b'\n');
    std::fs::write(&meta_path, meta_bytes).map_err(|source| NemoGymExportError::WriteFile {
        path: meta_path,
        source,
    })
}

fn validate_output_dir(output_dir: &Path) -> Result<(), NemoGymExportError> {
    match std::fs::symlink_metadata(output_dir) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(NemoGymExportError::CreateDir {
            path: output_dir.to_path_buf(),
            source,
        }),
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(NemoGymExportError::SymlinkOutputPath {
                    path: output_dir.to_path_buf(),
                });
            }
            if !meta.is_dir() {
                return Err(NemoGymExportError::OutputPathNotDir {
                    path: output_dir.to_path_buf(),
                });
            }
            ensure_dir_empty(output_dir)
        }
    }
}

fn ensure_dir_empty(output_dir: &Path) -> Result<(), NemoGymExportError> {
    let mut entries =
        std::fs::read_dir(output_dir).map_err(|source| NemoGymExportError::CreateDir {
            path: output_dir.to_path_buf(),
            source,
        })?;
    if entries.next().is_some() {
        return Err(NemoGymExportError::NonEmptyOutputDir {
            path: output_dir.to_path_buf(),
        });
    }
    Ok(())
}

fn validate_cell_ids<'a, I>(single_cell_layout: bool, cell_ids: I) -> Result<(), NemoGymExportError>
where
    I: IntoIterator<Item = &'a str>,
{
    let ids: Vec<&'a str> = cell_ids.into_iter().collect();
    if single_cell_layout {
        if ids.len() > 1 {
            return Err(NemoGymExportError::MultipleCellsInSingleLayout { count: ids.len() });
        }
        return Ok(());
    }
    let mut seen_folded: RapidHashMap<String, String> = RapidHashMap::default();
    for cell_id in ids {
        validate_directory_name("cell_id", cell_id).map_err(|_| {
            NemoGymExportError::UnsafeCellId {
                cell_id: cell_id.to_owned(),
            }
        })?;
        let folded = cell_id.to_ascii_lowercase();
        if let Some(previous) = seen_folded.insert(folded, cell_id.to_owned()) {
            return Err(NemoGymExportError::CollidingCellIds {
                first: previous,
                second: cell_id.to_owned(),
            });
        }
    }
    Ok(())
}

fn staging_parent(output_dir: &Path) -> PathBuf {
    output_dir
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn publish_staging(
    staging: tempfile::TempDir,
    output_dir: &Path,
) -> Result<(), NemoGymExportError> {
    match std::fs::symlink_metadata(output_dir) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            rename_staged_into_place(staging, output_dir)
        }
        Ok(meta) if meta.file_type().is_symlink() => Err(NemoGymExportError::SymlinkOutputPath {
            path: output_dir.to_path_buf(),
        }),
        Ok(meta) if !meta.is_dir() => Err(NemoGymExportError::OutputPathNotDir {
            path: output_dir.to_path_buf(),
        }),
        Ok(_) => {
            // Atomically verify and remove an existing empty target directory
            // before renaming staging into place; fall back to a re-checked
            // entry move only when the directory itself cannot be unlinked.
            if output_dir != Path::new(".") && output_dir != Path::new("/") {
                match std::fs::remove_dir(output_dir) {
                    Ok(()) => return rename_staged_into_place(staging, output_dir),
                    Err(err) if err.kind() == std::io::ErrorKind::DirectoryNotEmpty => {
                        return Err(NemoGymExportError::NonEmptyOutputDir {
                            path: output_dir.to_path_buf(),
                        });
                    }
                    Err(_) => {}
                }
            }
            ensure_dir_empty(output_dir)?;
            let entries = std::fs::read_dir(staging.path()).map_err(|source| {
                NemoGymExportError::Publish {
                    path: output_dir.to_path_buf(),
                    source,
                }
            })?;
            for entry in entries {
                let entry = entry.map_err(|source| NemoGymExportError::Publish {
                    path: output_dir.to_path_buf(),
                    source,
                })?;
                let target = output_dir.join(entry.file_name());
                std::fs::rename(entry.path(), &target).map_err(|source| {
                    NemoGymExportError::Publish {
                        path: target,
                        source,
                    }
                })?;
            }
            Ok(())
        }
        Err(source) => Err(NemoGymExportError::Publish {
            path: output_dir.to_path_buf(),
            source,
        }),
    }
}

fn rename_staged_into_place(
    staging: tempfile::TempDir,
    output_dir: &Path,
) -> Result<(), NemoGymExportError> {
    let staged_path = staging.keep();
    if let Err(source) = std::fs::rename(&staged_path, output_dir) {
        let _ = std::fs::remove_dir_all(&staged_path);
        return Err(NemoGymExportError::Publish {
            path: output_dir.to_path_buf(),
            source,
        });
    }
    Ok(())
}
