//! Client adapter layer: command-line interface and operator commands for the Gents runtime.
//!
//! Lean models live in `crates/gents/proofs/Proofs/Clients/`; unit test helpers live in `src/test_support.rs`.

#![recursion_limit = "256"]

#[cfg(test)]
use gents_service::home_state::default_data_dir;
#[cfg(test)]
use gents_service::home_state::load_initialized_home_identity;
#[cfg(test)]
use gents_service::home_state::read_init_config;
use gents_service::home_state::resolve_home_dir;
use gents_service::keychain_wait;
#[cfg(test)]
use std::path::Path;

use anyhow::{Context, Result};
#[cfg(test)]
use gents::defra_node::NodeBuilder;

mod cli;
mod commands;
mod config_bundle;
mod config_import;
mod config_writes;
mod desired_state;
mod graphql_access;
mod interactive_backend;
mod next_call;
mod operation_failure;
mod request_helpers;
mod shared;
#[cfg(test)]
pub(crate) mod test_support;
mod version;

use cli::*;

use config_bundle::*;
use config_import::*;
pub(crate) use gents_client_ops::access::{
    absolutize, close_offline_access, current_keychain_wait, embedded_runtime_options,
    host_executable, overwritable_home, resolve_config_access, resolve_config_access_for,
    server_start_failure_hint, shell_word,
};
pub(crate) use gents_client_ops::args::{
    resolve_backend_config_with_preset, BackendResolutionMode,
};
pub(crate) use gents_client_ops::report::{print_json, print_ndjson};
pub(crate) use gents_client_ops::DEFAULT_LOG_FILTER;
use graphql_access::*;
use request_helpers::*;

#[cfg(test)]
#[ctor::ctor]
fn select_unit_test_homes() {
    gents_service::home_state::use_unit_test_homes();
}

const DEFAULT_INTERACTIVE_WAIT_TIMEOUT_SECS: u64 = 86_400;
const ROOT_HELP_TEMPLATE: &str = "\
{about-with-newline}
{usage-heading} {usage}

\x1b[1;4mCommands:\x1b[0m
  accounts    Sign in to providers and gents cloud, and manage accounts
  acp         Run the Agent Client Protocol (ACP) adapter over stdio for IDEs
  automation  Goals, tasks and plugin jobs
  config      Agents, backends, tools, MCP services and packs
  export      Export scrubbed session datasets for SFT and LoRA training
  import      Import local agent history and configuration
  migrate     Inspect or run a staged store migration for an offline home
  runtime     Run, install, diagnose and reset the local runtime
  sessions    List, show and fork sessions
  status      Show the current local runtime status
  utils       Data, debugging, evals and optimization

Run `gents` with no command to set up a home and open a conversation.
Run `gents PROMPT` to open it with PROMPT as the first message.
Run `gents -p MESSAGE` to send one message and print the reply.
Run `gents --continue [SESSION_ID]` to pick a session, or else the latest one, back up with its agent.
Run `gents <command> --help` for details.

\x1b[1;4mOptions:\x1b[0m
{options}";
const INIT_AFTER_HELP: &str = "\
Bootstrap a local home directory with one default backend, one default agent, and a safe read-only Tools document.

Examples:
  gents init
  gents init --inference-url http://HOST:PORT/v1 --model-name MODEL
  gents init --backend-preset openrouter --model-name MODEL
  gents init --backend-preset openai --model-name MODEL
  gents init --backend-preset claude-cli-subscription   # then: gents accounts login claude
  gents init --write
  gents init --yolo
  gents init --inference-url http://HOST:PORT/v1 --model-name MODEL --write
  gents init --defra-query-collection AgentRequest
  gents init --identity-only
  gents init --identity-only --identity-backend macos-keychain --keychain-label LABEL
  gents init --identity-only --identity-backend macos-system-keychain --keychain-label LABEL
  gents init --identity-only --identity-backend macos-secure-enclave --secure-enclave-label LABEL

Next:
  llama-server -hf google/gemma-4-12B-it-qat-q4_0-gguf
  gents runtime server
  gents";
const PROVISION_AFTER_HELP: &str = "\
Provision binds a portable manifest root to this host's initialized identity,
applies it locally, and verifies an exact post-apply diff.

Examples:
  gents runtime provision --home /path/to/home --root infra/agents/HOST/AGENT
  gents runtime provision --root infra/agents/mini-1/mini-1-engineer
  gents runtime provision --root infra/agents/dev/dev-agent --bootstrap-file-identity
  gents runtime provision --root infra/agents/mini-1/mini-1-engineer --bootstrap-macos-keychain --keychain-label LABEL
  gents runtime provision --root infra/agents/mini-1/mini-1-engineer --bootstrap-macos-system-keychain --keychain-label LABEL
  gents runtime provision --root infra/agents/mini-1/mini-1-engineer --bootstrap-macos-secure-enclave --secure-enclave-label LABEL

Production low-level flow:
  gents init --identity-only --identity-backend macos-keychain --keychain-label LABEL
  gents init --identity-only --identity-backend macos-system-keychain --keychain-label LABEL
  gents init --identity-only --identity-backend macos-secure-enclave --secure-enclave-label LABEL
  gents config apply --root <root> --home <home> --bind-node-did home
  gents config diff --root <root> --home <home> --bind-node-did home

File-key development flow:
  gents runtime provision --root <root> --bootstrap-file-identity";
const RESET_AFTER_HELP: &str = "\
Examples:
  gents runtime reset
  gents runtime reset --home /path/to/home";
const SERVER_AFTER_HELP: &str = "\
`server` reads the initialized home directory, starts the embedded DefraDB runtime, serves GraphQL locally, and starts PINC P2P unless `--p2p-transport none`, `GENTS_P2P_TRANSPORT=none`, or `<HOME>/network.json` disables it.

Common flow:
  gents

Identity note:
  Standalone server startup supports file keys, macOS login- and System-keychain software-key homes initialized with identity_backend=macos-keychain or macos-system-keychain, and macOS Secure Enclave homes initialized with identity_backend=macos-secure-enclave.
  Homes with a real node DID and no key_path must include a supported identity_backend and label in init.json.";
const P2P_AFTER_HELP: &str = "\
Examples:
  gents runtime p2p status
  gents runtime p2p peers --home /path/to/home
  gents runtime p2p diagnose

  # Authenticated enrollment operator decisions and observation:
  gents runtime p2p enrollment approve <request-id> --level operator
  gents runtime p2p enrollment deny <request-id>
  gents runtime p2p pairings list

  # Service discovery:
  gents runtime p2p network register
  gents runtime p2p network list
  gents runtime p2p templates list

  # Low-level non-authoritative live wiring for diagnostics/repair:
  gents runtime p2p admin connect --peer <peer-id-or-address>
  gents runtime p2p admin replicators add --peer <peer-id-or-address> --profile discovery";
const SCHEMA_AFTER_HELP: &str = "\
Apply app-specific DefraDB collection schemas to a running or local store.

Examples:
  gents utils data schema apply ./app-schemas
  gents utils data schema apply ./app-schemas --graphql http://127.0.0.1:9191/api/v0/graphql
  gents utils data schema apply ./schemas/action_request.graphql --patch ./schemas/action_request.patch.json

Directory inputs apply *.graphql and *.gql files, then additive patch files
named *.patch.json or *.json-patch. Patch files contain a JSON Patch array, or
an object with Patch/patch.";
const STATUS_AFTER_HELP: &str = "\
Status reads the local runtime by default.

Examples:
  gents status
  gents status --home /path/to/home
  gents status --graphql http://127.0.0.1:9191/api/v0/graphql";
const BACKGROUND_AFTER_HELP: &str = "\
Lists AgentToolCall rows persisted with await_mode=background and enriches them with live runtime liveness when available.
Live native-process enrichment requires --graphql pointing at the running runtime; local --home reads print NATIVE_TOOL=unknown.
Native-process matches are scoped by tool name because runtime liveness does not expose per-call native process IDs.

Examples:
  gents utils debug background list
  gents utils debug background list --home /path/to/home
  gents utils debug background list --graphql http://127.0.0.1:9191/api/v0/graphql
  gents utils debug background list --request REQUEST_ID
  gents utils debug background list --state running --age-gt 5m
  gents utils debug background list --output json";
const MCP_AFTER_HELP: &str = "\
Examples:
  gents config mcp register web --endpoint http://127.0.0.1:9213/mcp
  gents config mcp register web --endpoint http://127.0.0.1:9213/mcp --send-node-did
  gents config mcp probe SERVICE_ID
  gents config mcp probe --all
  gents config mcp probe SERVICE_ID --timeout 10s
  gents config mcp probe --all --graphql http://127.0.0.1:9191/api/v0/graphql --output json";
const FLEET_AFTER_HELP: &str = "\
Shows the live fleet slot-accounting snapshot exposed by the local runtime HTTP API.

Examples:
  gents utils debug fleet slots
  gents utils debug fleet slots --home /path/to/home
  gents utils debug fleet slots --graphql http://127.0.0.1:9191/api/v0/graphql";
const CLOUD_AFTER_HELP: &str = "\
Signs in through another device: the cloud prints a short code, you approve it on the
console page it names, and the workspace token is stored as an OAuthCredential document
for this node DID. Google authenticates you on that page; gents never sees a password.

Examples:
  gents accounts login cloud --cloud app.dev.gents.xyz
  GENTS_CLOUD=app.dev.gents.xyz gents accounts login cloud
  gents accounts login cloud --cloud http://127.0.0.1:9192 --home /path/to/home";
const TASK_AFTER_HELP: &str = "\
Inspect configured Task documents and create pending AgentRequests with manual trigger lineage.
For a Task with a durable-goal declaration, --session-id is a stable invocation key;
the emitted session_id is the deterministic Task/fire session derived from it.

Examples:
  gents automation task list
  gents automation task show host-check
  gents automation task run host-check
  gents automation task run host-check --args '{\"scope\":\"host\"}' --wait
  gents automation task run durable-task --session-id stable-invocation-key --wait
  gents automation task run --task-id host-check --graphql http://127.0.0.1:9191/api/v0/graphql";
const TRACE_AFTER_HELP: &str = "\
Exports one JSON object per persisted AgentToolCall row. The command reads
AgentSession, AgentRequest, AgentMessage, AgentOutputSegment, and
AgentToolCall rows without mutating runtime state.

Examples:
  gents utils debug trace export --home /path/to/home
  gents utils debug trace export --graphql http://127.0.0.1:9191/api/v0/graphql
  gents utils debug trace export --graphql http://192.0.2.10:9191/api/v0/graphql --request-id REQUEST_ID --stamp-run-id RUN_ID --limit 200 > tool-calls.jsonl
  gents utils debug trace timeline --request-id REQUEST_ID --home /path/to/home
  gents utils debug trace project --projection atif --request-id REQUEST_ID --format native-json --output-file /logs/agent/trajectory.json --home /path/to/home
  gents utils debug trace project --projection openai-codex --request-id REQUEST_ID --redaction public --home /path/to/home
  gents utils debug trace project --projection langgraph --request-id REQUEST_ID --format jsonl --home /path/to/home
  gents utils debug trace project --projection multi-agent --request-id REQUEST_ID --scope-node-did DID --home /path/to/home
  gents utils debug trace project --projection multi-agent --request-id REQUEST_ID --format eval-jsonl --home /path/to/home
  gents utils debug trace project-schema --projection multi-agent --format eval-jsonl";
const CONFIG_AFTER_HELP: &str = "\
Examples:
  gents config validate --root ./agents/default
  gents config validate --root ./agents/default --home /path/to/home --bind-node-did home
  gents config diff --root ./agents/default --home /path/to/home
  gents config apply --root ./agents/default --home /path/to/home --bind-node-did home
  gents config backend set --graphql URL --file backend.json
  gents config backend discover-models --backend-preset openrouter
  gents config agent set --graphql URL --node-did <NODE_DID> --context-id <context-id> --inference-profile-id <profile-id>
  gents config tools set --graphql URL --file tools.json";
const REQUEST_AFTER_HELP: &str = "\
`utils debug request` is the low-level document path. Most users should prefer `gents -p MESSAGE`.

Examples:
  gents utils debug request submit --content \"summarize this repo\"
  gents utils debug request show REQUEST_ID";
const RESPONSE_AFTER_HELP: &str = "\
Views the canonical terminal output of a request: the request row's
lifecycle_state and terminal_output selection.

Examples:
  gents utils debug response wait REQUEST_ID
  gents utils debug response show REQUEST_ID";
const SESSION_AFTER_HELP: &str = "\
Fork a conversation into a new session seeded from a user-turn prefix \
of the source. Child inherits node identity; agent can be swapped with \
--agent.";
const DIAGNOSE_AFTER_HELP: &str = "\
Examples:
  gents runtime diagnose
  gents runtime diagnose --home /path/to/home
  gents runtime diagnose --graphql http://127.0.0.1:9191/api/v0/graphql";
const RECOVERY_AFTER_HELP: &str = "\
Examples:
  gents runtime recovery status
  gents runtime recovery inspect
  gents runtime recovery inspect --bundle bundle-20261229T160000.000Z-abcd1234 --output json
  gents runtime recovery promote
  gents runtime recovery quarantine plugin acme/broken --reason \"crash loop\"
  gents runtime recovery unquarantine plugin acme/broken
  gents runtime recovery export-bundle --out /tmp/gents-recovery-bundle.json";
const RUNTIME_MCP_AFTER_HELP: &str = "\
Examples:
  gents runtime mcp connect
  gents runtime mcp serve
  gents runtime mcp revoke

`connect` gives the adapter its own client, approves it as you and prints the
bearer token once. `serve` listens on loopback; put a TLS proxy or tunnel in
front for a remote assistant. `revoke` ends its access.";
const TOOLS_AFTER_HELP: &str = "\
Examples:
  gents config tools explain
  gents config tools explain --agent-did AGENT_DID
  gents config tools explain --graphql http://127.0.0.1:9191/api/v0/graphql

The explain output separates model-callable tools from operator HTTP/MCP surfaces
and includes warnings for confusing defaults such as empty allowlists that mean
all, or built-in read tools that are always included today.";
const CONFIG_EXPORT_AFTER_HELP: &str = "\
Exports the desired configuration documents for one node as a
manifest root directory (`pack_config.json` with optional prompt sidecars).
The output is designed to be committed to version control and applied with
`config apply --root <dir>`.

Examples:
  gents config export --root ./my-agent
  gents config export --root ./my-agent --force
  gents config export --root ./my-agent --node-did <NODE_DID>
  gents config export --root ./my-agent --home /path/to/home --bind-node-did home";
pub(crate) const CONFIG_EXPORT_FORMAT: &str = "gents-config/v2";

/// What the CLI did, and the stderr its entry point reports a failure on.
pub struct CliExit {
    pub stderr: gents_session::native_logging::Stderr,
    pub result: Result<()>,
}

/// The exit status a refused store or unreadable key custody asks for, from the
/// error the CLI returned: each kind of refusal has one so the supervisor can
/// tell a refusal from a crash and stop retrying it.
pub fn refused_exit_code(error: &(dyn std::error::Error + 'static)) -> Option<i32> {
    gents_client_ops::refused_exit_code(error)
}

pub fn wait_stopped_exit_code(error: &(dyn std::error::Error + 'static)) -> Option<i32> {
    commands::chat::wait_stopped_exit_code(error)
}

pub fn signal_exit_code(error: &(dyn std::error::Error + 'static)) -> Option<i32> {
    commands::chat::signal_exit_code(error)
}

/// The CLI, over the field CRDT types this binary composes.
///
/// Gents names no type's crate, so `crdts` is the entry point's own list; a
/// binary that registers none passes [`CrdtExtensions::none`]. It is installed
/// for the process rather than threaded to each command because a type list is
/// the build's shape, and every store this process opens must register the same
/// one (Lean `CustomCrdts.registers_exactly_the_carried_names`).
pub fn run_cli(crdts: gents_store::local::crdt_extension::CrdtExtensions) -> CliExit {
    if let Err(error) = gents_store::local::crdt_extension::compose(crdts) {
        let stderr = gents_session::native_logging::Stderr::new(false);
        stderr.install_panic_hook();
        stderr.write(&format!("Error: {error}"));
        return CliExit {
            stderr,
            result: Err(anyhow::Error::from(error)),
        };
    }
    let cli = parse_cli(std::env::args_os()).unwrap_or_else(|error| error.exit());
    let stderr = gents_session::native_logging::Stderr::new(system_log(cli.command.as_ref()));
    stderr.install_panic_hook();
    let edge_config = if is_eval_store_memory(cli.command.as_ref()) {
        gents_store::edge_runtime::gents_eval_edge_config(
            "gents-cli",
            gents_store::edge_runtime::GENTS_EDGE_STACK_SIZE,
        )
    } else {
        gents_store::edge_runtime::gents_edge_config(
            "gents-cli",
            gents_store::edge_runtime::GENTS_EDGE_STACK_SIZE,
        )
    };
    let result = std::thread::Builder::new()
        .name("gents-cli".into())
        .stack_size(gents_store::edge_runtime::GENTS_EDGE_STACK_SIZE)
        .spawn(move || {
            let runtime = edge::EdgeRuntime::start(edge_config).context("building edge runtime")?;
            let edge = runtime.edge().clone();
            gents_protocol::graphql::install_process_edge(edge.clone());
            #[expect(
                clippy::disallowed_methods,
                reason = "CLI entry point owns the process EdgeRuntime"
            )]
            let result = edge
                .block_on(async_main(cli, edge.clone()))
                .context("running CLI edge runtime")?;
            let _ = runtime.shutdown();
            result
        })
        .context("spawning CLI runtime thread")
        .and_then(|join| match join.join() {
            Ok(result) => result,
            Err(payload) => std::panic::resume_unwind(payload),
        });
    CliExit { stderr, result }
}

/// Whether `command` runs the foreground runtime under `--system-log`.
fn system_log(command: Option<&Command>) -> bool {
    match command {
        Some(Command::Server(args)) => args.system_log,
        Some(Command::Runtime {
            command: RuntimeCommand::Server(args),
        }) => args.system_log,
        Some(Command::PrepareRuntime(args)) => args.serve.system_log,
        _ => false,
    }
}

fn is_eval_store_memory(command: Option<&Command>) -> bool {
    let serve = match command {
        Some(Command::Server(args)) => Some(args),
        Some(Command::Runtime {
            command: RuntimeCommand::Server(args),
        }) => Some(args.as_ref()),
        Some(Command::PrepareRuntime(args)) => Some(&args.serve),
        _ => None,
    };
    serve.is_some_and(|args| args.store_memory == Some(gents_host::args::StoreMemoryArg::Eval))
}

async fn async_main(cli: Cli, runtime: edge::Edge) -> Result<()> {
    let command = match cli.command {
        None => {
            return commands::start::run(
                commands::start::StartArgs {
                    home: cli.home,
                    store_key_custody: cli.store_key_custody,
                    registry: cli.registry,
                    agent: cli.agent,
                    print: cli.print,
                    max_turns: cli.max_turns,
                    write_within: cli.write_within,
                    cwd: cli.cwd,
                    steer: cli.steer,
                    detach: cli.detach,
                    prompt: cli.prompt,
                    continue_session: cli.continue_session,
                    yolo: cli.yolo,
                },
                runtime,
            )
            .await
        }
        Some(Command::NativeFsRunner(args)) => {
            return commands::native_fs_runner::native_fs_runner(args);
        }
        Some(Command::PluginBuild(args)) => {
            return gents_client_ops::packs::plugin_build(args.dir, args.test).await;
        }
        Some(Command::DocsBundle(args)) => return commands::docs_bundle::docs_bundle(args),
        #[cfg(feature = "vera")]
        Some(Command::VeraClusterTrust { genesis }) => {
            return nuclei::task::spawn_blocking(move || {
                let trust =
                    gents_store::local::document_acp::VeraClusterTrust::read_genesis(&genesis)?;
                gents_client_ops::report::print_json(&trust)
            })
            .await;
        }
        Some(Command::DesktopOp) => {
            let input = nuclei::task::spawn_blocking(|| {
                use std::io::Read;
                let mut buf = String::new();
                std::io::stdin().read_to_string(&mut buf)?;
                Ok::<_, anyhow::Error>(buf)
            })
            .join()
            .await
            .map_err(|error| anyhow::anyhow!("reading __desktop-op request: {error}"))??;
            let request: gents_protocol::desktop_op::DesktopOpRequest =
                serde_json::from_str(&input)
                    .map_err(|error| anyhow::anyhow!("decoding __desktop-op request: {error}"))?;
            let response = gents_client_ops::desktop_op::execute(&runtime, request).await;
            let encoded = serde_json::to_string(&response)
                .map_err(|error| anyhow::anyhow!("encoding __desktop-op response: {error}"))?;
            nuclei::task::spawn_blocking(move || {
                use std::io::Write;
                let mut stdout = std::io::stdout().lock();
                stdout.write_all(encoded.as_bytes())?;
                stdout.write_all(b"\n")?;
                stdout.flush()
            })
            .join()
            .await
            .map_err(|error| anyhow::anyhow!("writing __desktop-op response: {error}"))??;
            return Ok(());
        }
        Some(Command::Shell(args)) => return commands::start::shell(args, runtime).await,
        Some(command) => command,
    };
    if let Command::Utils {
        command: UtilsCommand::Eval { command },
    } = &command
    {
        if let Some(message) = commands::eval::usage_error(command) {
            use clap::CommandFactory;
            Cli::command()
                .error(clap::error::ErrorKind::ArgumentConflict, message)
                .exit();
        }
    }

    // A read-only look at a home an older Gents made gives the repair's report
    // of it, before anything is asked of a node that home cannot have.
    let read_only_home = match &command {
        Command::Status(args) if args.graphql.is_none() => Some(args.home.clone()),
        Command::Service {
            command: ServiceCommand::Status(target),
        }
        | Command::Runtime {
            command:
                RuntimeCommand::Service {
                    command: ServiceCommand::Status(target),
                },
        } => Some(target.home.clone()),
        _ => None,
    };
    if let Some(home) = read_only_home {
        gents_service::repair::home::refuse_older_home(&resolve_home_dir(home.as_deref())).await?;
    }
    let telemetry = gents_service::telemetry::init(
        DEFAULT_LOG_FILTER,
        system_log(Some(&command)),
        runtime.clone(),
    )?;
    let result = match command {
        Command::Init(args) => commands::init::init(args).await,
        Command::Server(args) => {
            gents_host::serve::serve(
                args,
                runtime,
                std::sync::Arc::new(commands::serve_client::CliServeClient),
            )
            .await
        }
        Command::Service { command } => service_command(command).await,
        Command::PrepareRuntime(args) => {
            gents_host::prepare_runtime::prepare(
                args,
                runtime,
                std::sync::Arc::new(commands::serve_client::CliServeClient),
            )
            .await
        }
        Command::Acp(args) => commands::acp_adapter::run(args).await,
        Command::Status(args) => commands::status::status(args).await,
        Command::Sessions { command } => commands::session::dispatch(command).await,
        Command::Export { command } => commands::dataset_export::dispatch(command).await,
        Command::Import { command } => commands::import::dispatch(command).await,
        Command::Migrate(args) => commands::migrate::migrate(args).await,
        Command::Automation { command } => match command {
            AutomationCommand::Goal { command } => commands::goal::dispatch(command).await,
            AutomationCommand::Task { command } => commands::task::dispatch(command).await,
            AutomationCommand::Job { command } => commands::job::dispatch(command).await,
            AutomationCommand::Question { command } => commands::question::dispatch(command).await,
        },
        Command::Accounts { command } => match command {
            AuthCommand::Login { command } => match command {
                AuthLoginCommand::Codex(args) => commands::codex_login::codex_login(args).await,
                AuthLoginCommand::Grok(args) => commands::grok_login::grok_login(args).await,
                AuthLoginCommand::Claude(args) => commands::claude_login::claude_login(args).await,
                AuthLoginCommand::ClaudeGateway(args) => {
                    commands::claude_gateway_login::claude_gateway_login(args).await
                }
                AuthLoginCommand::Cloud(args) => commands::cloud::cloud_login(args).await,
            },
            AuthCommand::Probe { command } => match command {
                AuthProbeCommand::Codex(args) => {
                    commands::codex_auth_probe::codex_auth_probe(args, runtime.clone()).await
                }
                AuthProbeCommand::Grok(args) => {
                    commands::grok_auth_probe::grok_auth_probe(args, runtime.clone()).await
                }
            },
            AuthCommand::Accounts(command) => commands::accounts::dispatch(command).await,
        },
        Command::Config { command } => commands::config::dispatch(command, runtime.clone()).await,
        Command::Runtime { command } => match command {
            RuntimeCommand::Server(args) => {
                gents_host::serve::serve(
                    *args,
                    runtime,
                    std::sync::Arc::new(commands::serve_client::CliServeClient),
                )
                .await
            }
            RuntimeCommand::Service { command } => service_command(command).await,
            RuntimeCommand::Provision(args) => commands::provision::provision(args).await,
            RuntimeCommand::Reset(args) => commands::reset::reset(args).await,
            RuntimeCommand::Diagnose(args) => commands::diagnose::diagnose(args).await,
            RuntimeCommand::Recovery { command } => commands::recovery::dispatch(command).await,
            RuntimeCommand::P2p { command } => commands::p2p::dispatch(command, &runtime).await,
            RuntimeCommand::ClientAccess { command } => {
                commands::client_access::dispatch(command).await
            }
            RuntimeCommand::Mcp { command } => commands::mcp_adapter::dispatch(command).await,
            RuntimeCommand::Desktop { command } => commands::desktop::run(command).await,
            RuntimeCommand::Version => {
                print!("{}", version::version_text());
                Ok(())
            }
        },
        Command::Utils { command } => match command {
            UtilsCommand::Data { command } => match command {
                DataCommand::Query(args) => commands::query::query(args).await,
                DataCommand::Write(args) => commands::write::write(args).await,
                DataCommand::Export(args) => commands::export::export(args).await,
                DataCommand::Document { command } => commands::document::dispatch(command).await,
                DataCommand::Schema { command } => commands::schema::dispatch(command).await,
            },
            UtilsCommand::Debug { command } => match command {
                DebugCommand::Request { command } => commands::request::dispatch(command).await,
                DebugCommand::Response { command } => commands::response::dispatch(command).await,
                DebugCommand::Trace { command } => commands::trace::dispatch(command).await,
                DebugCommand::Background { command } => {
                    commands::background::dispatch(command).await
                }
                DebugCommand::Fleet { command } => commands::fleet::dispatch(command).await,
            },
            #[cfg(feature = "vera")]
            UtilsCommand::Bulletin(args) => commands::bulletin::run(args).await,
            UtilsCommand::Eval { command } => commands::eval::dispatch(command, runtime).await,
            UtilsCommand::Optimization { command } => {
                commands::optimization::dispatch(command, runtime).await
            }
        },
        #[cfg(feature = "vera")]
        Command::VeraClusterTrust { .. } => unreachable!("handled before telemetry initialization"),
        Command::Shell(_)
        | Command::NativeFsRunner(_)
        | Command::PluginBuild(_)
        | Command::DocsBundle(_)
        | Command::DesktopOp => {
            unreachable!("handled before telemetry initialization")
        }
    };
    telemetry.shutdown_async().await;
    result
}

async fn service_command(command: ServiceCommand) -> Result<()> {
    let command = match command {
        ServiceCommand::Update(args) => return gents_service::service_update::submit(args).await,
        ServiceCommand::UpdateStatus { home, operation_id } => {
            return gents_service::service_update::status(home, operation_id).await
        }
        ServiceCommand::UpdateRun { home, operation_id } => {
            return gents_service::service_update::run(home, operation_id).await
        }
        ServiceCommand::UpdateCheck { home } => {
            return gents_service::service_update::check(home).await
        }
        ServiceCommand::Repoint { home } => return commands::start::repoint(home).await,
        command => command,
    };
    use gents_service::lifecycle::ServiceLifecycleReceipt;
    use gents_service::native_service::{NativeServiceConfig, NativeServiceManager};

    let (home, executable, action) = command.into_parts();
    let home = absolutize(resolve_home_dir(home.as_deref()))?;
    let current = std::env::current_exe().context("resolving the gents executable")?;
    let executable = executable
        .map(absolutize)
        .transpose()?
        .unwrap_or_else(|| current.clone());
    let lifecycle = action.lifecycle();
    let (manager, check) = nuclei::task::spawn_blocking(move || -> Result<_> {
        let manager = NativeServiceManager::new(NativeServiceConfig::new(home, executable)?)?;
        gents_service::lifecycle::admit(&manager, lifecycle)?;
        let check = gents_service::lifecycle::check_command_launch(&manager, lifecycle, &current)?;
        Ok((manager, check))
    })
    .await?;
    if check {
        gents_service::lifecycle::check_launch(manager.home(), lifecycle).await?;
    }
    nuclei::task::spawn_blocking(move || -> Result<()> {
        let clears_keychain_wait = matches!(
            action,
            gents_service::args::ServiceAction::Stop { .. }
                | gents_service::args::ServiceAction::Uninstall
        );
        match gents_service::lifecycle::perform(&manager, &action)? {
            ServiceLifecycleReceipt::Status { service, network } => {
                let wait = current_keychain_wait(&manager.config().user_home)
                    .map(|message| format!("{message}\n"))
                    .unwrap_or_default();
                print!("{}\n{}\n{wait}", service.summary(), network.summary());
            }
            ServiceLifecycleReceipt::Uninstalled {
                definition,
                removed,
            } => {
                for line in commands::service::uninstall_summary(
                    manager.home(),
                    &definition,
                    removed,
                    manager.config().stderr_path.as_deref(),
                ) {
                    println!("{line}");
                }
            }
            ServiceLifecycleReceipt::Done | ServiceLifecycleReceipt::Installed(_) => {}
        }
        if clears_keychain_wait {
            keychain_wait::clear(&keychain_wait::wait_file(&manager.config().user_home));
        }
        Ok(())
    })
    .await
}

#[cfg(test)]
pub(crate) async fn persistent_node_builder(
    home_dir: &Path,
    data_dir: &Path,
) -> Result<NodeBuilder> {
    gents_client_ops::test_support::persistent_node_builder(home_dir, data_dir).await
}

#[cfg(test)]
pub(crate) async fn persistent_node_builder_with_stored_identity(
    home_dir: &Path,
    data_dir: &Path,
) -> Result<NodeBuilder> {
    let config = read_init_config(home_dir)?.ok_or_else(|| {
        anyhow::anyhow!(
            "gents home {} is not initialized; run `gents --home {}` first",
            home_dir.display(),
            home_dir.display()
        )
    })?;
    let identity = load_initialized_home_identity(home_dir, &config)?;
    Ok(persistent_node_builder(home_dir, data_dir)
        .await?
        .with_node_identity_did(identity.did().to_string()))
}

pub(crate) fn require_non_empty<'a>(field: &str, value: &'a str) -> Result<&'a str> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        anyhow::bail!("--{field} must not be empty");
    }
    Ok(trimmed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use gents_service::args::ToolCeilingArg;
    use gents_service::home_state::default_key_path;
    use gents_service::home_state::write_init_config;
    use gents_service::state::StoredInitConfig;
    use gents_store::identity::NodeIdentity as _;
    #[cfg(not(feature = "vera"))]
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    #[test]
    fn an_unstamped_store_missing_a_crdt_type_exits_with_the_refusal_code() {
        use gents_store::local::backend_protection::BackendProtectionError;
        use gents_store::local::store_compat::StoreCompatibilityError;
        // The shape the unstamped-store path returns: the copy check's own
        // error, boxed inside `CopyCheck`, carried by an anyhow chain.
        let error = anyhow::Error::new(BackendProtectionError::CopyCheck(Box::new(
            StoreCompatibilityError::UnregisteredCrdt {
                path: std::path::PathBuf::from("/tmp/store"),
                name: "counter".to_owned(),
            },
        )))
        .context("opening the store");
        let error: &(dyn std::error::Error + 'static) = error.as_ref();
        assert_eq!(
            gents_store::local::crdt_extension::unregistered_stored_crdt(error).as_deref(),
            Some("counter")
        );
        assert_eq!(
            refused_exit_code(error),
            Some(gents_service::native_service::UNREGISTERED_STORE_CRDT_EXIT_CODE)
        );
        assert_eq!(
            gents_service::native_service::UNREGISTERED_STORE_CRDT_EXIT_CODE,
            73
        );
    }

    #[test]
    fn refusal_exit_code_for_a_refused_store_key_is_69() {
        use gents_store::local::store_key::{StoreKeyError, StoreKeyUnavailable};
        // A Keychain that answered with a code other than "item not found":
        // the key is there and this process may not read it.
        let error = anyhow::Error::new(StoreKeyError::from(StoreKeyUnavailable::Refused {
            data_path: std::path::PathBuf::from("/tmp/home/data"),
            code: -25320,
        }))
        .context("opening the store");
        let error: &(dyn std::error::Error + 'static) = error.as_ref();
        assert_eq!(
            refused_exit_code(error),
            Some(gents_service::native_service::STORE_KEY_UNAVAILABLE_EXIT_CODE)
        );
        assert_eq!(
            gents_service::native_service::STORE_KEY_UNAVAILABLE_EXIT_CODE,
            69
        );
    }

    #[test]
    fn refusal_exit_code_for_an_unanswered_store_key_is_69() {
        use gents_store::local::store_key::{StoreKeyError, StoreKeyUnavailable};
        // The lookup ran out of time behind an access dialog that was never
        // answered, so nothing says the key is absent.
        let error = anyhow::Error::new(StoreKeyError::from(StoreKeyUnavailable::Unanswered {
            data_path: std::path::PathBuf::from("/tmp/home/data"),
            service: "com.source-inc.gents.store-key",
            keychain_label: "home".to_owned(),
            waited: std::time::Duration::from_secs(60),
        }))
        .context("opening the store");
        let error: &(dyn std::error::Error + 'static) = error.as_ref();
        assert_eq!(
            refused_exit_code(error),
            Some(gents_service::native_service::STORE_KEY_UNAVAILABLE_EXIT_CODE)
        );
        assert_eq!(
            gents_service::native_service::STORE_KEY_UNAVAILABLE_EXIT_CODE,
            69
        );
    }

    #[test]
    fn refusal_exit_code_for_a_locked_identity_key_is_69() {
        use gents_store::identity::{
            identity_key_unavailable, IdentityError, IdentityKeyUnavailable,
        };
        // The recorded identity is a Keychain item this process could not read;
        // that does not prove it is gone, so it is a refusal, not a fresh start.
        let error = anyhow::Error::new(IdentityError::KeychainReadFailed {
            label: "home".to_owned(),
            source: IdentityKeyUnavailable {
                label: "home".to_owned(),
                code: -25320,
            },
        })
        .context("loading the home identity");
        let error: &(dyn std::error::Error + 'static) = error.as_ref();
        assert!(identity_key_unavailable(error).is_some());
        assert_eq!(
            refused_exit_code(error),
            Some(gents_service::native_service::STORE_KEY_UNAVAILABLE_EXIT_CODE)
        );
        assert_eq!(
            gents_service::native_service::STORE_KEY_UNAVAILABLE_EXIT_CODE,
            69
        );
    }

    #[test]
    fn refusal_exit_code_for_locked_home_signing_keys_is_69() {
        use gents_store::local::document_acp::DocumentAcpError;
        // A home whose signing keys are in the Keychain but unreadable: the
        // home is unchanged, so restarting the process cannot fix it either.
        let error = anyhow::Error::new(DocumentAcpError::KeysLocked { code: -25320 })
            .context("opening the home");
        let error: &(dyn std::error::Error + 'static) = error.as_ref();
        assert!(DocumentAcpError::in_chain(error).is_some());
        assert_eq!(
            refused_exit_code(error),
            Some(gents_service::native_service::STORE_KEY_UNAVAILABLE_EXIT_CODE)
        );
        assert_eq!(
            gents_service::native_service::STORE_KEY_UNAVAILABLE_EXIT_CODE,
            69
        );
    }

    #[test]
    fn refusal_exit_code_keeps_a_missing_store_key_at_72() {
        use gents_protocol::operations::install_repair::{
            IncompatibleStore, IncompatibleStoreKind,
        };
        use gents_store::local::store_key::StoreKeyError;
        // The Keychain answered "item not found": the key really is gone, so
        // the earlier missing-key status still wins over the unreadable one.
        let error = anyhow::Error::new(StoreKeyError::from(IncompatibleStore {
            kind: IncompatibleStoreKind::MissingStoreKey,
            data_path: std::path::PathBuf::from("/tmp/home/data"),
        }))
        .context("opening the store");
        let error: &(dyn std::error::Error + 'static) = error.as_ref();
        assert_eq!(
            refused_exit_code(error),
            Some(gents_service::native_service::MISSING_STORE_KEY_EXIT_CODE)
        );
        assert_eq!(
            gents_service::native_service::MISSING_STORE_KEY_EXIT_CODE,
            72
        );
    }

    #[test]
    fn refusal_exit_code_is_none_for_an_unrelated_error() {
        let error = anyhow::Error::new(std::io::Error::other("the backend did not answer"))
            .context("running the turn");
        let error: &(dyn std::error::Error + 'static) = error.as_ref();
        assert_eq!(refused_exit_code(error), None);
    }

    #[test]
    fn only_a_runtime_under_the_system_log_stamps_its_stderr() {
        let flag = gents_service::native_service::SYSTEM_LOG_FLAG;
        let stamps =
            |argv: &[&str]| system_log(Cli::try_parse_from(argv).unwrap().command.as_ref());
        assert!(stamps(&["gents", "server", "--home", "/h", flag]));
        assert!(stamps(&[
            "gents", "runtime", "server", "--home", "/h", flag
        ]));
        assert!(stamps(&["gents", "prepare-runtime", "--home", "/h", flag]));
        assert!(!stamps(&["gents", "server", "--home", "/h"]));
        assert!(!stamps(&["gents", "status", "--home", "/h"]));
    }

    #[nuclei::test]
    async fn initialized_offline_node_reuses_the_home_signer() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let data = default_data_dir(&home);
        let key_path = default_key_path(&home, "default");
        std::fs::create_dir_all(key_path.parent().unwrap()).unwrap();
        let identity = gents_store::identity::KeyIdentity::load_or_create(&key_path, None).unwrap();
        let did = identity.did().to_string();
        write_init_config(
            &home,
            &StoredInitConfig {
                home: home.to_string_lossy().to_string(),
                node_name: "default".to_string(),
                node_did: did.clone(),
                key_path: Some(key_path.to_string_lossy().to_string()),
                identity_backend: None,
                keychain_label: None,
                secure_enclave_label: None,
                tool_package: None,
                tool_ceiling: ToolCeilingArg::Readonly,
                tool_root: None,
                store_encryption: Some(
                    gents_store::local::store_key::StoreEncryption::prepare(
                        gents_store::local::store_key::StoreKeyCustodyChoice::File,
                        &gents_store::local::store_key::home_key_file(&home),
                        &default_data_dir(&home),
                    )
                    .unwrap(),
                ),
                document_acp: Default::default(),
                client_identity: None,
                registry: None,
            },
        )
        .unwrap();

        let node = persistent_node_builder_with_stored_identity(&home, &data)
            .await
            .unwrap()
            .build()
            .await
            .unwrap();
        assert_eq!(node.node_identity_did(), Some(did.as_str()));
    }

    #[nuclei::test]
    async fn an_unrecorded_key_is_not_adopted_when_opening_an_older_home() {
        let temp = tempfile::tempdir().unwrap();
        let home = initialized_home(temp.path());
        let mut config = read_init_config(&home).unwrap().unwrap();
        config.store_encryption = None;
        write_init_config(&home, &config).unwrap();
        let data = default_data_dir(&home);
        let key_file = gents_store::local::store_key::home_key_file(&home);
        let before = std::fs::read(&key_file).unwrap();

        let error = match persistent_node_builder_with_stored_identity(&home, &data).await {
            Ok(_) => panic!("an unrecorded key must not be adopted"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("unrecorded file"), "{error:#}");
        assert_eq!(std::fs::read(key_file).unwrap(), before);
        assert!(!data.join("MANIFEST").exists(), "the store is never opened");
    }

    fn initialized_home(temp: &Path) -> PathBuf {
        let home = temp.join("home");
        let key_path = default_key_path(&home, "default");
        std::fs::create_dir_all(key_path.parent().unwrap()).unwrap();
        let identity = gents_store::identity::KeyIdentity::load_or_create(&key_path, None).unwrap();
        write_init_config(
            &home,
            &StoredInitConfig {
                home: home.to_string_lossy().to_string(),
                node_name: "default".to_string(),
                node_did: identity.did().to_string(),
                key_path: Some(key_path.to_string_lossy().to_string()),
                identity_backend: None,
                keychain_label: None,
                secure_enclave_label: None,
                tool_package: None,
                tool_ceiling: ToolCeilingArg::Readonly,
                tool_root: None,
                store_encryption: Some(
                    gents_store::local::store_key::StoreEncryption::prepare(
                        gents_store::local::store_key::StoreKeyCustodyChoice::File,
                        &gents_store::local::store_key::home_key_file(&home),
                        &default_data_dir(&home),
                    )
                    .unwrap(),
                ),
                document_acp: Default::default(),
                client_identity: None,
                registry: None,
            },
        )
        .unwrap();
        read_init_config(&home)
            .unwrap()
            .unwrap()
            .store_encryption
            .unwrap()
            .initialize(
                &gents_store::local::store_key::home_key_file(&home),
                &default_data_dir(&home),
            )
            .unwrap();
        home
    }

    /// A home as `gents init` leaves it: this machine's CLI client identity,
    /// its config, store key and a fresh protected store whose provenance
    /// names the runtime.
    async fn initialized_home_with_store(temp: &Path) -> PathBuf {
        let client = gents_service::home_state::client_identity_for_new_node(
            &gents_service::home_state::default_cli_identity_paths().unwrap(),
        )
        .await
        .unwrap();
        let home = initialized_home(temp);
        let config = read_init_config(&home).unwrap().unwrap();
        let identity = load_initialized_home_identity(&home, &config).unwrap();
        let data = default_data_dir(&home);
        std::fs::create_dir_all(&data).unwrap();
        let key = gents_store::local::store_key::open_home_store_key(&home, &data)
            .await
            .unwrap();
        let lock = gents_store::local::home::lock_store(&home, &data).unwrap();
        gents_store::local::backend_protection::FreshBackendStore::observe(&data, &lock)
            .await
            .unwrap()
            .initialize(
                &key,
                &identity,
                &identity::Did::new(client.did()).unwrap(),
                gents_store::local::document_acp::DocumentAcp::Local,
            )
            .await
            .unwrap();
        drop(lock);
        home
    }

    #[nuclei::test]
    async fn an_offline_access_claims_its_store_until_the_node_is_released() {
        let temp = tempfile::tempdir().unwrap();
        let home = initialized_home_with_store(temp.path()).await;

        let (access, _) = resolve_config_access(Some(&home), None).await.unwrap();
        let node = access
            .local_node()
            .expect("an offline home opens its store");
        let node = std::sync::Arc::downgrade(node);

        let error = gents_store::local::home::lock_store(&home, &default_data_dir(&home))
            .expect_err("an opened store excludes another runtime");
        assert!(
            error.lock_held().is_some(),
            "{}",
            gents_protocol::error_chain::ErrorChain(&error)
        );

        access
            .local_node()
            .unwrap()
            .shutdown()
            .await
            .expect("node shutdown");
        drop(access);
        assert_eq!(node.strong_count(), 0, "the access held the only node");
        let (reopened, _) = resolve_config_access(Some(&home), None)
            .await
            .expect("a shut down and dropped access releases the store");
        assert_eq!(reopened.mode(), "local");
        reopened
            .local_node()
            .unwrap()
            .shutdown()
            .await
            .expect("node shutdown");
    }

    #[nuclei::test]
    async fn an_offline_access_names_the_holder_of_a_claimed_store() {
        let temp = tempfile::tempdir().unwrap();
        let home = initialized_home_with_store(temp.path()).await;
        let _held = gents_store::local::home::lock_home_store(&home).unwrap();

        let error = match resolve_config_access(Some(&home), None).await {
            Ok(_) => panic!("a claimed store must not be opened a second time"),
            Err(error) => error,
        };

        assert!(
            gents_store::local::home::store_lock_held(error.as_ref()).is_some(),
            "{error:#}"
        );
    }

    #[nuclei::test]
    async fn offline_cli_access_marks_cli_holder_so_a_starting_runtime_waits_instead_of_refusing() {
        let temp = tempfile::tempdir().unwrap();
        let home = initialized_home_with_store(temp.path()).await;
        let data = default_data_dir(&home);

        let (access, _) =
            resolve_config_access_for(Some(&home), None, Some("gents utils debug request show"))
                .await
                .unwrap();

        let probe_err = gents_store::local::home::lock_store(&home, &data)
            .expect_err("an opened offline CLI access still excludes concurrent direct locks");
        let held = probe_err
            .lock_held()
            .expect("contention must classify as StoreLockHeld");
        assert_eq!(
            held.holder_kind,
            gents_store::local::home::StoreHolderKind::Cli
        );
        assert_eq!(
            held.holder_command.as_deref(),
            Some("gents utils debug request show")
        );
        let rendered = held.to_string();
        assert!(rendered.contains("Gents CLI command"), "{rendered}");
        assert!(
            rendered.contains("gents utils debug request show"),
            "{rendered}"
        );
        assert!(!rendered.contains("another Gents runtime"), "{rendered}");

        let runtime_opener = nuclei::spawn({
            let home = home.clone();
            let data = data.clone();
            async move {
                gents_store::local::home::acquire_store(
                    &home,
                    &data,
                    gents_store::test_support::UNREACHED_DEADLINE,
                )
                .await
            }
        });

        close_offline_access(access).await;

        let runtime_lock = runtime_opener
            .join()
            .await
            .unwrap()
            .expect("a starting runtime waits for an offline CLI holder instead of failing");
        let after = gents_store::local::home::lock_store(&home, &data).unwrap_err();
        assert_eq!(
            after.lock_held().unwrap().holder_kind,
            gents_store::local::home::StoreHolderKind::Runtime
        );
        drop(runtime_lock);
    }

    #[nuclei::test]
    async fn plugin_store_guarded_offline_access_fails_fast_when_runtime_startup_is_reserved() {
        let temp = tempfile::tempdir().unwrap();
        let home = initialized_home_with_store(temp.path()).await;
        let _reservation = gents_store::local::home::reserve_runtime_startup(&home)
            .await
            .unwrap();
        let plugin_guard = gents_pack::plugin::store::try_lock_store(&home).unwrap();

        let error = match gents_client_ops::access::resolve_config_access_under_plugin_store(
            &home,
            &plugin_guard,
        )
        .await
        {
            Ok(_) => {
                panic!("plugin-guarded offline access must fail fast while startup is reserved")
            }
            Err(error) => error,
        };
        assert!(
            matches!(
                error.downcast_ref::<gents_store::local::home::HomeError>(),
                Some(gents_store::local::home::HomeError::RuntimeStarting { .. })
            ),
            "expected HomeError::RuntimeStarting, got: {error:#}"
        );
    }

    #[cfg(not(feature = "vera"))]
    fn home_contents(dir: &Path, contents: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                contents.insert(path.clone(), None);
                home_contents(&path, contents);
            } else {
                let bytes = std::fs::read(&path).unwrap();
                contents.insert(path, Some(bytes));
            }
        }
    }

    #[cfg(not(feature = "vera"))]
    #[nuclei::test]
    async fn a_build_without_the_vera_node_refuses_an_offline_vera_home_without_writing_to_it() {
        gents_service::home_state::client_identity_for_new_node(
            &gents_service::home_state::default_cli_identity_paths().unwrap(),
        )
        .await
        .unwrap();
        let temp = tempfile::tempdir().unwrap();
        let home = initialized_home(temp.path());
        let mut config = read_init_config(&home).unwrap().unwrap();
        config.store_encryption = None;
        config.document_acp = gents_store::local::document_acp::DocumentAcp::Vera;
        write_init_config(&home, &config).unwrap();
        std::fs::remove_file(gents_store::local::store_key::home_key_file(&home)).unwrap();
        std::fs::create_dir_all(default_data_dir(&home)).unwrap();
        let mut before = BTreeMap::new();
        home_contents(temp.path(), &mut before);

        let error = match resolve_config_access(Some(&home), None).await {
            Ok(_) => panic!("this build cannot open an embedded Vera home"),
            Err(error) => error,
        };

        let refusal = error
            .downcast_ref::<gents_store::local::document_acp::DocumentAcpError>()
            .unwrap_or_else(|| panic!("not a document access refusal: {error:#}"));
        assert!(
            matches!(
                refusal,
                gents_store::local::document_acp::DocumentAcpError::Unavailable
            ),
            "{error:#}"
        );
        let mut after = BTreeMap::new();
        home_contents(temp.path(), &mut after);
        assert_eq!(after, before);
    }

    #[nuclei::test]
    async fn uninitialized_offline_home_requires_init() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let data = default_data_dir(&home);

        let error = match persistent_node_builder_with_stored_identity(&home, &data).await {
            Ok(_) => panic!("uninitialized home should not produce an unsigned node builder"),
            Err(error) => error,
        };

        assert!(error.to_string().contains("run `gents --home"));
    }

    #[test]
    fn canonical_import_rejects_observation_fields_instead_of_silently_dropping_them() {
        let service = serde_json::json!({"node_did":"owner","service_id":"mcp","hostname":"host"});
        for (field, value) in [
            ("status", serde_json::json!("offline")),
            ("tools", serde_json::json!([{"name":"tool"}])),
            ("version", serde_json::json!("1.2.3")),
            ("updated_at", serde_json::json!("2026-01-01T00:00:00Z")),
        ] {
            let mut input = service.clone();
            input[field] = value;
            assert!(
                gents_documents::config_projection(
                    gents_store::collection::Collection::ToolServiceRegistry,
                    Some(&input)
                )
                .is_err(),
                "{field} is not configuration"
            );
        }
    }

    #[test]
    fn canonical_service_import_preserves_optional_endpoint_and_exact_values() {
        let input = serde_json::json!({"node_did":"owner","service_id":"mcp","hostname":"host","mcp_path":null});
        let projected = gents_documents::config_projection(
            gents_store::collection::Collection::ToolServiceRegistry,
            Some(&input),
        )
        .unwrap()
        .1
        .unwrap();
        assert_eq!(projected["hostname"], "host");
        assert!(projected["mcp_path"].is_null());
        assert!(projected.get("status").is_none());
        assert_eq!(projected["node_did"], "owner");
        let mut missing_owner = input;
        missing_owner.as_object_mut().unwrap().remove("node_did");
        assert!(gents_documents::config_projection(
            gents_store::collection::Collection::ToolServiceRegistry,
            Some(&missing_owner)
        )
        .is_err());
    }
}
