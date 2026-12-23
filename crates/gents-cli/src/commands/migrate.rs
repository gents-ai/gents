use anyhow::{Context, Result};
use gents_service::home_state::{
    cli_identity_paths, load_initialized_home_identity, read_init_config,
};
use gents_store::{
    client_journal::principal_identity::PrincipalIdentity,
    local::store_migration::{rc8, retired_path},
};
use std::path::Path;

pub(crate) async fn run(
    home: Option<&Path>,
    desktop_home: Option<&Path>,
    apply: bool,
) -> Result<()> {
    if let Some(root) = desktop_home {
        gents_store::client_journal::store::rc8::migrate(root, apply).await?;
        println!(
            "{}",
            if apply {
                "Desktop journal upgraded. Original store retained."
            } else {
                "Desktop journal verified on a temporary copy."
            }
        );
        return Ok(());
    }
    let home = home.context("missing runtime home")?;
    let init = read_init_config(home)?.context("expected an initialized Gents home")?;
    let node = load_initialized_home_identity(home, &init)?;
    let user = PrincipalIdentity::load_existing(&cli_identity_paths(home)?)?;
    rc8::migrate(home, node.as_ref(), &user, apply).await?;
    if apply {
        println!(
            "Upgrade complete. Retained RC8 store at {}",
            retired_path(&home.join("data")).display()
        );
    } else {
        println!(
            "RC8 upgrade verified on a temporary copy. Run again with --apply to switch stores."
        );
    }
    Ok(())
}
