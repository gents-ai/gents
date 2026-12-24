use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use chrono::{DateTime, Utc};
use nuclei::sync::Mutex;
#[cfg(feature = "embedded-node")]
use rapidhash::RapidHashMap;
use serde::{Deserialize, Serialize};

#[cfg(feature = "embedded-node")]
use super::{
    resolve_oauth_credential, resolve_oauth_pool, AccountPick, DbCredentialBearer,
    OAuthAuthProblem, OAuthCredential, OAuthCredentialError, OAuthProduct, OAuthRefreshKind,
    CHATGPT_OAUTH_PRODUCT, XAI_OAUTH_PRODUCT,
};
use super::{token_is_fresh, BearerSource};

const BROKER_HTTP_TIMEOUT: Duration = Duration::from_secs(45);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrokerErrorKind {
    Forbidden,
    Missing,
    Expired,
    NotEntitled,
    TransientRefreshFailed,
    Internal,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BrokerErrorBody {
    pub kind: BrokerErrorKind,
    pub message: String,
}

#[derive(Debug, thiserror::Error)]
pub enum OAuthBrokerError {
    #[error("invalid OAuth broker configuration: {0}")]
    InvalidConfig(String),
    #[error("reading OAuth broker config {}: {source}", path.display())]
    ReadConfig {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("parsing OAuth broker config: {source}")]
    ParseConfig {
        #[source]
        source: serde_json::Error,
    },
    #[error("contacting OAuth broker at {path}: {source}")]
    Transport {
        path: String,
        #[source]
        source: net::Error,
    },
    #[error("OAuth broker {path} rejected bearer authentication")]
    Unauthorized { path: String },
    #[error("OAuth broker {path} rejected request ({kind:?}): {message}")]
    Rejected {
        path: String,
        kind: BrokerErrorKind,
        message: String,
    },
    #[error("decoding OAuth broker response from {path}: {source}")]
    Decode {
        path: String,
        #[source]
        source: serde_json::Error,
    },
}

#[cfg(feature = "embedded-node")]
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct OAuthBrokerServiceError {
    pub kind: BrokerErrorKind,
    pub message: String,
}

#[cfg(feature = "embedded-node")]
impl OAuthBrokerServiceError {
    pub fn forbidden(message: impl Into<String>) -> Self {
        Self {
            kind: BrokerErrorKind::Forbidden,
            message: message.into(),
        }
    }

    pub fn missing(message: impl Into<String>) -> Self {
        Self {
            kind: BrokerErrorKind::Missing,
            message: message.into(),
        }
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self {
            kind: BrokerErrorKind::Internal,
            message: message.into(),
        }
    }
}

pub fn normalize_broker_endpoint(endpoint: &str) -> String {
    let trimmed = endpoint.trim().trim_end_matches('/');
    match url::Url::parse(trimmed) {
        Ok(parsed) => parsed.as_str().trim_end_matches('/').to_owned(),
        Err(_) => trimmed.to_owned(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct BrokerAllowance {
    pub provider: String,
    pub endpoint: String,
    pub account_ref: Option<String>,
    pub is_pool: bool,
}

impl BrokerAllowance {
    pub fn new(
        provider: impl Into<String>,
        endpoint: &str,
        account_ref: Option<String>,
        is_pool: bool,
    ) -> Self {
        Self {
            provider: provider.into(),
            endpoint: normalize_broker_endpoint(endpoint),
            account_ref,
            is_pool,
        }
    }

    fn matches_endpoint(&self, endpoint: &str) -> bool {
        self.endpoint == normalize_broker_endpoint(endpoint)
    }

    fn allows_resolve(&self, provider: &str, endpoint: &str, account_ref: Option<&str>) -> bool {
        self.provider == provider
            && self.matches_endpoint(endpoint)
            && (self.is_pool || self.account_ref.as_deref() == account_ref)
    }

    fn allows_pool(&self, provider: &str, endpoint: &str) -> bool {
        self.provider == provider && self.matches_endpoint(endpoint) && self.is_pool
    }

    #[cfg(feature = "embedded-node")]
    fn allows_credential(&self, credential: &OAuthCredential, endpoint: &str) -> bool {
        self.provider == credential.provider
            && self.matches_endpoint(endpoint)
            && (self.is_pool || self.account_ref.as_deref() == credential.account_ref.as_deref())
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct BrokerConfigFile {
    pub url: String,
    pub token: String,
}

impl fmt::Debug for BrokerConfigFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BrokerConfigFile")
            .field("url", &self.url)
            .field("token", &"[REDACTED]")
            .finish()
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct BrokeredAccount {
    pub credential_id: String,
    pub node_did: String,
    pub provider: String,
    pub access_token: String,
    pub access_token_expires_at: DateTime<Utc>,
    pub account_id: Option<String>,
    pub is_fedramp: bool,
    pub provider_account_key: Option<String>,
}

impl fmt::Debug for BrokeredAccount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BrokeredAccount")
            .field("credential_id", &self.credential_id)
            .field("node_did", &self.node_did)
            .field("provider", &self.provider)
            .field("access_token", &"[REDACTED]")
            .field("access_token_expires_at", &self.access_token_expires_at)
            .field("account_id", &self.account_id)
            .field("is_fedramp", &self.is_fedramp)
            .field("provider_account_key", &self.provider_account_key)
            .finish()
    }
}

#[cfg(feature = "embedded-node")]
impl BrokeredAccount {
    fn from_credential(credential: &OAuthCredential, access_token: String) -> Self {
        Self {
            credential_id: credential.credential_id.clone(),
            node_did: credential.node_did.clone(),
            provider: credential.provider.clone(),
            access_token,
            access_token_expires_at: credential.access_token_expires_at,
            account_id: credential.account_id.clone(),
            is_fedramp: credential.is_fedramp,
            provider_account_key: credential.provider_account_key.clone(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BrokerResolveRequest {
    pub provider: String,
    pub endpoint: String,
    pub account_ref: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BrokerPoolRequest {
    pub provider: String,
    pub endpoint: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct BrokerTokenRequest {
    pub provider: String,
    pub endpoint: String,
    pub credential_id: String,
    #[serde(default)]
    pub rejected_token: Option<String>,
}

impl fmt::Debug for BrokerTokenRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BrokerTokenRequest")
            .field("provider", &self.provider)
            .field("endpoint", &self.endpoint)
            .field("credential_id", &self.credential_id)
            .field(
                "rejected_token",
                &self.rejected_token.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct BrokerTokenResponse {
    pub access_token: String,
    pub access_token_expires_at: DateTime<Utc>,
}

impl fmt::Debug for BrokerTokenResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BrokerTokenResponse")
            .field("access_token", &"[REDACTED]")
            .field("access_token_expires_at", &self.access_token_expires_at)
            .finish()
    }
}

#[derive(Clone)]
pub struct OAuthBrokerClient {
    base_url: String,
    bearer_token: String,
    http: net::http::Client,
}

impl fmt::Debug for OAuthBrokerClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OAuthBrokerClient")
            .field("base_url", &self.base_url)
            .field("bearer_token", &"[REDACTED]")
            .finish()
    }
}

impl OAuthBrokerClient {
    pub fn new(
        base_url: String,
        bearer_token: String,
    ) -> std::result::Result<Self, OAuthBrokerError> {
        let parsed = url::Url::parse(&base_url)
            .map_err(|err| OAuthBrokerError::InvalidConfig(format!("invalid URL: {err}")))?;
        if parsed.scheme() != "http" {
            return Err(OAuthBrokerError::InvalidConfig(
                "URL must use http on loopback".to_owned(),
            ));
        }
        let is_loopback_ip = match parsed.host() {
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            Some(url::Host::Domain(_)) | None => false,
        };
        if !is_loopback_ip {
            return Err(OAuthBrokerError::InvalidConfig(
                "URL must target a loopback IP literal".to_owned(),
            ));
        }
        if bearer_token.trim().is_empty() {
            return Err(OAuthBrokerError::InvalidConfig(
                "bearer token must not be empty".to_owned(),
            ));
        }
        let http = gents_protocol::graphql::http_client_builder()
            .and_then(|builder| {
                builder
                    .no_proxy()
                    .no_redirect()
                    .timeout(BROKER_HTTP_TIMEOUT)
                    .build()
            })
            .map_err(|err| {
                OAuthBrokerError::InvalidConfig(format!("building HTTP client: {err}"))
            })?;
        Ok(Self {
            base_url: base_url.trim_end_matches('/').to_owned(),
            bearer_token,
            http,
        })
    }

    pub fn from_file(path: &Path) -> std::result::Result<Self, OAuthBrokerError> {
        let bytes = std::fs::read(path).map_err(|source| OAuthBrokerError::ReadConfig {
            path: path.to_path_buf(),
            source,
        })?;
        let config: BrokerConfigFile = serde_json::from_slice(&bytes)
            .map_err(|source| OAuthBrokerError::ParseConfig { source })?;
        Self::new(config.url, config.token)
    }

    async fn post_json<Req, Resp>(
        &self,
        path: &str,
        body: &Req,
    ) -> std::result::Result<Resp, OAuthBrokerError>
    where
        Req: Serialize,
        Resp: serde::de::DeserializeOwned,
    {
        let url = format!("{}{path}", self.base_url);
        let response = self
            .http
            .post(&url)
            .header(
                http::header::AUTHORIZATION,
                format!("Bearer {}", self.bearer_token),
            )
            .json(body)
            .send()
            .await
            .map_err(|source| OAuthBrokerError::Transport {
                path: path.to_owned(),
                source,
            })?;
        let status = response.status();
        let text = response
            .text()
            .await
            .map_err(|source| OAuthBrokerError::Transport {
                path: path.to_owned(),
                source,
            })?;
        if !status.is_success() {
            if status == http::StatusCode::UNAUTHORIZED {
                return Err(OAuthBrokerError::Unauthorized {
                    path: path.to_owned(),
                });
            }
            if let Ok(parsed) = serde_json::from_str::<BrokerErrorBody>(&text) {
                return Err(OAuthBrokerError::Rejected {
                    path: path.to_owned(),
                    kind: parsed.kind,
                    message: parsed.message,
                });
            }
            let kind = match status {
                http::StatusCode::FORBIDDEN => BrokerErrorKind::Forbidden,
                http::StatusCode::NOT_FOUND => BrokerErrorKind::Missing,
                http::StatusCode::PRECONDITION_FAILED => BrokerErrorKind::Expired,
                http::StatusCode::SERVICE_UNAVAILABLE => BrokerErrorKind::TransientRefreshFailed,
                _ => BrokerErrorKind::Internal,
            };
            return Err(OAuthBrokerError::Rejected {
                path: path.to_owned(),
                kind,
                message: format!("HTTP {}", status.as_u16()),
            });
        }
        serde_json::from_str(&text).map_err(|source| OAuthBrokerError::Decode {
            path: path.to_owned(),
            source,
        })
    }

    pub async fn resolve_account(
        &self,
        provider: &str,
        endpoint: &str,
        account_ref: Option<&str>,
    ) -> std::result::Result<BrokeredAccount, OAuthBrokerError> {
        self.post_json(
            "/v1/resolve",
            &BrokerResolveRequest {
                provider: provider.to_owned(),
                endpoint: normalize_broker_endpoint(endpoint),
                account_ref: account_ref.map(str::to_owned),
            },
        )
        .await
    }

    pub async fn resolve_pool(
        &self,
        provider: &str,
        endpoint: &str,
    ) -> std::result::Result<Vec<BrokeredAccount>, OAuthBrokerError> {
        self.post_json(
            "/v1/pool",
            &BrokerPoolRequest {
                provider: provider.to_owned(),
                endpoint: normalize_broker_endpoint(endpoint),
            },
        )
        .await
    }

    pub async fn fetch_token(
        &self,
        provider: &str,
        endpoint: &str,
        credential_id: &str,
        rejected_token: Option<&str>,
    ) -> std::result::Result<BrokerTokenResponse, OAuthBrokerError> {
        self.post_json(
            "/v1/token",
            &BrokerTokenRequest {
                provider: provider.to_owned(),
                endpoint: normalize_broker_endpoint(endpoint),
                credential_id: credential_id.to_owned(),
                rejected_token: rejected_token.map(str::to_owned),
            },
        )
        .await
    }

    pub fn bearer_for(
        &self,
        account: &BrokeredAccount,
        endpoint: &str,
    ) -> Arc<BrokeredCredentialBearer> {
        Arc::new(BrokeredCredentialBearer::new(
            self.clone(),
            account,
            normalize_broker_endpoint(endpoint),
        ))
    }
}

#[cfg(feature = "embedded-node")]
#[derive(Default)]
struct NodeOAuthBrokerSlot(std::sync::Mutex<Option<OAuthBrokerClient>>);

#[cfg(feature = "embedded-node")]
pub fn attach_node_oauth_broker(node: &Arc<defra_node::Node>, broker: Option<OAuthBrokerClient>) {
    let slot = gents_store::node_extension::attached_or_default::<NodeOAuthBrokerSlot>(node);
    *slot
        .0
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = broker;
}

#[cfg(feature = "embedded-node")]
pub fn node_oauth_broker(node: &defra_node::Node) -> Option<OAuthBrokerClient> {
    let slot = gents_store::node_extension::attached::<NodeOAuthBrokerSlot>(node)?;
    let broker = slot
        .0
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    broker
}

struct BrokeredCache {
    access_token: String,
    expires_at: DateTime<Utc>,
    rejected_token: Option<String>,
}

pub struct BrokeredCredentialBearer {
    client: OAuthBrokerClient,
    provider: String,
    endpoint: String,
    credential_id: String,
    cache: Mutex<BrokeredCache>,
}

impl BrokeredCredentialBearer {
    pub fn new(client: OAuthBrokerClient, account: &BrokeredAccount, endpoint: String) -> Self {
        Self {
            client,
            provider: account.provider.clone(),
            endpoint,
            credential_id: account.credential_id.clone(),
            cache: Mutex::new(BrokeredCache {
                access_token: account.access_token.clone(),
                expires_at: account.access_token_expires_at,
                rejected_token: None,
            }),
        }
    }
}

impl BearerSource for BrokeredCredentialBearer {
    async fn current_bearer(&self) -> Result<String> {
        let mut guard = self.cache.lock().await;
        if guard.rejected_token.is_none() && token_is_fresh(guard.expires_at) {
            return Ok(guard.access_token.clone());
        }
        let rejected = guard.rejected_token.as_deref();
        let refreshed = self
            .client
            .fetch_token(
                &self.provider,
                &self.endpoint,
                &self.credential_id,
                rejected,
            )
            .await?;
        guard.access_token = refreshed.access_token.clone();
        guard.expires_at = refreshed.access_token_expires_at;
        guard.rejected_token = None;
        Ok(refreshed.access_token)
    }

    async fn invalidate(&self) {
        let mut guard = self.cache.lock().await;
        guard.rejected_token = Some(guard.access_token.clone());
    }

    async fn invalidate_token(&self, rejected_token: &str) {
        let mut guard = self.cache.lock().await;
        if guard.access_token == rejected_token {
            guard.rejected_token = Some(rejected_token.to_owned());
        }
    }
}

pub enum RuntimeBearer {
    #[cfg(feature = "embedded-node")]
    Local(Arc<DbCredentialBearer>),
    Brokered(Arc<BrokeredCredentialBearer>),
}

#[cfg(test)]
impl RuntimeBearer {
    pub(crate) fn shares_backing_with(&self, other: &Self) -> bool {
        match (self, other) {
            #[cfg(feature = "embedded-node")]
            (Self::Local(left), Self::Local(right)) => Arc::ptr_eq(left, right),
            (Self::Brokered(left), Self::Brokered(right)) => Arc::ptr_eq(left, right),
            _ => false,
        }
    }
}

impl BearerSource for RuntimeBearer {
    async fn current_bearer(&self) -> Result<String> {
        match self {
            #[cfg(feature = "embedded-node")]
            Self::Local(bearer) => bearer.current_bearer().await,
            Self::Brokered(bearer) => bearer.current_bearer().await,
        }
    }

    async fn invalidate(&self) {
        match self {
            #[cfg(feature = "embedded-node")]
            Self::Local(bearer) => bearer.invalidate().await,
            Self::Brokered(bearer) => bearer.invalidate().await,
        }
    }

    async fn invalidate_token(&self, rejected_token: &str) {
        match self {
            #[cfg(feature = "embedded-node")]
            Self::Local(bearer) => bearer.invalidate_token(rejected_token).await,
            Self::Brokered(bearer) => bearer.invalidate_token(rejected_token).await,
        }
    }
}

#[cfg(feature = "embedded-node")]
fn provider_refresh_spec(
    provider: &str,
) -> std::result::Result<(OAuthRefreshKind, OAuthProduct), OAuthBrokerServiceError> {
    if provider == crate::auth::claude::CLAUDE_OAUTH_PROVIDER {
        Ok((
            OAuthRefreshKind::Claude,
            crate::auth::claude::CLAUDE_OAUTH_PRODUCT,
        ))
    } else if provider == crate::clients::chatgpt_codex::CHATGPT_CODEX_PROVIDER {
        Ok((OAuthRefreshKind::ChatGpt, CHATGPT_OAUTH_PRODUCT))
    } else if provider == crate::clients::xai_grok::XAI_OAUTH_PROVIDER {
        Ok((OAuthRefreshKind::Xai, XAI_OAUTH_PRODUCT))
    } else if provider == crate::auth::google_refresh::GOOGLE_AI_ULTRA_PROVIDER {
        Ok((
            OAuthRefreshKind::GoogleAiUltra,
            crate::auth::google_refresh::GOOGLE_AI_ULTRA_OAUTH_PRODUCT,
        ))
    } else if provider == crate::claude_gateway_login::CLAUDE_GATEWAY_PROVIDER {
        Ok((
            OAuthRefreshKind::Gateway,
            crate::claude_gateway_login::CLAUDE_GATEWAY_PRODUCT,
        ))
    } else {
        Err(OAuthBrokerServiceError::forbidden(format!(
            "unsupported OAuth broker provider {provider:?}"
        )))
    }
}

#[cfg(feature = "embedded-node")]
fn map_credential_error(error: OAuthCredentialError) -> OAuthBrokerServiceError {
    match error {
        OAuthCredentialError::Auth(auth) => {
            let (kind, message) = match auth.problem {
                OAuthAuthProblem::Missing => (
                    BrokerErrorKind::Missing,
                    "enabled OAuth credential is missing on the launching home",
                ),
                OAuthAuthProblem::Expired => (
                    BrokerErrorKind::Expired,
                    "OAuth credential is expired or revoked on the launching home",
                ),
                OAuthAuthProblem::NotEntitled | OAuthAuthProblem::WrongMode { .. } => (
                    BrokerErrorKind::NotEntitled,
                    "OAuth credential is disabled or not entitled on the launching home",
                ),
                OAuthAuthProblem::Other(_) => (
                    BrokerErrorKind::TransientRefreshFailed,
                    "OAuth token refresh failed transiently on the launching home",
                ),
            };
            tracing::warn!(kind = ?kind, detail = %auth.message, "OAuth broker credential error");
            OAuthBrokerServiceError {
                kind,
                message: message.to_owned(),
            }
        }
        OAuthCredentialError::Other(other) => {
            tracing::warn!(error = %other, "OAuth broker internal credential error");
            OAuthBrokerServiceError::internal("OAuth broker failed to read launching home store")
        }
    }
}

#[cfg(feature = "embedded-node")]
#[derive(Default)]
pub struct BrokerRefreshPool {
    bearers: Mutex<RapidHashMap<String, Arc<DbCredentialBearer>>>,
}

#[cfg(feature = "embedded-node")]
pub struct OAuthBrokerService {
    access: gents_store::config_client::ConfigAccess,
    node_did: String,
    bearers: Arc<BrokerRefreshPool>,
}

#[cfg(feature = "embedded-node")]
impl OAuthBrokerService {
    pub fn new(
        access: gents_store::config_client::ConfigAccess,
        node_did: String,
        bearers: Arc<BrokerRefreshPool>,
    ) -> Self {
        Self {
            access,
            node_did,
            bearers,
        }
    }

    async fn bearer_for(
        &self,
        credential: &OAuthCredential,
    ) -> std::result::Result<Arc<DbCredentialBearer>, OAuthBrokerServiceError> {
        let (refresh_kind, product) = provider_refresh_spec(&credential.provider)?;
        let mut map = self.bearers.bearers.lock().await;
        if let Some(existing) = map.get(&credential.credential_id) {
            let bearer = existing.clone();
            drop(map);
            bearer.adopt_document(credential).await;
            return Ok(bearer);
        }
        // Only refresh directly when this launcher owns the local embedded store.
        // When a daemon serves the launching home, the daemon remains the sole refresher.
        let is_owner = self.access.local_node().is_some();
        let bearer = Arc::new(
            DbCredentialBearer::with_access(
                self.access.clone(),
                &self.node_did,
                &credential.provider,
                &credential.credential_id,
                is_owner,
                refresh_kind,
                product,
            )
            .with_cache_seed(credential.clone()),
        );
        map.insert(credential.credential_id.clone(), bearer.clone());
        Ok(bearer)
    }

    pub async fn resolve_account(
        &self,
        allowed: &[BrokerAllowance],
        req: &BrokerResolveRequest,
    ) -> std::result::Result<BrokeredAccount, OAuthBrokerServiceError> {
        if !allowed.iter().any(|rule| {
            rule.allows_resolve(&req.provider, &req.endpoint, req.account_ref.as_deref())
        }) {
            return Err(OAuthBrokerServiceError::forbidden(
                "OAuth account or destination is not authorized for this eval scope",
            ));
        }
        let credential = resolve_oauth_credential(
            &self.access,
            &self.node_did,
            &req.provider,
            AccountPick::Reference(req.account_ref.as_deref()),
        )
        .await
        .map_err(|error| {
            tracing::warn!(provider = %req.provider, %error, "OAuth broker store read failed");
            OAuthBrokerServiceError::internal("OAuth broker failed to read launching home store")
        })?
        .ok_or_else(|| {
            OAuthBrokerServiceError::missing("no enabled OAuth credential on launching home")
        })?;
        let bearer = self.bearer_for(&credential).await?;
        let (current, token) = bearer
            .current_credential_and_token_for_broker(None)
            .await
            .map_err(map_credential_error)?;
        Ok(BrokeredAccount::from_credential(&current, token))
    }

    pub async fn resolve_pool(
        &self,
        allowed: &[BrokerAllowance],
        req: &BrokerPoolRequest,
    ) -> std::result::Result<Vec<BrokeredAccount>, OAuthBrokerServiceError> {
        if !allowed
            .iter()
            .any(|rule| rule.allows_pool(&req.provider, &req.endpoint))
        {
            return Err(OAuthBrokerServiceError::forbidden(
                "OAuth pool or destination is not authorized for this eval scope",
            ));
        }
        let credentials = resolve_oauth_pool(&self.access, &self.node_did, &req.provider)
            .await
            .map_err(|error| {
                tracing::warn!(provider = %req.provider, %error, "OAuth broker pool read failed");
                OAuthBrokerServiceError::internal(
                    "OAuth broker failed to read launching home store",
                )
            })?;
        if credentials.is_empty() {
            return Err(OAuthBrokerServiceError::missing(
                "no enabled OAuth pool credentials on launching home",
            ));
        }
        let resolved = futures::future::join_all(credentials.iter().map(|credential| async move {
            let bearer = self.bearer_for(credential).await?;
            let (current, token) = bearer
                .current_credential_and_token_for_broker(None)
                .await
                .map_err(map_credential_error)?;
            Ok::<_, OAuthBrokerServiceError>(BrokeredAccount::from_credential(&current, token))
        }))
        .await;
        let mut accounts = Vec::with_capacity(credentials.len());
        let mut first_error = None;
        for (credential, result) in credentials.iter().zip(resolved) {
            match result {
                Ok(account) => accounts.push(account),
                Err(error) => {
                    tracing::warn!(
                        provider = %req.provider,
                        credential_id = %credential.credential_id,
                        kind = ?error.kind,
                        "skipping unavailable OAuth pool account during broker resolution"
                    );
                    first_error.get_or_insert(error);
                }
            }
        }
        if accounts.is_empty() {
            return Err(first_error.unwrap_or_else(|| {
                OAuthBrokerServiceError::missing("no OAuth pool account could be resolved")
            }));
        }
        Ok(accounts)
    }

    pub async fn fetch_token(
        &self,
        allowed: &[BrokerAllowance],
        req: &BrokerTokenRequest,
    ) -> std::result::Result<BrokerTokenResponse, OAuthBrokerServiceError> {
        let existing = {
            let map = self.bearers.bearers.lock().await;
            map.get(&req.credential_id).cloned()
        };
        let (bearer, live) = match existing {
            Some(bearer) => {
                if bearer.provider() != req.provider {
                    return Err(OAuthBrokerServiceError::forbidden(
                        "credential does not belong to requested provider",
                    ));
                }
                let live = bearer
                    .load_enabled_credential()
                    .await
                    .map_err(map_credential_error)?;
                (bearer, live)
            }
            None => {
                let pool = resolve_oauth_pool(&self.access, &self.node_did, &req.provider)
                    .await
                    .map_err(|error| {
                        tracing::warn!(provider = %req.provider, %error, "OAuth broker lookup failed");
                        OAuthBrokerServiceError::internal(
                            "OAuth broker failed to read launching home store",
                        )
                    })?;
                let live = pool
                    .into_iter()
                    .find(|row| row.credential_id == req.credential_id)
                    .ok_or_else(|| {
                        OAuthBrokerServiceError::missing(
                            "enabled OAuth credential is unavailable on launching home",
                        )
                    })?;
                let bearer = self.bearer_for(&live).await?;
                (bearer, live)
            }
        };
        if !allowed
            .iter()
            .any(|rule| rule.allows_credential(&live, &req.endpoint))
        {
            return Err(OAuthBrokerServiceError::forbidden(
                "credential or destination is not authorized for this eval scope",
            ));
        }
        let (current, token) = bearer
            .current_credential_and_token_for_broker(req.rejected_token.as_deref())
            .await
            .map_err(map_credential_error)?;
        Ok(BrokerTokenResponse {
            access_token: token,
            access_token_expires_at: current.access_token_expires_at,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[nuclei::test]
    async fn delayed_invalidation_of_stale_token_does_not_invalidate_rotated_token() {
        let client = OAuthBrokerClient::new("http://127.0.0.1:1".into(), "tok".into()).unwrap();
        let account = BrokeredAccount {
            credential_id: "cred-1".into(),
            node_did: "did:key:node".into(),
            provider: "claude".into(),
            access_token: "token-b".into(),
            access_token_expires_at: Utc::now() + chrono::Duration::hours(1),
            account_id: None,
            is_fedramp: false,
            provider_account_key: None,
        };
        let bearer =
            BrokeredCredentialBearer::new(client, &account, "https://api.anthropic.com".to_owned());
        bearer.invalidate_token("token-a").await;
        assert_eq!(
            bearer.current_bearer().await.unwrap(),
            "token-b",
            "stale 401 for token-a must not invalidate freshly cached token-b"
        );
        bearer.invalidate_token("token-b").await;
        assert!(
            bearer.current_bearer().await.is_err(),
            "401 for current token-b must mark it rejected and hit the broker"
        );
    }

    #[test]
    fn exact_account_ref_matching_never_treats_none_as_wildcard() {
        let default_only =
            BrokerAllowance::new("claude", "https://api.anthropic.com/", None, false);
        assert!(default_only.allows_resolve("claude", "https://api.anthropic.com", None));
        assert!(!default_only.allows_resolve("claude", "https://api.anthropic.com", Some("work")));
        assert!(!default_only.allows_resolve("claude", "https://evil.example", None));
        assert!(!default_only.allows_pool("claude", "https://api.anthropic.com"));
    }
}
