use std::sync::Arc;
use std::time::Duration;

use gents_p2p::device_channel::{announce_peer_address, RemoteDevice};
use gents_store::local::document_acp::{DevicePeer, DocumentAcpError, HomeDesk, Moved};
use gents_store::local::storage_backend::drive_unsendable;
use tokio::{runtime::Handle, sync::watch, task::JoinHandle};

#[cfg(target_os = "macos")]
mod macos_sleep;

pub async fn hand_over_on_leave(node: &Arc<defra_node::Node>) -> Result<Moved, DocumentAcpError> {
    let Some(desk) = gents_store::node_extension::attached::<HomeDesk>(node) else {
        return Ok(Moved::Stayed);
    };
    if !desk.standing().await?.active {
        return Ok(Moved::Stayed);
    }
    let peers = device_peers(node, &desk).await?;
    desk.leave(&peers).await
}

async fn device_peers(
    node: &Arc<defra_node::Node>,
    desk: &Arc<HomeDesk>,
) -> Result<Vec<Arc<dyn DevicePeer>>, DocumentAcpError> {
    Ok(desk
        .listed_peers_with_addresses()
        .await?
        .into_iter()
        .filter_map(|device| {
            let address = device.peer_address?;
            Some(
                Arc::new(RemoteDevice::new(node, desk.clone(), device.key, address))
                    as Arc<dyn DevicePeer>,
            )
        })
        .collect())
}

async fn try_takeover(
    node: &Arc<defra_node::Node>,
    desk: &Arc<HomeDesk>,
) -> Result<Moved, DocumentAcpError> {
    let Some(active_key) = desk.active_peer_key().await? else {
        return Ok(Moved::Stayed);
    };
    let mut peers = device_peers(node, desk).await?;
    let Some(active) = peers.iter().position(|peer| peer.key() == active_key) else {
        return Ok(Moved::Stayed);
    };
    let active = peers.swap_remove(active);
    desk.take_over_if_active_gone(active.as_ref(), &peers).await
}

pub fn watch_device_switches(
    executor: &Handle,
    node: &Arc<defra_node::Node>,
    shutdown: watch::Receiver<bool>,
) -> Option<JoinHandle<()>> {
    let desk = gents_store::node_extension::attached::<HomeDesk>(node)?;
    let node = node.clone();
    let driver = executor.clone();
    Some(executor.spawn(async move {
        #[cfg(target_os = "macos")]
        let sleep = macos_sleep::watch(node.clone(), shutdown.clone());
        let switches = async {
            let result = drive_unsendable(&driver, || async move {
                tokio::join!(
                    announce_peer_address(&node, &desk, shutdown.clone()),
                    watch_switches(node.clone(), desk.clone(), shutdown),
                );
            })
            .await;
            if let Err(error) = result {
                tracing::warn!(%error, "the shared home device watcher stopped");
            }
        };
        #[cfg(target_os = "macos")]
        tokio::join!(switches, sleep);
        #[cfg(not(target_os = "macos"))]
        switches.await;
    }))
}

async fn watch_switches(
    node: Arc<defra_node::Node>,
    desk: Arc<HomeDesk>,
    mut shutdown: watch::Receiver<bool>,
) {
    const RETRY_DELAY: Duration = Duration::from_secs(2);
    let Some(hosted) = node.embedded_vera() else {
        return;
    };
    let mut followed = None;
    let mut reported = None;
    let mut probe = tokio::time::interval(Duration::from_secs(5));
    probe.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        let certificate = tokio::select! {
            biased;
            _ = shutdown.wait_for(|stopping| *stopping) => return,
            certificate = hosted.demoted() => certificate,
            _ = probe.tick() => {
                match try_takeover(&node, &desk).await {
                    Ok(Moved::To(_)) => tracing::info!("this device took over the shared home"),
                    Ok(Moved::Stayed) => {}
                    Err(error) => tracing::debug!(%error, "shared home takeover did not settle"),
                }
                continue;
            }
        };
        let Some(certificate) = certificate else {
            return;
        };
        let term = certificate.change.term;
        if followed.is_none_or(|seen| term > seen) {
            match desk.follow_demotion(certificate).await {
                Ok(()) => followed = Some(term),
                Err(error) if reported != Some(term) => {
                    reported = Some(term);
                    tracing::warn!(term, %error, "could not follow the new active device");
                }
                Err(_) => {}
            }
        }
        tokio::select! {
            _ = shutdown.wait_for(|stopping| *stopping) => return,
            _ = tokio::time::sleep(RETRY_DELAY) => {}
        }
    }
}
