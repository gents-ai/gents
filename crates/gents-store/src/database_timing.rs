use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use defra_node::Node;

static ENABLED: AtomicBool = AtomicBool::new(false);

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum DatabaseTimingReport {
    DatabaseTiming { database_ms: u64 },
}

#[derive(Default)]
pub struct DatabaseTiming(AtomicU64);

impl DatabaseTiming {
    pub fn for_node(node: &Arc<Node>) -> Arc<Self> {
        let timing = crate::node_extension::attached_or_default(node);
        ENABLED.store(true, Ordering::Release);
        timing
    }

    pub fn elapsed(&self) -> Duration {
        Duration::from_nanos(self.0.load(Ordering::Relaxed))
    }

    pub(crate) fn record(&self, elapsed: Duration) {
        self.0
            .fetch_add(elapsed.as_nanos() as u64, Ordering::Relaxed);
    }

    pub(crate) fn attached(node: &Node) -> Option<Arc<Self>> {
        if !ENABLED.load(Ordering::Acquire) {
            return None;
        }
        crate::node_extension::attached(node)
    }

    pub(crate) fn record_for_node(node: &Node, elapsed: Duration) {
        if let Some(timing) = Self::attached(node) {
            timing.record(elapsed);
        }
    }
}
