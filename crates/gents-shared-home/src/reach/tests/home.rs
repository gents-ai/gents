//! A shared home keeps the port its node bound, waits for it when a program
//! holds it and a backup dials it, takes another when nobody does, and
//! announces the address its host states instead.

use std::net::SocketAddr;

use gents_store::identity::NodeIdentity;
use gents_store::local::backend_protection::BackendProtectionError;
use gents_store::local::document_acp::{
    embedded_vera, recorded_deployment, vera_config_for_serve, DevicePart, DocumentAcpError,
    HomeDevice,
};

use crate::pairing::tests::request;
use crate::test_support::shared_home::{
    account_access, account_key, free_listen, node_identity, DeviceHome,
};
use crate::{
    home_reach, list_device, pair_device, recorded_devices, state_reach, HomeReach, Reach,
    StatedReach,
};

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

#[nuclei::test(threads = 2)]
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

#[nuclei::test(threads = 2)]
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

#[nuclei::test(threads = 2)]
async fn a_joining_device_whose_requested_port_is_held_takes_another_and_keeps_it(
) -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let (account, _) = account_key(directory.path(), "account.key").await?;
    let active_home = DeviceHome::new(
        directory.path(),
        "active",
        45,
        node_identity(directory.path(), "active.key").await?,
    )
    .await?;
    active_home.create_active(&account).await?;
    let (active, url) = active_home.serve().await?;
    let owner = account_access(&url, &account, &active)?;
    let joining_home = DeviceHome::new(
        directory.path(),
        "joining",
        47,
        node_identity(directory.path(), "joining.key").await?,
    )
    .await?;

    let held = std::net::TcpListener::bind("127.0.0.1:0")?;
    let requested = held.local_addr()?;
    let joining = request(joining_home.identity.did(), Some(requested));
    let pairing = pair_device(&active_home.data, &active, &owner, &joining).await?;
    joining_home.create_paired(pairing).await?;

    let moved = joining_home.listen()?;
    assert!(
        moved.ip().is_loopback() && moved.port() != 0 && moved.port() != requested.port(),
        "{moved} beside {requested}"
    );
    let own = recorded_devices(&joining_home.data)?
        .into_iter()
        .find(|device| device.node == joining_home.identity.did())
        .expect("the home lists its own device");
    assert_eq!(
        own.address, moved,
        "the home lists its device where its node listens"
    );
    drop(held);
    let identity: std::sync::Arc<dyn NodeIdentity> = joining_home.identity.clone();
    assert_eq!(
        vera_config_for_serve(
            &joining_home.data,
            &joining_home.key,
            &identity,
            crate::lifecycle().as_ref(),
        )?
        .listen,
        moved,
        "the home asks for the port it took once the requested one is free"
    );

    let (backup, _) = joining_home.serve().await?;
    assert!(
        backup.embedded_vera_consensus_addr().is_some(),
        "the home opens with the device key its refused start was given"
    );
    backup.shutdown().await?;
    active.shutdown().await?;
    Ok(())
}

#[nuclei::test(threads = 2)]
async fn an_active_device_that_lists_a_backup_waits_for_its_held_port() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let home = active_home(directory.path(), 43).await?;
    let listen = home.listen()?;
    let backup = vera_embedded::DeviceKey::generate()?;
    list_device(
        &home.data,
        HomeDevice {
            key: embedded_vera::transport_key(&backup),
            address: free_listen()?,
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

#[nuclei::test(threads = 2)]
async fn a_stated_address_is_announced_and_listed_instead_of_the_listener() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let home = active_home(directory.path(), 41).await?;
    let listen = home.listen()?;
    let stated: SocketAddr = "192.0.2.7:7400".parse()?;
    let announced = |home: &DeviceHome| -> anyhow::Result<_> {
        let identity: std::sync::Arc<dyn NodeIdentity> = home.identity.clone();
        let config = vera_config_for_serve(
            &home.data,
            &home.key,
            &identity,
            crate::lifecycle().as_ref(),
        )?;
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
