use std::{num::NonZeroU64, path::PathBuf};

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
    /// Cache the holder's certified device proof at the stopped backup's exact takeover cut.
    InstallBackupDeviceProof {
        /// Initialized Vera backup home, with its runtime stopped.
        #[arg(long)]
        home: Option<PathBuf>,
        /// JSON TermChange returned for this backup's proposed takeover.
        #[arg(long)]
        change: PathBuf,
        /// JSON HybridTermEvidence with only the proposed holder's device proof.
        #[arg(long)]
        evidence: PathBuf,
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
    /// Record the certified successor on the stopped original home.
    RecoverRetiredFollow {
        /// Stopped original Vera host home.
        #[arg(long)]
        home: Option<PathBuf>,
        /// Direct HTTP URL of the running successor's Vera listener.
        #[arg(long)]
        successor_rpc: String,
    },
    /// Prepare the stopped original Vera host to capture the initial transport proof.
    PrepareTransportPin {
        /// Initialized original hybrid Vera host.
        #[arg(long)]
        home: Option<PathBuf>,
        /// Operator-pinned transport activation epoch.
        #[arg(long)]
        activation_epoch: NonZeroU64,
        /// Operator-pinned transport activation commitment (32-byte hex).
        #[arg(long, value_parser = parse_transport_commitment)]
        commitment: [u8; 32],
    },
    /// Print the stopped incumbent's exact public transport proof as an install bundle.
    ExportRetiredTransportProof {
        /// Stopped original Vera host home.
        #[arg(long)]
        home: Option<PathBuf>,
    },
    /// Install a verified bundle of finalized validator transport proofs on a stopped Vera home.
    InstallTransportPin {
        /// Initialized hybrid Vera host or paired backup.
        #[arg(long)]
        home: Option<PathBuf>,
        /// Operator-pinned transport activation epoch.
        #[arg(long)]
        activation_epoch: NonZeroU64,
        /// Operator-pinned transport activation commitment (32-byte hex).
        #[arg(long, value_parser = parse_transport_commitment)]
        commitment: [u8; 32],
        /// Last epoch covered by the evidence bundle.
        #[arg(long)]
        through_epoch: NonZeroU64,
        /// JSON object with consecutive finalized proofs ending at the requested epoch.
        #[arg(long)]
        evidence: PathBuf,
    },
}

fn parse_transport_commitment(text: &str) -> Result<[u8; 32], String> {
    let mut commitment = [0; 32];
    hex::decode_to_slice(text.strip_prefix("0x").unwrap_or(text), &mut commitment)
        .map_err(|error| format!("expected a 32-byte hexadecimal transport commitment: {error}"))?;
    Ok(commitment)
}

fn parse_key_id(text: &str) -> Result<[u8; 32], String> {
    let mut id = [0; 32];
    hex::decode_to_slice(text.strip_prefix("0x").unwrap_or(text), &mut id)
        .map_err(|error| format!("expected a 32-byte hexadecimal voter key ID: {error}"))?;
    Ok(id)
}
