use std::sync::{Arc, Mutex, MutexGuard};

use nuclei::sync::mpsc;
use nuclei::sync::CancellationToken;
use rapidhash::{HashSetExt, RapidHashSet};

use gents_protocol::row::AgentRequest;

/// Pending requests are durable in the store, so a queue never bounds or
/// blocks its sender. The watcher re-emits a waiting request, so one that is
/// already queued is not queued again.
#[derive(Clone, Debug)]
pub struct RequestQueue {
    sender: mpsc::UnboundedSender<AgentRequest>,
    queued: QueuedKeys,
}

type QueuedKeys = Arc<Mutex<RapidHashSet<RequestKey>>>;
type RequestKey = (String, Option<String>);

fn key(request: &AgentRequest) -> RequestKey {
    (
        request.request_id.clone(),
        request.execution_generation.clone(),
    )
}

fn lock(queued: &QueuedKeys) -> MutexGuard<'_, RapidHashSet<RequestKey>> {
    queued
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Debug, thiserror::Error)]
#[error("the executor queue is closed")]
pub struct RequestQueueClosed;

#[derive(Debug)]
pub struct RequestReceiver {
    receiver: mpsc::UnboundedReceiver<AgentRequest>,
    queued: QueuedKeys,
    stop: Option<CancellationToken>,
}

pub fn request_queue() -> (RequestQueue, RequestReceiver) {
    let (sender, receiver) = mpsc::unbounded_channel();
    let queued = Arc::new(Mutex::new(RapidHashSet::new()));
    (
        RequestQueue {
            sender,
            queued: queued.clone(),
        },
        RequestReceiver {
            receiver,
            queued,
            stop: None,
        },
    )
}

impl RequestQueue {
    pub fn send(&self, request: AgentRequest) -> Result<(), RequestQueueClosed> {
        let key = key(&request);
        let mut queued = lock(&self.queued);
        if self.sender.is_closed() {
            return Err(RequestQueueClosed);
        }
        if !queued.insert(key.clone()) {
            return Ok(());
        }
        self.sender.send(request).map_err(|_| {
            queued.remove(&key);
            RequestQueueClosed
        })
    }

    pub fn queued(&self) -> usize {
        lock(&self.queued).len()
    }

    pub fn is_closed(&self) -> bool {
        self.sender.is_closed()
    }

    pub fn same_channel(&self, other: &Self) -> bool {
        self.sender.same_channel(&other.sender)
    }
}

impl RequestReceiver {
    /// After `stop` is cancelled `recv` yields nothing, even with requests queued.
    pub fn stopped_by(mut self, stop: CancellationToken) -> Self {
        self.stop = Some(stop);
        self
    }

    pub async fn recv(&mut self) -> Option<AgentRequest> {
        let request = match &self.stop {
            Some(stop) => nuclei::select! {
                biased;
                _ = stop.cancelled() => return None,
                request = self.receiver.recv() => request?,
            },
            None => self.receiver.recv().await?,
        };
        lock(&self.queued).remove(&key(&request));
        Some(request)
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    pub fn try_recv(&mut self) -> Option<AgentRequest> {
        let request = self.receiver.try_recv().ok()?;
        lock(&self.queued).remove(&key(&request));
        Some(request)
    }
}

impl Drop for RequestReceiver {
    fn drop(&mut self) {
        lock(&self.queued).clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(request_id: &str, generation: Option<&str>) -> AgentRequest {
        AgentRequest {
            retry_parent_request_doc_id: None,
            purpose: gents_protocol::request_admission::RequestPurpose::Normal,
            doc_id: "doc".to_owned(),
            request_id: request_id.to_owned(),
            node_did: "did:test:node".to_owned(),
            requester_did: None,
            agent_did: "did:test:agent".to_owned(),
            session_id: "session".to_owned(),
            content: "hello".to_owned(),
            max_total_tokens: None,
            max_turns: None,
            input: Default::default(),
            execution_origin: None,
            created_at: "2026-04-09T00:00:00Z".to_owned(),
            deadline: None,
            execution_generation: generation.map(str::to_owned),
            execution_lease_expires_at: None,
            execution_lease_secs: None,
            executed_model_name: None,
            executed_reasoning_effort: None,
            executed_service_tier: None,
            executed_inference_profile_id: None,
            executed_runtime_generation: None,
            request_hop: 0,
            interrupt_generation: None,
            caused_by_parent_request_id: None,
            caused_by_parent_request_doc_id: None,
            caused_by_parent_tool_call_id: None,
            caused_by_parent_tool_call_doc_id: None,
            caused_by_trigger_id: None,
            caused_by_trigger_kind: None,
            caused_by_source_doc_id: None,
            caused_by_correlation: None,
            caused_by_trigger_context: None,
            workspace_id: None,
            workspace_owner_node_did: None,
            workspace_authority: None,
            workspace_seal_hash: None,
        }
    }

    #[nuclei::test]
    async fn a_duplicate_send_queues_once() {
        let (queue, mut receiver) = request_queue();
        queue.send(request("a", None)).unwrap();
        queue.send(request("a", None)).unwrap();
        assert_eq!(queue.queued(), 1);
        queue.send(request("a", Some("2"))).unwrap();
        assert_eq!(queue.queued(), 2);
        assert!(receiver.recv().await.is_some());
        assert!(receiver.recv().await.is_some());
        assert!(receiver.try_recv().is_none());
    }

    #[nuclei::test]
    async fn receiving_frees_the_key_and_the_count() {
        let (queue, mut receiver) = request_queue();
        queue.send(request("a", None)).unwrap();
        receiver.recv().await.unwrap();
        assert_eq!(queue.queued(), 0);
        queue.send(request("a", None)).unwrap();
        assert_eq!(queue.queued(), 1);
    }

    #[nuclei::test]
    async fn a_stopped_receiver_yields_nothing_though_requests_wait() {
        let (queue, receiver) = request_queue();
        let stop = CancellationToken::new();
        let mut receiver = receiver.stopped_by(stop.clone());
        queue.send(request("a", None)).unwrap();
        stop.cancel();
        assert!(receiver.recv().await.is_none());
    }

    #[test]
    fn a_send_after_the_receiver_is_dropped_leaves_the_count() {
        let (queue, receiver) = request_queue();
        drop(receiver);
        assert!(queue.send(request("a", None)).is_err());
        assert_eq!(queue.queued(), 0);
    }

    #[test]
    fn a_duplicate_send_after_receiver_drop_reports_closed_and_clears_count() {
        let (queue, receiver) = request_queue();
        queue.send(request("a", None)).unwrap();
        assert_eq!(queue.queued(), 1);
        drop(receiver);
        assert_eq!(queue.queued(), 0);
        assert!(queue.send(request("a", None)).is_err());
        assert_eq!(queue.queued(), 0);
    }
}
