//! Single I/O owner for authenticated enrollment authority and its effects.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use anyhow::{Context, Result};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use defra_node::Node as EmbeddedNode;
use nuclei::sync::CancellationToken;
use nuclei::sync::{mpsc, oneshot, watch};
use rapidhash::RapidHashSet;

use gents_protocol::enrollment::EnrollmentAuthorizationFence;
use gents_store::identity::{EnrollmentAuthorizationLookup, NodeIdentity};

use super::enrollment_store::{EnrollmentProjection, GraphqlEnrollmentStore};
use super::intervals::P2pIntervals;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EnrollmentAuthorityState {
    Pending,
    Ready(Arc<EnrollmentProjection>),
    Failed(Arc<str>),
}

#[derive(Clone)]
pub struct EnrollmentAuthorityHandle {
    receiver: watch::Receiver<EnrollmentAuthorityState>,
    commands: mpsc::Sender<EnrollmentAuthorityCommand>,
}

enum EnrollmentAuthorityCommand {
    Authorization {
        member_did: String,
        member_peer: String,
        ack: oneshot::Sender<Result<Option<EnrollmentAuthorizationFence>>>,
    },
    MemberAdmission {
        member_did: String,
        ack: oneshot::Sender<Result<bool>>,
    },
    PeerAuthorization {
        member_peer: String,
        ack: oneshot::Sender<Result<Option<EnrollmentAuthorizationFence>>>,
    },
    MemberAuthorization {
        member_did: String,
        ack: oneshot::Sender<Result<Option<EnrollmentAuthorizationFence>>>,
    },
}

#[async_trait]
pub(crate) trait EnrollmentProjectionReader: Send + Sync {
    async fn load_authority_projection(&self) -> Result<EnrollmentProjection>;
}

#[async_trait]
impl EnrollmentProjectionReader for GraphqlEnrollmentStore {
    async fn load_authority_projection(&self) -> Result<EnrollmentProjection> {
        self.load_projection().await
    }
}

#[async_trait]
pub trait PeerAdmissionAuthority: Send + Sync {
    async fn fresh_member_authorized(&self, member_did: &str) -> Result<bool>;

    async fn fresh_member_authorized_for_agent(
        &self,
        member_did: &str,
        owner_node: &str,
    ) -> Result<bool>;
}

impl EnrollmentAuthorityHandle {
    pub fn current(&self) -> Result<Arc<EnrollmentProjection>> {
        match self.receiver.borrow().clone() {
            EnrollmentAuthorityState::Ready(projection) => Ok(projection),
            EnrollmentAuthorityState::Pending => {
                anyhow::bail!("enrollment authority has not completed its first projection")
            }
            EnrollmentAuthorityState::Failed(error) => {
                anyhow::bail!("enrollment authority projection failed: {error}")
            }
        }
    }

    pub(crate) fn subscribe_changes(&self) -> watch::Receiver<EnrollmentAuthorityState> {
        self.receiver.clone()
    }

    /// Reload the document set and return the exact current authorization
    /// generation for one member.
    pub async fn fresh_authorization(
        &self,
        member_did: &str,
        member_peer: &str,
    ) -> Result<Option<EnrollmentAuthorizationFence>> {
        let (ack, result) = oneshot::channel();
        self.commands
            .send(EnrollmentAuthorityCommand::Authorization {
                member_did: member_did.to_string(),
                member_peer: member_peer.to_string(),
                ack,
            })
            .await
            .context("enrollment authority owner stopped")?;
        result
            .await
            .context("enrollment authority owner dropped fresh authorization response")?
    }

    /// A long-running effect remains bound to its exact signed authorization.
    /// Watch observations also carry data-plane failures and can lag a fresh
    /// command, so a change wakes a signed-authority reload rather than revoking
    /// by itself. Expiry bounds even a reload whose owner stops responding.
    pub async fn authorization_lost(&self, expected: &EnrollmentAuthorizationFence) -> Result<()> {
        let mut changes = self.receiver.clone();
        let expires = chrono::DateTime::parse_from_rfc3339(&expected.authorization_expires_at)
            .context("enrollment authorization has an invalid expiry")?;
        let remaining = expires
            .signed_duration_since(Utc::now())
            .to_std()
            .unwrap_or_default();
        let expiry = nuclei::time::sleep(remaining);
        let mut expiry = std::pin::pin!(expiry);
        loop {
            let current = nuclei::select! {
                current = self.fresh_authorization(&expected.member_did, &expected.member_peer) => current?,
                _ = &mut expiry => return Ok(()),
            };
            if current.as_ref() != Some(expected) {
                return Ok(());
            }
            nuclei::select! {
                result = changes.changed() => result.context("enrollment authority owner stopped")?,
                _ = &mut expiry => return Ok(()),
            }
        }
    }

    /// Resolve one transport peer to its exact current generation; transport
    /// reconciliation has the peer identity before a trusted member DID, so
    /// the DID derives from the signed authority projection, not a desired row.
    pub async fn fresh_peer_authorization(
        &self,
        member_peer: &str,
    ) -> Result<Option<EnrollmentAuthorizationFence>> {
        let (ack, result) = oneshot::channel();
        self.commands
            .send(EnrollmentAuthorityCommand::PeerAuthorization {
                member_peer: member_peer.to_string(),
                ack,
            })
            .await
            .context("enrollment authority owner stopped")?;
        result
            .await
            .context("enrollment authority owner dropped fresh peer authorization response")?
    }

    /// Resolve an exact current generation for a signed request principal;
    /// duplicate active identities fail closed.
    pub async fn fresh_member_authorization(
        &self,
        member_did: &str,
    ) -> Result<Option<EnrollmentAuthorizationFence>> {
        let (ack, result) = oneshot::channel();
        self.commands
            .send(EnrollmentAuthorityCommand::MemberAuthorization {
                member_did: member_did.to_string(),
                ack,
            })
            .await
            .context("enrollment authority owner stopped")?;
        result
            .await
            .context("enrollment authority owner dropped fresh member response")?
    }
}

#[async_trait]
impl EnrollmentAuthorizationLookup for EnrollmentAuthorityHandle {
    async fn fresh_member_authorization(
        &self,
        member_did: &str,
    ) -> std::result::Result<
        Option<EnrollmentAuthorizationFence>,
        gents_store::identity::EnrollmentAuthorityLookupError,
    > {
        self.fresh_member_authorization(member_did)
            .await
            .map_err(|error| {
                gents_store::identity::EnrollmentAuthorityLookupError::Unavailable(format!(
                    "{error:#}"
                ))
            })
    }
}

#[async_trait]
impl PeerAdmissionAuthority for EnrollmentAuthorityHandle {
    async fn fresh_member_authorized(&self, member_did: &str) -> Result<bool> {
        let (ack, result) = oneshot::channel();
        self.commands
            .send(EnrollmentAuthorityCommand::MemberAdmission {
                member_did: member_did.to_string(),
                ack,
            })
            .await
            .context("enrollment authority owner stopped")?;
        result
            .await
            .context("enrollment authority owner dropped peer admission response")?
    }

    async fn fresh_member_authorized_for_agent(
        &self,
        member_did: &str,
        owner_node: &str,
    ) -> Result<bool> {
        Ok(self
            .fresh_member_authorization(member_did)
            .await?
            .is_some_and(|authorization| authorization.owner_node == owner_node))
    }
}

pub struct EnrollmentAuthorityOwner {
    sender: watch::Sender<EnrollmentAuthorityState>,
    commands: mpsc::Receiver<EnrollmentAuthorityCommand>,
}

#[cfg(any(test, feature = "test-fixtures"))]
impl EnrollmentAuthorityOwner {
    pub(crate) async fn serve_next_command<R>(&mut self, reader: &R)
    where
        R: EnrollmentProjectionReader + Sync,
    {
        let command = self.commands.recv().await.expect("authority command");
        handle_authority_command(reader, &self.sender, command).await;
    }
}

pub fn enrollment_authority_channel() -> (EnrollmentAuthorityOwner, EnrollmentAuthorityHandle) {
    let (sender, receiver) = watch::channel(EnrollmentAuthorityState::Pending);
    let (commands, command_receiver) = mpsc::channel(32);
    (
        EnrollmentAuthorityOwner {
            sender,
            commands: command_receiver,
        },
        EnrollmentAuthorityHandle { receiver, commands },
    )
}

#[cfg(any(test, feature = "test-fixtures"))]
#[derive(Clone)]
pub struct TestEnrollmentAuthority {
    current: Arc<nuclei::sync::RwLock<Option<EnrollmentAuthorizationFence>>>,
}

#[cfg(any(test, feature = "test-fixtures"))]
impl TestEnrollmentAuthority {
    pub async fn replace(&self, value: Option<EnrollmentAuthorizationFence>) {
        *self.current.write().await = value;
    }
}

#[cfg(any(test, feature = "test-fixtures"))]
pub fn test_enrollment_authority(
    initial: Option<EnrollmentAuthorizationFence>,
) -> (TestEnrollmentAuthority, EnrollmentAuthorityHandle) {
    let (sender, receiver) = watch::channel(EnrollmentAuthorityState::Ready(Arc::new(
        EnrollmentProjection::default(),
    )));
    let (commands, mut command_receiver) = mpsc::channel(32);
    let current = Arc::new(nuclei::sync::RwLock::new(initial));
    let task_current = current.clone();
    nuclei::spawn(async move {
        while let Some(command) = command_receiver.recv().await {
            let current = task_current.read().await.clone();
            match command {
                EnrollmentAuthorityCommand::MemberAuthorization { member_did, ack } => {
                    let _ = ack.send(Ok(current.filter(|value| value.member_did == member_did)));
                }
                EnrollmentAuthorityCommand::Authorization {
                    member_did,
                    member_peer,
                    ack,
                } => {
                    let _ = ack.send(Ok(current.filter(|value| {
                        value.member_did == member_did && value.member_peer == member_peer
                    })));
                }
                EnrollmentAuthorityCommand::PeerAuthorization { member_peer, ack } => {
                    let _ = ack.send(Ok(current.filter(|value| value.member_peer == member_peer)));
                }
                EnrollmentAuthorityCommand::MemberAdmission { member_did, ack } => {
                    let _ = ack.send(Ok(
                        current.is_some_and(|value| value.member_did == member_did)
                    ));
                }
            }
        }
        drop(sender);
    })
    .detach();
    (
        TestEnrollmentAuthority { current },
        EnrollmentAuthorityHandle { receiver, commands },
    )
}

fn publish_ready(
    sender: &watch::Sender<EnrollmentAuthorityState>,
    projection: EnrollmentProjection,
) {
    let next = EnrollmentAuthorityState::Ready(Arc::new(projection));
    sender.send_if_modified(|current| {
        if *current == next {
            return false;
        }
        *current = next.clone();
        true
    });
}

fn publish_failed(sender: &watch::Sender<EnrollmentAuthorityState>, error: &anyhow::Error) {
    let next = EnrollmentAuthorityState::Failed(Arc::from(format!("{error:#}")));
    sender.send_if_modified(|current| {
        if *current == next {
            return false;
        }
        *current = next.clone();
        true
    });
}

/// The 5 collections read by `ENROLLMENT_DOCUMENT_QUERY`.
const ENROLLMENT_PROJECTION_COLLECTIONS: [&str; 5] = [
    "Network",
    "NetworkEnrollmentRequest",
    "NetworkEnrollmentDecision",
    "NetworkAuthorizationRevision",
    "NetworkEnrollmentRouteReceipt",
];

const ENROLLMENT_SWEEP_COLLECTIONS: [&str; 8] = [
    "Network",
    "NetworkEnrollmentRequest",
    "NetworkEnrollmentDecision",
    "NetworkAuthorizationRevision",
    "NetworkEnrollmentRouteReceipt",
    "EnrollmentRenewalPolicy",
    "EnrollmentRenewalIntent",
    "EnrollmentRenewalOffer",
];

struct CachedEnrollmentProjection {
    projection: EnrollmentProjection,
    earliest_expiry: Option<DateTime<Utc>>,
    epoch: u64,
    invalidation_seq: u64,
}

struct EnrollmentProjectionCache {
    projection_collection_ids: RapidHashSet<String>,
    renewal_offer_id: String,
    epoch: Arc<AtomicU64>,
    invalidation_seq: u64,
    cached: Option<CachedEnrollmentProjection>,
}

impl EnrollmentProjectionCache {
    fn new(
        projection_collection_ids: RapidHashSet<String>,
        renewal_offer_id: String,
        epoch: Arc<AtomicU64>,
    ) -> Self {
        Self {
            projection_collection_ids,
            renewal_offer_id,
            epoch,
            invalidation_seq: 0,
            cached: None,
        }
    }

    fn current_epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    fn capture_token(&self) -> (u64, u64) {
        (self.current_epoch(), self.invalidation_seq)
    }

    fn invalidate(&mut self) {
        self.cached = None;
        self.invalidation_seq = self.invalidation_seq.wrapping_add(1);
    }

    fn observe_batch(&mut self, batch: &events::DocumentChangeBatch) -> (bool, bool) {
        let invalidates = batch.resync_required
            || batch.changes.iter().any(|change| {
                self.projection_collection_ids
                    .contains(&change.collection_id)
            });
        let wakes_renewal = batch.resync_required
            || batch
                .changes
                .iter()
                .any(|change| change.collection_id == self.renewal_offer_id);
        if invalidates {
            self.invalidate();
        }
        (invalidates, wakes_renewal)
    }

    fn get_if_valid(
        &mut self,
        subscription_open: bool,
        now: DateTime<Utc>,
    ) -> Option<&EnrollmentProjection> {
        if !subscription_open {
            self.cached = None;
            return None;
        }
        let current_epoch = self.current_epoch();
        let valid = self.cached.as_ref().is_some_and(|entry| {
            entry.epoch == current_epoch
                && entry.invalidation_seq == self.invalidation_seq
                && entry.earliest_expiry.is_none_or(|expiry| now < expiry)
        });
        if !valid {
            self.cached = None;
            return None;
        }
        self.cached.as_ref().map(|entry| &entry.projection)
    }

    fn store_if_valid(
        &mut self,
        projection: EnrollmentProjection,
        token: (u64, u64),
        subscription_open: bool,
        now: DateTime<Utc>,
    ) {
        if !subscription_open {
            return;
        }
        let (epoch, inv_seq) = token;
        if self.current_epoch() != epoch || self.invalidation_seq != inv_seq {
            return;
        }
        let earliest_expiry = earliest_projection_expiry(&projection);
        if earliest_expiry.is_some_and(|expiry| now >= expiry) {
            return;
        }
        self.cached = Some(CachedEnrollmentProjection {
            projection,
            earliest_expiry,
            epoch,
            invalidation_seq: inv_seq,
        });
    }
}

fn earliest_projection_expiry(projection: &EnrollmentProjection) -> Option<DateTime<Utc>> {
    let active = projection.active.iter().map(|entry| {
        DateTime::parse_from_rfc3339(&entry.revision.authorization_expires_at)
            .map(|dt| dt.with_timezone(&Utc))
            .unwrap_or(DateTime::<Utc>::MIN_UTC)
    });
    let pending = projection.pending.iter().map(|entry| {
        DateTime::parse_from_rfc3339(&entry.request.expires_at)
            .map(|dt| dt.with_timezone(&Utc))
            .unwrap_or(DateTime::<Utc>::MIN_UTC)
    });
    active.chain(pending).min()
}

struct DrainedEvents {
    sweep_requested: bool,
    wakes_renewal: bool,
}

fn drain_subscription(
    subscription: &mut gents_store::subscription_source::ChangeSubscription,
    subscription_open: &mut bool,
    cache: &mut EnrollmentProjectionCache,
) -> DrainedEvents {
    let mut drained = DrainedEvents {
        sweep_requested: false,
        wakes_renewal: false,
    };
    if !*subscription_open {
        cache.invalidate();
        return drained;
    }
    loop {
        match subscription.try_recv() {
            Ok(batch) => {
                drained.sweep_requested = true;
                let (_, wakes_renewal) = cache.observe_batch(&batch);
                drained.wakes_renewal |= wakes_renewal;
            }
            Err(events::TryRecvError::Empty) => break,
            Err(events::TryRecvError::Disconnected) => {
                tracing::warn!("enrollment change subscription closed; continuing periodic sweeps");
                *subscription_open = false;
                cache.invalidate();
                break;
            }
        }
    }
    drained
}

/// Run the sole durable enrollment projection/effect loop, which publishes
/// its immutable projection.
pub async fn run_enrollment_reconciler(
    node: Arc<EmbeddedNode>,
    identity: Arc<dyn NodeIdentity>,
    mut owner: EnrollmentAuthorityOwner,
    intervals: P2pIntervals,
    cancel: CancellationToken,
) -> Result<()> {
    let store = GraphqlEnrollmentStore::new(node.clone(), identity.clone());
    let mut delivery_tracker = TerminalDeliveryTracker::default();
    let mut renewal_notices = super::enrollment_renewal::RenewalNotices::default();
    let mut renewal_intent_cursor = None;
    let mut expired_offer_cursor = None;
    let mut member_renewal = super::enrollment_member_renewal::MemberRenewalState::default();
    let projection_collection_ids =
        gents_store::subscription_source::collection_ids(&node, ENROLLMENT_PROJECTION_COLLECTIONS)?
            .into_iter()
            .collect::<RapidHashSet<_>>();
    let renewal_offer_id = super::resolve_embedded_collection_id(&node, "EnrollmentRenewalOffer")?
        .context("renewal offer collection is unavailable")?;
    let mut subscription = gents_store::subscription_source::subscribe_collections(
        &node,
        ENROLLMENT_SWEEP_COLLECTIONS,
    )?;
    let mut subscription_open = true;
    let mut cache = EnrollmentProjectionCache::new(
        projection_collection_ids,
        renewal_offer_id,
        super::enrollment_store::enrollment_projection_epoch(&node),
    );
    let mut interval = nuclei::time::interval(intervals.sweep);
    interval.set_missed_tick_behavior(nuclei::time::MissedTickBehavior::Delay);

    loop {
        let pre_drain = drain_subscription(&mut subscription, &mut subscription_open, &mut cache);
        if pre_drain.wakes_renewal {
            member_renewal.wake();
        }
        let cached_for_sweep = cache.get_if_valid(subscription_open, Utc::now()).cloned();
        let sweep_token = cache.capture_token();
        let sweep = sweep_enrollment(
            &node,
            &identity,
            &store,
            &owner.sender,
            cached_for_sweep,
            &mut delivery_tracker,
            (
                &mut renewal_notices,
                &mut renewal_intent_cursor,
                &mut member_renewal,
                &mut expired_offer_cursor,
            ),
        );
        let mut cache_state = CachedAuthorityState {
            subscription: &mut subscription,
            subscription_open: &mut subscription_open,
            cache: &mut cache,
        };
        let Some(outcome) = serve_authority_during_sweep_with_cache(
            sweep,
            &store,
            &owner.sender,
            &mut owner.commands,
            &mut cache_state,
            &cancel,
        )
        .await
        else {
            return Ok(());
        };
        if let Some(loaded) = outcome.loaded {
            let post_drain =
                drain_subscription(&mut subscription, &mut subscription_open, &mut cache);
            if post_drain.wakes_renewal {
                member_renewal.wake();
            }
            cache.store_if_valid(loaded, sweep_token, subscription_open, Utc::now());
            if post_drain.sweep_requested {
                continue;
            }
        }
        if outcome.wakes_renewal {
            member_renewal.wake();
        }
        if outcome.sweep_requested {
            continue;
        }
        loop {
            nuclei::select! {
                biased;
                _ = cancel.cancelled() => return Ok(()),
                _ = interval.tick() => break,
                _ = nuclei::time::sleep(member_renewal.wait_duration()) => break,
                _ = nuclei::time::sleep(std::time::Duration::from_millis(250)), if renewal_intent_cursor.is_some() => break,
                batch = subscription.recv(), if subscription_open => {
                    let Some(batch) = batch else {
                        tracing::warn!("enrollment change subscription closed; continuing periodic sweeps");
                        subscription_open = false;
                        cache.invalidate();
                        continue;
                    };
                    let (_, wakes) = cache.observe_batch(&batch);
                    if wakes {
                        member_renewal.wake();
                    }
                    break;
                }
                command = owner.commands.recv() => {
                    let Some(command) = command else { return Ok(()); };
                    let mut cache_state = CachedAuthorityState {
                        subscription: &mut subscription,
                        subscription_open: &mut subscription_open,
                        cache: &mut cache,
                    };
                    let drained = handle_authority_command_with_cache(
                        &store,
                        &owner.sender,
                        command,
                        &mut cache_state,
                    )
                    .await;
                    if drained.wakes_renewal {
                        member_renewal.wake();
                    }
                    if drained.sweep_requested {
                        break;
                    }
                }
            }
        }
    }
}

struct CachedAuthorityState<'a> {
    subscription: &'a mut gents_store::subscription_source::ChangeSubscription,
    subscription_open: &'a mut bool,
    cache: &'a mut EnrollmentProjectionCache,
}

struct SweepAuthorityOutcome {
    loaded: Option<EnrollmentProjection>,
    sweep_requested: bool,
    wakes_renewal: bool,
}

async fn serve_authority_during_sweep_with_cache(
    sweep: impl std::future::Future<Output = Option<EnrollmentProjection>>,
    store: &impl EnrollmentProjectionReader,
    sender: &watch::Sender<EnrollmentAuthorityState>,
    commands: &mut mpsc::Receiver<EnrollmentAuthorityCommand>,
    state: &mut CachedAuthorityState<'_>,
    cancel: &CancellationToken,
) -> Option<SweepAuthorityOutcome> {
    let mut sweep = std::pin::pin!(sweep);
    let mut sweep_requested = false;
    let mut wakes_renewal = false;
    loop {
        nuclei::select! {
            biased;
            _ = cancel.cancelled() => return None,
            loaded = &mut sweep => {
                return Some(SweepAuthorityOutcome {
                    loaded,
                    sweep_requested,
                    wakes_renewal,
                });
            }
            batch = state.subscription.recv(), if *state.subscription_open => {
                let Some(batch) = batch else {
                    tracing::warn!("enrollment change subscription closed; continuing periodic sweeps");
                    *state.subscription_open = false;
                    state.cache.invalidate();
                    continue;
                };
                sweep_requested = true;
                let (_, wakes) = state.cache.observe_batch(&batch);
                wakes_renewal |= wakes;
            }
            command = commands.recv() => {
                let command = command?;
                let drained = handle_authority_command_with_cache(
                    store,
                    sender,
                    command,
                    state,
                )
                .await;
                sweep_requested |= drained.sweep_requested;
                wakes_renewal |= drained.wakes_renewal;
            }
        }
    }
}

/// Network effects can require transport admission through this same authority.
/// Keep fresh database-backed checks responsive while the sweep awaits those effects.
#[cfg(test)]
async fn serve_authority_during_sweep(
    sweep: impl std::future::Future<Output = ()>,
    store: &impl EnrollmentProjectionReader,
    sender: &watch::Sender<EnrollmentAuthorityState>,
    commands: &mut mpsc::Receiver<EnrollmentAuthorityCommand>,
    cancel: &CancellationToken,
) -> bool {
    let mut sweep = std::pin::pin!(sweep);
    loop {
        nuclei::select! {
            biased;
            _ = cancel.cancelled() => return false,
            _ = &mut sweep => return true,
            command = commands.recv() => {
                let Some(command) = command else { return false; };
                handle_authority_command(store, sender, command).await;
            }
        }
    }
}

async fn handle_authority_command_with_cache(
    store: &impl EnrollmentProjectionReader,
    sender: &watch::Sender<EnrollmentAuthorityState>,
    command: EnrollmentAuthorityCommand,
    state: &mut CachedAuthorityState<'_>,
) -> DrainedEvents {
    let mut drained = drain_subscription(state.subscription, state.subscription_open, state.cache);
    let projection_result = if let Some(cached) = state
        .cache
        .get_if_valid(*state.subscription_open, Utc::now())
    {
        Ok(cached.clone())
    } else {
        let token = state.cache.capture_token();
        match store.load_authority_projection().await {
            Ok(projection) => {
                let post_drain =
                    drain_subscription(state.subscription, state.subscription_open, state.cache);
                drained.sweep_requested |= post_drain.sweep_requested;
                drained.wakes_renewal |= post_drain.wakes_renewal;
                state.cache.store_if_valid(
                    projection.clone(),
                    token,
                    *state.subscription_open,
                    Utc::now(),
                );
                Ok(projection)
            }
            Err(error) => {
                state.cache.invalidate();
                Err(error)
            }
        }
    };
    respond_authority_command(sender, command, projection_result);
    drained
}

#[cfg(any(test, feature = "test-fixtures"))]
async fn handle_authority_command(
    store: &impl EnrollmentProjectionReader,
    sender: &watch::Sender<EnrollmentAuthorityState>,
    command: EnrollmentAuthorityCommand,
) {
    let projection_result = store.load_authority_projection().await;
    respond_authority_command(sender, command, projection_result);
}

fn respond_authority_command(
    sender: &watch::Sender<EnrollmentAuthorityState>,
    command: EnrollmentAuthorityCommand,
    projection_result: Result<EnrollmentProjection>,
) {
    match command {
        EnrollmentAuthorityCommand::Authorization {
            member_did,
            member_peer,
            ack,
        } => {
            let result = match projection_result {
                Ok(projection) => {
                    publish_ready(sender, projection.clone());
                    exact_authorization_fence(&projection, &member_did, &member_peer)
                }
                Err(error) => {
                    publish_failed(sender, &error);
                    Err(error.context("reload enrollment authority for authorization fence"))
                }
            };
            let _ = ack.send(result);
        }
        EnrollmentAuthorityCommand::MemberAdmission { member_did, ack } => {
            let result = match projection_result {
                Ok(projection) => {
                    publish_ready(sender, projection.clone());
                    if projection.conflict.is_some() {
                        Err(anyhow::anyhow!("enrollment root authority is conflicted"))
                    } else {
                        Ok(projection
                            .active
                            .iter()
                            .any(|active| active.request.candidate_did == member_did))
                    }
                }
                Err(error) => {
                    publish_failed(sender, &error);
                    Err(error.context("reload enrollment authority for peer admission"))
                }
            };
            let _ = ack.send(result);
        }
        EnrollmentAuthorityCommand::PeerAuthorization { member_peer, ack } => {
            let result = match projection_result {
                Ok(projection) => {
                    publish_ready(sender, projection.clone());
                    exact_peer_authorization_fence(&projection, &member_peer)
                }
                Err(error) => {
                    publish_failed(sender, &error);
                    Err(error.context("reload enrollment authority for transport fence"))
                }
            };
            let _ = ack.send(result);
        }
        EnrollmentAuthorityCommand::MemberAuthorization { member_did, ack } => {
            let result = match projection_result {
                Ok(projection) => {
                    publish_ready(sender, projection.clone());
                    exact_member_authorization_fence(&projection, &member_did)
                }
                Err(error) => {
                    publish_failed(sender, &error);
                    Err(error.context("reload enrollment authority for request admission"))
                }
            };
            let _ = ack.send(result);
        }
    }
}

pub(crate) fn exact_authorization_fence(
    projection: &EnrollmentProjection,
    member_did: &str,
    member_peer: &str,
) -> Result<Option<EnrollmentAuthorizationFence>> {
    anyhow::ensure!(
        projection.conflict.is_none(),
        "enrollment root authority is conflicted"
    );
    let matches = projection
        .active
        .iter()
        .filter(|active| {
            active.request.candidate_did == member_did
                && active.request.candidate_peer == member_peer
        })
        .collect::<Vec<_>>();
    let [active] = matches.as_slice() else {
        anyhow::ensure!(
            matches.is_empty(),
            "enrollment authority has multiple active generations for member"
        );
        return Ok(None);
    };
    Ok(Some(EnrollmentAuthorizationFence {
        network_id: active.request.network_id.clone(),
        request_id: active.request.request_id.clone(),
        admin_did: active.request.admin_did.clone(),
        member_did: active.request.candidate_did.clone(),
        member_peer: active.request.candidate_peer.clone(),
        member_ticket: active.request.candidate_ticket.clone(),
        owner_node: active.request.owner_node_did.clone(),
        profile: active.request.profile.clone(),
        request_digest: active.request.request_digest.clone(),
        authorization_sequence: active.revision.sequence,
        authorization_expires_at: active.revision.authorization_expires_at.clone(),
    }))
}

fn exact_member_authorization_fence(
    projection: &EnrollmentProjection,
    member_did: &str,
) -> Result<Option<EnrollmentAuthorizationFence>> {
    anyhow::ensure!(
        projection.conflict.is_none(),
        "enrollment root authority is conflicted"
    );
    let matches = projection
        .active
        .iter()
        .filter(|active| active.request.candidate_did == member_did)
        .collect::<Vec<_>>();
    let [active] = matches.as_slice() else {
        anyhow::ensure!(
            matches.is_empty(),
            "enrollment authority has multiple active generations for member DID"
        );
        return Ok(None);
    };
    exact_authorization_fence(
        projection,
        &active.request.candidate_did,
        &active.request.candidate_peer,
    )
}

fn exact_peer_authorization_fence(
    projection: &EnrollmentProjection,
    member_peer: &str,
) -> Result<Option<EnrollmentAuthorizationFence>> {
    anyhow::ensure!(
        projection.conflict.is_none(),
        "enrollment root authority is conflicted"
    );
    let matches = projection
        .active
        .iter()
        .filter(|active| active.request.candidate_peer == member_peer)
        .collect::<Vec<_>>();
    let [active] = matches.as_slice() else {
        anyhow::ensure!(
            matches.is_empty(),
            "enrollment authority has multiple active generations for transport peer"
        );
        return Ok(None);
    };
    exact_authorization_fence(
        projection,
        &active.request.candidate_did,
        &active.request.candidate_peer,
    )
}

#[allow(clippy::too_many_arguments)]
async fn sweep_enrollment(
    node: &Arc<EmbeddedNode>,
    identity: &Arc<dyn NodeIdentity>,
    store: &GraphqlEnrollmentStore,
    sender: &watch::Sender<EnrollmentAuthorityState>,
    cached_projection: Option<EnrollmentProjection>,
    delivery_tracker: &mut TerminalDeliveryTracker,
    renewal: (
        &mut super::enrollment_renewal::RenewalNotices,
        &mut Option<String>,
        &mut super::enrollment_member_renewal::MemberRenewalState,
        &mut Option<String>,
    ),
) -> Option<EnrollmentProjection> {
    let (renewal_notices, renewal_intent_cursor, member_renewal, expired_offer_cursor) = renewal;
    if let Err(error) = super::enrollment_exchange::prune_expired_offers(
        node,
        identity.as_ref(),
        expired_offer_cursor,
    )
    .await
    {
        tracing::warn!(%error, "failed to prune expired renewal offers");
    }
    let (projection, loaded_fresh) = match cached_projection {
        Some(projection) => (projection, None),
        None => match store.load_projection().await {
            Ok(projection) => (projection.clone(), Some(projection)),
            Err(error) => {
                member_renewal.defer_after_error();
                *renewal_intent_cursor = None;
                publish_failed(sender, &error);
                tracing::warn!(error = %error, "enrollment projection read failed; authority remains fail closed");
                return None;
            }
        },
    };
    publish_ready(sender, projection.clone());
    if let Err(error) = store
        .withdraw_lapsed_memberships(|| Utc::now().timestamp())
        .await
    {
        tracing::warn!(%error, "a lapsed enrollment grant was not withdrawn; will retry");
    }
    if member_renewal.due() {
        if let Err(error) = super::enrollment_member_renewal::sweep_member_renewals(
            node,
            identity.as_ref(),
            member_renewal,
        )
        .await
        {
            member_renewal.defer_after_error();
            tracing::debug!(error = %error, "member enrollment renewal sweep did not complete");
        }
    }
    let mut automatic_renewal_enabled = false;
    if let Some(network) = &projection.network_id {
        match store.renewal_policy(network).await {
            Ok(policy) if policy.enabled => {
                automatic_renewal_enabled = true;
                match super::enrollment_exchange::read_intent_page(
                    node,
                    identity.did(),
                    renewal_intent_cursor,
                )
                .await
                {
                    Ok(intents) => {
                        for intent in intents {
                            if let Err(error) =
                                super::enrollment_exchange::respond_to_renewal_intent(
                                    node,
                                    identity.as_ref(),
                                    store,
                                    &intent,
                                )
                                .await
                            {
                                tracing::debug!(intent_id = %intent.intent_id(), error = %error, "renewal offer delivery did not complete");
                            }
                        }
                    }
                    Err(error) => {
                        *renewal_intent_cursor = None;
                        tracing::warn!(error = %error, "could not read renewal intents");
                    }
                }
                for pending in projection
                    .pending
                    .iter()
                    .filter(|pending| pending.request.challenge.starts_with("renewal-v1-"))
                    .filter(|pending| {
                        projection
                            .renewal_lease_for(
                                &pending.request.request_id,
                                true,
                                policy.lease_seconds,
                                Utc::now(),
                            )
                            .is_ok()
                    })
                    .take(4)
                {
                    match store
                        .decide_automatic_renewal(&pending.request.request_id)
                        .await
                    {
                        Ok(_) => return None,
                        Err(error) => {
                            tracing::debug!(request_id = %pending.request.request_id, error = %error, "automatic enrollment renewal was not approved")
                        }
                    }
                }
            }
            Ok(_) => *renewal_intent_cursor = None,
            Err(error) => {
                *renewal_intent_cursor = None;
                tracing::warn!(error = %error, "enrollment renewal policy could not be read; automatic renewal is disabled")
            }
        }
    } else {
        *renewal_intent_cursor = None;
    }
    for notice in renewal_notices.observe(&projection, Utc::now()) {
        super::enrollment_renewal::log_renewal_notice(&notice, automatic_renewal_enabled);
    }

    retry_terminal_delivery(store, &projection, delivery_tracker).await;
    loaded_fresh
}

pub(crate) const TERMINAL_DELIVERY_MAX_ATTEMPTS: u32 = 10;
pub(crate) const TERMINAL_DELIVERY_BASE_BACKOFF_SECS: u64 = 30;
pub(crate) const TERMINAL_DELIVERY_MAX_BACKOFF_SECS: u64 = 3600;
pub(crate) const TERMINAL_DELIVERY_TTL_SECS: u64 = 86_400;

/// Lean `Enrollment.TerminalDelivery.DeliveryDecision`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TerminalDeliveryDecision {
    SkipDelivered,
    SkipExpired,
    SkipExhausted,
    DeferBackoff,
    Attempt,
}

impl TerminalDeliveryDecision {
    #[cfg(test)]
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::SkipDelivered => "skip_delivered",
            Self::SkipExpired => "skip_expired",
            Self::SkipExhausted => "skip_exhausted",
            Self::DeferBackoff => "defer_backoff",
            Self::Attempt => "attempt",
        }
    }
}

/// Lean `Enrollment.TerminalDelivery.retryBackoffSeconds`.
pub(crate) fn terminal_delivery_backoff_secs(failed_attempts: u32) -> u64 {
    let Some(prev) = failed_attempts.checked_sub(1) else {
        return 0;
    };
    let multiplier = 1_u64 << prev.min(10);
    TERMINAL_DELIVERY_BASE_BACKOFF_SECS
        .saturating_mul(multiplier)
        .min(TERMINAL_DELIVERY_MAX_BACKOFF_SECS)
}

/// Lean `Enrollment.TerminalDelivery.deliveryDecision`.
pub(crate) fn terminal_delivery_decision(
    delivered: bool,
    terminal_age_secs: u64,
    failed_attempts: u32,
    elapsed_since_last_attempt_secs: u64,
) -> TerminalDeliveryDecision {
    if delivered {
        TerminalDeliveryDecision::SkipDelivered
    } else if terminal_age_secs >= TERMINAL_DELIVERY_TTL_SECS {
        TerminalDeliveryDecision::SkipExpired
    } else if failed_attempts >= TERMINAL_DELIVERY_MAX_ATTEMPTS {
        TerminalDeliveryDecision::SkipExhausted
    } else if failed_attempts > 0
        && elapsed_since_last_attempt_secs < terminal_delivery_backoff_secs(failed_attempts)
    {
        TerminalDeliveryDecision::DeferBackoff
    } else {
        TerminalDeliveryDecision::Attempt
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct TerminalDeliveryState {
    delivered: bool,
    failed_attempts: u32,
    last_attempt_at: Option<chrono::DateTime<Utc>>,
}

#[derive(Debug, Default)]
pub(crate) struct TerminalDeliveryTracker {
    entries: rapidhash::RapidHashMap<String, TerminalDeliveryState>,
}

impl TerminalDeliveryTracker {
    fn retain(&mut self, retained: &RapidHashSet<String>) {
        self.entries
            .retain(|delivery_id, _| retained.contains(delivery_id));
    }

    pub(crate) fn decision_for(
        &mut self,
        delivery_id: &str,
        terminal_at: Option<&str>,
        now: chrono::DateTime<Utc>,
    ) -> TerminalDeliveryDecision {
        let entry = self.entries.get(delivery_id).copied().unwrap_or_default();
        let terminal_age_secs = terminal_at
            .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
            .map(|parsed| (now - parsed.with_timezone(&Utc)).num_seconds().max(0) as u64)
            .unwrap_or(TERMINAL_DELIVERY_TTL_SECS);
        let elapsed_since_last_attempt_secs = entry
            .last_attempt_at
            .map(|last| (now - last).num_seconds().max(0) as u64)
            .unwrap_or(0);
        let decision = terminal_delivery_decision(
            entry.delivered,
            terminal_age_secs,
            entry.failed_attempts,
            elapsed_since_last_attempt_secs,
        );
        if decision == TerminalDeliveryDecision::SkipExpired {
            self.entries.remove(delivery_id);
        }
        decision
    }

    /// Records one delivery outcome and returns `true` when this failure just
    /// exhausted `TERMINAL_DELIVERY_MAX_ATTEMPTS`.
    pub(crate) fn record_outcome(
        &mut self,
        delivery_id: String,
        succeeded: bool,
        now: chrono::DateTime<Utc>,
    ) -> bool {
        let entry = self.entries.entry(delivery_id).or_default();
        if succeeded {
            entry.delivered = true;
            entry.last_attempt_at = Some(now);
            return false;
        }
        let prior = entry.failed_attempts;
        entry.failed_attempts = prior.saturating_add(1);
        entry.last_attempt_at = Some(now);
        prior < TERMINAL_DELIVERY_MAX_ATTEMPTS
            && entry.failed_attempts >= TERMINAL_DELIVERY_MAX_ATTEMPTS
    }
}

struct TerminalDeliveryTarget<'a> {
    delivery_id: String,
    request: &'a gents_protocol::enrollment::EnrollmentRequestRecord,
    decision_doc_id: &'a str,
    revision_doc_id: Option<&'a str>,
    route_receipt_doc_id: Option<&'a str>,
    terminal_at: &'a str,
}

async fn try_deliver_terminal_entry(
    store: &GraphqlEnrollmentStore,
    tracker: &mut TerminalDeliveryTracker,
    target: TerminalDeliveryTarget<'_>,
) {
    if tracker.decision_for(&target.delivery_id, Some(target.terminal_at), Utc::now())
        != TerminalDeliveryDecision::Attempt
    {
        return;
    }
    let retry_needed = store
        .deliver_terminal(
            target.request,
            target.decision_doc_id,
            target.revision_doc_id,
            target.route_receipt_doc_id,
        )
        .await;
    if tracker.record_outcome(target.delivery_id, !retry_needed, Utc::now()) {
        tracing::warn!(
            request_id = %target.request.request_id,
            attempts = TERMINAL_DELIVERY_MAX_ATTEMPTS,
            "enrollment terminal direct delivery exhausted retries; peer will receive terminal via sync"
        );
    }
}

async fn retry_terminal_delivery(
    store: &GraphqlEnrollmentStore,
    projection: &EnrollmentProjection,
    tracker: &mut TerminalDeliveryTracker,
) {
    let retained = projection
        .active
        .iter()
        .filter_map(active_delivery_id)
        .chain(
            projection
                .denied
                .iter()
                .map(|denied| denied.decision_doc_id.clone()),
        )
        .chain(
            projection
                .revoked
                .iter()
                .map(|revoked| format!("{}:{}", revoked.decision_doc_id, revoked.revision_doc_id)),
        )
        .collect::<RapidHashSet<_>>();
    tracker.retain(&retained);
    for active in &projection.active {
        let Some(receipt_doc_id) = active.route_receipt_doc_id.as_deref() else {
            continue;
        };
        let delivery_id = active_delivery_id(active).expect("receipt was checked above");
        let terminal_at = active
            .route_receipt
            .as_ref()
            .map(|receipt| receipt.applied_at.as_str())
            .unwrap_or(active.decision.decided_at.as_str());
        try_deliver_terminal_entry(
            store,
            tracker,
            TerminalDeliveryTarget {
                delivery_id,
                request: &active.request,
                decision_doc_id: &active.decision_doc_id,
                revision_doc_id: Some(&active.revision_doc_id),
                route_receipt_doc_id: Some(receipt_doc_id),
                terminal_at,
            },
        )
        .await;
    }
    for denied in &projection.denied {
        try_deliver_terminal_entry(
            store,
            tracker,
            TerminalDeliveryTarget {
                delivery_id: denied.decision_doc_id.clone(),
                request: &denied.request,
                decision_doc_id: &denied.decision_doc_id,
                revision_doc_id: None,
                route_receipt_doc_id: None,
                terminal_at: &denied.decision.decided_at,
            },
        )
        .await;
    }
    for revoked in &projection.revoked {
        try_deliver_terminal_entry(
            store,
            tracker,
            TerminalDeliveryTarget {
                delivery_id: format!("{}:{}", revoked.decision_doc_id, revoked.revision_doc_id),
                request: &revoked.request,
                decision_doc_id: &revoked.decision_doc_id,
                revision_doc_id: Some(&revoked.revision_doc_id),
                route_receipt_doc_id: None,
                terminal_at: &revoked.revision.issued_at,
            },
        )
        .await;
    }
}

fn active_delivery_id(active: &super::enrollment_store::ActiveEnrollment) -> Option<String> {
    active.route_receipt_doc_id.as_ref().map(|receipt_doc_id| {
        format!(
            "{}:{}:{}",
            active.decision_doc_id, active.revision_doc_id, receipt_doc_id
        )
    })
}

#[cfg(any(test, feature = "test-fixtures"))]
pub mod test_support;

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use super::test_support::{
        active_enrollment, projection_with_active, projection_with_revoked, ScriptedProjection,
        ScriptedProjectionReader,
    };
    use super::*;

    #[nuclei::test]
    async fn delivery_authorization_survives_transport_failure_and_stale_observations() {
        use crate::test_support::doubles::CurrentProjectionReader;
        let active = active_enrollment(1, "2099-01-01T00:00:00Z");
        let projection = projection_with_active(active.clone());
        let expected = exact_authorization_fence(
            &projection,
            &active.request.candidate_did,
            &active.request.candidate_peer,
        )
        .unwrap()
        .unwrap();
        let loaded = Arc::new(Mutex::new(projection.clone()));
        let reader = CurrentProjectionReader(loaded.clone());
        let (mut owner, handle) = enrollment_authority_channel();
        let sender = owner.sender.clone();
        publish_ready(&sender, projection.clone());
        let task = nuclei::spawn(async move {
            while let Some(command) = owner.commands.recv().await {
                handle_authority_command(&reader, &owner.sender, command).await;
            }
        });
        let watch = handle.authorization_lost(&expected);
        let mut watch = std::pin::pin!(watch);
        assert!(
            nuclei::time::timeout(std::time::Duration::from_millis(20), &mut watch)
                .await
                .is_err()
        );
        publish_failed(&sender, &anyhow::anyhow!("unrelated route write failed"));
        assert!(
            nuclei::time::timeout(std::time::Duration::from_millis(20), &mut watch)
                .await
                .is_err(),
            "a data-plane failure does not revoke successfully loaded authority"
        );
        let mut unrelated = projection;
        let mut other = active_enrollment(9, "2099-01-01T00:00:00Z");
        other.request.candidate_did = "did:key:another-member".into();
        other.request.candidate_peer = "another-peer".into();
        unrelated.active.push(other);
        *loaded.lock().unwrap() = unrelated.clone();
        publish_ready(&sender, unrelated);
        assert!(
            nuclei::time::timeout(std::time::Duration::from_millis(20), &mut watch)
                .await
                .is_err()
        );
        // A sweep can publish an old snapshot after a fresh command has reloaded.
        publish_ready(&sender, EnrollmentProjection::default());
        assert!(
            nuclei::time::timeout(std::time::Duration::from_millis(20), &mut watch)
                .await
                .is_err(),
            "a stale observation must be reloaded before cancelling"
        );
        *loaded.lock().unwrap() =
            projection_with_active(active_enrollment(2, "2099-01-01T00:00:00Z"));
        publish_ready(&sender, loaded.lock().unwrap().clone());
        nuclei::time::timeout(std::time::Duration::from_secs(1), watch)
            .await
            .unwrap()
            .unwrap();
        task.abort();
        assert!(task.join().await.unwrap_err().is_cancelled());
    }

    #[nuclei::test(start_paused = true)]
    async fn delivery_authorization_expires_even_when_reload_is_stalled() {
        let active = active_enrollment(
            1,
            &(Utc::now() + chrono::Duration::seconds(60)).to_rfc3339(),
        );
        let expected = exact_authorization_fence(
            &projection_with_active(active.clone()),
            &active.request.candidate_did,
            &active.request.candidate_peer,
        )
        .unwrap()
        .unwrap();
        let (_owner, handle) = enrollment_authority_channel();
        nuclei::time::timeout(
            std::time::Duration::from_secs(61),
            handle.authorization_lost(&expected),
        )
        .await
        .unwrap()
        .unwrap();
    }

    #[nuclei::test]
    async fn delivery_authorization_fails_when_owner_stops() {
        let active = active_enrollment(1, "2099-01-01T00:00:00Z");
        let expected = exact_authorization_fence(
            &projection_with_active(active.clone()),
            &active.request.candidate_did,
            &active.request.candidate_peer,
        )
        .unwrap()
        .unwrap();
        let (owner, handle) = enrollment_authority_channel();
        drop(owner);
        assert!(handle.authorization_lost(&expected).await.is_err());
    }

    #[nuclei::test]
    async fn stalled_network_sweep_serves_fresh_authority_and_revocation() {
        let active = active_enrollment(1, "2099-01-01T00:00:00Z");
        let member = active.request.candidate_did.clone();
        let script = ScriptedProjectionReader {
            steps: Mutex::new(VecDeque::from([
                ScriptedProjection::Projection(Box::new(projection_with_active(active.clone()))),
                ScriptedProjection::Projection(Box::new(projection_with_revoked(&active))),
                ScriptedProjection::Error("authority unavailable during network replay"),
            ])),
        };
        let (mut owner, handle) = enrollment_authority_channel();
        let (release, held) = nuclei::sync::oneshot::channel();
        let task = nuclei::spawn(async move {
            serve_authority_during_sweep(
                async {
                    held.await.unwrap();
                },
                &script,
                &owner.sender,
                &mut owner.commands,
                &CancellationToken::new(),
            )
            .await
        });
        nuclei::time::timeout(std::time::Duration::from_secs(2), async {
            assert!(handle
                .fresh_member_authorization(&member)
                .await
                .unwrap()
                .is_some());
            assert!(handle
                .fresh_member_authorization(&member)
                .await
                .unwrap()
                .is_none());
            assert!(handle.fresh_member_authorization(&member).await.is_err());
        })
        .await
        .expect("fresh authority must not wait for network replay");
        assert!(!task.is_finished(), "the network effect is still held");
        release.send(()).unwrap();
        assert!(task.await);
    }

    #[test]
    fn authority_handle_is_fail_closed_until_owner_publishes() {
        let (owner, handle) = enrollment_authority_channel();
        assert!(handle.current().is_err());
        publish_ready(&owner.sender, EnrollmentProjection::default());
        assert_eq!(*handle.current().unwrap(), EnrollmentProjection::default());
    }

    #[nuclei::test]
    async fn enrollment_projection_cache_hits_and_selectively_invalidates() {
        use crate::test_support::doubles::CountingProjectionReader;
        use events::Bus as _;

        let active = active_enrollment(1, "2099-01-01T00:00:00Z");
        let member = active.request.candidate_did.clone();
        let peer = active.request.candidate_peer.clone();
        let reader = Arc::new(CountingProjectionReader::new(projection_with_active(
            active.clone(),
        )));
        let bus = events::ChannelBus::new();
        let watched = ENROLLMENT_SWEEP_COLLECTIONS
            .iter()
            .map(|name| format!("col_{name}_id"))
            .collect::<Vec<_>>();
        let projection_ids = ENROLLMENT_PROJECTION_COLLECTIONS
            .iter()
            .map(|name| format!("col_{name}_id"))
            .collect::<RapidHashSet<_>>();
        let mut subscription = gents_store::subscription_source::ChangeSubscription::new(
            bus.subscribe_collection_changes(watched),
            Some(bus.subscribe(&[events::EventName::AcpCacheInvalidated])),
        );
        let mut subscription_open = true;
        let epoch = Arc::new(AtomicU64::new(0));
        let mut cache = EnrollmentProjectionCache::new(
            projection_ids,
            "col_EnrollmentRenewalOffer_id".to_string(),
            epoch.clone(),
        );
        let (mut owner, handle) = enrollment_authority_channel();
        let (release, held) = nuclei::sync::oneshot::channel();
        let task_reader = Arc::clone(&reader);
        let task = nuclei::spawn(async move {
            let mut state = CachedAuthorityState {
                subscription: &mut subscription,
                subscription_open: &mut subscription_open,
                cache: &mut cache,
            };
            serve_authority_during_sweep_with_cache(
                async {
                    held.await.unwrap();
                    None
                },
                task_reader.as_ref(),
                &owner.sender,
                &mut owner.commands,
                &mut state,
                &CancellationToken::new(),
            )
            .await;
            (subscription, subscription_open, cache, owner)
        });

        // Repeated fresh_* calls hit the cache after the first load.
        assert_eq!(
            handle
                .fresh_authorization(&member, &peer)
                .await
                .unwrap()
                .map(|f| f.authorization_sequence),
            Some(1)
        );
        assert_eq!(
            handle
                .fresh_member_authorization(&member)
                .await
                .unwrap()
                .map(|f| f.authorization_sequence),
            Some(1)
        );
        assert_eq!(
            handle
                .fresh_peer_authorization(&peer)
                .await
                .unwrap()
                .map(|f| f.authorization_sequence),
            Some(1)
        );
        assert!(handle.fresh_member_authorized(&member).await.unwrap());
        assert_eq!(reader.calls(), 1);

        // Non-projection collections do not invalidate the cache.
        for non_projection in [
            "col_EnrollmentRenewalPolicy_id",
            "col_EnrollmentRenewalOffer_id",
        ] {
            let block = non_projection.as_bytes().to_vec();
            let cid = defra_core::block::generate_cid_from_bytes(&block).unwrap();
            bus.publish(events::Message::update(events::Update::new(
                "doc-1".to_owned(),
                cid,
                non_projection.to_owned(),
                block,
                false,
                true,
            )));
        }
        assert!(handle
            .fresh_authorization(&member, &peer)
            .await
            .unwrap()
            .is_some());
        assert_eq!(reader.calls(), 1);

        // Projection collection change immediately invalidates cache and serves revocation.
        *reader.projection.lock().unwrap() = projection_with_revoked(&active);
        let block = b"revocation".to_vec();
        let cid = defra_core::block::generate_cid_from_bytes(&block).unwrap();
        bus.publish(events::Message::update(events::Update::new(
            "rev-doc".to_owned(),
            cid,
            "col_NetworkAuthorizationRevision_id".to_owned(),
            block,
            false,
            true,
        )));
        assert!(
            handle
                .fresh_authorization(&member, &peer)
                .await
                .unwrap()
                .is_none(),
            "revocation change must invalidate cached projection immediately"
        );
        assert_eq!(reader.calls(), 2);

        // AcpCacheInvalidated (resync_required = true) invalidates cache.
        *reader.projection.lock().unwrap() = projection_with_active(active.clone());
        bus.publish(events::Message::acp_cache_invalidated(
            events::AcpCacheInvalidatedData {
                height: 10,
                module_state_root: "new".into(),
                previous_root: "old".into(),
                entries_invalidated: 1,
            },
        ));
        assert!(handle
            .fresh_authorization(&member, &peer)
            .await
            .unwrap()
            .is_some());
        assert_eq!(reader.calls(), 3);

        // Local store write epoch advance invalidates cache with no bus event.
        epoch.fetch_add(1, Ordering::Release);
        assert!(handle
            .fresh_authorization(&member, &peer)
            .await
            .unwrap()
            .is_some());
        assert_eq!(reader.calls(), 4);

        // Expired authorization lease is never cached across calls.
        let expired = active_enrollment(2, "2020-01-01T00:00:00Z");
        *reader.projection.lock().unwrap() = projection_with_active(expired);
        epoch.fetch_add(1, Ordering::Release);
        assert!(handle
            .fresh_authorization(&member, &peer)
            .await
            .unwrap()
            .is_some());
        assert!(handle
            .fresh_authorization(&member, &peer)
            .await
            .unwrap()
            .is_some());
        assert_eq!(reader.calls(), 6);

        // Closing the subscription disables caching.
        release.send(()).unwrap();
        let (mut subscription, mut subscription_open, mut cache, mut owner) = task.await;
        drop(bus);
        *reader.projection.lock().unwrap() = projection_with_active(active);
        let loop_task = nuclei::spawn(async move {
            let mut state = CachedAuthorityState {
                subscription: &mut subscription,
                subscription_open: &mut subscription_open,
                cache: &mut cache,
            };
            while let Some(command) = owner.commands.recv().await {
                handle_authority_command_with_cache(
                    reader.as_ref(),
                    &owner.sender,
                    command,
                    &mut state,
                )
                .await;
            }
            reader.calls()
        });
        assert!(handle
            .fresh_authorization(&member, &peer)
            .await
            .unwrap()
            .is_some());
        assert!(handle
            .fresh_authorization(&member, &peer)
            .await
            .unwrap()
            .is_some());
        drop(handle);
        assert_eq!(loop_task.await, 8);
    }

    #[test]
    fn terminal_delivery_decision_matches_lean_owner() {
        use gents_lean_vocab::families::enrollment_terminal_delivery_decision;
        enrollment_terminal_delivery_decision::replay(|input| {
            let failed_attempts = u32::try_from(input.failed_attempts).expect("attempts fit u32");
            let decision = terminal_delivery_decision(
                input.delivered,
                input.terminal_age_seconds,
                failed_attempts,
                input.elapsed_since_last_attempt,
            );
            enrollment_terminal_delivery_decision::DeliveryOutput {
                decision: decision.as_str().to_owned(),
                backoff_seconds: terminal_delivery_backoff_secs(failed_attempts),
            }
        });
    }

    #[test]
    fn terminal_delivery_tracker_caps_attempts_backs_off_and_expires_after_restart() {
        let mut tracker = TerminalDeliveryTracker::default();
        let decided_at = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let decided_str = decided_at.to_rfc3339();
        let mut now = decided_at;
        let mut attempts = 0_u32;

        for _ in 0..(7 * 24 * 120) {
            if tracker.decision_for("denied-1", Some(&decided_str), now)
                == TerminalDeliveryDecision::Attempt
            {
                attempts += 1;
                tracker.record_outcome("denied-1".to_owned(), false, now);
            }
            now += chrono::Duration::seconds(30);
        }
        assert_eq!(attempts, TERMINAL_DELIVERY_MAX_ATTEMPTS);
        assert!(
            tracker.entries.is_empty(),
            "expired entries must be evicted from tracker state"
        );

        let mut restarted = TerminalDeliveryTracker::default();
        assert_eq!(
            restarted.decision_for(
                "denied-1",
                Some(&decided_str),
                decided_at + chrono::Duration::seconds(TERMINAL_DELIVERY_TTL_SECS as i64)
            ),
            TerminalDeliveryDecision::SkipExpired
        );
        assert_eq!(
            restarted.decision_for("denied-bad-ts", Some("not-rfc3339"), decided_at),
            TerminalDeliveryDecision::SkipExpired
        );

        let mut delivered_tracker = TerminalDeliveryTracker::default();
        assert_eq!(
            delivered_tracker.decision_for("denied-2", Some(&decided_str), decided_at),
            TerminalDeliveryDecision::Attempt
        );
        assert!(!delivered_tracker.record_outcome("denied-2".to_owned(), true, decided_at));
        assert_eq!(
            delivered_tracker.decision_for(
                "denied-2",
                Some(&decided_str),
                decided_at + chrono::Duration::seconds(60)
            ),
            TerminalDeliveryDecision::SkipDelivered
        );
    }
}
