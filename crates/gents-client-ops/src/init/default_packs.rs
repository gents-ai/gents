use std::path::Path;

use anyhow::{Context, Result};
use gents::core_packs::{not_carried, release_archive, Archives, Consent, CorePackTarget};
use gents_pack::pack::core_packs::{self, EnableRoute, StarterBundle, StarterPack, Wiring};
use gents_store::local::home::SETUP_UNFINISHED_FILE_NAME;
use serde_json::{json, Value};

use crate::args::{PackStarterArgs, ScopeArgs};
use crate::pack as command;

fn enable_command(home: &Path, coordinate: &str) -> String {
    format!(
        "gents config pack starter --enable {coordinate} --home {}",
        home.display()
    )
}

/// How to stop the node serving `home` for each way it runs, then `then`,
/// then start it again.
fn stop_the_node(home: &Path, then: &str) -> String {
    let home = home.display();
    format!(
        "Stop the node first: a background service with `gents runtime service stop --home {home}`, or a `gents runtime server --home {home}` you started by stopping that process (Ctrl-C). Then run `{then}`, and start the node again with `gents runtime service start --home {home}` or `gents runtime server --home {home}`"
    )
}

/// The core pack `name` names, written `ns/name` or `name`.
pub fn core_pack(bundle: StarterBundle, home: &Path, name: &str) -> Result<StarterPack> {
    bundle.by_coordinate(name).with_context(|| {
        format!(
            "{name} is not one of the Engineer's core packs ({}). Install any other pack with: gents config pack install {name} --home {}",
            bundle.coordinates().join(", "),
            home.display()
        )
    })
}

/// Who asked for the home, which decides the remedy a refusal can offer: only
/// the CLI can pass `--no-default-packs`.
#[derive(Debug, Clone, Copy)]
pub enum InitEntryPoint {
    Cli,
    Start,
    Desktop,
}

#[derive(Debug, thiserror::Error)]
#[error(
    "this build cannot initialize the Engineer: missing core pack archives: {missing}; {remedy}"
)]
pub struct MissingCorePackArchives {
    pub missing: String,
    remedy: &'static str,
}

/// Lean `Pack.CorePacks.refuseInit`, applied to the archives this build
/// carries of `bundle`'s packs.
pub fn admit_init(
    bundle: StarterBundle,
    archives: Archives<'_>,
    entry: InitEntryPoint,
    fresh: bool,
    engineer: bool,
    defaults: bool,
) -> Result<(), MissingCorePackArchives> {
    let missing: Vec<_> = bundle
        .coordinates()
        .into_iter()
        .filter(|coordinate| release_archive(archives, coordinate).is_none())
        .collect();
    if !core_packs::refuse_init(fresh, engineer, defaults, missing.is_empty()) {
        return Ok(());
    }
    Err(MissingCorePackArchives {
        missing: missing.join(", "),
        remedy: match entry {
            InitEntryPoint::Cli => "run `make core-packs && make build-cli` and retry, or pass `--no-default-packs` to opt out, leaving the Engineer without skills",
            InitEntryPoint::Start => "run `make core-packs && make build-cli` and retry",
            InitEntryPoint::Desktop => "this desktop dev build is incomplete; run `make desktop-native-dev`",
        },
    })
}

pub fn scope(home: &Path) -> ScopeArgs {
    ScopeArgs {
        home: Some(home.to_owned()),
        graphql: None,
        node_did: None,
    }
}

/// Returns once the store this access held is released, its node handles
/// let go first (`tla/StoreHandoff.tla` `AckedHandoff`).
pub async fn release(access: gents_store::config_client::ConfigAccess) {
    let store_release = access.begin_store_release();
    if let Some(node) = access.local_node() {
        if let Err(error) = node.shutdown().await {
            tracing::warn!(error = %gents_protocol::error_chain::ErrorChain(&error), "failed to shut down embedded node");
        }
    }
    drop(access);
    if let Some(store_release) = store_release {
        store_release.released().await;
    }
}

/// Installs `bundle`'s packs from `archives` into the fresh home `home` for
/// its Engineer `engineer`, each left as Lean `initWiring` says. Installing
/// Gents is the consent to what they request, so nothing is asked. A pack
/// that cannot be installed is reported with the command that installs it
/// later; it never fails the init.
pub async fn install(
    home: &Path,
    engineer: &str,
    bundle: StarterBundle,
    archives: Archives<'_>,
    registry: Option<&str>,
) -> Value {
    install_each(home, engineer, archives, bundle.packs(), registry).await
}

/// Records that `home`'s setup still has its core packs to install. Written
/// before init finishes the home's settings and removed by
/// [`record_installed`], so a setup stopped in between is found by
/// `gents_store::local::home::unfinished_setup`.
pub fn record_installing(home: &Path, bundle: StarterBundle) -> Result<()> {
    let record = home.join(SETUP_UNFINISHED_FILE_NAME);
    std::fs::write(&record, serde_json::to_vec(&bundle.coordinates())?)
        .with_context(|| format!("recording setup progress in {}", record.display()))
}

pub fn record_installed(home: &Path) -> Result<()> {
    let record = home.join(SETUP_UNFINISHED_FILE_NAME);
    match std::fs::remove_file(&record) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            Err(error).with_context(|| format!("removing {}", record.display()))
        }
        _ => Ok(()),
    }
}

/// The packs of `bundle` that `home` has no install record of.
pub fn not_installed(home: &Path, bundle: StarterBundle) -> Result<Vec<StarterPack>> {
    let mut missing = Vec::new();
    for pack in bundle.packs() {
        if gents_pack::pack::read_home_install_record(home, pack.coordinate)?.is_none() {
            missing.push(*pack);
        }
    }
    Ok(missing)
}

/// Continues a setup that stopped before it installed every core pack: each
/// one the home lacks is installed as init leaves it, under init's consent.
/// The home's own store is opened, so its node is stopped first.
pub async fn install_missing(
    home: &Path,
    bundle: StarterBundle,
    archives: Archives<'_>,
    registry: Option<&str>,
) -> Result<Value> {
    let missing = not_installed(home, bundle)?;
    if missing.is_empty() {
        return Ok(json!({"installed": [], "not_installed": []}));
    }
    let (access, owner) = command::resolve_scope_owner(&scope(home)).await?;
    let engineer = match access.local_node() {
        Some(_) => engineer_of(&access, &owner).await,
        None => Err(anyhow::anyhow!(
            "a runtime is serving this home, and a core pack is installed through the home's own store. Nothing was changed. {}",
            stop_the_node(home, &format!("gents --home {}", home.display()))
        )),
    };
    release(access).await;
    let engineer = engineer?
        .context("this home's default agent is not the Engineer, so it has no core packs")?;
    Ok(install_each(home, &engineer, archives, &missing, registry).await)
}

async fn install_each(
    home: &Path,
    engineer: &str,
    archives: Archives<'_>,
    packs: &[StarterPack],
    registry: Option<&str>,
) -> Value {
    eprintln!("\nThe Engineer starts with the core packs this release carries:");
    for pack in packs {
        eprintln!("  {}: {}", pack.coordinate, pack.purpose);
    }
    let mut installed = Vec::new();
    let mut not_installed = Vec::new();
    for pack in packs {
        let coordinate = pack.coordinate;
        let wiring = core_packs::init_wiring(pack.profile);
        match apply(
            home,
            engineer,
            coordinate,
            archives,
            wiring,
            Consent::Init,
            registry,
        )
        .await
        {
            Ok(mut report) if wiring != core_packs::enabled_wiring(pack.profile) => {
                let command = enable_command(home, coordinate);
                eprintln!(
                    "  installed {coordinate}, not turned on for the Engineer. Turn it on with: {command}"
                );
                report["enable_with"] = command.into();
                installed.push(report);
            }
            Ok(report) => {
                eprintln!("  installed {coordinate}");
                installed.push(report);
            }
            Err(error) => {
                let command = enable_command(home, coordinate);
                eprintln!(
                    "  {coordinate} was not installed: {error:#}. Install it later with: {command}"
                );
                not_installed.push(json!({
                    "pack": coordinate,
                    "reason": format!("{error:#}"),
                    "install_with": command,
                }));
            }
        }
    }
    json!({"installed": installed, "not_installed": not_installed})
}

/// One core pack as `home` has it: what the desktop's card and
/// `gents config pack starter` list.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct PackStatus {
    pub pack: &'static str,
    pub purpose: &'static str,
    /// What the Engineer lacks while the pack is not enabled.
    pub without: &'static str,
    pub state: PackState,
    pub version: Option<String>,
    /// Why an `unavailable` pack cannot be installed, or why an installed
    /// pack's plugins do not run on this runtime.
    pub reason: Option<String>,
    /// The call that installs or turns on a `missing` or `not_enabled` pack.
    pub enable_with: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PackState {
    /// Installed and on the Engineer as Lean `enabledWiring` leaves it.
    Installed,
    /// Installed and not on the Engineer as enabling leaves it: an
    /// `opt_in_dynamic` pack after init.
    NotEnabled,
    /// Not installed, and this build carries its archive.
    Missing,
    /// Not installed, and this build carries no archive of it.
    Unavailable,
    /// Installed, and a record of a plugin it ships cannot be read, so what
    /// it leaves on the Engineer is unknown; `reason` says why.
    Unknown,
}

/// The Engineer of `home`'s node: its default agent, when that agent is the
/// Engineer. `None` on a home with another default agent, which has no core
/// packs.
pub async fn engineer_of(
    access: &gents_store::config_client::ConfigAccess,
    owner: &str,
) -> Result<Option<String>> {
    let Ok(agent) = crate::access::default_agent(access, owner).await else {
        return Ok(None);
    };
    let engineer = access
        .read_view(
            &gents_documents::views::agents::AgentList::new(owner)
                .agent_did(&agent)
                .limit(1),
        )
        .await?
        .first()
        .is_some_and(|row| {
            row.agent
                .tags
                .iter()
                .any(|tag| tag == gents_tools::builtin::self_config::ENGINEER_AGENT_TAG)
        });
    Ok(engineer.then_some(agent))
}

/// What the installed `record` leaves on the Engineer's Tools and Context, as
/// a Lean `Wiring`: wired when every plugin it ships is selected and every
/// skill attached, with the consents those selections carry. Its dynamic
/// consent holds when every job plugin of `job_plugins` is selected with a
/// block that is `PluginWiring.dynamicEnabled`, the meaning the enable uses.
///
/// Its root readers are not observed and read `false`: a reader is a DefraDB
/// relationship on the WorkspaceRoot document, listed only per document to an
/// actor that manages it, and no owner reads whether one agent holds it. An
/// enable whose grant failed names the command that makes the grant, and
/// enabling the pack again makes it.
async fn observed_wiring(
    access: &gents_store::config_client::ConfigAccess,
    owner: &str,
    record: &gents_pack::pack::HomePackInstall,
    context: &gents_documents::AgentContext,
    tools: &gents_documents::Tools,
    job_plugins: &[String],
) -> Result<Wiring> {
    let (namespace, _) = gents_pack::pack::registry::split_pack_coordinate(&record.coordinate);
    let selected: Vec<_> = tools
        .integrations
        .iter()
        .flat_map(|integrations| integrations.plugins.iter().flatten())
        .collect();
    let selections: Vec<_> = record
        .plugins
        .iter()
        .map(|shipped| {
            let coordinate = format!("{namespace}/{}", shipped.name);
            selected
                .iter()
                .find(|plugin| plugin.plugin == coordinate)
                .copied()
        })
        .collect();
    let skills_attached =
        gents_pack::pack::installed_pack_documents(access, owner, &record.coordinate)
            .await?
            .into_iter()
            .filter(|(collection, _)| *collection == gents_store::collection::Collection::Skill)
            .all(|(_, skill)| context.skill_ids.contains(&skill));
    let wired = skills_attached && selections.iter().all(Option::is_some);
    let selections: Vec<_> = selections.into_iter().flatten().collect();
    let agents_active = gents::core_packs::pack_agents(access, owner, &record.coordinate)
        .await?
        .iter()
        .all(|(_, enabled)| *enabled);
    Ok(Wiring {
        wired,
        tool_calls: !selections.is_empty() && selections.iter().all(|plugin| plugin.tool_calls),
        consent_dynamic: !job_plugins.is_empty()
            && job_plugins.iter().all(|coordinate| {
                selected.iter().any(|plugin| {
                    plugin.plugin == *coordinate
                        && plugin
                            .job
                            .as_ref()
                            .is_some_and(gents_pack::pack::dynamic_enabled)
                })
            }),
        root_readers: false,
        agents_active,
    })
}

/// The part of `wiring` a read of the Engineer's documents observes.
fn on_the_engineer(wiring: Wiring) -> Wiring {
    Wiring {
        root_readers: false,
        ..wiring
    }
}

/// An installed core pack's record and what it leaves on the Engineer, or
/// why a plugin record it ships cannot be read.
type Installed = (
    gents_pack::pack::HomePackInstall,
    std::result::Result<Wiring, String>,
);

/// The job plugins the installed `record` ships, from their plugin records.
fn job_plugins(home: &Path, record: &gents_pack::pack::HomePackInstall) -> Result<Vec<String>> {
    let (namespace, _) = gents_pack::pack::registry::split_pack_coordinate(&record.coordinate);
    let mut jobs = Vec::new();
    for shipped in &record.plugins {
        let plugin = gents_pack::plugin::store::read_record(home, namespace, &shipped.name)?;
        if plugin.declaration.job.0 {
            jobs.push(format!("{namespace}/{}", shipped.name));
        }
    }
    Ok(jobs)
}

/// Each core pack as `home`'s Engineer has it: its install record and what
/// it leaves on the Engineer, or `None` when it is not installed. Read
/// through whatever serves the home. `None` for a home whose default agent is
/// not the Engineer.
pub async fn engineer_packs(
    home: &Path,
    bundle: StarterBundle,
) -> Result<Option<Vec<(StarterPack, Option<Installed>)>>> {
    let (access, owner) = command::resolve_scope_owner(&scope(home)).await?;
    let read = async {
        let Some(engineer) = engineer_of(&access, &owner).await? else {
            return Ok(None);
        };
        let (context, tools) = access
            .transact_readonly("cli.core_packs.status", |txn| {
                let (owner, engineer) = (&owner, &engineer);
                Box::pin(async move {
                    gents_documents::load_agent_context_and_tools_in_txn(txn, owner, engineer).await
                })
            })
            .await?;
        let context = context.context("the Engineer has no Context document")?;
        let tools = tools.context("the Engineer has no Tools document")?;
        let mut packs = Vec::new();
        for pack in bundle.packs() {
            let installed = match gents_pack::pack::read_home_install_record(home, pack.coordinate)?
            {
                Some(record) => {
                    let wiring = match job_plugins(home, &record) {
                        Ok(jobs) => Ok(observed_wiring(
                            &access, &owner, &record, &context, &tools, &jobs,
                        )
                        .await?),
                        Err(error) => Err(format!("{error:#}")),
                    };
                    Some((record, wiring))
                }
                None => None,
            };
            packs.push((*pack, installed));
        }
        Ok::<_, anyhow::Error>(Some(packs))
    }
    .await;
    release(access).await;
    read
}

/// Why the plugins of the pack `coordinate`, installed as `record`, do not run on this
/// runtime: the first plugin record refused for the release its pack was
/// built for.
fn interface_refusal(
    home: &Path,
    coordinate: &str,
    record: &gents_pack::pack::HomePackInstall,
) -> Option<String> {
    let (namespace, _) = gents_pack::pack::registry::split_pack_coordinate(coordinate);
    record.plugins.iter().find_map(|plugin| {
        gents_pack::plugin::store::read_record(home, namespace, &plugin.name)
            .ok()?
            .check_interface()
            .err()
            .map(|refusal| refusal.to_string())
    })
}

/// Each pack of `bundle` as `home` has it, with `archives` the release's. A
/// home whose default agent is not the Engineer has none.
pub async fn status(
    home: &Path,
    bundle: StarterBundle,
    archives: Archives<'_>,
) -> Result<Vec<PackStatus>> {
    let Some(packs) = engineer_packs(home, bundle).await? else {
        return Ok(Vec::new());
    };
    Ok(packs
        .into_iter()
        .map(|(pack, installed)| {
            let coordinate = pack.coordinate;
            let enabled = core_packs::enabled_wiring(pack.profile);
            let (state, version, reason) = match installed {
                Some((record, Ok(observed))) => {
                    let reason = interface_refusal(home, coordinate, &record).or_else(|| {
                        (!observed.agents_active && enabled.agents_active)
                            .then(|| "an agent it ships is disabled".to_owned())
                    });
                    (
                        if on_the_engineer(observed) == on_the_engineer(enabled) {
                            PackState::Installed
                        } else {
                            PackState::NotEnabled
                        },
                        Some(record.version),
                        reason,
                    )
                }
                Some((record, Err(reason))) => {
                    (PackState::Unknown, Some(record.version), Some(reason))
                }
                None => match release_archive(archives, coordinate).map(|bytes| {
                    gents_pack::pack::archive::peek_header(
                        bytes,
                        gents_pack::pack::archive::Bounds::default(),
                    )
                }) {
                    Some(Ok(header)) => (PackState::Missing, Some(header.version), None),
                    Some(Err(error)) => (PackState::Unavailable, None, Some(format!("{error:#}"))),
                    None => (PackState::Unavailable, None, Some(not_carried(coordinate))),
                },
            };
            PackStatus {
                enable_with: matches!(state, PackState::Missing | PackState::NotEnabled)
                    .then(|| enable_command(home, coordinate)),
                pack: pack.coordinate,
                purpose: pack.purpose,
                without: pack.without,
                state,
                version,
                reason,
            }
        })
        .collect())
}

/// Enables each of `packs` for `home`'s Engineer: the user's explicit
/// operation. A pack the home lacks is installed from `archives`, without
/// asking, and each is left as Lean `enabledWiring` says. Each is written
/// where Lean `enableRoute` says: through the runtime serving the home, or
/// through the home's own store when none does; a pack the home lacks while
/// a runtime serves it is refused before anything is written. Returns
/// `{enabled, failed}`; a pack that fails leaves the others enabled and is
/// retried by enabling it again.
pub async fn enable(
    home: &Path,
    archives: Archives<'_>,
    packs: &[StarterPack],
    registry: Option<&str>,
) -> Result<Value> {
    let (access, owner) = command::resolve_scope_owner(&scope(home)).await?;
    let served = access.local_node().is_none();
    let engineer = engineer_of(&access, &owner).await;
    release(access).await;
    let engineer = engineer?
        .context("this home's default agent is not the Engineer, so it has no core packs")?;
    for pack in packs {
        let installed =
            gents_pack::pack::read_home_install_record(home, pack.coordinate)?.is_some();
        if core_packs::enable_route(served, installed) == EnableRoute::StopFirst {
            anyhow::bail!(
                "{} is not installed on this home, and it is installed as the Engineer through the home's own store, which the running node holds. Nothing was changed. {}",
                pack.coordinate,
                stop_the_node(home, &enable_command(home, pack.coordinate))
            );
        }
    }
    let mut enabled = Vec::new();
    let mut failed = Vec::new();
    for pack in packs {
        let wiring = core_packs::enabled_wiring(pack.profile);
        match apply(
            home,
            &engineer,
            pack.coordinate,
            archives,
            wiring,
            Consent::Explicit,
            registry,
        )
        .await
        {
            Ok(report) => enabled.push(report),
            // A pack that installed and then failed a later step is on the
            // node; enabling it again finishes it.
            Err(error) => failed.push(json!({
                "pack": pack.coordinate,
                "error": format!("{error:#}"),
                "installed": gents_pack::pack::read_home_install_record(home, pack.coordinate)
                    .ok()
                    .flatten()
                    .is_some(),
            })),
        }
    }
    Ok(json!({"enabled": enabled, "failed": failed}))
}

/// Leaves the pack `coordinate` on `home`'s Engineer as `wiring` says through the core
/// pack owner. The archive is resolved from the home's files first, so a
/// build without it opens no store; then one held access installs the pack,
/// grants its agents, wires its plugins and attaches its skills, and its
/// node is drained before the next pack opens the home.
pub async fn apply(
    home: &Path,
    engineer: &str,
    coordinate: &str,
    archives: Archives<'_>,
    wiring: Wiring,
    consent: Consent,
    registry: Option<&str>,
) -> Result<Value> {
    let source = gents::core_packs::resolve(home, coordinate, archives, registry).await?;
    let (access, owner) = command::resolve_scope_owner(&scope(home)).await?;
    let runtime = runtime_identity(home);
    let applied = gents::core_packs::apply(
        &target(
            &access, &owner, home, engineer, registry, coordinate, &runtime,
        ),
        &source,
        wiring,
        consent,
    )
    .await;
    release(access).await;
    applied
}

/// The runtime identity `home`'s init recorded, read only when a pack is
/// installed: loading it reads the node's key.
pub fn runtime_identity(
    home: &Path,
) -> impl Fn() -> Result<std::sync::Arc<dyn gents_store::identity::NodeIdentity>> + Send + Sync + '_
{
    move || {
        let stored = gents_service::home_state::read_init_config(home)?
            .context("home is not initialized")?;
        gents_service::home_state::load_initialized_home_identity(home, &stored)
    }
}

/// The home's Engineer as the core pack owner leaves a pack on it, signed by
/// the User the home holds.
pub fn target<'a>(
    access: &'a gents_store::config_client::ConfigAccess,
    owner: &'a str,
    home: &'a Path,
    engineer: &'a str,
    registry: Option<&'a str>,
    coordinate: &str,
    runtime: gents::core_packs::RuntimeIdentity<'a>,
) -> CorePackTarget<'a> {
    CorePackTarget {
        access,
        owner,
        home,
        engineer,
        runtime,
        signers: gents_host::http::pack_wire_client::SIGNERS,
        registry,
        enable_with: enable_command(home, coordinate),
    }
}

/// `gents config pack starter`: the Engineer's core packs as this home has
/// them, or with `--enable` the named ones installed from this release where
/// missing and turned on for the Engineer.
pub async fn starter(args: PackStarterArgs) -> Result<()> {
    let home = gents_service::home_state::resolve_home_dir(args.home.as_deref());
    let bundle = StarterBundle::embedded();
    let archives = gents_core_packs::archives();
    if args.enable.is_empty() {
        return crate::report::print_json(&json!({
            "packs": status(&home, bundle, archives).await?,
        }));
    }
    let packs = args
        .enable
        .iter()
        .map(|name| core_pack(bundle, &home, name))
        .collect::<Result<Vec<_>>>()?;
    let report = enable(&home, archives, &packs, args.registry.as_deref()).await?;
    crate::report::print_json(&report)?;
    anyhow::ensure!(
        report["failed"].as_array().is_none_or(Vec::is_empty),
        "a core pack was not enabled; its error is in the report above"
    );
    Ok(())
}
