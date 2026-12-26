use anyhow::{ensure, Context as _, Result};
use gents_service::home_state::{
    cli_identity_paths, client_identity_for, default_data_dir, load_initialized_home_identity,
    read_init_config, resolve_graphql_endpoint, resolve_home_dir,
};
use gents_shared_home::RecoveryExpectation;
use gents_store::identity::NodeIdentity as _;

use crate::cli::args::RecoverDeviceArgs;

pub(super) async fn recover_device(args: RecoverDeviceArgs, edge: &edge::Edge) -> Result<()> {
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
    let expected = RecoveryExpectation {
        genesis: args.expected_genesis,
        holder: args.expected_holder,
    };
    let receipt = if args.offline {
        use gents_store::local::{backend_protection::ProtectedBackendStore, home, store_key};

        let config = read_init_config(&home_dir)?.context("home is not initialized")?;
        gents_store::local::document_acp::ensure_home_opens(&config)?;
        let data = default_data_dir(&home_dir);
        let inspected = data.clone();
        nuclei::task::spawn_blocking(move || {
            gents_store::local::backend_protection::refuse_other_lineage(&inspected)
        })
        .await?;
        let lock = home::acquire_store(&home_dir, &data, home::STORE_RELEASE_WAIT).await?;
        let key = store_key::open_home_store_key(&home_dir, &data).await?;
        let node = load_initialized_home_identity(&home_dir, &config)?;
        let signer = client_identity_for(&home_dir)
            .await?
            .client_signing_capability()?;
        let store = ProtectedBackendStore::open(&data, &key, &lock)
            .await?
            .with_shared_home(gents_shared_home::lifecycle());
        gents_shared_home::recover_locked(
            &store,
            &key,
            &node,
            &signer,
            &client_paths,
            &expected,
            edge,
        )
        .await?
    } else {
        let endpoint =
            resolve_graphql_endpoint(args.graphql.as_deref(), args.home.as_deref()).await?;
        gents_shared_home::recover_home_with_account(&endpoint, &client_paths, &expected).await?
    };
    crate::print_json(&receipt)
}
