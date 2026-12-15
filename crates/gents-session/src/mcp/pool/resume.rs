//! The Streamable HTTP client retries graceful SSE closes with
//! `current_times == 0`; this policy poisons sessions after rapid stream death
//! and caps consecutive resume errors. Server-supplied SSE `retry:` intervals
//! bypass this policy.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nuclei::time::Instant;

use crate::mcp::client::SseRetryPolicy;

pub(crate) const RESUME_RECONNECT_DELAY: Duration = Duration::from_secs(1);

pub(crate) const RAPID_STREAM_DEATH_THRESHOLD: Duration = Duration::from_secs(10);

pub(crate) const MAX_CONSECUTIVE_RESUME_FAILURES: usize = 3;

#[derive(Debug, Default)]
pub struct McpResumeStats {
    pub resume_attempts: AtomicU64,
    pub resume_failures: AtomicU64,
    pub sessions_poisoned: AtomicU64,
    pub session_reinits: AtomicU64,
    pub connect_failures: AtomicU64,
    #[cfg(test)]
    poisoned_notify: nuclei::sync::Notify,
}

#[cfg(test)]
impl McpResumeStats {
    pub(crate) async fn wait_poisoned(&self) {
        loop {
            let mut notified = std::pin::pin!(self.poisoned_notify.notified());
            notified.as_mut().enable();
            if self.sessions_poisoned.load(Ordering::SeqCst) > 0 {
                return;
            }
            notified.await;
        }
    }
}

#[derive(Debug)]
pub(crate) struct SessionResumePolicy {
    service_id: String,
    stats: Arc<McpResumeStats>,
    poisoned: AtomicBool,
    last_grant: Mutex<Option<Grant>>,
}

#[derive(Debug, Clone, Copy)]
struct Grant {
    at: Instant,
    delay: Duration,
}

impl SessionResumePolicy {
    pub(crate) fn new(service_id: impl Into<String>, stats: Arc<McpResumeStats>) -> Self {
        Self {
            service_id: service_id.into(),
            stats,
            poisoned: AtomicBool::new(false),
            last_grant: Mutex::new(None),
        }
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    pub(crate) fn detached(service_id: &str) -> Arc<Self> {
        Arc::new(Self::new(service_id, Arc::new(McpResumeStats::default())))
    }

    pub(crate) fn is_poisoned(&self) -> bool {
        self.poisoned.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(crate) fn poison_for_test(&self) {
        self.poison("test");
    }

    #[cfg(test)]
    pub(crate) fn stats(&self) -> &McpResumeStats {
        &self.stats
    }

    fn poison(&self, reason: &str) {
        if !self.poisoned.swap(true, Ordering::AcqRel) {
            self.stats.sessions_poisoned.fetch_add(1, Ordering::Relaxed);
            #[cfg(test)]
            self.stats.poisoned_notify.notify_waiters();
            tracing::warn!(
                service_id = %self.service_id,
                reason,
                resume_attempts = self.stats.resume_attempts.load(Ordering::Relaxed),
                resume_failures = self.stats.resume_failures.load(Ordering::Relaxed),
                "MCP SSE resume is terminal for this session; the pool will \
                 re-initialize a fresh session on next use"
            );
        }
    }

    fn grant(&self, delay: Duration) -> Duration {
        self.stats.resume_attempts.fetch_add(1, Ordering::Relaxed);
        *self.last_grant.lock().expect("last_grant lock") = Some(Grant {
            at: Instant::now(),
            delay,
        });
        delay
    }
}

impl SseRetryPolicy for SessionResumePolicy {
    fn retry(&self, current_times: usize) -> Option<Duration> {
        if self.is_poisoned() {
            return None;
        }

        if current_times >= 1 {
            self.stats.resume_failures.fetch_add(1, Ordering::Relaxed);
            if current_times >= MAX_CONSECUTIVE_RESUME_FAILURES {
                self.poison("resume attempts kept erroring");
                return None;
            }
            return Some(self.grant(RESUME_RECONNECT_DELAY));
        }

        let previous_grant = *self.last_grant.lock().expect("last_grant lock");
        if let Some(grant) = previous_grant {
            let stream_lifetime = Instant::now()
                .saturating_duration_since(grant.at)
                .saturating_sub(grant.delay);
            if stream_lifetime < RAPID_STREAM_DEATH_THRESHOLD {
                self.poison("resume returned an immediately-dead (empty) stream");
                return None;
            }
        }
        Some(self.grant(RESUME_RECONNECT_DELAY))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering::SeqCst;

    #[nuclei::test(start_paused = true)]
    async fn resume_after_long_lived_stream_stays_granted() {
        let policy = SessionResumePolicy::detached("healthy-service");

        let delay = policy
            .retry(0)
            .expect("first resume after a stream close must be granted");
        nuclei::time::advance(delay + Duration::from_secs(300)).await;
        let delay = policy
            .retry(0)
            .expect("resume after a long-lived stream must stay granted");
        nuclei::time::advance(delay + Duration::from_secs(300)).await;
        assert!(
            policy.retry(0).is_some(),
            "healthy reconnect cadence must never poison the session"
        );
        assert!(!policy.is_poisoned());
    }

    #[nuclei::test(start_paused = true)]
    async fn empty_stream_resume_is_terminal_after_one_attempt() {
        let policy = SessionResumePolicy::detached("dead-session-service");

        let delay = policy
            .retry(0)
            .expect("first resume after a stream close must be granted");
        nuclei::time::advance(delay + Duration::from_millis(50)).await;
        assert_eq!(
            policy.retry(0),
            None,
            "a resume that yielded an immediately-dead stream must be terminal"
        );
        assert!(policy.is_poisoned());
        assert_eq!(policy.stats().resume_attempts.load(SeqCst), 1);
        assert_eq!(policy.stats().sessions_poisoned.load(SeqCst), 1);
    }

    #[nuclei::test(start_paused = true)]
    async fn consecutive_resume_errors_hit_cap_and_poison() {
        let policy = SessionResumePolicy::detached("erroring-service");

        assert!(policy.retry(1).is_some(), "first resume error retries");
        assert!(policy.retry(2).is_some(), "second resume error retries");
        assert_eq!(
            policy.retry(MAX_CONSECUTIVE_RESUME_FAILURES),
            None,
            "the failure cap must poison the session"
        );
        assert!(policy.is_poisoned());
        assert_eq!(policy.stats().resume_failures.load(SeqCst), 3);
        assert_eq!(policy.stats().sessions_poisoned.load(SeqCst), 1);
    }

    #[nuclei::test(start_paused = true)]
    async fn poisoned_policy_never_grants_again() {
        let policy = SessionResumePolicy::detached("poisoned-service");
        policy.poison_for_test();

        assert_eq!(policy.retry(0), None, "graceful-close path must stay shut");
        assert_eq!(policy.retry(1), None, "error path must stay shut");
        nuclei::time::advance(Duration::from_secs(3600)).await;
        assert_eq!(
            policy.retry(0),
            None,
            "poisoning is permanent for the session"
        );
        assert_eq!(
            policy.stats().sessions_poisoned.load(SeqCst),
            1,
            "poisoning must be counted once"
        );
    }

    #[nuclei::test(start_paused = true)]
    async fn error_path_success_followed_by_immediate_death_is_terminal() {
        let policy = SessionResumePolicy::detached("flapping-service");

        let delay = policy.retry(1).expect("first resume error retries");
        nuclei::time::advance(delay + Duration::from_millis(50)).await;
        assert_eq!(
            policy.retry(0),
            None,
            "an error-path resume that produced a dead stream must be terminal"
        );
        assert!(policy.is_poisoned());
    }
}
