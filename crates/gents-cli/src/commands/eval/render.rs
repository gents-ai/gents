use std::io::{self, Write};

use crate::shared::wire;
use gents::eval::{SubjectUsage, ToolCount, TrialUsage};
use gents_eval::optimization::Decision;
use gents_eval::report::{
    CaseView, CheckDiff, Comparison, EvalReport, SideTrial, SlotClass, SlotCounts, SlotReport,
    SlotScore, StageDiff, SubjectSpend,
};
use gents_eval::runner::divergence::{Divergence, Severity};
use gents_eval::runner::{
    is_fresh, EvidenceRecord, GoalEntry, LiveSnapshot, Progress, RunView, ToolTally, SCHEMAS_GOAL,
    STALE_WINDOW,
};
use serde::Serialize;

use super::frame::{compact, duration, short_id};
use super::inspect::{ListRow, TrialView};

pub(crate) fn percent(bp: Option<u32>) -> String {
    bp.map_or_else(
        || "-".to_owned(),
        |bp| format!("{}.{:02}%", bp / 100, bp % 100),
    )
}

fn count(value: Option<u64>) -> String {
    value.map_or_else(|| "-".to_owned(), |value| value.to_string())
}

fn tokens(usage: &TrialUsage) -> String {
    format!(
        "{}/{}",
        count(usage.input_tokens),
        count(usage.output_tokens)
    )
}

pub(crate) fn counts_inline(counts: &SlotCounts) -> String {
    format!(
        "pass {} fail {} unknown {} not_evidence {} abandoned {} planned {}",
        counts.pass,
        counts.fail,
        counts.unknown,
        counts.not_evidence,
        counts.abandoned,
        counts.planned
    )
}

/// Every report opens by saying whether the run tests the Engineer a
/// production node runs, and how it does not.
fn divergence_banner(divergences: Option<&[Divergence]>, out: &mut dyn Write) -> io::Result<()> {
    let Some(divergences) = divergences else {
        return writeln!(
            out,
            "divergences: not recorded; this run was frozen before runs recorded how they differ from a production node"
        );
    };
    if divergences.is_empty() {
        return writeln!(
            out,
            "divergences: none; the subject and conditions are the Engineer `gents init --engineer` makes, as a production node runs it"
        );
    }
    let narrows = divergences
        .iter()
        .filter(|divergence| divergence.severity == Severity::Narrows)
        .count();
    let rule = "!".repeat(78);
    writeln!(out, "{rule}")?;
    writeln!(
        out,
        "!! NOT THE SHIPPED ENGINEER: {narrows} difference(s) that remove, narrow or replace what it ships, {} addition(s)",
        divergences.len() - narrows
    )?;
    let mut sorted: Vec<&Divergence> = divergences.iter().collect();
    sorted.sort_by(|a, b| (a.severity, &a.cell, &a.kind).cmp(&(b.severity, &b.cell, &b.kind)));
    for divergence in sorted {
        let severity = match divergence.severity {
            Severity::Narrows => "NARROWS",
            Severity::Adds => "ADDS",
        };
        let cell = divergence
            .cell
            .as_deref()
            .map(|cell| format!("[{cell}] "))
            .unwrap_or_default();
        writeln!(
            out,
            "!! {severity:<7} {cell}{}: {}",
            divergence.kind, divergence.detail
        )?;
    }
    writeln!(out, "{rule}")
}

pub(crate) fn report_table(report: &EvalReport, out: &mut dyn Write) -> io::Result<()> {
    divergence_banner(report.divergences.as_deref(), out)?;
    let run = &report.run;
    writeln!(
        out,
        "run {} definition {} v{} split {} purpose {}",
        run.run_id,
        run.definition.definition_id,
        run.definition.comparability_version,
        wire(&run.split),
        run.purpose
    )?;
    writeln!(
        out,
        "created {} trials_per_case {} seed_base {} concurrency {} source {}{}",
        run.created_at,
        run.trials_per_case,
        run.seed_base,
        run.concurrency,
        run.source_commit,
        if run.source_dirty { " (dirty)" } else { "" }
    )?;
    if let Some(invalidation) = &run.invalidated {
        writeln!(
            out,
            "invalidated {} by {}: {}",
            invalidation.at, invalidation.by, invalidation.reason
        )?;
    }
    if report.definition_changed {
        writeln!(
            out,
            "the installed eval definition has changed since this run froze it; this report reads the run's frozen copy"
        )?;
    }
    writeln!(out)?;
    writeln!(
        out,
        "{:<16} {:>5} {:>5} {:>7} {:>12} {:>9} {:>7} {:>8} {:>9} {:>13}",
        "cell",
        "pass",
        "fail",
        "unknown",
        "not_evidence",
        "abandoned",
        "planned",
        "attempts",
        "headline",
        "tokens_in/out"
    )?;
    for cell in &report.cells {
        let counts = &cell.counts;
        writeln!(
            out,
            "{:<16} {:>5} {:>5} {:>7} {:>12} {:>9} {:>7} {:>8} {:>9} {:>13}",
            cell.cell_id,
            counts.pass,
            counts.fail,
            counts.unknown,
            counts.not_evidence,
            counts.abandoned,
            counts.planned,
            cell.attempts,
            percent(cell.headline_bp),
            tokens(&cell.usage)
        )?;
    }
    writeln!(out)?;
    writeln!(
        out,
        "{:<16} {:<24} {:<14} {:>9}  counts",
        "cell", "case", "reducer", "mean"
    )?;
    for cell in &report.cells {
        for case in &cell.cases {
            writeln!(
                out,
                "{:<16} {:<24} {:<14} {:>9}  {}",
                cell.cell_id,
                case.case_id,
                wire(&case.reducer),
                percent(case.mean_bp),
                counts_inline(&case.counts)
            )?;
        }
    }
    writeln!(out)?;
    subject_table(report, out)?;
    writeln!(out)?;
    writeln!(
        out,
        "exposure {} (non-invalidated runs of {} v{} on the {} split)",
        report.exposure,
        run.definition.definition_id,
        run.definition.comparability_version,
        wire(&run.split)
    )
}

fn seconds(millis: Option<u64>) -> String {
    millis.map_or_else(
        || "-".to_owned(),
        |millis| format!("{}.{}s", millis / 1_000, millis % 1_000 / 100),
    )
}

fn millis(millis: Option<u64>) -> String {
    millis.map_or_else(|| "-".to_owned(), |millis| format!("{millis}ms"))
}

fn subject_table(report: &EvalReport, out: &mut dyn Write) -> io::Result<()> {
    writeln!(
        out,
        "subject's own work per trial (medians; tokens_in/out above is every call in the trial homes)"
    )?;
    writeln!(
        out,
        "{:<16} {:<8} {:>6} {:>12} {:>12} {:>9} {:>8} {:>6} {:>12} {:>12} {:>8} {:>10} {:>10}",
        "cell",
        "set",
        "trials",
        "first_prompt",
        "tool_schemas",
        "input",
        "output",
        "turns",
        "tools d/s/in",
        "failed d/s/in",
        "wall",
        "first_ttft",
        "ttft"
    )?;
    let run = (report.cells.len() > 1).then_some(("run", &report.subject_usage));
    for (label, summary) in report
        .cells
        .iter()
        .map(|cell| (cell.cell_id.as_str(), &cell.subject_usage))
        .chain(run)
    {
        for (set, spend) in [
            ("evidence", &summary.evidence),
            ("passing", &summary.passing),
        ] {
            subject_row(label, set, spend, out)?;
        }
    }
    Ok(())
}

fn subject_row(
    label: &str,
    set: &str,
    spend: &SubjectSpend,
    out: &mut dyn Write,
) -> io::Result<()> {
    let median = |name: &str| spend.figures.get(name).and_then(|figure| figure.median);
    let split = |names: [&str; 3]| {
        names
            .iter()
            .map(|name| count(median(name)))
            .collect::<Vec<_>>()
            .join("/")
    };
    writeln!(
        out,
        "{:<16} {:<8} {:>6} {:>12} {:>12} {:>9} {:>8} {:>6} {:>12} {:>12} {:>8} {:>10} {:>10}",
        label,
        set,
        spend.trials,
        count(median("first_request_prompt_tokens")),
        count(median("first_request_tool_schema_estimate")),
        count(median("input_tokens")),
        count(median("output_tokens")),
        count(median("model_turns")),
        split(["direct_tool_calls", "script_calls", "inside_script_calls"]),
        split([
            "failed_direct_tool_calls",
            "failed_script_calls",
            "failed_inside_script_calls"
        ]),
        seconds(median("wall_ms")),
        millis(median("first_request_first_token_ms")),
        millis(median("median_first_token_ms"))
    )
}

fn tool_count(label: &str, count: &ToolCount) -> String {
    format!("{label} {} ({} failed)", count.calls, count.failed)
}

fn subject_lines(subject: &SubjectUsage, out: &mut dyn Write) -> io::Result<()> {
    let turns = &subject.turns;
    writeln!(
        out,
        "subject requests {} turns {} tokens {} cached {} unreported {} compaction {} tokens {}",
        subject.requests,
        turns.calls,
        tokens(&TrialUsage {
            input_tokens: turns.input_tokens,
            output_tokens: turns.output_tokens,
            database_ms: None,
        }),
        count(turns.cached_input_tokens),
        turns.unreported,
        subject.compaction.calls,
        tokens(&TrialUsage {
            input_tokens: subject.compaction.input_tokens,
            output_tokens: subject.compaction.output_tokens,
            database_ms: None,
        })
    )?;
    if let Some(first) = &subject.first_request {
        let estimate = first.estimate.as_ref().map_or_else(
            || "-".to_owned(),
            |estimate| {
                format!(
                    "messages {} documents {} tool_schemas {} other {} ({})",
                    estimate.messages,
                    estimate.documents,
                    estimate.tool_schemas,
                    estimate.additional_parameters + estimate.output_schema,
                    estimate.estimator
                )
            },
        );
        writeln!(
            out,
            "subject first_request prompt_tokens {} estimate {estimate}",
            count(first.prompt_tokens)
        )?;
    }
    let tools = &subject.tool_calls;
    writeln!(
        out,
        "subject tools {} {} {}",
        tool_count("direct", &tools.direct),
        tool_count("script", &tools.script),
        tool_count("inside_script", &tools.inside_script)
    )?;
    writeln!(
        out,
        "subject wall {} model {} tool {}",
        seconds(subject.wall_ms),
        seconds(subject.model_ms),
        seconds(subject.tool_ms)
    )?;
    writeln!(
        out,
        "subject first_token first_request {} median {}",
        millis(
            subject
                .first_request
                .as_ref()
                .and_then(|first| first.first_token_ms)
        ),
        millis(subject.median_first_token_ms)
    )
}

pub(crate) fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KiB", "MiB", "GiB", "TiB"];
    if bytes < 1024 {
        return format!("{bytes}B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1}{}", UNITS[unit])
}

pub(crate) fn list_table(rows: &[ListRow], out: &mut dyn Write) -> io::Result<()> {
    writeln!(
        out,
        "{:<28} {:<24} {:<11} {:<24} {:<21} {:<11} {:<9} cells",
        "run_id", "definition", "split", "purpose", "created", "invalidated", "size"
    )?;
    for row in rows {
        let cells = match &row.report_error {
            Some(error) => format!("report unavailable: {error}"),
            None => row
                .cells
                .iter()
                .map(|cell| format!("{}[{}]", cell.cell_id, counts_inline(&cell.counts)))
                .collect::<Vec<_>>()
                .join(" "),
        };
        writeln!(
            out,
            "{:<28} {:<24} {:<11} {:<24} {:<21} {:<11} {:<9} {}",
            row.run_id,
            format!("{}@v{}", row.definition_id, row.comparability_version),
            wire(&row.split),
            row.purpose,
            row.created_at,
            if row.invalidated.is_some() {
                "yes"
            } else {
                "no"
            },
            match (row.size_bytes, &row.size_error) {
                (Some(bytes), _) => human_bytes(bytes),
                (None, Some(_)) => "?".to_owned(),
                (None, None) => "-".to_owned(),
            },
            cells
        )?;
    }
    Ok(())
}

pub(crate) fn trial_text(view: &TrialView, out: &mut dyn Write) -> io::Result<()> {
    let slot = &view.slot;
    writeln!(
        out,
        "run {} cell {} case {} trial {} class {} attempts {}",
        view.run_id,
        view.cell_id,
        slot.case_id,
        slot.trial_index,
        wire(&slot.class),
        slot.attempts
    )?;
    if let Some(latest) = &slot.latest {
        writeln!(
            out,
            "attempt {} trial_id {} agent {} session {}",
            latest.attempt, latest.trial_id, latest.trial_node_did, latest.session_id
        )?;
        writeln!(
            out,
            "home {}",
            view.home
                .as_ref()
                .map_or_else(|| "-".to_owned(), |home| home.display().to_string())
        )?;
        writeln!(
            out,
            "evidence_digest {}",
            latest.evidence_digest.as_deref().unwrap_or("-")
        )?;
        if let Some(subject) = &latest.subject_usage {
            subject_lines(subject, out)?;
        }
        for stage in &latest.stages {
            writeln!(
                out,
                "stage {} terminal {} kind {}",
                stage.stage_id,
                stage
                    .terminal_state
                    .as_ref()
                    .map_or_else(|| "-".to_owned(), wire),
                stage
                    .failure_kind
                    .map_or_else(|| "-".to_owned(), |kind| kind.as_str().to_owned())
            )?;
        }
    }
    for verdict in &view.verdicts {
        writeln!(
            out,
            "verdict {} {} {} score {} reason {}{}{}",
            verdict.check,
            wire(&verdict.tier),
            verdict.kind.as_str(),
            verdict
                .score_bp
                .map_or_else(|| "-".to_owned(), |score| score.to_string()),
            verdict.reason_code.as_deref().unwrap_or("-"),
            verdict
                .detail
                .as_ref()
                .map_or_else(String::new, |detail| format!(": {detail}")),
            verdict
                .regrade_of
                .as_ref()
                .map_or_else(String::new, |id| format!(" (regrades {id})"))
        )?;
    }
    if let Some(requests) = &view.requests {
        writeln!(out, "requests {}", requests.len())?;
        for retained in requests {
            let request = &retained.request;
            writeln!(
                out,
                "request {} document {} session {} state {}",
                request.request_id,
                retained.request_doc_id,
                request.session_id.as_deref().unwrap_or("-"),
                request
                    .lifecycle_state
                    .map_or_else(|| "-".to_owned(), |state| wire(&state)),
            )?;
            for (label, value) in [
                ("retry_root", request.retry_root_request.as_deref()),
                ("retry_parent", request.retry_parent_request.as_deref()),
                (
                    "parent_request",
                    request.caused_by_parent_request_id.as_deref(),
                ),
                (
                    "parent_request_document",
                    request.caused_by_parent_request_doc_id.as_deref(),
                ),
                (
                    "parent_tool_call",
                    request.caused_by_parent_tool_call_id.as_deref(),
                ),
                (
                    "parent_tool_document",
                    request.caused_by_parent_tool_call_doc_id.as_deref(),
                ),
                (
                    "source_request",
                    request.runtime_source_request_id.as_deref(),
                ),
                ("source_kind", request.runtime_source_kind.as_deref()),
                ("trigger", request.caused_by_trigger_id.as_deref()),
                (
                    "source_document",
                    request.caused_by_source_doc_id.as_deref(),
                ),
                ("correlation", request.caused_by_correlation.as_deref()),
            ] {
                if let Some(value) = value {
                    writeln!(out, "  {label} {value}")?;
                }
            }
            if let Some(content) = &request.content {
                writeln!(out, "  content:\n{content}")?;
            }
            if let Some(input) = &request.input {
                writeln!(
                    out,
                    "  input {}",
                    serde_json::to_string(input).map_err(io::Error::other)?
                )?;
            }
        }
    }
    Ok(())
}

pub(crate) fn signed_percent(bp: Option<i64>) -> String {
    bp.map_or_else(
        || "-".to_owned(),
        |bp| {
            let sign = if bp < 0 { "-" } else { "+" };
            let magnitude = bp.unsigned_abs();
            format!("{sign}{}.{:02}%", magnitude / 100, magnitude % 100)
        },
    )
}

pub(crate) fn decision_label(decision: &Decision) -> String {
    match decision {
        Decision::Accept => "accept".to_owned(),
        Decision::Reject(reason) => format!("reject({})", wire(reason)),
        Decision::Inconclusive(reason) => format!("inconclusive({})", wire(reason)),
    }
}

fn yes(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}

fn yes_or(value: Option<bool>, absent: &'static str) -> &'static str {
    value.map_or(absent, yes)
}

pub(crate) fn comparison_table(comparison: &Comparison, out: &mut dyn Write) -> io::Result<()> {
    if comparison
        .policy
        .as_ref()
        .is_some_and(|policy| !policy.calibrated)
    {
        writeln!(out, "{}", super::UNCALIBRATED_BANNER)?;
    }
    writeln!(
        out,
        "compare {} v{}: baseline {}/{} candidate {}/{}",
        comparison.comparability.definition_id,
        comparison.comparability.comparability_version,
        comparison.baseline_run,
        comparison.baseline_cell,
        comparison.candidate_run,
        comparison.candidate_cell
    )?;
    writeln!(
        out,
        "{:<24} {:>5} {:>9} {:>9} {:>9}",
        "case", "pairs", "baseline", "candidate", "diff"
    )?;
    for case in &comparison.cases {
        writeln!(
            out,
            "{:<24} {:>5} {:>9} {:>9} {:>9}",
            case.case_id,
            case.pairs,
            percent(case.baseline_mean_bp),
            percent(case.candidate_mean_bp),
            signed_percent(case.diff_bp)
        )?;
    }
    writeln!(
        out,
        "improved {} tied {} worsened {} mean_diff {} pairs {} dropped_baseline {} dropped_candidate {} imputed {} p {}",
        comparison.improved,
        comparison.tied,
        comparison.worsened,
        signed_percent(comparison.mean_diff_bp),
        comparison.pairs,
        comparison.dropped_baseline,
        comparison.dropped_candidate,
        comparison.imputed,
        comparison
            .p_ppm
            .map_or_else(|| "-".to_owned(), |p| format!("{p}ppm"))
    )?;
    if let Some(policy) = &comparison.policy {
        let gates = &policy.gates;
        writeln!(
            out,
            "policy {}: {} (alpha {}ppm, calibrated {})",
            policy.report.policy_version,
            decision_label(&policy.report.decision),
            policy.report.alpha_effective_ppm,
            yes(policy.calibrated)
        )?;
        writeln!(
            out,
            "gates sufficient {} no_case_regression {} cost_ok {} significant {} min_effect {}",
            yes(gates.sufficient),
            yes(gates.no_case_regression),
            yes_or(gates.cost_ok, "skipped"),
            yes(gates.significant),
            yes_or(gates.min_effect, "undetermined")
        )?;
    }
    writeln!(
        out,
        "subject's own work on passing trials (medians; not gated)"
    )?;
    writeln!(
        out,
        "{:<34} {:>9} {:>9} {:>9} {:>6} {:>13}",
        "figure", "baseline", "candidate", "change", "paired", "paired_change"
    )?;
    for change in &comparison.subject_usage {
        let signed =
            |value: Option<i64>| value.map_or_else(|| "-".to_owned(), |value| format!("{value:+}"));
        writeln!(
            out,
            "{:<34} {:>9} {:>9} {:>9} {:>6} {:>13}",
            change.figure,
            count(change.baseline_median),
            count(change.candidate_median),
            signed(change.change),
            change.paired,
            signed(change.paired_median_change)
        )?;
    }
    Ok(())
}

#[derive(Debug, Serialize)]
#[serde(tag = "by", content = "rows", rename_all = "snake_case")]
pub(crate) enum Breakdown {
    Check(Vec<CheckDiff>),
    Stage(Vec<StageDiff>),
}

pub(crate) fn breakdown_table(breakdown: &Breakdown, out: &mut dyn Write) -> io::Result<()> {
    let (label, rows): (&str, Vec<CheckDiff>) = match breakdown {
        Breakdown::Check(rows) => ("check", rows.clone()),
        Breakdown::Stage(rows) => (
            "stage",
            rows.iter()
                .map(|row| CheckDiff {
                    check: row.stage_id.clone(),
                    cases: row.cases,
                    pairs: row.pairs,
                    mean_diff_bp: row.mean_diff_bp,
                    improved: row.improved,
                    tied: row.tied,
                    worsened: row.worsened,
                })
                .collect(),
        ),
    };
    writeln!(out)?;
    if rows.is_empty() {
        return writeln!(out, "no {label} scored on both sides of any pair");
    }
    writeln!(
        out,
        "{:<28} {:>5} {:>5} {:>9} {:>8} {:>4} {:>8}",
        label, "cases", "pairs", "mean_diff", "improved", "tied", "worsened"
    )?;
    for row in &rows {
        writeln!(
            out,
            "{:<28} {:>5} {:>5} {:>9} {:>8} {:>4} {:>8}",
            row.check,
            row.cases,
            row.pairs,
            signed_percent(row.mean_diff_bp),
            row.improved,
            row.tied,
            row.worsened
        )?;
    }
    Ok(())
}

fn slot_score(score: SlotScore) -> String {
    match score {
        SlotScore::Absent => "absent".to_owned(),
        SlotScore::NotEvidence => "not_evidence".to_owned(),
        SlotScore::Unknown => "unknown".to_owned(),
        SlotScore::Scored(bp) => percent(Some(bp)),
    }
}

fn side_label(side: Option<&SideTrial>) -> String {
    side.map_or_else(
        || "absent".to_owned(),
        |side| format!("{} {}", wire(&side.class), slot_score(side.score)),
    )
}

pub(crate) fn case_view_text(view: &CaseView, out: &mut dyn Write) -> io::Result<()> {
    let summary = &view.summary;
    writeln!(out)?;
    writeln!(
        out,
        "case {} pairs {} baseline {} candidate {} diff {}",
        view.case_id,
        summary.pairs,
        percent(summary.baseline_mean_bp),
        percent(summary.candidate_mean_bp),
        signed_percent(summary.diff_bp)
    )?;
    for trial in &view.trials {
        writeln!(
            out,
            "#{} baseline {} candidate {}",
            trial.trial_index,
            side_label(trial.baseline.as_ref()),
            side_label(trial.candidate.as_ref())
        )?;
        for (arm, side) in [
            ("baseline", &trial.baseline),
            ("candidate", &trial.candidate),
        ] {
            for verdict in side.iter().flat_map(|side| &side.verdicts) {
                writeln!(
                    out,
                    "  {arm} {}/{} {} score {} reason {}",
                    verdict.stage_id,
                    verdict.check,
                    verdict.kind.as_str(),
                    verdict
                        .score_bp
                        .map_or_else(|| "-".to_owned(), |score| score.to_string()),
                    verdict.reason_code.as_deref().unwrap_or("-")
                )?;
            }
        }
    }
    Ok(())
}

fn age(timestamp: &str, now: chrono::DateTime<chrono::Utc>) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(timestamp)
        .ok()
        .map(|then| {
            (now - then.with_timezone(&chrono::Utc))
                .num_seconds()
                .max(0)
        })
}

fn staleness(
    fresh: bool,
    pid: u32,
    written_at: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> String {
    if fresh {
        String::new()
    } else if !gents_eval::runner::host_alive(pid) {
        format!(" stale: pid {pid} is not running")
    } else {
        format!(
            " stale: pid {pid} has not refreshed it for {}",
            age(written_at, now).map_or_else(
                || "an unknown time".to_owned(),
                |seconds| format!("{seconds}s")
            )
        )
    }
}

pub(crate) fn in_flight(
    progress: Option<&Progress>,
    now: chrono::DateTime<chrono::Utc>,
    out: &mut dyn Write,
) -> io::Result<()> {
    let Some(progress) = progress else {
        return writeln!(out, "no progress file: showing finished slots only");
    };
    if let Some(holder) = &progress.holder {
        writeln!(
            out,
            "held by pid {}{}",
            holder.pid,
            staleness(
                holder.is_fresh(STALE_WINDOW),
                holder.pid,
                &holder.written_at,
                now
            )
        )?;
    }
    if progress.slots.is_empty() {
        return writeln!(out, "in flight: none");
    }
    writeln!(out, "in flight: {}", progress.slots.len())?;
    for (trial_id, slot) in &progress.slots {
        let elapsed = age(&slot.started_at, now).map_or_else(
            || "?".to_owned(),
            |seconds| duration(seconds.unsigned_abs()),
        );
        writeln!(
            out,
            "  {} {} #{} attempt {} stage {} for {} ({}){}",
            slot.cell_id,
            slot.case_id,
            slot.trial_index,
            slot.attempt,
            slot.stage_id.as_deref().unwrap_or("-"),
            elapsed,
            short_id(trial_id),
            staleness(
                is_fresh(slot, STALE_WINDOW),
                slot.pid,
                &slot.written_at,
                now
            )
        )?;
        match &slot.live {
            Some(live) => snapshot_lines(live, &slot.goal, out)?,
            None if !slot.goal.is_empty() => {
                wrapped(out, "    goal", goal_items(&slot.goal, None))?;
            }
            None => {}
        }
    }
    Ok(())
}

pub(crate) fn finished(view: &RunView, limit: usize, out: &mut dyn Write) -> io::Result<()> {
    let mut rows: Vec<(&str, &SlotReport, Option<&EvidenceRecord>)> = view
        .report
        .cells
        .iter()
        .flat_map(|cell| {
            cell.slots
                .iter()
                .map(move |slot| (cell.cell_id.as_str(), slot))
        })
        .filter(|(_, slot)| {
            !matches!(slot.class, SlotClass::Planned | SlotClass::Abandoned)
                && slot.latest.is_some()
        })
        .map(|(cell_id, slot)| {
            let record = slot
                .latest
                .as_ref()
                .and_then(|latest| view.trials.get(&latest.trial_id));
            (cell_id, slot, record)
        })
        .collect();
    if rows.is_empty() {
        return writeln!(out, "finished: none");
    }
    rows.sort_by(|left, right| {
        let ended =
            |record: Option<&EvidenceRecord>| record.and_then(|record| record.ended_at.clone());
        ended(right.2).cmp(&ended(left.2))
    });
    let total = rows.len();
    if total > limit {
        writeln!(out, "finished: {total} (latest {limit} shown)")?;
    } else {
        writeln!(out, "finished: {total}")?;
    }
    for (cell_id, slot, record) in rows.into_iter().take(limit) {
        let latest = slot
            .latest
            .as_ref()
            .expect("filtered to slots with an attempt");
        let ended = record
            .and_then(|record| record.ended_at.as_deref())
            .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
            .map_or_else(String::new, |at| {
                format!(" ended {}", at.format("%H:%M:%S"))
            });
        writeln!(
            out,
            "  {cell_id} {} #{} attempt {} {} {}{ended} ({})",
            slot.case_id,
            slot.trial_index,
            latest.attempt,
            wire(&slot.class),
            percent(slot.score_bp),
            short_id(&latest.trial_id)
        )?;
        match record.and_then(|record| record.live.as_ref()) {
            Some(live) => snapshot_lines(live, record.map_or(&[][..], |r| &r.goal), out)?,
            None => writeln!(out, "    tokens {}", tokens(&latest.usage))?,
        }
        for verdict in &slot.verdicts {
            writeln!(
                out,
                "    {}/{} {}: {}({})",
                verdict.stage_id,
                verdict.check,
                verdict.kind.as_str(),
                verdict
                    .detail
                    .as_ref()
                    .map_or_else(String::new, |detail| format!("{detail} ")),
                verdict.reason_code.as_deref().unwrap_or("-"),
            )?;
        }
    }
    Ok(())
}

const TOP_TOOLS: usize = 5;

const WIDTH: usize = 118;

fn snapshot_lines(live: &LiveSnapshot, goal: &[GoalEntry], out: &mut dyn Write) -> io::Result<()> {
    writeln!(
        out,
        "    {} tokens {}/{} requests {} turns {} tools {} ok {} failed",
        duration(live.elapsed_secs),
        compact(live.input_tokens),
        compact(live.output_tokens),
        live.requests,
        live.model_turns,
        live.tool_calls.saturating_sub(live.failed_tool_calls),
        live.failed_tool_calls
    )?;
    let mut tools: Vec<(&String, &ToolTally)> = live.tools.iter().collect();
    tools.sort_by(|left, right| right.1.calls.cmp(&left.1.calls).then(left.0.cmp(right.0)));
    if !tools.is_empty() {
        let mut items: Vec<String> = tools
            .iter()
            .take(TOP_TOOLS)
            .map(|(name, tally)| match tally.failed {
                0 => format!("{name} {}", tally.calls),
                failed => format!("{name} {} ({failed} failed)", tally.calls),
            })
            .collect();
        if tools.len() > TOP_TOOLS {
            items.push(format!("+{} more", tools.len() - TOP_TOOLS));
        }
        wrapped(out, "    top tools", items)?;
    }
    if let Some(last) = &live.last_tool {
        let state = if last.failed() {
            "failed"
        } else {
            last.state.as_deref().unwrap_or("-")
        };
        let line = format!(
            "    last tool {} {state}: {}",
            last.tool_name,
            last.result.as_deref().unwrap_or("")
        );
        let line = match line.char_indices().nth(WIDTH) {
            Some((at, _)) => format!("{}…", &line[..at]),
            None => line,
        };
        writeln!(out, "{line}")?;
    }
    if !goal.is_empty() {
        wrapped(out, "    goal", goal_items(goal, Some(live)))?;
    }
    let in_goal = |collection: &str| goal.iter().any(|entry| entry.collection == collection);
    let others: Vec<String> = live
        .documents
        .iter()
        .filter(|(collection, _)| !in_goal(collection))
        .map(|(collection, rows)| format!("{collection} {rows}"))
        .chain(
            (!goal.iter().any(|entry| entry.collection == SCHEMAS_GOAL))
                .then(|| format!("{SCHEMAS_GOAL} {}", live.schemas.len())),
        )
        .collect();
    wrapped(out, "    docs", others)
}

fn goal_items(goal: &[GoalEntry], live: Option<&LiveSnapshot>) -> Vec<String> {
    goal.iter()
        .map(|entry| {
            let observed = live.and_then(|live| entry.observed(live));
            let name = match &entry.capture {
                Some(capture)
                    if goal
                        .iter()
                        .filter(|other| other.collection == entry.collection)
                        .count()
                        > 1 =>
                {
                    format!("{}[{capture}]", entry.collection)
                }
                _ => entry.collection.clone(),
            };
            let met = observed.is_some_and(|observed| entry.met(observed));
            format!(
                "{name} {}{}",
                entry.label(observed),
                if met { " ✓" } else { "" }
            )
        })
        .collect()
}

fn wrapped(out: &mut dyn Write, label: &str, items: Vec<String>) -> io::Result<()> {
    if items.is_empty() {
        return Ok(());
    }
    let indent = " ".repeat(label.chars().count());
    let mut line = label.to_owned();
    let mut first = true;
    for item in items {
        let separator = if first { " " } else { "  " };
        if !first && line.chars().count() + separator.len() + item.chars().count() > WIDTH {
            writeln!(out, "{line}")?;
            line = format!("{indent} {item}");
        } else {
            line.push_str(separator);
            line.push_str(&item);
        }
        first = false;
    }
    writeln!(out, "{line}")
}
