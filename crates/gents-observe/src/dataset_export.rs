pub mod format;
pub mod query;
pub mod scrub;
pub mod types;

use std::collections::BTreeMap;
use std::path::Path;

use gents_store::config_client::ConfigAccess;

use self::format::{write_dataset_card, write_jsonl_file};
use self::query::load_candidate_rows;
use self::scrub::scrub_row;
use self::types::{
    DatasetExportError, DatasetExportOptions, DatasetExportReport, DatasetRow, ExportRowDecision,
    HeldBackSession,
};

pub struct ExportResult {
    pub report: DatasetExportReport,
    pub rows: Vec<DatasetRow>,
}

/// Export native Gents sessions and externally imported sessions into
/// TRL / Axolotl / Unsloth / MLX `messages` JSONL with fail-closed secret & PII
/// scrubbing over complete reconstructed turns.
pub async fn export_dataset(
    access: &ConfigAccess,
    node_did: &str,
    options: &DatasetExportOptions,
    output_path: Option<&Path>,
    dataset_card_path: Option<&Path>,
) -> Result<ExportResult, DatasetExportError> {
    export_dataset_with_scanner(
        access,
        node_did,
        options,
        output_path,
        dataset_card_path,
        true,
    )
    .await
}

pub async fn export_dataset_with_scanner(
    access: &ConfigAccess,
    node_did: &str,
    options: &DatasetExportOptions,
    output_path: Option<&Path>,
    dataset_card_path: Option<&Path>,
    scan_available: bool,
) -> Result<ExportResult, DatasetExportError> {
    if !scan_available {
        return Err(DatasetExportError::ScannerUnavailable);
    }
    let loaded = load_candidate_rows(access, node_did, options).await?;

    let mut emitted_rows = Vec::with_capacity(loaded.rows.len());
    let mut rows_clean = 0usize;
    let mut rows_redacted = 0usize;
    let mut rows_held_back = 0usize;
    let mut messages_emitted = 0usize;
    let mut by_source = BTreeMap::<String, usize>::new();
    let mut by_model = BTreeMap::<String, usize>::new();
    let mut redactions_by_kind = BTreeMap::<String, usize>::new();
    let mut held_back = Vec::new();

    for mut row in loaded.rows {
        let outcome = scrub_row(&mut row, scan_available)?;
        match outcome.decision {
            ExportRowDecision::EmitClean => {
                rows_clean += 1;
            }
            ExportRowDecision::EmitRedacted => {
                rows_redacted += 1;
                for (kind, count) in &outcome.redaction_counts {
                    *redactions_by_kind.entry(kind.clone()).or_insert(0) += *count;
                }
            }
            ExportRowDecision::HoldBack => {
                rows_held_back += 1;
                held_back.push(HeldBackSession {
                    session_id: row.metadata.session_id.clone(),
                    source: row.metadata.source.clone(),
                    reason: outcome
                        .hold_back_reason
                        .unwrap_or_else(|| "post-redaction verification failed".to_owned()),
                });
                continue;
            }
            ExportRowDecision::RefuseUnscanned => {
                return Err(DatasetExportError::ScannerUnavailable);
            }
        }
        messages_emitted += row.messages.len();
        *by_source.entry(row.metadata.source.clone()).or_insert(0) += 1;
        if row.metadata.models.is_empty() {
            *by_model.entry("unknown".to_owned()).or_insert(0) += 1;
        } else {
            for model in &row.metadata.models {
                *by_model.entry(model.clone()).or_insert(0) += 1;
            }
        }
        emitted_rows.push(row);
    }

    let report = DatasetExportReport {
        dry_run: options.dry_run,
        sessions_scanned: loaded.sessions_scanned,
        rows_emitted: emitted_rows.len(),
        rows_clean,
        rows_redacted,
        rows_held_back,
        messages_emitted,
        by_source,
        by_model,
        redactions_by_kind,
        skipped: loaded.skipped,
        held_back,
        output_path: (!options.dry_run)
            .then(|| output_path.map(Path::to_path_buf))
            .flatten(),
        dataset_card_path: (!options.dry_run)
            .then(|| dataset_card_path.map(Path::to_path_buf))
            .flatten(),
    };

    if !options.dry_run {
        if let Some(path) = output_path {
            write_jsonl_file(path, &emitted_rows)?;
        }
        if let Some(card_path) = dataset_card_path {
            let jsonl_name = output_path
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                .unwrap_or("dataset.jsonl");
            write_dataset_card(card_path, &report, jsonl_name)?;
        }
    }

    Ok(ExportResult {
        report,
        rows: emitted_rows,
    })
}
