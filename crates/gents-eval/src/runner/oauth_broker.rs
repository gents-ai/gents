use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use gents_inference::auth::credential::{
    BrokerAllowance, BrokerConfigFile, BrokerPoolRequest, BrokerResolveRequest, BrokerTokenRequest,
    OAuthBrokerService, OAuthBrokerServiceError,
};
use gents_store::config_client::ConfigAccess;
use nuclei::sync::CancellationToken;
use tempfile::TempDir;

struct BrokerState {
    service: OAuthBrokerService,
    expected_auth: String,
}

impl BrokerState {
    fn authorized(&self, headers: &HeaderMap) -> bool {
        let Some(provided) = headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
        else {
            return false;
        };
        let a = provided.as_bytes();
        let b = self.expected_auth.as_bytes();
        if a.len() != b.len() {
            return false;
        }
        let mut diff = 0u8;
        for (left, right) in a.iter().zip(b.iter()) {
            diff |= left ^ right;
        }
        diff == 0
    }
}

fn service_error_response(error: OAuthBrokerServiceError) -> Response {
    match error {
        OAuthBrokerServiceError::Forbidden(detail) => {
            (StatusCode::FORBIDDEN, detail).into_response()
        }
        OAuthBrokerServiceError::CredentialsUnavailable(detail) => {
            (StatusCode::NOT_FOUND, detail).into_response()
        }
        OAuthBrokerServiceError::Internal(err) => {
            (StatusCode::BAD_GATEWAY, format!("{err:#}")).into_response()
        }
    }
}

async fn handle_resolve(
    State(state): State<Arc<BrokerState>>,
    headers: HeaderMap,
    Json(request): Json<BrokerResolveRequest>,
) -> Response {
    if !state.authorized(&headers) {
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    }
    match state.service.resolve_account(&request).await {
        Ok(account) => Json(account).into_response(),
        Err(error) => service_error_response(error),
    }
}

async fn handle_pool(
    State(state): State<Arc<BrokerState>>,
    headers: HeaderMap,
    Json(request): Json<BrokerPoolRequest>,
) -> Response {
    if !state.authorized(&headers) {
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    }
    match state.service.resolve_pool(&request).await {
        Ok(accounts) => Json(accounts).into_response(),
        Err(error) => service_error_response(error),
    }
}

async fn handle_token(
    State(state): State<Arc<BrokerState>>,
    headers: HeaderMap,
    Json(request): Json<BrokerTokenRequest>,
) -> Response {
    if !state.authorized(&headers) {
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    }
    match state.service.fetch_token(&request).await {
        Ok(token) => Json(token).into_response(),
        Err(error) => service_error_response(error),
    }
}

pub(crate) struct OAuthBrokerServer {
    _dir: TempDir,
    config_path: PathBuf,
    stop: CancellationToken,
}

impl OAuthBrokerServer {
    pub(crate) async fn start(
        access: ConfigAccess,
        owner: String,
        allowed: Vec<BrokerAllowance>,
    ) -> Result<Self> {
        let listener = gents_store::http_server::bind((Ipv4Addr::LOCALHOST, 0).into())
            .await
            .context("binding loopback OAuth broker")?;
        let address = listener
            .local_addr()
            .context("reading loopback OAuth broker address")?;
        let token = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        let dir = tempfile::Builder::new()
            .prefix("gents-eval-oauth-broker-")
            .tempdir()
            .context("creating temporary directory for OAuth broker config")?;
        let config_path = dir.path().join("broker.json");
        let config = BrokerConfigFile {
            url: format!("http://{address}"),
            token: token.clone(),
        };
        let payload = serde_json::to_vec(&config).context("serializing OAuth broker config")?;
        write_restricted_file(&config_path, &payload)?;

        let state = Arc::new(BrokerState {
            service: OAuthBrokerService::new(access, owner, allowed),
            expected_auth: format!("Bearer {token}"),
        });
        let stop = CancellationToken::new();
        let app = Router::new()
            .route("/v1/resolve", post(handle_resolve))
            .route("/v1/pool", post(handle_pool))
            .route("/v1/token", post(handle_token))
            .with_state(state);
        let stopped = stop.clone();
        nuclei::spawn(async move {
            let served =
                gents_store::http_server::serve_router_with_shutdown(listener, app, async move {
                    stopped.cancelled().await
                })
                .await;
            if let Err(error) = served {
                tracing::warn!(%error, "eval OAuth broker stopped serving");
            }
        })
        .detach();
        Ok(Self {
            _dir: dir,
            config_path,
            stop,
        })
    }

    pub(crate) fn config_path(&self) -> &Path {
        &self.config_path
    }
}

impl Drop for OAuthBrokerServer {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

fn write_restricted_file(path: &Path, bytes: &[u8]) -> Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write as _;
        use std::os::unix::fs::OpenOptionsExt as _;
        let mut file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(path)
            .with_context(|| format!("creating {}", path.display()))?;
        file.write_all(bytes)
            .with_context(|| format!("writing {}", path.display()))?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        std::fs::write(path, bytes).with_context(|| format!("writing {}", path.display()))
    }
}
