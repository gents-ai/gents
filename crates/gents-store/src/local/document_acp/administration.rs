use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use vera_embedded::{HostError, SignedAdministrativeRequest};

/// `DeviceList.AdministerOutcome`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdministerOutcome {
    Applied,
    Unanswered,
    Refused,
    Stopped,
}

/// `DeviceList.AdministerNext`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdministerNext {
    Settled,
    Resend,
    Withdraw,
    Leave,
}

/// `DeviceList.afterAdminister`.
pub fn after_administer(outcome: AdministerOutcome, expired: bool) -> AdministerNext {
    match (outcome, expired) {
        (AdministerOutcome::Applied, _) => AdministerNext::Settled,
        (AdministerOutcome::Unanswered, false) => AdministerNext::Resend,
        (AdministerOutcome::Unanswered, true) | (AdministerOutcome::Stopped, _) => {
            AdministerNext::Leave
        }
        (AdministerOutcome::Refused, _) => AdministerNext::Withdraw,
    }
}

/// How the home's node answered a send of an administrative request.
///
/// External premise: `HostedNode::administer` returns success for a resend
/// of a device change that applied, fails with
/// `HostError::AdministrationRefused` for a request the deployment refused
/// whose change its state does not show, and with
/// `HostError::Administration` when no verified receipt came within its
/// deadline, after which the request may still apply; every other error is
/// of a node that no longer runs.
pub fn administer_outcome(
    answer: &std::result::Result<(), vera_embedded::Error>,
) -> AdministerOutcome {
    match answer {
        Ok(()) => AdministerOutcome::Applied,
        Err(vera_embedded::Error::Host(HostError::AdministrationRefused(_))) => {
            AdministerOutcome::Refused
        }
        Err(vera_embedded::Error::Host(HostError::Administration(_))) => {
            AdministerOutcome::Unanswered
        }
        Err(_) => AdministerOutcome::Stopped,
    }
}

const RETRY_BASE: Duration = Duration::from_millis(250);
const RETRY_CEILING: Duration = Duration::from_secs(30);

/// `DeviceList.retryDelayMs`.
pub fn retry_delay(attempt: u32) -> Duration {
    RETRY_BASE
        .checked_mul(2_u32.saturating_pow(attempt))
        .map_or(RETRY_CEILING, |delay| delay.min(RETRY_CEILING))
}

#[derive(Debug, thiserror::Error)]
pub enum AdministerError {
    #[error("the deployment refused the administrative request: {0}")]
    Refused(#[source] vera_embedded::Error),
    #[error("the administrative request expired without confirmation: {0}")]
    Unconfirmed(#[source] vera_embedded::Error),
    #[error("the home stopped administering the request: {0}")]
    Stopped(#[source] vera_embedded::Error),
}

/// Resend the same signed request while its receipt is unknown, until its
/// expiry. A certified refusal or a stopped node ends the attempt.
pub async fn administer(
    hosted: &defra_node::EmbeddedVeraNode,
    signed: &SignedAdministrativeRequest,
) -> Result<(), AdministerError> {
    let mut attempt = 0;
    loop {
        let answer = hosted.administer(signed).await;
        let outcome = administer_outcome(&answer);
        let Err(error) = answer else {
            return Ok(());
        };
        let expired = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs())
            >= signed.request.expires_at;
        match after_administer(outcome, expired) {
            AdministerNext::Settled => return Ok(()),
            AdministerNext::Resend => {
                tracing::warn!(%error, attempt, "administrative request not confirmed; sending it again");
                nuclei::time::sleep(retry_delay(attempt)).await;
                attempt = attempt.saturating_add(1);
            }
            AdministerNext::Withdraw => return Err(AdministerError::Refused(error)),
            AdministerNext::Leave => {
                return Err(match outcome {
                    AdministerOutcome::Stopped => AdministerError::Stopped(error),
                    _ => AdministerError::Unconfirmed(error),
                });
            }
        }
    }
}
