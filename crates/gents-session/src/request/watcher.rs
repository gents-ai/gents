use rapidhash::{HashMapExt, HashSetExt, RapidHashMap, RapidHashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use defra_node::Node as EmbeddedNode;

use crate::request::event_delivery::{EventDeliveryRuntimeContract, EventDeliverySourceContract};
use gents_protocol::row::AgentRequest;
use gents_store::subscription_source::UpdateSubscriptionSource;

pub mod cooldown;
mod query;
#[cfg(test)]
mod tests;

pub(crate) use cooldown::GOSSIP_FALLBACK_POLL;
use cooldown::{
    earliest_cooldown_remaining, prune_processed_requests, release_unblocked_session_cooldowns,
    take_next_eligible_pending_request, PROCESSED_REQUEST_COOLDOWN,
};
pub use query::{agent_request_from_mutation_response, PendingRequestScan, WatcherScanError};

pub trait Watcher: Send + Sync {
    fn set_agent_identities(
        &mut self,
        _agents: Vec<Arc<dyn gents_store::identity::NodeIdentity>>,
    ) -> Result<()> {
        Ok(())
    }

    fn retains_agent(&self, _agent_did: &str) -> bool {
        true
    }

    fn next_request(
        &mut self,
    ) -> impl std::future::Future<Output = Option<Result<AgentRequest>>> + Send;
}

pub struct DefraWatcher {
    node: Arc<EmbeddedNode>,
    node_did: String,
    subscription: gents_store::subscription_source::ChangeSubscription,
    processed_request_ids: cooldown::ProcessedRequests,
    blocked_sessions: RapidHashSet<String>,
    agents: Vec<Arc<dyn gents_store::identity::NodeIdentity>>,
    scan_failed: bool,
    backend_health: Option<gents_inference::backends::health::BackendHealthMap>,
    backend_observations: Option<nuclei::sync::watch::Receiver<()>>,
    has_parked: std::sync::atomic::AtomicBool,
    parked_wait_ms: std::sync::atomic::AtomicU64,
    last_delegated_recovery: std::sync::Mutex<Option<nuclei::time::Instant>>,
    fallback: Duration,
    #[cfg(any(test, feature = "test-fixtures"))]
    scans: nuclei::sync::watch::Sender<u64>,
    #[cfg(any(test, feature = "test-fixtures"))]
    scan_gate: Option<nuclei::sync::Mutex<Option<ScanGate>>>,
}

/// A point a fixture can hold one scan at, between its concurrent per-Agent
/// reads and the merge: a test writes a row there to prove the scan was taken
/// at that instant rather than relying on timing. `reached` keeps a permit, so
/// a test may observe it after the fact.
#[cfg(any(test, feature = "test-fixtures"))]
#[derive(Clone)]
pub struct ScanGate {
    pub reached: Arc<nuclei::sync::Notify>,
    pub release: Arc<nuclei::sync::Notify>,
}

#[cfg(any(test, feature = "test-fixtures"))]
impl Default for ScanGate {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(any(test, feature = "test-fixtures"))]
impl ScanGate {
    pub fn new() -> Self {
        Self {
            reached: Arc::new(nuclei::sync::Notify::new()),
            release: Arc::new(nuclei::sync::Notify::new()),
        }
    }
}

impl DefraWatcher {
    pub fn new(node: Arc<EmbeddedNode>, node_did: &str) -> Result<Self> {
        Self::with_subscription_source(node.clone(), node, node_did)
    }

    pub fn with_subscription_source(
        subs: Arc<dyn UpdateSubscriptionSource>,
        node: Arc<EmbeddedNode>,
        node_did: &str,
    ) -> Result<Self> {
        let subscription = subs.subscribe_changes(
            gents_store::subscription_source::collection_ids(&node, ["AgentRequest"])?,
        );
        Ok(Self {
            node,
            node_did: node_did.to_string(),
            subscription,
            processed_request_ids: RapidHashMap::new(),
            blocked_sessions: RapidHashSet::new(),
            agents: Vec::new(),
            scan_failed: false,
            backend_health: None,
            backend_observations: None,
            has_parked: std::sync::atomic::AtomicBool::new(false),
            parked_wait_ms: std::sync::atomic::AtomicU64::new(
                GOSSIP_FALLBACK_POLL.as_millis() as u64
            ),
            last_delegated_recovery: std::sync::Mutex::new(None),
            fallback: GOSSIP_FALLBACK_POLL,
            #[cfg(any(test, feature = "test-fixtures"))]
            scans: nuclei::sync::watch::Sender::new(0),
            #[cfg(any(test, feature = "test-fixtures"))]
            scan_gate: None,
        })
    }

    pub fn for_agents(
        node: Arc<EmbeddedNode>,
        node_did: &str,
        agents: Vec<Arc<dyn gents_store::identity::NodeIdentity>>,
    ) -> Result<Self> {
        let mut watcher = Self::new(node, node_did)?;
        watcher.set_agent_identities(agents)?;
        Ok(watcher)
    }

    /// A watcher whose fallback rescan is `fallback` apart, so a fixture can
    /// put it out of reach and see what the change events alone deliver.
    #[cfg(any(test, feature = "test-fixtures"))]
    pub fn with_fallback(mut self, fallback: Duration) -> Self {
        self.fallback = fallback;
        self
    }

    /// Hold each scan after its per-Agent reads, so a fixture can insert a row
    /// at that exact point.
    #[cfg(any(test, feature = "test-fixtures"))]
    pub fn with_scan_gate(mut self, gate: ScanGate) -> Self {
        self.scan_gate = Some(nuclei::sync::Mutex::new(Some(gate)));
        self
    }

    /// How many scans the watcher has finished.
    #[cfg(any(test, feature = "test-fixtures"))]
    pub fn scans(&self) -> nuclei::sync::watch::Receiver<u64> {
        self.scans.subscribe()
    }

    pub fn with_backend_health(
        mut self,
        health: gents_inference::backends::health::BackendHealthMap,
    ) -> Self {
        self.backend_observations = Some(health.subscribe_observations());
        self.backend_health = Some(health);
        self
    }
}

impl EventDeliveryRuntimeContract for DefraWatcher {
    const EVENT_DELIVERY_CONTRACT: EventDeliverySourceContract = EventDeliverySourceContract {
        name: "Watcher",
        dedupe_policy: "ttl_cooldown",
        rescan_bounded_by: 1,
        deviation: None,
    };
}

pub(crate) async fn wait_for_request_change(
    subscription: &mut gents_store::subscription_source::ChangeSubscription,
) -> Result<Option<events::DocumentChangeBatch>, nuclei::time::error::Elapsed> {
    wait_for_change_within(subscription, GOSSIP_FALLBACK_POLL).await
}

async fn wait_for_change_within(
    subscription: &mut gents_store::subscription_source::ChangeSubscription,
    fallback: Duration,
) -> Result<Option<events::DocumentChangeBatch>, nuclei::time::error::Elapsed> {
    nuclei::time::timeout(fallback, subscription.recv()).await
}

pub(crate) async fn wait_for_change_or_resubscribe<F>(
    subscription: &mut gents_store::subscription_source::ChangeSubscription,
    reopen: F,
) -> anyhow::Result<()>
where
    F: FnOnce() -> anyhow::Result<gents_store::subscription_source::ChangeSubscription>,
{
    if matches!(wait_for_request_change(subscription).await, Ok(None)) {
        nuclei::time::sleep(GOSSIP_FALLBACK_POLL).await;
        *subscription = reopen()?;
    }
    Ok(())
}

impl Watcher for DefraWatcher {
    fn set_agent_identities(
        &mut self,
        mut agents: Vec<Arc<dyn gents_store::identity::NodeIdentity>>,
    ) -> Result<()> {
        for agent in &agents {
            gents_store::config_client::ensure_runtime_path_actor(
                &self.node,
                &self.node_did,
                gents_store::config_client::RuntimePath::RequestWatch,
                Some(agent.did()),
            )?;
            identity::Did::new(agent.did())?;
        }
        agents.sort_by(|a, b| a.did().cmp(b.did()));
        agents.dedup_by(|a, b| a.did() == b.did());
        let unchanged = self.agents.len() == agents.len()
            && self
                .agents
                .iter()
                .zip(&agents)
                .all(|(a, b)| a.did() == b.did());
        if !unchanged {
            self.scan_failed = false;
            *self
                .last_delegated_recovery
                .lock()
                .expect("delegated recovery lock poisoned") = None;
        }
        self.agents = agents;
        Ok(())
    }

    fn retains_agent(&self, agent_did: &str) -> bool {
        self.agents.iter().any(|agent| agent.did() == agent_did)
    }

    async fn next_request(&mut self) -> Option<Result<AgentRequest>> {
        loop {
            if self.scan_failed {
                match wait_for_change_within(&mut self.subscription, self.fallback).await {
                    Ok(None) => return None,
                    Ok(Some(_)) | Err(_) => self.scan_failed = false,
                }
            }
            let now = Instant::now();
            prune_processed_requests(&mut self.processed_request_ids, now);

            let scan = self.scan_pending_requests().await;
            #[cfg(any(test, feature = "test-fixtures"))]
            self.scans.send_modify(|scans| *scans += 1);
            let cooldown_wait = match scan {
                Ok(scan) => {
                    let needs_rescan = scan.needs_rescan();
                    let PendingRequestScan {
                        requests,
                        failures,
                        blocked_sessions,
                        ..
                    } = scan;
                    release_unblocked_session_cooldowns(
                        &mut self.processed_request_ids,
                        &self.blocked_sessions,
                        &blocked_sessions,
                    );
                    self.blocked_sessions = blocked_sessions;
                    let pending_count = requests.len();
                    let next_cooldown =
                        earliest_cooldown_remaining(&self.processed_request_ids, &requests, now);
                    if let Some(request) = take_next_eligible_pending_request(
                        &mut self.processed_request_ids,
                        requests,
                        now,
                    ) {
                        return Some(Ok(request));
                    }
                    if let (true, Some(failure)) = (needs_rescan, failures.into_iter().next()) {
                        self.scan_failed = true;
                        return Some(Err(failure.into()));
                    }

                    if pending_count > 0 {
                        tracing::debug!(
                            pending_count,
                            cooldown_secs = PROCESSED_REQUEST_COOLDOWN.as_secs(),
                            "all pending requests are cooling down"
                        );
                        next_cooldown
                    } else {
                        None
                    }
                }
                Err(e) => {
                    self.scan_failed = true;
                    return Some(Err(e));
                }
            };

            let watch_health = self.has_parked.load(std::sync::atomic::Ordering::Relaxed);
            let parked_wait = Duration::from_millis(
                self.parked_wait_ms
                    .load(std::sync::atomic::Ordering::Relaxed),
            );
            let wait_budget = cooldown_wait
                .map(|remaining| self.fallback.min(remaining.max(Duration::from_millis(1))))
                .unwrap_or(self.fallback);
            let batch = match nuclei::select! {
                result = wait_for_change_within(&mut self.subscription, wait_budget) => result,
                _ = nuclei::time::sleep(parked_wait), if watch_health => continue,
                result = async {
                    match self.backend_observations.as_mut() {
                        Some(observations) if watch_health => observations.changed().await,
                        _ => std::future::pending().await,
                    }
                } => {
                    if result.is_err() {
                        self.backend_observations = None;
                    }
                    continue;
                }
            } {
                Ok(Some(batch)) => batch,
                Ok(None) => return None,
                Err(_timeout) => {
                    tracing::trace!("gossip quiet, polling for pending requests");
                    continue;
                }
            };

            if gents_store::subscription_source::overflowed(&batch) {
                *self
                    .last_delegated_recovery
                    .lock()
                    .expect("delegated recovery lock poisoned") = None;
                tracing::warn!(
                    updates = batch.updates,
                    "request watcher document-change capacity exceeded; durable queue scan remains authoritative"
                );
            } else {
                tracing::trace!(
                    updates = batch.updates,
                    changed_documents = batch.changes.len(),
                    "coalesced DefraDB document changes into one request wakeup"
                );
            }

            continue;
        }
    }
}
