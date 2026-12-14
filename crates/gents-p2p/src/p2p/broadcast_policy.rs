//! Broadcast topic policy, dropped-broadcast catch-up, and rate-limited failure
//! summaries (`Proofs/P2P/BroadcastTopics.lean`, `tla/BroadcastTopicsCatchUp.tla`).

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use defra_node::Node as EmbeddedNode;
use defra_p2p_adapter::{P2pDocumentRequest, ReplicationFilter, ReplicatorInfo};
use futures::channel::oneshot;
use nuclei::sync::CancellationToken;
use rapidhash::RapidHashSet;

use crate::p2p_reconcile::CollectionNameCache;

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
        self.record_failures(1, now)
    }

    /// Record `count` failures arriving together at `now` while conserving the
    /// exact failure count (`emitted + reported_suppressed + pending_suppressed == total`).
    pub fn record_failures(&mut self, count: u64, now: Instant) -> Option<u64> {
        if count == 0 {
            return None;
        }
        let window_elapsed = self
            .last_emitted
            .is_none_or(|last| now.saturating_duration_since(last) >= self.window);
        match decide_failure_log(true, window_elapsed) {
            SummaryLogAction::EmitSummary => {
                self.last_emitted = Some(now);
                let reported = std::mem::take(&mut self.suppressed);
                // Any additional failures in this same burst fall inside the
                // newly opened window and are folded into `suppressed`.
                self.suppressed = count.saturating_sub(1);
                Some(reported)
            }
            SummaryLogAction::Suppress => {
                self.suppressed = self.suppressed.saturating_add(count);
                None
            }
            SummaryLogAction::Silent => None,
        }
    }
}

#[derive(Debug, Clone)]
struct DroppedDocument {
    collection_id: String,
    doc_id: String,
}

async fn run_cancellable<T, F>(cancel: &CancellationToken, future: F) -> Option<T>
where
    F: Future<Output = T>,
{
    if cancel.is_cancelled() {
        return None;
    }
    nuclei::select! {
        biased;
        _ = cancel.cancelled() => None,
        output = future => Some(output),
    }
}

/// Subscribes to `P2PBroadcastDropped` events on `node` and drives catch-up
/// replication for every unannounced document while emitting at most one
/// rate-limited summary log per window.
pub async fn run_broadcast_catch_up(node: Arc<EmbeddedNode>, cancel: CancellationToken) {
    run_broadcast_catch_up_with_ready(node, cancel, None).await;
}

/// Like [`run_broadcast_catch_up`], signaling `ready` immediately after the
/// `P2PBroadcastDropped` subscription is armed.
pub async fn run_broadcast_catch_up_with_ready(
    node: Arc<EmbeddedNode>,
    cancel: CancellationToken,
    ready: Option<oneshot::Sender<()>>,
) {
    let mut dropped = node.subscribe(&[events::EventName::P2PBroadcastDropped]);
    if let Some(ready) = ready {
        let _ = ready.send(());
    }
    let mut summary_gate = BroadcastFailureSummaryGate::new(BROADCAST_FAILURE_SUMMARY_WINDOW);
    let collection_names = CollectionNameCache::default();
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
        let total_failures = (batch.len() as u64).saturating_add(overflowed);
        if total_failures == 0 {
            continue;
        }
        let Some(p2p) = gents_store::node_access::operations(&node) else {
            continue;
        };
        let Some(replicators_result) = run_cancellable(&cancel, p2p.get_replicators()).await else {
            return;
        };
        let Ok(replicators) = replicators_result else {
            continue;
        };
        let resolved_batch = resolve_dropped_collections(&node, &collection_names, batch);
        let matching_replicators: Vec<&ReplicatorInfo> = replicators
            .iter()
            .filter(|replicator| {
                overflowed > 0
                    || resolved_batch.iter().any(|(col_id, col_name, _)| {
                        replicator_covers_collection(replicator, col_id, col_name)
                    })
            })
            .collect();
        let has_replication_target = !matching_replicators.is_empty();
        if decide_catch_up(
            BroadcastOutcome::DroppedBackpressure,
            has_replication_target,
        ) != CatchUpDecision::ScheduleCatchUp
        {
            continue;
        }
        if let Some(suppressed) = summary_gate.record_failures(total_failures, Instant::now()) {
            tracing::warn!(
                target: "gents::p2p::broadcast_catch_up",
                batch_docs = resolved_batch.len(),
                overflowed_events = overflowed,
                suppressed,
                window_secs = BROADCAST_FAILURE_SUMMARY_WINDOW.as_secs(),
                "P2P broadcast dropped committed document(s); triggering catch-up replication"
            );
        }
        let Some(connected_result) = run_cancellable(&cancel, p2p.connected_peers()).await else {
            return;
        };
        let connected_peer_ids: RapidHashSet<String> = connected_result
            .unwrap_or_default()
            .into_iter()
            .map(|entry| {
                defra_node::defra_pinc::parse_public_peer_addr(&entry)
                    .map(|(peer_id, _)| peer_id.to_string())
                    .unwrap_or(entry)
            })
            .collect();

        let mut needs_retry_fallback = overflowed > 0;
        for replicator in matching_replicators {
            if cancel.is_cancelled() {
                return;
            }
            let Some(peer_id) = replicator.id.as_deref().filter(|id| !id.is_empty()) else {
                continue;
            };
            if !connected_peer_ids.contains(peer_id) {
                continue;
            }
            let Some((docs, filter_unresolved)) =
                select_replicator_catch_up_docs(&node, replicator, &resolved_batch, &cancel).await
            else {
                return;
            };
            if filter_unresolved {
                needs_retry_fallback = true;
            }
            if docs.is_empty() {
                continue;
            }
            let Some(push_result) =
                run_cancellable(&cancel, p2p.push_documents_to_peer(peer_id, docs)).await
            else {
                return;
            };
            if let Err(error) = push_result {
                needs_retry_fallback = true;
                tracing::debug!(
                    target: "gents::p2p::broadcast_catch_up",
                    peer_id,
                    %error,
                    "direct dropped-broadcast catch-up push failed; falling back to replicator retry pass"
                );
            }
        }
        if needs_retry_fallback {
            if let Some(system) = node.p2p_system() {
                if run_cancellable(&cancel, system.retry_replicators())
                    .await
                    .is_none()
                {
                    return;
                }
            }
        }
    }
}

fn collect_dropped_document(message: &events::Message, out: &mut Vec<DroppedDocument>) {
    if let events::MessageData::P2PBroadcastDropped(data) = &message.data {
        out.push(DroppedDocument {
            collection_id: data.collection_id.clone(),
            doc_id: data.doc_id.clone(),
        });
    }
}

fn resolve_dropped_collections(
    node: &EmbeddedNode,
    cache: &CollectionNameCache,
    batch: Vec<DroppedDocument>,
) -> Vec<(String, String, String)> {
    let mut resolved = Vec::with_capacity(batch.len());
    for dropped in batch {
        if dropped.doc_id.is_empty() || dropped.collection_id.is_empty() {
            continue;
        }
        match cache.resolve_name(node, &dropped.collection_id) {
            Ok(Some(name)) => resolved.push((dropped.collection_id, name, dropped.doc_id)),
            Ok(None) => {
                tracing::debug!(
                    target: "gents::p2p::broadcast_catch_up",
                    collection_id = %dropped.collection_id,
                    doc_id = %dropped.doc_id,
                    "skipping dropped-broadcast catch-up for unknown collection id"
                );
            }
            Err(error) => {
                tracing::debug!(
                    target: "gents::p2p::broadcast_catch_up",
                    collection_id = %dropped.collection_id,
                    %error,
                    "failed to resolve collection name for dropped-broadcast catch-up"
                );
            }
        }
    }
    resolved
}

fn replicator_covers_collection(
    replicator: &ReplicatorInfo,
    collection_id: &str,
    collection_name: &str,
) -> bool {
    replicator
        .collections
        .iter()
        .any(|entry| entry == collection_id || entry == collection_name)
}

fn filters_for_collection<'a>(
    replicator: &'a ReplicatorInfo,
    collection_id: &str,
    collection_name: &str,
) -> Vec<&'a ReplicationFilter> {
    let mut filters = Vec::new();
    if let Some(by_id) = replicator.filters.get(collection_id) {
        filters.push(by_id);
    }
    if collection_name != collection_id {
        if let Some(by_name) = replicator.filters.get(collection_name) {
            filters.push(by_name);
        }
    }
    filters
}

/// Select only the dropped documents in `resolved_batch` that are covered by
/// `replicator` and satisfy any replication filters installed for that
/// collection. Returns `None` if cancelled; otherwise `(docs, filter_unresolved)`
/// where `filter_unresolved` is `true` if any filter could not be evaluated
/// locally (fail-closed: never pushes unverified docs to a filtered peer).
async fn select_replicator_catch_up_docs(
    node: &EmbeddedNode,
    replicator: &ReplicatorInfo,
    resolved_batch: &[(String, String, String)],
    cancel: &CancellationToken,
) -> Option<(Vec<P2pDocumentRequest>, bool)> {
    let mut by_collection: BTreeMap<(&str, &str), BTreeSet<&str>> = BTreeMap::new();
    for (col_id, col_name, doc_id) in resolved_batch {
        if replicator_covers_collection(replicator, col_id, col_name) {
            by_collection
                .entry((col_id.as_str(), col_name.as_str()))
                .or_default()
                .insert(doc_id.as_str());
        }
    }
    let mut selected = Vec::new();
    let mut filter_unresolved = false;
    for ((col_id, col_name), doc_ids) in by_collection {
        let filters = filters_for_collection(replicator, col_id, col_name);
        if filters.is_empty() {
            for doc_id in doc_ids {
                selected.push(P2pDocumentRequest {
                    collection: col_name.to_owned(),
                    doc_id: doc_id.to_owned(),
                });
            }
            continue;
        }
        let doc_id_list: Vec<&str> = doc_ids.into_iter().collect();
        match filter_matching_doc_ids(node, col_name, &doc_id_list, &filters, cancel).await {
            FilterEvalOutcome::Cancelled => return None,
            FilterEvalOutcome::Matched(matched_ids) => {
                for doc_id in matched_ids {
                    selected.push(P2pDocumentRequest {
                        collection: col_name.to_owned(),
                        doc_id,
                    });
                }
            }
            FilterEvalOutcome::Unresolved => {
                filter_unresolved = true;
            }
        }
    }
    Some((selected, filter_unresolved))
}

enum FilterEvalOutcome {
    Cancelled,
    Matched(Vec<String>),
    Unresolved,
}

async fn filter_matching_doc_ids(
    node: &EmbeddedNode,
    collection_name: &str,
    doc_ids: &[&str],
    filters: &[&ReplicationFilter],
    cancel: &CancellationToken,
) -> FilterEvalOutcome {
    let mut compiled = Vec::with_capacity(filters.len());
    let mut fields = BTreeSet::new();
    for filter in filters {
        let Some(conditions) = replication_filter_conditions(filter) else {
            return FilterEvalOutcome::Unresolved;
        };
        if !collect_filter_fields(&conditions, &mut fields) {
            return FilterEvalOutcome::Unresolved;
        }
        compiled.push(query::Filter::from_conditions(conditions));
    }
    if !is_safe_graphql_identifier(collection_name)
        || fields
            .iter()
            .any(|field| !is_safe_graphql_identifier(field))
    {
        return FilterEvalOutcome::Unresolved;
    }

    let escaped_ids = doc_ids
        .iter()
        .map(|id| format!("\"{}\"", gents_store::graphql::escape_graphql_string(id)))
        .collect::<Vec<_>>()
        .join(", ");
    let mut selection = String::from("_docID");
    for field in &fields {
        if field != "_docID" {
            selection.push(' ');
            selection.push_str(field);
        }
    }
    let query_str = format!(
        "{{ {collection_name}(filter: {{ _docID: {{ _in: [{escaped_ids}] }} }}) {{ {selection} }} }}"
    );
    let Some(response_result) = run_cancellable(
        cancel,
        gents_store::graphql::graphql_with_transaction_retry(
            node,
            &query_str,
            "p2p.broadcast_catch_up.filter_eval",
        ),
    )
    .await
    else {
        return FilterEvalOutcome::Cancelled;
    };
    let Ok(response) = response_result else {
        return FilterEvalOutcome::Unresolved;
    };
    if response.has_errors() {
        return FilterEvalOutcome::Unresolved;
    }
    let Some(rows) = response
        .data
        .as_ref()
        .and_then(|data| data.get(collection_name))
        .and_then(serde_json::Value::as_array)
    else {
        return FilterEvalOutcome::Unresolved;
    };

    let mut matched = Vec::new();
    for row in rows {
        let Some(doc_id) = row.get("_docID").and_then(serde_json::Value::as_str) else {
            continue;
        };
        let all_match = compiled
            .iter()
            .all(|filter| filter.matches_json_object(row).unwrap_or(false));
        if all_match {
            matched.push(doc_id.to_owned());
        }
    }
    FilterEvalOutcome::Matched(matched)
}

fn replication_filter_conditions(
    filter: &ReplicationFilter,
) -> Option<serde_json::Map<String, serde_json::Value>> {
    if let Some(conditions) = &filter.conditions {
        if conditions.is_empty() {
            return None;
        }
        return Some(conditions.clone());
    }
    if filter.field.is_empty() {
        return None;
    }
    let mut op = serde_json::Map::new();
    op.insert("_eq".to_owned(), filter.value.clone());
    let mut root = serde_json::Map::new();
    root.insert(filter.field.clone(), serde_json::Value::Object(op));
    Some(root)
}

/// Extracts top-level scalar field names referenced in a filter condition tree.
/// Returns `false` (fail-closed) for nested relation filters or unsupported
/// logical keys so catch-up never pushes unverified documents to filtered peers.
fn collect_filter_fields(
    conditions: &serde_json::Map<String, serde_json::Value>,
    out: &mut BTreeSet<String>,
) -> bool {
    for (key, value) in conditions {
        match key.as_str() {
            "_and" | "_or" => {
                let Some(items) = value.as_array() else {
                    return false;
                };
                for item in items {
                    let Some(obj) = item.as_object() else {
                        return false;
                    };
                    if !collect_filter_fields(obj, out) {
                        return false;
                    }
                }
            }
            "_not" => {
                let Some(obj) = value.as_object() else {
                    return false;
                };
                if !collect_filter_fields(obj, out) {
                    return false;
                }
            }
            other if other.starts_with('_') && other != "_docID" => return false,
            field => {
                let Some(ops) = value.as_object() else {
                    return false;
                };
                if ops.is_empty() || ops.keys().any(|op| !op.starts_with('_')) {
                    return false;
                }
                out.insert(field.to_owned());
            }
        }
    }
    true
}

fn is_safe_graphql_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphabetic() || first == '_' => {}
        _ => return false,
    }
    chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::broadcast_transport::RecordingBroadcastTransport;
    use gents_lean_vocab::families::{
        broadcast_topics_decide_broadcast_target as target_family,
        broadcast_topics_decide_catch_up as catch_up_family,
        broadcast_topics_decide_failure_log as failure_log_family,
    };

    /// Replays every Lean `BroadcastTopics.decideBroadcastTarget` case against
    /// DefraDB's real production `SyncCoordinator::broadcast_local_update` +
    /// `Broadcaster::broadcast_update_with_policy` over a recording `PincTransport`.
    #[nuclei::test]
    async fn broadcast_target_conforms_to_lean_owner() {
        let endpoint = gents_store::test_support::transport::LoopbackEndpoint::start().await;
        let block = defra_core::Block::new_with_options(
            defra_core::CrdtDelta::Composite(defra_core::CompositeDeltaPayload {
                collection_version_id: "schema-v1".to_owned(),
                priority: 1,
                status: 1,
            }),
            vec![],
            vec![],
            None,
            None,
        );
        let bytes = block.to_dag_cbor().expect("encode composite block");
        let cid = defra_core::block::generate_cid_from_bytes(&bytes).expect("cid");

        for case in target_family::cases::<BroadcastTarget, TopicPolicy>() {
            let transport = RecordingBroadcastTransport::new(
                endpoint.transport.clone(),
                case.input.has_connected_peer,
            );
            let store = Arc::new(storage::RegolithStore::in_memory().expect("in-memory store"));
            let blockstore = Arc::new(blockstore::DefraBlockstore::new(store, true));
            let (coordinator, _events) = p2p::sync::SyncCoordinator::new(
                transport.clone(),
                blockstore,
                endpoint.network.clone(),
                p2p::sync::SyncConfig {
                    publish_document_topics: case.input.policy.publishes_document_topics(),
                    ..Default::default()
                },
            )
            .await
            .expect("sync coordinator");

            let doc_id = if case.input.has_doc_id {
                "bae-doc-1"
            } else {
                ""
            };
            let _ = coordinator
                .broadcast_local_update(&cid, &bytes, doc_id, "col-1")
                .await
                .expect("broadcast_local_update");

            let published = transport.published_topics();
            let actual = if published.is_empty() {
                BroadcastTarget::Skip
            } else if published
                .iter()
                .any(|topic| matches!(topic, p2p::topics::DefraTopic::Document(_)))
            {
                BroadcastTarget::CollectionAndDocument
            } else {
                BroadcastTarget::CollectionOnly
            };
            case.check(actual);
        }

        endpoint.shutdown().await;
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
    fn summary_gate_conserves_multi_event_batch_and_overflow_counts() {
        let mut gate = BroadcastFailureSummaryGate::new(Duration::from_secs(60));
        let start = Instant::now();
        // Burst of 10 events on open window: emits 1 summary (0 prior), folds 9 into suppressed.
        assert_eq!(gate.record_failures(10, start), Some(0));
        // Second burst of 25 events inside the window: suppressed += 25 (total pending = 34).
        assert_eq!(
            gate.record_failures(25, start + Duration::from_secs(10)),
            None
        );
        // Next window opens with a burst of 4 events: emits 1 summary reporting 34 suppressed,
        // folds 3 into next window.
        assert_eq!(
            gate.record_failures(4, start + Duration::from_secs(60)),
            Some(34)
        );
        // Window after that opens with 1 event: reports the remaining 3.
        assert_eq!(
            gate.record_failures(1, start + Duration::from_secs(120)),
            Some(3)
        );
        // Total failures: 10 + 25 + 4 + 1 = 40 == 3 emitted + 0 + 34 + 3 reported.
    }

    #[test]
    fn gents_default_policy_is_collection_only() {
        assert!(!GENTS_BROADCAST_TOPIC_POLICY.publishes_document_topics());
    }
}
