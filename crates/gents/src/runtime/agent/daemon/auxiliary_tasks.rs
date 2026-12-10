use std::future::{poll_fn, Future};
use std::sync::{Arc, Mutex};
use std::task::Poll;

use anyhow::Result;
use nuclei::sync::Notify;
use nuclei::task::{JoinError, JoinSet};

#[derive(Default)]
struct Tasks {
    jobs: JoinSet<Result<()>>,
    closed: bool,
}

#[derive(Default)]
struct State {
    tasks: Mutex<Tasks>,
    changed: Notify,
}

/// A caller awaiting a tool can start audit work while its daemon is busy.
/// The daemon still owns every join and drains them before shutdown completes.
#[derive(Clone, Default)]
pub(super) struct AuxiliaryTasks(Arc<State>);

impl AuxiliaryTasks {
    pub(super) fn spawn<F>(&self, job: F) -> Result<()>
    where
        F: Future<Output = Result<()>> + Send + 'static,
    {
        let mut tasks = self.0.tasks.lock().expect("auxiliary task lock poisoned");
        anyhow::ensure!(!tasks.closed, "auxiliary execution is shutting down");
        tasks.jobs.spawn(job);
        self.0.changed.notify_one();
        Ok(())
    }

    pub(super) fn close(&self) {
        self.0
            .tasks
            .lock()
            .expect("auxiliary task lock poisoned")
            .closed = true;
        self.0.changed.notify_one();
    }

    pub(super) async fn join_next(&self) -> Option<std::result::Result<Result<()>, JoinError>> {
        loop {
            let changed = self.0.changed.notified();
            let (joined, closed) = poll_fn(|cx| {
                let mut tasks = self.0.tasks.lock().expect("auxiliary task lock poisoned");
                let closed = tasks.closed;
                if tasks.jobs.is_empty() {
                    Poll::Ready((None, closed))
                } else {
                    tasks
                        .jobs
                        .poll_join_next(cx)
                        .map(|joined| (joined.map(|result| result.map(|(_, value)| value)), closed))
                }
            })
            .await;
            if joined.is_some() || closed {
                return joined;
            }
            changed.await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[nuclei::test]
    async fn an_active_join_does_not_block_another_callers_audit() {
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
        nuclei::time::timeout(Duration::from_secs(5), joined)
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .unwrap();
        tasks.close();
        assert!(tasks.spawn(async { Ok(()) }).is_err());
        pending.notify_one();
        tasks.join_next().await.unwrap().unwrap().unwrap();
        assert!(tasks.join_next().await.is_none());
    }
}
