#[cfg(all(test, feature = "embedded-node"))]
use gents_store::node_scope::ContextCalls as _;
use std::future::Future;
#[cfg(feature = "embedded-node")]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(feature = "embedded-node")]
use std::sync::Arc;

use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
#[cfg(feature = "embedded-node")]
use defra_node::Node as EmbeddedNode;
#[cfg(feature = "embedded-node")]
use futures::future::BoxFuture;
#[cfg(feature = "embedded-node")]
use nuclei::sync::Mutex;

use super::*;

const REFRESH_SKEW: Duration = Duration::minutes(5);
#[cfg(feature = "embedded-node")]
const REFRESH_FAILURE_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(60);

pub fn token_is_fresh(expires_at: DateTime<Utc>) -> bool {
    Utc::now() + REFRESH_SKEW < expires_at
}

pub fn apply_refreshed_tokens(credential: &mut OAuthCredential, refreshed: RefreshedTokens) {
    credential.access_token = refreshed.access_token;
    credential.refresh_token = refreshed.refresh_token;
    if refreshed.id_token.is_some() {
        credential.id_token = refreshed.id_token;
    }
    if refreshed.account_id.is_some() {
        credential.account_id = refreshed.account_id;
    }
    if refreshed.plan_type.is_some() {
        credential.chatgpt_plan_type = refreshed.plan_type;
    }
    if refreshed.dpop_nonce.is_some() {
        credential.dpop_nonce = refreshed.dpop_nonce;
    }
    credential.is_fedramp = refreshed.is_fedramp || credential.is_fedramp;
    credential.access_token_expires_at = refreshed.access_token_expires_at;
    credential.last_refresh = Some(Utc::now());
}

#[cfg(feature = "embedded-node")]
fn provider_account_key(kind: OAuthRefreshKind, credential: &OAuthCredential) -> Option<String> {
    match kind {
        OAuthRefreshKind::ChatGpt => crate::auth::chatgpt_refresh::chatgpt_account_key(
            &credential.access_token,
            credential.id_token.as_deref(),
            credential.account_id.as_deref(),
        ),
        OAuthRefreshKind::Xai => crate::auth::xai_login::xai_account_key(&credential.access_token),
        OAuthRefreshKind::GoogleAiUltra => credential.provider_account_key.clone(),
        OAuthRefreshKind::Claude => None,
        OAuthRefreshKind::Gateway => credential.provider_account_key.clone(),
    }
}

/// A node's live bearers by credential id, attached to the node
/// (`node_extension`). Entries are weak: a bearer holds its node, so a strong
/// entry would keep the node alive through its own extension.
#[cfg(feature = "embedded-node")]
#[derive(Default)]
pub(super) struct LiveBearers(
    std::sync::Mutex<rapidhash::RapidHashMap<String, std::sync::Weak<DbCredentialBearer>>>,
);

#[cfg(feature = "embedded-node")]
impl LiveBearers {
    pub(super) fn of(node: &Arc<EmbeddedNode>) -> Arc<Self> {
        gents_store::node_extension::attached_or_default::<Self>(node)
    }

    #[cfg(test)]
    pub(super) fn live(&self, credential_id: &str) -> Option<Arc<DbCredentialBearer>> {
        self.0
            .lock()
            .expect("bearer registry mutex poisoned")
            .get(credential_id)
            .and_then(std::sync::Weak::upgrade)
    }
}

/// The live bearer for this credential on this node, or a new one. Every
/// in-process user of the node's credential (agent clients, usage polls,
/// health probes, model discovery) receives the same bearer, so they share
/// its one refresh and never spend a single-use refresh token twice: the
/// node holds one registry, and its lock is held from the lookup to the
/// insertion. The same id on another node never reuses this node's bearer.
#[cfg(feature = "embedded-node")]
pub fn shared_bearer(
    node: &Arc<EmbeddedNode>,
    credential_id: &str,
    make: impl FnOnce() -> DbCredentialBearer,
) -> Arc<DbCredentialBearer> {
    let bearers = LiveBearers::of(node);
    let mut registry = bearers.0.lock().expect("bearer registry mutex poisoned");
    if let Some(bearer) = registry
        .get(credential_id)
        .and_then(std::sync::Weak::upgrade)
    {
        return bearer;
    }
    registry.retain(|_, bearer| bearer.strong_count() > 0);
    let bearer = Arc::new(make());
    registry.insert(credential_id.to_string(), Arc::downgrade(&bearer));
    bearer
}

pub trait BearerSource: Send + Sync {
    fn current_bearer(&self) -> impl Future<Output = Result<String>> + Send;

    fn invalidate(&self) -> impl Future<Output = ()> + Send {
        async {}
    }

    fn invalidate_token(&self, _rejected_token: &str) -> impl Future<Output = ()> + Send {
        self.invalidate()
    }

    fn is_oauth(&self) -> bool {
        true
    }
}

#[cfg(feature = "embedded-node")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RefreshPersist {
    Written,
    Superseded,
}

#[cfg(feature = "embedded-node")]
async fn persist_client_signed_refresh(
    access: &gents_store::config_client::ConfigAccess,
    credential: &OAuthCredential,
    stored_refresh_token: &str,
    key_filled: bool,
) -> Result<RefreshPersist> {
    let mut patch = rows::credential_input(credential, &[])?;
    if let Some(map) = patch.as_object_mut() {
        map.retain(|name, _| {
            document::REFRESH_FIELDS.contains(&name.as_str())
                || (key_filled && name == "provider_account_key")
        });
    }
    let query = match &credential.doc_id {
        Some(doc_id) => oauth_credential_by_doc_id_query(doc_id),
        None => oauth_credential_by_id_query(&credential.credential_id),
    };
    access
        .transact_signed_conflict_rebuild("oauth_credential.refresh", |txn| {
            let query = &query;
            let patch = &patch;
            Box::pin(async move {
                let response = txn.execute(query).await?;
                let Some(current) = oauth_credentials_from_response(&response)
                    .into_iter()
                    .next()
                    .transpose()?
                else {
                    return Ok(RefreshPersist::Superseded);
                };
                if current.refresh_token != stored_refresh_token {
                    return Ok(RefreshPersist::Superseded);
                }
                let Some(doc_id) = current.doc_id.as_deref() else {
                    return Ok(RefreshPersist::Superseded);
                };
                rows::update_credential_patch_in_txn(txn, doc_id, patch.clone()).await?;
                Ok(RefreshPersist::Written)
            })
        })
        .await
}

/// Bounds each token-endpoint exchange, not the persist that follows it: a hung endpoint must
/// fail refresh instead of stalling callers, while cancelling after a response could lose a
/// rotated refresh token.
#[cfg(feature = "embedded-node")]
const REFRESH_REQUEST_TIMEOUT: std::time::Duration = if cfg!(test) {
    std::time::Duration::from_secs(5)
} else {
    std::time::Duration::from_secs(30)
};

#[cfg(feature = "embedded-node")]
enum BearerAccess {
    Node(Arc<EmbeddedNode>),
    Config(gents_store::config_client::ConfigAccess),
}

#[cfg(feature = "embedded-node")]
pub struct DbCredentialBearer {
    access: BearerAccess,
    node_did: String,
    provider: String,
    credential_id: String,
    http: net::http::Client,
    cache: Mutex<Option<OAuthCredential>>,
    refresh_lock: Mutex<Option<(std::time::Instant, OAuthAuthProblem)>>,
    is_owner: bool,
    force_refresh: AtomicBool,
    refresh_kind: OAuthRefreshKind,
    product: OAuthProduct,
    #[cfg(test)]
    token_url: Option<String>,
}

#[cfg(feature = "embedded-node")]
impl DbCredentialBearer {
    pub fn new(
        node: Arc<EmbeddedNode>,
        node_did: impl Into<String>,
        provider: impl Into<String>,
        credential_id: impl Into<String>,
        is_owner: bool,
        refresh_kind: OAuthRefreshKind,
        product: OAuthProduct,
    ) -> Self {
        Self::from_access(
            BearerAccess::Node(node),
            node_did,
            provider,
            credential_id,
            is_owner,
            refresh_kind,
            product,
        )
    }

    pub(super) fn with_access(
        access: gents_store::config_client::ConfigAccess,
        node_did: impl Into<String>,
        provider: impl Into<String>,
        credential_id: impl Into<String>,
        is_owner: bool,
        refresh_kind: OAuthRefreshKind,
        product: OAuthProduct,
    ) -> Self {
        Self::from_access(
            BearerAccess::Config(access),
            node_did,
            provider,
            credential_id,
            is_owner,
            refresh_kind,
            product,
        )
    }

    fn from_access(
        access: BearerAccess,
        node_did: impl Into<String>,
        provider: impl Into<String>,
        credential_id: impl Into<String>,
        is_owner: bool,
        refresh_kind: OAuthRefreshKind,
        product: OAuthProduct,
    ) -> Self {
        Self {
            access,
            node_did: node_did.into(),
            provider: provider.into(),
            credential_id: credential_id.into(),
            http: gents_protocol::graphql::http_client_builder()
                .and_then(|builder| builder.timeout(REFRESH_REQUEST_TIMEOUT).build())
                .expect("net HTTP client with a timeout builds like Client::new()"),
            cache: Mutex::new(None),
            refresh_lock: Mutex::new(None),
            is_owner,
            force_refresh: AtomicBool::new(false),
            refresh_kind,
            product,
            #[cfg(test)]
            token_url: None,
        }
    }

    pub(super) fn provider(&self) -> &str {
        &self.provider
    }

    pub(super) async fn load_enabled_credential(
        &self,
    ) -> std::result::Result<OAuthCredential, OAuthCredentialError> {
        self.load_credential().await
    }

    fn config_access(&self) -> Result<gents_store::config_client::ConfigAccess> {
        match &self.access {
            BearerAccess::Node(node) => runtime_credential_access(node, &self.node_did),
            BearerAccess::Config(access) => Ok(access.clone()),
        }
    }

    #[must_use]
    pub fn with_cache_seed(mut self, seed: OAuthCredential) -> Self {
        self.cache = Mutex::new(Some(seed));
        self
    }

    /// Refreshes against `url` instead of the provider's token endpoint.
    #[cfg(test)]
    pub(crate) fn with_token_url(mut self, url: impl Into<String>) -> Self {
        self.token_url = Some(url.into());
        self
    }

    #[cfg(test)]
    pub(crate) fn token_url(&self) -> Option<&str> {
        self.token_url.as_deref()
    }

    fn refresh_endpoint(&self, provider_endpoint: impl FnOnce() -> String) -> String {
        #[cfg(test)]
        if let Some(url) = &self.token_url {
            return url.clone();
        }
        provider_endpoint()
    }

    async fn load_credential(&self) -> std::result::Result<OAuthCredential, OAuthCredentialError> {
        let access = self.config_access()?;
        let Some(credential) =
            lookup_oauth_credential_by_id_on(&access, &self.credential_id).await?
        else {
            let label = self.cached().await.map_or_else(
                || self.product.name.to_owned(),
                |cached| effective_account_label(&cached),
            );
            return Err(OAuthCredentialAuthError {
                problem: OAuthAuthProblem::Missing,
                message: format!(
                    "{} {MOVE_OFF_ACCOUNT} Signing in again adds a new account; it does not restore \
                     this one.",
                    account_failure(&self.product, &label, "removed from this node"),
                ),
            }
            .into());
        };
        if !credential.enabled {
            return Err(OAuthCredentialAuthError {
                problem: OAuthAuthProblem::WrongMode {
                    found_mode: "disabled".into(),
                },
                message: format!(
                    "{}\n{}\n{MOVE_OFF_ACCOUNT}",
                    account_failure(
                        &self.product,
                        &effective_account_label(&credential),
                        "disabled"
                    ),
                    classify_oauth_auth_error(
                        &self.product,
                        &self.node_did,
                        &self.provider,
                        &OAuthAuthProblem::WrongMode {
                            found_mode: "disabled".to_string(),
                        },
                    )
                ),
            }
            .into());
        }
        Ok(credential)
    }

    async fn cached(&self) -> Option<OAuthCredential> {
        self.cache.lock().await.clone()
    }

    async fn cache_credential(&self, credential: &OAuthCredential) {
        *self.cache.lock().await = Some(credential.clone());
    }

    pub(crate) async fn adopt_document(&self, stored: &OAuthCredential) {
        let mut cache = self.cache.lock().await;
        if cache
            .as_ref()
            .is_some_and(|cached| cached.doc_id != stored.doc_id)
        {
            *cache = Some(stored.clone());
        }
    }

    /// Persist rotated fields only while the stored refresh token still matches the one read.
    /// A sign-in, removal, or replacement since that read must not be overwritten or revived.
    async fn persist_with_retry(
        &self,
        credential: &OAuthCredential,
        stored_refresh_token: &str,
        key_filled: bool,
    ) -> Result<RefreshPersist> {
        let access = self.config_access()?;
        if matches!(self.access, BearerAccess::Config(_)) {
            return persist_client_signed_refresh(
                &access,
                credential,
                stored_refresh_token,
                key_filled,
            )
            .await;
        }
        let mutation = refresh_update_mutation(credential, stored_refresh_token, key_filled);
        let mut last_error = None;
        let mut delay_ms = 200u64;
        for attempt in 0..3u32 {
            match access.write("oauth_credential.refresh", &mutation).await {
                Ok(response) => {
                    let written = response
                        .get("data")
                        .and_then(|data| data.get("update_OAuthCredential"))
                        .is_some_and(gents_store::graphql::response_has_documents);
                    return Ok(if written {
                        RefreshPersist::Written
                    } else {
                        RefreshPersist::Superseded
                    });
                }
                Err(error) => {
                    last_error = Some(error);
                    if attempt + 1 < 3 {
                        nuclei::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                        delay_ms *= 2;
                    }
                }
            }
        }
        Err(last_error
            .expect("persist_with_retry ran at least one failing attempt")
            .into())
    }

    fn auth_error(
        &self,
        credential: &OAuthCredential,
        problem: &OAuthAuthProblem,
    ) -> OAuthCredentialAuthError {
        let state = match problem {
            OAuthAuthProblem::Expired => "signed out (expired or revoked)",
            OAuthAuthProblem::NotEntitled => "not entitled",
            _ => "unusable",
        };
        OAuthCredentialAuthError {
            problem: problem.clone(),
            message: format!(
                "{}\n{}\n{MOVE_OFF_ACCOUNT}",
                account_failure(&self.product, &effective_account_label(credential), state),
                classify_oauth_auth_error(&self.product, &self.node_did, &self.provider, problem),
            ),
        }
    }

    async fn refresh_tokens(
        &self,
        credential: &OAuthCredential,
    ) -> Result<RefreshedTokens, OAuthAuthProblem> {
        let refresh_token = credential.refresh_token.as_str();
        match self.refresh_kind {
            OAuthRefreshKind::ChatGpt => {
                let endpoint = self.refresh_endpoint(|| {
                    gents_protocol::chatgpt_oauth::token_endpoint(
                        gents_protocol::chatgpt_oauth::DEFAULT_ISSUER,
                    )
                });
                crate::auth::chatgpt_refresh::refresh_chatgpt_token(
                    &endpoint,
                    refresh_token,
                    &self.http,
                )
                .await
            }
            OAuthRefreshKind::Claude => {
                let endpoint = self.refresh_endpoint(|| gents_claude::oauth::TOKEN_URL.to_string());
                crate::auth::claude_refresh::refresh_claude_token(
                    &endpoint,
                    refresh_token,
                    &self.http,
                )
                .await
            }
            OAuthRefreshKind::Xai => {
                let endpoint =
                    self.refresh_endpoint(|| crate::auth::xai_refresh::TOKEN_URL.to_string());
                crate::auth::xai_refresh::refresh_xai_token(&endpoint, refresh_token, &self.http)
                    .await
            }
            OAuthRefreshKind::GoogleAiUltra => {
                let endpoint = self.refresh_endpoint(|| {
                    gents_protocol::google_ai_ultra_oauth::TOKEN_URL.to_string()
                });
                crate::auth::google_refresh::refresh_google_token(
                    &endpoint,
                    None,
                    refresh_token,
                    credential.dpop_key.as_deref(),
                    credential.dpop_nonce.as_deref(),
                    &self.http,
                )
                .await
            }
            OAuthRefreshKind::Gateway => {
                crate::claude_gateway_login::refresh_gateway_token(
                    credential.account_id.as_deref(),
                    refresh_token,
                    &self.http,
                )
                .await
            }
        }
    }
}

#[cfg(feature = "embedded-node")]
impl DbCredentialBearer {
    pub(super) async fn current_credential_and_token_for_broker(
        &self,
        rejected_token: Option<&str>,
    ) -> std::result::Result<(OAuthCredential, String), OAuthCredentialError> {
        let token = self
            .current_bearer_typed_boxed(rejected_token.map(str::to_owned))
            .await?;
        let credential = match self.cached().await {
            Some(cached) => cached,
            None => self.load_credential().await?,
        };
        Ok((credential, token))
    }

    pub(crate) async fn current_bearer_typed(
        &self,
    ) -> std::result::Result<String, OAuthCredentialError> {
        self.current_bearer_typed_boxed(None).await
    }

    #[inline(never)]
    fn current_bearer_typed_boxed(
        &self,
        rejected_token: Option<String>,
    ) -> BoxFuture<'_, std::result::Result<String, OAuthCredentialError>> {
        Box::pin(async move {
            let rejected = rejected_token.as_deref();
            let forced = self.force_refresh.load(Ordering::SeqCst);

            if !forced {
                if let Some(cred) = self.cached().await {
                    if token_is_fresh(cred.access_token_expires_at)
                        && rejected != Some(cred.access_token.as_str())
                    {
                        return Ok(cred.access_token);
                    }
                }
            }

            let mut last_failure = self.refresh_lock.lock().await;

            let forced = self.force_refresh.load(Ordering::SeqCst);

            if !forced {
                if let Some(cred) = self.cached().await {
                    if token_is_fresh(cred.access_token_expires_at)
                        && rejected != Some(cred.access_token.as_str())
                    {
                        return Ok(cred.access_token);
                    }
                }
            }

            let mut credential = match self.cached().await {
                Some(cred) => cred,
                None => {
                    let cred = self.load_credential().await?;
                    self.cache_credential(&cred).await;
                    cred
                }
            };
            if !forced
                && token_is_fresh(credential.access_token_expires_at)
                && rejected != Some(credential.access_token.as_str())
            {
                return Ok(credential.access_token);
            }

            if !self.is_owner {
                let db_credential = self.load_credential().await?;
                self.cache_credential(&db_credential).await;
                self.force_refresh.store(false, Ordering::SeqCst);
                if rejected == Some(db_credential.access_token.as_str())
                    || db_credential.access_token_expires_at <= Utc::now()
                {
                    return Err(OAuthCredentialAuthError {
                        problem: OAuthAuthProblem::Expired,
                        message: format!(
                            "{}; launching home is served by a daemon that has not refreshed \
                             this token; stop the daemon or refresh/re-login on the launching home",
                            account_failure(
                                &self.product,
                                &effective_account_label(&db_credential),
                                "expired or rejected",
                            )
                        ),
                    }
                    .into());
                }
                return Ok(db_credential.access_token);
            }

            let db_credential = self.load_credential().await?;
            let stored_refresh_token = db_credential.refresh_token.clone();
            let db_rotated = db_credential.doc_id != credential.doc_id
                || db_credential.refresh_token != credential.refresh_token
                || db_credential.access_token_expires_at >= credential.access_token_expires_at;
            if db_rotated {
                let rotated_elsewhere = db_credential.refresh_token != credential.refresh_token;
                credential = db_credential;
                if (!forced || rotated_elsewhere)
                    && token_is_fresh(credential.access_token_expires_at)
                    && rejected != Some(credential.access_token.as_str())
                {
                    self.cache_credential(&credential).await;
                    self.force_refresh.store(false, Ordering::SeqCst);
                    return Ok(credential.access_token);
                }
            }

            if let Some((failed_at, problem)) = last_failure.as_ref() {
                if failed_at.elapsed() < REFRESH_FAILURE_COOLDOWN {
                    return Err(self.auth_error(&credential, problem).into());
                }
            }

            let refreshed = match self.refresh_tokens(&credential).await {
                Ok(refreshed) => refreshed,
                Err(problem) => {
                    if let Ok(reloaded) = self.load_credential().await {
                        if reloaded.refresh_token != stored_refresh_token
                            && rejected != Some(reloaded.access_token.as_str())
                        {
                            *last_failure = None;
                            self.cache_credential(&reloaded).await;
                            self.force_refresh.store(false, Ordering::SeqCst);
                            return Ok(reloaded.access_token);
                        }
                    }
                    let error = self.auth_error(&credential, &problem);
                    *last_failure = Some((std::time::Instant::now(), problem));
                    return Err(error.into());
                }
            };
            *last_failure = None;
            apply_refreshed_tokens(&mut credential, refreshed);
            let key_filled = credential.provider_account_key.is_none() && {
                credential.provider_account_key =
                    provider_account_key(self.refresh_kind, &credential);
                credential.provider_account_key.is_some()
            };

            self.cache_credential(&credential).await;
            self.force_refresh.store(false, Ordering::SeqCst);
            match self
                .persist_with_retry(&credential, &stored_refresh_token, key_filled)
                .await
            {
                Ok(RefreshPersist::Written) => {}
                Ok(RefreshPersist::Superseded) => {
                    *self.cache.lock().await = None;
                    tracing::debug!(
                        node_did = %self.node_did,
                        credential_id = %self.credential_id,
                        product = self.product.name,
                        "the stored account changed while its token refreshed; the stored row stands \
                         and this refreshed token is served once"
                    )
                }
                Err(error) => tracing::error!(
                    node_did = %self.node_did,
                    credential_id = %self.credential_id,
                    product = self.product.name,
                    %error,
                    "failed to persist rotated OAuth token to DefraDB after retries; serving \
                     the rotated token from memory. It must be re-persisted before this process exits \
                     or the rotated refresh token will be lost."
                ),
            }
            Ok(credential.access_token)
        })
    }
}

#[cfg(feature = "embedded-node")]
impl BearerSource for DbCredentialBearer {
    async fn current_bearer(&self) -> Result<String> {
        self.current_bearer_typed().await.map_err(Into::into)
    }

    async fn invalidate(&self) {
        self.force_refresh.store(true, Ordering::SeqCst);
    }
}

#[cfg(all(test, feature = "embedded-node"))]
mod native_access_tests {
    use super::*;
    use gents_store::config_client::{ConfigAccess, GraphqlEndpoint, NodePermission};
    use gents_store::identity::NodeIdentity;

    #[nuclei::test]
    async fn runtime_refresh_uses_native_writer_grant() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let user =
            gents_store::identity::KeyIdentity::load_or_create(dir.path().join("user"), None)?;
        let runtime =
            gents_store::identity::KeyIdentity::load_or_create(dir.path().join("runtime"), None)?;
        let agent =
            gents_store::identity::KeyIdentity::load_or_create(dir.path().join("agent"), None)?;
        let sibling =
            gents_store::identity::KeyIdentity::load_or_create(dir.path().join("sibling"), None)?;
        let outsider =
            gents_store::identity::KeyIdentity::load_or_create(dir.path().join("outsider"), None)?;
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?;
        let node = Arc::new(
            EmbeddedNode::builder()
                .with_node_identity_did(runtime.did())
                .with_node_acp_enabled()
                .with_http(defra_node::HttpConfig::with_listener(listener)?)
                .with_storage_backend(defra_node::StorageBackend::Regolith)
                .data_path(dir.path().join("node"))
                .build()
                .await?,
        );
        node.add_dac_policy_with_counter_as(
            &defra_core::RequestContext::default().with_identity(Some(runtime.did().to_owned())),
            gents_protocol::schemas::AGENT_OWNERSHIP_POLICY,
            0,
        )
        .await?;
        node.add_collection(
            &gents_protocol::schemas::HomePolicyIds::node_store()
                .render(gents_protocol::schemas::NODE),
        )
        .await?;
        node.add_collection(
            &gents_protocol::schemas::HomePolicyIds::node_store()
                .render(gents_protocol::schemas::AGENT),
        )
        .await?;
        node.add_collection(
            &gents_protocol::schemas::HomePolicyIds::node_store()
                .render(gents_protocol::schemas::OAUTH_CREDENTIAL),
        )
        .await?;
        let access = |actor: &gents_store::identity::KeyIdentity| -> anyhow::Result<ConfigAccess> {
            Ok(ConfigAccess::Graphql(
                GraphqlEndpoint::as_principal(
                    format!("http://{address}/api/v0/graphql"),
                    actor.did(),
                )
                .with_client_signing_capability(actor.client_signing_capability()?)?,
            ))
        };
        let user_access = access(&user)?;
        let runtime_access =
            ConfigAccess::local_as(node.clone(), identity::Did::new(runtime.did())?);
        for actor in [&user, &agent, &sibling, &outsider] {
            for permission in [
                NodePermission::CollectionGet,
                NodePermission::DocumentRead,
                NodePermission::DocumentUpdate,
                NodePermission::DacRelationAdd,
            ] {
                runtime_access
                    .grant_node_permission(&identity::Did::new(actor.did())?, permission)
                    .await?;
            }
        }
        // The User changes relationships over the public route, which requires
        // `get-collection` as production Users hold it (`GrantSets.operatorUser`).
        for permission in [
            NodePermission::DacRelationDelete,
            NodePermission::CollectionGet,
        ] {
            runtime_access
                .grant_node_permission(&identity::Did::new(user.did())?, permission)
                .await?;
        }
        let parent = user_access
            .write(
                "test.refresh.node",
                &format!(
                    r#"mutation {{ create_Node(input: {{node_did: "{}"}}) {{_docID}} }}"#,
                    gents_store::graphql::escape_graphql_string(runtime.did()),
                ),
            )
            .await?;
        let parent = gents_protocol::graphql::extract_mutation_doc_id(&parent, "Node")?;
        user_access
            .add_actor_relationship(
                "Node",
                &parent,
                "runtime_reader",
                &identity::Did::new(runtime.did())?,
            )
            .await?;
        let mut credential = OAuthCredential {
            doc_id: None,
            credential_id: "test-refresh".into(),
            node_did: runtime.did().into(),
            provider: crate::auth::claude::CLAUDE_OAUTH_PROVIDER.into(),
            access_token: "before".into(),
            refresh_token: "before-refresh".into(),
            id_token: None,
            account_id: None,
            chatgpt_plan_type: None,
            is_fedramp: false,
            access_token_expires_at: Utc::now(),
            last_refresh: None,
            enabled: true,
            account_ref: None,
            connected_at: None,
            provider_account_key: None,
            label: None,
            dpop_key: None,
            dpop_nonce: None,
        };
        let doc = upsert_oauth_credential_on(&user_access, &credential).await?;
        assert_eq!(
            upsert_oauth_credential_on(&user_access, &credential).await?,
            doc
        );
        let signed_in = crate::auth::credential::store_sign_in(
            &user_access,
            credential.clone(),
            Some("primary"),
        )
        .await?;
        assert_eq!(signed_in.doc_id, doc);
        crate::auth::credential::set_account_enabled(
            &user_access,
            runtime.did(),
            &credential.credential_id,
            false,
        )
        .await?;
        crate::auth::credential::set_account_enabled(
            &user_access,
            runtime.did(),
            &credential.credential_id,
            true,
        )
        .await?;
        crate::auth::credential::set_account_label(
            &user_access,
            runtime.did(),
            &credential.credential_id,
            "renamed",
        )
        .await?;
        let configured = user_access
            .execute("{ OAuthCredential { _docID label enabled } }")
            .await?;
        assert_eq!(configured["data"]["OAuthCredential"][0]["label"], "renamed");
        assert_eq!(configured["data"]["OAuthCredential"][0]["enabled"], true);
        credential.doc_id = Some(doc.clone());
        credential.access_token = "after".into();
        credential.refresh_token = "after-refresh".into();
        let bearer = DbCredentialBearer::new(
            node.clone(),
            runtime.did(),
            crate::auth::claude::CLAUDE_OAUTH_PROVIDER,
            "test-refresh",
            true,
            OAuthRefreshKind::Claude,
            crate::auth::claude::CLAUDE_OAUTH_PRODUCT,
        );
        assert!(matches!(
            bearer
                .persist_with_retry(&credential, "before-refresh", false)
                .await?,
            RefreshPersist::Written
        ));
        let query = "{ OAuthCredential { access_token refresh_token } }";
        for actor in [&agent, &sibling, &outsider] {
            let visible = access(actor)?.execute(query).await?;
            assert!(gents_protocol::graphql::graphql_rows_from_response(
                &visible,
                "OAuthCredential"
            )
            .is_empty());
        }
        let denied = access(&outsider)?.write("test.oauth.denied", &format!(
            r#"mutation {{ update_OAuthCredential(filter: {{_docID: {{_eq: "{}"}}}}, input: {{access_token: "stolen"}}) {{_docID}} }}"#,
            gents_store::graphql::escape_graphql_string(&doc),
        )).await;
        assert!(
            denied.is_err()
                || denied
                    .ok()
                    .and_then(|value| gents_protocol::graphql::extract_mutation_doc_id(
                        &value,
                        "OAuthCredential"
                    )
                    .ok())
                    .is_none()
        );
        let stored = user_access.execute(query).await?;
        assert_eq!(
            stored["data"]["OAuthCredential"][0]["refresh_token"],
            "after-refresh"
        );
        user_access
            .delete_actor_relationship(
                "OAuthCredential",
                &doc,
                "runtime_writer",
                &identity::Did::new(runtime.did())?,
            )
            .await?;
        credential.access_token = "revoked".into();
        credential.refresh_token = "revoked-refresh".into();
        let result = bearer
            .persist_with_retry(&credential, "after-refresh", false)
            .await;
        assert!(!matches!(result, Ok(RefreshPersist::Written)));
        let stored = user_access.execute(query).await?;
        assert_eq!(
            stored["data"]["OAuthCredential"][0]["refresh_token"],
            "after-refresh"
        );
        drop(bearer);
        drop(user_access);
        drop(runtime_access);
        node.shutdown().await?;
        drop(node);
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?;
        let restarted = Arc::new(
            EmbeddedNode::builder()
                .with_node_identity_did(runtime.did())
                .with_node_acp_enabled()
                .with_http(defra_node::HttpConfig::with_listener(listener)?)
                .with_storage_backend(defra_node::StorageBackend::Regolith)
                .data_path(dir.path().join("node"))
                .build()
                .await?,
        );
        let user_access = ConfigAccess::Graphql(
            GraphqlEndpoint::as_principal(format!("http://{address}/api/v0/graphql"), user.did())
                .with_client_signing_capability(user.client_signing_capability()?)?,
        );
        assert_eq!(
            user_access.execute(query).await?["data"]["OAuthCredential"][0]["refresh_token"],
            "after-refresh"
        );
        let bearer = DbCredentialBearer::new(
            restarted.clone(),
            runtime.did(),
            crate::auth::claude::CLAUDE_OAUTH_PROVIDER,
            "test-refresh",
            true,
            OAuthRefreshKind::Claude,
            crate::auth::claude::CLAUDE_OAUTH_PRODUCT,
        );
        assert!(!matches!(
            bearer
                .persist_with_retry(&credential, "after-refresh", false)
                .await,
            Ok(RefreshPersist::Written)
        ));
        restarted.shutdown().await?;
        Ok(())
    }

    #[nuclei::test]
    async fn broker_rejected_token_deduplicates_refresh_and_non_owner_reloads_without_refreshing(
    ) -> Result<()> {
        let home = gents_documents::test_support::SignedHome::start(
            "broker-refresh-dedup",
            gents_store::node_extension::Extensions::none(),
        )
        .await;
        let access = home.user_access.clone();
        let node_did = home.node_identity.did().to_owned();
        let credential = OAuthCredential {
            doc_id: None,
            credential_id: "claude:dedup".into(),
            node_did: node_did.clone(),
            provider: crate::auth::claude::CLAUDE_OAUTH_PROVIDER.into(),
            access_token: "access-v1".into(),
            refresh_token: "refresh-v1".into(),
            id_token: None,
            account_id: None,
            chatgpt_plan_type: None,
            is_fedramp: false,
            access_token_expires_at: Utc::now() + Duration::hours(4),
            last_refresh: None,
            enabled: true,
            account_ref: None,
            connected_at: Some(Utc::now()),
            provider_account_key: None,
            label: None,
            dpop_key: None,
            dpop_nonce: None,
        };
        upsert_oauth_credential_on(&access, &credential).await?;

        let (token_url, handle) = crate::auth::credential::test_support::one_shot_token_server(
            200,
            r#"{"access_token":"access-v2","refresh_token":"refresh-v2","expires_in":28800}"#,
        )
        .await;
        let owner_bearer = DbCredentialBearer::with_access(
            access.clone(),
            &node_did,
            crate::auth::claude::CLAUDE_OAUTH_PROVIDER,
            "claude:dedup",
            true,
            OAuthRefreshKind::Claude,
            crate::auth::claude::CLAUDE_OAUTH_PRODUCT,
        )
        .with_cache_seed(credential.clone())
        .with_token_url(token_url);

        let (_, first) = owner_bearer
            .current_credential_and_token_for_broker(Some("access-v1"))
            .await?;
        assert_eq!(first, "access-v2");
        let _ = handle.join().await.expect("token server received one call");

        let (_, second) = owner_bearer
            .current_credential_and_token_for_broker(Some("access-v1"))
            .await?;
        assert_eq!(
            second, "access-v2",
            "second caller reporting the same rejected token must reuse the already-refreshed token"
        );

        let non_owner = DbCredentialBearer::with_access(
            access.clone(),
            &node_did,
            crate::auth::claude::CLAUDE_OAUTH_PROVIDER,
            "claude:dedup",
            false,
            OAuthRefreshKind::Claude,
            crate::auth::claude::CLAUDE_OAUTH_PRODUCT,
        )
        .with_cache_seed(credential.clone())
        .with_token_url("http://127.0.0.1:1/unreachable-refresh");

        let (_, reloaded) = non_owner
            .current_credential_and_token_for_broker(Some("access-v1"))
            .await?;
        assert_eq!(
            reloaded, "access-v2",
            "non-owner bearer must reload the persisted token instead of hitting the refresh endpoint"
        );

        let still_rejected = non_owner
            .current_credential_and_token_for_broker(Some("access-v2"))
            .await
            .unwrap_err();
        assert!(
            matches!(
                still_rejected,
                OAuthCredentialError::Auth(OAuthCredentialAuthError {
                    problem: OAuthAuthProblem::Expired,
                    ..
                })
            ),
            "non-owner must fail closed when DB still holds the rejected token: {still_rejected:#}"
        );

        let expired_cred = OAuthCredential {
            credential_id: "claude:expired-non-owner".into(),
            access_token: "access-expired".into(),
            access_token_expires_at: Utc::now() - Duration::minutes(1),
            ..credential
        };
        upsert_oauth_credential_on(&access, &expired_cred).await?;
        let non_owner_expired = DbCredentialBearer::with_access(
            access,
            &node_did,
            crate::auth::claude::CLAUDE_OAUTH_PROVIDER,
            "claude:expired-non-owner",
            false,
            OAuthRefreshKind::Claude,
            crate::auth::claude::CLAUDE_OAUTH_PRODUCT,
        )
        .with_cache_seed(expired_cred);
        let expired_err = non_owner_expired
            .current_credential_and_token_for_broker(None)
            .await
            .unwrap_err();
        assert!(
            matches!(
                expired_err,
                OAuthCredentialError::Auth(OAuthCredentialAuthError {
                    problem: OAuthAuthProblem::Expired,
                    ..
                })
            ),
            "non-owner must fail closed when reloaded DB token is expired: {expired_err:#}"
        );
        Ok(())
    }
}
