use std::path::PathBuf;

#[cfg(test)]
pub(crate) use gents_client_ops::args::PackDriftArgs;
pub(crate) use gents_client_ops::args::{
    PackAccountArgs, PackApproveArgs, PackBuildArgs, PackFetchArgs, PackInfoArgs, PackInstallArgs,
    PackLoginArgs, PackOutdatedArgs, PackOwnerArgs, PackPruneArgs, PackPublishArgs, PackRemoveArgs,
    PackSearchArgs, PackStarterArgs, PackUpdateArgs, PackWireArgs, PackYankArgs,
};

#[derive(clap::Args)]
pub(crate) struct PackRunArgs {
    #[arg(help = "Pack directory, or a name resolved as gents config pack install resolves one")]
    pub(crate) pack: String,
    #[arg(long, help = "Reuse this home instead of a fresh one per run")]
    pub(crate) home: Option<PathBuf>,
    #[arg(long, help = "Seed prompt. Defaults to the pack's default_prompt")]
    pub(crate) prompt: Option<String>,
    #[arg(long = "job-id", help = "Run id stamped on the seed document")]
    pub(crate) job_id: Option<String>,
    #[arg(long, default_value_t = 19191, help = "HTTP port for the pack node")]
    pub(crate) http_port: u16,
    #[arg(
        long,
        default_value_t = false,
        help = "Keep the generated home after the run (for debugging)"
    )]
    pub(crate) keep_home: bool,
    #[arg(
        long,
        default_value_t = false,
        help = "Allow a prepare-step or dependency plugin that declares standing authority (bind_dir alone needs none)"
    )]
    pub(crate) grant_authority: bool,
    #[arg(
        long = "with-pack",
        value_name = "DIR_OR_PACK",
        action = clap::ArgAction::Append,
        help = "Admit a directory or .pack file into the run's home store first, so a dependency resolves from it offline; repeatable"
    )]
    pub(crate) with_pack: Vec<PathBuf>,
    #[arg(
        long,
        help = "Pack registry base URL, used to resolve the pack and its dependencies. Defaults to the public registry"
    )]
    pub(crate) registry: Option<String>,
}

#[derive(clap::Args)]
pub(crate) struct PackInitArgs {
    #[arg(
        help = "Pack directory, or a pack name resolved as `gents config pack install` resolves one"
    )]
    pub(crate) pack: String,
    #[arg(long, help = "Home directory to initialize")]
    pub(crate) home: PathBuf,
    #[arg(
        long,
        default_value_t = false,
        help = "Replace an existing home instead of refusing"
    )]
    pub(crate) overwrite: bool,
}

#[derive(clap::Args)]
pub(crate) struct PackSeedArgs {
    #[arg(
        help = "Pack directory, or a pack name resolved as `gents config pack install` resolves one"
    )]
    pub(crate) pack: String,
    #[arg(long, help = "Seed prompt. Defaults to the pack's default_prompt")]
    pub(crate) prompt: Option<String>,
    #[arg(long = "job-id", help = "Run id stamped on the seed document")]
    pub(crate) job_id: Option<String>,
    #[arg(long, default_value_t = 19191, help = "HTTP port for the pack node")]
    pub(crate) http_port: u16,
    #[arg(long, help = "If set, print the talk-page URL with ?run=")]
    pub(crate) page_port: Option<u16>,
}
