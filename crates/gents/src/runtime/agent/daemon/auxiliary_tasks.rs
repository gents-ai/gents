use std::future::{poll_fn, Future};
use std::sync::{Arc, Mutex};
use std::task::{Poll, Waker};

use anyhow::Result;
use nuclei::task::{JoinError, JoinSet};

#[derive(Default)]
struct Tasks {
    jobs: JoinSet<Result<()>>,
    closed: bool,
    waiter: Option<Waker>,
}

/// A caller awaiting a tool can start audit work while its daemon is busy.
/// The daemon still owns every join and drains them before shutdown completes.
#[derive(Clone, Default)]
pub(super) struct AuxiliaryTasks(Arc<Mutex<Tasks>>);

impl AuxiliaryTasks {
    pub(super) fn spawn<F>(&self, job: F) -> Result<()>
    where
        F: Future<Output = Result<()>> + Send + 'static,
    {
        let waiter = {
            let mut tasks = self.0.lock().expect("auxiliary task lock poisoned");
            anyhow::ensure!(!tasks.closed, "auxiliary execution is shutting down");
            tasks.jobs.spawn(job);
            tasks.waiter.take()
        };
        if let Some(waiter) = waiter {
            waiter.wake();
        }
        Ok(())
    }

    pub(super) fn close(&self) {
        let waiter = {
            let mut tasks = self.0.lock().expect("auxiliary task lock poisoned");
            tasks.closed = true;
            tasks.waiter.take()
        };
        if let Some(waiter) = waiter {
            waiter.wake();
        }
    }

    pub(super) async fn join_next(&self) -> Option<std::result::Result<Result<()>, JoinError>> {
        poll_fn(|cx| {
            let mut tasks = self.0.lock().expect("auxiliary task lock poisoned");
            if tasks.jobs.is_empty() {
                if tasks.closed {
                    tasks.waiter = None;
                    Poll::Ready(None)
                } else {
                    register_waiter(&mut tasks.waiter, cx.waker());
                    Poll::Pending
                }
            } else {
                match tasks.jobs.poll_join_next(cx) {
                    Poll::Ready(joined) => {
                        tasks.waiter = None;
                        Poll::Ready(joined.map(|result| result.map(|(_, value)| value)))
                    }
                    Poll::Pending => {
                        register_waiter(&mut tasks.waiter, cx.waker());
                        Poll::Pending
                    }
                }
            }
        })
        .await
    }
}

fn register_waiter(slot: &mut Option<Waker>, waker: &Waker) {
    match slot {
        Some(existing) if existing.will_wake(waker) => {}
        _ => *slot = Some(waker.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::pin::pin;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::task::{Context, Wake};

    use gents_store::test_support::STALL_CEILING;
    use nuclei::sync::Notify;

    struct CountingWake(AtomicUsize);

    impl Wake for CountingWake {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::AcqRel);
        }

        fn wake_by_ref(self: &Arc<Self>) {
            self.0.fetch_add(1, Ordering::AcqRel);
        }
    }

    fn poll_until_parked<F>(mut future: std::pin::Pin<&mut F>) -> (Arc<CountingWake>, Waker)
    where
        F: Future,
    {
        let counter = Arc::new(CountingWake(AtomicUsize::new(0)));
        let waker = Waker::from(counter.clone());
        let mut cx = Context::from_waker(&waker);
        for _ in 0..8 {
            let before = counter.0.load(Ordering::Acquire);
            assert!(
                future.as_mut().poll(&mut cx).is_pending(),
                "expected join_next to stay pending while only an unfinished job is active"
            );
            if counter.0.load(Ordering::Acquire) == before {
                return (counter, waker);
            }
        }
        panic!("join_next kept self-waking instead of parking");
    }

    #[nuclei::test]
    async fn an_active_join_does_not_block_another_callers_audit() {
        for _ in 0..100 {
            let tasks = AuxiliaryTasks::default();
            let pending = Arc::new(Notify::new());
            tasks
                .spawn({
                    let pending = pending.clone();
                    async move {
                        pending.notified().await;
                        Ok(())
                    }
                })
                .unwrap();
            let joined = nuclei::spawn({
                let tasks = tasks.clone();
                async move { tasks.join_next().await }
            });
            nuclei::task::yield_now().await;
            tasks.spawn(async { Ok(()) }).unwrap();
            nuclei::time::timeout(STALL_CEILING, joined)
                .await
                .unwrap()
                .unwrap()
                .unwrap()
                .unwrap();
            tasks.close();
            assert!(tasks.spawn(async { Ok(()) }).is_err());
            pending.notify_one();
            nuclei::time::timeout(STALL_CEILING, tasks.join_next())
                .await
                .unwrap()
                .unwrap()
                .unwrap()
                .unwrap();
            assert!(tasks.join_next().await.is_none());
        }
    }

    #[nuclei::test]
    async fn spawn_wakes_join_next_already_parked_in_join_set() {
        let tasks = AuxiliaryTasks::default();
        let pending = Arc::new(Notify::new());
        tasks
            .spawn({
                let pending = pending.clone();
                async move {
                    pending.notified().await;
                    Ok(())
                }
            })
            .unwrap();

        let mut join = pin!(tasks.join_next());
        let (wakes, _waker) = poll_until_parked(join.as_mut());
        let wakes_while_parked = wakes.0.load(Ordering::Acquire);

        tasks.spawn(async { Ok(()) }).unwrap();
        assert!(
            wakes.0.load(Ordering::Acquire) > wakes_while_parked,
            "spawn must wake a join_next already parked inside JoinSet::poll_join_next"
        );

        nuclei::time::timeout(STALL_CEILING, join)
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .unwrap();

        // Closing while the first task is still running must drain it before returning None.
        let mut drain = pin!(tasks.join_next());
        let _ = poll_until_parked(drain.as_mut());
        tasks.close();
        assert!(tasks.spawn(async { Ok(()) }).is_err());
        let _ = poll_until_parked(drain.as_mut());

        pending.notify_one();
        nuclei::time::timeout(STALL_CEILING, drain)
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(tasks.join_next().await.is_none());
    }

    #[nuclei::test]
    async fn close_wakes_join_next_parked_on_empty_set() {
        let tasks = AuxiliaryTasks::default();
        let mut join = pin!(tasks.join_next());
        let (wakes, _waker) = poll_until_parked(join.as_mut());
        let wakes_while_parked = wakes.0.load(Ordering::Acquire);

        tasks.close();
        assert!(
            wakes.0.load(Ordering::Acquire) > wakes_while_parked,
            "close must wake a join_next parked on an empty set"
        );
        assert!(nuclei::time::timeout(STALL_CEILING, join)
            .await
            .unwrap()
            .is_none());
    }
}
