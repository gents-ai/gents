//! A shared home keeps the port its node bound, waits for it when a program
//! holds it and a backup dials it, takes another when nobody does, and
//! announces the address its host states instead.

use std::net::SocketAddr;

use crate::identity::NodeIdentity;
use crate::local::backend_protection::BackendProtectionError;
use crate::local::document_acp::{
    home_reach, list_device, recorded_deployment, recorded_devices, state_reach, vera_config,
    DevicePart, DocumentAcpError, HomeDevice, HomeReach, Open, Reach, StatedReach,
};
use crate::test_support::shared_home::{account_key, node_identity, DeviceHome};

async fn active_home(directory: &std::path::Path, store_key: u8) -> anyhow::Result<DeviceHome> {
    let (account, _) = account_key(directory, "account.key").await?;
    let home = DeviceHome::new(
        directory,
        "active",
        store_key,
        node_identity(directory, "active.key").await?,
    )
    .await?;
    home.create_active(&account).await?;
    Ok(home)
}

fn listed(home: &DeviceHome) -> anyhow::Result<Vec<SocketAddr>> {
    Ok(recorded_devices(&home.data)?
        .iter()
        .map(|device| device.address)
        .collect())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_shared_home_listens_where_its_first_start_bound() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let home = active_home(directory.path(), 37).await?;
    let listen = home.listen()?;
    assert!(listen.ip().is_loopback() && listen.port() != 0, "{listen}");
    assert_eq!(
        listed(&home)?,
        [listen],
        "the home lists its device where its node bound"
    );
    assert_eq!(
        home_reach(&home.data)?,
        Some(HomeReach {
            listen,
            listed: listen,
            reach: Reach::ThisMachine
        })
    );

    for _ in 0..2 {
        let (node, _) = home.serve().await?;
        assert_eq!(
            node.embedded_vera_consensus_addr(),
            Some(listen),
            "a reopened home listens where it did"
        );
        node.shutdown().await?;
    }
    assert_eq!(home.listen()?, listen);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_home_whose_port_is_held_takes_another_and_keeps_it() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let home = active_home(directory.path(), 39).await?;
    let listen = home.listen()?;

    let held = std::net::TcpListener::bind(listen)?;
    let (node, _) = home.serve().await?;
    let moved = node
        .embedded_vera_consensus_addr()
        .expect("the home runs its node");
    assert!(
        moved.ip().is_loopback() && moved.port() != 0 && moved.port() != listen.port(),
        "{moved} beside {listen}"
    );
    assert_eq!(home.listen()?, moved, "the home keeps the port it took");
    assert_eq!(
        listed(&home)?,
        [moved],
        "the home lists its device where its node listens now"
    );
    node.shutdown().await?;
    drop(node);
    drop(held);

    let (node, _) = home.serve().await?;
    assert_eq!(
        node.embedded_vera_consensus_addr(),
        Some(moved),
        "the home stays on the port it took once the earlier one is free"
    );
    node.shutdown().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_active_device_that_lists_a_backup_waits_for_its_held_port() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let home = active_home(directory.path(), 43).await?;
    let listen = home.listen()?;
    let backup = vera_embedded::DeviceKey::generate()?;
    list_device(
        &home.data,
        HomeDevice {
            key: crate::local::document_acp::embedded_vera::transport_key(&backup),
            address: crate::test_support::shared_home::free_listen()?,
            node: "did:key:z6MkfXG2FkNy3u7Eg3jm8e2YQpGz7Z1JqWgHDAP1hLk9r2bR".into(),
            part: DevicePart::Backup,
            hub: None,
            peer_address: None,
            peer_address_written: None,
            node_document: None,
            replaced: Vec::new(),
        },
    )?;
    let recorded = recorded_deployment(&home.data)?;

    let held = std::net::TcpListener::bind(listen)?;
    let refused = match home.serve().await {
        Ok(_) => anyhow::bail!("the home opened beside the program holding {listen}"),
        Err(error) => error,
    };
    assert!(
        matches!(
            refused.downcast_ref::<BackendProtectionError>(),
            Some(BackendProtectionError::DocumentAcp(DocumentAcpError::PortHeld { port }))
                if *port == listen.port()
        ),
        "{refused:#}"
    );
    assert!(
        format!("{refused:#}").contains(&format!(
            "port {} is in use by another program",
            listen.port()
        )),
        "{refused:#}"
    );
    assert_eq!(
        recorded_deployment(&home.data)?,
        recorded,
        "a home that waits for its port rewrites nothing"
    );
    drop(held);

    let (node, _) = home.serve().await?;
    assert_eq!(
        node.embedded_vera_consensus_addr(),
        Some(listen),
        "the home opens on the port it lists once the port is free"
    );
    assert_eq!(listed(&home)?[0], listen);
    node.shutdown().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stated_address_is_announced_and_listed_instead_of_the_listener() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let home = active_home(directory.path(), 41).await?;
    let listen = home.listen()?;
    let stated: SocketAddr = "192.0.2.7:7400".parse()?;
    let announced = |home: &DeviceHome| -> anyhow::Result<_> {
        let identity: std::sync::Arc<dyn NodeIdentity> = home.identity.clone();
        let (config, _) = vera_config(&home.data, &home.key, Open::Serve, false, &identity)?;
        Ok((config.listen, config.dialable))
    };
    assert_eq!(announced(&home)?, (listen, None));

    state_reach(
        &home.data,
        home.identity.did(),
        StatedReach {
            interface: None,
            address: Some(stated),
        },
    )?;
    assert_eq!(listed(&home)?, [stated]);
    assert_eq!(
        announced(&home)?,
        (listen, Some(stated)),
        "the node announces the stated address and listens where it did"
    );
    let (node, _) = home.serve().await?;
    assert_eq!(node.embedded_vera_consensus_addr(), Some(listen));
    assert_eq!(listed(&home)?, [stated]);
    assert_eq!(
        home_reach(&home.data)?,
        Some(HomeReach {
            listen,
            listed: stated,
            reach: Reach::OtherMachines
        })
    );
    node.shutdown().await?;
    drop(node);

    state_reach(&home.data, home.identity.did(), StatedReach::default())?;
    assert_eq!(listed(&home)?, [listen]);
    assert_eq!(announced(&home)?, (listen, None));
    Ok(())
}
