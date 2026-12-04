//! Keeps the router task alive across failures. A router that exits with an
//! error is restarted alone, after an exponential backoff; after
//! `max_failed_restarts` restarts in a row fail, it is held in a terminal
//! Failed state and the process stays up. Exiting would only let launchd
//! restart the process into the same failure.

use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use rand::Rng;
use tokio::sync::watch;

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

    /// The ceiling plus up to a quarter of it, placed by `jitter_permille`
    /// (`0..=1000`). Jitter only adds delay, so no restart waits less than the
    /// ceiling, and the result never exceeds `cap`. Lean `RouterRestart.delay`.
    fn delay(self, attempt: u32, jitter_permille: u64) -> Duration {
        let ceiling = self.ceiling(attempt);
        let quarter_ms = ceiling.as_millis() as u64 / 4;
        let spread_ms = quarter_ms * jitter_permille.min(JITTER_SCALE) / JITTER_SCALE;
        (ceiling + Duration::from_millis(spread_ms)).min(self.cap)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RestartDecision {
    After(Duration),
    Failed,
}

/// Consecutive failed runs of the router. Reset by a run that served for the
/// stable period, so only a router that keeps failing quickly reaches Failed.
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

/// Records when a router run began serving: its gate is open and it is ready to
/// route. The stable-run clock starts here, so time spent waiting for startup
/// readiness or the gate does not count toward a stable run.
#[derive(Clone, Default)]
pub(crate) struct ServingMark(Arc<Mutex<Option<tokio::time::Instant>>>);

impl ServingMark {
    pub(crate) fn mark(&self) {
        let mut started = self.0.lock().expect("serving mark lock");
        if started.is_none() {
            *started = Some(tokio::time::Instant::now());
        }
    }

    #[cfg(test)]
    pub(crate) fn is_serving(&self) -> bool {
        self.0.lock().expect("serving mark lock").is_some()
    }

    /// How long this run has served, or zero if it never began serving.
    fn served_for(&self) -> Duration {
        self.0
            .lock()
            .expect("serving mark lock")
            .map_or(Duration::ZERO, |started| started.elapsed())
    }
}

/// Runs the router until it stops cleanly, restarting it after each error.
///
/// A clean return (the runtime shutting down) ends the supervision. An error
/// once shutdown is flagged is returned as is, with no report and no restart.
/// `reopen_admission` runs before each restart; the production closure reopens
/// the gate only while the runtime is not closing. `report_failed` receives the
/// summary of the terminal Failed state.
pub(crate) async fn supervise_router<Run, RunFut, Reopen, ReopenFut, Report, ReportFut>(
    mut run: Run,
    mut shutdown: watch::Receiver<bool>,
    mut reopen_admission: Reopen,
    report_failed: Report,
    policy: RestartPolicy,
) -> Result<()>
where
    Run: FnMut(ServingMark) -> RunFut,
    RunFut: Future<Output = Result<()>>,
    Reopen: FnMut() -> ReopenFut,
    ReopenFut: Future<Output = ()>,
    Report: FnOnce(String) -> ReportFut,
    ReportFut: Future<Output = ()>,
{
    let mut ledger = RestartLedger::default();
    loop {
        let serving = ServingMark::default();
        let error = match run(serving.clone()).await {
            Ok(()) => return Ok(()),
            Err(error) => error,
        };
        if *shutdown.borrow() {
            return Err(error);
        }
        let ran_for = serving.served_for();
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
                reopen_admission().await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex as StdMutex;

    use super::*;

    const POLICY: RestartPolicy = ROUTER_RESTART_POLICY;
    const NO_JITTER: u64 = 0;
    const FULL_JITTER: u64 = JITTER_SCALE;

    #[test]
    fn failures_back_off_exponentially_to_the_cap_and_fail_after_five_restarts() {
        let mut ledger = RestartLedger::default();
        let mut delays = Vec::new();
        loop {
            match ledger.after_failure(POLICY, Duration::ZERO, NO_JITTER) {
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
    fn jitter_only_adds_delay_above_the_ceiling() {
        let mut ledger = RestartLedger::default();
        assert_eq!(
            ledger.after_failure(POLICY, Duration::ZERO, NO_JITTER),
            RestartDecision::After(Duration::from_secs(1)),
            "no jitter leaves the first restart at the base, never below it"
        );
        let mut ledger = RestartLedger::default();
        assert_eq!(
            ledger.after_failure(POLICY, Duration::ZERO, FULL_JITTER),
            RestartDecision::After(Duration::from_millis(1250)),
            "full jitter adds a quarter of the ceiling"
        );
    }

    #[test]
    fn no_restart_delay_is_below_the_base() {
        for jitter in [0, 1, 500, 999, FULL_JITTER] {
            let mut ledger = RestartLedger::default();
            match ledger.after_failure(POLICY, Duration::ZERO, jitter) {
                RestartDecision::After(delay) => assert!(delay >= POLICY.base, "{delay:?}"),
                RestartDecision::Failed => panic!("the first failure is not terminal"),
            }
        }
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
            ledger.after_failure(POLICY, Duration::ZERO, NO_JITTER),
            RestartDecision::After(Duration::from_secs(1))
        );
        assert_eq!(
            ledger.after_failure(POLICY, Duration::ZERO, NO_JITTER),
            RestartDecision::After(Duration::from_secs(2))
        );
        assert_eq!(
            ledger.after_failure(POLICY, POLICY.stable_run, NO_JITTER),
            RestartDecision::After(Duration::from_secs(1)),
            "a run that served the stable period starts the next backoff from the base"
        );
    }

    #[derive(Clone, Default)]
    struct Starts(Arc<StdMutex<Vec<tokio::time::Instant>>>);

    impl Starts {
        fn record(&self) -> usize {
            let mut starts = self.0.lock().unwrap();
            starts.push(tokio::time::Instant::now());
            starts.len()
        }
        fn count(&self) -> usize {
            self.0.lock().unwrap().len()
        }
        fn at(&self, index: usize) -> tokio::time::Instant {
            self.0.lock().unwrap()[index]
        }
    }

    /// Reports and reopen calls the supervisor made, for assertions.
    #[derive(Clone, Default)]
    struct Effects {
        reports: Arc<StdMutex<Vec<String>>>,
        reopens: Arc<StdMutex<usize>>,
    }

    impl Effects {
        fn report_sink(&self) -> impl FnOnce(String) -> std::future::Ready<()> {
            let reports = self.reports.clone();
            move |summary: String| {
                reports.lock().unwrap().push(summary);
                std::future::ready(())
            }
        }
        fn reopen(&self) -> impl FnMut() -> std::future::Ready<()> {
            let reopens = self.reopens.clone();
            move || {
                *reopens.lock().unwrap() += 1;
                std::future::ready(())
            }
        }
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
        let starts = Starts::default();
        let effects = Effects::default();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let run_starts = starts.clone();
        let supervisor = tokio::spawn(supervise_router(
            move |_serving| {
                run_starts.record();
                async { Err(anyhow::anyhow!("router boom")) }
            },
            shutdown_rx,
            effects.reopen(),
            effects.report_sink(),
            POLICY,
        ));
        settle().await;
        assert_eq!(starts.count(), 1, "the first run starts at once");

        // Each restart comes after its ceiling, plus at most a quarter of it.
        for (restart, ceiling_secs) in [1u64, 2, 4, 8, 16].into_iter().enumerate() {
            let ceiling_ms = ceiling_secs * 1000;
            advance_ms(ceiling_ms - 1).await;
            assert_eq!(
                starts.count(),
                restart + 1,
                "restart {} came before its ceiling of {ceiling_ms} ms",
                restart + 1
            );
            advance_ms(ceiling_ms / 4 + 1).await;
            assert_eq!(
                starts.count(),
                restart + 2,
                "restart {} did not come within 1.25x its ceiling",
                restart + 1
            );
        }
        assert_eq!(
            *effects.reopens.lock().unwrap(),
            5,
            "admission is reopened before each of the five restarts"
        );

        advance_ms(3_600_000).await;
        assert_eq!(
            starts.count(),
            6,
            "a Failed router is never restarted again"
        );
        assert!(
            !supervisor.is_finished(),
            "the Failed router holds the task so the process stays up"
        );
        {
            let reports = effects.reports.lock().unwrap();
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
        let starts = Starts::default();
        let effects = Effects::default();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let run_starts = starts.clone();
        let supervisor = tokio::spawn(supervise_router(
            move |_serving| {
                run_starts.record();
                async { Err(anyhow::anyhow!("router boom")) }
            },
            shutdown_rx,
            effects.reopen(),
            effects.report_sink(),
            POLICY,
        ));
        advance_ms(100).await;
        shutdown_tx.send(true).unwrap();
        supervisor
            .await
            .unwrap()
            .expect("a shutdown during backoff ends the supervisor cleanly");
        assert_eq!(starts.count(), 1, "the router is not restarted");
        assert_eq!(
            *effects.reopens.lock().unwrap(),
            0,
            "admission stays as it was"
        );
        assert!(
            effects.reports.lock().unwrap().is_empty(),
            "no terminal failure"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn an_error_after_shutdown_is_returned_without_report_or_restart() {
        let starts = Starts::default();
        let effects = Effects::default();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let shutdown_tx = Arc::new(shutdown_tx);
        let run_starts = starts.clone();
        let run_shutdown = shutdown_tx.clone();
        let result = supervise_router(
            move |_serving| {
                run_starts.record();
                run_shutdown.send_replace(true);
                async { Err(anyhow::anyhow!("failed while stopping")) }
            },
            shutdown_rx,
            effects.reopen(),
            effects.report_sink(),
            POLICY,
        )
        .await;
        let error = result.expect_err("the error from the stopping run is returned");
        assert!(format!("{error:#}").contains("failed while stopping"));
        assert_eq!(starts.count(), 1);
        assert_eq!(*effects.reopens.lock().unwrap(), 0);
        assert!(effects.reports.lock().unwrap().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_clean_router_exit_is_not_restarted() {
        let starts = Starts::default();
        let effects = Effects::default();
        let (_shutdown_tx, shutdown_rx) = watch::channel(false);
        let run_starts = starts.clone();
        tokio::time::timeout(
            Duration::from_secs(1),
            supervise_router(
                move |_serving| {
                    run_starts.record();
                    async { Ok(()) }
                },
                shutdown_rx,
                effects.reopen(),
                effects.report_sink(),
                POLICY,
            ),
        )
        .await
        .expect("a clean exit returns at once rather than waiting for a restart")
        .expect("a clean exit is returned as is");
        assert_eq!(starts.count(), 1);
        assert!(effects.reports.lock().unwrap().is_empty());
    }

    /// Two quick failures, then a run that served the stable period and failed.
    /// That failure must reset the count, so the next restart waits the base
    /// delay. Without the reset the third step (4 s) would apply.
    #[tokio::test(start_paused = true)]
    async fn a_stable_run_after_failures_resets_the_next_delay_to_the_base() {
        let starts = Starts::default();
        let effects = Effects::default();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let run_starts = starts.clone();
        let supervisor = tokio::spawn(supervise_router(
            move |serving| {
                let run = run_starts.record();
                async move {
                    if run == 3 {
                        serving.mark();
                        tokio::time::advance(POLICY.stable_run).await;
                    }
                    Err(anyhow::anyhow!("router boom"))
                }
            },
            shutdown_rx,
            effects.reopen(),
            effects.report_sink(),
            POLICY,
        ));
        // Let run 1 fail and schedule its restart before the clock moves.
        settle().await;
        assert_eq!(starts.count(), 1, "the first run starts at once");
        // Each advance moves the clock in one step, so the windows are stepped:
        // run 1's restart is due within 1.25 s, run 2's within 2.5 s after it.
        advance_ms(1250).await;
        assert_eq!(starts.count(), 2, "run 1 restarts within its 1 s base");
        advance_ms(2500).await;
        assert_eq!(starts.count(), 3, "run 2 restarts within its 2 s step");

        // Run 3 served for the stable period (it advances the clock by that period
        // while serving), then failed. Its restart must come within the base delay
        // (at most 1.25 s), not the third step.
        settle().await;
        assert_eq!(starts.count(), 3);
        advance_ms(1250).await;
        assert_eq!(
            starts.count(),
            4,
            "the restart after a stable run waits the base delay, not the third step"
        );
        let gap = starts.at(3) - starts.at(2);
        assert!(
            gap >= POLICY.stable_run,
            "run 3 was counted as stable: {gap:?}"
        );

        shutdown_tx.send(true).unwrap();
        supervisor.await.unwrap().unwrap();
    }

    /// Time spent waiting before serving is not served time: a run that never
    /// reached serving counts as a fast failure, so the backoff keeps growing.
    #[tokio::test(start_paused = true)]
    async fn time_waiting_for_the_gate_does_not_count_as_a_stable_run() {
        let starts = Starts::default();
        let effects = Effects::default();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let run_starts = starts.clone();
        let supervisor = tokio::spawn(supervise_router(
            move |_serving| {
                let run = run_starts.record();
                async move {
                    if run == 3 {
                        // Waits far longer than the stable period, never serving.
                        tokio::time::advance(Duration::from_secs(600)).await;
                    }
                    Err(anyhow::anyhow!("router boom"))
                }
            },
            shutdown_rx,
            effects.reopen(),
            effects.report_sink(),
            POLICY,
        ));
        // Runs 1 and 2 fail at once. Run 3 waits 10 minutes without serving.
        settle().await;
        advance_ms(1250).await;
        advance_ms(2500).await;
        settle().await;
        assert_eq!(
            starts.count(),
            3,
            "run 3 waited 10 minutes before failing, so its backoff starts after that"
        );
        // The third step is 4 s (at most 5 s); a reset would make it 1.25 s.
        advance_ms(1250).await;
        assert_eq!(
            starts.count(),
            3,
            "a run that never served does not reset the backoff"
        );
        advance_ms(3750).await;
        assert_eq!(starts.count(), 4);

        shutdown_tx.send(true).unwrap();
        supervisor.await.unwrap().unwrap();
    }
}
