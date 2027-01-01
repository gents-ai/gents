use std::time::{Duration, Instant};

use axum::extract::Request;
use axum::http::{Method, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use gents_p2p::p2p::SLOW_DIAL_WARN_THRESHOLD;
use gents_protocol::operations::p2p::is_p2p_connect_path;

pub const P2P_CONNECT_EVENT_TARGET: &str = "gents_host::http::p2p_connect";

/// Observes `POST` requests to any mounted P2P connect path (`/api/v0/p2p/connect`,
/// `/api/v1/p2p/connect`, `/api/p2p/connect`) without touching the request body
/// or bypassing DefraDB's authentication, authorization, or validation.
///
/// Emits structured warning logs when a dial:
/// - remains in flight past [`SLOW_DIAL_WARN_THRESHOLD`] (ensuring hung dials
///   leave a server-side warning even when upstream request admission detaches
///   the handler from client disconnects),
/// - returns a non-success HTTP status,
/// - completes slowly (`>= SLOW_DIAL_WARN_THRESHOLD`), or
/// - is cancelled mid-flight before completion.
pub fn wrap(router: axum::Router) -> axum::Router {
    router.layer(axum::middleware::from_fn(observe_p2p_connect))
}

struct ConnectLogGuard {
    path: String,
    started: Instant,
    slow_warn_threshold: Duration,
    warned_in_flight: bool,
    completed: bool,
}

impl ConnectLogGuard {
    fn new(path: String, slow_warn_threshold: Duration) -> Self {
        Self::with_started(path, Instant::now(), slow_warn_threshold)
    }

    fn with_started(path: String, started: Instant, slow_warn_threshold: Duration) -> Self {
        Self {
            path,
            started,
            slow_warn_threshold,
            warned_in_flight: false,
            completed: false,
        }
    }

    fn elapsed_ms(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    fn warn_in_flight(&mut self) {
        self.warned_in_flight = true;
        let elapsed_ms = self.elapsed_ms();
        tracing::warn!(
            target: P2P_CONNECT_EVENT_TARGET,
            path = %self.path,
            elapsed_ms,
            "POST p2p/connect still in flight past slow threshold"
        );
    }

    fn finish(mut self, status: StatusCode) {
        self.completed = true;
        let elapsed = self.started.elapsed();
        let elapsed_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
        if !status.is_success() {
            tracing::warn!(
                target: P2P_CONNECT_EVENT_TARGET,
                path = %self.path,
                status = status.as_u16(),
                elapsed_ms,
                "POST p2p/connect returned non-success status"
            );
        } else if self.warned_in_flight || elapsed >= self.slow_warn_threshold {
            tracing::warn!(
                target: P2P_CONNECT_EVENT_TARGET,
                path = %self.path,
                status = status.as_u16(),
                elapsed_ms,
                "POST p2p/connect completed slowly"
            );
        } else {
            tracing::debug!(
                target: P2P_CONNECT_EVENT_TARGET,
                path = %self.path,
                status = status.as_u16(),
                elapsed_ms,
                "POST p2p/connect completed"
            );
        }
    }
}

impl Drop for ConnectLogGuard {
    fn drop(&mut self) {
        if self.completed {
            return;
        }
        let elapsed_ms = self.elapsed_ms();
        tracing::warn!(
            target: P2P_CONNECT_EVENT_TARGET,
            path = %self.path,
            elapsed_ms,
            "POST p2p/connect cancelled before completion (client disconnected or timed out)"
        );
    }
}

async fn observe_p2p_connect(request: Request, next: Next) -> Response {
    observe_p2p_connect_with_threshold(request, next, SLOW_DIAL_WARN_THRESHOLD).await
}

async fn observe_p2p_connect_with_threshold(
    request: Request,
    next: Next,
    slow_warn_threshold: Duration,
) -> Response {
    if request.method() != Method::POST || !is_p2p_connect_path(request.uri().path()) {
        return next.run(request).await;
    }
    let mut guard = ConnectLogGuard::new(request.uri().path().to_owned(), slow_warn_threshold);
    let mut response_fut = std::pin::pin!(next.run(request));
    let response = match nuclei::time::timeout(slow_warn_threshold, &mut response_fut).await {
        Ok(response) => response,
        Err(_) => {
            guard.warn_in_flight();
            response_fut.await
        }
    };
    guard.finish(response.status());
    response
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::task::{Context, Poll};
    use std::time::{Duration, Instant};

    use axum::extract::Request;
    use axum::http::StatusCode;
    use axum::middleware::Next;
    use axum::response::Response;
    use axum::routing::{get, post};
    use axum::Router;
    use gents_p2p::p2p::SLOW_DIAL_WARN_THRESHOLD;
    use gents_protocol::operations::p2p::{P2P_CONNECT_PATH, P2P_CONNECT_PATHS};
    use gents_store::test_support::{STALL_CEILING, UNREACHED_DEADLINE};
    use tracing::field::{Field, Visit};
    use tracing::{Dispatch, Event, Level, Metadata};

    use super::{
        observe_p2p_connect_with_threshold, wrap, ConnectLogGuard, P2P_CONNECT_EVENT_TARGET,
    };

    #[derive(Debug, Clone)]
    struct CapturedEvent {
        level: Level,
        message: String,
        path: Option<String>,
        status: Option<u64>,
        elapsed_ms: Option<u64>,
    }

    #[derive(Default)]
    struct EventVisitor {
        message: String,
        path: Option<String>,
        status: Option<u64>,
        elapsed_ms: Option<u64>,
    }

    impl Visit for EventVisitor {
        fn record_u64(&mut self, field: &Field, value: u64) {
            match field.name() {
                "status" => self.status = Some(value),
                "elapsed_ms" => self.elapsed_ms = Some(value),
                _ => {}
            }
        }

        fn record_str(&mut self, field: &Field, value: &str) {
            if field.name() == "path" {
                self.path = Some(value.to_owned());
            }
        }

        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            match field.name() {
                "message" => self.message = format!("{value:?}"),
                "path" => self.path = Some(format!("{value:?}")),
                _ => {}
            }
        }
    }

    #[derive(Clone)]
    struct EventCapture {
        events: Arc<Mutex<Vec<CapturedEvent>>>,
        counter: Arc<nuclei::sync::watch::Sender<usize>>,
    }

    impl EventCapture {
        fn new() -> Self {
            let (counter, _) = nuclei::sync::watch::channel(0);
            Self {
                events: Arc::new(Mutex::new(Vec::new())),
                counter: Arc::new(counter),
            }
        }

        fn dispatch(&self) -> Dispatch {
            Dispatch::new(CaptureSubscriber {
                capture: self.clone(),
            })
        }

        fn drain(&self) -> Vec<CapturedEvent> {
            let mut events = self
                .events
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            std::mem::take(&mut *events)
        }

        async fn wait_for_events(&self) -> Vec<CapturedEvent> {
            let mut rx = self.counter.subscribe();
            nuclei::time::timeout(STALL_CEILING, async {
                loop {
                    let drained = self.drain();
                    if !drained.is_empty() {
                        return drained;
                    }
                    let _ = rx.changed().await;
                }
            })
            .await
            .expect("timed out waiting for captured p2p_connect event")
        }
    }

    struct CaptureSubscriber {
        capture: EventCapture,
    }

    impl tracing::Subscriber for CaptureSubscriber {
        fn enabled(&self, metadata: &Metadata<'_>) -> bool {
            metadata.target() == P2P_CONNECT_EVENT_TARGET
        }

        fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::Id {
            tracing::Id::from_u64(1)
        }

        fn record(&self, _span: &tracing::Id, _values: &tracing::span::Record<'_>) {}

        fn record_follows_from(&self, _span: &tracing::Id, _follows: &tracing::Id) {}

        fn event(&self, event: &Event<'_>) {
            if event.metadata().target() != P2P_CONNECT_EVENT_TARGET {
                return;
            }
            let mut visitor = EventVisitor::default();
            event.record(&mut visitor);
            self.capture
                .events
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(CapturedEvent {
                    level: *event.metadata().level(),
                    message: visitor.message,
                    path: visitor.path,
                    status: visitor.status,
                    elapsed_ms: visitor.elapsed_ms,
                });
            self.capture.counter.send_modify(|count| *count += 1);
        }

        fn enter(&self, _span: &tracing::Id) {}

        fn exit(&self, _span: &tracing::Id) {}
    }

    /// Runs an inner middleware future under a scoped `tracing::Dispatch` across
    /// both `poll` and `Drop`, avoiding process-global subscriber installation.
    struct WithDropSubscriber {
        future: Option<Pin<Box<dyn Future<Output = Response> + Send>>>,
        dispatch: Dispatch,
    }

    impl Future for WithDropSubscriber {
        type Output = Response;

        fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
            let this = self.as_mut().get_mut();
            let future = this.future.as_mut().expect("polled after drop").as_mut();
            tracing::dispatcher::with_default(&this.dispatch, || future.poll(cx))
        }
    }

    impl Drop for WithDropSubscriber {
        fn drop(&mut self) {
            let future = self.future.take();
            tracing::dispatcher::with_default(&self.dispatch, || drop(future));
        }
    }

    fn attach_capture(router: Router, capture: &EventCapture) -> Router {
        let dispatch = capture.dispatch();
        router.layer(axum::middleware::from_fn(
            move |request: Request, next: Next| {
                let dispatch = dispatch.clone();
                WithDropSubscriber {
                    future: Some(Box::pin(next.run(request))),
                    dispatch,
                }
            },
        ))
    }

    fn wrap_with_threshold(router: Router, slow_warn_threshold: Duration) -> Router {
        router.layer(axum::middleware::from_fn(move |request, next| {
            observe_p2p_connect_with_threshold(request, next, slow_warn_threshold)
        }))
    }

    struct DropNotify {
        dropped: Arc<AtomicBool>,
        tx: Option<nuclei::sync::oneshot::Sender<()>>,
    }

    impl Drop for DropNotify {
        fn drop(&mut self) {
            self.dropped.store(true, Ordering::SeqCst);
            if let Some(tx) = self.tx.take() {
                let _ = tx.send(());
            }
        }
    }

    #[nuclei::test]
    async fn middleware_preserves_body_and_logs_success_and_error_statuses() {
        let capture = EventCapture::new();
        let peer_id = defra_node::defra_pinc::peer_id_from_seeds(
            &defra_node::defra_pinc::PeerSeeds::from_arrays([7; 32], [7; 32]),
        )
        .unwrap()
        .to_string();
        let valid_body = format!(r#"["{peer_id}@127.0.0.1:19201"]"#);
        let expected_body = valid_body.clone();
        let router = attach_capture(
            wrap_with_threshold(
                Router::new().route(
                    P2P_CONNECT_PATH,
                    post(move |body: String| {
                        let expected = expected_body.clone();
                        async move {
                            if body == expected {
                                (StatusCode::OK, body)
                            } else {
                                (StatusCode::BAD_REQUEST, body)
                            }
                        }
                    }),
                ),
                UNREACHED_DEADLINE,
            ),
            &capture,
        );
        let (address, _server) = gents_store::test_support::spawn_test_router(router).await;
        let url = format!("http://{address}{P2P_CONNECT_PATH}");
        let client = net::http::Client::new(gents_store::test_support::test_edge());

        let response = client
            .post(&url)
            .body(valid_body.clone())
            .send()
            .await
            .expect("valid request should succeed");
        assert_eq!(response.status(), net::http::StatusCode::OK);
        assert_eq!(response.text().await.unwrap(), valid_body);

        let events = capture.drain();
        assert_eq!(events.len(), 1, "expected 1 completion event: {events:?}");
        assert_eq!(events[0].level, Level::DEBUG);
        assert_eq!(events[0].path.as_deref(), Some(P2P_CONNECT_PATH));
        assert_eq!(events[0].status, Some(200));
        assert!(events[0].elapsed_ms.is_some());
        assert!(events[0].message.contains("completed"));

        let malformed_body = "not-json";
        let response = client
            .post(&url)
            .body(malformed_body)
            .send()
            .await
            .expect("malformed request should return downstream status");
        assert_eq!(response.status(), net::http::StatusCode::BAD_REQUEST);
        assert_eq!(response.text().await.unwrap(), malformed_body);

        let events = capture.drain();
        assert_eq!(events.len(), 1, "expected 1 warning event: {events:?}");
        assert_eq!(events[0].level, Level::WARN);
        assert_eq!(events[0].path.as_deref(), Some(P2P_CONNECT_PATH));
        assert_eq!(events[0].status, Some(400));
        assert!(events[0].elapsed_ms.is_some());
        assert!(events[0].message.contains("non-success status"));
    }

    #[nuclei::test]
    async fn middleware_observes_all_mounted_api_prefixes() {
        let capture = EventCapture::new();
        let mut router = Router::new();
        for path in P2P_CONNECT_PATHS {
            router = router.route(path, post(|| async { StatusCode::OK }));
        }
        let router = attach_capture(wrap_with_threshold(router, UNREACHED_DEADLINE), &capture);
        let (address, _server) = gents_store::test_support::spawn_test_router(router).await;
        let client = net::http::Client::new(gents_store::test_support::test_edge());

        for path in P2P_CONNECT_PATHS {
            let response = client
                .post(format!("http://{address}{path}"))
                .body("[]")
                .send()
                .await
                .expect("connect request should succeed");
            assert_eq!(response.status(), net::http::StatusCode::OK);
        }

        let events = capture.drain();
        let logged_paths: Vec<Option<&str>> = events.iter().map(|e| e.path.as_deref()).collect();
        assert_eq!(
            logged_paths,
            P2P_CONNECT_PATHS.into_iter().map(Some).collect::<Vec<_>>(),
            "all mounted API prefixes must be observed: {events:?}"
        );
    }

    #[nuclei::test]
    async fn middleware_ignores_non_connect_methods_and_paths() {
        let capture = EventCapture::new();
        let router = attach_capture(
            wrap(
                Router::new()
                    .route(
                        P2P_CONNECT_PATH,
                        get(|| async { (StatusCode::OK, "get-ok") }),
                    )
                    .route(
                        "/api/v0/other",
                        post(|body: String| async move { (StatusCode::OK, body) }),
                    ),
            ),
            &capture,
        );
        let (address, _server) = gents_store::test_support::spawn_test_router(router).await;
        let client = net::http::Client::new(gents_store::test_support::test_edge());

        let get_response = client
            .get(format!("http://{address}{P2P_CONNECT_PATH}"))
            .send()
            .await
            .expect("GET connect path should pass through");
        assert_eq!(get_response.status(), net::http::StatusCode::OK);
        assert_eq!(get_response.text().await.unwrap(), "get-ok");

        let other_response = client
            .post(format!("http://{address}/api/v0/other"))
            .body("untouched-payload")
            .send()
            .await
            .expect("POST other path should pass through");
        assert_eq!(other_response.status(), net::http::StatusCode::OK);
        assert_eq!(other_response.text().await.unwrap(), "untouched-payload");

        let events = capture.drain();
        assert!(
            events.is_empty(),
            "unrelated methods and paths must not emit p2p_connect events: {events:?}"
        );
    }

    #[nuclei::test]
    async fn middleware_warns_while_in_flight_past_slow_threshold_and_on_completion() {
        let capture = EventCapture::new();
        let (release_tx, release_rx) = nuclei::sync::oneshot::channel::<()>();
        let release_rx = Arc::new(Mutex::new(Some(release_rx)));
        let router = attach_capture(
            wrap_with_threshold(
                Router::new().route(
                    P2P_CONNECT_PATH,
                    post(move || {
                        let release_rx = release_rx.clone();
                        async move {
                            let rx = release_rx.lock().unwrap().take();
                            if let Some(rx) = rx {
                                let _ = rx.await;
                            }
                            StatusCode::OK
                        }
                    }),
                ),
                Duration::from_millis(40),
            ),
            &capture,
        );
        let (address, _server) = gents_store::test_support::spawn_test_router(router).await;
        let url = format!("http://{address}{P2P_CONNECT_PATH}");
        let client = net::http::Client::new(gents_store::test_support::test_edge());

        let request_task = nuclei::spawn(async move { client.post(&url).body("[]").send().await });

        let in_flight_events = capture.wait_for_events().await;
        assert_eq!(
            in_flight_events.len(),
            1,
            "expected in-flight slow warning before handler returns: {in_flight_events:?}"
        );
        assert_eq!(in_flight_events[0].level, Level::WARN);
        assert_eq!(in_flight_events[0].path.as_deref(), Some(P2P_CONNECT_PATH));
        assert_eq!(in_flight_events[0].status, None);
        assert!(in_flight_events[0]
            .message
            .contains("still in flight past slow threshold"));

        let _ = release_tx.send(());
        let response = request_task
            .await
            .expect("handler should complete after release");
        assert_eq!(response.status(), net::http::StatusCode::OK);

        let completion_events = capture.wait_for_events().await;
        assert_eq!(
            completion_events.len(),
            1,
            "expected slow completion warning: {completion_events:?}"
        );
        assert_eq!(completion_events[0].level, Level::WARN);
        assert_eq!(completion_events[0].status, Some(200));
        assert!(completion_events[0].message.contains("completed slowly"));
    }

    #[nuclei::test]
    async fn middleware_logs_cancellation_when_client_disconnects_mid_flight() {
        let capture = EventCapture::new();
        let (entered_tx, entered_rx) = nuclei::sync::oneshot::channel::<()>();
        let (dropped_tx, dropped_rx) = nuclei::sync::oneshot::channel::<()>();
        let handler_dropped = Arc::new(AtomicBool::new(false));
        let (_hold_tx, hold_rx) = nuclei::sync::oneshot::channel::<()>();

        let entered_tx = Arc::new(Mutex::new(Some(entered_tx)));
        let dropped_tx = Arc::new(Mutex::new(Some(dropped_tx)));
        let hold_rx = Arc::new(Mutex::new(Some(hold_rx)));
        let dropped_flag = handler_dropped.clone();

        let router = attach_capture(
            wrap_with_threshold(
                Router::new().route(
                    P2P_CONNECT_PATH,
                    post(move || {
                        let entered_tx = entered_tx.clone();
                        let dropped_tx = dropped_tx.clone();
                        let hold_rx = hold_rx.clone();
                        let dropped_flag = dropped_flag.clone();
                        async move {
                            let _drop_guard = DropNotify {
                                dropped: dropped_flag,
                                tx: dropped_tx.lock().unwrap().take(),
                            };
                            if let Some(tx) = entered_tx.lock().unwrap().take() {
                                let _ = tx.send(());
                            }
                            let rx = hold_rx.lock().unwrap().take();
                            if let Some(rx) = rx {
                                let _ = rx.await;
                            }
                            StatusCode::OK
                        }
                    }),
                ),
                UNREACHED_DEADLINE,
            ),
            &capture,
        );
        let (address, _server) = gents_store::test_support::spawn_test_router(router).await;
        let url = format!("http://{address}{P2P_CONNECT_PATH}");

        let client = net::http::Client::new(gents_store::test_support::test_edge());
        let request_task = nuclei::spawn(async move {
            let _ = client
                .post(&url)
                .body(r#"["peer@127.0.0.1:19201"]"#)
                .send()
                .await;
        });

        nuclei::time::timeout(STALL_CEILING, entered_rx)
            .await
            .expect("server handler must receive request")
            .expect("handler entry notifier should fire");

        request_task.abort();
        drop(request_task);

        nuclei::time::timeout(STALL_CEILING, dropped_rx)
            .await
            .expect("server must cancel handler future after client disconnects")
            .expect("handler drop notifier should fire");
        assert!(handler_dropped.load(Ordering::SeqCst));

        let events = capture.wait_for_events().await;
        assert_eq!(
            events.len(),
            1,
            "expected exactly 1 cancellation warning event: {events:?}"
        );
        assert_eq!(events[0].level, Level::WARN);
        assert_eq!(events[0].path.as_deref(), Some(P2P_CONNECT_PATH));
        assert_eq!(events[0].status, None);
        assert!(events[0].elapsed_ms.is_some());
        assert!(events[0].message.contains("cancelled before completion"));
    }

    #[test]
    fn connect_log_guard_logs_slow_completion_once_without_cancel_warning() {
        let capture = EventCapture::new();
        let dispatch = capture.dispatch();
        tracing::dispatcher::with_default(&dispatch, || {
            let started = Instant::now() - SLOW_DIAL_WARN_THRESHOLD - Duration::from_millis(25);
            let guard = ConnectLogGuard::with_started(
                P2P_CONNECT_PATH.to_owned(),
                started,
                SLOW_DIAL_WARN_THRESHOLD,
            );
            guard.finish(StatusCode::OK);
        });

        let events = capture.drain();
        assert_eq!(
            events.len(),
            1,
            "finish must not also emit a cancellation warning on drop: {events:?}"
        );
        assert_eq!(events[0].level, Level::WARN);
        assert_eq!(events[0].path.as_deref(), Some(P2P_CONNECT_PATH));
        assert_eq!(events[0].status, Some(200));
        assert!(
            events[0]
                .elapsed_ms
                .is_some_and(|ms| ms >= SLOW_DIAL_WARN_THRESHOLD.as_millis() as u64),
            "expected elapsed_ms >= 1000, got: {:?}",
            events[0].elapsed_ms
        );
        assert!(events[0].message.contains("completed slowly"));
    }

    #[test]
    fn connect_log_guard_logs_slow_completion_after_in_flight_warning_despite_clock_skew() {
        let capture = EventCapture::new();
        let dispatch = capture.dispatch();
        tracing::dispatcher::with_default(&dispatch, || {
            let mut guard = ConnectLogGuard::new(P2P_CONNECT_PATH.to_owned(), UNREACHED_DEADLINE);
            guard.warn_in_flight();
            guard.finish(StatusCode::OK);
        });

        let events = capture.drain();
        assert_eq!(
            events.len(),
            2,
            "expected in-flight warning and slow completion warning: {events:?}"
        );
        assert_eq!(events[0].level, Level::WARN);
        assert!(events[0]
            .message
            .contains("still in flight past slow threshold"));
        assert_eq!(events[1].level, Level::WARN);
        assert_eq!(events[1].status, Some(200));
        assert!(events[1].message.contains("completed slowly"));
    }
}
