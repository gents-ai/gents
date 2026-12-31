use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use nuclei::sync::CancellationToken;
use serde::{Deserialize, Serialize};

use crate::runner::{RunOptions, TrialExecutor, TrialSpec};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum OutageStep {
    Admit,
    Wait,
    Stop,
}

pub(crate) fn outage_step(provider_answers: bool, waited_secs: u64, limit_secs: u64) -> OutageStep {
    if provider_answers {
        OutageStep::Admit
    } else if waited_secs < limit_secs {
        OutageStep::Wait
    } else {
        OutageStep::Stop
    }
}

/// Lean `Eval.BreakerDelta`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum BreakerDelta {
    Reset,
    Hold,
    Increment,
}

/// Lean `Eval.breakerDelta`.
pub(crate) fn breaker_delta(
    retryable: bool,
    provider_answers: bool,
    trial_timed_out: bool,
) -> BreakerDelta {
    if trial_timed_out {
        BreakerDelta::Hold
    } else if !retryable {
        BreakerDelta::Reset
    } else if provider_answers {
        BreakerDelta::Increment
    } else {
        BreakerDelta::Hold
    }
}

/// Lean `Eval.breakerStep`.
pub(crate) fn breaker_step(
    consecutive: u32,
    retryable: bool,
    provider_answers: bool,
    trial_timed_out: bool,
) -> u32 {
    match breaker_delta(retryable, provider_answers, trial_timed_out) {
        BreakerDelta::Reset => 0,
        BreakerDelta::Hold => consecutive,
        BreakerDelta::Increment => consecutive.saturating_add(1),
    }
}

pub(super) enum Admission {
    Admitted,
    Stopped,
    ProviderDown,
}

pub(super) struct ProviderGate {
    suspect: AtomicBool,
    down: AtomicBool,
    turn: nuclei::sync::Mutex<()>,
    limit: Duration,
    gap: Duration,
}

impl ProviderGate {
    pub(super) fn new(options: &RunOptions) -> Self {
        Self {
            suspect: AtomicBool::new(false),
            down: AtomicBool::new(false),
            turn: nuclei::sync::Mutex::new(()),
            limit: options.provider_wait_limit,
            gap: options.provider_probe_gap,
        }
    }

    pub(super) fn suspect(&self) {
        self.suspect.store(true, Ordering::Release);
    }

    pub(super) fn is_suspected(&self) -> bool {
        self.suspect.load(Ordering::Acquire)
    }

    pub(super) async fn admit(
        &self,
        run_id: &str,
        executor: &dyn TrialExecutor,
        spec: &TrialSpec,
        stopped: &CancellationToken,
    ) -> Admission {
        if !self.suspect.load(Ordering::Acquire) {
            return Admission::Admitted;
        }
        let _turn = nuclei::select! {
            biased;
            () = stopped.cancelled() => return Admission::Stopped,
            turn = self.turn.lock() => turn,
        };
        if self.down.load(Ordering::Acquire) {
            return Admission::ProviderDown;
        }
        if !self.suspect.load(Ordering::Acquire) {
            return Admission::Admitted;
        }
        let started = Instant::now();
        loop {
            let answers = nuclei::select! {
                biased;
                () = stopped.cancelled() => return Admission::Stopped,
                answers = executor.provider_answers(spec) => answers,
            };
            let waited_secs = started.elapsed().as_secs();
            let limit_secs = self.limit.as_secs();
            match outage_step(answers, waited_secs, limit_secs) {
                OutageStep::Admit => {
                    self.suspect.store(false, Ordering::Release);
                    tracing::info!(
                        run_id,
                        waited_secs,
                        "the provider answers again; the eval run continues"
                    );
                    return Admission::Admitted;
                }
                OutageStep::Wait => {
                    tracing::warn!(
                        run_id,
                        waited_secs,
                        limit_secs,
                        "the provider does not answer; the eval run starts no trial until it does"
                    );
                    nuclei::select! {
                        biased;
                        () = stopped.cancelled() => return Admission::Stopped,
                        () = nuclei::time::sleep(self.gap) => {}
                    }
                }
                OutageStep::Stop => {
                    self.down.store(true, Ordering::Release);
                    return Admission::ProviderDown;
                }
            }
        }
    }
}

#[cfg(test)]
mod conformance {
    use super::{breaker_delta, BreakerDelta};

    #[test]
    fn breaker_delta_matches_lean() {
        gents_lean_vocab::families::eval_breaker_delta::replay::<BreakerDelta>(|input| {
            breaker_delta(
                input.retryable,
                input.provider_answers,
                input.trial_timed_out,
            )
        });
    }
}
