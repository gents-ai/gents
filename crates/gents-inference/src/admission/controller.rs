use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use defra_node::Node as EmbeddedNode;
use nuclei::sync::CancellationToken;
use nuclei::sync::{OwnedSemaphorePermit, Semaphore, TryAcquireError};

use super::client::AdmissionError;
use super::config::BackendAdmissionConfig;
use super::permit::AdmissionPermit;
use super::persistence::{
    persist_call_started, persist_existing_call_running, persist_existing_call_terminal,
    persist_terminal_call,
};
use gents_loop::provider_call::admission::CallKind;
use gents_store::drop_cleanup::DropCleanup;

pub(super) struct CapacityPool {
    ledger: Mutex<CapacityLedger>,
    waiters: AtomicUsize,
    /// Response items received by the calls this pool admitted.
    progress: AtomicU64,
}

struct CapacityLedger {
    semaphore: Arc<Semaphore>,
    open: bool,
    capacity: usize,
    owed: usize,
    held: usize,
}

pub(super) enum AdmitError {
    Closed,
    NoPermits,
}

enum Registration {
    Admitted(PoolPermit),
    Reacquire,
    Closed,
}

impl CapacityPool {
    pub(super) fn open(capacity: usize) -> Arc<Self> {
        Arc::new(Self {
            ledger: Mutex::new(CapacityLedger {
                semaphore: Arc::new(Semaphore::new(capacity)),
                open: true,
                capacity,
                owed: 0,
                held: 0,
            }),
            waiters: AtomicUsize::new(0),
            progress: AtomicU64::new(0),
        })
    }

    pub(super) fn progress_mark(&self) -> u64 {
        self.progress.load(Ordering::SeqCst)
    }

    fn ledger(&self) -> MutexGuard<'_, CapacityLedger> {
        self.ledger.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn configure(&self, capacity: usize) {
        let mut ledger = self.ledger();
        if !ledger.open {
            let charged = ledger.held.min(capacity);
            ledger.semaphore = Arc::new(Semaphore::new(capacity - charged));
            ledger.owed = ledger.held - charged;
            ledger.open = true;
        } else if capacity >= ledger.capacity {
            let grow = capacity - ledger.capacity;
            let repaid = grow.min(ledger.owed);
            ledger.owed -= repaid;
            ledger.semaphore.add_permits(grow - repaid);
        } else {
            let shrink = ledger.capacity - capacity;
            let forgotten = ledger.semaphore.forget_permits(shrink);
            ledger.owed += shrink - forgotten;
        }
        ledger.capacity = capacity;
    }

    pub(super) fn close(&self) {
        let mut ledger = self.ledger();
        ledger.open = false;
        ledger.owed = 0;
        ledger.semaphore.close();
    }

    pub(super) fn is_retired(&self) -> bool {
        let ledger = self.ledger();
        !ledger.open && ledger.held == 0
    }

    fn try_admit(self: &Arc<Self>) -> Result<PoolPermit, AdmitError> {
        loop {
            let semaphore = self.ledger().semaphore.clone();
            let permit = match semaphore.clone().try_acquire_owned() {
                Ok(permit) => permit,
                Err(TryAcquireError::Closed) => return Err(AdmitError::Closed),
                Err(TryAcquireError::NoPermits) => return Err(AdmitError::NoPermits),
            };
            match self.register(semaphore, permit) {
                Registration::Admitted(permit) => return Ok(permit),
                Registration::Reacquire => continue,
                Registration::Closed => return Err(AdmitError::Closed),
            }
        }
    }

    pub(super) async fn admit_waiting(self: &Arc<Self>) -> Option<PoolPermit> {
        loop {
            let semaphore = self.ledger().semaphore.clone();
            let permit = semaphore.clone().acquire_owned().await.ok()?;
            match self.register(semaphore, permit) {
                Registration::Admitted(permit) => return Some(permit),
                Registration::Reacquire => continue,
                Registration::Closed => return None,
            }
        }
    }

    fn register(
        self: &Arc<Self>,
        semaphore: Arc<Semaphore>,
        permit: OwnedSemaphorePermit,
    ) -> Registration {
        let mut ledger = self.ledger();
        if !Arc::ptr_eq(&semaphore, &ledger.semaphore) {
            permit.forget();
            return Registration::Reacquire;
        }
        if !ledger.open {
            drop(permit);
            return Registration::Closed;
        }
        if ledger.owed > 0 {
            ledger.owed -= 1;
            permit.forget();
            return Registration::Reacquire;
        }
        ledger.held += 1;
        Registration::Admitted(PoolPermit {
            pool: self.clone(),
            permit: Some((semaphore, permit)),
        })
    }

    fn release(&self, permit: Option<(Arc<Semaphore>, OwnedSemaphorePermit)>) {
        let mut ledger = self.ledger();
        ledger.held -= 1;
        match permit {
            Some((semaphore, permit)) if Arc::ptr_eq(&semaphore, &ledger.semaphore) => {
                ledger.return_current(permit);
            }
            retired => {
                if let Some((_, permit)) = retired {
                    permit.forget();
                }
                if ledger.open {
                    if ledger.owed > 0 {
                        ledger.owed -= 1;
                    } else {
                        ledger.semaphore.add_permits(1);
                    }
                }
            }
        }
    }

    /// A call's admission at arrival: a permit, a refusal, or `None` with the
    /// call entered into the queue at the returned depth. A full queue gets
    /// one more try at a permit before the call is refused.
    pub(super) fn enter(
        self: &Arc<Self>,
        max_queue_depth: usize,
    ) -> (Option<Result<PoolPermit, AdmitError>>, usize) {
        match self.try_admit() {
            Err(AdmitError::NoPermits) => match self.try_enter_queue(max_queue_depth) {
                Some(depth) => (None, depth),
                None => (Some(self.try_admit()), self.waiters.load(Ordering::SeqCst)),
            },
            other => (Some(other), 0),
        }
    }

    /// Leaves the queue the call entered when dropped.
    pub(super) fn queued(&self) -> QueuedWaiter<'_> {
        QueuedWaiter(self)
    }

    fn leave_queue(&self) {
        self.waiters.fetch_sub(1, Ordering::SeqCst);
    }

    fn try_enter_queue(&self, max_queue_depth: usize) -> Option<usize> {
        loop {
            let current = self.waiters.load(Ordering::SeqCst);
            if current >= max_queue_depth {
                return None;
            }
            if self
                .waiters
                .compare_exchange(current, current + 1, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                return Some(current + 1);
            }
        }
    }
}

pub(super) struct QueuedWaiter<'a>(&'a CapacityPool);

impl Drop for QueuedWaiter<'_> {
    fn drop(&mut self) {
        self.0.leave_queue();
    }
}

impl CapacityLedger {
    fn return_current(&mut self, permit: OwnedSemaphorePermit) {
        if self.owed > 0 {
            self.owed -= 1;
            permit.forget();
        } else {
            drop(permit);
        }
    }
}

pub(super) struct PoolPermit {
    pool: Arc<CapacityPool>,
    permit: Option<(Arc<Semaphore>, OwnedSemaphorePermit)>,
}

impl PoolPermit {
    pub(super) fn record_progress(&self) {
        self.pool.progress.fetch_add(1, Ordering::SeqCst);
    }
}

impl Drop for PoolPermit {
    fn drop(&mut self) {
        self.pool.release(self.permit.take());
    }
}

pub(super) struct BackendAdmissionController {
    pub(super) backend_id: String,
    pub(super) generation: u64,
    pub(super) config: BackendAdmissionConfig,
    pub(super) pool: Arc<CapacityPool>,
}

impl BackendAdmissionController {
    pub(super) fn new(
        generation: u64,
        config: BackendAdmissionConfig,
        pool: Arc<CapacityPool>,
    ) -> Arc<Self> {
        Arc::new(Self {
            backend_id: config.backend_id.clone(),
            generation,
            config,
            pool,
        })
    }

    pub(super) fn matches(&self, config: &BackendAdmissionConfig) -> bool {
        self.config == *config
    }

    pub(super) async fn acquire(
        self: Arc<Self>,
        node: Arc<EmbeddedNode>,
        pending: PendingCallMetadata,
        slot_connection: &str,
        runtime: DropCleanup,
        cancel_observer: Option<CancellationToken>,
        terminal_failure_observer: Option<Arc<Mutex<Option<String>>>>,
    ) -> Result<AdmissionPermit, AdmissionError> {
        let (immediate, queue_depth) = self.pool.enter(self.config.max_queue_depth);
        if let Some(outcome) = immediate {
            let call = self.call_record(pending, queue_depth, slot_connection);
            return match outcome {
                Ok(permit) => {
                    self.start_permit(
                        node,
                        permit,
                        call,
                        runtime,
                        cancel_observer,
                        terminal_failure_observer,
                    )
                    .await
                }
                Err(AdmitError::NoPermits) => {
                    if let Err(error) =
                        persist_terminal_call(node, call, "failed", Some("QueueFull"), None).await
                    {
                        tracing::warn!(backend_id = %self.backend_id, error = %error, "failed to persist queue-full inference call");
                    }
                    Err(AdmissionError(format!(
                        "QueueFull: backend {} admission queue is full",
                        self.backend_id
                    )))
                }
                Err(AdmitError::Closed) => {
                    if let Err(persist_error) =
                        persist_terminal_call(node, call, "cancelled", Some("BackendGone"), None)
                            .await
                    {
                        tracing::warn!(backend_id = %self.backend_id, error = %persist_error, "failed to persist rejected inference call");
                    }
                    Err(self.backend_gone())
                }
            };
        }

        let call = self.call_record(pending, queue_depth, slot_connection);
        // Ordering: armed only after the queued row is durable; a persist error
        // must still release the waiter unit.
        let mut queued_guard = QueuedCallGuard {
            node: node.clone(),
            controller: self.clone(),
            call: call.clone(),
            doc_id: None,
            runtime: runtime.clone(),
        };
        let doc_id = match super::persistence::persist_call_queued(node.clone(), &call).await {
            Ok(doc_id) => {
                queued_guard.arm(doc_id.clone());
                doc_id
            }
            Err(error) => {
                return Err(super::persistence::completion_persistence_error(error));
            }
        };
        let admitted = self.pool.admit_waiting().await;
        drop(queued_guard.disarm());
        let permit = match admitted {
            Some(permit) => permit,
            None => {
                if let Err(persist_error) = persist_existing_call_terminal(
                    node,
                    &call,
                    &doc_id,
                    "cancelled",
                    Some("BackendGone"),
                    None,
                    None,
                    gents_loop::provider::completion::CachedInputTokensObservation::NotAvailable,
                    None,
                    None,
                )
                .await
                {
                    tracing::warn!(backend_id = %self.backend_id, call_id = %call.call_id, error = %persist_error, "failed to persist rejected queued inference call");
                }
                return Err(self.backend_gone());
            }
        };
        // Only the queued row can acquire this running state. If recovery has
        // already terminalized it, release the permit before provider dispatch.
        // Other persistence failures leave a queued row for ordered recovery.
        if let Err(error) = persist_existing_call_running(node.clone(), &call, &doc_id).await {
            drop(permit);
            return Err(super::persistence::completion_persistence_error(error));
        }
        Ok(AdmissionPermit::new(
            node,
            permit,
            call,
            doc_id,
            cancel_observer,
            terminal_failure_observer,
            runtime,
        ))
    }

    async fn start_permit(
        self: Arc<Self>,
        node: Arc<EmbeddedNode>,
        permit: PoolPermit,
        call: InferenceCallRecord,
        runtime: DropCleanup,
        cancel_observer: Option<CancellationToken>,
        terminal_failure_observer: Option<Arc<Mutex<Option<String>>>>,
    ) -> Result<AdmissionPermit, AdmissionError> {
        let doc_id = persist_call_started(node.clone(), &call).await?;
        Ok(AdmissionPermit::new(
            node,
            permit,
            call,
            doc_id,
            cancel_observer,
            terminal_failure_observer,
            runtime,
        ))
    }

    fn backend_gone(&self) -> AdmissionError {
        AdmissionError(format!(
            "BackendGone: backend {} was removed or became unavailable",
            self.backend_id
        ))
    }

    fn call_record(
        &self,
        pending: PendingCallMetadata,
        queue_depth_at_enqueue: usize,
        slot_connection: &str,
    ) -> InferenceCallRecord {
        InferenceCallRecord {
            agent_signer: pending.agent_signer,
            call_id: pending.call_id,
            runtime_instance_id: pending.runtime_instance_id,
            request_id: pending.request_id,
            request_doc_id: pending.request_doc_id,
            request_purpose: pending.request_purpose,
            session_id: pending.session_id,
            requester_did: pending.requester_did,
            model_name: pending.model_name,
            profile_id: pending.profile_id,
            max_rate_limit_wait: pending.max_rate_limit_wait,
            call_seq: pending.call_seq,
            backend_id: pending.backend_id,
            agent_did: pending.agent_did,
            node_did: pending.node_did,
            call_kind: pending.call_kind,
            attempt: pending.attempt,
            queue_depth_at_enqueue,
            controller_generation: self.generation,
            backend_config_fingerprint: slot_connection.to_owned(),
        }
    }
}

#[cfg(test)]
impl CapacityPool {
    pub(super) fn held_for_test(&self) -> usize {
        self.ledger().held
    }

    pub(super) fn owed_for_test(&self) -> usize {
        self.ledger().owed
    }

    pub(super) fn in_transit_for_test(&self) -> usize {
        let ledger = self.ledger();
        if !ledger.open {
            return 0;
        }
        (ledger.capacity + ledger.owed)
            .saturating_sub(ledger.held + ledger.semaphore.available_permits())
    }

    pub(super) fn take_unregistered_for_test(&self) -> (Arc<Semaphore>, OwnedSemaphorePermit) {
        let semaphore = self.ledger().semaphore.clone();
        let permit = semaphore
            .clone()
            .try_acquire_owned()
            .expect("a free permit");
        (semaphore, permit)
    }

    pub(super) fn register_for_test(
        self: &Arc<Self>,
        taken: (Arc<Semaphore>, OwnedSemaphorePermit),
    ) -> Result<Option<PoolPermit>, ()> {
        match self.register(taken.0, taken.1) {
            Registration::Admitted(permit) => Ok(Some(permit)),
            Registration::Reacquire => Ok(None),
            Registration::Closed => Err(()),
        }
    }

    pub(super) fn queue_waiters_for_test(&self) -> usize {
        self.waiters.load(Ordering::SeqCst)
    }

    pub(super) fn available_permits_for_test(&self) -> usize {
        self.ledger().semaphore.available_permits()
    }

    /// Reads held, waiters, in-transit and available permits under a single
    /// ledger lock so observers cannot tear `held` against `in_transit`.
    pub(super) fn snapshot_for_test(&self) -> (usize, usize, usize, usize) {
        let ledger = self.ledger();
        let waiters = self.waiters.load(Ordering::SeqCst);
        let held = ledger.held;
        let available = ledger.semaphore.available_permits();
        let transit = if ledger.open {
            (ledger.capacity + ledger.owed).saturating_sub(held + available)
        } else {
            0
        };
        (held, waiters, transit, available)
    }
}

pub(super) struct QueuedCallGuard {
    node: Arc<EmbeddedNode>,
    controller: Arc<BackendAdmissionController>,
    call: InferenceCallRecord,
    doc_id: Option<String>,
    runtime: DropCleanup,
}

impl QueuedCallGuard {
    fn arm(&mut self, doc_id: String) {
        self.doc_id = Some(doc_id);
    }

    pub(super) fn disarm(mut self) -> Self {
        self.doc_id = None;
        self
    }
}

impl Drop for QueuedCallGuard {
    fn drop(&mut self) {
        self.controller.pool.leave_queue();
        let Some(doc_id) = self.doc_id.take() else {
            return;
        };
        let node = self.node.clone();
        let call = self.call.clone();
        self.runtime.spawn(async move {
            if let Err(error) = persist_existing_call_terminal(
                node,
                &call,
                &doc_id,
                "cancelled",
                Some("Cancelled"), None,
                None,
                gents_loop::provider::completion::CachedInputTokensObservation::NotAvailable,
                None,
                None,
            )
            .await
            {
                tracing::warn!(call_id = %call.call_id, error = %error, "failed to persist cancelled queued inference call");
            }
        });
    }
}

pub struct PendingCallMetadata {
    pub agent_signer: Option<gents_store::identity::ManagedAgentSigner>,
    pub call_id: String,
    pub runtime_instance_id: String,
    pub request_id: String,
    pub request_doc_id: String,
    pub request_purpose: gents_protocol::request_admission::RequestPurpose,
    pub session_id: String,
    pub requester_did: Option<String>,
    pub model_name: Option<String>,
    pub profile_id: Option<String>,
    /// The rate-limit wait cap of the admitted model's agent: the call's
    /// terminal records a throttle beyond it as the provider's usage limit.
    pub max_rate_limit_wait: std::time::Duration,
    pub call_seq: u64,
    pub backend_id: String,
    pub agent_did: String,
    pub node_did: String,
    pub call_kind: CallKind,
    pub attempt: i64,
}

#[derive(Clone)]
pub struct InferenceCallRecord {
    pub agent_signer: Option<gents_store::identity::ManagedAgentSigner>,
    pub call_id: String,
    pub runtime_instance_id: String,
    pub request_id: String,
    pub request_doc_id: String,
    pub request_purpose: gents_protocol::request_admission::RequestPurpose,
    pub session_id: String,
    pub requester_did: Option<String>,
    pub model_name: Option<String>,
    pub profile_id: Option<String>,
    pub max_rate_limit_wait: std::time::Duration,
    pub call_seq: u64,
    pub backend_id: String,
    pub agent_did: String,
    pub node_did: String,
    pub call_kind: CallKind,
    pub attempt: i64,
    pub queue_depth_at_enqueue: usize,
    pub controller_generation: u64,
    pub backend_config_fingerprint: String,
}

impl InferenceCallRecord {
    pub fn without_controller(pending: PendingCallMetadata) -> Self {
        Self {
            agent_signer: pending.agent_signer,
            call_id: pending.call_id,
            runtime_instance_id: pending.runtime_instance_id,
            request_id: pending.request_id,
            request_doc_id: pending.request_doc_id,
            request_purpose: pending.request_purpose,
            session_id: pending.session_id,
            requester_did: pending.requester_did,
            model_name: pending.model_name,
            profile_id: pending.profile_id,
            max_rate_limit_wait: pending.max_rate_limit_wait,
            call_seq: pending.call_seq,
            backend_id: pending.backend_id,
            agent_did: pending.agent_did,
            node_did: pending.node_did,
            call_kind: pending.call_kind,
            attempt: pending.attempt,
            queue_depth_at_enqueue: 0,
            controller_generation: 0,
            backend_config_fingerprint: String::new(),
        }
    }
}
