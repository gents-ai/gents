use std::sync::Arc;
use std::time::Duration;

use acp::{DocumentPermission, Identity};
use defra_node::Node;
use gents_protocol::schemas::{BuiltInPolicy, HomePolicyIds};
use gents_store::test_support::{found_on_node, transport::wait_for_listen_addr};

use super::{serving, Answer, Ask, RemoteDevice};
use crate::autoswitch::{leave, Moved};
use crate::pairing::tests::{request, Paired};
use crate::test_support::shared_home::{
    account_access, account_key, free_listen, node_identity, DeviceHome,
};
use crate::{pair_device, recorded_devices, DevicePeer, HomeDesk};

async fn reads(node: &Node, reader: &identity::Did, doc: &str) -> anyhow::Result<bool> {
    Ok(node
        .document_acp()
        .check_doc_access(
            &Identity::Authenticated(reader.clone()),
            DocumentPermission::Read,
            HomePolicyIds::embedded_vera_transport_v2().id(BuiltInPolicy::Household),
            "nodes",
            doc,
        )
        .await?)
}

fn desk(home: &DeviceHome, node: &Arc<Node>) -> anyhow::Result<Arc<HomeDesk>> {
    let desk = Arc::new(HomeDesk::open(&home.data, &home.key)?.unwrap());
    desk.attach(node);
    Ok(desk)
}

#[nuclei::test(threads = 4)]
async fn a_backup_learns_the_new_holder_and_observes_revocation() -> anyhow::Result<()> {
    let p = Paired::start().await?;
    let root = p._directory.path();
    let c = DeviceHome::new(root, "third", 41, node_identity(root, "third.key").await?).await?;
    let pairing = pair_device(
        &p.active_home.data,
        &p.active,
        &p.owner,
        &request(c.identity.did(), Some(free_listen()?)),
    )
    .await?;
    let key = pairing.device_key();
    c.create_paired(pairing).await?;
    let (third, url) = c.serve().await?;
    p.lists(&p.backup, &key).await;
    p.enrolls_backup(&c, &third).await?;
    let a = desk(&p.active_home, &p.active)?;
    let b = desk(&p.backup_home, &p.backup)?;
    let holder = desk(&c, &third)?;
    let doc = recorded_devices(&p.active_home.data)?
        .into_iter()
        .find(|entry| entry.key == a.own_key())
        .unwrap()
        .node_document
        .unwrap();
    let reader = identity::Did::new(node_identity(root, "reader.key").await?.did())?;
    p.owner
        .add_actor_relationship("Node", &doc, "runtime_reader", &reader)
        .await?;
    for node in [&p.backup, &third] {
        found_on_node(node, "reader granted", async || {
            reads(node, &reader, &doc).await.ok().filter(|v| *v)
        })
        .await;
    }

    let first = serving(&root.join("alice"), a.clone()).await;
    let second = serving(&root.join("bob"), b.clone()).await;
    let last = serving(&root.join("carol"), holder.clone()).await;
    let address = wait_for_listen_addr(&last).await;
    let successor = RemoteDevice::new(&first, a.clone(), key.clone(), address.clone());
    let peers: Vec<Arc<dyn DevicePeer>> = vec![Arc::new(successor)];
    assert_eq!(
        leave(&p.active_home.data, &p.active, &peers, None).await?,
        Moved::To(key.clone())
    );
    first.shutdown().await?;
    p.active.shutdown().await?;

    let (account, _) = account_key(root, "account.key").await?;
    let owner = account_access(&url, &account, &third)?;
    owner
        .delete_actor_relationship("Node", &doc, "runtime_reader", &reader)
        .await?;
    assert!(!reads(&third, &reader, &doc).await?);
    assert!(recorded_devices(&p.backup_home.data)?
        .iter()
        .all(|entry| entry.key != key));
    let to_backup = RemoteDevice::new(
        &last,
        holder.clone(),
        b.own_key(),
        wait_for_listen_addr(&second).await,
    );
    let response = to_backup
        .ask(Ask::RefreshAddress {
            address,
            vera_address: holder.own_vera_address().await?,
        })
        .await?;
    assert!(
        matches!(response, Answer::RefreshedAddress { .. }),
        "{response:?}"
    );
    let backup = p.backup.embedded_vera().unwrap();
    let successor = third.embedded_vera().unwrap();
    assert!(backup.term().await? < successor.term().await?);
    let routes = b.listed_peers_with_addresses().await?;
    assert!(routes.iter().any(|d| d.key == key));
    assert!(!routes.iter().any(|d| d.key == a.own_key()));
    use gents_store::local::document_acp::{recorded_deployment, update_deployment, PendingSwitch};
    let before = recorded_deployment(&p.backup_home.data)?.unwrap();
    let term = successor.term_certificate().await?.unwrap();
    let mut invalid = term.clone();
    invalid.devices.clear();
    invalid.approvals.clear();
    assert!(
        crate::switch::catch_up(&p.backup_home.data, &p.backup, true, &key, invalid)
            .await
            .is_err()
    );
    assert!(recorded_deployment(&p.backup_home.data)?
        .unwrap()
        .pending
        .is_none());
    let observed = crate::runtime::try_takeover(&second, Duration::ZERO, &b).await?;
    let deployment =
        gents_store::local::document_acp::recorded_deployment(&p.backup_home.data)?.unwrap();
    use gents_store::local::document_acp::{SharedDevice, VeraConnection};
    let VeraConnection::Shared {
        device: SharedDevice::Backup { active },
        ..
    } = deployment.connection
    else {
        panic!("expected a backup after catching up");
    };
    assert_eq!(Some(active), holder.own_vera_address().await?);
    assert!(deployment.pending.is_none());
    assert_eq!(observed, Moved::Stayed);
    assert_eq!(
        p.backup.embedded_vera().unwrap().term().await?,
        third.embedded_vera().unwrap().term().await?
    );
    assert!(!p.backup.embedded_vera().unwrap().is_active().await);
    found_on_node(&p.backup, "revocation verified", async || {
        reads(&p.backup, &reader, &doc).await.ok().filter(|v| !*v)
    })
    .await;
    second.shutdown().await?;
    last.shutdown().await?;
    p.backup.shutdown().await?;
    drop(p.backup);
    // Recreate the durable boundary after Vera installed the certificate but
    // before the deployment record finished. Nothing else on disk is rewound.
    update_deployment(&p.backup_home.data, |record| {
        record.connection = before.connection;
        record.devices = before.devices;
        record.pending = Some(PendingSwitch::Backup {
            holder: key,
            active,
        });
        Ok(Some(()))
    })?;
    let (restarted, _) = p.backup_home.serve().await?;
    let settled = recorded_deployment(&p.backup_home.data)?.unwrap();
    assert!(settled.pending.is_none());
    assert!(matches!(settled.connection, VeraConnection::Shared {
        device: SharedDevice::Backup { active: address }, ..
    } if address == active));
    assert!(!reads(&restarted, &reader, &doc).await?);
    restarted.shutdown().await?;
    third.shutdown().await?;
    Ok(())
}
