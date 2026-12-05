use std::fs;
use std::io::{BufWriter, Write};
use std::path::Path;

use tempfile::NamedTempFile;

use super::types::{DatasetExportError, DatasetExportReport, DatasetRow};

pub fn write_jsonl_rows<W>(writer: &mut W, rows: &[DatasetRow]) -> Result<(), DatasetExportError>
where
    W: Write,
{
    for row in rows {
        serde_json::to_writer(&mut *writer, row)?;
        writer.write_all(b"\n")?;
    }
    writer.flush()?;
    Ok(())
}

pub fn write_jsonl_file(path: &Path, rows: &[DatasetRow]) -> Result<(), DatasetExportError> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut temp = NamedTempFile::new_in(parent)?;
    {
        let mut writer = BufWriter::new(temp.as_file_mut());
        write_jsonl_rows(&mut writer, rows)?;
    }
    temp.persist(path).map_err(|error| error.error)?;
    Ok(())
}

pub fn render_dataset_card(report: &DatasetExportReport, jsonl_filename: &str) -> String {
    let mut out = String::new();
    out.push_str("---\n");
    out.push_str("task_categories:\n  - text-generation\n  - conversational\n");
    out.push_str("tags:\n  - gents\n  - agent-trajectories\n  - sft\n  - trl\n");
    out.push_str("configs:\n  - config_name: default\n    data_files:\n      - split: train\n");
    out.push_str(&format!("        path: {jsonl_filename}\n"));
    out.push_str("---\n\n");
    out.push_str("# Gents Session Dataset\n\n");
    out.push_str(
        "Exported with `gents export dataset` in standard TRL / Axolotl / Unsloth / MLX `messages` JSONL format.\n\n",
    );
    out.push_str("## Summary\n\n");
    out.push_str(&format!(
        "- **Sessions scanned**: {}\n",
        report.sessions_scanned
    ));
    out.push_str(&format!("- **Rows emitted**: {}\n", report.rows_emitted));
    out.push_str(&format!("  - Clean: {}\n", report.rows_clean));
    out.push_str(&format!("  - Redacted: {}\n", report.rows_redacted));
    out.push_str(&format!(
        "- **Rows held back (fail-closed)**: {}\n",
        report.rows_held_back
    ));
    out.push_str(&format!(
        "- **Messages emitted**: {}\n\n",
        report.messages_emitted
    ));

    if !report.by_source.is_empty() {
        out.push_str("## Sources\n\n| Source | Sessions |\n| --- | ---: |\n");
        for (source, count) in &report.by_source {
            out.push_str(&format!("| `{source}` | {count} |\n"));
        }
        out.push('\n');
    }

    if !report.by_model.is_empty() {
        out.push_str("## Models\n\n| Model | Sessions |\n| --- | ---: |\n");
        for (model, count) in &report.by_model {
            out.push_str(&format!("| `{model}` | {count} |\n"));
        }
        out.push('\n');
    }

    if !report.redactions_by_kind.is_empty() {
        out.push_str("## Redactions Applied\n\n| Kind | Count |\n| --- | ---: |\n");
        for (kind, count) in &report.redactions_by_kind {
            out.push_str(&format!("| `{kind}` | {count} |\n"));
        }
        out.push('\n');
    }

    out.push_str("## Privacy & Scrubbing\n\n");
    out.push_str(
        "Every session was reconstructed into complete turns before scanning for private keys, API keys, JWTs, auth headers, credential URLs, secret assignments, email addresses, and local home paths. Any row with unterminated or residual secrets after redaction was held back fail-closed.\n",
    );
    out
}

pub fn write_dataset_card(
    path: &Path,
    report: &DatasetExportReport,
    jsonl_filename: &str,
) -> Result<(), DatasetExportError> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut temp = NamedTempFile::new_in(parent)?;
    let markdown = render_dataset_card(report, jsonl_filename);
    temp.write_all(markdown.as_bytes())?;
    temp.flush()?;
    temp.persist(path).map_err(|error| error.error)?;
    Ok(())
}
