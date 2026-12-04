use std::sync::Arc;
use std::time::Duration;

use gents_p2p::device_channel::RemoteDevice;
use gents_store::local::document_acp::{DevicePeer, DocumentAcpError, HomeDesk, Moved};
use gents_store::local::storage_backend::drive_unsendable;
use tokio::{runtime::Handle, sync::watch, task::JoinHandle};

pub async fn hand_over_on_leave(node: &Arc<defra_node::Node>) -> Result<Moved, DocumentAcpError> {
    let Some(desk) = gents_store::node_extension::attached::<HomeDesk>(node) else {
        return Ok(Moved::Stayed);
    };
    if !desk.standing().await?.active {
        return Ok(Moved::Stayed);
    }
    let devices = desk.listed_peers_with_addresses().await?;
    let peers = devices
        .into_iter()
        .filter_map(|device| {
            let address = device.peer_address?;
            Some(
                Arc::new(RemoteDevice::new(node, desk.clone(), device.key, address))
                    as Arc<dyn DevicePeer>,
            )
        })
        .collect::<Vec<_>>();
    desk.leave(&peers).await
}

pub fn watch_demotions(
    executor: &Handle,
    node: &Arc<defra_node::Node>,
    shutdown: watch::Receiver<bool>,
) -> Option<JoinHandle<()>> {
    let desk = gents_store::node_extension::attached::<HomeDesk>(node)?;
    let node = node.clone();
    let driver = executor.clone();
    Some(executor.spawn(async move {
        let result = drive_unsendable(&driver, || follow_demotions(node, desk, shutdown)).await;
        if let Err(error) = result {
            tracing::warn!(%error, "the shared home demotion watcher stopped");
        }
    }))
}

async fn follow_demotions(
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
    loop {
        let certificate = tokio::select! {
            biased;
            _ = shutdown.wait_for(|stopping| *stopping) => return,
            certificate = hosted.demoted() => certificate,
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
