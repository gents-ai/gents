use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use gents_eval::checks::CheckRegistry;
use gents_eval::optimization::Proposer;
use gents_eval::runner::embedded::HostDrivenExecutor;
use gents_eval::runner::{Placement, RunOptions, TrialExecutor};
use nuclei::sync::CancellationToken;
use serde::Serialize;

use crate::cli::{EvalCommand, EvalScopeArgs};

pub(crate) struct EvalContext {
    pub(crate) access: gents_store::config_client::ConfigAccess,
    pub(crate) home_dir: PathBuf,
    pub(crate) owner: String,
    pub(crate) runtime: edge::Edge,
    pub(crate) evaluator: std::sync::Arc<dyn gents_store::identity::NodeIdentity>,
    pub(crate) client_signing: gents_store::config_client::ClientSigningCapability,
}

impl EvalContext {
    pub(crate) async fn resolve(scope: &EvalScopeArgs, runtime: edge::Edge) -> Result<Self> {
        let (access, home_dir) =
            crate::resolve_config_access(scope.home.as_deref(), scope.graphql.as_deref()).await?;
        let owner = gents_service::home_state::resolve_node_did(Some(&home_dir), None)?;
        let evaluator =
            std::sync::Arc::new(gents_service::home_state::client_identity_for(&home_dir).await?);
        let client_signing = gents_store::config_client::ClientSigningCapability::from_ed25519_key(
            evaluator.private_key_bytes(),
        )?;
        Ok(Self {
            access,
            home_dir,
            owner,
            runtime,
            evaluator,
            client_signing,
        })
    }

    pub(crate) async fn default_inference_profile(&self) -> Result<String> {
        self.access
            .transact_readonly("eval.default_inference_profile", |txn| {
                Box::pin(async move {
                    let did = gents_documents::load_default_agent_did_in_txn(txn, &self.owner)
                        .await?
                        .context("node has no default agent; select --profile explicitly")?;
                    let agent: gents_documents::Agent =
                        gents_documents::read_desired_state_typed_in_txn(
                            txn,
                            gents_store::collection::Collection::Agent,
                            &self.owner,
                            &did,
                        )
                        .await?
                        .context("default agent is unavailable; select --profile explicitly")?;
                    anyhow::ensure!(
                        agent.enabled,
                        "default agent is disabled; select --profile explicitly"
                    );
                    Ok(agent.inference_profile_id)
                })
            })
            .await
    }

    pub(crate) fn runs_dir(&self) -> PathBuf {
        runs_dir(&self.home_dir)
    }

    pub(crate) fn jobs_dir(&self) -> PathBuf {
        self.home_dir
            .join(gents_store::local::home::EVAL_DIR_NAME)
            .join("jobs")
    }
}

pub(crate) fn runs_dir(home_dir: &Path) -> PathBuf {
    home_dir
        .join(gents_store::local::home::EVAL_DIR_NAME)
        .join("runs")
}

pub(crate) struct Deps<'a> {
    pub(crate) executor: &'a dyn TrialExecutor,
    pub(crate) registry: &'a CheckRegistry,
    pub(crate) cancel: CancellationToken,
    pub(crate) options: RunOptions,
    /// A proposer supplied by the caller in place of `--proposer`; only
    /// optimization reads it, and only tests supply one.
    pub(crate) proposer: Option<&'a dyn Proposer>,
}

pub(crate) fn usage_error(command: &EvalCommand) -> Option<String> {
    match command {
        EvalCommand::Run(args) => run::profiles_by_cell(args).err(),
        EvalCommand::Export(args) => export::validate_args(args).err(),
        _ => None,
    }
}

pub(crate) async fn dispatch(command: EvalCommand, runtime: edge::Edge) -> Result<()> {
    let contained = command.allows_host_bash();
    let container_spec = match command.container_spec() {
        Some(path) => {
            let bytes = std::fs::read(path)
                .with_context(|| format!("reading --container-spec {}", path.display()))?;
            let spec: gents_eval::runner::cluster::ContainerSpec =
                serde_json::from_slice(&bytes)
                    .with_context(|| format!("parsing --container-spec {}", path.display()))?;
            anyhow::ensure!(
                spec.image_id.starts_with("sha256:") && spec.image_id.len() == 71,
                "container_spec.image_id must be a sha256 digest"
            );
            anyhow::ensure!(
                spec.relay_dir.is_dir(),
                "container_spec.relay_dir {} does not exist",
                spec.relay_dir.display()
            );
            anyhow::ensure!(
                spec.relay_script.is_file(),
                "container_spec.relay_script {} does not exist",
                spec.relay_script.display()
            );
            anyhow::ensure!(
                matches!(
                    command.executor_mode(),
                    crate::cli::EvalExecutorArg::ChildProcess
                ),
                "--container-spec requires --executor child-process"
            );
            Some(spec)
        }
        None => None,
    };
    if contained && container_spec.is_none() {
        containment::verify()?;
    }
    if matches!(
        command,
        EvalCommand::Run(_) | EvalCommand::Batch(_) | EvalCommand::Resume(_) | EvalCommand::Init(_)
    ) {
        gents_service::process_resources::prepare()?;
    }
    if let EvalCommand::Cancel(args) = &command {
        return cancel_without_context(args, runtime)
            .await
            .map_err(surface_refusal);
    }
    if let EvalCommand::Watch(args) = &command {
        return watch_while_held(args, runtime)
            .await
            .map_err(surface_refusal);
    }
    if let EvalCommand::Checks(args) = &command {
        let stdout = std::io::stdout();
        let mut out = stdout.lock();
        return checks::checks(&CheckRegistry::builtin(), args, &mut out);
    }
    if let EvalCommand::Subject(args) = &command {
        let stdout = std::io::stdout();
        let mut out = stdout.lock();
        return subject::write(args, &mut out);
    }
    if let EvalCommand::VerifySuites(args) = &command {
        let stdout = std::io::stdout();
        let mut out = stdout.lock();
        return verify_suites::run(args, &mut out).await;
    }
    if let EvalCommand::PackageSuites(args) = &command {
        let stdout = std::io::stdout();
        let mut out = stdout.lock();
        return package_suites::run(args, &mut out);
    }
    if let EvalCommand::Init(args) = &command {
        init::preflight(args).await?;
    }
    let ctx = EvalContext::resolve(command.scope(), runtime).await?;
    let executor = match command.executor_mode() {
        crate::cli::EvalExecutorArg::ChildProcess => HostDrivenExecutor::child_process(
            std::env::current_exe().context("resolving gents executable for child-process eval")?,
            Placement::dedicated_single(),
            ctx.runs_dir(),
            ctx.runtime.clone(),
        )?,
        crate::cli::EvalExecutorArg::InProcess => HostDrivenExecutor::in_process(
            crate::embedded_runtime_options(),
            Placement::dedicated_single(),
            ctx.runs_dir(),
            ctx.runtime.clone(),
        )?,
    }
    .with_evaluator_identity(ctx.evaluator.clone(), ctx.client_signing.clone());
    let executor = if let Some(spec) = container_spec {
        executor.with_container_spec(spec)
    } else if contained {
        tracing::warn!(
            "--allow-host-bash: a subject whose definition opts in runs host bash unsandboxed; \
             this process must run inside a container"
        );
        executor.contained()
    } else {
        executor
    };
    let executor = match command.trial_workspace() {
        Some(workspace) => executor.with_trial_workspace(workspace.to_path_buf()),
        None => executor,
    };
    let registry = CheckRegistry::builtin();
    let cancel = if matches!(
        command,
        EvalCommand::Run(_) | EvalCommand::Batch(_) | EvalCommand::Resume(_)
    ) {
        cancel_on_ctrl_c(if matches!(command, EvalCommand::Batch(_)) {
            "interrupt: batch runs stop launching; rerun the saved plan to resume, or interrupt again to exit now"
        } else {
            "interrupt: the run stops launching; resume it to continue, or interrupt again to exit now"
        })
    } else {
        CancellationToken::new()
    };
    let deps = Deps {
        executor: &executor,
        registry: &registry,
        cancel,
        options: RunOptions {
            scope: command.placement_scope().into_scope_selection(),
            max_wave_size: command.max_wave_size(),
            trial_timeout_secs: command.trial_timeout_secs(),
            allow_node_oauth: command.allows_node_oauth(),
            ..RunOptions::default()
        },
        proposer: None,
    };
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    // Boxed: the command futures nest deeper than the layout query depth.
    Box::pin(execute(&ctx, command, &deps, &mut out)).await
}

pub(crate) async fn execute(
    ctx: &EvalContext,
    command: EvalCommand,
    deps: &Deps<'_>,
    out: &mut dyn Write,
) -> Result<()> {
    let result = match command {
        EvalCommand::Run(args) => run::run(ctx, &args, deps, out).await,
        EvalCommand::Batch(args) => batch::run(ctx, &args, deps, out).await,
        EvalCommand::Resume(args) => run::resume(ctx, &args, deps, out).await,
        EvalCommand::List(args) => inspect::list(ctx, &args, out).await,
        EvalCommand::Show(args) => inspect::show(ctx, &args, out).await,
        EvalCommand::Trial(args) => inspect::trial(ctx, &args, out).await,
        EvalCommand::Export(args) => export::export(ctx, &args, out).await,
        EvalCommand::Compare(args) => compare::compare(ctx, &args, out).await,
        EvalCommand::Cancel(args) => manage::cancel_run(ctx, &args, out).await,
        EvalCommand::Invalidate(args) => manage::invalidate(ctx, &args, out).await,
        EvalCommand::Rm(args) => manage::rm(ctx, &args, out).await,
        EvalCommand::Watch(args) => {
            watch::watch(
                &ctx.runs_dir(),
                &args,
                None,
                || async { Ok(watch::Documents::Open(ctx)) },
                out,
            )
            .await
        }
        EvalCommand::Gc(args) => manage::gc(ctx, &args, out).await,
        EvalCommand::Checks(args) => checks::checks(deps.registry, &args, out),
        EvalCommand::Subject(args) => subject::write(&args, out),
        EvalCommand::VerifySuites(args) => verify_suites::run(&args, out).await,
        EvalCommand::PackageSuites(args) => package_suites::run(&args, out),
        EvalCommand::Init(args) => init::run(ctx, &args, deps, out).await,
    };
    result.map_err(surface_refusal)
}

/// `gents utils eval cancel` from argv alone: the marker is written before the
/// home's access is opened, since the process hosting the run may hold the
/// home's embedded node.
async fn cancel_without_context(
    args: &crate::cli::EvalRunIdArgs,
    runtime: edge::Edge,
) -> Result<()> {
    let home_dir = gents_service::home_state::resolve_home_dir(args.scope.home.as_deref());
    let purpose = async {
        let ctx = EvalContext::resolve(&args.scope, runtime).await?;
        manage::run_purpose(&ctx.access, &ctx.owner, &args.run_id).await
    };
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    manage::cancel(&runs_dir(&home_dir), &args.run_id, purpose, &mut out).await
}

/// `gents utils eval watch` from argv. The process hosting the run may hold the
/// home's embedded node; then the watch reads the files the runner leaves
/// and tries the node again only once no live process holds the run.
async fn watch_while_held(args: &crate::cli::EvalWatchArgs, runtime: edge::Edge) -> Result<()> {
    use std::io::IsTerminal;

    let stdout = std::io::stdout();
    let screen = (stdout.is_terminal() && !args.once && !args.json).then(watch::frame_screen);
    let mut out = stdout.lock();
    if screen.is_some() {
        write!(out, "{}\x1b[2J", frame::HIDE_CURSOR)?;
    }
    let watched = async {
        match EvalContext::resolve(&args.scope, runtime.clone()).await {
            Ok(ctx) => {
                watch::watch(
                    &ctx.runs_dir(),
                    args,
                    screen,
                    || async { Ok(watch::Documents::Open(&ctx)) },
                    &mut out,
                )
                .await
            }
            Err(error) if watch::store_locked(&error) => {
                tracing::debug!(
                    error = %format!("{error:#}"),
                    "node held, reading runner files"
                );
                let home_dir =
                    gents_service::home_state::resolve_home_dir(args.scope.home.as_deref());
                watch::watch(
                    &runs_dir(&home_dir),
                    args,
                    screen,
                    || watch::reopen(|| EvalContext::resolve(&args.scope, runtime.clone())),
                    &mut out,
                )
                .await
            }
            Err(error) => Err(error),
        }
    };
    let result = if screen.is_some() {
        nuclei::select! {
            result = watched => result,
            _ = nuclei::signal::ctrl_c() => Ok(()),
        }
    } else {
        watched.await
    };
    if screen.is_some() {
        write!(out, "{}", frame::SHOW_CURSOR)?;
        out.flush()?;
    }
    result
}

/// A token Ctrl-C cancels: the loop stops launching, in-flight trials stay
/// open for a resume, and a second Ctrl-C exits at once with 130.
pub(crate) fn cancel_on_ctrl_c(first_warning: &'static str) -> CancellationToken {
    let token = CancellationToken::new();
    let cancel = token.clone();
    nuclei::spawn(async move {
        on_interrupts(nuclei::signal::ctrl_c, &cancel, first_warning, || {
            std::process::exit(130)
        })
        .await;
    })
    .detach();
    token
}

async fn on_interrupts<S>(
    mut next: impl FnMut() -> S,
    cancel: &CancellationToken,
    first_warning: &str,
    exit: impl FnOnce(),
) where
    S: std::future::Future<Output = std::io::Result<()>>,
{
    if next().await.is_err() {
        return;
    }
    tracing::warn!("{first_warning}");
    cancel.cancel();
    if next().await.is_err() {
        return;
    }
    tracing::warn!("second interrupt: exiting without waiting for in-flight trials");
    exit();
}

const PROGRESS_INTERVAL: std::time::Duration = std::time::Duration::from_millis(500);

pub(crate) trait Progress {
    /// A failed read only delays the lines; it never stops the loop.
    async fn report(&mut self);
}

/// Drive `running` to its end, with `progress` reported on a timer and once
/// more at the end when `print` is set. The read is polled beside the loop,
/// never instead of it: the loop may hold a transaction the read waits on.
pub(crate) async fn follow_progress<T>(
    print: bool,
    progress: &mut impl Progress,
    running: impl std::future::Future<Output = T>,
) -> T {
    let mut running = std::pin::pin!(running);
    let mut ticker = nuclei::time::interval(PROGRESS_INTERVAL);
    ticker.set_missed_tick_behavior(nuclei::time::MissedTickBehavior::Delay);
    let result = loop {
        nuclei::select! {
            result = &mut running => break result,
            () = async {
                ticker.tick().await;
                progress.report().await;
            }, if print => {}
        }
    };
    if print {
        progress.report().await;
    }
    result
}

pub(crate) fn surface_refusal(error: anyhow::Error) -> anyhow::Error {
    let verbatim = gents_eval::report::report_refused(&error)
        .map(ToString::to_string)
        .or_else(|| gents_eval::runner::freeze_refused(&error).map(ToString::to_string))
        .or_else(|| gents::eval::already_invalidated(&error).map(ToString::to_string))
        .or_else(|| gents_eval::runner::provider_down(&error).map(ToString::to_string));
    match verbatim {
        Some(text) => anyhow::anyhow!(text),
        None => error,
    }
}

pub(crate) fn write_json<T>(out: &mut dyn Write, value: &T) -> Result<()>
where
    T: Serialize,
{
    serde_json::to_writer_pretty(&mut *out, value)?;
    writeln!(out)?;
    Ok(())
}

pub(crate) fn source_commit() -> String {
    option_env!("GENTS_BUILD_GIT_SHA")
        .unwrap_or("unknown")
        .to_owned()
}

pub(crate) fn source_dirty() -> bool {
    option_env!("GENTS_BUILD_GIT_DIRTY") == Some("true")
}

pub(crate) fn default_id(definition_id: &str) -> String {
    let random = uuid::Uuid::new_v4().as_u128() as u16;
    format_default_id(definition_id, chrono::Utc::now().timestamp_millis(), random)
}

fn format_default_id(definition_id: &str, unix_ms: i64, random: u16) -> String {
    format!("{definition_id}-{unix_ms}-{random:04x}")
}

pub(crate) const UNCALIBRATED_BANNER: &str =
    "policy defaults are uncalibrated until an A/A calibration run has set them";

pub(crate) fn load_policy(
    arg: &crate::cli::PolicyArg,
) -> Result<gents_eval::optimization::PolicyV2> {
    use anyhow::Context;
    match arg {
        crate::cli::PolicyArg::Defaults => Ok(gents_eval::optimization::PolicyV2::uncalibrated()),
        crate::cli::PolicyArg::File(path) => {
            let bytes = std::fs::read(path)
                .with_context(|| format!("reading policy {}", path.display()))?;
            serde_json::from_slice(&bytes)
                .with_context(|| format!("parsing policy {}", path.display()))
        }
    }
}

mod batch;
mod checks;
mod compare;
mod containment;
mod export;
mod frame;
pub(crate) use frame::terminal_size;
pub(crate) mod init;
mod inspect;
pub(crate) mod manage;
mod package_suites;
pub(crate) mod render;
mod run;
pub(crate) mod subject;
#[cfg(test)]
pub(crate) mod testing;
mod verify_suites;
mod watch;
