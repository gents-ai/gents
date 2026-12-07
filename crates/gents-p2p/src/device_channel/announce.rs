use std::sync::Arc;
use std::time::Duration;

use gents_store::local::document_acp::HomeDesk;
use rapidhash::RapidHashSet;
use tokio::sync::watch;

use super::{Answer, Ask, RemoteDevice};

pub async fn announce_peer_address(
    node: &Arc<defra_node::Node>,
    desk: &Arc<HomeDesk>,
    mut shutdown: watch::Receiver<bool>,
) {
    tokio::select! {
        biased;
        _ = shutdown.wait_for(|stopping| *stopping) => {}
        () = announce(node, desk) => {}
    }
}

async fn announce(node: &Arc<defra_node::Node>, desk: &Arc<HomeDesk>) {
    let Some(transport) = crate::node_access::operations(node) else {
        return;
    };
    let mut interval = tokio::time::interval(Duration::from_secs(5));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut current = None;
    let mut confirmed = RapidHashSet::default();
    loop {
        interval.tick().await;
        let Ok(Ok(Some(address))) =
            tokio::time::timeout(Duration::from_secs(5), transport.shareable_address()).await
        else {
            continue;
        };
        let vera_address = desk.own_vera_address().await.ok().flatten();
        let announced = (address.clone(), vera_address);
        if current.as_ref() != Some(&announced) {
            confirmed.clear();
            current = Some(announced);
        }
        let Ok(peers) = desk.listed_peers_with_addresses().await else {
            continue;
        };
        let updates = peers.into_iter().filter_map(|peer| {
            let destination = peer
                .peer_address
                .filter(|_| !confirmed.contains(&peer.key))?;
            let remote = RemoteDevice::new(node, desk.clone(), peer.key.clone(), destination);
            let ask = Ask::RefreshAddress {
                address: address.clone(),
                vera_address,
            };
            Some(async move {
                let answer = tokio::time::timeout(Duration::from_secs(3), remote.ask(ask)).await;
                matches!(answer, Ok(Ok(Answer::RefreshedAddress))).then_some(peer.key)
            })
        });
        let acknowledgments = futures::future::join_all(updates).await;
        confirmed.extend(acknowledgments.into_iter().flatten());
    }
}
