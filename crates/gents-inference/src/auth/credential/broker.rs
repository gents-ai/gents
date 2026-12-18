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
    resolve_oauth_credential, resolve_oauth_pool, AccountPick, DbCredentialBearer, OAuthCredential,
    OAuthCredentialError, OAuthProduct, OAuthRefreshKind, CHATGPT_OAUTH_PRODUCT, XAI_OAUTH_PRODUCT,
};
use super::{token_is_fresh, BearerSource};

const BROKER_HTTP_TIMEOUT: Duration = Duration::from_secs(45);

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
    #[error("OAuth broker {path} refused out-of-scope credential request: {detail}")]
    Forbidden { path: String, detail: String },
    #[error("OAuth broker {path} has no available credential: {detail}")]
    CredentialsUnavailable { path: String, detail: String },
    #[error("OAuth broker {path} returned HTTP {status}: {detail}")]
    ServerError {
        path: String,
        status: u16,
        detail: String,
    },
    #[error("decoding OAuth broker response from {path}: {source}")]
    Decode {
        path: String,
        #[source]
        source: serde_json::Error,
    },
}

impl OAuthBrokerError {
    pub fn in_chain(error: &anyhow::Error) -> Option<&Self> {
        gents_protocol::error_chain::find_map_source(error.as_ref(), |err| {
            err.downcast_ref::<Self>()
        })
    }
}

#[cfg(feature = "embedded-node")]
#[derive(Debug, thiserror::Error)]
pub enum OAuthBrokerServiceError {
    #[error("{0}")]
    Forbidden(String),
    #[error("{0}")]
    CredentialsUnavailable(String),
    #[error(fmt = gents_protocol::error_chain::held)]
    Internal(#[from] anyhow::Error),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrokerAllowance {
    pub provider: String,
    pub account_ref: Option<String>,
    pub is_pool: bool,
}

impl BrokerAllowance {
    fn allows_resolve(&self, provider: &str, account_ref: Option<&str>) -> bool {
        self.provider == provider && (self.is_pool || self.account_ref.as_deref() == account_ref)
    }

    fn allows_pool(&self, provider: &str) -> bool {
        self.provider == provider && self.is_pool
    }

    #[cfg(feature = "embedded-node")]
    fn allows_credential(&self, credential: &OAuthCredential) -> bool {
        self.provider == credential.provider
            && (self.is_pool
                || self.account_ref.is_none()
                || self.account_ref.as_deref() == credential.account_ref.as_deref()
                || self.account_ref.as_deref() == Some(credential.credential_id.as_str()))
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
    pub account_ref: Option<String>,
    pub provider_account_key: Option<String>,
    pub label: Option<String>,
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
            .field("account_ref", &self.account_ref)
            .field("provider_account_key", &self.provider_account_key)
            .field("label", &self.label)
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
            account_ref: credential.account_ref.clone(),
            provider_account_key: credential.provider_account_key.clone(),
            label: credential.label.clone(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BrokerResolveRequest {
    pub provider: String,
    pub account_ref: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BrokerPoolRequest {
    pub provider: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct BrokerTokenRequest {
    pub provider: String,
    pub credential_id: String,
    pub force_refresh: bool,
    #[serde(default)]
    pub rejected_token: Option<String>,
}

impl fmt::Debug for BrokerTokenRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BrokerTokenRequest")
            .field("provider", &self.provider)
            .field("credential_id", &self.credential_id)
            .field("force_refresh", &self.force_refresh)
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
            let detail = text.trim().to_owned();
            return Err(match status {
                http::StatusCode::UNAUTHORIZED => OAuthBrokerError::Unauthorized {
                    path: path.to_owned(),
                },
                http::StatusCode::FORBIDDEN => OAuthBrokerError::Forbidden {
                    path: path.to_owned(),
                    detail,
                },
                http::StatusCode::NOT_FOUND | http::StatusCode::PRECONDITION_FAILED => {
                    OAuthBrokerError::CredentialsUnavailable {
                        path: path.to_owned(),
                        detail,
                    }
                }
                _ => OAuthBrokerError::ServerError {
                    path: path.to_owned(),
                    status: status.as_u16(),
                    detail,
                },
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
        account_ref: Option<&str>,
    ) -> std::result::Result<BrokeredAccount, OAuthBrokerError> {
        self.post_json(
            "/v1/resolve",
            &BrokerResolveRequest {
                provider: provider.to_owned(),
                account_ref: account_ref.map(str::to_owned),
            },
        )
        .await
    }

    pub async fn resolve_pool(
        &self,
        provider: &str,
    ) -> std::result::Result<Vec<BrokeredAccount>, OAuthBrokerError> {
        self.post_json(
            "/v1/pool",
            &BrokerPoolRequest {
                provider: provider.to_owned(),
            },
        )
        .await
    }

    pub async fn fetch_token(
        &self,
        provider: &str,
        credential_id: &str,
        force_refresh: bool,
        rejected_token: Option<&str>,
    ) -> std::result::Result<BrokerTokenResponse, OAuthBrokerError> {
        self.post_json(
            "/v1/token",
            &BrokerTokenRequest {
                provider: provider.to_owned(),
                credential_id: credential_id.to_owned(),
                force_refresh,
                rejected_token: rejected_token.map(str::to_owned),
            },
        )
        .await
    }

    pub fn bearer_for(&self, account: &BrokeredAccount) -> Arc<BrokeredCredentialBearer> {
        Arc::new(BrokeredCredentialBearer::new(self.clone(), account))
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
    credential_id: String,
    cache: Mutex<BrokeredCache>,
}

impl BrokeredCredentialBearer {
    pub fn new(client: OAuthBrokerClient, account: &BrokeredAccount) -> Self {
        Self {
            client,
            provider: account.provider.clone(),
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
            .fetch_token(&self.provider, &self.credential_id, false, rejected)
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
    } else if provider == crate::claude_gateway_login::CLAUDE_GATEWAY_PROVIDER {
        Ok((
            OAuthRefreshKind::Gateway,
            crate::claude_gateway_login::CLAUDE_GATEWAY_PRODUCT,
        ))
    } else {
        Err(OAuthBrokerServiceError::Forbidden(format!(
            "unsupported OAuth broker provider {provider:?}"
        )))
    }
}

#[cfg(feature = "embedded-node")]
fn map_credential_error(error: OAuthCredentialError) -> OAuthBrokerServiceError {
    match error {
        OAuthCredentialError::Auth(auth) => {
            OAuthBrokerServiceError::CredentialsUnavailable(auth.to_string())
        }
        OAuthCredentialError::Other(other) => OAuthBrokerServiceError::Internal(other),
    }
}

#[cfg(feature = "embedded-node")]
pub struct OAuthBrokerService {
    access: gents_store::config_client::ConfigAccess,
    node_did: String,
    allowed: Vec<BrokerAllowance>,
    bearers: Mutex<RapidHashMap<String, Arc<DbCredentialBearer>>>,
}

#[cfg(feature = "embedded-node")]
impl OAuthBrokerService {
    pub fn new(
        access: gents_store::config_client::ConfigAccess,
        node_did: String,
        allowed: Vec<BrokerAllowance>,
    ) -> Self {
        Self {
            access,
            node_did,
            allowed,
            bearers: Mutex::new(RapidHashMap::default()),
        }
    }

    async fn bearer_for(
        &self,
        credential: &OAuthCredential,
    ) -> std::result::Result<Arc<DbCredentialBearer>, OAuthBrokerServiceError> {
        let (refresh_kind, product) = provider_refresh_spec(&credential.provider)?;
        let mut map = self.bearers.lock().await;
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
        req: &BrokerResolveRequest,
    ) -> std::result::Result<BrokeredAccount, OAuthBrokerServiceError> {
        if !self
            .allowed
            .iter()
            .any(|rule| rule.allows_resolve(&req.provider, req.account_ref.as_deref()))
        {
            return Err(OAuthBrokerServiceError::Forbidden(format!(
                "provider {:?} account_ref {:?} is not authorized for this eval run",
                req.provider, req.account_ref
            )));
        }
        let credential = resolve_oauth_credential(
            &self.access,
            &self.node_did,
            &req.provider,
            AccountPick::Reference(req.account_ref.as_deref()),
        )
        .await?
        .ok_or_else(|| {
            OAuthBrokerServiceError::CredentialsUnavailable(format!(
                "no enabled OAuth credential for provider {} on launching node {}",
                req.provider, self.node_did
            ))
        })?;
        let bearer = self.bearer_for(&credential).await?;
        let (current, token) = bearer
            .current_credential_and_token_for_broker(None, false)
            .await
            .map_err(map_credential_error)?;
        Ok(BrokeredAccount::from_credential(&current, token))
    }

    pub async fn resolve_pool(
        &self,
        req: &BrokerPoolRequest,
    ) -> std::result::Result<Vec<BrokeredAccount>, OAuthBrokerServiceError> {
        if !self
            .allowed
            .iter()
            .any(|rule| rule.allows_pool(&req.provider))
        {
            return Err(OAuthBrokerServiceError::Forbidden(format!(
                "provider {:?} pool is not authorized for this eval run",
                req.provider
            )));
        }
        let credentials = resolve_oauth_pool(&self.access, &self.node_did, &req.provider).await?;
        if credentials.is_empty() {
            return Err(OAuthBrokerServiceError::CredentialsUnavailable(format!(
                "no enabled OAuth credentials for provider {} on launching node {}",
                req.provider, self.node_did
            )));
        }
        let mut accounts = Vec::with_capacity(credentials.len());
        let mut first_error = None;
        for credential in &credentials {
            match self.bearer_for(credential).await {
                Ok(bearer) => match bearer
                    .current_credential_and_token_for_broker(None, false)
                    .await
                    .map_err(map_credential_error)
                {
                    Ok((current, token)) => {
                        accounts.push(BrokeredAccount::from_credential(&current, token));
                    }
                    Err(error) => {
                        tracing::warn!(
                            provider = %req.provider,
                            credential_id = %credential.credential_id,
                            %error,
                            "skipping unavailable OAuth pool account during broker resolution"
                        );
                        first_error.get_or_insert(error);
                    }
                },
                Err(error) => {
                    tracing::warn!(
                        provider = %req.provider,
                        credential_id = %credential.credential_id,
                        %error,
                        "skipping unsupported OAuth pool account during broker resolution"
                    );
                    first_error.get_or_insert(error);
                }
            }
        }
        if accounts.is_empty() {
            return Err(first_error.unwrap_or_else(|| {
                OAuthBrokerServiceError::CredentialsUnavailable(format!(
                    "no OAuth account could be resolved for {}",
                    req.provider
                ))
            }));
        }
        Ok(accounts)
    }

    pub async fn fetch_token(
        &self,
        req: &BrokerTokenRequest,
    ) -> std::result::Result<BrokerTokenResponse, OAuthBrokerServiceError> {
        let existing = {
            let map = self.bearers.lock().await;
            map.get(&req.credential_id).cloned()
        };
        let bearer = match existing {
            Some(bearer) => {
                if bearer.provider() != req.provider {
                    return Err(OAuthBrokerServiceError::Forbidden(format!(
                        "credential {} does not belong to provider {:?}",
                        req.credential_id, req.provider
                    )));
                }
                let live = bearer
                    .load_enabled_credential()
                    .await
                    .map_err(map_credential_error)?;
                if !self
                    .allowed
                    .iter()
                    .any(|rule| rule.allows_credential(&live))
                {
                    return Err(OAuthBrokerServiceError::Forbidden(format!(
                        "credential {} is not authorized for this eval run",
                        req.credential_id
                    )));
                }
                bearer
            }
            None => {
                let pool = resolve_oauth_pool(&self.access, &self.node_did, &req.provider).await?;
                let credential = pool
                    .into_iter()
                    .find(|row| row.credential_id == req.credential_id)
                    .ok_or_else(|| {
                        OAuthBrokerServiceError::CredentialsUnavailable(format!(
                            "enabled OAuth credential {} for provider {} is unavailable",
                            req.credential_id, req.provider
                        ))
                    })?;
                if !self
                    .allowed
                    .iter()
                    .any(|rule| rule.allows_credential(&credential))
                {
                    return Err(OAuthBrokerServiceError::Forbidden(format!(
                        "credential {} is not authorized for this eval run",
                        req.credential_id
                    )));
                }
                self.bearer_for(&credential).await?
            }
        };
        let (current, token) = bearer
            .current_credential_and_token_for_broker(
                req.rejected_token.as_deref(),
                req.force_refresh,
            )
            .await
            .map_err(map_credential_error)?;
        Ok(BrokerTokenResponse {
            access_token: token,
            access_token_expires_at: current.access_token_expires_at,
        })
    }
}
