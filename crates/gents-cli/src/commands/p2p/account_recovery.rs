use anyhow::{ensure, Result};
use gents_service::home_state::resolve_graphql_endpoint;

use crate::cli::args::RecoverDeviceArgs;

pub(super) async fn recover_device(args: RecoverDeviceArgs) -> Result<()> {
    ensure!(
        args.confirm_data_loss,
        "Pass --confirm-data-loss to recover this home after the active device is lost. Changes the backup never received may be lost."
    );
    let endpoint = resolve_graphql_endpoint(args.graphql.as_deref(), args.home.as_deref()).await?;
    crate::shared_home::recover_device(&endpoint).await?;
    crate::print_json(&serde_json::json!({ "active": true }))
}
