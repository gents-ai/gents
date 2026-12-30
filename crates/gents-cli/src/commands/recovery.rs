use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use gents_protocol::startup_recovery::{read_startup_recovery_report, StartupRecoveryReport};
use gents_service::boot_sentinel::{
    add_quarantine, fenced_subsystems_for_policy, list_recovery_bundles, promote_sentinel,
    read_boot_sentinel, read_crash_history, read_latest_recovery_bundle, read_quarantine,
    read_recovery_bundle, recovery_dir_path, remove_quarantine, subsystem_policy, BootPosture,
    CrashHistory, QuarantineKind, QuarantineList, RecoveryBundle, CRASH_HISTORY_SCHEMA_VERSION,
    QUARANTINE_SCHEMA_VERSION, RECOVERY_BUNDLE_FILE_SUFFIX,
};
use gents_service::home_state::{read_init_config, resolve_home_dir};
use serde_json::{json, Value};

use crate::cli::args::{
    RecoveryCommand, RecoveryExportBundleArgs, RecoveryInspectArgs, RecoveryPromoteArgs,
    RecoveryQuarantineArgs, RecoveryStatusArgs, RecoveryUnquarantineArgs,
};
use crate::cli::output_format::TextJsonOutputFormat;
use crate::{print_json, require_non_empty};

pub(crate) async fn dispatch(command: RecoveryCommand) -> Result<()> {
    match command {
        RecoveryCommand::Status(args) => status(args).await,
        RecoveryCommand::Inspect(args) => inspect(args).await,
        RecoveryCommand::Promote(args) => promote(args).await,
        RecoveryCommand::Quarantine(args) => quarantine(args).await,
        RecoveryCommand::Unquarantine(args) => unquarantine(args).await,
        RecoveryCommand::ExportBundle(args) => export_bundle(args).await,
    }
}

async fn status(args: RecoveryStatusArgs) -> Result<()> {
    let home_dir = resolve_home_dir(args.home.as_deref());
    let output = args.output;
    let payload = nuclei::task::spawn_blocking(move || build_status_payload(&home_dir)).await;
    match output {
        TextJsonOutputFormat::Json => print_json(&payload),
        TextJsonOutputFormat::Text => {
            print!("{}", format_status_text(&payload));
            Ok(())
        }
    }
}

async fn inspect(args: RecoveryInspectArgs) -> Result<()> {
    let home_dir = resolve_home_dir(args.home.as_deref());
    let bundle_ref = args.bundle;
    let output = args.output;
    let payload = nuclei::task::spawn_blocking(move || {
        build_inspect_payload(&home_dir, bundle_ref.as_deref())
    })
    .await?;
    match output {
        TextJsonOutputFormat::Json => print_json(&payload),
        TextJsonOutputFormat::Text => {
            print!("{}", format_inspect_text(&payload));
            Ok(())
        }
    }
}

async fn promote(args: RecoveryPromoteArgs) -> Result<()> {
    let home_dir = resolve_home_dir(args.home.as_deref());
    let output = args.output;
    let payload = nuclei::task::spawn_blocking(move || run_promote(&home_dir)).await?;
    match output {
        TextJsonOutputFormat::Json => print_json(&payload),
        TextJsonOutputFormat::Text => {
            if let Some(message) = payload.get("message").and_then(Value::as_str) {
                println!("{message}");
            }
            Ok(())
        }
    }
}

async fn quarantine(args: RecoveryQuarantineArgs) -> Result<()> {
    let id = require_non_empty("id", &args.id)?.to_owned();
    let reason = args.reason.trim().to_owned();
    let home_dir = resolve_home_dir(args.home.as_deref());
    let kind = args.kind.into_kind();
    let output = args.output;
    let payload =
        nuclei::task::spawn_blocking(move || run_quarantine(&home_dir, kind, &id, &reason)).await?;
    match output {
        TextJsonOutputFormat::Json => print_json(&payload),
        TextJsonOutputFormat::Text => {
            if let Some(message) = payload.get("message").and_then(Value::as_str) {
                println!("{message}");
            }
            Ok(())
        }
    }
}

async fn unquarantine(args: RecoveryUnquarantineArgs) -> Result<()> {
    let id = require_non_empty("id", &args.id)?.to_owned();
    let home_dir = resolve_home_dir(args.home.as_deref());
    let kind = args.kind.into_kind();
    let output = args.output;
    let payload =
        nuclei::task::spawn_blocking(move || run_unquarantine(&home_dir, kind, &id)).await?;
    match output {
        TextJsonOutputFormat::Json => print_json(&payload),
        TextJsonOutputFormat::Text => {
            if let Some(message) = payload.get("message").and_then(Value::as_str) {
                println!("{message}");
            }
            Ok(())
        }
    }
}

async fn export_bundle(args: RecoveryExportBundleArgs) -> Result<()> {
    let home_dir = resolve_home_dir(args.home.as_deref());
    let bundle_ref = args.bundle;
    let out_path = args.out;
    let bundle = nuclei::task::spawn_blocking(move || {
        load_or_synthesize_bundle(&home_dir, bundle_ref.as_deref())
    })
    .await?;

    if let Some(out) = out_path {
        let encoded = serde_json::to_vec_pretty(&bundle)
            .context("serializing crash evidence bundle as JSON")?;
        let dest = out.clone();
        nuclei::task::spawn_blocking(move || -> Result<()> {
            if let Some(parent) = dest
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
            {
                fs::create_dir_all(parent)
                    .with_context(|| format!("creating output directory {}", parent.display()))?;
            }
            gents_service::native_service::atomic_write_with_mode(&dest, &encoded, Some(0o600))
                .with_context(|| format!("writing recovery bundle to {}", dest.display()))?;
            Ok(())
        })
        .await?;
        println!(
            "Exported recovery bundle {} to {}",
            bundle.bundle_id,
            out.display()
        );
        Ok(())
    } else {
        print_json(&bundle)
    }
}

fn format_posture(posture: BootPosture) -> String {
    match posture {
        BootPosture::Normal => "normal".to_owned(),
        BootPosture::NormalTrial => "normal_trial".to_owned(),
        BootPosture::Recovery { cause } => format!("recovery ({})", cause.as_str()),
    }
}

fn read_matching_startup_recovery_report(home_dir: &Path) -> Option<StartupRecoveryReport> {
    let report = read_startup_recovery_report(home_dir).ok().flatten()?;
    let expected_did = read_init_config(home_dir)
        .ok()
        .flatten()
        .map(|config| config.node_did)
        .map(|did| did.trim().to_owned())
        .filter(|did| !did.is_empty());
    if let Some(expected_did) = expected_did {
        if report.node_did != expected_did {
            return None;
        }
    }
    Some(report)
}

fn build_status_payload(home_dir: &Path) -> Value {
    let sentinel = read_boot_sentinel(home_dir);
    let history = read_crash_history(home_dir);
    let quarantine = read_quarantine(home_dir);
    let latest_bundle = read_latest_recovery_bundle(home_dir).map(|(path, bundle)| {
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_owned();
        bundle.metadata(file_name)
    });
    let startup_recovery = read_matching_startup_recovery_report(home_dir);

    let posture = sentinel
        .as_ref()
        .map_or(BootPosture::Normal, |sentinel| sentinel.posture);
    let pending_posture = sentinel
        .as_ref()
        .and_then(|sentinel| sentinel.pending_posture);
    let allow_p2p_in_recovery = sentinel
        .as_ref()
        .is_some_and(|sentinel| sentinel.allow_p2p_in_recovery);
    let policy = subsystem_policy(posture, allow_p2p_in_recovery);
    let fenced_subsystems = fenced_subsystems_for_policy(policy);
    let bundle_count = list_recovery_bundles(home_dir).len();

    let mut payload = json!({
        "home": home_dir,
        "posture": posture,
        "posture_label": format_posture(posture),
        "pending_posture": pending_posture,
        "in_recovery_mode": posture.is_recovery(),
        "allow_p2p_in_recovery": allow_p2p_in_recovery,
        "fenced_subsystems": fenced_subsystems,
        "unclean_streak": history.unclean_streak,
        "crash_history_count": history.entries.len(),
        "quarantine_count": quarantine.entries.len(),
        "bundle_count": bundle_count,
        "boot_sentinel": sentinel,
        "startup_recovery": startup_recovery.as_ref().map(|report| json!({
            "recorded_at": report.recorded_at,
            "previous_exit": report.previous_exit,
            "previous_run_unclean": report.previous_run_unclean,
            "recovered_any": report.recovered_any,
            "recovery_failed": report.recovery_failed,
            "recovered_total": report.counts.total_recovered(),
            "errors_count": report.errors.len(),
            "summary": report.summary,
        })),
    });
    if let Some(bundle) = latest_bundle {
        payload["latest_bundle"] = json!(bundle);
    }
    payload
}

fn format_status_text(payload: &Value) -> String {
    let mut out = String::new();
    let home = payload
        .get("home")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let posture_label = payload
        .get("posture_label")
        .and_then(Value::as_str)
        .unwrap_or("normal");
    let unclean_streak = payload
        .get("unclean_streak")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let quarantine_count = payload
        .get("quarantine_count")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let bundle_count = payload
        .get("bundle_count")
        .and_then(Value::as_u64)
        .unwrap_or(0);

    let _ = writeln!(out, "Home: {home}");
    let _ = writeln!(out, "Posture: {posture_label}");
    if let Some(pending) = payload.get("pending_posture").filter(|v| !v.is_null()) {
        let _ = writeln!(out, "Pending promotion: {pending}");
    }
    let _ = writeln!(out, "Unclean exit streak: {unclean_streak}");
    let _ = writeln!(out, "Quarantined items: {quarantine_count}");
    let _ = writeln!(out, "Recovery bundles: {bundle_count}");

    if let Some(fenced) = payload
        .get("fenced_subsystems")
        .and_then(Value::as_array)
        .filter(|items| !items.is_empty())
    {
        let names = fenced
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(", ");
        let _ = writeln!(out, "Fenced subsystems: {names}");
    }

    if let Some(bundle) = payload.get("latest_bundle").filter(|v| !v.is_null()) {
        let bundle_id = bundle
            .get("bundle_id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let created_at = bundle
            .get("created_at")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let _ = writeln!(out, "Latest bundle: {bundle_id} ({created_at})");
    }

    if let Some(sr) = payload.get("startup_recovery").filter(|v| !v.is_null()) {
        let summary = sr
            .get("summary")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let recorded_at = sr
            .get("recorded_at")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let _ = writeln!(out, "Startup recovery ({recorded_at}): {summary}");
    }

    out
}

fn resolve_bundle(
    home_dir: &Path,
    bundle_ref: Option<&str>,
) -> Result<Option<(PathBuf, RecoveryBundle)>> {
    let Some(reference) = bundle_ref else {
        return Ok(read_latest_recovery_bundle(home_dir));
    };

    let recovery_dir = recovery_dir_path(home_dir);
    let with_suffix = if reference.ends_with(RECOVERY_BUNDLE_FILE_SUFFIX) {
        reference.to_owned()
    } else {
        format!("{reference}{RECOVERY_BUNDLE_FILE_SUFFIX}")
    };
    for candidate in [
        PathBuf::from(reference),
        recovery_dir.join(reference),
        recovery_dir.join(&with_suffix),
    ] {
        if candidate.is_file() {
            let bundle = read_recovery_bundle(&candidate)
                .with_context(|| format!("parsing recovery bundle at {}", candidate.display()))?;
            return Ok(Some((candidate, bundle)));
        }
    }

    for path in list_recovery_bundles(home_dir) {
        if let Some(bundle) = read_recovery_bundle(&path) {
            if bundle.bundle_id == reference {
                return Ok(Some((path, bundle)));
            }
        }
    }

    anyhow::bail!(
        "recovery bundle {reference:?} not found in {}",
        recovery_dir.display()
    );
}

fn build_inspect_payload(home_dir: &Path, bundle_ref: Option<&str>) -> Result<Value> {
    let resolved = resolve_bundle(home_dir, bundle_ref)?;
    let (bundle_path, bundle) = match resolved {
        Some((path, bundle)) => (Some(path), Some(bundle)),
        None => (None, None),
    };

    let (history, quarantine, startup_recovery, posture) =
        if let (Some(_), Some(bundle)) = (bundle_ref, bundle.as_ref()) {
            (
                CrashHistory {
                    schema_version: CRASH_HISTORY_SCHEMA_VERSION,
                    unclean_streak: bundle.unclean_streak,
                    entries: bundle.crash_history.clone(),
                },
                QuarantineList {
                    schema_version: QUARANTINE_SCHEMA_VERSION,
                    entries: bundle.quarantine.clone(),
                },
                bundle.startup_recovery.clone(),
                bundle.posture,
            )
        } else {
            let sentinel = read_boot_sentinel(home_dir);
            let history = read_crash_history(home_dir);
            let quarantine = read_quarantine(home_dir);
            let disk_startup_recovery = read_matching_startup_recovery_report(home_dir);
            let startup_recovery = bundle
                .as_ref()
                .and_then(|bundle| bundle.startup_recovery.clone())
                .or(disk_startup_recovery);
            let posture = bundle
                .as_ref()
                .map(|bundle| bundle.posture)
                .or_else(|| sentinel.as_ref().map(|sentinel| sentinel.posture))
                .unwrap_or(BootPosture::Normal);
            (history, quarantine, startup_recovery, posture)
        };

    Ok(json!({
        "home": home_dir,
        "posture": posture,
        "posture_label": format_posture(posture),
        "bundle_path": bundle_path,
        "bundle": bundle,
        "crash_history": history,
        "quarantine": quarantine,
        "startup_recovery": startup_recovery,
    }))
}

fn format_inspect_text(payload: &Value) -> String {
    let mut out = String::new();
    let home = payload
        .get("home")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let posture_label = payload
        .get("posture_label")
        .and_then(Value::as_str)
        .unwrap_or("normal");
    let _ = writeln!(out, "Home: {home}");
    let _ = writeln!(out, "Posture: {posture_label}");

    if let Some(bundle) = payload.get("bundle").filter(|v| !v.is_null()) {
        let bundle_id = bundle
            .get("bundle_id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let created_at = bundle
            .get("created_at")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let boot_id = bundle
            .get("boot_id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let _ = writeln!(
            out,
            "Bundle: {bundle_id} (created {created_at}, boot {boot_id})"
        );
        if let Some(fenced) = bundle
            .get("fenced_subsystems")
            .and_then(Value::as_array)
            .filter(|items| !items.is_empty())
        {
            let names = fenced
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ");
            let _ = writeln!(out, "Fenced subsystems: {names}");
        }
        if let Some(excerpt) = bundle.get("last_error_excerpt").and_then(Value::as_str) {
            let _ = writeln!(out, "Last error excerpt: {excerpt}");
        }
    } else {
        let _ = writeln!(out, "Bundle: none recorded yet");
    }

    if let Some(sr_value) = payload.get("startup_recovery").filter(|v| !v.is_null()) {
        if let Ok(report) = serde_json::from_value::<StartupRecoveryReport>(sr_value.clone()) {
            let _ = writeln!(out, "\nStartup recovery ({}):", report.recorded_at);
            let _ = writeln!(out, "  Summary: {}", report.summary);
            let _ = writeln!(
                out,
                "  Counts: requests={}, awaiting_outcome={}, background_wakes={}, responses={}, tool_calls={}, inference_calls={}, task_hooks={}, session_children={}, session_links={}, trigger_outcomes={}",
                report.counts.requests_recovered,
                report.counts.requests_awaiting_outcome,
                report.counts.background_wakes_redriven,
                report.counts.responses_recovered,
                report.counts.tool_calls_recovered,
                report.counts.inference_calls_recovered,
                report.counts.task_hooks_recovered,
                report.counts.session_children_repaired,
                report.counts.session_relationships_repaired,
                report.counts.trigger_outcomes_repaired,
            );
            if !report.errors.is_empty() {
                let _ = writeln!(out, "  Errors ({}):", report.errors.len());
                for error in &report.errors {
                    let agent_suffix = error
                        .agent_did
                        .as_deref()
                        .map(|did| format!(" [{did}]"))
                        .unwrap_or_default();
                    let _ = writeln!(
                        out,
                        "    - {}{}: {}",
                        error.layer, agent_suffix, error.error
                    );
                }
            }
        }
    }

    if let Some(entries) = payload
        .pointer("/crash_history/entries")
        .and_then(Value::as_array)
    {
        let streak = payload
            .pointer("/crash_history/unclean_streak")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let _ = writeln!(
            out,
            "\nCrash history (unclean streak: {streak}, entries: {}):",
            entries.len()
        );
        for entry in entries {
            let detected_at = entry
                .get("detected_at")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let boot_id = entry
                .get("boot_id")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let pid = entry.get("pid").and_then(Value::as_u64).unwrap_or(0);
            let excerpt = entry
                .get("last_error_excerpt")
                .and_then(Value::as_str)
                .map(|text| format!(" — {text}"))
                .unwrap_or_default();
            let _ = writeln!(out, "  - {detected_at} boot={boot_id} pid={pid}{excerpt}");
        }
    }

    if let Some(entries) = payload
        .pointer("/quarantine/entries")
        .and_then(Value::as_array)
    {
        let _ = writeln!(out, "\nQuarantine ({}):", entries.len());
        for entry in entries {
            let kind = entry
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let id = entry.get("id").and_then(Value::as_str).unwrap_or_default();
            let reason = entry
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let _ = writeln!(out, "  - {kind}:{id} ({reason})");
        }
    }

    out
}

fn run_promote(home_dir: &Path) -> Result<Value> {
    let next = promote_sentinel(home_dir).context("staging promotion out of Recovery Mode")?;
    let promoted = next.is_some();
    let message = match next {
        Some(posture) => format!(
            "Staged promotion to {} in {}; restart the runtime to enter trial boot.",
            format_posture(posture),
            home_dir.display()
        ),
        None => format!(
            "No promotion staged: {} is not currently in Recovery Mode.",
            home_dir.display()
        ),
    };
    Ok(json!({
        "home": home_dir,
        "promoted": promoted,
        "next_posture": next,
        "message": message,
    }))
}

fn run_quarantine(home_dir: &Path, kind: QuarantineKind, id: &str, reason: &str) -> Result<Value> {
    let list = add_quarantine(home_dir, kind, id, reason).context("recording quarantine entry")?;
    let message = format!(
        "Quarantined {}:{} ({}) in {} ({} total entries; recorded locally for recovery bookkeeping and crash evidence bundles).",
        kind.as_str(),
        id,
        reason,
        home_dir.display(),
        list.entries.len()
    );
    Ok(json!({
        "home": home_dir,
        "kind": kind,
        "id": id,
        "reason": reason,
        "quarantine_count": list.entries.len(),
        "entries": list.entries,
        "message": message,
    }))
}

fn run_unquarantine(home_dir: &Path, kind: QuarantineKind, id: &str) -> Result<Value> {
    let (list, removed) =
        remove_quarantine(home_dir, kind, id).context("removing quarantine entry")?;
    let message = if removed {
        format!(
            "Removed {}:{} from quarantine in {} ({} remaining).",
            kind.as_str(),
            id,
            home_dir.display(),
            list.entries.len()
        )
    } else {
        format!(
            "{}:{} was not quarantined in {}.",
            kind.as_str(),
            id,
            home_dir.display()
        )
    };
    Ok(json!({
        "home": home_dir,
        "removed": removed,
        "kind": kind,
        "id": id,
        "quarantine_count": list.entries.len(),
        "entries": list.entries,
        "message": message,
    }))
}

fn load_or_synthesize_bundle(home_dir: &Path, bundle_ref: Option<&str>) -> Result<RecoveryBundle> {
    let disk_startup_recovery = read_matching_startup_recovery_report(home_dir);
    if let Some((_, mut bundle)) = resolve_bundle(home_dir, bundle_ref)? {
        if bundle_ref.is_none() && bundle.startup_recovery.is_none() {
            bundle.startup_recovery = disk_startup_recovery;
        }
        return Ok(bundle.scrubbed());
    }

    Ok(RecoveryBundle::from_home(
        home_dir,
        env!("CARGO_PKG_VERSION"),
        disk_startup_recovery,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::args::{Cli, Command, RuntimeCommand};
    use clap::Parser;
    use gents_protocol::node_readiness::NodeReadinessProcessState;
    use gents_protocol::startup_recovery::{
        write_startup_recovery_report, PreviousRunExit, StartupRecoveryLayerCounts,
        StartupRecoveryLayerError,
    };
    use gents_service::boot_sentinel::{record_boot_start, write_recovery_bundle};

    #[test]
    fn recovery_subcommands_parse_cleanly() {
        for argv in [
            vec!["gents", "runtime", "recovery", "status"],
            vec!["gents", "runtime", "recovery", "status", "--output", "json"],
            vec!["gents", "runtime", "recovery", "inspect"],
            vec![
                "gents", "runtime", "recovery", "inspect", "--bundle", "bundle-1", "--output",
                "json",
            ],
            vec!["gents", "runtime", "recovery", "promote"],
            vec![
                "gents",
                "runtime",
                "recovery",
                "quarantine",
                "plugin",
                "acme/broken",
                "--reason",
                "crash loop",
            ],
            vec![
                "gents",
                "runtime",
                "recovery",
                "unquarantine",
                "plugin",
                "acme/broken",
            ],
            vec![
                "gents",
                "runtime",
                "recovery",
                "export-bundle",
                "--out",
                "/tmp/out.json",
            ],
        ] {
            let parsed = Cli::try_parse_from(&argv).unwrap_or_else(|error| {
                panic!("failed to parse {argv:?}: {error}");
            });
            assert!(matches!(
                parsed.command,
                Some(Command::Runtime {
                    command: RuntimeCommand::Recovery { .. }
                })
            ));
        }
    }

    #[test]
    fn status_inspect_promote_quarantine_and_export_round_trip_with_n7_report() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();

        let outcome = record_boot_start(home, "0.2.0", true, Some("store panic".into())).unwrap();
        let report = StartupRecoveryReport {
            node_did: "did:key:zNode".to_owned(),
            recorded_at: "2026-12-29T16:10:00Z".to_owned(),
            previous_exit: PreviousRunExit::Unclean,
            previous_process_state: Some(NodeReadinessProcessState::Ready),
            previous_run_unclean: true,
            recovered_any: true,
            recovery_failed: true,
            counts: StartupRecoveryLayerCounts {
                requests_recovered: 2,
                tool_calls_recovered: 1,
                ..Default::default()
            },
            errors: vec![StartupRecoveryLayerError {
                layer: "task_hooks".to_owned(),
                agent_did: Some("did:key:zAgent".to_owned()),
                error: "timeout".to_owned(),
            }],
            summary: "Previous run ended uncleanly; repaired 2 requests, 1 tool call.".to_owned(),
        };
        // Quarantine before writing the bundle so historical inspection sees it.
        let q = run_quarantine(home, QuarantineKind::Plugin, "acme/broken", "crash loop").unwrap();
        assert_eq!(q["quarantine_count"], json!(1));

        write_startup_recovery_report(home, &report).unwrap();
        let (_, bundle) = write_recovery_bundle(
            home,
            &outcome,
            false,
            Some(report.clone()),
            Some("store panic".into()),
        )
        .unwrap();

        // Status
        let status = build_status_payload(home);
        assert_eq!(status["in_recovery_mode"], json!(true));
        assert_eq!(status["quarantine_count"], json!(1));
        assert_eq!(status["bundle_count"], json!(1));
        assert_eq!(status["startup_recovery"]["recovered_total"], json!(3));
        assert_eq!(status["startup_recovery"]["errors_count"], json!(1));
        let status_text = format_status_text(&status);
        assert!(status_text.contains("Posture: recovery (manual)"));
        assert!(status_text.contains("Startup recovery (2026-12-29T16:10:00Z):"));

        // Inspect by latest and by explicit bundle ID
        let inspected = build_inspect_payload(home, Some(&bundle.bundle_id)).unwrap();
        assert_eq!(inspected["bundle"]["bundle_id"], json!(bundle.bundle_id));
        assert_eq!(
            inspected["startup_recovery"]["counts"]["requests_recovered"],
            json!(2)
        );
        let inspect_text = format_inspect_text(&inspected);
        assert!(inspect_text.contains("requests=2"));
        assert!(inspect_text.contains("task_hooks [did:key:zAgent]: timeout"));
        assert!(inspect_text.contains("plugin:acme/broken (crash loop)"));

        // Export bundle
        let exported = load_or_synthesize_bundle(home, None).unwrap();
        assert_eq!(exported.bundle_id, bundle.bundle_id);
        assert_eq!(exported.startup_recovery, Some(report));

        // Promote
        let promoted = run_promote(home).unwrap();
        assert_eq!(promoted["promoted"], json!(true));
        assert_eq!(promoted["next_posture"], json!(BootPosture::NormalTrial));

        // Unquarantine
        let uq = run_unquarantine(home, QuarantineKind::Plugin, "acme/broken").unwrap();
        assert_eq!(uq["removed"], json!(true));
        assert_eq!(uq["quarantine_count"], json!(0));
    }

    #[test]
    fn export_bundle_synthesizes_snapshot_when_no_bundle_file_exists() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();

        let bundle = load_or_synthesize_bundle(home, None).unwrap();
        assert!(bundle.bundle_id.ends_with("-snapshot"));
        assert_eq!(bundle.posture, BootPosture::Normal);
        assert!(bundle.fenced_subsystems.is_empty());
    }

    #[test]
    fn resolve_bundle_matches_path_filename_id_and_rejects_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let outcome = record_boot_start(home, "0.2.0", true, None).unwrap();
        let (path, bundle) = write_recovery_bundle(home, &outcome, false, None, None).unwrap();
        let file_name = path.file_name().unwrap().to_str().unwrap();

        let by_path = resolve_bundle(home, Some(path.to_str().unwrap()))
            .unwrap()
            .expect("resolve by full path");
        assert_eq!(by_path.1.bundle_id, bundle.bundle_id);

        let by_file_name = resolve_bundle(home, Some(file_name))
            .unwrap()
            .expect("resolve by file name");
        assert_eq!(by_file_name.1.bundle_id, bundle.bundle_id);

        let by_id = resolve_bundle(home, Some(&bundle.bundle_id))
            .unwrap()
            .expect("resolve by bundle id");
        assert_eq!(by_id.1.bundle_id, bundle.bundle_id);

        let missing = resolve_bundle(home, Some("bundle-does-not-exist")).unwrap_err();
        assert!(format!("{missing:#}").contains("not found"));
    }

    #[test]
    fn load_or_synthesize_bundle_backfills_disk_startup_recovery_on_unenriched_bundle() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let outcome = record_boot_start(home, "0.2.0", true, None).unwrap();
        let (_, bundle) = write_recovery_bundle(home, &outcome, false, None, None).unwrap();
        assert!(bundle.startup_recovery.is_none());

        let report = StartupRecoveryReport {
            node_did: "did:key:zBackfill".to_owned(),
            recorded_at: "2026-12-29T17:00:00Z".to_owned(),
            previous_exit: PreviousRunExit::Unclean,
            previous_process_state: Some(NodeReadinessProcessState::Ready),
            previous_run_unclean: true,
            recovered_any: true,
            recovery_failed: false,
            counts: StartupRecoveryLayerCounts {
                requests_recovered: 1,
                ..Default::default()
            },
            errors: Vec::new(),
            summary: "Repaired 1 request.".to_owned(),
        };
        write_startup_recovery_report(home, &report).unwrap();

        let loaded_latest = load_or_synthesize_bundle(home, None).unwrap();
        assert_eq!(loaded_latest.startup_recovery, Some(report));

        let loaded_historical = load_or_synthesize_bundle(home, Some(&bundle.bundle_id)).unwrap();
        assert_eq!(loaded_historical.startup_recovery, None);
    }

    #[nuclei::test]
    async fn export_bundle_writes_nested_output_file() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let out_path = home.join("exports").join("nested").join("evidence.json");

        export_bundle(RecoveryExportBundleArgs {
            home: Some(home.to_path_buf()),
            bundle: None,
            out: Some(out_path.clone()),
        })
        .await
        .unwrap();

        let written: RecoveryBundle =
            serde_json::from_slice(&fs::read(&out_path).unwrap()).unwrap();
        assert!(written.bundle_id.ends_with("-snapshot"));
        assert_eq!(written.posture, BootPosture::Normal);
    }

    #[test]
    fn status_propagates_allow_p2p_in_recovery_and_omits_latest_bundle_when_absent() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        gents_service::boot_sentinel::record_boot_start_with_p2p(home, "0.2.0", true, true, None)
            .unwrap();

        let status = build_status_payload(home);
        assert_eq!(status["in_recovery_mode"], json!(true));
        assert_eq!(status["allow_p2p_in_recovery"], json!(true));
        assert_eq!(
            status["fenced_subsystems"],
            json!([
                "request_claiming",
                "automation",
                "packs_plugins_mcp",
                "search_indexer_and_embed",
                "voice_and_media",
            ])
        );
        assert!(
            status.get("latest_bundle").is_none(),
            "latest_bundle must be omitted when no bundle exists: {status}"
        );
    }

    #[test]
    fn status_filters_mismatched_node_did_and_historical_bundle_stays_self_contained() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();

        gents_service::home_state::write_init_config(
            home,
            &gents_service::state::StoredInitConfig {
                home: home.to_string_lossy().into_owned(),
                node_name: "recovery-test".into(),
                node_did: "did:key:zExpectedNode".into(),
                key_path: None,
                identity_backend: Some("file".into()),
                keychain_label: None,
                secure_enclave_label: None,
                tool_package: None,
                tool_ceiling: gents_service::args::ToolCeilingArg::MetaOnly,
                tool_root: None,
                store_encryption: None,
                document_acp: Default::default(),
                client_identity: None,
                registry: None,
            },
        )
        .unwrap();

        let outcome = record_boot_start(home, "0.2.0", true, None).unwrap();
        let (_, bundle) = write_recovery_bundle(home, &outcome, false, None, None).unwrap();

        let mismatched_report = StartupRecoveryReport {
            node_did: "did:key:zOtherNode".to_owned(),
            recorded_at: "2026-12-29T18:00:00Z".to_owned(),
            previous_exit: PreviousRunExit::Unclean,
            previous_process_state: None,
            previous_run_unclean: true,
            recovered_any: true,
            recovery_failed: false,
            counts: StartupRecoveryLayerCounts::default(),
            errors: Vec::new(),
            summary: "Other node report".to_owned(),
        };
        write_startup_recovery_report(home, &mismatched_report).unwrap();
        let status_mismatched = build_status_payload(home);
        assert!(status_mismatched["startup_recovery"].is_null());

        // Now write a matching report and add a quarantine entry AFTER the bundle was written.
        let matching_report = StartupRecoveryReport {
            node_did: "did:key:zExpectedNode".to_owned(),
            recorded_at: "2026-12-29T18:05:00Z".to_owned(),
            previous_exit: PreviousRunExit::Unclean,
            previous_process_state: None,
            previous_run_unclean: true,
            recovered_any: true,
            recovery_failed: false,
            counts: StartupRecoveryLayerCounts::default(),
            errors: Vec::new(),
            summary: "Matching node report".to_owned(),
        };
        write_startup_recovery_report(home, &matching_report).unwrap();
        run_quarantine(home, QuarantineKind::Plugin, "acme/newer", "later").unwrap();

        let historical = build_inspect_payload(home, Some(&bundle.bundle_id)).unwrap();
        assert!(historical["startup_recovery"].is_null());
        assert_eq!(historical["quarantine"]["entries"], json!([]));

        let live = build_inspect_payload(home, None).unwrap();
        assert_eq!(
            live["startup_recovery"]["node_did"],
            json!("did:key:zExpectedNode")
        );
        assert_eq!(live["quarantine"]["entries"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn negative_paths_and_quarantine_kind_aliases() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();

        let promoted = run_promote(home).unwrap();
        assert_eq!(promoted["promoted"], json!(false));
        assert_eq!(promoted["next_posture"], Value::Null);

        let unquarantined = run_unquarantine(home, QuarantineKind::Plugin, "missing").unwrap();
        assert_eq!(unquarantined["removed"], json!(false));

        assert!(require_non_empty("id", "   ").is_err());

        for (raw, expected) in [
            ("plugin", QuarantineKind::Plugin),
            ("pack", QuarantineKind::Pack),
            ("mcp-server", QuarantineKind::McpServer),
            ("mcp", QuarantineKind::McpServer),
            ("agent", QuarantineKind::Agent),
            ("trigger", QuarantineKind::Trigger),
        ] {
            let parsed = Cli::try_parse_from([
                "gents",
                "runtime",
                "recovery",
                "quarantine",
                raw,
                "target-1",
            ])
            .unwrap_or_else(|error| panic!("failed to parse kind {raw}: {error}"));
            match parsed.command {
                Some(Command::Runtime {
                    command:
                        RuntimeCommand::Recovery {
                            command: RecoveryCommand::Quarantine(args),
                        },
                }) => assert_eq!(args.kind.into_kind(), expected),
                _ => panic!("expected runtime recovery quarantine command for {raw}"),
            }
        }
    }
}
