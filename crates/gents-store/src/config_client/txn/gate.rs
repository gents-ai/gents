use rapidhash::{HashMapExt, RapidHashMap};
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, Weak};
use std::time::{Duration, Instant};

use defra_node::Node as EmbeddedNode;
use futures::future::BoxFuture;
use tracing::{instrument::WithSubscriber, Instrument};

#[cfg(any(test, feature = "test-fixtures"))]
use super::fault_injection::{LOCAL_OPERATION_PAUSE, WRITE_GATE_OBSERVATION};
use super::native::ensure_not_reentrant_embedded_write;
use super::{retry, ConfigClientError, Result, EMBEDDED_TRANSACTION_STORAGE_STEP_TIMEOUT};
use crate::config_client::write_telemetry::{record_slow_native_phase, WriteOperation};

pub(super) struct MutationWriteGate {
    pub(super) permits: Arc<nuclei::sync::Semaphore>,
    pub(super) owners: StdMutex<RapidHashMap<u64, MutationWriteOwner>>,
    next_lease_id: AtomicU64,
    pub(super) pending_acquires: StdMutex<RapidHashMap<u64, PendingWriteAcquire>>,
    next_pending_acquire_id: AtomicU64,
    pub(super) store_claim: StdMutex<Option<Arc<StoreClaim>>>,
    assignment_locks: StdMutex<RapidHashMap<String, Weak<nuclei::sync::Mutex<()>>>>,
}

pub(super) const MUTATION_WRITE_GATE_CAPACITY: usize = 64;

pub(super) struct StoreClaim {
    pub(super) node: Arc<EmbeddedNode>,
    /// Taken by [`LocalConfigAccess::release_store`] once the node's shutdown
    /// returned, so the release does not wait for every other owner of the
    /// node's write gate; otherwise it goes with the claim's last owner.
    lock: StdMutex<Option<crate::local::home::StoreLock>>,
}

/// Embedded access plus a node-scoped store claim held across Gents-owned native operations.
#[derive(Clone)]
pub struct LocalConfigAccess {
    pub(crate) node: Arc<EmbeddedNode>,
    pub(super) gate: Arc<MutationWriteGate>,
    pub(super) identity: Option<identity::Did>,
    pub(super) agent_signer: Option<crate::identity::ManagedAgentSigner>,
    pub(super) client_signed_writes: bool,
    /// The client-signed endpoint served by this same node; writes that
    /// require client signing travel through it as the endpoint's principal.
    pub(crate) client_endpoint: Option<crate::config_client::GraphqlEndpoint>,
    /// The runtime key's derivation proof, held only by an access its host
    /// built with that key; staging as an Agent requires it.
    pub(super) agent_proof: Option<crate::identity::RuntimeAgentProof>,
    pub(super) client_authorization:
        Option<crate::config_client::client_authentication::ClientAuthorization>,
    pub(super) presented_delegation: Option<crate::config_client::user_write::PresentedDelegation>,
}

impl LocalConfigAccess {
    pub(crate) fn assignment_lock(&self, key: &str) -> Arc<nuclei::sync::Mutex<()>> {
        let mut locks = self
            .gate
            .assignment_locks
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        locks.retain(|_, lock| lock.strong_count() > 0);
        let entry = locks.entry(key.to_owned()).or_default();
        if let Some(lock) = entry.upgrade() {
            return lock;
        }
        let lock = Arc::new(nuclei::sync::Mutex::new(()));
        *entry = Arc::downgrade(&lock);
        lock
    }

    pub(crate) fn new(node: Arc<EmbeddedNode>) -> Self {
        let gate = mutation_write_gate(&node);
        Self {
            node,
            gate,
            identity: None,
            agent_signer: None,
            client_signed_writes: false,
            client_endpoint: None,
            agent_proof: None,
            client_authorization: None,
            presented_delegation: None,
        }
    }

    /// Attach the runtime key's derivation proof when it is this node's key.
    pub(crate) fn attach_agent_proof(&mut self, proof: crate::identity::RuntimeAgentProof) -> bool {
        if self.node.node_identity_did() != Some(proof.runtime_did()) {
            return false;
        }
        self.agent_proof = Some(proof);
        true
    }

    pub(crate) fn with_presented_delegation(
        mut self,
        presented: crate::config_client::user_write::PresentedDelegation,
    ) -> Self {
        self.presented_delegation = Some(presented);
        self
    }

    pub(crate) fn presented_delegation(
        &self,
    ) -> Option<crate::config_client::user_write::PresentedDelegation> {
        self.presented_delegation.clone()
    }

    pub(crate) fn with_identity(mut self, identity: identity::Did) -> Self {
        self.identity = Some(identity);
        self
    }

    pub(crate) fn with_agent_signer(mut self, signer: crate::identity::ManagedAgentSigner) -> Self {
        if let Some(proof) = signer.runtime_proof().cloned() {
            self.attach_agent_proof(proof);
        }
        self.agent_signer = Some(signer);
        self
    }

    pub(crate) fn attach_client_authorization(
        &mut self,
        authorization: crate::config_client::client_authentication::ClientAuthorization,
    ) -> Result<()> {
        if self.identity.as_ref() != Some(authorization.actor()) && self.agent_signer.is_none() {
            return Err(ConfigClientError::TransactionActorMismatch);
        }
        self.client_authorization = Some(authorization);
        Ok(())
    }

    pub(crate) fn request_context(&self) -> defra_core::RequestContext {
        crate::config_client::client_authentication::ClientAuthorization::request_context(
            self.client_authorization.as_ref(),
            self.identity.clone(),
        )
    }

    pub(crate) fn require_client_signed_writes(&mut self) {
        self.client_signed_writes = true;
    }

    pub(crate) fn route_client_signed_writes(
        &mut self,
        endpoint: crate::config_client::GraphqlEndpoint,
    ) {
        self.client_signed_writes = true;
        self.client_endpoint = Some(endpoint);
    }

    pub(crate) fn client_endpoint(&self) -> Option<&crate::config_client::GraphqlEndpoint> {
        self.client_endpoint
            .as_ref()
            .filter(|_| self.client_signed_writes)
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    #[doc(hidden)]
    pub fn has_agent_signer(&self) -> bool {
        self.agent_signer.is_some()
    }

    pub fn identity(&self) -> Option<&identity::Did> {
        self.identity.as_ref()
    }

    pub(crate) fn agent_signer(&self) -> Option<crate::identity::ManagedAgentSigner> {
        self.agent_signer.clone()
    }

    /// Native actor operations preserve the verified User delegation or the
    /// Node/Agent's own signer. This does not authorize a document write.
    pub(crate) fn require_actor_signer(&self) -> Result<()> {
        if self
            .client_authorization
            .as_ref()
            .is_some_and(|caller| self.identity.as_ref() == Some(caller.actor()))
        {
            return Ok(());
        }

        self.require_mutation_signer()
    }

    pub(crate) fn require_mutation_signer(&self) -> Result<()> {
        if self.client_signed_writes {
            return Err(ConfigClientError::EmbeddedClientSigningUnavailable);
        }
        require_mutation_signer(
            &self.node,
            self.identity.as_ref(),
            self.agent_signer.as_ref(),
        )
    }

    pub(crate) fn claimed(
        node: Arc<EmbeddedNode>,
        lock: crate::local::home::StoreLock,
    ) -> Result<Self> {
        let gate = mutation_write_gate(&node);
        gate.attach_store_claim(Arc::clone(&node), lock)?;
        Ok(Self {
            node,
            gate,
            identity: None,
            agent_signer: None,
            client_signed_writes: false,
            client_endpoint: None,
            agent_proof: None,
            client_authorization: None,
            presented_delegation: None,
        })
    }

    pub fn node(&self) -> &Arc<EmbeddedNode> {
        &self.node
    }

    /// Declares the store claim releasing (see
    /// [`crate::local::home::StoreLock::declare_releasing`]) and returns the
    /// notice of its release. The claim is released by [`Self::release_store`]
    /// or when the last owner of this node's write gate drops it, and in
    /// either case only once the node's storage engine has let go of the data
    /// directory (Lean `StoreHandoff.mayRelease`). `None` for an access
    /// without a claim, or one whose claim was already released.
    pub fn begin_store_release(&self) -> Option<crate::local::home::StoreRelease> {
        let claim = self.gate.store_claim()?;
        let lock = claim
            .lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let lock = lock.as_ref()?;
        if let Err(error) = lock.declare_releasing() {
            tracing::warn!(%error, "declaring the store release failed; an opener meanwhile is refused");
        }
        Some(lock.release_notice())
    }

    /// Releases the store claim once the node's shutdown has returned,
    /// whoever else still owns the node's write gate (`tla/StoreHandoff.tla`
    /// `ReleaseByShutdownOwner`). The store lock itself goes once the last
    /// handle of the node drops its storage engine.
    pub fn release_store(&self) {
        let Some(claim) = self.gate.store_claim() else {
            return;
        };
        let lock = claim
            .lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        drop(lock);
    }

    pub(crate) async fn run_owned<T, E, F, Fut>(&self, operation: F) -> Result<T, E>
    where
        T: Send + 'static,
        E: From<ConfigClientError> + Send + 'static,
        F: FnOnce(Arc<EmbeddedNode>) -> Fut + Send + 'static,
        Fut: Future<Output = Result<T, E>> + Send + 'static,
    {
        let slot = Arc::new(StdMutex::new(None::<Result<T, E>>));
        let slot_for_task = Arc::clone(&slot);
        let receive = self.spawn_owned_erased(Box::new(move |node| {
            Box::pin(async move {
                let result = operation(node).await;
                *slot_for_task
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(result);
            })
        }));
        await_owned_erased(receive).await.map_err(E::from)?;
        let result = slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
            .expect("owned local operation stores its result before completion");
        result
    }

    #[inline(never)]
    fn spawn_owned_erased(
        &self,
        operation: Box<dyn FnOnce(Arc<EmbeddedNode>) -> BoxFuture<'static, ()> + Send>,
    ) -> nuclei::sync::oneshot::Receiver<()> {
        let node = Arc::clone(&self.node);
        let gate = Arc::clone(&self.gate);
        let dispatcher = tracing::dispatcher::get_default(Clone::clone);
        let span = tracing::Span::current();
        #[cfg(any(test, feature = "test-fixtures"))]
        let local_operation_pause = LOCAL_OPERATION_PAUSE.try_with(Arc::clone).ok();
        let (send, receive) = nuclei::sync::oneshot::channel();
        nuclei::spawn(
            async move {
                #[cfg(any(test, feature = "test-fixtures"))]
                if let Some(pause) = local_operation_pause.as_ref() {
                    pause.reached.notify_one();
                    pause.release.notified().await;
                }
                operation(Arc::clone(&node)).await;
                drop(node);
                drop(gate);
                #[cfg(any(test, feature = "test-fixtures"))]
                if let Some(completed) = local_operation_pause
                    .as_ref()
                    .and_then(|pause| pause.completed.as_ref())
                {
                    completed.notify_one();
                }
                let _ = send.send(());
            }
            .with_subscriber(dispatcher)
            .instrument(span),
        )
        .detach();
        receive
    }
}

#[inline(never)]
fn await_owned_erased(
    receive: nuclei::sync::oneshot::Receiver<()>,
) -> std::pin::Pin<Box<dyn Future<Output = std::result::Result<(), ConfigClientError>> + Send + Sync>>
{
    Box::pin(async move {
        receive
            .await
            .map_err(ConfigClientError::OwnedOperationEnded)
    })
}

pub(super) fn require_mutation_signer(
    node: &EmbeddedNode,
    actor: Option<&identity::Did>,
    signer: Option<&crate::identity::ManagedAgentSigner>,
) -> Result<()> {
    validate_managed_signer(node, actor, signer)?;
    if let Some(actor) = actor {
        if node.node_identity_did() != Some(actor.as_str()) && signer.is_none() {
            return Err(ConfigClientError::ManagedAgentSignerRequired);
        }
    }
    Ok(())
}

pub(super) fn validate_managed_signer(
    node: &EmbeddedNode,
    actor: Option<&identity::Did>,
    signer: Option<&crate::identity::ManagedAgentSigner>,
) -> Result<()> {
    if let Some(signer) = signer {
        if actor.map(identity::Did::as_str) != Some(signer.did())
            || node.node_identity_did() != Some(signer.node_did())
        {
            return Err(ConfigClientError::TransactionActorMismatch);
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
pub(super) struct MutationWriteOwner {
    pub(super) operation: WriteOperation,
    acquired_at: Instant,
}

#[derive(Clone)]
pub(super) struct PendingWriteAcquire {
    operation: WriteOperation,
    task_id: Option<String>,
    span_name: Option<&'static str>,
    first_queued_at: Instant,
    last_polled_at: Instant,
}

struct PendingWriteAcquireRegistration {
    gate: Arc<MutationWriteGate>,
    id: u64,
    operation: WriteOperation,
    registered: bool,
}

impl PendingWriteAcquireRegistration {
    fn record_pending_poll(&mut self) {
        let now = Instant::now();
        let mut pending = self
            .gate
            .pending_acquires
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.registered = true;
        pending
            .entry(self.id)
            .and_modify(|entry| entry.last_polled_at = now)
            .or_insert_with(|| PendingWriteAcquire {
                operation: self.operation,
                task_id: nuclei::task::try_id().map(|id| id.to_string()),
                span_name: tracing::Span::current()
                    .metadata()
                    .map(|metadata| metadata.name()),
                first_queued_at: now,
                last_polled_at: now,
            });
    }
}

impl Drop for PendingWriteAcquireRegistration {
    fn drop(&mut self) {
        if self.registered {
            self.gate
                .pending_acquires
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(&self.id);
        }
    }
}

pub(super) struct OldestPendingWriteAcquire {
    pub(super) count: usize,
    pub(super) operation: WriteOperation,
    task_id: Option<String>,
    span_name: Option<&'static str>,
    wait_age: Duration,
    pub(super) last_poll_age: Duration,
}

pub(super) struct MutationWriteGuard {
    gate: Arc<MutationWriteGate>,
    _permit: nuclei::sync::OwnedSemaphorePermit,
    lease_id: u64,
}

impl Drop for MutationWriteGuard {
    fn drop(&mut self) {
        self.gate
            .owners
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&self.lease_id);
    }
}

impl MutationWriteGate {
    pub(super) fn new() -> Self {
        Self {
            permits: Arc::new(nuclei::sync::Semaphore::new(MUTATION_WRITE_GATE_CAPACITY)),
            owners: StdMutex::new(RapidHashMap::new()),
            next_lease_id: AtomicU64::new(1),
            pending_acquires: StdMutex::new(RapidHashMap::new()),
            next_pending_acquire_id: AtomicU64::new(1),
            store_claim: StdMutex::new(None),
            assignment_locks: StdMutex::new(RapidHashMap::new()),
        }
    }

    fn attach_store_claim(
        &self,
        node: Arc<EmbeddedNode>,
        lock: crate::local::home::StoreLock,
    ) -> Result<()> {
        let mut claim = self
            .store_claim
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if claim.is_some() {
            return Err(ConfigClientError::StoreClaimHeld);
        }
        *claim = Some(Arc::new(StoreClaim {
            node,
            lock: StdMutex::new(Some(lock)),
        }));
        Ok(())
    }

    pub(super) fn store_claim(&self) -> Option<Arc<StoreClaim>> {
        self.store_claim
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub(super) fn oldest_pending_acquire(&self) -> Option<OldestPendingWriteAcquire> {
        let now = Instant::now();
        let pending = self
            .pending_acquires
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let oldest = pending.values().min_by_key(|entry| entry.first_queued_at)?;
        Some(OldestPendingWriteAcquire {
            count: pending.len(),
            operation: oldest.operation,
            task_id: oldest.task_id.clone(),
            span_name: oldest.span_name,
            wait_age: now.saturating_duration_since(oldest.first_queued_at),
            last_poll_age: now.saturating_duration_since(oldest.last_polled_at),
        })
    }

    pub(super) async fn acquire(
        self: &Arc<Self>,
        operation: WriteOperation,
    ) -> Result<MutationWriteGuard> {
        ensure_not_reentrant_embedded_write(operation)?;
        let wait_started = Instant::now();
        let acquire = Arc::clone(&self.permits).acquire_owned();
        let mut acquire = std::pin::pin!(acquire);
        let mut registration = None;
        #[cfg(any(test, feature = "test-fixtures"))]
        let observation = WRITE_GATE_OBSERVATION.try_with(Arc::clone).ok();
        let acquire_future = std::future::poll_fn(|cx| match acquire.as_mut().poll(cx) {
            std::task::Poll::Pending => {
                if registration.is_none() {
                    let id = self.next_pending_acquire_id.fetch_add(1, Ordering::Relaxed);
                    registration = Some(PendingWriteAcquireRegistration {
                        gate: Arc::clone(self),
                        id,
                        operation,
                        registered: false,
                    });
                }
                registration
                    .as_mut()
                    .expect("pending acquisition is registered")
                    .record_pending_poll();
                #[cfg(any(test, feature = "test-fixtures"))]
                if let Some(observation) = observation.as_ref() {
                    if !observation.queued_fired.swap(true, Ordering::Relaxed) {
                        observation.queued.notify_one();
                    }
                }
                std::task::Poll::Pending
            }
            std::task::Poll::Ready(permit) => {
                registration.take();
                #[cfg(any(test, feature = "test-fixtures"))]
                if permit.is_ok() {
                    if let Some(observation) = observation.as_ref() {
                        observation.acquired.store(true, Ordering::Release);
                    }
                }
                std::task::Poll::Ready(permit)
            }
        });
        let guard =
            match nuclei::time::timeout(EMBEDDED_TRANSACTION_STORAGE_STEP_TIMEOUT, acquire_future)
                .await
            {
                Ok(Ok(permit)) => permit,
                Ok(Err(error)) => {
                    return Err(ConfigClientError::WriteGateClosed { error });
                }
                Err(_) => {
                    registration.take();
                    let (active_owner_count, owner) = {
                        let owners = self
                            .owners
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        (
                            owners.len(),
                            owners
                                .values()
                                .copied()
                                .min_by_key(|owner| owner.acquired_at),
                        )
                    };
                    let (owner_operation, owner_held_ms) = owner.map_or(("unknown", 0), |owner| {
                        (
                            owner.operation.as_str(),
                            u64::try_from(owner.acquired_at.elapsed().as_millis())
                                .unwrap_or(u64::MAX),
                        )
                    });
                    let pending = self.oldest_pending_acquire();
                    let (
                        pending_count,
                        oldest_wait_operation,
                        oldest_wait_age_ms,
                        oldest_wait_last_poll_age_ms,
                        oldest_wait_task_id,
                        oldest_wait_span,
                    ) = pending
                        .as_ref()
                        .map_or((0, "none", 0, 0, None, None), |pending| {
                            (
                                pending.count,
                                pending.operation.as_str(),
                                u64::try_from(pending.wait_age.as_millis()).unwrap_or(u64::MAX),
                                u64::try_from(pending.last_poll_age.as_millis())
                                    .unwrap_or(u64::MAX),
                                pending.task_id.as_deref(),
                                pending.span_name,
                            )
                        });
                    let owner_status = if active_owner_count > 0 {
                        "tracked_owners"
                    } else if pending_count > 0 {
                        "no_tracked_owner; semaphore capacity may be reserved for a pending acquire"
                    } else {
                        "no_tracked_owner_or_pending_acquire"
                    };
                    tracing::error!(
                        phase = "write-gate acquisition",
                        waiting_operation = operation.as_str(),
                        owner_operation,
                        owner_held_ms,
                        active_owner_count,
                        owner_status,
                        pending_acquire_count = pending_count,
                        oldest_wait_operation,
                        oldest_wait_age_ms,
                        oldest_wait_last_poll_age_ms,
                        oldest_wait_task_id = oldest_wait_task_id.unwrap_or("unknown"),
                        oldest_wait_span = oldest_wait_span.unwrap_or("unknown"),
                        timeout_ms =
                            u64::try_from(EMBEDDED_TRANSACTION_STORAGE_STEP_TIMEOUT.as_millis())
                                .unwrap_or(u64::MAX),
                        "embedded DefraDB canonical write admission timed out"
                    );
                    return Err(retry::transaction_storage_failure(
                        ConfigClientError::WriteAdmissionTimeout {
                            operation: operation.as_str(),
                            timeout: EMBEDDED_TRANSACTION_STORAGE_STEP_TIMEOUT,
                            active_owner_count,
                            owner_operation,
                            owner_held_ms,
                        },
                    ));
                }
            };
        record_slow_native_phase(
            Some(operation.as_str()),
            "gate_wait",
            wait_started.elapsed(),
        );
        let lease_id = self.next_lease_id.fetch_add(1, Ordering::Relaxed);
        self.owners
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(
                lease_id,
                MutationWriteOwner {
                    operation,
                    acquired_at: Instant::now(),
                },
            );
        Ok(MutationWriteGuard {
            gate: Arc::clone(self),
            _permit: guard,
            lease_id,
        })
    }
}

/// The node's current write gate. Held weakly: the gate's store claim keeps
/// the node and its store lock, which go with the gate's last owner.
#[derive(Default)]
struct MutationWriteGateSlot(StdMutex<Weak<MutationWriteGate>>);

pub(super) fn mutation_write_gate(node: &Arc<EmbeddedNode>) -> Arc<MutationWriteGate> {
    let slot = crate::node_extension::attached_or_default::<MutationWriteGateSlot>(node);
    let mut current = slot
        .0
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(gate) = current.upgrade() {
        return gate;
    }
    let gate = Arc::new(MutationWriteGate::new());
    *current = Arc::downgrade(&gate);
    gate
}

pub(super) fn existing_mutation_write_gate(node: &EmbeddedNode) -> Option<Arc<MutationWriteGate>> {
    crate::node_extension::attached::<MutationWriteGateSlot>(node)?
        .0
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .upgrade()
}
