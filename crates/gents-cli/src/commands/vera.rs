use anyhow::{Context as _, Result};
use gents_service::home_state::{
    load_initialized_home_identity, read_finished_init_config, resolve_home_dir,
};
use gents_store::local::document_acp;

use crate::cli::{VeraArgs, VeraCommand};

pub(crate) async fn run(args: VeraArgs) -> Result<()> {
    let VeraCommand::StageVoterKey { home, key_id } = args.command;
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
