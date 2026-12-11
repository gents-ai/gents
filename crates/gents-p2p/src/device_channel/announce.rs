use std::sync::Arc;
use std::time::Duration;

use gents_store::local::document_acp::HomeDesk;
use nuclei::sync::watch;
use rapidhash::RapidHashSet;

use super::desk::same_peer;
use super::{Answer, Ask, RemoteDevice};

/// Every this many announcements a device asks again the devices that
/// confirmed its address, for the addresses they hold of the others: two
/// devices that both moved find each other through a device both reach.
const RELAY_EVERY: u32 = 12;

pub async fn announce_peer_address(
    node: &Arc<defra_node::Node>,
    desk: &Arc<HomeDesk>,
    mut shutdown: watch::Receiver<bool>,
) {
    nuclei::select! {
        biased;
        _ = shutdown.wait_for(|stopping| *stopping) => {}
        () = announce(node, desk) => {}
    }
}

async fn announce(node: &Arc<defra_node::Node>, desk: &Arc<HomeDesk>) {
    let Some(transport) = gents_store::node_access::operations(node) else {
        return;
    };
    let mut interval = nuclei::time::interval(Duration::from_secs(5));
    interval.set_missed_tick_behavior(nuclei::time::MissedTickBehavior::Skip);
    let mut current = None;
    let mut confirmed = RapidHashSet::default();
    let mut ticks = 0_u32;
    loop {
        interval.tick().await;
        ticks = ticks.wrapping_add(1);
        if ticks.is_multiple_of(RELAY_EVERY) {
            confirmed.clear();
        }
        let Ok(Ok(Some(address))) =
            nuclei::time::timeout(Duration::from_secs(5), transport.shareable_address()).await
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
                let answer = nuclei::time::timeout(Duration::from_secs(3), remote.ask(ask)).await;
                let Ok(Ok(Answer::RefreshedAddress { book })) = answer else {
                    return None;
                };
                Some((peer.key, book))
            })
        });
        let acknowledgments = futures::future::join_all(updates).await;
        for (key, book) in acknowledgments.into_iter().flatten() {
            if let Err(error) = desk.take_relayed_addresses(book, same_peer).await {
                tracing::debug!(%error, "addresses another device of the home relayed were not kept");
            }
            confirmed.insert(key);
        }
    }
}
