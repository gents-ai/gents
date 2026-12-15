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
    #[error("request generation already has an active worker")]
    AlreadyOwned,
    #[error("request worker guard no longer owns its exact generation ticket")]
    OwnershipLost,
}

/// One level's worker pool: `CanonicalOutput.Execution.WorkerCapacity.State`.
#[derive(Default)]
struct Inner {
    active: RapidHashMap<WorkerTicket, Arc<()>>,
    waiting: RapidHashSet<WorkerTicket>,
    resuming: VecDeque<(WorkerTicket, Arc<()>)>,
    /// A worker permit taken after dequeue, before the claim supplies a ticket.
    unbound: usize,
    /// Requests this level has in hand, working or waiting: one per busy daemon.
    busy: usize,
}

pub(crate) struct WorkerCapacity {
    active_limit: usize,
    /// Lean `WorkerCapacity.State.waitCap`: the most requests of this level that
    /// may wait with their worker given back.
    wait_cap: usize,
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
    /// The request's calls that work in its own process: they keep its worker
    /// while they run, so no wait of it lends the worker (Lean
    /// `WorkerCapacity.inProcessCallsKeepTheWorker`).
    in_process: Mutex<RapidHashSet<String>>,
}

/// The worker permit one request execution owns from dequeue until it returns.
pub(crate) enum RequestGuard {
    Unbound(UnboundActiveGuard),
    Active { lease: Arc<WorkerLease> },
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
                *slot = Some(Self::Active { lease });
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
            Self::Active { lease } => Some(lease),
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

/// Lean `WorkerCapacity.daemonNeeded`: a daemon runs one request at a time, so
/// every daemon must hold one before a level grows another, and the next daemon
/// needs a free worker for the request it would take.
fn daemon_needed(busy: usize, daemons: usize, free_workers: usize) -> bool {
    daemons <= busy && free_workers > 0
}

/// Lean `WorkerCapacity.givesTheWorkerBackFor`: only a call that waits on an
/// external process gives the worker back, only while none of the request's
/// calls works in its own process, and only while the level waits with fewer
/// than its cap of workers given back.
fn gives_the_worker_back_for(
    tool_name: &str,
    waiting: usize,
    wait_cap: usize,
    argv: &[String],
    in_process_calls: usize,
) -> bool {
    WorkerLease::releases_while_waiting(tool_name, argv)
        && in_process_calls == 0
        && waiting < wait_cap
}

impl WorkerCapacity {
    pub(crate) fn new(active_limit: usize, wait_cap: usize) -> Arc<Self> {
        Arc::new(Self {
            active_limit,
            wait_cap,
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

    /// Lean `WorkerCapacity.daemonNeeded`: resolves once this level's queue
    /// holds requests that no daemon of it can take.
    pub(crate) async fn needs_daemon(&self, daemons: usize) {
        loop {
            let changed = self.changed.notified();
            let mut changed = std::pin::pin!(changed);
            changed.as_mut().enable();
            {
                let inner = self.inner();
                if daemon_needed(inner.busy, daemons, self.free(&inner)) {
                    return;
                }
            }
            changed.await;
        }
    }

    /// Lean `WorkerCapacity.acquire` for a request whose daemon has just taken
    /// it from the queue: it occupies the daemon, not a worker.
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

    #[cfg(test)]
    fn wait_cap(&self) -> usize {
        self.wait_cap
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

    /// Lean `WorkerCapacity.wait`: the request does no work of its own, so it
    /// gives its worker back for the wait and keeps its ticket. One that was
    /// queued for a worker gives that claim up too: it waits again, so it holds
    /// nothing until the wait ends. The cap is read under the lock that applies
    /// it, so two requests of one level cannot both pass it.
    fn wait_ticket(
        &self,
        ticket: &WorkerTicket,
        tool_name: &str,
        argv: &[String],
        in_process_calls: usize,
    ) {
        let mut inner = self.inner();
        if !gives_the_worker_back_for(
            tool_name,
            inner.waiting.len(),
            self.wait_cap,
            argv,
            in_process_calls,
        ) {
            return;
        }
        let queued = inner.resuming.iter().any(|(queued, _)| queued == ticket);
        let held = inner.active.remove(ticket).is_some();
        if held || queued {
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
    fn release_ticket(&self, ticket: &WorkerTicket, marker: &Arc<()>) {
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
        if inner.waiting.remove(ticket) {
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
    pub(crate) fn holds_a_worker(&self, ticket: &WorkerTicket) -> bool {
        self.inner().active.contains_key(ticket)
    }
}

impl WorkerLease {
    /// Lean `WorkerCapacity.releasesWhileWaiting`: only a call that waits on a
    /// program outside the request's process gives the worker back, and of the
    /// `process` verbs only `wait` does; every other call does its work here and
    /// keeps it.
    fn releases_while_waiting(tool_name: &str, argv: &[String]) -> bool {
        use gents_protocol::tool_names::{ProcessVerb, BASH_TOOL_NAME, PROCESS_TOOL_NAME};
        tool_name == BASH_TOOL_NAME
            || (tool_name == PROCESS_TOOL_NAME
                && ProcessVerb::classify_argv(argv) == ProcessVerb::Wait)
    }

    /// The words a call carries, as Lean `ToolPolicy.CommandVerbs` reads them to
    /// classify its verb.
    fn call_argv(tool_name: &str, arguments: &str) -> Vec<String> {
        if tool_name == gents_protocol::tool_names::PROCESS_TOOL_NAME {
            gents_protocol::tool_names::process_argv_from_str(arguments)
        } else {
            Vec::new()
        }
    }

    /// Lean `WorkerCapacity.inProcessCallsKeepTheWorker`: counts a call of the
    /// request that does its work in the request's own process, so the request
    /// keeps its worker while it runs. A call that waits on another process is
    /// no such call.
    fn keeps_the_worker(&self, internal_call_id: &str, tool_name: &str, arguments: &str) {
        if Self::releases_while_waiting(tool_name, &Self::call_argv(tool_name, arguments)) {
            return;
        }
        self.in_process
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(internal_call_id.to_owned());
    }

    /// Ends that call's work; a call that never kept the worker records nothing.
    fn releases_the_worker(&self, internal_call_id: &str) {
        self.in_process
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(internal_call_id);
    }

    /// The calls of the request that work in its own process now.
    fn in_process_calls(&self) -> usize {
        self.in_process
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .len()
    }

    /// Lean `WorkerCapacity.beginWait`: counts one more wait in flight and
    /// reports whether it is the one that gives the worker back.
    fn begin_wait(&self) -> bool {
        let mut waits = self.waits.lock().unwrap_or_else(|error| error.into_inner());
        *waits += 1;
        *waits == 1
    }

    /// Lean `WorkerCapacity.endWait`: ends one wait in flight and reports
    /// whether it was the request's last.
    fn end_wait(&self) -> bool {
        let mut waits = self.waits.lock().unwrap_or_else(|error| error.into_inner());
        if *waits == 0 {
            return false;
        }
        *waits -= 1;
        *waits == 0
    }

    /// Lean `WorkerCapacity.wake`: the request queues for a worker behind the
    /// requests whose wait ended before it.
    fn wake(&self) {
        self.capacity.wake_ticket(&self.ticket, self.marker.clone());
    }

    /// Lean `WorkerCapacity.endWait` then `wake`: ends one wait and, when it was
    /// the request's last, queues it for a worker. Reports whether it queued.
    fn finish_wait(&self, wait: WaitGuard) -> bool {
        if !wait.end() {
            return false;
        }
        self.wake();
        true
    }

    /// Gives the worker back while `tool_name`'s call waits on another process
    /// and none of the request's calls works in its own process.
    async fn released_while<F>(
        self: &Arc<Self>,
        tool_name: &str,
        argv: &[String],
        work: F,
    ) -> F::Output
    where
        F: Future,
    {
        let Some(wait) = WaitGuard::begin(self, tool_name, argv) else {
            return work.await;
        };
        let output = work.await;
        if self.finish_wait(wait) {
            self.capacity.await_worker(&self.ticket).await;
        }
        output
    }
}

/// The waits one lease has in flight, as Lean `WorkerCapacity.Wait` counts
/// them. Dropping it ends its wait, so a wait whose work is dropped mid-flight
/// leaves the request counting no wait that is over.
struct WaitGuard {
    lease: Arc<WorkerLease>,
    ended: bool,
}

impl WaitGuard {
    /// Lean `WorkerCapacity.beginWait`: only the first wait of a lease gives the
    /// worker back, only while its level is under its cap of waits given back,
    /// and a call that leaves a call of the request working in its own process
    /// is no wait at all.
    fn begin(lease: &Arc<WorkerLease>, tool_name: &str, argv: &[String]) -> Option<Self> {
        if !WorkerLease::releases_while_waiting(tool_name, argv) {
            return None;
        }
        let in_process_calls = lease.in_process_calls();
        if in_process_calls > 0 {
            return None;
        }
        if lease.begin_wait() {
            lease
                .capacity
                .wait_ticket(&lease.ticket, tool_name, argv, in_process_calls);
        }
        Some(Self {
            lease: lease.clone(),
            ended: false,
        })
    }

    /// Lean `WorkerCapacity.endWait`: ends this wait and reports whether it was
    /// the request's last.
    fn end(mut self) -> bool {
        self.ended = true;
        self.lease.end_wait()
    }
}

impl Drop for WaitGuard {
    fn drop(&mut self) {
        if !self.ended && self.lease.end_wait() {
            self.lease.wake();
        }
    }
}

impl gents_loop::session_hook::RequestWorker for WorkerLease {
    fn keeps_the_worker(&self, internal_call_id: &str, tool_name: &str, arguments: &str) {
        WorkerLease::keeps_the_worker(self, internal_call_id, tool_name, arguments);
    }

    fn releases_the_worker(&self, internal_call_id: &str) {
        WorkerLease::releases_the_worker(self, internal_call_id);
    }

    fn released_while<'a>(
        self: Arc<Self>,
        tool_name: &'a str,
        arguments: &'a str,
        work: gents_loop::session_hook::WorkerlessForeground<'a>,
    ) -> gents_loop::session_hook::WorkerlessForeground<'a> {
        // Qualified: `self.released_while(...)` would pick this trait method
        // again and recurse forever.
        Box::pin(async move {
            let argv = WorkerLease::call_argv(tool_name, arguments);
            WorkerLease::released_while(&self, tool_name, &argv, work).await
        })
    }

    fn released_while_answering<'a>(
        self: Arc<Self>,
        tool_name: &'a str,
        arguments: &'a str,
        work: gents_loop::session_hook::WorkerlessControl<'a>,
    ) -> gents_loop::session_hook::WorkerlessControl<'a> {
        Box::pin(async move {
            let argv = WorkerLease::call_argv(tool_name, arguments);
            let Some(wait) = WaitGuard::begin(&self, tool_name, &argv) else {
                return work.await;
            };
            let answer = work.await;
            if self.finish_wait(wait) {
                self.capacity.await_worker(&self.ticket).await;
            }
            answer
        })
    }
}

impl Drop for WorkerLease {
    fn drop(&mut self) {
        self.capacity.release_ticket(&self.ticket, &self.marker);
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
            in_process: Mutex::new(RapidHashSet::default()),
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
            wait_cap: capacity.wait_cap() as u64,
            active: convert(&snapshot.active),
            waiting: convert(&snapshot.waiting),
            resuming: convert(&snapshot.resuming),
        }
    }

    /// Builds the fixture's `pre` state through the production transitions:
    /// the requests that wait give a worker back before the ones that hold one
    /// take it, and the ones whose wait already ended queue last. Returns each
    /// ticket's real lease: releasing the state's listener frees the worker of
    /// the lease that admitted it, as a request's end does.
    async fn stage(
        capacity: &Arc<WorkerCapacity>,
        pre: &StateWire,
    ) -> RapidHashMap<WorkerTicket, Arc<WorkerLease>> {
        let mut leases = RapidHashMap::default();
        for raw in pre.waiting.iter().chain(pre.resuming.iter()) {
            let key = ticket(raw);
            let lease = holding(capacity, &key).await;
            capacity.wait_ticket(&key, gents_protocol::tool_names::BASH_TOOL_NAME, &[], 0);
            assert!(capacity.is_waiting(&key), "staged wait");
            leases.insert(key, lease);
        }
        for raw in &pre.active {
            let key = ticket(raw);
            let lease = holding(capacity, &key).await;
            assert!(capacity.is_holding(&key), "staged hold");
            leases.insert(key, lease);
        }
        for raw in &pre.resuming {
            let key = ticket(raw);
            let lease = leases.get(&key).expect("a resumer was staged as a wait");
            capacity.wake_ticket(&key, lease.marker.clone());
            assert!(capacity.is_holding(&key), "staged resumer");
        }
        leases
    }

    /// Admits `ticket` the way the runtime does after dequeue: a worker permit
    /// from `acquire_unbound`, then the claim's ticket. `None` is the model's
    /// refusal, which leaves the state as it was.
    async fn admit(
        capacity: &Arc<WorkerCapacity>,
        ticket: &WorkerTicket,
    ) -> Option<Arc<WorkerLease>> {
        use futures::FutureExt;

        let guard = capacity
            .acquire_unbound(&CancellationToken::new())
            .now_or_never()?
            .expect("an uncancelled acquisition is never cancelled");
        match guard.bind(ticket.clone()) {
            Ok(lease) => Some(lease),
            Err((_, CapacityError::AlreadyOwned)) => None,
            Err((_, error)) => panic!("{error}"),
        }
    }

    fn poll_once<F>(future: std::pin::Pin<&mut F>) -> std::task::Poll<F::Output>
    where
        F: Future + ?Sized,
    {
        let waker = futures::task::noop_waker();
        let mut context = std::task::Context::from_waker(&waker);
        future.poll(&mut context)
    }

    /// `count` of the request's waits in flight at once, as Lean
    /// `WorkerCapacity.Wait` counts them: `inner` runs inside the last one, so
    /// the request holds no worker while any of them does.
    fn nested_waits<'a>(
        lease: &'a Arc<WorkerLease>,
        tool_name: &'a str,
        argv: &'a [String],
        count: usize,
        inner: std::pin::Pin<Box<dyn Future<Output = StateWire> + 'a>>,
    ) -> std::pin::Pin<Box<dyn Future<Output = StateWire> + 'a>> {
        if count == 0 {
            return inner;
        }
        Box::pin(async move {
            lease
                .released_while(
                    tool_name,
                    argv,
                    nested_waits(lease, tool_name, argv, count - 1, inner),
                )
                .await
        })
    }

    /// The state Lean's `beginWait` reports after adding this wait at `depth`.
    async fn begin_wait_state(
        capacity: &Arc<WorkerCapacity>,
        lease: &Arc<WorkerLease>,
        tool_name: &str,
        argv: &[String],
        depth: usize,
    ) -> StateWire {
        let observed = Arc::new(Mutex::new(None));
        let inner = {
            let observed = observed.clone();
            Box::pin(async move {
                let state = observe(capacity);
                *observed.lock().unwrap() = Some(state.clone());
                state
            })
        };
        let mut waits = nested_waits(lease, tool_name, argv, depth + 1, inner);
        let _ = poll_once(waits.as_mut());
        let state = observed.lock().unwrap().clone();
        state.expect("the last wait of the case ran its work")
    }

    /// The state Lean's `endWait` reports at `depth`. `endWait` carries no tool
    /// name, so the waits the case drives are the ones that release.
    async fn end_wait_state(
        capacity: &Arc<WorkerCapacity>,
        lease: &Arc<WorkerLease>,
        depth: usize,
    ) -> StateWire {
        let tool_name = gents_protocol::tool_names::BASH_TOOL_NAME;
        let inner = Box::pin(async move {
            lease
                .released_while(tool_name, &[], Box::pin(async {}))
                .await;
            observe(capacity)
        });
        nested_waits(lease, tool_name, &[], depth.saturating_sub(1), inner).await
    }

    #[nuclei::test]
    async fn worker_capacity_transitions_follow_the_lean_model() {
        for case in
            gents_lean_vocab::families::worker_capacity_contracts_transition::cases::<String>()
        {
            let capacity = WorkerCapacity::new(
                case.input.pre.active_limit as usize,
                case.input.pre.wait_cap as usize,
            );
            let mut leases = stage(&capacity, &case.input.pre).await;
            let before = observe(&capacity);
            assert_eq!(
                wire(&before),
                wire(&case.input.pre),
                "{}: fixture",
                case.input.name
            );
            let key = ticket(&case.input.operation.ticket);
            // The request's own calls in flight, as the runtime counts them
            // while its batch runs one of them (Lean `beginWait`'s
            // `inProcessCalls`).
            let in_process: Vec<String> = (0..case.input.operation.in_process_calls)
                .map(|index| format!("{}-in-process-{index}", case.input.name))
                .collect();
            if let Some(lease) = leases.get(&key) {
                for call in &in_process {
                    lease.keeps_the_worker(call, "edit", "{}");
                }
            }
            let observed = match case.input.operation.kind.as_str() {
                "acquire" => match admit(&capacity, &key).await {
                    Some(lease) => {
                        let observed = observe(&capacity);
                        drop(lease);
                        Some(observed)
                    }
                    None => {
                        assert_eq!(
                            wire(&observe(&capacity)),
                            wire(&before),
                            "{}: a refusal changes nothing",
                            case.input.name
                        );
                        None
                    }
                },
                "release" => {
                    let lease = leases
                        .remove(&key)
                        .expect("a fixture releases the worker it holds");
                    drop(lease);
                    assert!(
                        !capacity.is_holding(&key),
                        "{}: a released ticket holds nothing",
                        case.input.name
                    );
                    Some(observe(&capacity))
                }
                "wait" => {
                    let lease = leases
                        .get(&key)
                        .expect("a fixture waits the worker it holds");
                    let argv = case.input.operation.argv.clone();
                    let observed = lease
                        .released_while(
                            &case.input.operation.tool_name,
                            &argv,
                            Box::pin(async { observe(&capacity) }),
                        )
                        .await;
                    Some(observed)
                }
                "wake" => {
                    assert!(
                        capacity.is_waiting(&key),
                        "{}: a wake follows its wait",
                        case.input.name
                    );
                    let lease = leases
                        .get(&key)
                        .expect("a woken ticket still holds its lease");
                    lease.wake();
                    Some(observe(&capacity))
                }
                "begin_wait" => {
                    let lease = leases
                        .get(&key)
                        .expect("a waiting ticket still holds its lease");
                    Some(
                        begin_wait_state(
                            &capacity,
                            lease,
                            &case.input.operation.tool_name,
                            &case.input.operation.argv,
                            case.input.operation.depth as usize,
                        )
                        .await,
                    )
                }
                "end_wait" => {
                    let lease = leases
                        .get(&key)
                        .expect("a waiting ticket still holds its lease");
                    Some(
                        end_wait_state(&capacity, lease, case.input.operation.depth as usize).await,
                    )
                }
                other => panic!("no production operation {other}"),
            };
            if let Some(lease) = leases.get(&key) {
                for call in &in_process {
                    lease.releases_the_worker(call);
                }
            }
            case.check(observed);
        }
    }

    /// A request that took its level's permit and bound its claim's ticket, as
    /// the runtime does once `claim_request` has supplied a generation.
    async fn holding(capacity: &Arc<WorkerCapacity>, ticket: &WorkerTicket) -> Arc<WorkerLease> {
        admit(capacity, ticket)
            .await
            .expect("the level admits the request")
    }

    /// A request that only waits gives its worker back for the wait, so the
    /// level admits its next request, and takes one back when it has work
    /// again (Lean `WorkerCapacity.wait`/`wake`).
    #[nuclei::test]
    async fn released_while_gives_the_worker_back_for_the_wait() {
        let capacity = WorkerCapacity::new(1, 1);
        let ticket = WorkerTicket::new("doc", "generation");
        let next = WorkerTicket::new("next", "generation");
        let lease = holding(&capacity, &ticket).await;
        assert!(
            capacity.is_holding(&ticket),
            "a working request holds a worker"
        );

        let observed = lease
            .released_while(
                gents_protocol::tool_names::BASH_TOOL_NAME,
                &[],
                Box::pin(async {
                    let waited = (
                        capacity.is_waiting(&ticket),
                        capacity.holds_a_worker(&ticket),
                    );
                    let next = admit(&capacity, &next).await;
                    let admitted = next.is_some();
                    drop(next);
                    (waited, admitted)
                }),
            )
            .await;
        assert_eq!(
            observed,
            ((true, false), true),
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

    /// A `process wait` the hook answers itself lends the worker for the wait,
    /// as the loop's foreground path does: the level admits its next request
    /// while the hook sits through the observation. Lean
    /// `WorkerCapacity.releasesWhileWaiting` names `process wait`, and the
    /// hook's answer never reaches the loop's `released_while`.
    #[nuclei::test]
    async fn released_while_answering_gives_the_worker_back_for_the_wait() {
        use gents_loop::session_hook::RequestWorker;

        let capacity = WorkerCapacity::new(1, 1);
        let ticket = WorkerTicket::new("doc", "generation");
        let next = WorkerTicket::new("next", "generation");
        let lease = holding(&capacity, &ticket).await;

        let answer = lease
            .clone()
            .released_while_answering(
                gents_protocol::tool_names::PROCESS_TOOL_NAME,
                r#"{"argv":["wait","handle"]}"#,
                Box::pin(async {
                    assert!(
                        capacity.is_waiting(&ticket),
                        "a waiting request queues for no worker"
                    );
                    assert!(
                        !capacity.holds_a_worker(&ticket),
                        "the wait the hook answers lends the worker"
                    );
                    assert!(
                        admit(&capacity, &next).await.is_some(),
                        "the level admits its next request while the hook waits"
                    );
                    gents_loop::ToolCallHookAction::skip("waited")
                }),
            )
            .await;
        assert_eq!(
            answer,
            gents_loop::ToolCallHookAction::skip("waited"),
            "the hook's answer is the one the call returns"
        );
        assert!(
            capacity.holds_a_worker(&ticket),
            "the wait ended, so the request takes its worker back"
        );
        assert!(
            !capacity.is_waiting(&ticket),
            "a woken request no longer waits"
        );

        // A spawn does work of its own, so the call keeps the worker through it.
        let kept = std::sync::atomic::AtomicBool::new(false);
        let answer = lease
            .released_while_answering(
                gents_protocol::tool_names::PROCESS_TOOL_NAME,
                r#"{"argv":["spawn","slow"]}"#,
                Box::pin(async {
                    kept.store(
                        capacity.holds_a_worker(&ticket),
                        std::sync::atomic::Ordering::SeqCst,
                    );
                    gents_loop::ToolCallHookAction::skip("spawned")
                }),
            )
            .await;
        assert_eq!(answer, gents_loop::ToolCallHookAction::skip("spawned"));
        assert!(
            kept.load(std::sync::atomic::Ordering::SeqCst),
            "only a wait lends the worker; a spawn works, so it keeps it"
        );
    }

    /// Nested waits share one release, so a request that waits inside a wait
    /// still holds nothing until the outermost one ends.
    #[nuclei::test]
    async fn nested_waits_release_once() {
        let capacity = WorkerCapacity::new(1, 1);
        let ticket = WorkerTicket::new("doc", "generation");
        let next = WorkerTicket::new("next", "generation");
        let lease = holding(&capacity, &ticket).await;

        let observed = lease
            .released_while(
                gents_protocol::tool_names::BASH_TOOL_NAME,
                &[],
                Box::pin(async {
                    let next = admit(&capacity, &next).await;
                    let outer = next.is_some();
                    drop(next);
                    let inner = lease
                        .released_while(
                            gents_protocol::tool_names::BASH_TOOL_NAME,
                            &[],
                            Box::pin(async { capacity.holds_a_worker(&ticket) }),
                        )
                        .await;
                    (outer, inner)
                }),
            )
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

    /// A tool call whose work runs inside the request's own process keeps the
    /// request's worker for it, so the level admits no one else meanwhile, and a
    /// call that waits beside it lends nothing either (Lean
    /// `WorkerCapacity.in_process_calls_keep_the_worker`).
    #[nuclei::test]
    async fn in_process_calls_keep_the_worker() {
        let capacity = WorkerCapacity::new(1, 1);
        let ticket = WorkerTicket::new("doc", "generation");
        let next = WorkerTicket::new("next", "generation");
        let lease = holding(&capacity, &ticket).await;

        for tool_name in [
            gents_protocol::tool_names::EDIT_FILE_TOOL_NAME,
            gents_protocol::tool_names::DB_TOOL_NAME,
            gents_protocol::tool_names::META_TOOL_NAMES[2],
        ] {
            lease.keeps_the_worker("call", tool_name, "{}");
            let observed = lease
                .released_while(
                    tool_name,
                    &[],
                    Box::pin(async {
                        let admitted = admit(&capacity, &next).await.is_some();
                        (capacity.holds_a_worker(&ticket), admitted)
                    }),
                )
                .await;
            lease.releases_the_worker("call");
            assert_eq!(
                observed,
                (true, false),
                "{tool_name} works in the request's process, so the request keeps its worker"
            );
        }

        lease.keeps_the_worker(
            "read",
            gents_protocol::tool_names::EDIT_FILE_TOOL_NAME,
            "{}",
        );
        let observed = lease
            .released_while(
                gents_protocol::tool_names::BASH_TOOL_NAME,
                &[],
                Box::pin(async {
                    let admitted = admit(&capacity, &next).await.is_some();
                    (capacity.holds_a_worker(&ticket), admitted)
                }),
            )
            .await;
        lease.releases_the_worker("read");
        assert_eq!(
            observed,
            (true, false),
            "a call that waits beside one working here lends no worker either"
        );
    }

    /// A wait whose work is dropped mid-flight, as a stream dropped in the
    /// middle of one is, ends that wait: the request takes its worker back and
    /// its next wait gives it back again, so no wait stays counted (Lean
    /// `WorkerCapacity.endWait`).
    #[nuclei::test]
    async fn a_dropped_wait_leaves_no_wait_counted() {
        let capacity = WorkerCapacity::new(1, 1);
        let ticket = WorkerTicket::new("doc", "generation");
        let lease = holding(&capacity, &ticket).await;

        let (end, ended) = nuclei::sync::oneshot::channel::<()>();
        let mut wait = Box::pin(lease.released_while(
            gents_protocol::tool_names::BASH_TOOL_NAME,
            &[],
            Box::pin(async move {
                let _ = ended.await;
            }),
        ));
        assert!(
            poll_once(wait.as_mut()).is_pending(),
            "the request sits through the wait"
        );
        assert!(
            capacity.is_waiting(&ticket),
            "the wait gave the worker back"
        );

        drop(wait);
        assert!(
            !capacity.is_waiting(&ticket),
            "a wait dropped mid-flight is over"
        );
        assert!(
            capacity.holds_a_worker(&ticket),
            "the request took its worker back when its wait ended"
        );
        let _ = end.send(());
    }

    /// A request that waits again while the worker it asked for is queued gives
    /// that claim up: it holds nothing until the wait ends, so the level cannot
    /// admit it twice (Lean `WorkerCapacity.wait`).
    #[nuclei::test]
    async fn a_wait_withdraws_a_queued_claim() {
        let capacity = WorkerCapacity::new(1, 1);
        let ticket = WorkerTicket::new("doc", "generation");
        let other = WorkerTicket::new("other", "generation");
        let lease = holding(&capacity, &ticket).await;

        let (end, ended) = nuclei::sync::oneshot::channel::<()>();
        let mut first = Box::pin(lease.released_while(
            gents_protocol::tool_names::BASH_TOOL_NAME,
            &[],
            Box::pin(async move {
                let _ = ended.await;
            }),
        ));
        assert!(poll_once(first.as_mut()).is_pending());
        let other_lease = holding(&capacity, &other).await;
        end.send(()).unwrap();
        assert!(
            poll_once(first.as_mut()).is_pending(),
            "the level is full, so the request whose wait ended stays queued"
        );
        assert_eq!(
            capacity.snapshot().resuming,
            vec![ticket.clone()],
            "the request's ended wait queued it for a worker"
        );
        drop(first);

        let mut second = Box::pin(lease.released_while(
            gents_protocol::tool_names::BASH_TOOL_NAME,
            &[],
            Box::pin(std::future::pending::<()>()),
        ));
        assert!(poll_once(second.as_mut()).is_pending());
        assert!(
            capacity.snapshot().resuming.is_empty(),
            "a request that waits again gives up the claim its ended wait queued"
        );
        assert!(capacity.is_waiting(&ticket));
        drop(other_lease);
        assert!(
            !capacity.holds_a_worker(&ticket),
            "the level cannot hand the waiting request the worker it gave up"
        );
    }

    /// A waiting request frees a worker without freeing its daemon, so a level
    /// with a free worker needs another daemon (Lean
    /// `WorkerCapacity.daemonNeeded`).
    #[test]
    fn daemon_needed_follows_the_lean_model() {
        gents_lean_vocab::families::worker_capacity_contracts_needs_daemon::replay(|input| {
            daemon_needed(
                usize::try_from(input.busy).unwrap(),
                usize::try_from(input.daemons).unwrap(),
                usize::try_from(input.free_workers).unwrap(),
            )
        });
    }

    /// Only a call on an external process gives the worker back, only while the
    /// request has no call of its own in flight, and only while its level waits
    /// with fewer than its cap of requests given back (Lean
    /// `WorkerCapacity.givesTheWorkerBackFor`).
    #[test]
    fn gives_the_worker_back_follows_the_lean_model() {
        gents_lean_vocab::families::worker_capacity_contracts_gives_the_worker_back::replay(
            |input| {
                gives_the_worker_back_for(
                    &input.tool_name,
                    usize::try_from(input.waiting).unwrap(),
                    usize::try_from(input.wait_cap).unwrap(),
                    &input.argv,
                    usize::try_from(input.in_process_calls).unwrap(),
                )
            },
        );
    }

    /// A daemon whose request only waits is still busy, so the level grows
    /// another one for the worker that request gave back.
    #[nuclei::test]
    async fn a_waiting_request_lets_its_level_grow_a_daemon() {
        use futures::FutureExt;

        let capacity = WorkerCapacity::new(1, 1);
        assert!(
            capacity.needs_daemon(1).now_or_never().is_none(),
            "an idle level needs no second daemon"
        );

        let slot = capacity.begin_request();
        let ticket = WorkerTicket::new("doc", "generation");
        let lease = holding(&capacity, &ticket).await;
        assert!(
            capacity.needs_daemon(1).now_or_never().is_none(),
            "a busy daemon on a level with no free worker already serves every request it can"
        );

        let mut wait = Box::pin(lease.released_while(
            gents_protocol::tool_names::BASH_TOOL_NAME,
            &[],
            Box::pin(std::future::pending::<()>()),
        ));
        assert!(
            poll_once(wait.as_mut()).is_pending(),
            "the request sits through the wait"
        );
        assert!(
            capacity.needs_daemon(1).now_or_never().is_some(),
            "the daemon that only waits cannot take a queued request, so its level grows one"
        );
        drop(wait);
        drop(lease);
        drop(slot);
    }

    /// The cap is applied where it is read: a request of a level that already
    /// waits with its cap of workers given back keeps its worker.
    #[nuclei::test]
    async fn a_wait_past_the_cap_keeps_the_worker() {
        let capacity = WorkerCapacity::new(2, 1);
        let first = WorkerTicket::new("first", "generation");
        let second = WorkerTicket::new("second", "generation");
        let first_lease = holding(&capacity, &first).await;
        let second_lease = holding(&capacity, &second).await;

        let mut first_wait = Box::pin(first_lease.released_while(
            gents_protocol::tool_names::BASH_TOOL_NAME,
            &[],
            Box::pin(std::future::pending::<()>()),
        ));
        assert!(poll_once(first_wait.as_mut()).is_pending());
        assert!(
            capacity.is_waiting(&first),
            "the level is under its cap, so the wait gives the worker back"
        );

        let mut second_wait = Box::pin(second_lease.released_while(
            gents_protocol::tool_names::BASH_TOOL_NAME,
            &[],
            Box::pin(std::future::pending::<()>()),
        ));
        assert!(poll_once(second_wait.as_mut()).is_pending());
        assert!(
            !capacity.is_waiting(&second),
            "the level is at its cap, so the next wait keeps its worker"
        );
        assert!(
            capacity.holds_a_worker(&second),
            "a request past the cap waits holding its worker"
        );
        drop(second_wait);
        drop(first_wait);
    }

    /// A level waits no more widely than it works: past the cap a request keeps
    /// its worker instead of waiting without one, so a burst of long bash calls
    /// starts the level's workers and its cap of daemons, not one daemon per
    /// request (Lean `WorkerCapacity.daemons_within_workers_and_waits`).
    #[nuclei::test]
    async fn the_wait_cap_bounds_the_daemons_of_a_level() {
        let level_workers = 8;
        let capped = WorkerCapacity::new(level_workers, level_workers);
        assert_eq!(
            burst(&capped, 64).await,
            (level_workers * 2, level_workers * 2),
            "a level takes its workers and its cap of waiting requests, no more"
        );

        let uncapped = WorkerCapacity::new(level_workers, usize::MAX);
        assert_eq!(
            burst(&uncapped, 64).await,
            (64, 64),
            "without a cap every waiting request takes a daemon of its own"
        );
    }

    /// Runs `count` requests through the slot loop's growth rule: each takes the
    /// daemon its level grew for it and then gives its worker back for a long
    /// bash call while the level is under its cap. Returns the requests the level
    /// took and the daemons it grew.
    async fn burst(capacity: &Arc<WorkerCapacity>, count: usize) -> (usize, usize) {
        use futures::FutureExt;

        let mut daemons = 1;
        let mut leases = Vec::new();
        let mut slots = Vec::new();
        for id in 0..count {
            while capacity.needs_daemon(daemons).now_or_never().is_some() {
                daemons += 1;
            }
            let slot = capacity.begin_request();
            let ticket = WorkerTicket::new(format!("doc{id}"), "generation");
            let Some(lease) = admit(capacity, &ticket).await else {
                break;
            };
            capacity.wait_ticket(&ticket, gents_protocol::tool_names::BASH_TOOL_NAME, &[], 0);
            leases.push(lease);
            slots.push(slot);
        }
        (leases.len(), daemons)
    }
}
