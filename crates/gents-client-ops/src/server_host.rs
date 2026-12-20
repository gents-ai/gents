use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::Parser;
use gents_service::args::ToolCeilingArg;

use crate::runtime_cli::{RuntimeCli, RuntimeCommand};

#[derive(Debug, Clone)]
pub struct ProvisionOptions {
    pub home: PathBuf,
    /// The caller's desktop root. Desktop onboarding initializes the new home
    /// with this desktop principal as its NAC owner/admin and records the root
    /// in `init.json` (`client_identity`), so Desktop owns its local runtime
    /// and CLI commands targeting this home share the same User DID.
    pub desktop_root: PathBuf,
    pub node_name: String,
    pub tool_ceiling: ToolCeilingArg,
    pub tool_root: Option<PathBuf>,
    pub store_key_custody: gents_store::local::store_key::StoreKeyCustodyChoice,
    /// Install the Engineer's default packs into a home this call creates.
    pub default_packs: bool,
    /// Pack registry base URL to record on the home; unset preserves any
    /// registry the home already records or falls back to the public registry.
    pub registry: Option<String>,
}

/// Provisioning drives `init`, whose node opening is not `Send`, on a pinned
/// worker of `edge`; that runtime's threads must have the large stacks the
/// provisioning depth needs.
pub async fn ensure_standard_home(edge: &edge::Edge, options: ProvisionOptions) -> Result<()> {
    ensure_standard_home_with_core_packs(edge, options, gents_core_packs::archives()).await
}

/// [`ensure_standard_home`] with the core pack archives `archives` in place of
/// the ones this build carries.
#[doc(hidden)]
pub async fn ensure_standard_home_with_core_packs(
    edge: &edge::Edge,
    options: ProvisionOptions,
    archives: &'static [(&'static str, &'static [u8])],
) -> Result<()> {
    edge.spawn_pinned(move || ensure_standard_home_inner(options, archives))
        .within(std::time::Duration::MAX)
        .await
        .map_err(|error| anyhow::anyhow!("joining managed Gents provision task: {error}"))?
}

async fn ensure_standard_home_inner(
    options: ProvisionOptions,
    archives: gents::core_packs::Archives<'_>,
) -> Result<()> {
    if let Some(mut stored) = gents_service::home_state::read_init_config(&options.home)? {
        stored.tool_ceiling = options.tool_ceiling;
        stored.tool_root = options
            .tool_root
            .map(|path| path.to_string_lossy().into_owned());
        if let Some(registry) =
            gents_store::local::home::normalize_registry(options.registry.as_deref())
        {
            stored.registry = Some(registry);
        }
        gents_service::home_state::write_init_config(&options.home, &stored)?;
        return Ok(());
    }

    let tool_package = match options.tool_ceiling {
        ToolCeilingArg::MetaOnly => "minimal",
        ToolCeilingArg::Readonly => "readonly",
        ToolCeilingArg::Readwrite => "yolo",
    };

    let mut argv = vec![
        "gents".to_string(),
        "init".to_string(),
        "--home".to_string(),
        options.home.display().to_string(),
        "--node-name".to_string(),
        options.node_name,
        "--tool-package".to_string(),
        tool_package.to_string(),
        "--engineer".to_string(),
        "--inference-url".to_string(),
        crate::DEFAULT_INIT_ENDPOINT.to_string(),
        "--desktop-home".to_string(),
        options.desktop_root.display().to_string(),
    ];
    if let Some(tool_root) = options.tool_root {
        argv.push("--tool-root".to_string());
        argv.push(tool_root.display().to_string());
    }
    if options.store_key_custody == gents_store::local::store_key::StoreKeyCustodyChoice::File {
        argv.extend(["--store-key-custody".to_string(), "file".to_string()]);
    }
    if let Some(registry) =
        gents_store::local::home::normalize_registry(options.registry.as_deref())
    {
        argv.extend(["--registry".to_string(), registry]);
    }
    let cli =
        RuntimeCli::try_parse_from(argv).context("building standard Gents provision request")?;
    let RuntimeCommand::Init(mut args) = cli.command else {
        unreachable!("standard provision argv must parse as init")
    };
    args.no_default_packs = !options.default_packs;
    let initialized = crate::init::init_home_with_core_packs(
        *args,
        gents_pack::pack::core_packs::StarterBundle::embedded(),
        archives,
        crate::init::default_packs::InitEntryPoint::Desktop,
        &crate::init::NoopInitHooks,
    )
    .await?;
    for pack in initialized["default_packs"]["not_installed"]
        .as_array()
        .into_iter()
        .flatten()
    {
        tracing::warn!(
            pack = pack["pack"].as_str().unwrap_or_default(),
            reason = pack["reason"].as_str().unwrap_or_default(),
            install_with = pack["install_with"].as_str().unwrap_or_default(),
            "an Engineer default pack was not installed"
        );
    }
    Ok(())
}
