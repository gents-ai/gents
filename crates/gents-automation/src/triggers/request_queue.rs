use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use tokio::sync::mpsc;

use gents_protocol::row::AgentRequest;

/// Pending requests are durable in the store, so a queue never bounds or
/// blocks its sender; it only counts what waits.
#[derive(Clone, Debug)]
pub struct RequestQueue {
    sender: mpsc::UnboundedSender<AgentRequest>,
    queued: Arc<AtomicUsize>,
}

#[derive(Debug, thiserror::Error)]
#[error("the executor queue is closed")]
pub struct RequestQueueClosed;

#[derive(Debug)]
pub struct RequestReceiver {
    receiver: mpsc::UnboundedReceiver<AgentRequest>,
    queued: Arc<AtomicUsize>,
}

pub fn request_queue() -> (RequestQueue, RequestReceiver) {
    let (sender, receiver) = mpsc::unbounded_channel();
    let queued = Arc::new(AtomicUsize::new(0));
    (
        RequestQueue {
            sender,
            queued: queued.clone(),
        },
        RequestReceiver { receiver, queued },
    )
}

impl RequestQueue {
    pub fn send(&self, request: AgentRequest) -> Result<(), RequestQueueClosed> {
        self.queued.fetch_add(1, Ordering::SeqCst);
        self.sender.send(request).map_err(|_| {
            self.queued.fetch_sub(1, Ordering::SeqCst);
            RequestQueueClosed
        })
    }

    pub fn queued(&self) -> usize {
        self.queued.load(Ordering::SeqCst)
    }

    pub fn same_channel(&self, other: &Self) -> bool {
        self.sender.same_channel(&other.sender)
    }
}

impl RequestReceiver {
    pub async fn recv(&mut self) -> Option<AgentRequest> {
        let request = self.receiver.recv().await?;
        self.queued.fetch_sub(1, Ordering::SeqCst);
        Some(request)
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    pub fn try_recv(&mut self) -> Option<AgentRequest> {
        let request = self.receiver.try_recv().ok()?;
        self.queued.fetch_sub(1, Ordering::SeqCst);
        Some(request)
    }
}
