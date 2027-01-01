pub use gents_protocol::database_error::AccessCheck;

use super::ConfigClientError;

/// `DecisionRead.Outcome`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Complete,
    Unavailable,
    Failed,
}

impl From<AccessCheck> for Outcome {
    /// `DecisionRead.Outcome.ofCheck`.
    fn from(check: AccessCheck) -> Self {
        match check {
            AccessCheck::Unavailable => Self::Unavailable,
            AccessCheck::Failed => Self::Failed,
        }
    }
}

/// `DecisionRead.Step`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionStep {
    Decide,
    Wait,
    Fail,
}

/// `DecisionRead.step`.
pub fn step(outcome: Outcome) -> DecisionStep {
    match outcome {
        Outcome::Complete => DecisionStep::Decide,
        Outcome::Unavailable => DecisionStep::Wait,
        Outcome::Failed => DecisionStep::Fail,
    }
}

/// `DecisionRead.shouldRetryWait`.
pub fn should_retry_wait(outcome: Outcome, attempt: usize, max_retries: usize) -> bool {
    step(outcome) == DecisionStep::Wait && attempt < max_retries
}

/// Bounded wait schedule when a strict read hits `ACCESS_CHECK_UNAVAILABLE`
/// (`DecisionRead.shouldRetryWait`).
const UNAVAILABLE_BACKOFF_MS: [u64; 5] = [50, 100, 200, 400, 800];

/// What a strict read a decision is taken on returned, decided
/// (`DecisionRead.decides_only_on_a_complete_read`): an access check without
/// an answer becomes a typed error, so no caller acts on a partial read.
pub(crate) fn decided<T>(read: Result<T, ConfigClientError>) -> Result<T, ConfigClientError> {
    let error = match read {
        Ok(rows) => return Ok(rows),
        Err(error) => error,
    };
    match error.access_check().map(|check| step(check.into())) {
        Some(DecisionStep::Wait) => Err(ConfigClientError::DecisionReadUnanswered),
        Some(DecisionStep::Fail) => Err(ConfigClientError::DecisionReadFailed),
        Some(DecisionStep::Decide) | None => Err(error),
    }
}

/// Run a strict read a decision is taken on, waiting boundedly as
/// `DecisionRead.shouldRetryWait` decides when the access-control provider
/// reports `ACCESS_CHECK_UNAVAILABLE`. `ACCESS_CHECK_FAILED` and any other
/// error return immediately; an unanswered provider still returns
/// [`ConfigClientError::DecisionReadUnanswered`] once the schedule is exhausted
/// so callers fail closed.
pub(crate) async fn run_decided<T, F, Fut>(mut read: F) -> Result<T, ConfigClientError>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, ConfigClientError>>,
{
    let mut attempt = 0usize;
    loop {
        match decided(read().await) {
            Err(ConfigClientError::DecisionReadUnanswered)
                if should_retry_wait(
                    Outcome::Unavailable,
                    attempt,
                    UNAVAILABLE_BACKOFF_MS.len(),
                ) =>
            {
                let delay_ms = UNAVAILABLE_BACKOFF_MS[attempt];
                attempt += 1;
                nuclei::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
            }
            other => return other,
        }
    }
}

#[cfg(test)]
mod conformance {
    use super::{should_retry_wait, step, AccessCheck, DecisionStep, Outcome};

    #[test]
    fn decision_reads_match_the_lean_model() {
        gents_lean_vocab::families::decision_read_step::replay::<Outcome, DecisionStep>(|input| {
            step(input.outcome)
        });
        gents_lean_vocab::families::decision_read_access_check::replay(|input| {
            AccessCheck::from_code(&input.code)
        });
        gents_lean_vocab::families::decision_read_should_retry_wait::replay::<Outcome>(|input| {
            should_retry_wait(
                input.outcome,
                usize::try_from(input.attempt).expect("attempt fits usize"),
                usize::try_from(input.max_retries).expect("max_retries fits usize"),
            )
        });
    }
}
