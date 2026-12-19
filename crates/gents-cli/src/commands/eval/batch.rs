use std::collections::BTreeSet;
use std::io::Write;

use anyhow::{Context, Result};
use clap::{CommandFactory, FromArgMatches, Parser};
use gents_eval::report::load_report;
use gents_eval::runner::{self, RunRequest, TrialBudget, CANCEL_MARKER};
use serde::{Deserialize, Serialize};

use super::{run, write_json, Deps, EvalContext};
use crate::cli::{EvalBatchArgs, EvalRunArgs};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    runs: Vec<Entry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    args: Vec<String>,
}

#[derive(Parser)]
struct RunParser {
    #[command(flatten)]
    args: EvalRunArgs,
}

const BATCH_OWNED_ARGS: &[&str] = &[
    "allow_host_bash",
    "allow_node_oauth",
    "trial_workspace",
    "container_spec",
    "executor",
    "placement_scope",
    "trial_timeout",
    "max_wave_size",
];

fn run_parser_command() -> clap::Command {
    RunParser::command().mut_args(|arg| {
        if BATCH_OWNED_ARGS.contains(&arg.get_id().as_str()) {
            arg.env(None)
        } else {
            arg
        }
    })
}

fn parse_plan(bytes: &[u8]) -> Result<Vec<EvalRunArgs>> {
    let plan: Plan = serde_json::from_slice(bytes).context("parsing eval batch plan")?;
    anyhow::ensure!(
        !plan.runs.is_empty(),
        "eval batch plan must contain at least one run"
    );
    let mut ids = BTreeSet::new();
    plan.runs
        .into_iter()
        .enumerate()
        .map(|(index, entry)| {
            anyhow::ensure!(
                !entry
                    .args
                    .iter()
                    .any(|arg| arg.split('=').next() == Some("--allow-host-bash")),
                "batch run {} must use the batch's --allow-host-bash",
                index + 1
            );
            anyhow::ensure!(
                !entry
                    .args
                    .iter()
                    .any(|arg| arg.split('=').next() == Some("--allow-node-oauth")),
                "batch run {} must use the batch's --allow-node-oauth",
                index + 1
            );
            anyhow::ensure!(
                !entry
                    .args
                    .iter()
                    .any(|arg| arg.split('=').next() == Some("--scope")),
                "batch run {} must use the batch's --scope",
                index + 1
            );
            anyhow::ensure!(
                !entry
                    .args
                    .iter()
                    .any(|arg| arg.split('=').next() == Some("--trial-timeout")),
                "batch run {} must use the batch's --trial-timeout",
                index + 1
            );
            anyhow::ensure!(
                !entry
                    .args
                    .iter()
                    .any(|arg| arg.split('=').next() == Some("--max-wave-size")),
                "batch run {} must use the batch's --max-wave-size",
                index + 1
            );
            let matches = run_parser_command()
                .try_get_matches_from(
                    std::iter::once("eval batch run".to_owned()).chain(entry.args),
                )
                .with_context(|| format!("parsing batch run {}", index + 1))?;
            let mut args = RunParser::from_arg_matches(&matches)
                .with_context(|| format!("parsing batch run {}", index + 1))?
                .args;
            anyhow::ensure!(
                args.scope.home.is_none() && args.scope.graphql.is_none(),
                "batch run {} must use the batch's --home/--graphql scope",
                index + 1
            );
            anyhow::ensure!(
                !args.json,
                "batch run {} must not override --json",
                index + 1
            );
            run::profiles_by_cell(&args).map_err(anyhow::Error::msg)?;
            let id = args
                .run_id
                .as_deref()
                .context("each batch run requires an explicit --run-id")?;
            runner::run_dir(std::path::Path::new("."), id)?;
            anyhow::ensure!(ids.insert(id.to_owned()), "duplicate batch run ID {id:?}");
            args.json = true;
            Ok(args)
        })
        .collect()
}

#[derive(Serialize)]
struct RunResult {
    run_id: String,
    report: Option<serde_json::Value>,
    error: Option<String>,
}

#[derive(Serialize)]
struct BatchResult {
    runs: Vec<RunResult>,
}

pub(super) async fn run(
    ctx: &EvalContext,
    args: &EvalBatchArgs,
    deps: &Deps<'_>,
    out: &mut dyn Write,
) -> Result<()> {
    let requested = args.concurrency as usize;
    let ceiling = runner::trial_ceiling(requested, deps.executor.isolation());
    if ceiling < requested {
        tracing::warn!(
            requested,
            running = ceiling,
            "eval batch holds embedded trials to the per-process ceiling"
        );
    }
    let budget = TrialBudget::new(ceiling)?;
    let parsed = parse_plan(
        &std::fs::read(&args.plan)
            .with_context(|| format!("reading batch plan {}", args.plan.display()))?,
    )?;
    let mut prepared = Vec::with_capacity(parsed.len());
    for mut run_args in parsed {
        run_args.json = args.json;
        let args = run_args;
        let (request, packs) = run::run_request(ctx, &args).await?;
        prepared.push((args, request, packs));
    }
    let markers: Vec<(std::path::PathBuf, bool)> = prepared
        .iter()
        .map(|(_, request, _)| {
            let marker = runner::run_dir(&ctx.runs_dir(), &request.run_id)?.join(CANCEL_MARKER);
            let existed = marker.exists();
            Ok((marker, existed))
        })
        .collect::<Result<Vec<_>>>()?;
    let requests: Vec<RunRequest> = prepared
        .iter()
        .map(|(_, request, _)| request.clone())
        .collect();
    let mut options = deps.options.clone();
    options.trial_budget = Some(budget);
    let batch_results = runner::run_batch(
        &ctx.access,
        &requests,
        deps.executor,
        deps.registry,
        deps.cancel.clone(),
        ceiling,
        &options,
    )
    .await?;
    drop(prepared);

    let mut runs = Vec::with_capacity(batch_results.len());
    let mut output_error = None;
    for ((marker, had_marker), batch_run) in markers.into_iter().zip(batch_results) {
        let run_id = batch_run.run_id;
        let mut error = match batch_run.outcome {
            Ok(outcome) if outcome.cancelled || outcome.abandoned > 0 => Some(format!(
                "run {run_id} stopped before it finished ({} completed, {} abandoned this pass); `gents utils eval resume {run_id}` continues it",
                outcome.completed, outcome.abandoned
            )),
            Ok(_) => None,
            Err(err) => Some(format!("{err:#}")),
        };
        let report = match load_report(&ctx.access, &ctx.owner, &ctx.runs_dir(), &run_id).await {
            Ok(report) => Some(report),
            Err(err) => {
                let message = format!("loading report: {err:#}");
                error = Some(error.map_or(message.clone(), |prev| format!("{prev}; {message}")));
                None
            }
        };
        if !args.json && output_error.is_none() {
            let written = (|| -> Result<()> {
                writeln!(out, "run {run_id}")?;
                if error.is_none() && had_marker {
                    writeln!(out, "cleared the cancel marker {}", marker.display())?;
                }
                if let Some(report) = &report {
                    super::render::report_table(report, out)?;
                }
                if let Some(error) = &error {
                    writeln!(out, "error: {error}")?;
                }
                Ok(())
            })();
            output_error = written.err();
        }
        let (report, error) = match report.map(serde_json::to_value).transpose() {
            Ok(report) => (report, error),
            Err(err) => (
                None,
                Some(
                    error.map_or_else(|| err.to_string(), |previous| format!("{previous}; {err}")),
                ),
            ),
        };
        runs.push(RunResult {
            run_id,
            report,
            error,
        });
    }
    let result = BatchResult { runs };
    if args.json {
        write_json(out, &result)?;
    }
    if let Some(error) = output_error {
        return Err(error);
    }
    anyhow::ensure!(
        result.runs.iter().all(|run| run.error.is_none()),
        "one or more batch runs failed or stopped; rerun the saved plan to resume"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn entry(id: &str) -> serde_json::Value {
        json!({"args":["definition", "--cell", "engineer=/subject:engineer", "--run-id", id]})
    }

    #[test]
    fn plan_uses_run_parser_and_requires_unique_explicit_ids_and_common_scope() {
        let args =
            parse_plan(&serde_json::to_vec(&json!({"runs":[entry("one"), entry("two")]})).unwrap())
                .unwrap();
        assert_eq!(args[0].definition_id, "definition");
        assert_eq!(args[0].cells[0].agent.as_deref(), Some("engineer"));
        for plan in [
            json!({"runs":[]}),
            json!({"runs":[entry("same"),entry("same")]}),
            json!({"runs":[{"args":["d","--cell","a=/p"]}]}),
            json!({"runs":[{"args":["d","--cell","a=/p","--run-id","x","--home","/other"]}]}),
            json!({"runs":[{"args":["d","--cell","a=/p","--run-id","x","--graphql","http://other"]}]}),
            json!({"runs":[{"args":["d","--cell","a=/p","--run-id","x","--json"]}]}),
            json!({"runs":[{"args":["d","--cell","a=/p","--run-id","x","--allow-host-bash"]}]}),
            json!({"runs":[{"args":["d","--cell","a=/p","--run-id","x","--allow-host-bash=true"]}]}),
            json!({"runs":[{"args":["d","--cell","a=/p","--run-id","x","--scope","pooled"]}]}),
            json!({"runs":[{"args":["d","--cell","a=/p","--run-id","x","--scope=dedicated"]}]}),
            json!({"runs":[{"args":["d","--cell","a=/p","--run-id","x","--trial-timeout","60"]}]}),
            json!({"runs":[{"args":["d","--cell","a=/p","--run-id","x","--trial-timeout=60"]}]}),
            json!({"runs":[{"args":["d","--cell","a=/p","--run-id","x","--max-wave-size","4"]}]}),
            json!({"runs":[{"args":["d","--cell","a=/p","--run-id","x","--max-wave-size=4"]}]}),
            json!({"runs":[{"args":["d","--cell","a=/p","--run-id","x","--unknown"]}]}),
        ] {
            assert!(
                parse_plan(&serde_json::to_vec(&plan).unwrap()).is_err(),
                "{plan}"
            );
        }

        let cmd = run_parser_command();
        let env_for = |id: &str| {
            cmd.get_arguments()
                .find(|arg| arg.get_id() == id)
                .and_then(|arg| arg.get_env())
                .and_then(|name| name.to_str())
                .map(str::to_owned)
        };
        assert_eq!(env_for("cases").as_deref(), Some("GENTS_EVAL_CASES"));
        assert_eq!(
            env_for("seed_base").as_deref(),
            Some("GENTS_EVAL_SEED_BASE")
        );
        for owned in BATCH_OWNED_ARGS {
            assert_eq!(env_for(owned), None, "{owned} must not inherit env in plan");
        }
    }
    fn fixture_entry(fixture: &super::super::testing::Fixture, id: &str) -> serde_json::Value {
        json!({"args":[super::super::testing::DEFINITION, "--cell", format!("baseline={}", fixture.pack_arg()),
            "--profile", "baseline=local", "--split", "train", "--trials", "1", "--run-id", id]})
    }

    fn fixture_args(
        fixture: &super::super::testing::Fixture,
        runs: serde_json::Value,
    ) -> EvalBatchArgs {
        let plan = fixture.ctx.home_dir.join("batch-plan.json");
        std::fs::create_dir_all(&fixture.ctx.home_dir).unwrap();
        std::fs::write(&plan, serde_json::to_vec(&json!({"runs":runs})).unwrap()).unwrap();
        EvalBatchArgs {
            plan,
            concurrency: 2,
            json: true,
            host_bash: Default::default(),
            oauth: Default::default(),
            scope: Default::default(),
        }
    }

    #[nuclei::test]
    async fn every_request_is_preflighted_before_any_trial_starts() {
        use super::super::testing::{deps, executor, Fixture};
        let fixture = Fixture::new().await;
        let mut invalid = fixture_entry(&fixture, "invalid");
        invalid["args"][0] = json!("missing-definition");
        let args = fixture_args(&fixture, json!([fixture_entry(&fixture, "valid"), invalid]));
        let executor = executor(&[]);
        let registry = gents_eval::checks::CheckRegistry::builtin();
        let deps = deps(&executor, &registry, nuclei::sync::CancellationToken::new());
        let error = run(&fixture.ctx, &args, &deps, &mut Vec::new())
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("missing-definition"),
            "{error:#}"
        );
        assert!(executor.calls.lock().unwrap().is_empty());
    }

    #[nuclei::test]
    async fn reports_remain_separate_and_saved_plan_resumes_without_repeating_trials() {
        use super::super::testing::{deps, executor, Fixture};
        let fixture = Fixture::new().await;
        let args = fixture_args(
            &fixture,
            json!([
                fixture_entry(&fixture, "first"),
                fixture_entry(&fixture, "second")
            ]),
        );
        let executor = executor(&[]);
        let registry = gents_eval::checks::CheckRegistry::builtin();
        let deps = deps(&executor, &registry, nuclei::sync::CancellationToken::new());
        for _ in 0..2 {
            let mut out = Vec::new();
            run(&fixture.ctx, &args, &deps, &mut out).await.unwrap();
            let result: serde_json::Value = serde_json::from_slice(&out).unwrap();
            assert_eq!(result["runs"][0]["report"]["run"]["run_id"], "first");
            assert_eq!(result["runs"][1]["report"]["run"]["run_id"], "second");
            assert!(result["runs"]
                .as_array()
                .unwrap()
                .iter()
                .all(|row| row["error"].is_null()));
            assert_eq!(executor.calls.lock().unwrap().len(), 2);
        }
    }

    #[nuclei::test]
    async fn cancellation_reports_all_runs_and_saved_plan_can_finish_them() {
        use super::super::testing::{deps, executor, Fixture};
        let fixture = Fixture::new().await;
        let args = fixture_args(
            &fixture,
            json!([
                fixture_entry(&fixture, "first"),
                fixture_entry(&fixture, "second")
            ]),
        );
        let executor = executor(&[]);
        let registry = gents_eval::checks::CheckRegistry::builtin();
        let cancel = nuclei::sync::CancellationToken::new();
        cancel.cancel();
        let cancelled = deps(&executor, &registry, cancel);
        let mut out = Vec::new();
        assert!(run(&fixture.ctx, &args, &cancelled, &mut out)
            .await
            .is_err());
        let result: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(result["runs"].as_array().unwrap().len(), 2);
        assert!(result["runs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["error"].is_string()));
        assert!(executor.calls.lock().unwrap().is_empty());
        let resumed = deps(&executor, &registry, nuclei::sync::CancellationToken::new());
        run(&fixture.ctx, &args, &resumed, &mut Vec::new())
            .await
            .unwrap();
        assert_eq!(executor.calls.lock().unwrap().len(), 2);
    }
    #[test]
    fn batch_requires_a_positive_global_trial_ceiling() {
        #[derive(clap::Parser)]
        struct Probe {
            #[command(flatten)]
            args: EvalBatchArgs,
        }
        assert!(Probe::try_parse_from(["probe", "--plan", "p", "--concurrency", "0"]).is_err());
        assert!(Probe::try_parse_from(["probe", "--plan", "p", "--concurrency", "-1"]).is_err());
        let parsed = Probe::try_parse_from(["probe", "--plan", "p", "--concurrency", "3"]).unwrap();
        assert_eq!(parsed.args.concurrency, 3);
    }

    #[nuclei::test]
    async fn output_failure_still_drains_every_started_run() {
        use super::super::testing::{deps, executor, Fixture};
        struct BrokenOutput;
        impl Write for BrokenOutput {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("closed output"))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let fixture = Fixture::new().await;
        let mut args = fixture_args(
            &fixture,
            json!([
                fixture_entry(&fixture, "first"),
                fixture_entry(&fixture, "second")
            ]),
        );
        args.json = false;
        let executor = executor(&[]);
        let registry = gents_eval::checks::CheckRegistry::builtin();
        let deps = deps(&executor, &registry, nuclei::sync::CancellationToken::new());
        assert!(run(&fixture.ctx, &args, &deps, &mut BrokenOutput)
            .await
            .is_err());
        assert_eq!(executor.calls.lock().unwrap().len(), 2);
        for id in ["first", "second"] {
            let report = load_report(
                &fixture.ctx.access,
                &fixture.ctx.owner,
                &fixture.ctx.runs_dir(),
                id,
            )
            .await
            .unwrap();
            assert_eq!(report.cells[0].counts.pass, 1);
        }
    }

    #[nuclei::test]
    async fn batch_cli_packs_two_runs_into_one_pooled_wave_produces_separate_reports_and_resumes_cleanly(
    ) {
        use super::super::testing::{deps, Fixture};
        let fixture = Fixture::new().await;
        let args = fixture_args(
            &fixture,
            json!([
                fixture_entry(&fixture, "pooled-first"),
                fixture_entry(&fixture, "pooled-second")
            ]),
        );
        let executor = gents_eval::test_support::PooledScriptedExecutor::new();
        let registry = gents_eval::checks::CheckRegistry::builtin();
        let deps = deps(&executor, &registry, nuclei::sync::CancellationToken::new());

        let mut out = Vec::new();
        run(&fixture.ctx, &args, &deps, &mut out).await.unwrap();
        let result: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(result["runs"][0]["report"]["run"]["run_id"], "pooled-first");
        assert_eq!(
            result["runs"][1]["report"]["run"]["run_id"],
            "pooled-second"
        );
        assert!(result["runs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["error"].is_null()));

        let waves = executor.waves_started.lock().unwrap().clone();
        assert_eq!(
            waves.len(),
            1,
            "two 1-case batch runs must pack into ONE shared pooled wave: {waves:#?}"
        );
        assert_eq!(waves[0].co_tenants.len(), 2, "{waves:#?}");

        // Second pass resumes with zero duplicate trials or waves.
        let mut second_out = Vec::new();
        run(&fixture.ctx, &args, &deps, &mut second_out)
            .await
            .unwrap();
        assert_eq!(executor.waves_started.lock().unwrap().len(), 1);
        assert_eq!(executor.executed_trials.lock().unwrap().len(), 2);
    }

    #[test]
    fn plan_rejects_allow_node_oauth_inside_a_batch_entry() {
        let bytes = serde_json::to_vec(&json!({
            "runs": [{
                "args": ["definition", "--cell", "base=/pack", "--allow-node-oauth"]
            }]
        }))
        .unwrap();
        let error = parse_plan(&bytes)
            .err()
            .expect("batch entry with --allow-node-oauth must be rejected");
        assert!(
            error.to_string().contains("--allow-node-oauth"),
            "{error:#}"
        );
    }
}
