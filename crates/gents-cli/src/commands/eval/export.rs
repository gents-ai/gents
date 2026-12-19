use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result};
use futures_util::stream::{self, StreamExt};
use gents::eval::{load_run, load_trials, load_verdicts, RunRecord, VerdictRecord};
use gents_eval::export::nemo_gym::{
    build_metadata, project_rollout, write_nemo_gym_export, NemoGymCellExport,
};
use gents_eval::export::{ExportRecord, ExportStage, ExportVerdict};
use gents_eval::report::{load_report, AttemptSummary, RunSummary, SlotReport};
use gents_eval::runner::embedded::{
    export_retained_transcript, TranscriptCalls, TranscriptOptions,
};
use gents_eval::runner::TrialLocator;
use rapidhash::RapidHashMap;

use super::EvalContext;
use crate::cli::{EvalExportArgs, EvalExportCallsArg, EvalExportFormatArg};

const MAX_EXPORT_CONCURRENCY: usize = 8;

pub(crate) fn validate_args(args: &EvalExportArgs) -> Result<(), String> {
    match args.format {
        EvalExportFormatArg::Jsonl => {
            if args.output_dir.is_some() {
                return Err(
                    "--output-dir is only supported with --format nemo-gym; use --output-file for jsonl"
                        .to_owned(),
                );
            }
        }
        EvalExportFormatArg::NemoGym => {
            if args.output_dir.is_none() {
                return Err("--format nemo-gym requires --output-dir <DIR>".to_owned());
            }
            if args.output_file.is_some() {
                return Err(
                    "--output-file cannot be used with --format nemo-gym; use --output-dir"
                        .to_owned(),
                );
            }
        }
    }
    Ok(())
}

pub(super) async fn export(
    ctx: &EvalContext,
    args: &EvalExportArgs,
    out: &mut dyn Write,
) -> Result<()> {
    validate_args(args).map_err(|message| anyhow::anyhow!("{message}"))?;
    let report = load_report(&ctx.access, &ctx.owner, &ctx.runs_dir(), &args.run_id).await?;
    if let Some(cell) = args.cell.as_deref() {
        anyhow::ensure!(
            report
                .cells
                .iter()
                .any(|candidate| candidate.cell_id == cell),
            "run {} has no cell {cell:?}",
            args.run_id
        );
    }
    let run = load_run(&ctx.access, &ctx.owner, &args.run_id)
        .await?
        .context("run disappeared while exporting it")?;
    anyhow::ensure!(
        ctx.evaluator.did() == run.evaluator_did,
        "retained trial export requires the evaluator identity that created the run"
    );
    let trials = load_trials(&ctx.access, &ctx.owner, &args.run_id).await?;
    let verdicts_by_id: RapidHashMap<String, VerdictRecord> =
        load_verdicts(&ctx.access, &ctx.owner, &args.run_id)
            .await?
            .into_iter()
            .map(|verdict| (verdict.verdict_id.clone(), verdict))
            .collect();
    let options = TranscriptOptions {
        calls: match args.format {
            EvalExportFormatArg::NemoGym => TranscriptCalls::All,
            EvalExportFormatArg::Jsonl => match args.calls {
                EvalExportCallsArg::Final => TranscriptCalls::Final,
                EvalExportCallsArg::All => TranscriptCalls::All,
            },
        },
        redaction: crate::commands::trace::projection_redaction_mode(args.redaction),
    };

    let mut grouped_indices: Vec<Vec<usize>> = Vec::new();
    let mut group_by_home: RapidHashMap<String, usize> = RapidHashMap::default();
    let mut tasks = Vec::new();
    for cell in report
        .cells
        .iter()
        .filter(|cell| args.cell.as_deref().is_none_or(|id| id == cell.cell_id))
    {
        for slot in cell.slots.iter().filter(|slot| {
            (args.cases.is_empty() || args.cases.contains(&slot.case_id))
                && args.trial.is_none_or(|index| index == slot.trial_index)
        }) {
            let Some(latest) = slot.latest.as_ref() else {
                continue;
            };
            let finished = trials
                .iter()
                .find(|trial| trial.identity.trial_id == latest.trial_id)
                .is_some_and(|trial| trial.completion.is_some());
            if !finished {
                tracing::warn!(
                    case_id = %slot.case_id,
                    trial_index = slot.trial_index,
                    trial_id = %latest.trial_id,
                    "skipping a trial that is still active or unfinished"
                );
                continue;
            }
            let task_index = tasks.len();
            if let Some(hint) = latest.home_hint.as_deref() {
                if let Some(&group_index) = group_by_home.get(hint) {
                    grouped_indices[group_index].push(task_index);
                } else {
                    let group_index = grouped_indices.len();
                    group_by_home.insert(hint.to_owned(), group_index);
                    grouped_indices.push(vec![task_index]);
                }
            } else {
                grouped_indices.push(vec![task_index]);
            }
            tasks.push((cell.cell_id.as_str(), slot, latest));
        }
    }
    let concurrency = std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(4)
        .clamp(1, MAX_EXPORT_CONCURRENCY);
    let tasks_ref = &tasks;
    let run_summary = &report.run;
    let verdicts_ref = &verdicts_by_id;
    let mut completed = stream::iter(grouped_indices)
        .map(|group| async move {
            let mut records = Vec::with_capacity(group.len());
            for task_index in group {
                let (cell_id, slot, latest) = tasks_ref[task_index];
                let record = export_slot(
                    ctx,
                    run_summary,
                    cell_id,
                    slot,
                    latest,
                    verdicts_ref,
                    options,
                )
                .await;
                records.push((task_index, record));
            }
            records
        })
        .buffer_unordered(concurrency);

    match args.format {
        EvalExportFormatArg::Jsonl => {
            write_jsonl_stream(args, out, &mut completed).await?;
        }
        EvalExportFormatArg::NemoGym => {
            let output_dir = args
                .output_dir
                .as_deref()
                .context("--format nemo-gym requires --output-dir")?;
            let mut ordered: BTreeMap<usize, ExportRecord> = BTreeMap::new();
            while let Some(group_records) = completed.next().await {
                for (task_index, record) in group_records {
                    ordered.insert(task_index, record);
                }
            }
            let records: Vec<ExportRecord> = ordered.into_values().collect();
            anyhow::ensure!(
                !records.is_empty(),
                "run {} has no finished trial matching the selection",
                args.run_id
            );
            write_nemo_gym_output(output_dir, args.cell.is_some(), &run, &records, out)?;
        }
    }
    Ok(())
}

async fn write_jsonl_stream<S>(
    args: &EvalExportArgs,
    out: &mut dyn Write,
    completed: &mut S,
) -> Result<()>
where
    S: futures_util::Stream<Item = Vec<(usize, ExportRecord)>> + Unpin,
{
    let mut file = match args.output_file.as_deref() {
        Some(path) => {
            if let Some(parent) = path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
            {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("creating output directory {}", parent.display()))?;
            }
            Some(std::io::BufWriter::new(
                std::fs::File::create(path)
                    .with_context(|| format!("creating {}", path.display()))?,
            ))
        }
        None => None,
    };
    let sink: &mut dyn Write = match file.as_mut() {
        Some(file) => file,
        None => out,
    };
    let mut pending: BTreeMap<usize, ExportRecord> = BTreeMap::new();
    let mut next_to_write = 0usize;
    let mut written = 0usize;
    while let Some(group_records) = completed.next().await {
        for (task_index, record) in group_records {
            pending.insert(task_index, record);
        }
        while let Some(record) = pending.remove(&next_to_write) {
            serde_json::to_writer(&mut *sink, &record)?;
            writeln!(sink)?;
            written += 1;
            next_to_write += 1;
        }
    }
    for (_, record) in pending {
        serde_json::to_writer(&mut *sink, &record)?;
        writeln!(sink)?;
        written += 1;
    }
    sink.flush()?;
    anyhow::ensure!(
        written > 0,
        "run {} has no finished trial matching the selection",
        args.run_id
    );
    Ok(())
}

fn write_nemo_gym_output(
    output_dir: &Path,
    cell_filter_specified: bool,
    run: &RunRecord,
    records: &[ExportRecord],
    out: &mut dyn Write,
) -> Result<()> {
    let mut case_ordinals: RapidHashMap<String, usize> = run
        .origin
        .case_ids
        .iter()
        .enumerate()
        .map(|(index, case_id)| (case_id.clone(), index))
        .collect();
    let profile_by_cell: RapidHashMap<&str, &str> = run
        .origin
        .cells
        .iter()
        .map(|cell| (cell.cell_id.as_str(), cell.inference_profile_id.as_str()))
        .collect();

    let mut cell_order: Vec<String> = Vec::new();
    let mut by_cell: RapidHashMap<String, Vec<&ExportRecord>> = RapidHashMap::default();
    for record in records {
        if !by_cell.contains_key(&record.cell_id) {
            cell_order.push(record.cell_id.clone());
        }
        by_cell
            .entry(record.cell_id.clone())
            .or_default()
            .push(record);
    }

    let mut exports = Vec::with_capacity(cell_order.len());
    for cell_id in cell_order {
        let cell_records = by_cell.remove(&cell_id).unwrap_or_default();
        let fallback_model = profile_by_cell.get(cell_id.as_str()).copied();
        let mut rollouts = Vec::with_capacity(cell_records.len());
        for record in cell_records {
            let next_ordinal = case_ordinals.len();
            let ordinal = *case_ordinals
                .entry(record.case_id.clone())
                .or_insert(next_ordinal);
            rollouts.push(project_rollout(record, ordinal, fallback_model));
        }
        let metadata = build_metadata(
            &run.origin.definition.definition_id,
            run.origin.definition.comparability_version,
            run.origin.split,
            &cell_id,
            &rollouts,
            fallback_model,
        );
        exports.push(NemoGymCellExport {
            cell_id,
            metadata,
            rollouts,
        });
    }

    let single_cell_layout = cell_filter_specified || exports.len() == 1;
    let written_dirs = write_nemo_gym_export(output_dir, single_cell_layout, &exports)?;
    for (cell, dir) in exports.iter().zip(written_dirs) {
        writeln!(
            out,
            "exported {} rollout(s) for cell {} to {}",
            cell.rollouts.len(),
            cell.cell_id,
            dir.display()
        )?;
    }
    Ok(())
}

async fn export_slot(
    ctx: &EvalContext,
    run: &RunSummary,
    cell_id: &str,
    slot: &SlotReport,
    latest: &AttemptSummary,
    verdicts_by_id: &RapidHashMap<String, VerdictRecord>,
    options: TranscriptOptions,
) -> ExportRecord {
    let transcript = export_retained_transcript(
        &ctx.runtime,
        &ctx.runs_dir(),
        &TrialLocator {
            trial_node_did: latest.trial_node_did.clone(),
            peer_node_dids: Vec::new(),
            session_id: latest.session_id.clone(),
            home_hint: latest.home_hint.clone(),
        },
        ctx.evaluator.as_ref(),
        latest
            .stages
            .iter()
            .filter_map(|stage| stage.request_id.clone())
            .collect(),
        options,
    )
    .await;
    let (mut transcripts, transcript_usage, transcript_error) = match transcript {
        Ok(transcript) => (transcript.stages, Some(transcript.usage), None),
        Err(error) => (Vec::new(), None, Some(format!("{error:#}"))),
    };
    let stages = latest
        .stages
        .iter()
        .map(|stage| ExportStage {
            completion: stage.clone(),
            verdicts: slot
                .verdicts
                .iter()
                .filter(|verdict| verdict.stage_id == stage.stage_id)
                .map(|verdict| {
                    ExportVerdict::from_slot_and_record(
                        verdict.clone(),
                        verdicts_by_id.get(&verdict.verdict_id),
                    )
                })
                .collect(),
            transcript: stage.request_id.as_deref().and_then(|request_id| {
                transcripts
                    .iter()
                    .position(|transcript| transcript.request_id == request_id)
                    .map(|index| transcripts.remove(index))
            }),
        })
        .collect();
    ExportRecord {
        run_id: run.run_id.clone(),
        definition_id: run.definition.definition_id.clone(),
        comparability_version: run.definition.comparability_version,
        split: run.split,
        cell_id: cell_id.to_owned(),
        case_id: slot.case_id.clone(),
        trial_index: slot.trial_index,
        trial_id: latest.trial_id.clone(),
        attempt: latest.attempt,
        class: slot.class,
        score_bp: slot.score_bp,
        counted: slot.counted,
        usage: latest.usage.clone(),
        transcript_usage,
        redaction: options.redaction,
        stages,
        transcript_error,
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::cli::{EvalScopeArgs, TraceProjectionRedactionArg};

    fn base_args(format: EvalExportFormatArg) -> EvalExportArgs {
        EvalExportArgs {
            run_id: "run-1".to_owned(),
            cell: None,
            cases: Vec::new(),
            trial: None,
            format,
            calls: EvalExportCallsArg::Final,
            redaction: TraceProjectionRedactionArg::Full,
            output_file: None,
            output_dir: None,
            scope: EvalScopeArgs {
                home: None,
                graphql: None,
            },
        }
    }

    #[test]
    fn validate_args_enforces_format_and_output_flags() {
        assert!(validate_args(&base_args(EvalExportFormatArg::Jsonl)).is_ok());

        let mut jsonl_with_dir = base_args(EvalExportFormatArg::Jsonl);
        jsonl_with_dir.output_dir = Some(PathBuf::from("/tmp/out"));
        assert!(validate_args(&jsonl_with_dir).is_err());

        let nemo_no_dir = base_args(EvalExportFormatArg::NemoGym);
        assert!(validate_args(&nemo_no_dir).is_err());

        let mut nemo_with_both = base_args(EvalExportFormatArg::NemoGym);
        nemo_with_both.output_dir = Some(PathBuf::from("/tmp/out"));
        nemo_with_both.output_file = Some(PathBuf::from("/tmp/out.jsonl"));
        assert!(validate_args(&nemo_with_both).is_err());

        let mut nemo_ok = base_args(EvalExportFormatArg::NemoGym);
        nemo_ok.output_dir = Some(PathBuf::from("/tmp/out"));
        assert!(validate_args(&nemo_ok).is_ok());
    }

    #[nuclei::test]
    async fn export_enriches_verdicts_and_writes_single_and_multi_cell_nemo_gym_layouts() {
        use super::super::testing::{eval, executor, Fixture};
        use nuclei::sync::CancellationToken;
        use serde_json::Value;

        let fixture = Fixture::new().await;
        let scripted = executor(&["val-a"]);
        fixture
            .scripted_run("run-ng", &scripted, CancellationToken::new())
            .await;

        let jsonl = eval(&fixture, &["export", "run-ng", "--cell", "baseline"])
            .await
            .unwrap();
        let records: Vec<Value> = jsonl
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert!(!records.is_empty());
        let first_verdict = &records[0]["stages"][0]["verdicts"][0];
        assert!(
            first_verdict.get("raw").is_some_and(|raw| !raw.is_null()),
            "jsonl export preserves VerdictRecord.raw: {first_verdict}"
        );

        let tempdir = tempfile::tempdir().unwrap();
        let multi_dir = tempdir.path().join("multi");
        let multi_str = multi_dir.display().to_string();
        let summary = eval(
            &fixture,
            &[
                "export",
                "run-ng",
                "--format",
                "nemo-gym",
                "--output-dir",
                &multi_str,
            ],
        )
        .await
        .unwrap();
        assert!(summary.contains("baseline"), "{summary}");
        assert!(summary.contains("candidate"), "{summary}");
        for cell in ["baseline", "candidate"] {
            let meta_path = multi_dir.join(cell).join("eval_metadata.json");
            let rollouts_path = multi_dir.join(cell).join("rollouts.jsonl");
            assert!(meta_path.is_file(), "missing {}", meta_path.display());
            assert!(
                rollouts_path.is_file(),
                "missing {}",
                rollouts_path.display()
            );
            let meta: Value = serde_json::from_slice(&std::fs::read(&meta_path).unwrap()).unwrap();
            assert_eq!(meta["model"], Value::String("local".to_owned()));
            assert_eq!(
                meta["dataset"],
                Value::String(format!("cli-def@v1:validation:{cell}"))
            );
        }

        let single_dir = tempdir.path().join("single");
        let single_str = single_dir.display().to_string();
        eval(
            &fixture,
            &[
                "export",
                "run-ng",
                "--cell",
                "baseline",
                "--format",
                "nemo-gym",
                "--output-dir",
                &single_str,
            ],
        )
        .await
        .unwrap();
        assert!(single_dir.join("eval_metadata.json").is_file());
        let lines = std::fs::read_to_string(single_dir.join("rollouts.jsonl")).unwrap();
        let rollouts: Vec<Value> = lines
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert!(!rollouts.is_empty());
        let failed = rollouts
            .iter()
            .find(|row| row["_ng_task_id"]["task_id"] == "val-a")
            .expect("failing val-a rollout");
        assert_eq!(failed["reward"], Value::from(0.0));
        assert_eq!(failed["evaluation_completed"], Value::Bool(true));
        assert!(failed["test_results"]["stages"][0]["verdicts"][0]["raw"].is_object());
        let passed = rollouts
            .iter()
            .find(|row| row["_ng_task_id"]["task_id"] == "val-b")
            .expect("passing val-b rollout");
        assert_eq!(passed["reward"], Value::from(1.0));
    }
}
