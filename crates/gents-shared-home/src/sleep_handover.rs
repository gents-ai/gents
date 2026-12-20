//! Handing a shared home to another device before the system sleeps, on
//! systems that announce sleep and let a program delay it while it holds a
//! lock.

use std::future::Future;
use std::time::Duration;

use nuclei::sync::watch;

/// What the system tells a program about sleep.
pub(crate) trait SleepSignals: Send {
    /// While held, the system waits for its release before it sleeps, at
    /// most [`SleepSignals::allowance`].
    type Lock: Send;

    /// Take a lock that delays the next sleep.
    fn inhibit(&mut self) -> impl Future<Output = Result<Self::Lock, SleepSignalError>> + Send;

    /// The next announcement: `true` before the system sleeps, `false` once
    /// it woke. `None` once the system stops announcing.
    fn next(&mut self) -> impl Future<Output = Option<bool>> + Send;

    /// How long the system waits for a held lock.
    fn allowance(&self) -> Duration;
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum SleepSignalError {
    #[error("the system refused a sleep delay lock: {0}")]
    Inhibit(String),
}

/// Until `shutdown`: before each sleep `signals` announces, run `leave` with
/// `allowance` or the system's allowance, whichever is shorter, and release
/// the delay lock once it finished or that time ran out. Once begun, the
/// handover owns the proposal pause until it settles; releasing the lock
/// or observing shutdown cannot cancel it.
pub(crate) async fn hand_over_before_sleep<S, L, F>(
    mut signals: S,
    allowance: Duration,
    mut leave: L,
    mut shutdown: watch::Receiver<bool>,
) where
    S: SleepSignals,
    L: FnMut(Duration) -> F,
    F: Future<Output = ()>,
{
    let mut lock = take_lock(&mut signals).await;
    loop {
        let announced = nuclei::select! {
            biased;
            _ = shutdown.wait_for(|stopping| *stopping) => return,
            announced = signals.next() => announced,
        };
        match announced {
            None => return,
            Some(true) => {
                let Some(held) = lock.take() else {
                    continue;
                };
                let budget = allowance.min(signals.allowance());
                let stopping = shutdown.clone();
                let handover = async {
                    // Shutdown can win the selection before the first poll.
                    if !*stopping.borrow() {
                        leave(budget).await;
                    }
                };
                futures::pin_mut!(handover);
                let finished = nuclei::select! {
                    biased;
                    _ = shutdown.wait_for(|stopping| *stopping) => false,
                    result = nuclei::time::timeout(budget, &mut handover) => result.is_ok(),
                };
                drop(held);
                if !finished {
                    handover.await;
                }
            }
            Some(false) => {
                if lock.is_none() {
                    lock = take_lock(&mut signals).await;
                }
            }
        }
    }
}

async fn take_lock<S>(signals: &mut S) -> Option<S::Lock>
where
    S: SleepSignals,
{
    match signals.inhibit().await {
        Ok(lock) => Some(lock),
        Err(error) => {
            tracing::warn!(%error, "the shared home will not be handed over before sleep");
            None
        }
    }
}

#[cfg(all(target_os = "linux", feature = "vera"))]
pub(crate) mod logind;

#[cfg(test)]
mod tests;
