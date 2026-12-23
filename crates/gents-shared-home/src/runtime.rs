use std::sync::Arc;
use std::time::Duration;

use crate::device_channel::{announce_peer_address, RemoteDevice};
use crate::{DevicePeer, DocumentAcpError, HomeDesk, Moved};
use nuclei::sync::watch;

#[cfg(target_os = "linux")]
mod logind_sleep;
#[cfg(target_os = "macos")]
mod macos_sleep;

/// The longest a hand-over before sleep may take. The system allows more
/// (IOKit 30 seconds, logind its `InhibitDelayMaxUSec`); the rest stays with
/// the system.
#[cfg(any(target_os = "macos", target_os = "linux"))]
const SLEEP_ALLOWANCE: Duration = Duration::from_secs(5);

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

/// [`hand_over_on_leave`] bounded by `budget` so sleep and graceful shutdown
/// never block indefinitely waiting on unreachable peers; any certificate
/// already issued before the budget expires is durably journaled for
/// redelivery on restart.
pub async fn hand_over_on_leave_bounded(
    node: &Arc<defra_node::Node>,
    budget: Duration,
) -> Result<Moved, DocumentAcpError> {
    let Some(desk) = gents_store::node_extension::attached::<HomeDesk>(node) else {
        return Ok(Moved::Stayed);
    };
    let deadline = nuclei::time::Instant::now() + budget;
    let standing = match nuclei::time::timeout_at(deadline, desk.standing()).await {
        Ok(result) => result?,
        Err(_) => {
            tracing::warn!(
                budget_secs = budget.as_secs(),
                "shared home handover timed out while checking standing"
            );
            return Ok(Moved::Stayed);
        }
    };
    if !standing.active {
        return Ok(Moved::Stayed);
    }
    let peers = match nuclei::time::timeout_at(deadline, device_peers(node, &desk)).await {
        Ok(result) => result?,
        Err(_) => {
            tracing::warn!(
                budget_secs = budget.as_secs(),
                "shared home handover timed out while reading peers"
            );
            return Ok(Moved::Stayed);
        }
    };
    let remaining = deadline.saturating_duration_since(nuclei::time::Instant::now());
    if remaining.is_zero() {
        return Ok(Moved::Stayed);
    }
    desk.leave_bounded(&peers, Some(remaining)).await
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

pub(crate) async fn try_takeover(
    node: &Arc<defra_node::Node>,
    freshness: Duration,
    desk: &Arc<HomeDesk>,
) -> Result<Moved, DocumentAcpError> {
    let active_key = desk.active_peer_key().await?;
    let mut peers = device_peers(node, desk).await?;
    let active = peers
        .iter()
        .position(|peer| Some(peer.key()) == active_key.as_deref())
        .map(|i| peers.swap_remove(i));
    desk.probe_for_switch(active.as_deref(), &peers, freshness)
        .await
}

pub fn watch_device_switches(
    edge: &edge::Edge,
    node: &Arc<defra_node::Node>,
    shutdown: watch::Receiver<bool>,
) -> Option<edge::Task<()>> {
    let desk = gents_store::node_extension::attached::<HomeDesk>(node)?;
    let node = node.clone();
    let driver = edge.clone();
    Some(
        edge.spawn(async move {
            #[cfg(target_os = "macos")]
            let sleep = macos_sleep::watch(node.clone(), shutdown.clone());
            #[cfg(target_os = "linux")]
            let sleep = logind_sleep::watch(node.clone(), shutdown.clone());
            let switches = async {
                let result = driver
                    .spawn_pinned(move || async move {
                        nuclei::join!(
                            announce_peer_address(&node, &desk, shutdown.clone()),
                            watch_switches(node.clone(), desk.clone(), shutdown),
                        );
                    })
                    .within(Duration::MAX)
                    .await;
                if let Err(error) = result {
                    tracing::warn!(%error, "the shared home device watcher stopped");
                }
            };
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            nuclei::join!(switches, sleep);
            #[cfg(not(any(target_os = "macos", target_os = "linux")))]
            switches.await;
        })
        .within(Duration::MAX),
    )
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
    desk.report_pending_discarded().await;
    let mut followed = None;
    let mut reported = None;
    let mut probe = nuclei::time::interval(Duration::from_secs(5));
    probe.set_missed_tick_behavior(nuclei::time::MissedTickBehavior::Skip);
    loop {
        if *shutdown.borrow() {
            return;
        }
        enum Event<D, C> {
            Shutdown,
            Demoted(Option<D>),
            Contested(Option<C>),
            Probe,
        }
        // Keep `demoted()`, `contested()` and `probe.tick()` fair so a repeated
        // demotion signal never starves takeover probes or handover redelivery.
        let event = nuclei::select! {
            _ = shutdown.wait_for(|stopping| *stopping) => Event::Shutdown,
            certificate = hosted.demoted() => Event::Demoted(certificate),
            contest = hosted.contested() => Event::Contested(contest),
            _ = probe.tick() => Event::Probe,
        };
        match event {
            Event::Shutdown | Event::Demoted(None) | Event::Contested(None) => return,
            Event::Contested(Some(contest)) => {
                tracing::error!(
                    ?contest,
                    "another device answered as active for this shared home without a settling term certificate"
                );
                nuclei::select! {
                    _ = shutdown.wait_for(|stopping| *stopping) => return,
                    _ = nuclei::time::sleep(RETRY_DELAY) => {}
                }
            }
            Event::Probe => {
                desk.report_pending_discarded().await;
                if let Ok(peers) = device_peers(&node, &desk).await {
                    if let Err(error) = desk.redeliver_pending_handover(&peers).await {
                        tracing::debug!(%error, "pending handover redelivery did not settle");
                    }
                }
                match try_takeover(
                    &node,
                    vera_node::EmbeddedConfig::HEARTBEAT.saturating_mul(3),
                    &desk,
                )
                .await
                {
                    Ok(Moved::To(_)) => tracing::info!("this device took over the shared home"),
                    Ok(Moved::Stayed) => {}
                    Err(error) => tracing::debug!(%error, "shared home takeover did not settle"),
                }
            }
            Event::Demoted(Some(certificate)) => {
                let certificate = vera_embedded::TermAuthorization::from(certificate);
                let term = certificate.change().term;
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
                nuclei::select! {
                    _ = shutdown.wait_for(|stopping| *stopping) => return,
                    _ = nuclei::time::sleep(RETRY_DELAY) => {}
                }
            }
        }
    }
}
