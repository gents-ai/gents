//! A backup whose active device started on another address dials that
//! address after its own restart, though the home's record still names the
//! first one, and reports it as where it reaches the active device.

use std::sync::Arc;

use anyhow::Context as _;

use gents_store::local::document_acp::{recorded_deployment, SharedDevice, VeraConnection};
use gents_store::test_support::found_on_node;

use crate::pairing::tests::{users, Paired, POLICY};
use crate::reach::active_reach;
use crate::test_support::shared_home::{free_listen, DeviceHome};

/// Run `home` again listening at `listen` in place of its kept port.
async fn moved(
    home: &DeviceHome,
    listen: std::net::SocketAddr,
) -> anyhow::Result<Arc<defra_node::Node>> {
    home.change_record(|record| record["listen"] = listen.to_string().into())?;
    Ok(home.serve().await?.0)
}

#[nuclei::test(threads = 4)]
async fn a_backup_follows_its_active_device_to_a_new_address_across_restarts() -> anyhow::Result<()>
{
    let paired = Paired::start().await?;
    let Paired {
        active,
        backup,
        active_home,
        mut backup_home,
        ..
    } = paired;
    let first = active_home.listen()?;
    assert_eq!(active_reach(&backup_home.data, &backup).await?, Some(first));

    active.shutdown().await?;
    drop(active);
    let address = free_listen()?;
    let active = moved(&active_home, address)
        .await
        .context("the active device restarts")?;
    assert_eq!(active.embedded_vera_consensus_addr(), Some(address));
    // Address announcements do not advance an idle home's height. Wait for
    // the host to persist the new route before stopping the backup.
    use futures::StreamExt as _;
    let kept = nuclei::time::timeout(
        gents_store::test_support::STALL_CEILING,
        backup_home.kept_moves.next(),
    )
    .await
    .context("the backup did not persist the new active address")?;
    assert_eq!(kept, Some(address));
    assert_eq!(
        active_reach(&backup_home.data, &backup).await?,
        Some(address)
    );

    backup.shutdown().await?;
    drop(backup);
    let backup = moved(&backup_home, free_listen()?)
        .await
        .context("the backup restarts")?;
    let owner = active
        .vera_acp()
        .expect("access control")
        .self_did()
        .expect("actor")
        .to_owned();
    let policy = active
        .vera_acp()
        .expect("access control")
        .add_policy(&owner, POLICY, None)
        .await
        .map_err(anyhow::Error::msg)?;
    found_on_node(
        &backup,
        "the restarted backup catches up at the moved address",
        async || backup.add_collection(&users(&policy)).await.ok(),
    )
    .await;
    found_on_node(
        &backup,
        "the restarted backup reports the moved address",
        async || {
            (active_reach(&backup_home.data, &backup).await.ok()? == Some(address)).then_some(())
        },
    )
    .await;
    assert!(
        recorded_deployment(&backup_home.data)?.is_some_and(|deployment| {
            matches!(
                deployment.connection,
                VeraConnection::Shared {
                    device: SharedDevice::Backup { active, .. },
                    ..
                } if active == first
            )
        }),
        "the home's record still names the first address"
    );
    backup.shutdown().await?;
    active.shutdown().await?;
    Ok(())
}
