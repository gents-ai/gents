use std::{num::NonZeroU64, path::PathBuf};

use clap::{Args, Subcommand};
use gents_store::local::document_acp::sealed_bulletin::SealedBulletinFence;

#[derive(Args)]
pub(crate) struct BulletinArgs {
    /// Vera home to open locally.
    #[arg(long, global = true)]
    pub(crate) home: Option<PathBuf>,
    #[command(subcommand)]
    pub(crate) command: BulletinCommand,
}

#[derive(Subcommand)]
pub(crate) enum BulletinCommand {
    /// Admit a transport public key to the local solo Vera deployment.
    AdmitDevice {
        /// Vera transport public key in hexadecimal.
        #[arg(long, value_parser = parse_hex::<32>)]
        device: [u8; 32],
    },
    /// Certify a device-local hybrid signing key.
    EnrollSigningKey {
        /// Enroll a staged proof through the running shared home's operators.
        #[arg(long)]
        proof: Option<PathBuf>,
    },
    /// Stage this home's hybrid signing key for Vera operator approval.
    StageSigningKey {
        /// Write the enrollment proof to a new file.
        #[arg(long)]
        output: PathBuf,
    },
    /// Register a namespace owned by the local Vera worker.
    Register { namespace: String },
    /// Enable encrypted posts in a registered namespace.
    Enable { namespace: String },
    /// Stage a local reader key and print the public key for the namespace owner.
    StageReader {
        namespace: String,
        #[command(flatten)]
        reader: LocalReader,
    },
    /// Grant or rotate the encrypted reader key for an admitted device.
    SetReader {
        namespace: String,
        /// Admitted Vera transport public key in hexadecimal.
        #[arg(long, value_parser = parse_hex::<32>)]
        device: [u8; 32],
        /// Staged reader public key in hexadecimal.
        #[arg(long, value_parser = parse_public_key)]
        public_key: Box<[u8; 1216]>,
        /// Print the certified reader-policy revision and branch fence as JSON.
        #[arg(long)]
        details: bool,
    },
    /// Withdraw the device's reader grant for future posts.
    RevokeReader {
        namespace: String,
        /// Admitted Vera transport public key in hexadecimal.
        #[arg(long, value_parser = parse_hex::<32>)]
        device: [u8; 32],
        /// Print the certified reader-policy revision and branch fence as JSON.
        #[arg(long)]
        details: bool,
    },
    /// Encrypt a file for the given readers and save the envelope for publication.
    Seal {
        namespace: String,
        /// Admitted Vera transport public key in hexadecimal. Repeat for more readers.
        #[arg(long = "recipient", required = true, value_parser = parse_hex::<32>)]
        recipients: Vec<[u8; 32]>,
        /// Wait for this finalized height on the active branch.
        #[arg(long)]
        minimum_revision: Option<NonZeroU64>,
        /// Require the exact certified block from the details output (JSON fence).
        #[arg(long, conflicts_with = "minimum_revision", value_parser = parse_fence)]
        after: Option<SealedBulletinFence>,
        #[arg(long)]
        input: PathBuf,
        #[arg(long)]
        output: PathBuf,
    },
    /// Publish an envelope or recover its certified post ID.
    Publish {
        envelope: PathBuf,
        /// Print the post ID, certified revision, and branch fence as JSON.
        #[arg(long)]
        details: bool,
    },
    /// Verify and decrypt a post into a new private file.
    Open {
        namespace: String,
        post_id: String,
        #[command(flatten)]
        reader: LocalReader,
        /// Wait for this finalized height on the active branch.
        #[arg(long)]
        minimum_revision: Option<NonZeroU64>,
        /// Require the exact certified block from the details output (JSON fence).
        #[arg(long, conflicts_with = "minimum_revision", value_parser = parse_fence)]
        after: Option<SealedBulletinFence>,
        #[arg(long)]
        output: PathBuf,
    },
}

#[derive(Args)]
pub(crate) struct LocalReader {
    /// Admitted Vera transport public key in hexadecimal.
    #[arg(long, value_parser = parse_hex::<32>)]
    pub(crate) device: [u8; 32],
    /// Local key version supplied when staging the reader.
    #[arg(long)]
    pub(crate) version: NonZeroU64,
}

fn parse_fence(value: &str) -> Result<SealedBulletinFence, String> {
    serde_json::from_str(value).map_err(|error| format!("invalid sealed bulletin fence: {error}"))
}

fn parse_hex<const N: usize>(value: &str) -> Result<[u8; N], String> {
    let mut bytes = [0; N];
    hex::decode_to_slice(value.strip_prefix("0x").unwrap_or(value), &mut bytes)
        .map_err(|error| format!("expected {N} hexadecimal bytes: {error}"))?;
    Ok(bytes)
}

fn parse_public_key(value: &str) -> Result<Box<[u8; 1216]>, String> {
    parse_hex(value).map(Box::new)
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;

    #[derive(Parser)]
    struct CommandLine {
        #[command(flatten)]
        bulletin: BulletinArgs,
    }

    #[test]
    fn bulletin_reader_keys_and_envelope_commands_parse() {
        let device = "ab".repeat(32);
        let public_key = "cd".repeat(1216);
        let args = CommandLine::try_parse_from([
            "bulletin",
            "set-reader",
            "inbox",
            "--device",
            &device,
            "--public-key",
            &public_key,
        ])
        .unwrap();
        let BulletinCommand::SetReader {
            device, public_key, ..
        } = args.bulletin.command
        else {
            panic!("expected set-reader");
        };
        assert_eq!(device, [0xab; 32]);
        assert_eq!(*public_key, [0xcd; 1216]);
        assert!(CommandLine::try_parse_from([
            "bulletin",
            "stage-reader",
            "inbox",
            "--device",
            "1234",
            "--version",
            "1",
        ])
        .is_err());
        assert!(CommandLine::try_parse_from([
            "bulletin",
            "stage-reader",
            "inbox",
            "--device",
            &"01".repeat(32),
            "--version",
            "0",
        ])
        .is_err());
        let staged = CommandLine::try_parse_from([
            "bulletin",
            "stage-signing-key",
            "--output",
            "worker-enrollment.bin",
        ])
        .unwrap();
        assert!(
            matches!(staged.bulletin.command, BulletinCommand::StageSigningKey { output }
                if output == PathBuf::from("worker-enrollment.bin"))
        );
        assert!(CommandLine::try_parse_from(["bulletin", "stage-signing-key"]).is_err());
        let args = CommandLine::try_parse_from([
            "bulletin",
            "publish",
            "saved.vsb",
            "--home",
            "local-home",
        ])
        .unwrap();
        assert_eq!(args.bulletin.home, Some(PathBuf::from("local-home")));
        assert!(
            matches!(args.bulletin.command, BulletinCommand::Publish { envelope, details: false } if envelope == PathBuf::from("saved.vsb"))
        );
    }
}
