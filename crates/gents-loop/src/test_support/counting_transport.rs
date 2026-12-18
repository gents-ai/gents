use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use bytes::Bytes;

use crate::provider::http::{self as http_client, Request, Response, StreamingResponse, Transport};
use crate::provider_call::ProviderCall;

#[derive(Clone, Debug, Default)]
pub struct CountingInner {
    pub sends: Arc<AtomicUsize>,
    pub bodies: Arc<Mutex<Vec<serde_json::Value>>>,
    pub status: http::StatusCode,
}

impl CountingInner {
    pub fn send_count(&self) -> usize {
        self.sends.load(Ordering::SeqCst)
    }

    pub fn bodies(&self) -> Vec<serde_json::Value> {
        self.bodies.lock().expect("bodies").clone()
    }
}

impl Transport for CountingInner {
    fn send_streaming(
        &self,
        _call: &ProviderCall,
        req: Request<Bytes>,
    ) -> impl Future<Output = http_client::Result<StreamingResponse>> + Send {
        let sends = Arc::clone(&self.sends);
        let bodies = Arc::clone(&self.bodies);
        let status = self.status;
        let body = req.into_body();
        async move {
            sends.fetch_add(1, Ordering::SeqCst);
            if let Ok(value) = serde_json::from_slice(&body) {
                bodies.lock().expect("bodies").push(value);
            }
            let stream: http_client::BoxedStream =
                Box::pin(futures::stream::empty::<http_client::Result<Bytes>>());
            Ok(Response::builder().status(status).body(stream)?)
        }
    }
}
