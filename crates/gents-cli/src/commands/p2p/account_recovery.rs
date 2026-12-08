use anyhow::{ensure, Result};
use gents_service::home_state::{cli_identity_paths, resolve_graphql_endpoint, resolve_home_dir};
use gents_store::config_client::account_recovery::RecoveryExpectation;

use crate::cli::args::RecoverDeviceArgs;

pub(super) async fn recover_device(args: RecoverDeviceArgs) -> Result<()> {
    ensure!(
        args.confirm_data_loss,
        "Pass --confirm-data-loss to recover this home after the active device is lost. Changes the backup never received may be lost."
    );
    if args
        .graphql
        .as_deref()
        .is_some_and(|value| !value.trim().is_empty())
    {
        ensure!(
            args.expected_genesis
                .as_deref()
                .is_some_and(|value| !value.trim().is_empty())
                && args
                    .expected_holder
                    .as_deref()
                    .is_some_and(|value| !value.trim().is_empty()),
            "When passing --graphql explicitly, pass both --expected-genesis and --expected-holder so the account key signs only the intended shared home and backup device."
        );
    }
    let home_dir = resolve_home_dir(args.home.as_deref());
    let client_paths = cli_identity_paths(&home_dir)?;
    let endpoint = resolve_graphql_endpoint(args.graphql.as_deref(), args.home.as_deref()).await?;
    let receipt = endpoint
        .recover_home_with_account(
            &client_paths,
            &RecoveryExpectation {
                genesis: args.expected_genesis,
                holder: args.expected_holder,
            },
        )
        .await?;
    crate::print_json(&receipt)
}
