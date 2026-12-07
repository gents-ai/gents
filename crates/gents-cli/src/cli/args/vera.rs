use std::path::PathBuf;

use clap::{Args, Subcommand};

#[derive(Args)]
pub(crate) struct VeraArgs {
    #[command(subcommand)]
    pub(crate) command: VeraCommand,
}

#[derive(Subcommand)]
pub(crate) enum VeraCommand {
    /// Certify the running shared host's local device using the host and account operators.
    EnrollHost {
        /// Initialized hybrid Vera host home. Saves public provenance in data/vera-host-admission.json.
        #[arg(long)]
        home: Option<PathBuf>,
    },
    /// Move the stopped Vera host's original validator credentials into protected custody.
    MigrateHostCustody {
        /// Enrolled hybrid Vera host home to migrate locally.
        #[arg(long)]
        home: Option<PathBuf>,
        /// JSON output from approving the replacement device, containing its embedded_backup admission.
        #[arg(long)]
        replacement_admission: PathBuf,
        /// Replacement device's reachable Vera consensus address.
        #[arg(long)]
        replacement_peer: std::net::SocketAddr,
    },
    /// Stage a local finality key on an initialized Vera backup and print public enrollment.
    StageVoterKey {
        /// Vera backup home to open locally.
        #[arg(long)]
        home: Option<PathBuf>,
        /// Reissue public enrollment for this existing local voter key.
        #[arg(long, value_parser = parse_key_id)]
        key_id: Option<[u8; 32]>,
    },
    /// Stage the backup's validator transport key and print its public enrollment.
    StageValidatorTransportKey {
        /// Initialized Vera backup home to open locally.
        #[arg(long)]
        home: Option<PathBuf>,
    },
    /// Approve the nominated successor at the original host's certified retired cut.
    ApproveRetiredTerm {
        /// Stopped original Vera host home.
        #[arg(long)]
        home: Option<PathBuf>,
        /// JSON file with change (TermChange) and evidence (HybridTermEvidence).
        #[arg(long)]
        request: PathBuf,
    },
}

fn parse_key_id(text: &str) -> Result<[u8; 32], String> {
    let mut id = [0; 32];
    hex::decode_to_slice(text.strip_prefix("0x").unwrap_or(text), &mut id)
        .map_err(|error| format!("expected a 32-byte hexadecimal voter key ID: {error}"))?;
    Ok(id)
}
