use gents_protocol::operations::install_repair::RepairInput;
use gents_protocol::operations::install_repair::{
    Blocker, HomeChoice, HomeDecision, HomeState, RepairAnswer, RepairOperation, RepairOutcome,
    RepairReceipt, ServiceMove,
};
use gents_service::repair::ServiceProgram;
use std::future::Future;
use std::io::IsTerminal as _;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::time::{Duration, Instant};

use anyhow::{ensure, Context, Result};
use clap::CommandFactory as _;
use edge::Edge as Handle;
use gents_host::args::StoreKeyCustodyArg;
use gents_observe::client_inference::{load_inference_setup_state, AgentView};
use gents_store::config_client::GraphqlEndpoint;

use crate::cli::args::ShellArgs;
use crate::cli::Cli;
use crate::config_writes::ConfigAccess;
use gents_service::home_state::{default_home, read_finished_init_config, resolve_home_dir};

use gents_protocol::node_readiness::{
    AgentReadinessState, AgentReadinessUnavailableReason, NodeReadinessSnapshot,
};
use gents_protocol::row::decode_node_readiness_snapshot;
use gents_service::state::StoredInitConfig;
use progress::TerminalProgress;

mod progress;
mod setup;

/// A runtime publishes the agents it can run a little after its GraphQL answers.
const PUBLISH_WAIT: Duration = Duration::from_secs(5);

pub(crate) struct StartArgs {
    pub(crate) home: Option<PathBuf>,
    pub(crate) store_key_custody: Option<StoreKeyCustodyArg>,
    pub(crate) registry: Option<String>,
    pub(crate) agent: Option<String>,
    pub(crate) print: Option<String>,
    pub(crate) max_turns: Option<u32>,
    pub(crate) write_within: Option<u32>,
    pub(crate) cwd: Option<String>,
    pub(crate) steer: bool,
    pub(crate) detach: bool,
    pub(crate) prompt: Option<String>,
    pub(crate) continue_session: Option<Option<String>>,
    pub(crate) yolo: bool,
}

/// Dispatched before telemetry, so nothing writes over the interface.
pub(crate) async fn run(mut args: StartArgs, runtime: Handle) -> Result<()> {
    // Setup prompts go to stderr, so a redirected stderr would hide them.
    let terminal = std::io::stdin().is_terminal()
        && std::io::stdout().is_terminal()
        && std::io::stderr().is_terminal();
    if !terminal && args.print.is_none() {
        eprint!("{}", Cli::command().render_help());
        std::process::exit(2);
    }
    ensure!(
        args.print.is_some() || !refuses_continue_with_a_prompt(&args),
        "{}",
        shell_cannot_continue_with_a_prompt()
    );
    let (home, config, graphql, home_flag) = ready_node(
        args.home.take(),
        args.store_key_custody,
        args.registry.as_deref(),
        terminal,
        RepairOperation::Run,
    )
    .await?;
    let session = match args.continue_session.take() {
        Some(None) => Some(latest_session(&graphql, &config.node_did).await?),
        session => session.flatten(),
    };
    let Some(message) = args.print.take() else {
        report_ignored_client_setting(&home);
        let agent = chosen_agent(&config, &graphql, &args, session.as_deref()).await?;
        wait_for_its_agent(&graphql, &config.node_did, agent.as_deref(), PUBLISH_WAIT).await;
        let shown =
            crate::commands::shell::open(&home, agent, args.prompt, session, args.yolo, runtime)
                .await?;
        if let Some(hint) = continue_hint(shown.as_deref(), home_flag.as_deref()) {
            eprintln!("{hint}");
        }
        return Ok(());
    };
    let agent = chosen_agent(&config, &graphql, &args, session.as_deref()).await?;
    crate::commands::chat::print_reply(crate::commands::chat::PrintReply {
        home: &home,
        graphql: &graphql,
        node_did: &config.node_did,
        agent_did: agent.as_deref(),
        session: session.as_deref(),
        message: &message,
        max_turns: args.max_turns,
        write_within: args.write_within,
        cwd: args.cwd,
        steer: args.steer,
        detach: args.detach,
        unrestricted_run: args.yolo,
    })
    .await
}

/// The agent a run talks to: a continued session's own agent, the node's default
/// agent (The Engineer) under `--yolo`, `--agent`, or else the node's default.
async fn chosen_agent(
    config: &gents_service::state::StoredInitConfig,
    graphql: &GraphqlEndpoint,
    args: &StartArgs,
    session: Option<&str>,
) -> Result<Option<String>> {
    if let Some(requested) = args.agent.as_deref() {
        let access = ConfigAccess::Graphql(graphql.clone());
        let setup = load_inference_setup_state(&access, &config.node_did).await?;
        return resolve_agent_handle(&setup.agents, &config.node_did, requested).map(Some);
    }
    if session.is_none() && !args.yolo {
        return Ok(None);
    }
    if let Some(session) = session {
        return Ok(Some(
            session_agent(graphql, &config.node_did, session).await?,
        ));
    }
    let access = ConfigAccess::Graphql(graphql.clone());
    Ok(Some(default_agent(&access, &config.node_did).await?))
}

pub(crate) fn resolve_agent_handle(
    agents: &[AgentView],
    node_did: &str,
    requested: &str,
) -> Result<String> {
    let requested = requested.trim();
    let enabled: Vec<&AgentView> = agents.iter().filter(|agent| agent.enabled).collect();
    if let Some(exact) = agents.iter().find(|agent| agent.agent_did == requested) {
        if exact.enabled {
            return Ok(exact.agent_did.clone());
        }
        let name = exact.display_name.trim();
        let replacements: Vec<&AgentView> = enabled
            .iter()
            .copied()
            .filter(|agent| agent.display_name.trim().eq_ignore_ascii_case(name))
            .collect();
        if !name.is_empty() && !replacements.is_empty() {
            let suggestion = if replacements.len() == 1 {
                format!("Pass `--agent {}`.", crate::shell_word(Path::new(name)))
            } else {
                "Pass `--agent` with one of those DIDs or run `gents config agent list`."
                    .to_string()
            };
            anyhow::bail!(
                "agent {requested} is no longer enabled on node {node_did}; enabled agent{} {} {} the same name {name:?}. {suggestion}",
                if replacements.len() == 1 { "" } else { "s" },
                agent_list(&replacements),
                if replacements.len() == 1 { "has" } else { "have" },
            )
        }
        anyhow::bail!(
            "agent {requested} is not one enabled Agent of node {node_did}; enabled agents: {}. Pass `--agent` with one of those names or run `gents config agent list`.",
            agent_list(&enabled)
        )
    }
    let named: Vec<&AgentView> = enabled
        .iter()
        .copied()
        .filter(|agent| agent.display_name.trim().eq_ignore_ascii_case(requested))
        .collect();
    match named.as_slice() {
        [one] => return Ok(one.agent_did.clone()),
        many if many.len() > 1 => {
            anyhow::bail!(
                "agent name {requested:?} is ambiguous on node {node_did}; matching agents: {}. Pass `--agent` with a DID or run `gents config agent list`.",
                agent_list(many)
            )
        }
        _ => {}
    }
    anyhow::bail!(
        "agent {requested} is not one enabled Agent of node {node_did}; enabled agents: {}. Pass `--agent` with one of those names or run `gents config agent list`.",
        agent_list(&enabled)
    )
}

fn agent_list(agents: &[&AgentView]) -> String {
    match agents {
        [] => "none".to_string(),
        agents => agents
            .iter()
            .map(|agent| format!("{} ({})", agent.display_name.trim(), agent.agent_did))
            .collect::<Vec<_>>()
            .join(", "),
    }
}

/// The node's default agent, as its DefaultAgentSelection document names it.
pub(crate) use gents_client_ops::access::default_agent;

/// The node's latest published readiness, once its router has taken on the active generation,
/// or at once if its router failed: a router can fail before it takes on its generation, and
/// the failure is what the shell must say.
pub(crate) async fn node_readiness(
    access: &ConfigAccess,
    node_did: &str,
) -> Result<Option<NodeReadinessSnapshot>> {
    let Some(row) = access
        .read_view(&gents_store::views::runtime::NodeReadinessList::new(node_did).limit(1))
        .await?
        .into_iter()
        .next()
    else {
        return Ok(None);
    };
    Ok(decode_node_readiness_snapshot(&row, node_did)
        .ok()
        .filter(|snapshot| {
            snapshot.router_failed || snapshot.router_generation == snapshot.active_generation
        }))
}

/// `gents config client set` once chose between the built-in shell and Codex in this file.
/// Codex is gone, so a file left behind is named and otherwise ignored.
fn report_ignored_client_setting(home: &Path) {
    let path = home.join(gents_store::local::home::CLIENT_CONFIG_FILE_NAME);
    if path.exists() {
        eprintln!("{}", ignored_client_setting_notice(&path));
    }
}

fn ignored_client_setting_notice(path: &Path) -> String {
    format!(
        "Ignoring {}: `gents` now opens only the built-in shell. Delete the file to stop this notice.",
        crate::shell_word(path)
    )
}

/// The shell keeps a session's history in Gents, so the session its center pane showed at quit
/// can be reopened with `--continue`.
fn continue_hint(session: Option<&str>, home_flag: Option<&Path>) -> Option<String> {
    let session = shlex::try_quote(session?).ok()?;
    let mut command = format!("gents --continue {session}");
    if let Some(home) = home_flag {
        command.push_str(&format!(" --home {}", crate::shell_word(home)));
    }
    Some(format!("Pick this up again with: {command}"))
}

/// The shell opens a continued session in its first tab and sends a prompt from a new one, so
/// the two together would split the turn from its session.
fn refuses_continue_with_a_prompt(args: &StartArgs) -> bool {
    args.continue_session.is_some() && args.prompt.is_some()
}

fn shell_cannot_continue_with_a_prompt() -> &'static str {
    "The shell opens the session for you to type in. Leave PROMPT out, or send it with `gents --continue SESSION_ID -p MESSAGE`."
}

/// `--continue` without an id: the session the shell and the desktop list first, the one with the
/// latest activity.
async fn latest_session(graphql: &GraphqlEndpoint, node_did: &str) -> Result<String> {
    let input = gents_protocol::operations::session::SessionListInput {
        node_did: Some(node_did.to_owned()),
        ..Default::default()
    };
    ConfigAccess::Graphql(graphql.clone())
        .read_view(&gents_session::views::SessionList { input })
        .await?
        .into_iter()
        .map(|row| row.session)
        .min_by_key(|session| {
            gents_protocol::operations::session::session_order_key(
                session
                    .observation
                    .as_ref()
                    .map(|seen| seen.last_activity_at.as_str()),
                Some(&session.created_at),
                &session.session_id,
                session.requester_did.as_deref(),
            )
        })
        .map(|session| session.session_id)
        .context("no session on this home to continue; `gents` starts one and `gents sessions list` shows them")
}

async fn session_agent(graphql: &GraphqlEndpoint, node_did: &str, session: &str) -> Result<String> {
    let owner = gents_store::config_client::ConfigAccess::Graphql(graphql.clone())
        .transact_readonly("cli.start.session_agent", |txn| {
            Box::pin(async move {
                gents_store::config_client::agent_session::load_agent_session_owner_in_txn(
                    txn, node_did, session,
                )
                .await
            })
        })
        .await?
        .with_context(|| {
            format!("no session {session} on this home; `gents sessions list` shows them")
        })?;
    let agent = owner.session.agent_did;
    ensure!(
        !agent.trim().is_empty(),
        "session {session} records no agent to continue it with"
    );
    Ok(agent)
}

/// Dispatched before telemetry, so nothing writes over the shell.
pub(crate) async fn shell(args: ShellArgs, runtime: Handle) -> Result<()> {
    let (home, config, graphql, _) = ready_node(
        args.home,
        args.store_key_custody,
        args.registry.as_deref(),
        true,
        RepairOperation::Run,
    )
    .await?;
    wait_for_its_agent(&graphql, &config.node_did, None, PUBLISH_WAIT).await;
    let shown = crate::commands::shell::open(&home, None, None, None, false, runtime).await?;
    if let Some(hint) = continue_hint(shown.as_deref(), None) {
        eprintln!("{hint}");
    }
    Ok(())
}

/// `gents runtime service repoint`: moves the per-user service to `home` and
/// starts its node there; a start that does not finish moves it back.
pub(crate) async fn repoint(home: Option<PathBuf>) -> Result<()> {
    let terminal = std::io::stdin().is_terminal() && std::io::stderr().is_terminal();
    let (home, _, graphql, _) =
        ready_node(home, None, None, terminal, RepairOperation::Repoint).await?;
    eprintln!(
        "The background service now serves {} at {}",
        crate::shell_word(&home),
        graphql.url()
    );
    Ok(())
}

/// Repairs what stands between this home and a running node, sets the home up
/// when it needs it, and starts its node; also returns the `--home` that
/// reopens that node. Setup asks its questions on the terminal, so a home that
/// needs it and has none is refused. Only `RepairOperation::Repoint` moves a
/// service that serves another home that still exists.
async fn ready_node(
    home: Option<PathBuf>,
    custody: Option<StoreKeyCustodyArg>,
    registry: Option<&str>,
    terminal: bool,
    operation: RepairOperation,
) -> Result<(PathBuf, StoredInitConfig, GraphqlEndpoint, Option<PathBuf>)> {
    let mut progress = TerminalProgress::new();
    let ready = ready_node_with(home, custody, registry, terminal, operation, &mut progress).await;
    if ready.is_err() {
        progress.finish();
    }
    ready
}

async fn ready_node_with(
    home: Option<PathBuf>,
    custody: Option<StoreKeyCustodyArg>,
    registry: Option<&str>,
    terminal: bool,
    operation: RepairOperation,
    progress: &mut TerminalProgress,
) -> Result<(PathBuf, StoredInitConfig, GraphqlEndpoint, Option<PathBuf>)> {
    let mut home_flag = home.map(crate::absolutize).transpose()?;
    let flag = home_flag.clone();
    let mut choice = nuclei::task::spawn_blocking(move || home_choice(flag.as_deref())).await?;
    let mut setup_home = home_flag.clone();
    let mut answer = RepairAnswer::None;
    loop {
        let mut set_up = false;
        let (moved_from, older_data) = loop {
            let report = gents_service::repair::execute(
                RepairInput::Prepare {
                    choice: choice.clone(),
                    service_move: ServiceMove::AfterSetup,
                    operation,
                    interactive: terminal,
                    answer,
                },
                &ServiceProgram::new(gents_service::repair::current_program),
                progress,
                None,
            )
            .await?;
            match report.outcome {
                RepairOutcome::Ready | RepairOutcome::Answering(_) => {
                    if report.unfinished_setup {
                        progress.finish();
                        eprintln!("{}", unfinished_setup_notice(&choice.home));
                    }
                    break (report.serving_home, report.older_data);
                }
                RepairOutcome::NeedsSetup if answer == RepairAnswer::ContinueSetup => {
                    progress.finish();
                    setup::continue_setup(&choice.home, registry).await?;
                    answer = RepairAnswer::None;
                }
                RepairOutcome::NeedsSetup => {
                    ensure!(!set_up, "setup left this home uninitialized");
                    ensure!(terminal, "{}", not_set_up(&choice.home));
                    progress.finish();
                    choice = HomeChoice {
                        home: setup::setup(setup_home.take(), custody, registry).await?,
                        explicit: false,
                    };
                    answer = RepairAnswer::None;
                    set_up = true;
                }
                RepairOutcome::Decide(decision) => {
                    (choice, home_flag, answer) = ask(decision, terminal, progress).await?;
                    setup_home = Some(choice.home.clone());
                }
                RepairOutcome::Blocked(blocker) => blocked(progress, &blocker),
            }
        };
        let serving_home = moved_from.clone().filter(|_| choice.explicit);
        let mut set_up = false;
        loop {
            match gents_service::repair::execute(
                RepairInput::Start {
                    home: choice.home.clone(),
                    serving_home: serving_home.clone(),
                    older_data: older_data.clone(),
                },
                &ServiceProgram::new(gents_service::repair::current_program),
                progress,
                None,
            )
            .await?
            .outcome
            {
                RepairOutcome::Ready => {
                    anyhow::bail!("repair start did not return a runtime endpoint")
                }
                RepairOutcome::Answering(graphql) => {
                    progress.finish();
                    let config = read_finished_init_config(&choice.home)?
                        .context("setup left this home uninitialized")?;
                    let graphql = gents_service::home_state::resolve_graphql_endpoint(
                        Some(&graphql),
                        Some(&choice.home),
                    )
                    .await?;
                    return Ok((choice.home, config, graphql, home_flag));
                }
                RepairOutcome::NeedsSetup => {
                    ensure!(!set_up, "setup left this home uninitialized");
                    ensure!(terminal, "{}", not_set_up(&choice.home));
                    progress.finish();
                    setup::setup(Some(choice.home.clone()), custody, registry).await?;
                    set_up = true;
                }
                RepairOutcome::Decide(decision) => {
                    (choice, home_flag, answer) =
                        restore_then_ask(decision, terminal, progress, move_service_back).await?;
                    setup_home = Some(choice.home.clone());
                    break;
                }
                RepairOutcome::Blocked(blocker) => {
                    give_back(moved_from.as_deref(), progress, move_service_back).await;
                    blocked(progress, &blocker)
                }
            }
        }
    }
}

/// Asks what to do with a home that cannot be used as it is; with no
/// terminal to ask in, nothing is touched and the message names the call.
async fn ask(
    decision: HomeDecision,
    terminal: bool,
    progress: &mut TerminalProgress,
) -> Result<(HomeChoice, Option<PathBuf>, RepairAnswer)> {
    ensure!(
        terminal,
        "{}",
        cannot_load_without_terminal(&decision.home, decision.why)
    );
    progress.finish();
    let options = home_options(&decision);
    let labels: Vec<String> = options
        .iter()
        .map(|option| home_option(&decision, *option))
        .collect();
    let picked = crate::interactive_backend::choose(&home_question(&decision), &labels).await?;
    answered(decision, options[picked])
}

type MoveBack = for<'a> fn(
    HomeChoice,
    &'a mut TerminalProgress,
) -> Pin<Box<dyn Future<Output = Result<RepairReceipt>> + Send + 'a>>;

/// `prepare` already moved the node away from the folder it was serving when
/// `start` asks, so that folder gets its node back first: a question left
/// unanswered (Ctrl-C, no terminal) leaves it working.
async fn restore_then_ask(
    decision: HomeDecision,
    terminal: bool,
    progress: &mut TerminalProgress,
    move_back: MoveBack,
) -> Result<(HomeChoice, Option<PathBuf>, RepairAnswer)> {
    give_back(decision.serving_home.as_deref(), progress, move_back).await;
    ask(decision, terminal, progress).await
}

/// Moves the node back to `serving`, the folder it answered for before
/// `prepare` moved it, so a start that does not finish leaves that node
/// working; one line names it when it does not come back.
async fn give_back(serving: Option<&Path>, progress: &mut TerminalProgress, move_back: MoveBack) {
    let Some(serving) = serving else {
        return;
    };
    let choice = HomeChoice {
        home: serving.to_path_buf(),
        explicit: false,
    };
    let moved = move_back(choice, progress).await;
    if let Some(line) = not_restarted(serving, &moved) {
        progress.finish();
        eprintln!("{line}");
    }
}

/// Points the service back at `choice`'s folder and starts its node again,
/// since it was answering there; nothing else is started, the answer decides that.
fn move_service_back(
    choice: HomeChoice,
    progress: &mut TerminalProgress,
) -> Pin<Box<dyn Future<Output = Result<RepairReceipt>> + Send + '_>> {
    Box::pin(async move {
        gents_service::repair::execute(
            RepairInput::Restore { choice },
            &ServiceProgram::new(gents_service::repair::current_program),
            progress,
            None,
        )
        .await
        .map_err(anyhow::Error::from)
    })
}

fn not_restarted(serving: &Path, moved: &Result<RepairReceipt>) -> Option<String> {
    let reason = match moved {
        Ok(report) => match &report.outcome {
            RepairOutcome::Ready | RepairOutcome::Answering(_) => return None,
            RepairOutcome::Blocked(blocker) => blocker.to_string(),
            RepairOutcome::NeedsSetup | RepairOutcome::Decide(_) => "it needs setup".to_string(),
        },
        Err(error) => format!("{error:#}"),
    };
    Some(format!(
        "Your node for {} could not be restarted: {reason}",
        serving.display()
    ))
}

/// What the question about a home offers, in the order it lists them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HomeOption {
    Continue,
    SetAside,
    UseDefault,
    Leave,
}

fn home_options(decision: &HomeDecision) -> Vec<HomeOption> {
    let mut options = Vec::new();
    if decision.why == HomeState::UnfinishedSetup {
        options.push(HomeOption::Continue);
    }
    options.push(HomeOption::SetAside);
    if decision.home != decision.default_home {
        options.push(HomeOption::UseDefault);
    }
    options.push(HomeOption::Leave);
    options
}

/// The folder an answer opens, the `--home` that reopens it (none for the
/// default folder), and what the user asked to do with it.
fn answered(
    decision: HomeDecision,
    picked: HomeOption,
) -> Result<(HomeChoice, Option<PathBuf>, RepairAnswer)> {
    let flag = (decision.home != decision.default_home).then(|| decision.home.clone());
    let keep = |answer| {
        Ok((
            HomeChoice {
                home: decision.home.clone(),
                explicit: false,
            },
            flag.clone(),
            answer,
        ))
    };
    match picked {
        HomeOption::Continue => keep(RepairAnswer::ContinueSetup),
        HomeOption::SetAside => keep(RepairAnswer::SetAside),
        HomeOption::UseDefault => Ok((
            HomeChoice {
                home: decision.default_home,
                explicit: false,
            },
            None,
            RepairAnswer::None,
        )),
        HomeOption::Leave => {
            anyhow::bail!(
                "{} was left as it is. Nothing was changed.",
                crate::shell_word(&decision.home)
            )
        }
    }
}

/// `--home` naming the folder `gents` opens without it is not a choice of
/// another folder.
fn home_choice(home_given: Option<&Path>) -> Result<HomeChoice> {
    let home = crate::absolutize(resolve_home_dir(home_given))?;
    let canonical =
        |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let explicit = home_given.is_some()
        && !default_home().is_ok_and(|default| canonical(&default) == canonical(&home));
    Ok(HomeChoice { home, explicit })
}

fn not_set_up(home: &Path) -> String {
    format!(
        "{} is not set up yet; run `gents` in a terminal to set it up, then run this again",
        crate::shell_word(home)
    )
}

fn cannot_load_without_terminal(home: &Path, why: HomeState) -> String {
    let home_word = crate::shell_word(home);
    match why {
        HomeState::UnfinishedSetup => format!(
            "{} can't be used yet: {why}. Nothing was changed. Run `gents --home {home_word}` in a terminal to continue its setup or start over.",
            home.display()
        ),
        _ => format!(
            "{} can't be loaded: {why}. Nothing was changed. To set it aside (it is renamed, not deleted) and set up a fresh home there, run `gents --home {home_word}` in a terminal and choose to set it aside.",
            home.display()
        ),
    }
}

fn home_question(decision: &HomeDecision) -> String {
    let home = decision.home.display();
    match decision.why {
        HomeState::UnfinishedSetup => format!(
            "The setup of {home} stopped before it installed every core pack ({} missing).",
            unfinished_packs(&decision.home)
        ),
        why => format!("{home} can't be loaded: {why}."),
    }
}

fn home_option(decision: &HomeDecision, option: HomeOption) -> String {
    let home = decision.home.display();
    match option {
        HomeOption::Continue => {
            "Continue setup: install the core packs it did not reach".to_owned()
        }
        HomeOption::SetAside => format!(
            "Start over: rename {home} to {home}.{}-<date> (kept, not deleted), then set up a fresh home there",
            if decision.why == HomeState::UnfinishedSetup { "unfinished" } else { "broken" }
        ),
        HomeOption::UseDefault => format!(
            "Use your default data folder ({}) instead",
            decision.default_home.display()
        ),
        HomeOption::Leave => "Leave it as it is and stop (nothing is changed)".to_owned(),
    }
}

fn unfinished_packs(home: &Path) -> String {
    match crate::commands::init::default_packs::not_installed(
        home,
        gents_pack::pack::core_packs::StarterBundle::embedded(),
    ) {
        Ok(missing) if !missing.is_empty() => missing
            .iter()
            .map(|pack| pack.coordinate)
            .collect::<Vec<_>>()
            .join(", "),
        _ => "its core packs".to_owned(),
    }
}

/// Said when a command uses a home whose setup did not finish, with the
/// calls that finish it.
fn unfinished_setup_notice(home: &Path) -> String {
    format!(
        "Note: the setup of {} stopped before it installed every core pack ({} missing). Continue it with `gents --home {home}` in a terminal, or see and install them with `gents config pack starter --home {home}`.",
        home.display(),
        unfinished_packs(home),
        home = crate::shell_word(home)
    )
}

fn blocked(progress: &mut TerminalProgress, blocker: &Blocker) -> ! {
    progress.finish();
    eprintln!("{}", blocked_line(blocker));
    std::process::exit(exit_code(blocker));
}

/// A refused store exits with its kind's status, as `main` does.
fn exit_code(blocker: &Blocker) -> i32 {
    match blocker {
        Blocker::StoreRefused { kind, .. } => {
            gents_service::native_service::incompatible_store_exit_code(*kind)
        }
        _ => 1,
    }
}

/// A newer node, the service serving another home and a store this version
/// will not open are named on their own: none is a node that failed to start.
fn blocked_line(blocker: &Blocker) -> String {
    let said = blocker.to_string();
    let said = said.trim_end_matches('.');
    let line = match blocker {
        Blocker::NewerNode { .. }
        | Blocker::ServiceServesAnotherHome { .. }
        | Blocker::StoreRefused { .. } => format!("{said}."),
        _ => format!("Your local node couldn't start: {said}."),
    };
    match blocker.next_call() {
        Some(next) => format!("{line} Next: {}", crate::next_call::command(next, None)),
        None => line,
    }
}

/// Only the NodeReadiness document a runtime publishes tells another process which agents it
/// can run, and it lands a little after GraphQL answers, so this bounded wait reads it again.
/// The shell opens either way: with no agent that can run it opens on Setup, which connects a
/// model, and it reports a read that fails.
async fn wait_for_its_agent(
    graphql: &GraphqlEndpoint,
    node_did: &str,
    agent: Option<&str>,
    wait: Duration,
) {
    let access = ConfigAccess::Graphql(graphql.clone());
    let deadline = Instant::now() + wait;
    loop {
        let Ok(snapshot) = node_readiness(&access, node_did).await else {
            return;
        };
        if can_run(snapshot.as_ref(), agent) || Instant::now() >= deadline {
            return;
        }
        nuclei::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Whether the agent a tab opens on is ready: the one `--agent` names, else the default.
/// No agent is, on a node whose request router failed (readiness format 4).
fn can_run(snapshot: Option<&NodeReadinessSnapshot>, agent: Option<&str>) -> bool {
    snapshot.is_some_and(|snapshot| {
        let agent = agent.unwrap_or(&snapshot.default_agent_did);
        !snapshot.router_failed
            && snapshot
                .agents
                .iter()
                .any(|entry| entry.state == AgentReadinessState::Ready && entry.agent_did == agent)
    })
}

/// What the CLI and the shell say while the node's request router has failed. The same
/// words as the desktop's `router_failed` reason.
pub(crate) const ROUTER_FAILED_LINE: &str =
    "The node runtime's request router failed. Restart this node to accept work again.";

/// The reasons an agent cannot run that connecting a model clears, which the shell's Setup
/// and Accounts menu do.
pub(crate) fn wants_a_model(reason: AgentReadinessUnavailableReason) -> bool {
    use AgentReadinessUnavailableReason as Reason;
    matches!(
        reason,
        Reason::BackendNotConfigured
            | Reason::BackendDisabled
            | Reason::BackendTemporarilyUnavailable
            | Reason::CredentialsRequired
            | Reason::SubscriptionNotEntitled
            | Reason::InferenceProfileInvalid
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_protocol::node_readiness::{AgentReadinessEntry, NodeReadinessProcessState};

    fn readiness(default: &str, ready: &[&str]) -> NodeReadinessSnapshot {
        NodeReadinessSnapshot {
            format_version: 1,
            process_state: NodeReadinessProcessState::Ready,
            active_generation: 1,
            router_generation: 1,
            default_agent_did: default.to_string(),
            agents: ready
                .iter()
                .map(|agent| AgentReadinessEntry {
                    agent_did: agent.to_string(),
                    state: AgentReadinessState::Ready,
                    reason: None,
                    effective_inference: None,
                })
                .collect(),
            router_failed: false,
        }
    }

    #[test]
    fn printed_commands_quote_a_home_with_spaces() {
        let home = Path::new("/srv/my home");
        let message = ignored_client_setting_notice(&home.join("client.json"));
        assert!(message.contains("'/srv/my home/client.json'"), "{message}");
    }

    #[test]
    fn the_wait_ends_once_the_agent_a_tab_opens_on_is_ready() {
        for agent in [None, Some("a")] {
            assert!(!can_run(None, agent));
            assert!(!can_run(Some(&readiness("a", &[])), agent));
            assert!(!can_run(Some(&readiness("a", &["other"])), agent));
            assert!(can_run(Some(&readiness("a", &["a"])), agent));
        }
        assert!(can_run(Some(&readiness("a", &["other"])), Some("other")));
    }

    /// D2 = A: a node whose router failed runs no agent, though its row still lists the
    /// agent Ready with the process Ready and generations aligned.
    #[test]
    fn no_agent_can_run_on_a_node_whose_router_failed() {
        let mut failed = readiness("a", &["a", "other"]);
        assert!(can_run(Some(&failed), None));
        failed.router_failed = true;
        for agent in [None, Some("a"), Some("other")] {
            assert!(!can_run(Some(&failed), agent), "{agent:?}");
        }
    }

    #[test]
    fn the_reasons_a_model_clears_are_the_inference_ones() {
        use AgentReadinessUnavailableReason as Reason;
        let wanted: Vec<_> = Reason::ALL
            .into_iter()
            .filter(|r| wants_a_model(*r))
            .collect();
        assert_eq!(
            wanted,
            [
                Reason::BackendNotConfigured,
                Reason::BackendDisabled,
                Reason::BackendTemporarilyUnavailable,
                Reason::CredentialsRequired,
                Reason::SubscriptionNotEntitled,
                Reason::InferenceProfileInvalid,
            ]
        );
    }

    #[test]
    fn a_left_client_setting_is_named_and_says_how_to_stop_the_notice() {
        let notice = ignored_client_setting_notice(Path::new("/srv/my home/client.json"));
        assert!(notice.contains("'/srv/my home/client.json'"), "{notice}");
        assert!(notice.contains("built-in shell"), "{notice}");
        assert!(notice.contains("Delete the file"), "{notice}");
    }

    #[test]
    fn no_service_manager_names_the_server_help() {
        let message = blocked_line(&Blocker::NoServiceManager {
            home: PathBuf::from("/srv/home"),
        });
        assert!(message.contains("gents runtime server --help"), "{message}");
    }

    #[test]
    fn a_node_that_does_not_come_back_is_named_in_one_line() {
        let serving = Path::new("/Users/me/other");
        let report = |outcome| {
            Ok(RepairReceipt {
                client: None,
                repaired: Vec::new(),
                outcome,
                serving_home: None,
                older_data: None,
                unfinished_setup: false,
            })
        };
        assert_eq!(not_restarted(serving, &report(RepairOutcome::Ready)), None);
        assert_eq!(
            not_restarted(serving, &report(RepairOutcome::NeedsSetup)).as_deref(),
            Some("Your node for /Users/me/other could not be restarted: it needs setup")
        );
        assert_eq!(
            not_restarted(
                serving,
                &report(RepairOutcome::Blocked(Blocker::OldNodeStillRunning { pid: 7 }))
            )
            .as_deref(),
            Some("Your node for /Users/me/other could not be restarted: the old background node (pid 7) did not stop. Quit it, then try again.")
        );
        assert_eq!(
            not_restarted(serving, &Err(anyhow::anyhow!("launchctl failed"))).as_deref(),
            Some("Your node for /Users/me/other could not be restarted: launchctl failed")
        );
    }

    #[test]
    fn a_refused_store_exits_with_its_kinds_status() {
        use gents_protocol::operations::install_repair::IncompatibleStoreKind::*;
        let refused = |kind| Blocker::StoreRefused {
            kind,
            message: String::new(),
        };
        assert_eq!(exit_code(&refused(UnknownLineage)), 65);
        assert_eq!(exit_code(&refused(InsecureKey)), 66);
        assert_eq!(exit_code(&refused(ForeignVersion)), 67);
        assert_eq!(
            exit_code(&Blocker::KeepsExiting {
                code: Some(65),
                last_error: None
            }),
            1
        );
    }

    #[test]
    fn each_answer_opens_the_folder_it_names() {
        let decision = HomeDecision {
            home: PathBuf::from("/srv/work"),
            why: HomeState::MissingStoreKey,
            default_home: PathBuf::from("/Users/me/.gents"),
            serving_home: Some(PathBuf::from("/Users/me/other")),
        };
        assert_eq!(
            home_options(&decision),
            [
                HomeOption::SetAside,
                HomeOption::UseDefault,
                HomeOption::Leave
            ]
        );
        assert_eq!(
            answered(decision.clone(), HomeOption::UseDefault).unwrap(),
            (
                HomeChoice {
                    home: PathBuf::from("/Users/me/.gents"),
                    explicit: false
                },
                None,
                RepairAnswer::None
            )
        );
        assert_eq!(
            answered(decision.clone(), HomeOption::SetAside).unwrap(),
            (
                HomeChoice {
                    home: PathBuf::from("/srv/work"),
                    explicit: false
                },
                Some(PathBuf::from("/srv/work")),
                RepairAnswer::SetAside
            )
        );
        assert!(answered(decision, HomeOption::Leave).is_err());
        let unfinished = HomeDecision {
            home: PathBuf::from("/Users/me/.gents"),
            why: HomeState::UnfinishedSetup,
            default_home: PathBuf::from("/Users/me/.gents"),
            serving_home: None,
        };
        assert_eq!(
            home_options(&unfinished),
            [
                HomeOption::Continue,
                HomeOption::SetAside,
                HomeOption::Leave
            ]
        );
    }

    #[test]
    fn the_home_question_reads_as_before() {
        let decision = HomeDecision {
            home: PathBuf::from("/srv/work"),
            why: HomeState::UnfinishedSetup,
            default_home: PathBuf::from("/Users/me/.gents"),
            serving_home: None,
        };
        let mut asked = home_question(&decision);
        for (number, option) in (1..).zip(home_options(&decision)) {
            asked.push_str(&format!("\n  {number}) {}", home_option(&decision, option)));
        }
        assert_eq!(
            asked,
            format!(
                "The setup of /srv/work stopped before it installed every core pack ({} missing).\n  1) Continue setup: install the core packs it did not reach\n  2) Start over: rename /srv/work to /srv/work.unfinished-<date> (kept, not deleted), then set up a fresh home there\n  3) Use your default data folder (/Users/me/.gents) instead\n  4) Leave it as it is and stop (nothing is changed)",
                unfinished_packs(&decision.home)
            )
        );
    }

    #[test]
    fn the_continue_hint_names_the_session_the_shell_showed() {
        assert_eq!(
            continue_hint(Some("s1"), None).as_deref(),
            Some("Pick this up again with: gents --continue s1")
        );
        assert_eq!(
            continue_hint(Some("s1"), Some(Path::new("/srv/my home"))).as_deref(),
            Some("Pick this up again with: gents --continue s1 --home '/srv/my home'")
        );
        assert_eq!(continue_hint(None, None), None);
    }

    #[test]
    fn a_newer_running_node_is_not_a_node_that_could_not_start() {
        let newer = Blocker::NewerNode {
            running: "1.1.0".into(),
            ours: "1.0.0-rc1".into(),
        };
        assert_eq!(
            blocked_line(&newer),
            "Your local node runs Gents 1.1.0, newer than this Gents (1.0.0-rc1). Open Gents 1.1.0 or newer, then try again."
        );
        let line = blocked_line(&Blocker::OldNodeStillRunning { pid: 7 });
        assert!(
            line.starts_with("Your local node couldn't start: the old background node (pid 7) did not stop. Quit it, then try again. Next: "),
            "{line}"
        );
        assert!(!line.contains(".."), "{line}");
    }

    #[test]
    fn continue_with_a_prompt_is_refused() {
        let args = |continuing: bool, prompt: bool| StartArgs {
            home: None,
            store_key_custody: None,
            registry: None,
            agent: None,
            print: None,
            max_turns: None,
            write_within: None,
            cwd: None,
            steer: false,
            detach: false,
            prompt: prompt.then(|| "hello".to_string()),
            continue_session: continuing.then(|| Some("s1".to_string())),
            yolo: false,
        };
        assert!(refuses_continue_with_a_prompt(&args(true, true)));
        assert!(!refuses_continue_with_a_prompt(&args(true, false)));
        assert!(!refuses_continue_with_a_prompt(&args(false, true)));
        let message = shell_cannot_continue_with_a_prompt();
        assert!(
            message.contains("gents --continue SESSION_ID -p MESSAGE"),
            "{message}"
        );
    }

    fn agent_view(did: &str, name: &str, enabled: bool) -> AgentView {
        AgentView {
            creation_nonce: "nonce".to_string(),
            agent_did: did.to_string(),
            node_did: "did:key:node".to_string(),
            display_name: name.to_string(),
            description: None,
            context_id: None,
            inference_profile_id: None,
            enabled,
            is_default: false,
            tags: Vec::new(),
            request_workers: None,
            wait_cap: None,
            created_at: None,
        }
    }

    #[test]
    fn an_agent_name_resolves_to_its_enabled_did() {
        let agents = [
            agent_view("did:key:coder-new", "Coder", true),
            agent_view("did:key:reviewer", "Reviewer", true),
            agent_view("did:key:coder-old", "Coder", false),
        ];
        assert_eq!(
            resolve_agent_handle(&agents, "did:key:node", "Coder").unwrap(),
            "did:key:coder-new"
        );
        assert_eq!(
            resolve_agent_handle(&agents, "did:key:node", "coder").unwrap(),
            "did:key:coder-new"
        );
        assert_eq!(
            resolve_agent_handle(&agents, "did:key:node", "did:key:reviewer").unwrap(),
            "did:key:reviewer"
        );
    }

    #[test]
    fn a_replaced_or_missing_agent_names_the_current_choices() {
        let agents = [
            agent_view("did:key:coder-new", "Coder", true),
            agent_view("did:key:reviewer", "Reviewer", true),
            agent_view("did:key:coder-old", "Coder", false),
        ];
        let replaced = resolve_agent_handle(&agents, "did:key:node", "did:key:coder-old")
            .unwrap_err()
            .to_string();
        for expected in ["did:key:coder-new", "Coder", "--agent Coder"] {
            assert!(replaced.contains(expected), "{replaced}");
        }
        let missing = resolve_agent_handle(&agents, "did:key:node", "did:key:missing")
            .unwrap_err()
            .to_string();
        for expected in [
            "did:key:coder-new",
            "Coder (did:key:coder-new)",
            "Reviewer (did:key:reviewer)",
            "gents config agent list",
        ] {
            assert!(missing.contains(expected), "{missing}");
        }
    }

    #[test]
    fn a_disabled_did_never_matches_another_agents_display_name_and_ambiguous_replacements_suggest_dids(
    ) {
        let agents = [
            agent_view("did:key:disabled-old", "Code Reviewer", false),
            agent_view("did:key:other", "did:key:disabled-old", true),
            agent_view("did:key:replacement-1", "Code Reviewer", true),
        ];
        let err = resolve_agent_handle(&agents, "did:key:node", "did:key:disabled-old")
            .unwrap_err()
            .to_string();
        assert!(err.contains("no longer enabled"), "{err}");
        assert!(err.contains("'Code Reviewer'"), "{err}");

        let ambiguous = [
            agent_view("did:key:disabled-old", "Coder", false),
            agent_view("did:key:coder-1", "Coder", true),
            agent_view("did:key:coder-2", "Coder", true),
        ];
        let err = resolve_agent_handle(&ambiguous, "did:key:node", "did:key:disabled-old")
            .unwrap_err()
            .to_string();
        assert!(err.contains("one of those DIDs"), "{err}");
        assert!(!err.contains("--agent Coder"), "{err}");
    }
}
