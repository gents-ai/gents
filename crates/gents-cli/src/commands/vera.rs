use anyhow::{Context as _, Result};
use gents_service::home_state::{
    load_initialized_home_identity, read_finished_init_config, resolve_home_dir,
};
use gents_store::local::document_acp;

use crate::cli::{VeraArgs, VeraCommand};

pub(crate) async fn run(args: VeraArgs) -> Result<()> {
    match args.command {
        VeraCommand::EnrollHost { home } => {
            let home = resolve_home_dir(home.as_deref());
            let config = read_finished_init_config(&home)?.context("home is not initialized")?;
            document_acp::ensure_home_opens(&config)?;
            let (node, account) =
                super::p2p::enrollment_admin::vera_pairing_identities(&home).await?;
            let record =
                document_acp::live_pairing::enroll_host(&home, node.as_ref(), &account).await?;
            crate::print_json(&serde_json::to_value(record)?)
        }
        VeraCommand::MigrateHostCustody {
            home,
            replacement_admission,
            replacement_peer,
        } => {
            let home = resolve_home_dir(home.as_deref());
            let config = read_finished_init_config(&home)?.context("home is not initialized")?;
            document_acp::ensure_home_opens(&config)?;
            let host = load_initialized_home_identity(&home, &config)?;
            let genesis = document_acp::live_pairing::migrate_host_custody(
                &home,
                host.as_ref(),
                &replacement_admission,
                replacement_peer,
            )
            .await?;
            crate::print_json(&serde_json::json!({
                "genesis_id": hex::encode(genesis),
            }))
        }
        VeraCommand::StageVoterKey { home, key_id } => stage_voter_key(home, key_id).await,
        VeraCommand::InstallBackupDeviceProof {
            home,
            change,
            evidence,
        } => {
            let home = resolve_home_dir(home.as_deref());
            let config = read_finished_init_config(&home)?.context("home is not initialized")?;
            document_acp::ensure_home_opens(&config)?;
            let accepted =
                document_acp::install_backup_device_proof(&home, &change, &evidence).await?;
            crate::print_json(&serde_json::to_value(accepted)?)
        }
        VeraCommand::StageValidatorTransportKey { home } => {
            let home = resolve_home_dir(home.as_deref());
            let config = read_finished_init_config(&home)?.context("home is not initialized")?;
            document_acp::ensure_home_opens(&config)?;
            let node = load_initialized_home_identity(&home, &config)?;
            let staging = document_acp::stage_backup_validator_transport_key(&home, &node).await?;
            crate::print_json(&serde_json::json!({
                "key_id": hex::encode(staging.key_id),
                "public_key": hex::encode(staging.enrollment.public_key),
                "enrollment": staging.enrollment.encode(),
            }))
        }
        VeraCommand::ApproveRetiredTerm { home, request } => {
            let home = resolve_home_dir(home.as_deref());
            let config = read_finished_init_config(&home)?.context("home is not initialized")?;
            document_acp::ensure_home_opens(&config)?;
            let host = load_initialized_home_identity(&home, &config)?;
            let approval = document_acp::host_switching::approve_stopped_retired_term(
                &home,
                host.as_ref(),
                &request,
            )
            .await?;
            crate::print_json(&serde_json::to_value(approval)?)
        }
        VeraCommand::RecoverRetiredFollow {
            home,
            successor_rpc,
        } => {
            let home = resolve_home_dir(home.as_deref());
            let config = read_finished_init_config(&home)?.context("home is not initialized")?;
            document_acp::ensure_home_opens(&config)?;
            let host = load_initialized_home_identity(&home, &config)?;
            let change = document_acp::host_switching::recover_stopped_retired_follow(
                &home,
                host.as_ref(),
                successor_rpc,
            )
            .await?;
            crate::print_json(&serde_json::to_value(change)?)
        }
        VeraCommand::PrepareTransportPin {
            home,
            activation_epoch,
            commitment,
        } => {
            let home = resolve_home_dir(home.as_deref());
            let config = read_finished_init_config(&home)?.context("home is not initialized")?;
            document_acp::ensure_home_opens(&config)?;
            let genesis =
                document_acp::prepare_transport_pin(&home, activation_epoch, commitment).await?;
            crate::print_json(&serde_json::json!({
                "genesis_id": hex::encode(genesis),
                "activation_epoch": activation_epoch,
            }))
        }
        VeraCommand::ExportRetiredTransportProof { home } => {
            let home = resolve_home_dir(home.as_deref());
            let config = read_finished_init_config(&home)?.context("home is not initialized")?;
            document_acp::ensure_home_opens(&config)?;
            crate::print_json(&document_acp::export_retired_transport_proof(&home).await?)
        }
        VeraCommand::InstallTransportPin {
            home,
            activation_epoch,
            commitment,
            through_epoch,
            evidence,
        } => {
            let home = resolve_home_dir(home.as_deref());
            let config = read_finished_init_config(&home)?.context("home is not initialized")?;
            document_acp::ensure_home_opens(&config)?;
            let genesis = document_acp::install_transport_pin(
                &home,
                activation_epoch,
                commitment,
                through_epoch,
                &evidence,
            )
            .await?;
            crate::print_json(&serde_json::json!({
                "genesis_id": hex::encode(genesis),
                "activation_epoch": activation_epoch,
                "through_epoch": through_epoch,
            }))
        }
    }
}

async fn stage_voter_key(home: Option<std::path::PathBuf>, key_id: Option<[u8; 32]>) -> Result<()> {
    let home = resolve_home_dir(home.as_deref());
    let config = read_finished_init_config(&home)?.context("home is not initialized")?;
    document_acp::ensure_home_opens(&config)?;
    let node = load_initialized_home_identity(&home, &config)?;
    let staging = document_acp::stage_backup_voter_key(&home, &node, key_id).await?;
    crate::print_json(&serde_json::json!({
        "key_id": staging.key_id,
        "public_key": hex::encode(staging.enrollment.public_key),
        "enrollment": staging.enrollment.encode(),
    }))
}
