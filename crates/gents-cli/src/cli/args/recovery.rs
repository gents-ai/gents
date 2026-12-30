use std::path::PathBuf;

use clap::{Subcommand, ValueEnum};

use crate::cli::output_format::TextJsonOutputFormat;
use crate::RECOVERY_AFTER_HELP;

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum QuarantineKindArg {
    Pack,
    Plugin,
    Trigger,
    #[value(name = "mcp-server", alias = "mcp")]
    McpServer,
    Agent,
}

impl QuarantineKindArg {
    pub(crate) const fn into_kind(self) -> gents_service::boot_sentinel::QuarantineKind {
        match self {
            Self::Pack => gents_service::boot_sentinel::QuarantineKind::Pack,
            Self::Plugin => gents_service::boot_sentinel::QuarantineKind::Plugin,
            Self::Trigger => gents_service::boot_sentinel::QuarantineKind::Trigger,
            Self::McpServer => gents_service::boot_sentinel::QuarantineKind::McpServer,
            Self::Agent => gents_service::boot_sentinel::QuarantineKind::Agent,
        }
    }
}

#[derive(Subcommand)]
pub(crate) enum RecoveryCommand {
    #[command(
        about = "Show current boot posture, crash streak, quarantine count, and startup recovery summary",
        after_help = RECOVERY_AFTER_HELP
    )]
    Status(RecoveryStatusArgs),
    #[command(
        about = "Inspect the latest (or specified) crash evidence bundle, crash history, quarantine list, and startup recovery report",
        after_help = RECOVERY_AFTER_HELP
    )]
    Inspect(RecoveryInspectArgs),
    #[command(
        about = "Stage promotion out of Recovery Mode to NormalTrial on the next restart",
        after_help = RECOVERY_AFTER_HELP
    )]
    Promote(RecoveryPromoteArgs),
    #[command(
        about = "Record a local quarantine entry under <home>/recovery/quarantine.json for recovery bookkeeping and bundles (runtime load-path enforcement lands in RM4)",
        after_help = RECOVERY_AFTER_HELP
    )]
    Quarantine(RecoveryQuarantineArgs),
    #[command(
        about = "Remove a local quarantine bookkeeping entry from <home>/recovery/quarantine.json",
        after_help = RECOVERY_AFTER_HELP
    )]
    Unquarantine(RecoveryUnquarantineArgs),
    #[command(
        name = "export-bundle",
        about = "Export a crash evidence bundle as JSON to stdout or a file",
        after_help = RECOVERY_AFTER_HELP
    )]
    ExportBundle(RecoveryExportBundleArgs),
}

#[derive(clap::Args)]
pub(crate) struct RecoveryStatusArgs {
    #[arg(long, help = "Node home directory. Defaults to ~/.gents")]
    pub(crate) home: Option<PathBuf>,
    #[arg(long, value_enum, default_value_t = TextJsonOutputFormat::Text)]
    pub(crate) output: TextJsonOutputFormat,
}

#[derive(clap::Args)]
pub(crate) struct RecoveryInspectArgs {
    #[arg(long, help = "Node home directory. Defaults to ~/.gents")]
    pub(crate) home: Option<PathBuf>,
    #[arg(
        long,
        value_name = "ID_OR_PATH",
        help = "Specific bundle ID, filename, or path to inspect. Defaults to the latest bundle"
    )]
    pub(crate) bundle: Option<String>,
    #[arg(long, value_enum, default_value_t = TextJsonOutputFormat::Text)]
    pub(crate) output: TextJsonOutputFormat,
}

#[derive(clap::Args)]
pub(crate) struct RecoveryPromoteArgs {
    #[arg(long, help = "Node home directory. Defaults to ~/.gents")]
    pub(crate) home: Option<PathBuf>,
    #[arg(long, value_enum, default_value_t = TextJsonOutputFormat::Text)]
    pub(crate) output: TextJsonOutputFormat,
}

#[derive(clap::Args)]
pub(crate) struct RecoveryQuarantineArgs {
    #[arg(long, help = "Node home directory. Defaults to ~/.gents")]
    pub(crate) home: Option<PathBuf>,
    #[arg(value_enum, value_name = "KIND")]
    pub(crate) kind: QuarantineKindArg,
    #[arg(value_name = "ID", help = "Identifier of the item to quarantine")]
    pub(crate) id: String,
    #[arg(
        long,
        default_value = "operator quarantine",
        help = "Reason recorded alongside the quarantine entry"
    )]
    pub(crate) reason: String,
    #[arg(long, value_enum, default_value_t = TextJsonOutputFormat::Text)]
    pub(crate) output: TextJsonOutputFormat,
}

#[derive(clap::Args)]
pub(crate) struct RecoveryUnquarantineArgs {
    #[arg(long, help = "Node home directory. Defaults to ~/.gents")]
    pub(crate) home: Option<PathBuf>,
    #[arg(value_enum, value_name = "KIND")]
    pub(crate) kind: QuarantineKindArg,
    #[arg(
        value_name = "ID",
        help = "Identifier of the quarantined item to clear"
    )]
    pub(crate) id: String,
    #[arg(long, value_enum, default_value_t = TextJsonOutputFormat::Text)]
    pub(crate) output: TextJsonOutputFormat,
}

#[derive(clap::Args)]
pub(crate) struct RecoveryExportBundleArgs {
    #[arg(long, help = "Node home directory. Defaults to ~/.gents")]
    pub(crate) home: Option<PathBuf>,
    #[arg(
        long,
        value_name = "ID_OR_PATH",
        help = "Specific bundle ID, filename, or path to export. Defaults to the latest bundle (or synthesizes one from current home state)"
    )]
    pub(crate) bundle: Option<String>,
    #[arg(
        long,
        value_name = "PATH",
        help = "Write the bundle JSON to PATH instead of stdout"
    )]
    pub(crate) out: Option<PathBuf>,
}
