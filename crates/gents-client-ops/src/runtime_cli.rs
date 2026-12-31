use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{ensure, Context, Result};
use clap::{Parser, Subcommand};
use gents_host::args::{PrepareRuntimeArgs, ServeArgs};
use gents_host::http::version::{BuildMetadata, VersionResponse};
use gents_host::serve::{BoundRootAgents, ServeClient};
use gents_service::home_state::resolve_home_dir;
use serde_json::Value;

use crate::args::{InitArgs, StatusArgs};
use crate::init::NoopInitHooks;
use crate::{without_keychain_prompts, DEFAULT_LOG_FILTER};

#[derive(Parser)]
#[command(name = "gents", version = env!("CARGO_PKG_VERSION"))]
pub struct RuntimeCli {
    #[command(subcommand)]
    pub command: RuntimeCommand,
}

#[derive(Subcommand)]
pub enum RuntimeCommand {
    /// Initialize a local Gents home directory and identity
    Init(Box<InitArgs>),
    /// Run the Gents runtime server
    Server(Box<ServeArgs>),
    /// Prepare and supervise the local runtime
    #[command(name = "prepare-runtime", hide = true)]
    PrepareRuntime(Box<PrepareRuntimeArgs>),
    /// Show the current local runtime status
    Status(StatusArgs),
}

struct ClientOpsServeClient;

#[async_trait::async_trait]
impl ServeClient for ClientOpsServeClient {
    fn report(&self, report: &Value) -> Result<()> {
        crate::report::print_json(report)
    }

    fn start_failure_hint(&self, home_dir: &Path) -> String {
        crate::access::server_start_failure_hint(home_dir)
    }

    fn version(&self) -> VersionResponse {
        VersionResponse {
            service: "gents",
            binary: "gents-client-host",
            package: env!("CARGO_PKG_NAME"),
            version: env!("CARGO_PKG_VERSION"),
            repository: env!("CARGO_PKG_REPOSITORY"),
            build: BuildMetadata {
                git_sha: option_env!("GENTS_BUILD_GIT_SHA"),
                git_ref: option_env!("GENTS_BUILD_GIT_REF"),
                git_tag: option_env!("GENTS_BUILD_GIT_TAG"),
                git_dirty: option_env!("GENTS_BUILD_GIT_DIRTY").and_then(|value| match value {
                    "true" => Some(true),
                    "false" => Some(false),
                    _ => None,
                }),
                target: option_env!("GENTS_BUILD_TARGET"),
                profile: option_env!("GENTS_BUILD_PROFILE"),
            },
        }
    }

    fn host_executable(&self) -> Option<PathBuf> {
        crate::access::host_executable()
    }

    async fn bound_root_agents(
        &self,
        _root: &Path,
        _home_dir: &Path,
        _access: &gents_store::config_client::ConfigAccess,
    ) -> Result<BoundRootAgents> {
        anyhow::bail!(
            "--root desired-state manifest binding is only supported through the `gents` CLI"
        )
    }
}

/// A Keychain grant can be scoped to the process receiving it. The explicit
/// editor action keeps that process as the runtime rather than discarding its
/// handles and asking a noninteractive child to reopen them. Automatic
/// preparation never selects this entry point; further prompts are disabled
/// once the existing identity and store key are loaded.
pub async fn prepare_runtime_after_unlock(home: &Path, edge: edge::Edge) -> Result<()> {
    ensure!(
        home.is_absolute(),
        "runtime home must be an absolute directory"
    );
    let cli = RuntimeCli::try_parse_from([
        std::ffi::OsStr::new("gents"),
        std::ffi::OsStr::new("prepare-runtime"),
        std::ffi::OsStr::new("--home"),
        home.as_os_str(),
    ])?;
    let RuntimeCommand::PrepareRuntime(mut args) = cli.command else {
        unreachable!("the explicit entry point selects runtime preparation");
    };
    args.serve.keychain_startup_approval = true;
    let telemetry =
        gents_service::telemetry::init(DEFAULT_LOG_FILTER, args.serve.system_log, edge.clone())?;
    let result =
        gents_host::prepare_runtime::prepare(*args, edge, Arc::new(ClientOpsServeClient)).await;
    telemetry.shutdown_async().await;
    result
}

/// Embedded editor launches must never trigger a system authentication dialog.
/// Explicit credential access remains with the existing browser or store-unlock owner.
pub fn run_without_keychain_prompts(
    crdts: gents_store::local::crdt_extension::CrdtExtensions,
) -> Result<()> {
    without_keychain_prompts(|| run_runtime_cli(crdts))
}

fn system_log(command: &RuntimeCommand) -> bool {
    match command {
        RuntimeCommand::Server(args) => args.system_log,
        RuntimeCommand::PrepareRuntime(args) => args.serve.system_log,
        _ => false,
    }
}

fn is_eval_store_memory(command: &RuntimeCommand) -> bool {
    let serve = match command {
        RuntimeCommand::Server(args) => Some(args.as_ref()),
        RuntimeCommand::PrepareRuntime(args) => Some(&args.serve),
        _ => None,
    };
    serve.is_some_and(|args| args.store_memory == Some(gents_host::args::StoreMemoryArg::Eval))
}

fn run_runtime_cli(crdts: gents_store::local::crdt_extension::CrdtExtensions) -> Result<()> {
    if let Err(error) = gents_store::local::crdt_extension::compose(crdts) {
        let stderr = gents::runtime::native_logging::Stderr::new(false);
        stderr.install_panic_hook();
        stderr.write(&format!("Error: {error}"));
        return Err(anyhow::Error::from(error));
    }
    let cli = RuntimeCli::parse();
    let stderr = gents::runtime::native_logging::Stderr::new(system_log(&cli.command));
    stderr.install_panic_hook();
    let edge_config = if is_eval_store_memory(&cli.command) {
        gents_store::edge_runtime::gents_eval_edge_config(
            "gents-runtime-cli",
            gents_store::edge_runtime::GENTS_EDGE_STACK_SIZE,
        )
    } else {
        gents_store::edge_runtime::gents_edge_config(
            "gents-runtime-cli",
            gents_store::edge_runtime::GENTS_EDGE_STACK_SIZE,
        )
    };
    std::thread::Builder::new()
        .name("gents-runtime-cli".into())
        .stack_size(gents_store::edge_runtime::GENTS_EDGE_STACK_SIZE)
        .spawn(move || {
            let runtime = edge::EdgeRuntime::start(edge_config).context("building edge runtime")?;
            let edge = runtime.edge().clone();
            gents_protocol::graphql::install_process_edge(edge.clone());
            #[expect(
                clippy::disallowed_methods,
                reason = "packaged runtime CLI entry point owns the process EdgeRuntime"
            )]
            let result = edge
                .block_on(async_main(cli.command, edge.clone()))
                .context("running runtime CLI edge runtime")?;
            let _ = runtime.shutdown();
            result
        })
        .context("spawning runtime CLI thread")
        .and_then(|join| match join.join() {
            Ok(result) => result,
            Err(payload) => std::panic::resume_unwind(payload),
        })
}

async fn async_main(command: RuntimeCommand, runtime: edge::Edge) -> Result<()> {
    if let RuntimeCommand::Status(args) = &command {
        if args.graphql.is_none() {
            gents_service::repair::home::refuse_older_home(&resolve_home_dir(args.home.as_deref()))
                .await?;
        }
    }
    let telemetry =
        gents_service::telemetry::init(DEFAULT_LOG_FILTER, system_log(&command), runtime.clone())?;
    let result = match command {
        RuntimeCommand::Init(args) => crate::init::init(*args, &NoopInitHooks).await,
        RuntimeCommand::Server(args) => {
            gents_host::serve::serve(*args, runtime, Arc::new(ClientOpsServeClient)).await
        }
        RuntimeCommand::PrepareRuntime(args) => {
            gents_host::prepare_runtime::prepare(*args, runtime, Arc::new(ClientOpsServeClient))
                .await
        }
        RuntimeCommand::Status(args) => crate::status::status(args).await,
    };
    telemetry.shutdown_async().await;
    result
}
