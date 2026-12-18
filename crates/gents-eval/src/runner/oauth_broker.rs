use std::collections::BTreeMap;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use anyhow::{Context, Result};
use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use gents_inference::auth::credential::{
    BrokerAllowance, BrokerConfigFile, BrokerErrorBody, BrokerErrorKind, BrokerPoolRequest,
    BrokerRefreshPool, BrokerResolveRequest, BrokerTokenRequest, OAuthBrokerService,
    OAuthBrokerServiceError,
};
use gents_store::config_client::ConfigAccess;
use nuclei::sync::CancellationToken;
use rapidhash::RapidHashMap;
use tempfile::TempDir;

use super::freeze::FrozenRun;

const BROKER_DRAIN_TIMEOUT: Duration = Duration::from_secs(35);

struct BrokerState {
    service: OAuthBrokerService,
    scopes: RwLock<RapidHashMap<String, Vec<BrokerAllowance>>>,
}

impl BrokerState {
    fn authenticate(&self, headers: &HeaderMap) -> Option<Vec<BrokerAllowance>> {
        let provided = headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())?;
        let scopes = self
            .scopes
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut matched = None;
        for (expected, allowances) in scopes.iter() {
            if constant_time_eq(provided.as_bytes(), expected.as_bytes()) {
                matched = Some(allowances.clone());
            }
        }
        matched
    }
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in left.iter().zip(right.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

fn service_error_response(error: OAuthBrokerServiceError) -> Response {
    let status = match error.kind {
        BrokerErrorKind::Forbidden => StatusCode::FORBIDDEN,
        BrokerErrorKind::Missing => StatusCode::NOT_FOUND,
        BrokerErrorKind::Expired | BrokerErrorKind::NotEntitled => StatusCode::PRECONDITION_FAILED,
        BrokerErrorKind::TransientRefreshFailed => StatusCode::SERVICE_UNAVAILABLE,
        BrokerErrorKind::Internal => StatusCode::BAD_GATEWAY,
    };
    let body = BrokerErrorBody {
        kind: error.kind,
        message: error.message,
    };
    (status, Json(body)).into_response()
}

async fn handle_resolve(
    State(state): State<Arc<BrokerState>>,
    headers: HeaderMap,
    Json(request): Json<BrokerResolveRequest>,
) -> Response {
    let Some(allowed) = state.authenticate(&headers) else {
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    };
    match state.service.resolve_account(&allowed, &request).await {
        Ok(account) => Json(account).into_response(),
        Err(error) => service_error_response(error),
    }
}

async fn handle_pool(
    State(state): State<Arc<BrokerState>>,
    headers: HeaderMap,
    Json(request): Json<BrokerPoolRequest>,
) -> Response {
    let Some(allowed) = state.authenticate(&headers) else {
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    };
    match state.service.resolve_pool(&allowed, &request).await {
        Ok(accounts) => Json(accounts).into_response(),
        Err(error) => service_error_response(error),
    }
}

async fn handle_token(
    State(state): State<Arc<BrokerState>>,
    headers: HeaderMap,
    Json(request): Json<BrokerTokenRequest>,
) -> Response {
    let Some(allowed) = state.authenticate(&headers) else {
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    };
    match state.service.fetch_token(&allowed, &request).await {
        Ok(token) => Json(token).into_response(),
        Err(error) => service_error_response(error),
    }
}

pub(crate) struct OAuthBrokerServer {
    _dir: TempDir,
    base_url: String,
    state: Arc<BrokerState>,
    configs_by_scope: BTreeMap<Vec<BrokerAllowance>, PathBuf>,
    stop: CancellationToken,
    task: Option<nuclei::Task<()>>,
}

impl OAuthBrokerServer {
    pub(crate) async fn start(access: ConfigAccess, owner: String) -> Result<Self> {
        let listener = gents_store::http_server::bind((Ipv4Addr::LOCALHOST, 0).into())
            .await
            .context("binding loopback OAuth broker")?;
        let address = listener
            .local_addr()
            .context("reading loopback OAuth broker address")?;
        let dir = tempfile::Builder::new()
            .prefix("gents-eval-oauth-broker-")
            .tempdir()
            .context("creating temporary directory for OAuth broker config")?;
        let state = Arc::new(BrokerState {
            service: OAuthBrokerService::new(access, owner, Arc::new(BrokerRefreshPool::default())),
            scopes: RwLock::new(RapidHashMap::default()),
        });
        let stop = CancellationToken::new();
        let app = Router::new()
            .route("/v1/resolve", post(handle_resolve))
            .route("/v1/pool", post(handle_pool))
            .route("/v1/token", post(handle_token))
            .with_state(Arc::clone(&state));
        let stopped = stop.clone();
        let task = nuclei::spawn(async move {
            let served =
                gents_store::http_server::serve_router_with_shutdown(listener, app, async move {
                    stopped.cancelled().await
                })
                .await;
            if let Err(error) = served {
                tracing::warn!(%error, "eval OAuth broker stopped serving");
            }
        });
        Ok(Self {
            _dir: dir,
            base_url: format!("http://{address}"),
            state,
            configs_by_scope: BTreeMap::new(),
            stop,
            task: Some(task),
        })
    }

    pub(crate) fn issue_scoped_config(
        &mut self,
        mut allowances: Vec<BrokerAllowance>,
    ) -> Result<PathBuf> {
        allowances.sort();
        allowances.dedup();
        if let Some(existing) = self.configs_by_scope.get(&allowances) {
            return Ok(existing.clone());
        }
        let token = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        let index = self.configs_by_scope.len();
        let config_path = self._dir.path().join(format!("broker-{index}.json"));
        let config = BrokerConfigFile {
            url: self.base_url.clone(),
            token: token.clone(),
        };
        let payload = serde_json::to_vec(&config).context("serializing OAuth broker config")?;
        write_restricted_file(&config_path, &payload)?;
        self.state
            .scopes
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(format!("Bearer {token}"), allowances.clone());
        self.configs_by_scope
            .insert(allowances, config_path.clone());
        Ok(config_path)
    }

    pub(crate) async fn shutdown(mut self) {
        self.stop.cancel();
        if let Some(task) = self.task.take() {
            if nuclei::time::timeout(BROKER_DRAIN_TIMEOUT, task)
                .await
                .is_err()
            {
                tracing::warn!("timed out draining in-flight eval OAuth broker requests");
            }
        }
    }
}

impl Drop for OAuthBrokerServer {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

pub(crate) struct BrokerSession {
    servers: Vec<OAuthBrokerServer>,
}

impl BrokerSession {
    pub(crate) async fn start_for_runs(
        access: &ConfigAccess,
        runs: &mut [FrozenRun],
    ) -> Result<Self> {
        let mut servers_by_owner: BTreeMap<String, OAuthBrokerServer> = BTreeMap::new();
        for frozen in runs {
            if !frozen.uses_node_oauth() {
                continue;
            }
            let owner = frozen.record.owner.clone();
            if !servers_by_owner.contains_key(&owner) {
                let server = OAuthBrokerServer::start(access.clone(), owner.clone()).await?;
                servers_by_owner.insert(owner.clone(), server);
            }
            let server = servers_by_owner
                .get_mut(&owner)
                .expect("broker server inserted for owner");
            for cell in &mut frozen.cells {
                if let Some(allowance) = cell
                    .node_oauth
                    .as_ref()
                    .and_then(super::freeze::documents::NodeOauthUsage::broker_allowance)
                {
                    let config_path = server.issue_scoped_config(vec![allowance])?;
                    cell.oauth_broker_file = Some(config_path);
                }
            }
        }
        Ok(Self {
            servers: servers_by_owner.into_values().collect(),
        })
    }

    pub(crate) async fn shutdown(self) {
        for server in self.servers {
            server.shutdown().await;
        }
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
