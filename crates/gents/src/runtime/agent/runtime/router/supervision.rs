//! Keeps the router task alive across failures. A router that exits with an
//! error is restarted alone, after an exponential backoff; after
//! `max_failed_restarts` restarts in a row fail, it is held in a terminal
//! Failed state and the process stays up. Exiting would only let launchd
//! restart the process into the same failure.

use std::future::Future;
use std::time::Duration;

use anyhow::Result;
use rand::Rng;
use tokio::sync::watch;

use super::RuntimeAdmissionGate;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RestartPolicy {
    pub(crate) base: Duration,
    pub(crate) cap: Duration,
    pub(crate) stable_run: Duration,
    pub(crate) max_failed_restarts: u32,
}

pub(crate) const ROUTER_RESTART_POLICY: RestartPolicy = RestartPolicy {
    base: Duration::from_secs(1),
    cap: Duration::from_secs(60),
    stable_run: Duration::from_secs(5 * 60),
    max_failed_restarts: 5,
};

/// The jitter fraction spans `0..=JITTER_SCALE`.
const JITTER_SCALE: u64 = 1000;

impl RestartPolicy {
    /// The ceiling of the delay after `attempt` consecutive failures: `base`
    /// doubled per attempt, never above `cap`.
    fn ceiling(self, attempt: u32) -> Duration {
        let exponent = attempt.saturating_sub(1);
        self.base
            .checked_mul(1u32.checked_shl(exponent).unwrap_or(u32::MAX))
            .unwrap_or(self.cap)
            .min(self.cap)
    }

    /// A delay in the upper half of the ceiling, placed by `jitter_permille`
    /// (`0..=1000`): zero gives half the ceiling, the full scale gives all of it.
    fn delay(self, attempt: u32, jitter_permille: u64) -> Duration {
        let ceiling = self.ceiling(attempt);
        let half = ceiling / 2;
        let spread = half.as_millis() as u64 * jitter_permille.min(JITTER_SCALE) / JITTER_SCALE;
        half + Duration::from_millis(spread)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RestartDecision {
    After(Duration),
    Failed,
}

/// Consecutive failed runs of the router. Reset by a run that lasted the stable
/// period, so only a router that keeps failing quickly reaches the terminal state.
#[derive(Debug, Default)]
pub(crate) struct RestartLedger {
    pub(crate) consecutive_failures: u32,
}

impl RestartLedger {
    pub(crate) fn after_failure(
        &mut self,
        policy: RestartPolicy,
        ran_for: Duration,
        jitter_permille: u64,
    ) -> RestartDecision {
        if ran_for >= policy.stable_run {
            self.consecutive_failures = 0;
        }
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        if self.consecutive_failures > policy.max_failed_restarts {
            return RestartDecision::Failed;
        }
        RestartDecision::After(policy.delay(self.consecutive_failures, jitter_permille))
    }
}

/// Runs the router until it stops cleanly, restarting it after each error.
///
/// A clean return (the runtime shutting down) ends the supervision. An error
/// during shutdown is returned as is, and no restart follows a shutdown signal.
/// `report_failed` receives the summary of a terminal Failed state.
pub(crate) async fn supervise_router<F, Fut, R, Rf>(
    mut run: F,
    mut shutdown: watch::Receiver<bool>,
    admission_gate: RuntimeAdmissionGate,
    report_failed: R,
    policy: RestartPolicy,
) -> Result<()>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<()>>,
    R: FnOnce(String) -> Rf,
    Rf: Future<Output = ()>,
{
    let mut ledger = RestartLedger::default();
    loop {
        let started = tokio::time::Instant::now();
        let error = match run().await {
            Ok(()) => return Ok(()),
            Err(error) => error,
        };
        if *shutdown.borrow() {
            return Err(error);
        }
        let ran_for = started.elapsed();
        let jitter = rand::rng().random_range(0..=JITTER_SCALE);
        match ledger.after_failure(policy, ran_for, jitter) {
            RestartDecision::Failed => {
                tracing::error!(
                    error = %format!("{error:#}"),
                    consecutive_failures = ledger.consecutive_failures,
                    "router failed terminally: restarts are exhausted; requests stay durable and unrouted until the process restarts"
                );
                report_failed(format!(
                    "router failed terminally after {} consecutive failures: {error:#}",
                    ledger.consecutive_failures
                ))
                .await;
                let _ = shutdown.wait_for(|stopping| *stopping).await;
                return Ok(());
            }
            RestartDecision::After(delay) => {
                tracing::error!(
                    error = %format!("{error:#}"),
                    consecutive_failures = ledger.consecutive_failures,
                    delay_ms = delay.as_millis() as u64,
                    "router task failed; restarting the router after backoff"
                );
                tokio::select! {
                    biased;
                    _ = shutdown.wait_for(|stopping| *stopping) => return Ok(()),
                    () = tokio::time::sleep(delay) => {}
                }
                if *shutdown.borrow() {
                    return Ok(());
                }
                // The failed run closed admission; the restarted router
                // acknowledges its generation before it routes anything.
                admission_gate.open().await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    const POLICY: RestartPolicy = ROUTER_RESTART_POLICY;
    const NO_JITTER: u64 = 0;
    const FULL_JITTER: u64 = JITTER_SCALE;

    #[test]
    fn failures_back_off_exponentially_to_the_cap_and_fail_after_five_restarts() {
        let mut ledger = RestartLedger::default();
        let mut delays = Vec::new();
        loop {
            match ledger.after_failure(POLICY, Duration::ZERO, FULL_JITTER) {
                RestartDecision::After(delay) => delays.push(delay),
                RestartDecision::Failed => break,
            }
        }
        assert_eq!(
            delays,
            [1, 2, 4, 8, 16].map(Duration::from_secs),
            "each restart waits twice as long as the last, and the sixth consecutive failure is terminal"
        );
        assert_eq!(ledger.consecutive_failures, 6);
    }

    #[test]
    fn jitter_places_each_delay_between_half_and_all_of_its_ceiling() {
        let mut ledger = RestartLedger::default();
        assert_eq!(
            ledger.after_failure(POLICY, Duration::ZERO, NO_JITTER),
            RestartDecision::After(Duration::from_millis(500))
        );
        let mut ledger = RestartLedger::default();
        assert_eq!(
            ledger.after_failure(POLICY, Duration::ZERO, FULL_JITTER),
            RestartDecision::After(Duration::from_secs(1))
        );
    }

    #[test]
    fn the_delay_is_capped_at_sixty_seconds() {
        let capped = RestartPolicy {
            max_failed_restarts: 64,
            ..POLICY
        };
        let mut ledger = RestartLedger::default();
        let last = (0..20)
            .filter_map(
                |_| match ledger.after_failure(capped, Duration::ZERO, FULL_JITTER) {
                    RestartDecision::After(delay) => Some(delay),
                    RestartDecision::Failed => None,
                },
            )
            .last()
            .unwrap();
        assert_eq!(last, Duration::from_secs(60));
    }

    #[test]
    fn the_restart_decision_matches_the_lean_model() {
        gents_lean_vocab::families::router_restart_ledger_decision::replay(|i| {
            let policy = RestartPolicy {
                base: Duration::from_millis(i.base),
                cap: Duration::from_millis(i.cap),
                stable_run: Duration::from_millis(i.stable_ms),
                max_failed_restarts: u32::try_from(i.max_failed_restarts).unwrap(),
            };
            let mut ledger = RestartLedger {
                consecutive_failures: u32::try_from(i.consecutive).unwrap(),
            };
            match ledger.after_failure(
                policy,
                Duration::from_millis(i.ran_for_ms),
                i.jitter_permille,
            ) {
                RestartDecision::After(delay) => Some(u64::try_from(delay.as_millis()).unwrap()),
                RestartDecision::Failed => None,
            }
        });
    }

    #[test]
    fn a_stable_run_resets_the_backoff() {
        let mut ledger = RestartLedger::default();
        assert_eq!(
            ledger.after_failure(POLICY, Duration::ZERO, FULL_JITTER),
            RestartDecision::After(Duration::from_secs(1))
        );
        assert_eq!(
            ledger.after_failure(POLICY, Duration::ZERO, FULL_JITTER),
            RestartDecision::After(Duration::from_secs(2))
        );
        assert_eq!(
            ledger.after_failure(POLICY, POLICY.stable_run, FULL_JITTER),
            RestartDecision::After(Duration::from_secs(1)),
            "a run that lasted the stable period starts the next backoff from the base"
        );
    }

    fn gate() -> RuntimeAdmissionGate {
        RuntimeAdmissionGate::closed()
    }

    fn recording() -> (
        Arc<Mutex<Vec<String>>>,
        impl FnOnce(String) -> std::future::Ready<()>,
    ) {
        let reports = Arc::new(Mutex::new(Vec::new()));
        let sink = reports.clone();
        let report = move |summary: String| {
            sink.lock().unwrap().push(summary);
            std::future::ready(())
        };
        (reports, report)
    }

    /// Lets the supervisor run until it waits on the clock again.
    async fn settle() {
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
    }

    async fn advance_ms(ms: u64) {
        tokio::time::advance(Duration::from_millis(ms)).await;
        settle().await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_failing_router_restarts_with_growing_delays_then_holds_failed_without_exiting() {
        let starts = Arc::new(Mutex::new(0usize));
        let (reports, report) = recording();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let run_starts = starts.clone();
        let supervisor = tokio::spawn(supervise_router(
            move || {
                *run_starts.lock().unwrap() += 1;
                async { Err(anyhow::anyhow!("router boom")) }
            },
            shutdown_rx,
            gate(),
            report,
            POLICY,
        ));
        settle().await;
        assert_eq!(*starts.lock().unwrap(), 1, "the first run starts at once");

        for (restart, ceiling_secs) in [1u64, 2, 4, 8, 16].into_iter().enumerate() {
            let ceiling_ms = ceiling_secs * 1000;
            advance_ms(ceiling_ms / 2 - 1).await;
            assert_eq!(
                *starts.lock().unwrap(),
                restart + 1,
                "restart {} came before its backoff floor of {} ms",
                restart + 1,
                ceiling_ms / 2
            );
            advance_ms(ceiling_ms / 2 + 1).await;
            assert_eq!(
                *starts.lock().unwrap(),
                restart + 2,
                "restart {} did not come within its ceiling of {ceiling_ms} ms",
                restart + 1
            );
        }

        advance_ms(3_600_000).await;
        assert_eq!(
            *starts.lock().unwrap(),
            6,
            "a Failed router is never restarted again"
        );
        assert!(
            !supervisor.is_finished(),
            "the Failed router holds the task so the process stays up"
        );
        {
            let reports = reports.lock().unwrap();
            assert_eq!(reports.len(), 1, "Failed is reported once");
            assert!(reports[0].contains("router boom"));
        }

        shutdown_tx.send(true).unwrap();
        supervisor
            .await
            .unwrap()
            .expect("shutdown ends a Failed router without error");
    }

    #[tokio::test(start_paused = true)]
    async fn a_shutdown_during_backoff_does_not_restart_the_router() {
        let starts = Arc::new(Mutex::new(0usize));
        let (reports, report) = recording();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let run_starts = starts.clone();
        let supervisor = tokio::spawn(supervise_router(
            move || {
                *run_starts.lock().unwrap() += 1;
                async { Err(anyhow::anyhow!("router boom")) }
            },
            shutdown_rx,
            gate(),
            report,
            POLICY,
        ));
        advance_ms(100).await;
        shutdown_tx.send(true).unwrap();
        supervisor
            .await
            .unwrap()
            .expect("a shutdown during backoff ends the supervisor cleanly");
        assert_eq!(*starts.lock().unwrap(), 1, "the router is not restarted");
        assert!(reports.lock().unwrap().is_empty(), "no terminal failure");
    }

    #[tokio::test(start_paused = true)]
    async fn a_clean_router_exit_is_not_restarted() {
        let starts = Arc::new(Mutex::new(0usize));
        let (reports, report) = recording();
        let (_shutdown_tx, shutdown_rx) = watch::channel(false);
        let run_starts = starts.clone();
        supervise_router(
            move || {
                *run_starts.lock().unwrap() += 1;
                async { Ok(()) }
            },
            shutdown_rx,
            gate(),
            report,
            POLICY,
        )
        .await
        .expect("a clean exit is returned as is");
        assert_eq!(*starts.lock().unwrap(), 1);
        assert!(reports.lock().unwrap().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_run_that_lasted_the_stable_period_resets_the_backoff_in_the_supervisor() {
        let starts = Arc::new(Mutex::new(0usize));
        let (_reports, report) = recording();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let run_starts = starts.clone();
        let supervisor = tokio::spawn(supervise_router(
            move || {
                let index = {
                    let mut starts = run_starts.lock().unwrap();
                    *starts += 1;
                    *starts
                };
                async move {
                    if index == 1 {
                        tokio::time::advance(POLICY.stable_run).await;
                    }
                    Err(anyhow::anyhow!("router boom"))
                }
            },
            shutdown_rx,
            gate(),
            report,
            POLICY,
        ));
        settle().await;
        assert_eq!(
            *starts.lock().unwrap(),
            1,
            "the first run lasted the stable period"
        );

        // The first failure follows a stable run, so its backoff is the base step.
        advance_ms(499).await;
        assert_eq!(*starts.lock().unwrap(), 1, "no restart before 500 ms");
        advance_ms(501).await;
        assert_eq!(*starts.lock().unwrap(), 2, "the restart is within 1 s");

        // The second run failed at once, so its backoff is the second step.
        advance_ms(999).await;
        assert_eq!(*starts.lock().unwrap(), 2, "no restart before 1 s");
        advance_ms(1001).await;
        assert_eq!(
            *starts.lock().unwrap(),
            3,
            "the second restart is within 2 s"
        );

        shutdown_tx.send(true).unwrap();
        supervisor.await.unwrap().unwrap();
    }
}
