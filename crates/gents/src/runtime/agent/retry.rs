use std::time::Duration;

use rand::RngExt;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct RetryPolicy {
    pub max_retries: u32,
    pub base_delay_ms: u64,
    pub max_delay_ms: u64,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_retries: 3,
            base_delay_ms: 1000,
            max_delay_ms: 30_000,
        }
    }
}

impl RetryPolicy {
    pub fn delay_for_attempt(&self, attempt: u32) -> Duration {
        let base = self.base_delay_ms;
        let exponential = base.saturating_mul(1u64 << attempt.min(10));
        let capped = exponential.min(self.max_delay_ms);

        let jitter_range = capped / 4;
        let jitter = if jitter_range > 0 {
            let mut rng = rand::rng();
            rng.random_range(0..=jitter_range * 2) as i64 - jitter_range as i64
        } else {
            0
        };

        let final_ms = (capped as i64 + jitter).max(100) as u64;
        Duration::from_millis(final_ms)
    }
}
