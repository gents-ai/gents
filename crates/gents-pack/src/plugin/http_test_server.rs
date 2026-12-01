use std::sync::{Arc, Mutex};

use serde_json::json;

use super::http_calls::MAX_RESPONSE_BYTES;

pub struct Server {
    pub port: u16,
    hits: Arc<Hits>,
}

#[derive(Default)]
struct Hits {
    requests: Mutex<Vec<(String, Option<String>)>>,
    changed: tokio::sync::Notify,
}

impl Server {
    pub async fn start() -> Self {
        use axum::extract::{Path, State};
        use axum::http::{HeaderMap, StatusCode};
        use axum::response::IntoResponse;
        use axum::routing::get;

        async fn handle(
            State(hits): State<Arc<Hits>>,
            Path(path): Path<String>,
            headers: HeaderMap,
        ) -> axum::response::Response {
            let header = |name: &str| {
                headers
                    .get(name)
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_owned)
            };
            hits.requests
                .lock()
                .unwrap()
                .push((path.clone(), header("authorization")));
            hits.changed.notify_waiters();
            if let Some(to) = path.strip_prefix("redirect/") {
                let to = to.replacen('/', "://", 1);
                return (StatusCode::FOUND, [("location", to)], String::new()).into_response();
            }
            match path.as_str() {
                "hello" => (StatusCode::OK, [("x-served", "yes")], "hello").into_response(),
                "jobs/expected/cancel" => StatusCode::OK.into_response(),
                "big" => "x".repeat(MAX_RESPONSE_BYTES + 1).into_response(),
                "slow" => std::future::pending::<axum::response::Response>().await,
                "cookie" => (StatusCode::OK, [("set-cookie", "session=1")], "set").into_response(),
                "headers" => json!({
                    "cookie": header("cookie"),
                    "authorization": header("authorization"),
                    "x-plugin": header("x-plugin"),
                })
                .to_string()
                .into_response(),
                _ => StatusCode::NOT_FOUND.into_response(),
            }
        }
        let hits: Arc<Hits> = Arc::default();
        let app = axum::Router::new()
            .route("/{*path}", get(handle).post(handle))
            .with_state(hits.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { port, hits }
    }

    pub fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}/{path}", self.port)
    }

    pub fn literal(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    pub fn hits(&self) -> Vec<String> {
        self.hits
            .requests
            .lock()
            .unwrap()
            .iter()
            .map(|(path, _)| path.clone())
            .collect()
    }

    pub fn authorization(&self, path: &str) -> Option<String> {
        self.hits
            .requests
            .lock()
            .unwrap()
            .iter()
            .find(|(seen, _)| seen == path)?
            .1
            .clone()
    }

    pub async fn reached(&self, path: &str) {
        loop {
            let changed = self.hits.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if self
                .hits
                .requests
                .lock()
                .unwrap()
                .iter()
                .any(|(seen, _)| seen == path)
            {
                return;
            }
            changed.await;
        }
    }
}
