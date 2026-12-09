use std::collections::VecDeque;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};

use nuclei::sync::{CancellationToken, Notify};
use rapidhash::{RapidHashMap, RapidHashSet};

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) struct WorkerTicket {
    pub(crate) request_doc_id: String,
    pub(crate) execution_generation: String,
}

impl WorkerTicket {
    pub(crate) fn new(request_doc_id: impl Into<String>, generation: impl Into<String>) -> Self {
        Self {
            request_doc_id: request_doc_id.into(),
            execution_generation: generation.into(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum CapacityError {
    #[error("request worker capacity acquisition cancelled")]
    Cancelled,
    #[cfg(test)]
    #[error("request worker capacity is full")]
    ActiveFull,
    #[error("request generation already has an active worker")]
    AlreadyOwned,
    #[error("request worker guard no longer owns its exact generation ticket")]
    OwnershipLost,
}

/// The worker pool of one level, in the shape of
/// `CanonicalOutput.Execution.WorkerCapacity.State`: the tickets holding a
/// worker, the tickets whose request waits, and the tickets whose wait ended
/// in the order they ended, each queued for a worker.
#[derive(Default)]
struct Inner {
    active: RapidHashMap<WorkerTicket, Arc<()>>,
    waiting: RapidHashSet<WorkerTicket>,
    resuming: VecDeque<(WorkerTicket, Arc<()>)>,
    /// Workers held by a request that has no ticket yet: the permit taken
    /// after dequeue and before the claim supplies an execution generation.
    unbound: usize,
    /// Requests this level has in hand, working or waiting. A daemon owns one
    /// request at a time, so this is the number of busy daemons: permits bound
    /// active work, this bounds how many daemons are occupied.
    busy: usize,
}

pub(crate) struct WorkerCapacity {
    active_limit: usize,
    inner: Mutex<Inner>,
    changed: Notify,
}

/// One request execution's lease on a worker: it holds a worker while the
/// request works and none while it only waits, and its ticket stays bound
/// across the wait so the request resumes as itself.
pub(crate) struct WorkerLease {
    capacity: Arc<WorkerCapacity>,
    ticket: WorkerTicket,
    marker: Arc<()>,
    /// A request's waits share one lease, so it holds no worker while any of
    /// them runs.
    waits: Mutex<usize>,
}

/// The worker permit one request execution owns from dequeue until it returns.
pub(crate) enum RequestGuard {
    Unbound(UnboundActiveGuard),
    Active { _lease: Arc<WorkerLease> },
}

impl RequestGuard {
    /// Bind after the canonical request claim has supplied an execution
    /// generation. A request run without a worker permit has nothing to bind.
    pub(crate) fn bind_claim(
        slot: &mut Option<Self>,
        ticket: WorkerTicket,
    ) -> Result<(), CapacityError> {
        let Some(guard) = slot.take() else {
            return Ok(());
        };
        let Self::Unbound(guard) = guard else {
            return Err(CapacityError::OwnershipLost);
        };
        match guard.bind(ticket) {
            Ok(lease) => {
                *slot = Some(Self::Active { _lease: lease });
                Ok(())
            }
            Err((guard, error)) => {
                *slot = Some(Self::Unbound(guard));
                Err(error)
            }
        }
    }

    /// The lease a running request releases around its waits.
    pub(crate) fn lease(&self) -> Option<&Arc<WorkerLease>> {
        match self {
            Self::Unbound(_) => None,
            Self::Active { _lease } => Some(_lease),
        }
    }
}

/// One daemon's occupancy of the level: from taking a request out of the queue
/// until the request returns. A daemon that only waits still holds one, so this
/// bounds busy daemons, not active work. Dropping it frees the daemon's place
/// for the next queued request.
pub(crate) struct RequestSlot {
    capacity: Arc<WorkerCapacity>,
}

impl Drop for RequestSlot {
    fn drop(&mut self) {
        let mut inner = self.capacity.inner();
        inner.busy -= 1;
        self.capacity.settle(&mut inner);
        drop(inner);
        self.capacity.changed.notify_waiters();
    }
}

impl WorkerCapacity {
    pub(crate) fn new(active_limit: usize) -> Arc<Self> {
        Arc::new(Self {
            active_limit,
            inner: Mutex::new(Inner::default()),
            changed: Notify::new(),
        })
    }

    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// Workers in use: the tickets holding one and the requests still waiting
    /// to claim. A request that waits on a tool call is not one of them.
    fn held(inner: &Inner) -> usize {
        inner.unbound + inner.active.len()
    }

    fn free(&self, inner: &Inner) -> usize {
        self.active_limit.saturating_sub(Self::held(inner))
    }

    /// Hand free workers to the requests whose wait ended, first ended first.
    /// Nothing else is admitted while one of them is queued.
    fn settle(&self, inner: &mut Inner) {
        while self.free(inner) > 0 {
            let Some((ticket, marker)) = inner.resuming.pop_front() else {
                break;
            };
            inner.active.insert(ticket, marker);
        }
        self.changed.notify_waiters();
    }

    /// Resolves once all `daemons` daemons of this level have a request in hand
    /// and a worker permit is free: a daemon handles one request at a time, so a
    /// request that only waits still occupies its own daemon, and the requests
    /// its queue holds need another one. Permits bound active work, so the daemon
    /// count of a level grows past them rather than with them (#4649).
    pub(crate) async fn needs_daemon(&self, daemons: usize) {
        loop {
            let changed = self.changed.notified();
            let mut changed = std::pin::pin!(changed);
            changed.as_mut().enable();
            {
                let inner = self.inner();
                if inner.busy >= daemons && self.free(&inner) > 0 {
                    return;
                }
            }
            changed.await;
        }
    }

    /// Lean `WorkerCapacity.acquire` for a request that has no permit yet: the
    /// daemon has taken it from the queue and claims it next. A request that
    /// waits on a tool call holds none of these either — waiting counts toward
    /// `busy`, which bounds daemons, not toward `held`, which bounds work.
    pub(crate) fn begin_request(self: &Arc<Self>) -> RequestSlot {
        let mut inner = self.inner();
        inner.busy += 1;
        self.changed.notify_waiters();
        RequestSlot {
            capacity: self.clone(),
        }
    }

    #[cfg(test)]
    pub(crate) fn active_limit(&self) -> usize {
        self.active_limit
    }

    /// Called after dequeue; a waiting or idle worker retains no active permit.
    pub(crate) async fn acquire_unbound(
        self: &Arc<Self>,
        cancellation: &CancellationToken,
    ) -> Result<UnboundActiveGuard, CapacityError> {
        loop {
            let changed = self.changed.notified();
            let mut changed = std::pin::pin!(changed);
            changed.as_mut().enable();
            {
                let mut inner = self.inner();
                if inner.resuming.is_empty() && self.free(&inner) > 0 {
                    inner.unbound += 1;
                    self.changed.notify_waiters();
                    return Ok(UnboundActiveGuard {
                        capacity: self.clone(),
                        bound: false,
                    });
                }
            }
            if cancellation.is_cancelled() {
                return Err(CapacityError::Cancelled);
            }
            nuclei::select! {
                biased;
                _ = cancellation.cancelled() => return Err(CapacityError::Cancelled),
                _ = changed => {}
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn try_acquire_unbound(
        self: &Arc<Self>,
    ) -> Result<UnboundActiveGuard, CapacityError> {
        let mut inner = self.inner();
        if !inner.resuming.is_empty() || self.free(&inner) == 0 {
            return Err(CapacityError::ActiveFull);
        }
        inner.unbound += 1;
        Ok(UnboundActiveGuard {
            capacity: self.clone(),
            bound: false,
        })
    }

    /// Lean `WorkerCapacity.acquire`: a request takes a worker only when one
    /// is free and no request whose wait ended is queued for one.
    #[cfg(test)]
    fn try_admit(&self, ticket: &WorkerTicket, marker: Arc<()>) -> Result<(), CapacityError> {
        let mut inner = self.inner();
        if inner.active.contains_key(ticket)
            || inner.waiting.contains(ticket)
            || inner.resuming.iter().any(|(queued, _)| queued == ticket)
        {
            return Err(CapacityError::AlreadyOwned);
        }
        if !inner.resuming.is_empty() || self.free(&inner) == 0 {
            return Err(CapacityError::ActiveFull);
        }
        inner.active.insert(ticket.clone(), marker);
        Ok(())
    }

    /// Lean `WorkerCapacity.wait`: the request does no work of its own, so it
    /// gives its worker back for the wait and keeps its ticket.
    fn wait_ticket(&self, ticket: &WorkerTicket) {
        let mut inner = self.inner();
        if inner.active.remove(ticket).is_some() {
            inner.waiting.insert(ticket.clone());
            inner.resuming.retain(|(queued, _)| queued != ticket);
            self.settle(&mut inner);
        }
    }

    /// Lean `WorkerCapacity.wake`: the wait ended, so the request queues for a
    /// worker behind the requests whose wait ended before it.
    fn wake_ticket(&self, ticket: &WorkerTicket, marker: Arc<()>) {
        let mut inner = self.inner();
        if inner.waiting.remove(ticket) {
            inner.resuming.push_back((ticket.clone(), marker));
            self.settle(&mut inner);
        }
    }

    /// Blocks until `settle` hands this ticket its worker back.
    async fn await_worker(&self, ticket: &WorkerTicket) {
        loop {
            let changed = self.changed.notified();
            let mut changed = std::pin::pin!(changed);
            changed.as_mut().enable();
            {
                let inner = self.inner();
                if inner.active.contains_key(ticket)
                    || !inner.resuming.iter().any(|(queued, _)| queued == ticket)
                {
                    return;
                }
            }
            changed.await;
        }
    }

    /// Lean `WorkerCapacity.release`: the request ends and gives back whatever
    /// its lease holds. A lease that no longer owns the ticket leaves the
    /// worker of the guard that does.
    fn release_ticket(&self, ticket: &WorkerTicket, marker: &Arc<()>, lease: bool) {
        let mut inner = self.inner();
        let owns = inner
            .active
            .get(ticket)
            .is_some_and(|held| Arc::ptr_eq(held, marker));
        let mut touched = false;
        if owns {
            inner.active.remove(ticket);
            touched = true;
        }
        // A waiting ticket still belongs to a live request: only its own lease
        // dying without waking takes it out of the waiting set.
        if lease && inner.waiting.remove(ticket) {
            touched = true;
        }
        let queued = inner.resuming.len();
        inner.resuming.retain(|(queued, _)| queued != ticket);
        if inner.resuming.len() != queued {
            touched = true;
        }
        if touched {
            self.settle(&mut inner);
        }
    }

    #[cfg(test)]
    fn snapshot(&self) -> CapacitySnapshot {
        let inner = self.inner();
        let mut active = inner.active.keys().cloned().collect::<Vec<_>>();
        active.sort_by(|a, b| {
            (&a.request_doc_id, &a.execution_generation)
                .cmp(&(&b.request_doc_id, &b.execution_generation))
        });
        let mut waiting = inner.waiting.iter().cloned().collect::<Vec<_>>();
        waiting.sort_by(|a, b| {
            (&a.request_doc_id, &a.execution_generation)
                .cmp(&(&b.request_doc_id, &b.execution_generation))
        });
        CapacitySnapshot {
            active,
            waiting,
            resuming: inner
                .resuming
                .iter()
                .map(|(ticket, _)| ticket.clone())
                .collect(),
        }
    }

    #[cfg(test)]
    fn is_holding(&self, ticket: &WorkerTicket) -> bool {
        let inner = self.inner();
        inner.active.contains_key(ticket)
            || inner.waiting.contains(ticket)
            || inner.resuming.iter().any(|(queued, _)| queued == ticket)
    }

    #[cfg(test)]
    fn is_waiting(&self, ticket: &WorkerTicket) -> bool {
        self.inner().waiting.contains(ticket)
    }

    /// Whether `ticket` holds a worker permit now: Lean's
    /// `WorkerCapacity.waiting_holds_no_worker`, which a waiting or resuming
    /// lease fails even though it still owns its ticket.
    #[cfg(test)]
    fn holds_a_worker(&self, ticket: &WorkerTicket) -> bool {
        self.inner().active.contains_key(ticket)
    }
}

impl WorkerLease {
    /// Runs `work` without a worker: the request gives its worker back while
    /// it only waits and takes one back before its next work. Re-entering
    /// nests under one release, so nested waits keep holding nothing.
    pub(crate) async fn released_while<F>(self: &Arc<Self>, work: F) -> F::Output
    where
        F: Future,
    {
        let release = {
            let mut waits = self.waits.lock().unwrap_or_else(|error| error.into_inner());
            *waits += 1;
            *waits == 1
        };
        if release {
            self.capacity.wait_ticket(&self.ticket);
        }
        let output = work.await;
        let reacquire = {
            let mut waits = self.waits.lock().unwrap_or_else(|error| error.into_inner());
            *waits -= 1;
            *waits == 0
        };
        if reacquire {
            self.capacity.wake_ticket(&self.ticket, self.marker.clone());
            self.capacity.await_worker(&self.ticket).await;
        }
        output
    }
}

impl gents_loop::session_hook::RequestWorker for WorkerLease {
    fn released_while<'a>(
        self: Arc<Self>,
        work: gents_loop::session_hook::WorkerlessForeground<'a>,
    ) -> gents_loop::session_hook::WorkerlessForeground<'a> {
        // Qualified: `self.released_while(...)` would pick this trait method
        // again and recurse forever.
        Box::pin(async move { WorkerLease::released_while(&self, work).await })
    }
}

impl Drop for WorkerLease {
    fn drop(&mut self) {
        self.capacity
            .release_ticket(&self.ticket, &self.marker, true);
    }
}

/// Active capacity held before `RequestLifecycle::claim` produces a generation.
pub(crate) struct UnboundActiveGuard {
    capacity: Arc<WorkerCapacity>,
    bound: bool,
}

impl UnboundActiveGuard {
    pub(crate) fn bind(
        mut self,
        ticket: WorkerTicket,
    ) -> Result<Arc<WorkerLease>, (Self, CapacityError)> {
        if ticket.request_doc_id.is_empty() || ticket.execution_generation.is_empty() {
            return Err((self, CapacityError::OwnershipLost));
        }
        let marker = Arc::new(());
        {
            let mut inner = self.capacity.inner();
            if inner.active.contains_key(&ticket)
                || inner.waiting.contains(&ticket)
                || inner.resuming.iter().any(|(queued, _)| queued == &ticket)
            {
                drop(inner);
                return Err((self, CapacityError::AlreadyOwned));
            }
            inner.unbound -= 1;
            inner.active.insert(ticket.clone(), marker.clone());
        }
        self.bound = true;
        Ok(Arc::new(WorkerLease {
            capacity: self.capacity.clone(),
            ticket,
            marker,
            waits: Mutex::new(0),
        }))
    }
}

impl Drop for UnboundActiveGuard {
    fn drop(&mut self) {
        if self.bound {
            return;
        }
        let mut inner = self.capacity.inner();
        inner.unbound -= 1;
        self.capacity.settle(&mut inner);
    }
}

#[cfg(test)]
#[derive(Debug)]
struct CapacitySnapshot {
    active: Vec<WorkerTicket>,
    waiting: Vec<WorkerTicket>,
    resuming: Vec<WorkerTicket>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_lean_vocab::families::worker_capacity_contracts_transition::{StateWire, TicketWire};

    fn ticket(raw: &TicketWire) -> WorkerTicket {
        WorkerTicket::new(raw.doc.to_string(), raw.generation.to_string())
    }

    fn wire(state: &StateWire) -> serde_json::Value {
        serde_json::to_value(state).unwrap()
    }

    fn observe(capacity: &WorkerCapacity) -> StateWire {
        let snapshot = capacity.snapshot();
        let convert = |tickets: &[WorkerTicket]| {
            tickets
                .iter()
                .map(|ticket| TicketWire {
                    doc: ticket.request_doc_id.parse().unwrap(),
                    generation: ticket.execution_generation.parse().unwrap(),
                })
                .collect::<Vec<_>>()
        };
        StateWire {
            active_limit: capacity.active_limit() as u64,
            active: convert(&snapshot.active),
            waiting: convert(&snapshot.waiting),
            resuming: convert(&snapshot.resuming),
        }
    }

    /// Builds the fixture's `pre` state through the production transitions:
    /// the requests that wait give a worker back before the ones that hold one
    /// take it, and the ones whose wait already ended queue last. Returns each
    /// ticket's worker marker: a release only frees the worker of the marker
    /// that admitted it, as a lease's drop frees its own.
    fn stage(
        capacity: &Arc<WorkerCapacity>,
        pre: &StateWire,
    ) -> RapidHashMap<WorkerTicket, Arc<()>> {
        let mut markers = RapidHashMap::default();
        for raw in pre.waiting.iter().chain(pre.resuming.iter()) {
            let key = ticket(raw);
            let marker = Arc::new(());
            capacity
                .try_admit(&key, marker)
                .expect("a fixture waiting ticket is admitted first");
            capacity.wait_ticket(&key);
            assert!(capacity.is_waiting(&key), "staged wait");
        }
        for raw in &pre.active {
            let key = ticket(raw);
            let marker = Arc::new(());
            capacity
                .try_admit(&key, marker.clone())
                .expect("a fixture active ticket is admitted after the waits");
            assert!(capacity.is_holding(&key), "staged hold");
            markers.insert(key, marker);
        }
        for raw in &pre.resuming {
            let key = ticket(raw);
            let marker = Arc::new(());
            capacity.wake_ticket(&key, marker);
            assert!(capacity.is_holding(&key), "staged resumer");
        }
        markers
    }

    #[nuclei::test]
    async fn worker_capacity_transitions_follow_the_lean_model() {
        for case in
            gents_lean_vocab::families::worker_capacity_contracts_transition::cases::<String>()
        {
            let capacity = WorkerCapacity::new(case.input.pre.active_limit as usize);
            let markers = stage(&capacity, &case.input.pre);
            let before = observe(&capacity);
            assert_eq!(
                wire(&before),
                wire(&case.input.pre),
                "{}: fixture",
                case.input.name
            );
            let key = ticket(&case.input.operation.ticket);
            let observed = match case.input.operation.kind.as_str() {
                "acquire" => match capacity.try_admit(&key, Arc::new(())) {
                    Ok(()) => Some(observe(&capacity)),
                    Err(CapacityError::AlreadyOwned) | Err(CapacityError::ActiveFull) => {
                        assert_eq!(
                            wire(&observe(&capacity)),
                            wire(&before),
                            "{}: a refusal changes nothing",
                            case.input.name
                        );
                        None
                    }
                    Err(error) => panic!("{}: unexpected refusal {error}", case.input.name),
                },
                "release" => {
                    let marker = markers
                        .get(&key)
                        .expect("a fixture releases the worker it holds");
                    capacity.release_ticket(&key, marker, true);
                    assert!(
                        !capacity.is_holding(&key),
                        "{}: a released ticket holds nothing",
                        case.input.name
                    );
                    Some(observe(&capacity))
                }
                "wait" => {
                    capacity.wait_ticket(&key);
                    Some(observe(&capacity))
                }
                "wake" => {
                    assert!(
                        capacity.is_waiting(&key),
                        "{}: a wake follows its wait",
                        case.input.name
                    );
                    capacity.wake_ticket(&key, Arc::new(()));
                    Some(observe(&capacity))
                }
                other => panic!("no production operation {other}"),
            };
            case.check(observed);
        }
    }

    /// A request that took its level's permit and bound its claim's ticket, as
    /// the runtime does once `claim_request` has supplied a generation.
    fn holding(capacity: &Arc<WorkerCapacity>, ticket: &WorkerTicket) -> Arc<WorkerLease> {
        let guard = capacity
            .try_acquire_unbound()
            .map_err(|error| error.to_string())
            .expect("the level admits the request");
        guard
            .bind(ticket.clone())
            .map_err(|(_, error)| error.to_string())
            .expect("the claim binds the request's ticket")
    }

    /// A request that only waits gives its worker back for the wait, so the
    /// level admits its next request, and takes one back when it has work
    /// again (Lean `WorkerCapacity.wait`/`wake`).
    #[nuclei::test]
    async fn released_while_gives_the_worker_back_for_the_wait() {
        let capacity = WorkerCapacity::new(1);
        let ticket = WorkerTicket::new("doc", "generation");
        let lease = holding(&capacity, &ticket);
        assert!(
            capacity.is_holding(&ticket),
            "a working request holds a worker"
        );

        let observed = lease
            .released_while(async {
                (
                    capacity.is_waiting(&ticket),
                    capacity.holds_a_worker(&ticket),
                    capacity.try_acquire_unbound().is_ok(),
                )
            })
            .await;
        assert_eq!(
            observed,
            (true, false, true),
            "a waiting request holds no worker and leaves its level one for the next request"
        );
        assert!(
            capacity.holds_a_worker(&ticket),
            "the wait ended, so the request takes its worker back"
        );
        assert!(
            !capacity.is_waiting(&ticket),
            "a woken request no longer waits"
        );
        assert!(
            capacity.is_holding(&ticket),
            "the request keeps its ticket across the wait"
        );
    }

    /// Nested waits share one release, so a request that waits inside a wait
    /// still holds nothing until the outermost one ends.
    #[nuclei::test]
    async fn nested_waits_release_once() {
        let capacity = WorkerCapacity::new(1);
        let ticket = WorkerTicket::new("doc", "generation");
        let lease = holding(&capacity, &ticket);

        let observed = lease
            .released_while(async {
                let outer = capacity.try_acquire_unbound().is_ok();
                let inner = lease
                    .released_while(async { capacity.holds_a_worker(&ticket) })
                    .await;
                (outer, inner)
            })
            .await;
        assert_eq!(
            observed,
            (true, false),
            "an inner wait neither takes nor gives a worker of its own"
        );
        assert!(
            capacity.holds_a_worker(&ticket),
            "the outermost wait ended, so the request holds a worker again"
        );
    }

    /// A daemon handles one request at a time, so a level whose daemons are all
    /// busy needs another one whenever a worker is free: a request that only
    /// waits frees a worker without freeing its daemon (#4649).
    #[nuclei::test]
    async fn a_waiting_request_lets_its_level_grow_a_daemon() {
        use futures::FutureExt;

        let capacity = WorkerCapacity::new(1);
        assert!(
            capacity.needs_daemon(1).now_or_never().is_none(),
            "an idle level needs no second daemon"
        );

        let slot = capacity.begin_request();
        let ticket = WorkerTicket::new("doc", "generation");
        capacity
            .try_admit(&ticket, Arc::new(()))
            .expect("the level admits its only worker");
        assert!(
            capacity.needs_daemon(1).now_or_never().is_none(),
            "a busy daemon on a level with no free worker already serves every request it can"
        );

        capacity.wait_ticket(&ticket);
        assert!(
            capacity.needs_daemon(1).now_or_never().is_some(),
            "the daemon that only waits cannot take a queued request, so its level grows one"
        );
        drop(slot);
    }
}
