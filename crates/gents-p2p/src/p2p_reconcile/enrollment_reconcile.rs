//! Single I/O owner for authenticated enrollment authority and its effects.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use anyhow::{Context, Result};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use defra_node::Node as EmbeddedNode;
use nuclei::sync::CancellationToken;
use nuclei::sync::{mpsc, oneshot, watch};
use rapidhash::RapidHashSet;
use serde::Deserialize;

use gents_protocol::enrollment::EnrollmentAuthorizationFence;
use gents_store::identity::{EnrollmentAuthorizationLookup, NodeIdentity};

use super::enrollment_store::{EnrollmentProjection, GraphqlEnrollmentStore};
use super::intervals::P2pIntervals;
use super::templates::{resolve_template, CLIENT_TEMPLATE};
use super::{
    desired_route_is_applied, observe_owned_pairing_live_matches, EmbeddedRemoteP2pAdmin,
    GraphqlPairingStateStore, PairingStateStore,
};
use gents_store::graphql::rows;

const SOURCE_ENROLLMENT: &str = "enrollment";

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

    /// Count distinct currently unexpired active enrolled members from the
    /// verified projection: `None` while the initial projection is still
    /// pending, `Some(Ok(n))` once verified (including a home with no `Network`
    /// row yet), or `Some(Err(reason))` when an existing network's authority
    /// projection failed or conflicted.
    pub(crate) fn active_enrolled_peer_count(&self) -> Option<Result<usize, Arc<str>>> {
        match &*self.receiver.borrow() {
            EnrollmentAuthorityState::Pending => None,
            EnrollmentAuthorityState::Ready(projection) => {
                if let (Some(_), Some(conflict)) =
                    (projection.network_id.as_ref(), projection.conflict.as_ref())
                {
                    return Some(Err(Arc::from(conflict.as_str())));
                }
                let now = Utc::now();
                let distinct: RapidHashSet<&str> = projection
                    .active
                    .iter()
                    .filter(|entry| {
                        chrono::DateTime::parse_from_rfc3339(
                            &entry.revision.authorization_expires_at,
                        )
                        .is_ok_and(|expires| expires.with_timezone(&Utc) > now)
                    })
                    .map(|entry| entry.request.candidate_did.as_str())
                    .collect();
                Some(Ok(distinct.len()))
            }
            EnrollmentAuthorityState::Failed(error) => Some(Err(Arc::clone(error))),
        }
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

/// Authority rows plus the applied pairing witness that a route receipt
/// records.
const ENROLLMENT_SWEEP_COLLECTIONS: [&str; 9] = [
    "Network",
    "NetworkEnrollmentRequest",
    "NetworkEnrollmentDecision",
    "NetworkAuthorizationRevision",
    "NetworkEnrollmentRouteReceipt",
    "PeerPairingApplied",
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

/// Run the sole durable enrollment projection/effect loop. This loop publishes
/// its immutable projection and owns `source="enrollment"` data-plane rows.
pub async fn run_enrollment_reconciler(
    node: Arc<EmbeddedNode>,
    identity: Arc<dyn NodeIdentity>,
    mut owner: EnrollmentAuthorityOwner,
    intervals: P2pIntervals,
    cancel: CancellationToken,
) -> Result<()> {
    let store = GraphqlEnrollmentStore::new(node.clone(), identity.clone());
    let pairing_admin = EmbeddedRemoteP2pAdmin::new(node.clone());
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
    let mut interval = nuclei::time::interval(intervals.pairing_sweep);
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
            &pairing_admin,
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
    pairing_admin: &EmbeddedRemoteP2pAdmin,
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

    if let Err(error) = reconcile_data_plane(node, identity.did(), store, &projection).await {
        publish_failed(sender, &error);
        tracing::warn!(error = %error, "enrollment data-plane reconciliation failed; will retry");
    }
    if let Err(error) =
        record_applied_route_receipts(node, identity, store, pairing_admin, &projection).await
    {
        tracing::warn!(error = %error, "enrollment route receipt publication failed; will retry");
    }
    retry_terminal_delivery(store, &projection, delivery_tracker).await;
    loaded_fresh
}

async fn record_applied_route_receipts(
    node: &Arc<EmbeddedNode>,
    identity: &Arc<dyn NodeIdentity>,
    store: &GraphqlEnrollmentStore,
    pairing_admin: &EmbeddedRemoteP2pAdmin,
    projection: &EnrollmentProjection,
) -> Result<()> {
    for active in &projection.active {
        if active.route_receipt_doc_id.is_some() {
            continue;
        }
        let peer_id = &active.request.candidate_peer;
        let pairing_store = GraphqlPairingStateStore::for_enrollment_materialization(
            node.clone(),
            identity.clone(),
            super::EnrollmentEndpointEntry {
                desired_id: active.request.candidate_peer.clone(),
                peer_id: active.request.candidate_peer.clone(),
                node_did: active.request.candidate_did.clone(),
                address: active.request.candidate_ticket.clone(),
                request_digest: active.request.request_digest.clone(),
                authorization_sequence: active.revision.sequence,
                authorization_expires_at: active.revision.authorization_expires_at.clone(),
            },
        );
        let Some(desired) = pairing_store.load_desired(peer_id).await? else {
            continue;
        };
        let applied = pairing_store.load_applied(peer_id).await?;
        if !applied.enrollment.binds(
            &active.request.request_digest,
            active.revision.sequence,
            &active.revision.authorization_expires_at,
        ) || !applied.duplicate_doc_ids.is_empty()
            || !desired_route_is_applied(&desired, &applied.state)
            || !observe_owned_pairing_live_matches(pairing_admin, &desired, &applied.state).await?
        {
            continue;
        }
        store.record_applied_route(active, Utc::now()).await?;
    }
    Ok(())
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

#[derive(Debug, Clone, PartialEq, Eq)]
struct EnrollmentRoute {
    peer_id: String,
    member_did: String,
    address: String,
    request_digest: String,
    authorization_sequence: u64,
    authorization_expires_at: String,
}

fn desired_routes(projection: &EnrollmentProjection) -> BTreeMap<String, EnrollmentRoute> {
    desired_routes_at(projection, Utc::now())
}

fn desired_routes_at(
    projection: &EnrollmentProjection,
    now: chrono::DateTime<Utc>,
) -> BTreeMap<String, EnrollmentRoute> {
    projection
        .active
        .iter()
        .filter(|active| {
            active.request.profile == CLIENT_TEMPLATE
                && gents_protocol::enrollment::authorization_lease_is_fresh_at(
                    &active.revision.authorization_expires_at,
                    now,
                )
        })
        .map(|active| {
            let route = EnrollmentRoute {
                peer_id: active.request.candidate_peer.clone(),
                member_did: active.request.candidate_did.clone(),
                address: active.request.candidate_ticket.clone(),
                request_digest: active.request.request_digest.clone(),
                authorization_sequence: active.revision.sequence,
                authorization_expires_at: active.revision.authorization_expires_at.clone(),
            };
            (route.peer_id.clone(), route)
        })
        .collect()
}

async fn reconcile_data_plane(
    node: &std::sync::Arc<EmbeddedNode>,
    local_did: &str,
    store: &GraphqlEnrollmentStore,
    projection: &EnrollmentProjection,
) -> Result<()> {
    anyhow::ensure!(
        node.node_identity_did() == Some(local_did),
        "enrollment reconciler has another runtime identity"
    );
    let runtime = identity::Did::new(local_did)?;
    let access = gents_store::config_client::ConfigAccess::local_as(node.clone(), runtime.clone());
    let (response, owned) = access
        .transact_readonly("p2p.query_enrollment_routes", |txn| {
            let runtime = &runtime;
            Box::pin(async move {
                let read = {
                    use gents_protocol::document_query::{
                        fields::peer_pairing_desired as fields, Query, Selection,
                    };
                    Query::select(
                        Selection::doc_id()
                            .field(fields::PEER_ID)
                            .field(fields::NODE_DID)
                            .field(fields::ACTOR_DID)
                            .field(fields::TEMPLATE)
                            .field(fields::SOURCE)
                            .field(fields::COLLECTIONS)
                            .field(fields::REPLICATOR_ADDRESSES)
                            .field(fields::ENROLLMENT_REQUEST_DIGEST)
                            .field(fields::ENROLLMENT_AUTHORIZATION_SEQUENCE)
                            .field(fields::ENROLLMENT_AUTHORIZATION_EXPIRES_AT),
                    )
                    .render()
                };
                let response = txn.run_local_response(&read).await?;
                let ids = rows::<serde_json::Value>(&response, "PeerPairingDesired")?
                    .into_iter()
                    .map(|row| {
                        row["_docID"]
                            .as_str()
                            .map(str::to_owned)
                            .context("desired route has no ID")
                    })
                    .collect::<Result<Vec<_>>>()?;
                let owners = if ids.is_empty() {
                    Vec::new()
                } else {
                    txn.document_owners("PeerPairingDesired", &ids).await?
                };
                anyhow::ensure!(
                    owners.len() == ids.len(),
                    "desired route ownership is incomplete"
                );
                let owned = owners
                    .into_iter()
                    .filter(|row| row.visible && row.owner.as_ref() == Some(runtime))
                    .map(|row| row.doc_id)
                    .collect::<BTreeSet<_>>();
                Ok::<_, anyhow::Error>((response, owned))
            })
        })
        .await?;
    let existing = rows::<EnrollmentRouteRow>(&response, "PeerPairingDesired")?;
    let desired = desired_routes(projection);
    let client = resolve_template(CLIENT_TEMPLATE).context("client template is missing")?;
    let client_collections = client
        .collections
        .iter()
        .map(|collection| collection.to_string())
        .collect::<BTreeSet<_>>();

    let mut seen = BTreeSet::new();
    let duplicate_peers = existing
        .iter()
        .filter_map(|row| (!seen.insert(row.peer_id.clone())).then_some(row.peer_id.clone()))
        .collect::<BTreeSet<_>>();

    let foreign_peers = existing
        .iter()
        .filter(|row| {
            row.source.as_deref() != Some(SOURCE_ENROLLMENT)
                || row.actor_did.as_deref() != Some(local_did)
                || !owned.contains(&row.doc_id)
        })
        .map(|row| row.peer_id.clone())
        .collect::<BTreeSet<_>>();
    let enrollment_rows = existing
        .into_iter()
        .filter(|row| {
            row.source.as_deref() == Some(SOURCE_ENROLLMENT)
                && row.actor_did.as_deref() == Some(local_did)
                && owned.contains(&row.doc_id)
        })
        .map(|row| (row.peer_id.clone(), row))
        .collect::<BTreeMap<_, _>>();

    for (peer_id, route) in &desired {
        if foreign_peers.contains(peer_id) {
            tracing::warn!(
                peer_id,
                "enrollment route is blocked by another base-route owner"
            );
            continue;
        }
        // A durable revoke or superseding generation can commit after the sweep
        // projection was loaded; reload through the authority store at the
        // write boundary and compare the complete signed generation.
        let fresh_projection = match store.load_projection().await {
            Ok(projection) => projection,
            Err(error) => {
                // Fail closed: remove every row this owner can identify so a
                // stale materialization cannot keep granting route admission.
                for stale_peer_id in enrollment_rows.keys() {
                    delete_enrollment_route(node, stale_peer_id).await?;
                }
                return Err(error.context("reload enrollment authority before route publication"));
            }
        };
        let fresh =
            exact_authorization_fence(&fresh_projection, &route.member_did, &route.peer_id)?;
        if !fresh
            .as_ref()
            .is_some_and(|fence| enrollment_route_matches_fence(route, fence))
        {
            if enrollment_rows.contains_key(peer_id) {
                delete_enrollment_route(node, peer_id).await?;
            }
            continue;
        }
        let current = enrollment_rows.get(peer_id);
        if !duplicate_peers.contains(peer_id)
            && current.is_some_and(|row| {
                row.matches(local_did, route, CLIENT_TEMPLATE, &client_collections)
            })
        {
            continue;
        }
        let decision = store.decision_guard().await;
        let written = gents_store::config_client::ConfigAccess::transact_local_write(
            node,
            Some(runtime.clone()),
            "p2p.upsert_enrollment_route",
            |txn| {
                let client_collections = &client_collections;
                Box::pin(async move {
                    let fresh = store.load_projection_in_txn(txn).await?;
                    if !exact_authorization_fence(&fresh, &route.member_did, &route.peer_id)?
                        .is_some_and(|fence| enrollment_route_matches_fence(route, &fence))
                    {
                        return Ok(false);
                    }
                    super::materialize_enrollment_desired_in_txn(
                        txn,
                        local_did,
                        &super::EnrollmentEndpointEntry {
                            desired_id: route.peer_id.clone(),
                            peer_id: route.peer_id.clone(),
                            node_did: route.member_did.clone(),
                            address: route.address.clone(),
                            request_digest: route.request_digest.clone(),
                            authorization_sequence: route.authorization_sequence,
                            authorization_expires_at: route.authorization_expires_at.clone(),
                        },
                        client_collections,
                    )
                    .await?;
                    Ok::<_, anyhow::Error>(true)
                })
            },
        )
        .await?;
        drop(decision);
        if !written && enrollment_rows.contains_key(peer_id) {
            delete_enrollment_route(node, peer_id).await?;
        }
    }
    for peer_id in enrollment_rows.keys() {
        if desired.contains_key(peer_id) {
            continue;
        }
        delete_enrollment_route(node, peer_id).await?;
    }
    Ok(())
}

fn enrollment_route_matches_fence(
    route: &EnrollmentRoute,
    fence: &EnrollmentAuthorizationFence,
) -> bool {
    route.peer_id == fence.member_peer
        && route.member_did == fence.member_did
        && route.address == fence.member_ticket
        && route.request_digest == fence.request_digest
        && route.authorization_sequence == fence.authorization_sequence
        && route.authorization_expires_at == fence.authorization_expires_at
}

async fn delete_enrollment_route(node: &std::sync::Arc<EmbeddedNode>, peer_id: &str) -> Result<()> {
    let runtime = identity::Did::new(
        node.node_identity_did()
            .context("enrollment runtime identity missing")?,
    )?;
    let access = gents_store::config_client::ConfigAccess::local_as(node.clone(), runtime.clone());
    let mutation = delete_enrollment_route_mutation(peer_id, runtime.as_str());
    let route_query = {
        use gents_protocol::document_query::{
            fields::peer_pairing_desired as fields, Filter, Query, Selection,
        };
        Query::select(Selection::doc_id())
            .filter(Filter::eq(fields::PEER_ID, peer_id))
            .filter(Filter::eq(fields::NODE_DID, runtime.as_str()))
            .filter(Filter::eq(fields::ACTOR_DID, runtime.as_str()))
            .filter(Filter::eq(fields::SOURCE, "enrollment"))
            .render()
    };
    access
        .transact_write("p2p.retract_enrollment_route_fenced", |txn| {
            let runtime = &runtime;
            let mutation = &mutation;
            let route_query = &route_query;
            Box::pin(async move {
                txn.validate_runtime_actor(runtime)?;
                let response = txn.run(route_query).await?;
                let ids = gents_protocol::graphql::graphql_rows_from_response(
                    &response,
                    "PeerPairingDesired",
                )
                .into_iter()
                .map(|row| {
                    row["_docID"]
                        .as_str()
                        .map(str::to_owned)
                        .context("desired route has no ID")
                })
                .collect::<Result<Vec<_>>>()?;
                if !ids.is_empty() {
                    let owners = txn.document_owners("PeerPairingDesired", &ids).await?;
                    anyhow::ensure!(
                        owners.len() == ids.len()
                            && owners
                                .iter()
                                .all(|row| row.visible && row.owner.as_ref() == Some(runtime)),
                        "desired route has another native owner"
                    );
                }
                txn.execute(mutation).await?;
                Ok::<_, anyhow::Error>(())
            })
        })
        .await
}

fn delete_enrollment_route_mutation(peer_id: &str, node_did: &str) -> String {
    let peer_id = gents_store::graphql::escape_graphql_string(peer_id);
    let node_did = gents_store::graphql::escape_graphql_string(node_did);
    format!(
        r#"mutation {{
            delete_PeerPairingDesired(
                filter: {{ peer_id: {{ _eq: "{peer_id}" }}, node_did: {{_eq: "{node_did}"}}, actor_did: {{_eq: "{node_did}"}}, source: {{ _eq: "enrollment" }} }}
            ) {{ _docID }}
        }}"#
    )
}

#[derive(Debug, Deserialize)]
struct EnrollmentRouteRow {
    #[serde(rename = "_docID")]
    doc_id: String,
    peer_id: String,
    node_did: Option<String>,
    actor_did: Option<String>,
    template: Option<String>,
    source: Option<String>,
    collections: Option<Vec<String>>,
    replicator_addresses: Option<Vec<String>>,
    enrollment_request_digest: Option<String>,
    enrollment_authorization_sequence: Option<i64>,
    enrollment_authorization_expires_at: Option<String>,
}

impl EnrollmentRouteRow {
    fn matches(
        &self,
        local_did: &str,
        route: &EnrollmentRoute,
        template: &str,
        collections: &BTreeSet<String>,
    ) -> bool {
        self.node_did.as_deref() == Some(local_did)
            && self.template.as_deref() == Some(template)
            && self.source.as_deref() == Some(SOURCE_ENROLLMENT)
            && self.enrollment_request_digest.as_deref() == Some(&route.request_digest)
            && self.enrollment_authorization_sequence == Some(route.authorization_sequence as i64)
            && self.enrollment_authorization_expires_at.as_deref()
                == Some(&route.authorization_expires_at)
            && self
                .collections
                .as_ref()
                .map(|values| values.iter().cloned().collect::<BTreeSet<_>>())
                .as_ref()
                == Some(collections)
            && self.replicator_addresses.as_deref() == Some(std::slice::from_ref(&route.address))
    }
}

#[cfg(any(test, feature = "test-fixtures"))]
pub mod test_support;

#[cfg(test)]
mod revocation_race_tests;

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use super::test_support::{
        active_enrollment, projection_with_active, projection_with_revoked, ScriptedProjection,
        ScriptedProjectionReader,
    };
    use super::*;
    use gents_store::identity::KeyIdentity;

    #[nuclei::test]
    async fn signed_enrollment_reconciles_the_local_pairing_witness_without_replicating_it() {
        use crate::p2p_reconcile::embedded_impl::push_documents_to_peer;
        use crate::p2p_reconcile::embedded_impl::tests::fixtures::{
            runtime_http_test_node, wait_for_active_peer, wait_for_peer_info,
        };
        use crate::p2p_reconcile::{PairingFilters, RemoteP2pAdmin};
        use crate::test_support::enrollment::authorize_enrollment_peer;
        use defra_p2p_adapter::P2pDocumentRequest;
        use gents_store::config_client::ConfigAccess;
        use gents_store::graphql::escape_graphql_string;
        use gents_store::identity::NodeIdentity;

        let keys = tempfile::tempdir().unwrap();
        let admin: Arc<dyn NodeIdentity> =
            Arc::new(KeyIdentity::load_or_create(keys.path().join("admin.key"), None).unwrap());
        let member: Arc<dyn NodeIdentity> =
            Arc::new(KeyIdentity::load_or_create(keys.path().join("member.key"), None).unwrap());
        let (receiver_test, _) = runtime_http_test_node(admin.as_ref()).await;
        let (sender_test, _) = runtime_http_test_node(member.as_ref()).await;
        let receiver = &receiver_test.node;
        let sender = &sender_test.node;
        for node in [receiver, sender] {
            let schema = node.get_collection("PeerPairingDesired").unwrap().unwrap();
            assert!(
                schema.indexes.iter().any(|index| {
                    index.unique && index.fields.len() == 1 && index.fields[0].name == "peer_id"
                }),
                "the fixture must retain the production unique index"
            );
        }
        let sender_admin = EmbeddedRemoteP2pAdmin::new(sender.clone());
        let receiver_admin = EmbeddedRemoteP2pAdmin::new(receiver.clone());
        let sender_addresses = wait_for_peer_info(&sender_admin).await;
        let receiver_addresses = wait_for_peer_info(&receiver_admin).await;
        sender_admin.connect(&receiver_addresses).await.unwrap();
        wait_for_active_peer(&sender_admin).await;
        wait_for_active_peer(&receiver_admin).await;
        let peer = sender.p2p().unwrap().local_peer_id().await.unwrap();
        let ticket = sender
            .p2p()
            .unwrap()
            .shareable_address()
            .await
            .unwrap()
            .unwrap();
        // Enrollment publication needs the receiver's own Node, written as the
        // runtime identity so the document is owned by that identity.
        gents_store::config_client::ConfigAccess::local_as(
            receiver.clone(),
            ::identity::Did::new(admin.did()).unwrap(),
        )
        .write(
            "test.enrollment.admin_node",
            &format!(
                r#"mutation {{ create_Node(input: {{node_did: "{}"}}) {{_docID}} }}"#,
                escape_graphql_string(admin.did())
            ),
        )
        .await
        .unwrap();
        authorize_enrollment_peer(
            receiver.clone(),
            &format!("network-{}", uuid::Uuid::new_v4()),
            "final admission test",
            admin.clone(),
            member.clone(),
            &peer,
            &ticket,
        )
        .await;
        let store = GraphqlEnrollmentStore::new(receiver.clone(), admin.clone());
        let projection = store.load_projection().await.unwrap();
        let signed = exact_authorization_fence(&projection, member.did(), &peer)
            .unwrap()
            .expect("current signed enrollment");
        assert_eq!(signed.authorization_sequence, 1);

        // Desired pairing is runtime-local state: P2P carries only discovery
        // and enrollment, so neither a replicator nor a selected push can merge
        // a remote twin into the receiver's uniquely indexed witness.
        let mut ids = Vec::new();
        for (node, owner, digest) in [
            (receiver, &admin, "previous-request-a"),
            (sender, &member, "previous-request-b"),
        ] {
            let input = serde_json::json!({
                "peer_id": peer, "node_did": admin.did(), "actor_did": owner.did(), "source": "enrollment",
                "template": "client", "collections": ["PeerRegistry"], "profiles": null,
                "replicator_addresses": ["previous-address"],
                "enrollment_request_digest": digest, "enrollment_authorization_sequence": 1,
                "enrollment_authorization_expires_at": signed.authorization_expires_at, "parent_linked": false,
            });
            // Each runtime owns the desired route it writes.
            let response = ConfigAccess::transact_local_write(
                node, Some(::identity::Did::new(owner.did()).unwrap()), "test.desired.seed_unique_replica", |txn| {
                    let input = input.clone();
                    Box::pin(async move {
                        txn.execute_with_variables(
                            "mutation($input: PeerPairingDesiredMutationInputArg!) { create_PeerPairingDesired(input: $input) { _docID } }",
                            &serde_json::json!({"input": input}),
                        ).await
                    })
                },
            ).await.unwrap();
            ids.push(
                gents_store::graphql::created_doc_id(&response, "PeerPairingDesired").unwrap(),
            );
        }
        let refused = receiver_admin
            .add_replicator(
                &sender_addresses,
                &["PeerPairingDesired".into()],
                &PairingFilters::default(),
            )
            .await;
        assert!(
            matches!(
                refused,
                Err(crate::p2p_reconcile::RemoteP2pAdminError::RuntimeLocalCollection(ref name))
                    if name == "PeerPairingDesired"
            ),
            "{refused:?}"
        );
        let receiver_peer = receiver.p2p().unwrap().local_peer_id().await.unwrap();
        let pushed = push_documents_to_peer(
            sender,
            &receiver_peer,
            vec![P2pDocumentRequest {
                collection: "PeerPairingDesired".into(),
                doc_id: ids[1].clone(),
            }],
        )
        .await;
        assert!(pushed.is_err(), "desired pairing reached the P2P transport");
        sender.shutdown().await.expect("node shutdown");
        let access = ConfigAccess::local(receiver.clone());
        const ROWS: &str = "{ PeerPairingDesired { _docID peer_id node_did source template collections profiles replicator_addresses enrollment_request_digest enrollment_authorization_sequence enrollment_authorization_expires_at created_at updated_at } }";
        let before = access.execute(ROWS).await.unwrap();
        let before_rows = before["data"]["PeerPairingDesired"].as_array().unwrap();
        assert_eq!(before_rows.len(), 1, "no remote twin was merged");
        assert_eq!(before_rows[0]["_docID"], ids[0]);

        // Exercise the production caller: the signed projection is reloaded and
        // fenced inside the same transaction as the canonical witness.
        reconcile_data_plane(receiver, admin.did(), &store, &projection)
            .await
            .unwrap();
        let after = access.execute(ROWS).await.unwrap();
        let after_rows = after["data"]["PeerPairingDesired"].as_array().unwrap();
        assert_eq!(after_rows.len(), 1);
        let canonical = &after_rows[0];
        assert_eq!(canonical["_docID"], ids[0]);
        assert_eq!(canonical["node_did"], admin.did());
        assert_eq!(
            canonical["enrollment_request_digest"],
            signed.request_digest
        );
        assert_eq!(
            canonical["enrollment_authorization_sequence"],
            signed.authorization_sequence
        );
        assert_eq!(
            canonical["enrollment_authorization_expires_at"],
            signed.authorization_expires_at
        );
        assert_eq!(
            canonical["replicator_addresses"],
            serde_json::json!([ticket])
        );
        reconcile_data_plane(receiver, admin.did(), &store, &projection)
            .await
            .unwrap();
        assert_eq!(
            access.execute(ROWS).await.unwrap(),
            after,
            "a repeated sweep preserves the witness"
        );
        let runtime = ConfigAccess::local_as(receiver.clone(), admin.did().parse().unwrap());
        let grant = serde_json::json!({
            "request_id": projection.active[0].request.request_id,
            "member_did": member.did(),
            "requested": ["node-administrator"],
            "tuples": ["node-administrator"],
            "granted_at": chrono::Utc::now().to_rfc3339(),
        });
        runtime.write_with_variables(
            "test.enrollment.sweep_receipt",
            "mutation($input: NetworkEnrollmentGrantMutationInputArg!) { create_NetworkEnrollmentGrant(input: $input) { _docID } }",
            &serde_json::json!({"input": grant}),
        ).await.unwrap();
        let expiry = chrono::DateTime::parse_from_rfc3339(&signed.authorization_expires_at)
            .unwrap()
            .timestamp();
        for (wall, lapsed) in [(expiry - 1, false), (expiry, true)] {
            store.withdraw_lapsed_memberships(|| wall).await.unwrap();
            let receipts =
                gents_store::identity::load_enrollment_grant_receipts(&runtime, member.did())
                    .await
                    .unwrap();
            let [receipt] = receipts.as_slice() else {
                panic!("expected one enrollment receipt")
            };
            assert_eq!((receipt.withdrawn, receipt.owed), (lapsed, lapsed));
        }
        receiver.shutdown().await.expect("node shutdown");
    }

    #[test]
    fn client_route_requires_a_fresh_client_profile() {
        let now = "2030-01-01T00:00:00Z".parse().unwrap();
        let client = active_enrollment(1, "2031-01-01T00:00:00Z");
        let projection = projection_with_active(client.clone());
        assert!(desired_routes_at(&projection, now).contains_key(&client.request.candidate_peer));

        for profile in ["pack:example/game", "peer", ""] {
            let mut other = client.clone();
            other.request.profile = profile.into();
            assert!(desired_routes_at(&projection_with_active(other), now).is_empty());
        }
        let expired = active_enrollment(2, "2029-01-01T00:00:00Z");
        assert!(desired_routes_at(&projection_with_active(expired), now).is_empty());
    }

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
    fn enrollment_route_delete_remains_scoped_to_its_source() {
        let delete = delete_enrollment_route_mutation("peer-\"\\", "node");
        assert!(delete.contains("source: { _eq: \"enrollment\" }"));
        assert!(delete.contains("peer-\\\"\\\\"));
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
        for non_projection in ["col_PeerPairingApplied_id", "col_EnrollmentRenewalOffer_id"] {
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
