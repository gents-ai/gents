//! Broadcast topic policy, dropped-broadcast catch-up, and rate-limited failure
//! summaries (`Proofs/P2P/BroadcastTopics.lean`, `tla/BroadcastTopicsCatchUp.tla`).

use std::sync::Arc;
use std::time::{Duration, Instant};

use defra_node::Node as EmbeddedNode;
use defra_p2p_adapter::P2pDocumentRequest;
use nuclei::sync::CancellationToken;

/// Production broadcast topic policy for Gents runtimes.
///
/// Gents replicates exclusively at collection granularity (replicators and
/// collection subscriptions) and never subscribes to per-document topics.
/// Publishing only collection topics keeps `pinc`'s topic table strictly
/// bounded by collection count regardless of document volume.
pub const GENTS_BROADCAST_TOPIC_POLICY: TopicPolicy = TopicPolicy::CollectionOnly;

/// Summary window for dropped-broadcast failure logs.
pub const BROADCAST_FAILURE_SUMMARY_WINDOW: Duration = Duration::from_secs(60);

/// Maximum dropped documents batched per catch-up drain pass.
const MAX_CATCH_UP_BATCH: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TopicPolicy {
    CollectionOnly,
    CollectionAndDocument,
}

impl TopicPolicy {
    pub const fn publishes_document_topics(self) -> bool {
        matches!(self, Self::CollectionAndDocument)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BroadcastTarget {
    Skip,
    CollectionOnly,
    CollectionAndDocument,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BroadcastOutcome {
    Announced,
    NoSubscribers,
    TopicsFull,
    DroppedBackpressure,
    TransportFailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CatchUpDecision {
    None,
    ScheduleCatchUp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SummaryLogAction {
    Silent,
    EmitSummary,
    Suppress,
}

/// Owner decision matching Lean `BroadcastTopics.decideBroadcastTarget`.
pub const fn decide_broadcast_target(
    policy: TopicPolicy,
    has_connected_peer: bool,
    has_doc_id: bool,
) -> BroadcastTarget {
    if !has_connected_peer {
        return BroadcastTarget::Skip;
    }
    match policy {
        TopicPolicy::CollectionOnly => BroadcastTarget::CollectionOnly,
        TopicPolicy::CollectionAndDocument => {
            if has_doc_id {
                BroadcastTarget::CollectionAndDocument
            } else {
                BroadcastTarget::CollectionOnly
            }
        }
    }
}

/// Owner decision matching Lean `BroadcastTopics.decideCatchUp`.
pub const fn decide_catch_up(
    outcome: BroadcastOutcome,
    has_replication_target: bool,
) -> CatchUpDecision {
    match outcome {
        BroadcastOutcome::Announced | BroadcastOutcome::NoSubscribers => CatchUpDecision::None,
        BroadcastOutcome::TopicsFull
        | BroadcastOutcome::DroppedBackpressure
        | BroadcastOutcome::TransportFailed => {
            if has_replication_target {
                CatchUpDecision::ScheduleCatchUp
            } else {
                CatchUpDecision::None
            }
        }
    }
}

/// Owner decision matching Lean `BroadcastTopics.decideFailureLog`.
pub const fn decide_failure_log(is_failure: bool, window_elapsed: bool) -> SummaryLogAction {
    if !is_failure {
        SummaryLogAction::Silent
    } else if window_elapsed {
        SummaryLogAction::EmitSummary
    } else {
        SummaryLogAction::Suppress
    }
}

/// Rate-limited summary gate for repeated broadcast failure notifications.
#[derive(Debug)]
pub struct BroadcastFailureSummaryGate {
    window: Duration,
    last_emitted: Option<Instant>,
    suppressed: u64,
}

impl BroadcastFailureSummaryGate {
    pub fn new(window: Duration) -> Self {
        Self {
            window,
            last_emitted: None,
            suppressed: 0,
        }
    }

    /// Record one failure at `now`. Returns `Some(suppressed_since_last)` when
    /// a summary log should be emitted, or `None` when suppressed into the
    /// active window.
    pub fn record_failure(&mut self, now: Instant) -> Option<u64> {
        let window_elapsed = self
            .last_emitted
            .is_none_or(|last| now.saturating_duration_since(last) >= self.window);
        match decide_failure_log(true, window_elapsed) {
            SummaryLogAction::EmitSummary => {
                self.last_emitted = Some(now);
                Some(std::mem::take(&mut self.suppressed))
            }
            SummaryLogAction::Suppress => {
                self.suppressed = self.suppressed.saturating_add(1);
                None
            }
            SummaryLogAction::Silent => None,
        }
    }
}

/// Subscribes to `P2PBroadcastDropped` events on `node` and drives catch-up
/// replication for every unannounced document while emitting at most one
/// rate-limited summary log per window.
pub async fn run_broadcast_catch_up(node: Arc<EmbeddedNode>, cancel: CancellationToken) {
    let mut dropped = node.subscribe(&[events::EventName::P2PBroadcastDropped]);
    let mut summary_gate = BroadcastFailureSummaryGate::new(BROADCAST_FAILURE_SUMMARY_WINDOW);
    loop {
        let first = nuclei::select! {
            biased;
            _ = cancel.cancelled() => return,
            message = dropped.recv() => match message {
                Some(message) => message,
                None => return,
            },
        };
        let mut batch = Vec::new();
        collect_dropped_document(&first, &mut batch);
        while batch.len() < MAX_CATCH_UP_BATCH {
            match dropped.try_recv() {
                Ok(more) => collect_dropped_document(&more, &mut batch),
                Err(_) => break,
            }
        }
        let overflowed = dropped.check_and_reset_dropped();
        if batch.is_empty() && overflowed == 0 {
            continue;
        }
        let Some(p2p) = gents_store::node_access::operations(&node) else {
            continue;
        };
        let replicators = match p2p.get_replicators().await {
            Ok(replicators) => replicators,
            Err(_) => continue,
        };
        let has_replication_target = !replicators.is_empty();
        if decide_catch_up(
            BroadcastOutcome::DroppedBackpressure,
            has_replication_target,
        ) != CatchUpDecision::ScheduleCatchUp
        {
            continue;
        }
        if let Some(suppressed) = summary_gate.record_failure(Instant::now()) {
            tracing::warn!(
                target: "gents::p2p::broadcast_catch_up",
                batch_docs = batch.len(),
                overflowed_events = overflowed,
                suppressed,
                window_secs = BROADCAST_FAILURE_SUMMARY_WINDOW.as_secs(),
                "P2P broadcast dropped committed document(s); triggering catch-up replication"
            );
        }
        for replicator in &replicators {
            let Some(peer_id) = replicator.id.as_deref().filter(|id| !id.is_empty()) else {
                continue;
            };
            let docs: Vec<P2pDocumentRequest> = batch
                .iter()
                .filter(|doc| {
                    !doc.doc_id.is_empty()
                        && replicator
                            .collections
                            .iter()
                            .any(|col| col == &doc.collection)
                })
                .cloned()
                .collect();
            if docs.is_empty() {
                continue;
            }
            if let Err(error) = p2p.push_documents_to_peer(peer_id, docs).await {
                tracing::debug!(
                    target: "gents::p2p::broadcast_catch_up",
                    peer_id,
                    %error,
                    "direct dropped-broadcast catch-up push deferred to replicator retry pass"
                );
            }
        }
        if let Some(system) = node.p2p_system() {
            let _ = system.retry_replicators().await;
        }
    }
}

fn collect_dropped_document(message: &events::Message, out: &mut Vec<P2pDocumentRequest>) {
    if let events::MessageData::P2PBroadcastDropped(data) = &message.data {
        out.push(P2pDocumentRequest {
            collection: data.collection_id.clone(),
            doc_id: data.doc_id.clone(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_lean_vocab::families::{
        broadcast_topics_decide_broadcast_target as target_family,
        broadcast_topics_decide_catch_up as catch_up_family,
        broadcast_topics_decide_failure_log as failure_log_family,
    };

    #[test]
    fn broadcast_target_conforms_to_lean_owner() {
        target_family::replay::<BroadcastTarget, TopicPolicy>(|input| {
            decide_broadcast_target(input.policy, input.has_connected_peer, input.has_doc_id)
        });
    }

    #[test]
    fn catch_up_decision_conforms_to_lean_owner() {
        catch_up_family::replay::<BroadcastOutcome, CatchUpDecision>(|input| {
            decide_catch_up(input.outcome, input.has_replication_target)
        });
    }

    #[test]
    fn failure_log_decision_conforms_to_lean_owner() {
        failure_log_family::replay::<SummaryLogAction>(|input| {
            decide_failure_log(input.is_failure, input.window_elapsed)
        });
    }

    #[test]
    fn summary_gate_emits_once_per_window_and_conserves_suppressed_count() {
        let mut gate = BroadcastFailureSummaryGate::new(Duration::from_secs(60));
        let start = Instant::now();
        assert_eq!(gate.record_failure(start), Some(0));
        for offset_secs in 1..60 {
            assert_eq!(
                gate.record_failure(start + Duration::from_secs(offset_secs)),
                None
            );
        }
        assert_eq!(
            gate.record_failure(start + Duration::from_secs(60)),
            Some(59)
        );
    }

    #[test]
    fn gents_default_policy_is_collection_only() {
        assert!(!GENTS_BROADCAST_TOPIC_POLICY.publishes_document_topics());
    }
}
