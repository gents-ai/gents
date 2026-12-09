use rapidhash::{HashMapExt, RapidHashMap};
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use nuclei::sync::{watch, CancellationToken, Semaphore};

use super::documents::{load_invocation, CallbackInvocationDoc};
use super::run::run_owned_invocation;
use super::CallbackEngine;

#[cfg(test)]
mod saturation_tests;

/// Concurrent callback plugin invocations in this process. Claimed invocations beyond it wait for a permit, so the cap trades latency for bounded CPU and memory and never drops work.
pub(super) const PLUGIN_CALLBACK_CONCURRENCY: usize = 32;

/// Process-local execution accounting is separate from the durable claim:
/// recovery must not interrupt an invocation whose attempt is still executing.
pub(crate) struct CallbackWorkers {
    active: Arc<Mutex<RapidHashMap<String, String>>>,
    permits: Arc<Semaphore>,
    saturated: Arc<AtomicBool>,
    slot_freed: watch::Sender<u64>,
    tasks: edge::Scope,
    cancel: CancellationToken,
}

struct ActiveWorker {
    active: Arc<Mutex<RapidHashMap<String, String>>>,
    id: String,
    permit: Option<nuclei::sync::OwnedSemaphorePermit>,
    slot_freed: watch::Sender<u64>,
}

impl Drop for ActiveWorker {
    fn drop(&mut self) {
        self.active
            .lock()
            .expect("callback workers poisoned")
            .remove(&self.id);
        drop(self.permit.take());
        self.slot_freed
            .send_modify(|seq| *seq = seq.wrapping_add(1));
    }
}

impl CallbackWorkers {
    pub(super) fn on(edge: &edge::Edge, limit: usize, cancel: CancellationToken) -> Self {
        let (slot_freed, _) = watch::channel(0u64);
        Self {
            active: Arc::default(),
            permits: Arc::new(Semaphore::new(limit)),
            saturated: Arc::new(AtomicBool::new(false)),
            slot_freed,
            tasks: edge.scope(),
            cancel,
        }
    }

    #[cfg(test)]
    pub(super) fn new(limit: usize, cancel: CancellationToken) -> Self {
        Self::on(&gents_store::test_support::test_edge(), limit, cancel)
    }

    pub(super) fn subscribe_slot_freed(&self) -> watch::Receiver<u64> {
        self.slot_freed.subscribe()
    }

    pub(super) fn is_saturated(&self) -> bool {
        self.saturated.load(Ordering::Acquire)
    }

    pub(super) fn take_saturated(&self) -> bool {
        self.saturated.swap(false, Ordering::AcqRel)
    }

    pub(super) fn mark_saturated(&self) {
        self.saturated.store(true, Ordering::Release);
    }

    pub(super) fn available_permits(&self) -> usize {
        self.permits.available_permits()
    }

    pub(super) fn contains(&self, id: &str) -> bool {
        self.active
            .lock()
            .expect("callback workers poisoned")
            .contains_key(id)
    }

    fn schedule(
        &self,
        id: String,
        callback: String,
        task: impl Future<Output = ()> + Send + 'static,
    ) -> bool {
        if self.cancel.is_cancelled() || self.contains(&id) {
            return false;
        }
        // Capacity leaves the durable invocation pending; admission must keep
        // draining arrivals so another callback's ready stage can be delivered.
        let Ok(permit) = self.permits.clone().try_acquire_owned() else {
            self.saturated.store(true, Ordering::Release);
            return false;
        };
        let mut active = self.active.lock().expect("callback workers poisoned");
        if active.contains_key(&id) {
            return false;
        }
        active.insert(id.clone(), callback);
        drop(active);
        let worker = ActiveWorker {
            active: self.active.clone(),
            id,
            permit: Some(permit),
            slot_freed: self.slot_freed.clone(),
        };
        drop(self.tasks.edge().spawn(async move {
            let _worker = worker;
            task.await;
        }));
        true
    }

    pub(super) fn prioritize(&self, invocations: &mut [CallbackInvocationDoc]) {
        let mut counts = RapidHashMap::<String, usize>::new();
        for callback in self
            .active
            .lock()
            .expect("callback workers poisoned")
            .values()
        {
            *counts.entry(callback.clone()).or_default() += 1;
        }
        // Preserve arrival order within equal ranks; a saturated callback must
        // not consume every newly free slot ahead of other ready stages.
        invocations
            .sort_by_key(|invocation| counts.get(&invocation.callback_id).copied().unwrap_or(0));
    }

    pub(super) async fn drain(&self) {
        self.tasks.close();
        let _ = self.tasks.drain(std::time::Duration::MAX).await;
    }

    pub(super) fn dispatch(
        &self,
        node: Arc<defra_node::Node>,
        access: gents_store::config_client::ConfigAccess,
        invocation: &CallbackInvocationDoc,
        callback: &gents_documents::Callback,
        ceiling: Option<std::path::PathBuf>,
        plugins: Arc<gents_toolcalls::plugin::executor::PluginExecutor>,
    ) {
        let id = invocation.invocation_id.clone();
        let owner = invocation.owner_node_did.clone();
        let agent = invocation.agent_did.clone();
        let callback = callback.clone();
        self.schedule(id.clone(), callback.callback_id.clone(), async move {
            let result = async {
                // A queued snapshot can finish before its slot opens.
                if let Some(current) = load_invocation(&node, &id, &owner, &agent).await? {
                    run_owned_invocation(
                        &node,
                        &access,
                        &current,
                        &callback,
                        ceiling.as_deref(),
                        &plugins,
                        Some(&node),
                    )
                    .await?;
                }
                anyhow::Ok(())
            }
            .await;
            if let Err(error) = result {
                tracing::warn!(invocation_id = %id, %error, "callback invocation run failed");
            }
        });
    }
}

impl CallbackEngine {
    pub(super) async fn execute_invocation(
        &self,
        invocation: &CallbackInvocationDoc,
        callback: &gents_documents::Callback,
    ) -> anyhow::Result<()> {
        let access = self.access_for_agent(&invocation.agent_did)?;
        if let Some(workers) = &self.workers {
            if matches!(
                callback.handler,
                gents_documents::CallbackHandler::Plugin { .. }
            ) {
                workers.dispatch(
                    self.node.clone(),
                    access,
                    invocation,
                    callback,
                    self.ceiling.clone(),
                    self.plugins.clone(),
                );
                return Ok(());
            }
        }
        run_owned_invocation(
            &self.node,
            &access,
            invocation,
            callback,
            self.ceiling.as_deref(),
            &self.plugins,
            Some(&self.node),
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_store::test_support::STALL_CEILING;
    use nuclei::sync::oneshot;
    use std::time::Duration;

    #[nuclei::test]
    async fn execution_overlaps_with_a_bound_and_deduplicates_active_attempts() {
        let workers = CallbackWorkers::new(2, CancellationToken::new());
        let (entered_tx, mut entered) = nuclei::sync::mpsc::unbounded_channel();
        let mut releases = Vec::new();
        for id in ["one", "two"] {
            let (release, waiting) = oneshot::channel();
            releases.push(release);
            let entered = entered_tx.clone();
            assert!(workers.schedule(id.into(), "busy".into(), async move {
                entered.send(id).unwrap();
                waiting.await.unwrap();
            }));
        }
        for _ in 0..2 {
            nuclei::time::timeout(STALL_CEILING, entered.recv())
                .await
                .unwrap()
                .unwrap();
        }
        assert!(!workers.schedule("one".into(), "busy".into(), async {
            panic!("duplicate active invocation")
        }));
        assert!(!workers.schedule("three".into(), "other".into(), async {
            panic!("exceeded capacity")
        }));
        assert!(!workers.contains("three"));
        assert_eq!(workers.permits.available_permits(), 0);
        assert!(entered.try_recv().is_err());
        releases.remove(0).send(()).unwrap();
        // The finished attempt returns its permit and leaves the active set in
        // one synchronous drop on this current-thread runtime, so the permit
        // coming back is the event that it has left.
        drop(
            nuclei::time::timeout(STALL_CEILING, workers.permits.acquire())
                .await
                .expect("the released attempt returns its permit")
                .unwrap(),
        );
        assert!(!workers.contains("one"));
        let entered_tx = entered_tx.clone();
        assert!(
            workers.schedule("three".into(), "other".into(), async move {
                entered_tx.send("three").unwrap();
            })
        );
        assert_eq!(
            nuclei::time::timeout(STALL_CEILING, entered.recv())
                .await
                .unwrap()
                .unwrap(),
            "three"
        );
        releases.remove(0).send(()).unwrap();
        workers.drain().await;
        assert!(workers.active.lock().unwrap().is_empty());
        assert_eq!(workers.permits.available_permits(), 2);
    }

    #[nuclei::test]
    async fn shutdown_stops_admission_and_drains_the_running_attempt() {
        let cancel = CancellationToken::new();
        let workers = CallbackWorkers::new(1, cancel.clone());
        let (release, waiting) = oneshot::channel();
        assert!(
            workers.schedule("running".into(), "busy".into(), async move {
                waiting.await.unwrap();
            })
        );
        cancel.cancel();
        assert!(!workers.schedule("pending".into(), "busy".into(), async {
            panic!("started after shutdown")
        }));
        assert!(!workers.contains("pending"));
        let mut drained = std::pin::pin!(workers.drain());
        // A negative check without a settled point: a drain cannot finish
        // while its attempt is held, so load can only make this pass.
        assert!(
            nuclei::time::timeout(Duration::from_millis(20), drained.as_mut())
                .await
                .is_err()
        );
        release.send(()).unwrap();
        nuclei::time::timeout(STALL_CEILING, drained).await.unwrap();
        assert!(!workers.contains("running"));
    }

    #[nuclei::test]
    async fn saturation_tracks_capacity_rejection_and_notifies_after_active_and_permit_drop() {
        let cancel = CancellationToken::new();
        let unsaturated = CallbackWorkers::new(2, cancel.clone());
        let (dup_release, dup_waiting) = oneshot::channel();
        let (dup_entered_tx, mut dup_entered) = nuclei::sync::mpsc::unbounded_channel();
        assert!(
            unsaturated.schedule("dup".into(), "busy".into(), async move {
                dup_entered_tx.send(()).unwrap();
                dup_waiting.await.unwrap();
            })
        );
        nuclei::time::timeout(STALL_CEILING, dup_entered.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(!unsaturated.schedule("dup".into(), "busy".into(), async {}));
        assert!(
            !unsaturated.is_saturated(),
            "duplicate rejection must not mark workers saturated"
        );
        dup_release.send(()).unwrap();
        unsaturated.drain().await;

        let workers = CallbackWorkers::new(1, cancel);
        let mut slot_freed = workers.subscribe_slot_freed();
        let (entered_tx, mut entered) = nuclei::sync::mpsc::unbounded_channel();
        let (release, waiting) = oneshot::channel();
        assert!(workers.schedule("one".into(), "busy".into(), async move {
            entered_tx.send(()).unwrap();
            waiting.await.unwrap();
        }));
        nuclei::time::timeout(STALL_CEILING, entered.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(!workers.is_saturated());
        assert!(!workers.schedule("one".into(), "busy".into(), async {}));
        assert!(
            !workers.is_saturated(),
            "duplicate rejection while full must not mark workers saturated"
        );
        assert_eq!(workers.available_permits(), 0);
        assert!(!workers.schedule("two".into(), "busy".into(), async {}));
        assert!(workers.is_saturated());

        release.send(()).unwrap();
        nuclei::time::timeout(STALL_CEILING, slot_freed.changed())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(workers.available_permits(), 1);
        assert!(!workers.contains("one"));
        assert!(workers.take_saturated());
        assert!(!workers.is_saturated());
        workers.drain().await;
    }
}
