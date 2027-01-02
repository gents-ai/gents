use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::io::Write;

use anyhow::{anyhow, Context, Result};
use gents::eval::documents::default_breaker_threshold;
use gents::eval::load_trials;
use gents_eval::report::load_report;
use gents_eval::runner::divergence::Divergence;
use gents_eval::runner::{self, CellRequest, RunOutcome, RunRequest, CANCEL_MARKER};

use super::{
    default_id, follow_progress, render, source_commit, source_dirty, write_json, Deps,
    EvalContext, Progress,
};
use crate::cli::{EvalResumeArgs, EvalRunArgs};
use crate::commands::pack::{resolve_subject_pack, SubjectPack};

pub(super) async fn run(
    ctx: &EvalContext,
    args: &EvalRunArgs,
    deps: &Deps<'_>,
    out: &mut dyn Write,
) -> Result<()> {
    let (request, _packs) = run_request(ctx, args).await?;
    run_prepared(ctx, args, &request, deps, out).await
}

pub(super) async fn run_prepared(
    ctx: &EvalContext,
    args: &EvalRunArgs,
    request: &RunRequest,
    deps: &Deps<'_>,
    out: &mut dyn Write,
) -> Result<()> {
    let run_id = request.run_id.clone();
    let marker = runner::run_dir(&ctx.runs_dir(), &run_id)?.join(CANCEL_MARKER);
    let had_marker = marker.exists();
    let landed = landed_attempts(ctx, &run_id).await?;
    let result = follow(
        ctx,
        &run_id,
        landed,
        !args.json,
        out,
        runner::run(
            &ctx.access,
            request,
            deps.executor,
            deps.registry,
            deps.cancel.clone(),
            &deps.options,
        ),
    )
    .await;
    if result.is_ok() && had_marker && !args.json {
        writeln!(out, "cleared the cancel marker {}", marker.display())?;
    }
    finish(ctx, &run_id, args.json, result, out).await
}

async fn landed_attempts(ctx: &EvalContext, run_id: &str) -> Result<BTreeSet<String>> {
    Ok(load_trials(&ctx.access, &ctx.owner, run_id)
        .await?
        .into_iter()
        .filter(|trial| trial.completion.is_some())
        .map(|trial| trial.identity.trial_id)
        .collect())
}

pub(super) async fn resume(
    ctx: &EvalContext,
    args: &EvalResumeArgs,
    deps: &Deps<'_>,
    out: &mut dyn Write,
) -> Result<()> {
    let marker = runner::run_dir(&ctx.runs_dir(), &args.run_id)?.join(CANCEL_MARKER);
    let had_marker = marker.exists();
    let landed = landed_attempts(ctx, &args.run_id).await?;
    let result = follow(
        ctx,
        &args.run_id,
        landed,
        !args.json,
        out,
        runner::resume(
            &ctx.access,
            runner::RunLocation {
                owner: &ctx.owner,
                run_id: &args.run_id,
                runs_dir: &ctx.runs_dir(),
            },
            deps.executor,
            deps.registry,
            deps.cancel.clone(),
            &deps.options,
        ),
    )
    .await;
    if result.is_ok() && had_marker && !args.json {
        writeln!(out, "cleared the cancel marker {}", marker.display())?;
    }
    finish(ctx, &args.run_id, args.json, result, out).await
}

pub(super) fn profiles_by_cell(args: &EvalRunArgs) -> Result<BTreeMap<&str, &str>, String> {
    let mut cells = BTreeSet::new();
    for cell in &args.cells {
        if !cells.insert(cell.cell_id.as_str()) {
            return Err(format!(
                "--cell declares cell {:?} more than once",
                cell.cell_id
            ));
        }
    }
    let mut profiles: BTreeMap<&str, &str> = BTreeMap::new();
    for (cell_id, profile_id) in &args.profiles {
        if !cells.contains(cell_id.as_str()) {
            return Err(format!(
                "--profile names cell {cell_id:?}, which no --cell declares"
            ));
        }
        if profiles.insert(cell_id, profile_id).is_some() {
            return Err(format!("--profile names cell {cell_id:?} more than once"));
        }
    }
    Ok(profiles)
}

pub(super) async fn run_request(
    ctx: &EvalContext,
    args: &EvalRunArgs,
) -> Result<(RunRequest, Vec<SubjectPack>)> {
    let profiles = profiles_by_cell(args).map_err(anyhow::Error::msg)?;
    let mut cells = Vec::with_capacity(args.cells.len());
    let mut packs = Vec::with_capacity(args.cells.len());
    let mut divergences: Vec<Divergence> = match &args.divergences {
        Some(path) => serde_json::from_slice(
            &std::fs::read(path).with_context(|| format!("reading {}", path.display()))?,
        )
        .with_context(|| format!("{} is not a list of divergences", path.display()))?,
        None => Vec::new(),
    };
    for cell in &args.cells {
        let pack =
            resolve_subject_pack(&ctx.home_dir, &cell.pack, args.registry.as_deref()).await?;
        let agent_slot = match &cell.agent {
            Some(agent) => agent.clone(),
            None => pack.default_agent()?,
        };
        divergences.extend(
            super::subject::pack_divergences(pack.directory())?
                .into_iter()
                .map(|divergence| divergence.in_cell(&cell.cell_id)),
        );
        cells.push(CellRequest {
            cell_id: cell.cell_id.clone(),
            label: cell.cell_id.clone(),
            source: pack.source.clone(),
            agent_slot,
            inference_profile_id: match profiles.get(cell.cell_id.as_str()) {
                Some(profile) => (*profile).to_owned(),
                None => ctx.default_inference_profile().await?,
            },
        });
        packs.push(pack);
    }
    let request = RunRequest {
        run_id: args
            .run_id
            .clone()
            .unwrap_or_else(|| default_id(&args.definition_id)),
        owner: ctx.owner.clone(),
        evaluator_did: ctx
            .access
            .actor_did()
            .context("evaluation requires a caller identity")?,
        definition_id: args.definition_id.clone(),
        split: args.split,
        case_ids: (!args.cases.is_empty()).then(|| args.cases.clone()),
        cells,
        trials_per_case: args.trials,
        seed_base: args.seed_base,
        deadline_secs: None,
        concurrency: args.concurrency,
        max_infra_retries: args.max_infra_retries,
        breaker_threshold: default_breaker_threshold(),
        purpose: args.purpose.clone(),
        source_commit: source_commit(),
        source_dirty: source_dirty(),
        captures: Vec::new(),
        runs_dir: ctx.runs_dir(),
        divergences: Some(divergences),
    };
    Ok((request, packs))
}

pub(super) async fn follow<F>(
    ctx: &EvalContext,
    run_id: &str,
    landed: BTreeSet<String>,
    print: bool,
    out: &mut dyn Write,
    running: F,
) -> Result<RunOutcome>
where
    F: Future<Output = Result<RunOutcome>>,
{
    let mut progress = LandedTrials {
        ctx,
        run_id,
        landed,
        out,
    };
    follow_progress(print, &mut progress, running).await
}

struct LandedTrials<'a> {
    ctx: &'a EvalContext,
    run_id: &'a str,
    landed: BTreeSet<String>,
    out: &'a mut dyn Write,
}

impl Progress for LandedTrials<'_> {
    async fn report(&mut self) {
        report_landed(self.ctx, self.run_id, &mut self.landed, &mut *self.out).await;
    }
}

async fn report_landed(
    ctx: &EvalContext,
    run_id: &str,
    landed: &mut BTreeSet<String>,
    out: &mut dyn Write,
) {
    let trials = match load_trials(&ctx.access, &ctx.owner, run_id).await {
        Ok(trials) => trials,
        Err(error) => {
            tracing::warn!(run_id, error = %format!("{error:#}"), "could not read the run's trials for progress");
            return;
        }
    };
    let mut new: Vec<_> = trials
        .into_iter()
        .filter(|trial| trial.completion.is_some() && !landed.contains(&trial.identity.trial_id))
        .collect();
    new.sort_by(|left, right| {
        let key = |trial: &gents::eval::TrialRecord| {
            (
                trial.identity.cell_id.clone(),
                trial.identity.case_id.clone(),
                trial.identity.trial_index,
                trial.identity.attempt,
            )
        };
        key(left).cmp(&key(right))
    });
    for trial in new {
        let identity = &trial.identity;
        if let Err(error) = writeln!(
            out,
            "landed {} {} #{} attempt {}",
            identity.cell_id, identity.case_id, identity.trial_index, identity.attempt
        ) {
            tracing::warn!(error = %error, "could not write a progress line");
            return;
        }
        landed.insert(identity.trial_id.clone());
    }
}

async fn finish(
    ctx: &EvalContext,
    run_id: &str,
    json: bool,
    result: Result<RunOutcome>,
    out: &mut dyn Write,
) -> Result<()> {
    let outcome = result?;
    let stopped = (outcome.cancelled || outcome.abandoned > 0).then(|| {
        format!(
            "run {run_id} stopped before it finished ({} completed, {} abandoned this pass); `gents utils eval resume {run_id}` continues it",
            outcome.completed, outcome.abandoned
        )
    });
    let report = load_report(&ctx.access, &ctx.owner, &ctx.runs_dir(), run_id).await?;
    if json {
        write_json(out, &report)?;
    } else {
        render::report_table(&report, out)?;
    }
    match stopped {
        Some(note) => Err(anyhow!(note)),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::eval_command;
    use crate::cli::EvalCommand;

    #[test]
    fn only_the_switch_allows_host_bash_and_only_on_commands_that_run_trials() {
        for argv in [
            &["run", "d", "--cell", "a=/p", "--allow-host-bash"][..],
            &[
                "batch",
                "--plan",
                "p",
                "--concurrency",
                "1",
                "--allow-host-bash",
            ],
            &["resume", "r", "--allow-host-bash"],
        ] {
            assert!(eval_command(argv).allows_host_bash(), "{argv:?}");
            let without = &argv[..argv.len() - 1];
            assert!(!eval_command(without).allows_host_bash(), "{without:?}");
        }
        assert!(!eval_command(&["list"]).allows_host_bash());
    }

    #[test]
    fn an_empty_switch_is_off_and_an_unknown_one_is_refused() {
        use crate::cli::parse_switch;
        for off in ["", " ", "0", "false", "No", "off"] {
            assert_eq!(parse_switch(off), Ok(false), "{off:?}");
        }
        for on in ["1", "true", "YES", "on"] {
            assert_eq!(parse_switch(on), Ok(true), "{on:?}");
        }
        assert!(parse_switch("maybe").unwrap_err().contains("use 1 or 0"));
    }

    #[test]
    fn batch_help_advertises_the_preview_requirement_to_the_container_launcher() {
        use clap::CommandFactory;
        let mut cli = crate::cli::Cli::command();
        let batch = cli
            .find_subcommand_mut("utils")
            .and_then(|utils| utils.find_subcommand_mut("eval"))
            .and_then(|eval| eval.find_subcommand_mut("batch"))
            .unwrap();
        assert!(batch
            .render_long_help()
            .to_string()
            .split_whitespace()
            .any(|word| word == "require_ux_preview"));
    }

    #[test]
    fn containerized_launchers_reach_run_arguments_through_their_environment() {
        use clap::CommandFactory;
        let cli = crate::cli::Cli::command();
        let eval = cli
            .find_subcommand("utils")
            .and_then(|utils| utils.find_subcommand("eval"))
            .unwrap();
        let env = |command: &str, id: &str| {
            eval.find_subcommand(command)
                .unwrap()
                .get_arguments()
                .find(|arg| arg.get_id() == id)
                .and_then(|arg| arg.get_env())
                .and_then(|name| name.to_str())
                .map(str::to_owned)
        };
        for command in ["run", "batch", "resume"] {
            assert_eq!(
                env(command, "allow_host_bash").as_deref(),
                Some("GENTS_EVAL_ALLOW_HOST_BASH"),
                "{command}"
            );
            assert_eq!(
                env(command, "placement_scope").as_deref(),
                Some("GENTS_EVAL_SCOPE"),
                "{command}"
            );
            assert_eq!(
                env(command, "trial_timeout").as_deref(),
                Some("GENTS_EVAL_TRIAL_TIMEOUT"),
                "{command}"
            );
        }
        let parse_without_env = |argv: &[&str]| -> EvalCommand {
            use clap::FromArgMatches;
            let matches = crate::cli::Cli::command()
                .mut_subcommand("utils", |utils| {
                    utils.mut_subcommand("eval", |eval| {
                        eval.mut_subcommands(|sub| sub.mut_args(|arg| arg.env(None)))
                    })
                })
                .try_get_matches_from(
                    ["gents", "utils", "eval"]
                        .into_iter()
                        .chain(argv.iter().copied()),
                )
                .unwrap();
            let cli = crate::cli::Cli::from_arg_matches(&matches).unwrap();
            let Some(crate::cli::Command::Utils {
                command: crate::cli::UtilsCommand::Eval { command: cmd },
            }) = cli.command
            else {
                panic!("not an eval command");
            };
            cmd
        };
        assert_eq!(
            parse_without_env(&["batch", "--plan", "p", "--concurrency", "4"]).trial_timeout_secs(),
            None
        );
        assert_eq!(
            parse_without_env(&[
                "batch",
                "--plan",
                "p",
                "--concurrency",
                "4",
                "--trial-timeout",
                "2400"
            ])
            .trial_timeout_secs(),
            Some(2400)
        );
        assert_eq!(
            parse_without_env(&["run", "d", "--cell", "a=/p", "--trial-timeout", "900"])
                .trial_timeout_secs(),
            Some(900)
        );
        assert_eq!(
            parse_without_env(&["resume", "r", "--trial-timeout", "1800"]).trial_timeout_secs(),
            Some(1800)
        );
        assert_eq!(
            crate::cli::parse_optional_positive_secs(""),
            Ok(crate::cli::OptionalPositiveSecs(None))
        );
        assert!(crate::cli::parse_optional_positive_secs("0").is_err());
        assert!(crate::cli::parse_optional_positive_secs("abc").is_err());
        assert_eq!(
            eval_command(&["batch", "--plan", "p", "--concurrency", "4"]).placement_scope(),
            crate::cli::EvalScopeModeArg::Auto
        );
        assert_eq!(
            eval_command(&[
                "batch",
                "--plan",
                "p",
                "--concurrency",
                "4",
                "--scope",
                "pooled"
            ])
            .placement_scope(),
            crate::cli::EvalScopeModeArg::Pooled
        );
        assert_eq!(
            eval_command(&["run", "d", "--cell", "a=/p", "--scope", "dedicated"]).placement_scope(),
            crate::cli::EvalScopeModeArg::Dedicated
        );
        assert_eq!(env("run", "cases").as_deref(), Some("GENTS_EVAL_CASES"));
        assert_eq!(
            env("run", "seed_base").as_deref(),
            Some("GENTS_EVAL_SEED_BASE")
        );

        let EvalCommand::Run(args) = eval_command(&[
            "run", "d", "--cell", "a=/p", "--case", "one,two", "--case", "three",
        ]) else {
            panic!("not a run");
        };
        assert_eq!(args.cases, ["one", "two", "three"]);
    }

    #[test]
    fn max_wave_size_is_pure_cli_arg_requiring_positive_integer() {
        use clap::{CommandFactory, Parser};

        let cli = crate::cli::Cli::command();
        let eval = cli
            .find_subcommand("utils")
            .and_then(|utils| utils.find_subcommand("eval"))
            .unwrap();
        for command in ["run", "batch", "resume"] {
            let arg = eval
                .find_subcommand(command)
                .unwrap()
                .get_arguments()
                .find(|arg| arg.get_id() == "max_wave_size")
                .unwrap_or_else(|| panic!("{command} missing --max-wave-size"));
            assert_eq!(
                arg.get_env(),
                None,
                "--max-wave-size on {command} must be a pure CLI arg with no env var"
            );
        }

        assert_eq!(
            eval_command(&["run", "d", "--cell", "a=/p"]).max_wave_size(),
            None
        );
        assert_eq!(
            eval_command(&["batch", "--plan", "p", "--concurrency", "4"]).max_wave_size(),
            None
        );
        assert_eq!(eval_command(&["resume", "r"]).max_wave_size(), None);
        assert_eq!(
            eval_command(&["run", "d", "--cell", "a=/p", "--max-wave-size", "6"]).max_wave_size(),
            Some(6)
        );
        assert_eq!(
            eval_command(&[
                "batch",
                "--plan",
                "p",
                "--concurrency",
                "16",
                "--max-wave-size",
                "12",
            ])
            .max_wave_size(),
            Some(12)
        );
        assert_eq!(
            eval_command(&["resume", "r", "--max-wave-size", "4"]).max_wave_size(),
            Some(4)
        );

        for bad in ["0", "-1", "129", "abc", ""] {
            assert!(
                crate::cli::Cli::try_parse_from([
                    "gents",
                    "utils",
                    "eval",
                    "batch",
                    "--plan",
                    "p",
                    "--concurrency",
                    "4",
                    "--max-wave-size",
                    bad,
                ])
                .is_err(),
                "expected --max-wave-size {bad:?} to be rejected"
            );
            assert!(
                crate::cli::Cli::try_parse_from([
                    "gents",
                    "utils",
                    "eval",
                    "run",
                    "d",
                    "--cell",
                    "a=/p",
                    "--max-wave-size",
                    bad,
                ])
                .is_err(),
                "expected --max-wave-size {bad:?} to be rejected on run"
            );
            assert!(
                crate::cli::Cli::try_parse_from([
                    "gents",
                    "utils",
                    "eval",
                    "resume",
                    "r",
                    "--max-wave-size",
                    bad,
                ])
                .is_err(),
                "expected --max-wave-size {bad:?} to be rejected on resume"
            );
        }
    }

    #[test]
    fn allow_node_oauth_defaults_off_and_accepts_switch_on_run_batch_and_resume() {
        use clap::CommandFactory;

        let cli = crate::cli::Cli::command();
        let eval = cli
            .find_subcommand("utils")
            .and_then(|utils| utils.find_subcommand("eval"))
            .unwrap();
        for command in ["run", "batch", "resume"] {
            let arg = eval
                .find_subcommand(command)
                .unwrap()
                .get_arguments()
                .find(|arg| arg.get_id() == "allow_node_oauth")
                .unwrap_or_else(|| panic!("{command} missing --allow-node-oauth"));
            assert_eq!(
                arg.get_env().and_then(|v| v.to_str()),
                Some("GENTS_EVAL_ALLOW_NODE_OAUTH")
            );
        }
        assert!(eval
            .find_subcommand("list")
            .unwrap()
            .get_arguments()
            .all(|arg| arg.get_id() != "allow_node_oauth"));

        let parse_without_env = |argv: &[&str]| -> EvalCommand {
            use clap::FromArgMatches;
            let matches = crate::cli::Cli::command()
                .mut_subcommand("utils", |utils| {
                    utils.mut_subcommand("eval", |eval| {
                        eval.mut_subcommands(|sub| sub.mut_args(|arg| arg.env(None)))
                    })
                })
                .try_get_matches_from(
                    ["gents", "utils", "eval"]
                        .into_iter()
                        .chain(argv.iter().copied()),
                )
                .unwrap();
            let cli = crate::cli::Cli::from_arg_matches(&matches).unwrap();
            let Some(crate::cli::Command::Utils {
                command: crate::cli::UtilsCommand::Eval { command: cmd },
            }) = cli.command
            else {
                panic!("not an eval command");
            };
            cmd
        };

        assert!(!parse_without_env(&["run", "d", "--cell", "a=/p"]).allows_node_oauth());
        assert!(
            !parse_without_env(&["batch", "--plan", "p", "--concurrency", "4"]).allows_node_oauth()
        );
        assert!(!parse_without_env(&["resume", "r"]).allows_node_oauth());

        assert!(
            parse_without_env(&["run", "d", "--cell", "a=/p", "--allow-node-oauth"])
                .allows_node_oauth()
        );
        assert!(parse_without_env(&[
            "batch",
            "--plan",
            "p",
            "--concurrency",
            "4",
            "--allow-node-oauth",
        ])
        .allows_node_oauth());
        assert!(parse_without_env(&["resume", "r", "--allow-node-oauth"]).allows_node_oauth());
    }
}
