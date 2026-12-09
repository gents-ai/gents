use rapidhash::RapidHashSet;
use std::fmt;
use std::sync::Arc;

use anyhow::Result;
use defra_node::Node as EmbeddedNode;
use futures::StreamExt;
use gents_loop::provider::completion::CompletionRequest;
use gents_loop::provider::completion::StreamEnd;
use gents_loop::provider::error::CompletionError;
use gents_loop::provider::streaming::ModelStream;
use gents_loop::provider::streaming::RawStreamingChoice;
use gents_loop::provider::{ProviderClient, ProviderModel};
use net::http::StatusCode;

use chrono::DateTime;
use gents_claude::metadata::device_id;
use gents_claude::rotation::{tier, Family, Tier};
use gents_loop::claude_messages_body::{ClaudeAccountContext, SESSION_KEY_PARAM};
use gents_loop::provider_call::ProviderCall;
use gents_loop::provider_limit::{mark_account_rotated, ProviderLimitHeaders};

use crate::auth::claude::{CLAUDE_OAUTH_PRODUCT, CLAUDE_OAUTH_PROVIDER};
use crate::auth::credential::{
    node_oauth_broker, BearerSource, BrokeredAccount, OAuthBrokerClient, OAuthCredential,
    OAuthRefreshKind, RuntimeBearer,
};
use crate::backends::provider::BackendProviderOauthExt;
use crate::clients::claude_messages::{
    non_success_message, open_messages_at, ClaudeRoute, MessagesAccount, MESSAGES_URI,
};
use crate::usage_observation::now_unix_secs;
use crate::usage_observation::{RotationFeed, UsageAccount, UsageCache, UsageReporter};

pub const DEFAULT_BACKEND_ENDPOINT: &str = "claude-cli://subscription";
pub const DEFAULT_MODEL_ID: &str = "claude-opus-5-5";

pub fn default_backend_endpoint() -> &'static str {
    DEFAULT_BACKEND_ENDPOINT
}

pub fn default_model_name() -> &'static str {
    DEFAULT_MODEL_ID
}

/// Who an account is to Anthropic: the install id, the account UUID and the credential kind
/// that Claude Code puts into a request's metadata, betas and cache lifetime.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AccountIdentity {
    device_id: String,
    account_uuid: String,
    api_key: bool,
    subscriber: bool,
}

impl AccountIdentity {
    /// A subscription sign-in: the install id derives from the node and the credential, and
    /// the account UUID is the account part of the credential's `organization:account` key.
    pub(crate) fn of_credential(credential: &OAuthCredential) -> Self {
        Self::of_subscription(
            &credential.node_did,
            &credential.credential_id,
            credential.provider_account_key.as_deref(),
        )
    }

    pub(crate) fn of_brokered(account: &BrokeredAccount) -> Self {
        Self::of_subscription(
            &account.node_did,
            &account.credential_id,
            account.provider_account_key.as_deref(),
        )
    }

    fn of_subscription(
        node_did: &str,
        credential_id: &str,
        provider_account_key: Option<&str>,
    ) -> Self {
        Self {
            device_id: device_id(format!("{node_did}\n{credential_id}").as_bytes()),
            account_uuid: provider_account_key
                .and_then(|key| key.split_once(':'))
                .map(|(_, account)| account.to_owned())
                .unwrap_or_default(),
            api_key: false,
            subscriber: true,
        }
    }

    /// An API key: one install id per node, no account UUID.
    pub(crate) fn of_api_key(node_did: &str) -> Self {
        Self {
            device_id: device_id(format!("{node_did}\napi-key").as_bytes()),
            account_uuid: String::new(),
            api_key: true,
            subscriber: false,
        }
    }

    /// A Claude platform backend: one install id per node and backend, no account UUID and
    /// no subscription.
    pub(crate) fn of_platform(node_did: &str, backend_id: &str) -> Self {
        Self {
            device_id: device_id(format!("{node_did}\n{backend_id}\nclaude-platform").as_bytes()),
            account_uuid: String::new(),
            api_key: false,
            subscriber: false,
        }
    }

    pub(crate) fn context(&self, using_overage: bool) -> ClaudeAccountContext {
        ClaudeAccountContext {
            device_id: self.device_id.clone(),
            account_uuid: self.account_uuid.clone(),
            subscriber: self.subscriber,
            using_overage,
            api_key: self.api_key,
        }
    }
}

/// One Claude account a client can send with: its `OAuthCredential` id, bearer and usage reporter.
pub(crate) struct ClaudeAccount<S>
where
    S: BearerSource,
{
    pub(crate) credential_id: String,
    pub(crate) bearer: Arc<S>,
    pub(crate) usage: Option<Arc<UsageReporter>>,
    pub(crate) identity: AccountIdentity,
}

/// Rotation over a pool backend's accounts, shared through the runtime's usage cache.
#[derive(Clone)]
pub(crate) struct Rotation {
    pub(crate) policy: gents_claude::rotation::Policy,
    pub(crate) cache: Arc<UsageCache>,
    pub(crate) credential_ids: Arc<[String]>,
}

pub struct ClaudeSubscriptionClient<S = RuntimeBearer>
where
    S: BearerSource,
{
    /// Never empty.
    pub(crate) accounts: Arc<[ClaudeAccount<S>]>,
    /// `None` is a single account with no rotation.
    pub(crate) rotation: Option<Rotation>,
    /// Where the requests go; the first-party API unless the backend is a Claude platform.
    pub(crate) route: ClaudeRoute,
}

impl<S> ClaudeSubscriptionClient<S>
where
    S: BearerSource,
{
    pub fn account_count(&self) -> usize {
        self.accounts.len()
    }
}

impl<S> Clone for ClaudeSubscriptionClient<S>
where
    S: BearerSource,
{
    fn clone(&self) -> Self {
        Self {
            accounts: self.accounts.clone(),
            rotation: self.rotation.clone(),
            route: self.route.clone(),
        }
    }
}

impl<S> fmt::Debug for ClaudeSubscriptionClient<S>
where
    S: BearerSource,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClaudeSubscriptionClient")
            .finish_non_exhaustive()
    }
}

impl ClaudeSubscriptionClient<RuntimeBearer> {
    pub async fn build(
        cache: Arc<UsageCache>,
        node: Arc<EmbeddedNode>,
        node_did: &str,
        account_ref: Option<&str>,
    ) -> Result<Self> {
        let canonical_endpoint =
            crate::backends::provider::BackendProviderKind::ClaudeCliSubscription
                .canonical_oauth_endpoint("");
        let resolved = crate::auth::http::resolve_runtime_oauth_bearer(
            &node,
            node_did,
            CLAUDE_OAUTH_PROVIDER,
            &canonical_endpoint,
            OAuthRefreshKind::Claude,
            CLAUDE_OAUTH_PRODUCT,
            account_ref,
        )
        .await?;
        let identity = AccountIdentity::of_subscription(
            &resolved.owner_node_did,
            &resolved.credential_id,
            resolved.provider_account_key.as_deref(),
        );
        let account = ClaudeAccount {
            credential_id: resolved.credential_id,
            identity,
            bearer: resolved.bearer,
            usage: Some(UsageReporter::new(cache, node, resolved.usage)),
        };
        Ok(Self {
            accounts: Arc::from([account]),
            rotation: None,
            route: ClaudeRoute::first_party(MESSAGES_URI),
        })
    }

    /// A client that rotates over every enabled Claude account of the node.
    pub async fn build_pool(
        cache: Arc<UsageCache>,
        node: Arc<EmbeddedNode>,
        node_did: &str,
        allow_overage: bool,
    ) -> Result<Self> {
        if let Some(broker) = node_oauth_broker(&node) {
            let canonical_endpoint =
                crate::backends::provider::BackendProviderKind::ClaudeCliSubscription
                    .canonical_oauth_endpoint("");
            let resolved = broker
                .resolve_pool(CLAUDE_OAUTH_PROVIDER, &canonical_endpoint)
                .await?;
            anyhow::ensure!(
                !resolved.is_empty(),
                "no enabled Claude account on the launching node"
            );
            let accounts: Vec<_> = resolved
                .into_iter()
                .map(|account| {
                    Self::brokered_account(
                        &cache,
                        &node,
                        node_did,
                        &broker,
                        &canonical_endpoint,
                        account,
                    )
                })
                .collect();
            let credential_ids: Arc<[String]> =
                accounts.iter().map(|a| a.credential_id.clone()).collect();
            return Ok(Self {
                accounts: accounts.into(),
                rotation: Some(Rotation {
                    policy: gents_claude::rotation::Policy { allow_overage },
                    cache,
                    credential_ids,
                }),
                route: ClaudeRoute::first_party(MESSAGES_URI),
            });
        }
        let access = gents_store::config_client::ConfigAccess::local(node.clone());
        let rows =
            crate::auth::credential::resolve_oauth_pool(&access, node_did, CLAUDE_OAUTH_PROVIDER)
                .await?;
        if rows.is_empty() {
            anyhow::bail!(
                "no enabled Claude account on this node; sign in with `gents accounts login claude`"
            );
        }
        // One concurrent bootstrap per account; an account whose sign-in cannot be
        // loaded or refreshed leaves the pool instead of taking the others down.
        let booted = futures::future::join_all(rows.iter().map(|row| {
            Self::bootstrap_account(&cache, &node, node_did, row.account_ref.as_deref())
        }))
        .await;
        let mut accounts = Vec::with_capacity(rows.len());
        let mut first_error = None;
        for (row, result) in rows.iter().zip(booted) {
            match result {
                Ok(account) => accounts.push(account),
                Err(error) => {
                    tracing::warn!(
                        credential_id = %row.credential_id,
                        error = %gents_protocol::failure_text::BoundedErrorChain(error.as_ref()),
                        "Claude account left the rotation pool: its sign-in could not be loaded"
                    );
                    first_error.get_or_insert(error);
                }
            }
        }
        if accounts.is_empty() {
            return Err(first_error
                .unwrap_or_else(|| anyhow::anyhow!("no Claude account could be loaded"))
                .context("no Claude account of this node could be loaded; sign in again with `gents accounts login claude`"));
        }
        let credential_ids: Arc<[String]> =
            accounts.iter().map(|a| a.credential_id.clone()).collect();
        Ok(Self {
            accounts: accounts.into(),
            rotation: Some(Rotation {
                policy: gents_claude::rotation::Policy { allow_overage },
                cache,
                credential_ids,
            }),
            route: ClaudeRoute::first_party(MESSAGES_URI),
        })
    }

    fn brokered_account(
        cache: &Arc<UsageCache>,
        node: &Arc<EmbeddedNode>,
        node_did: &str,
        broker: &OAuthBrokerClient,
        canonical_endpoint: &str,
        account: crate::auth::credential::BrokeredAccount,
    ) -> ClaudeAccount<RuntimeBearer> {
        ClaudeAccount {
            credential_id: account.credential_id.clone(),
            identity: AccountIdentity::of_brokered(&account),
            bearer: Arc::new(RuntimeBearer::Brokered(
                broker.bearer_for(&account, canonical_endpoint),
            )),
            usage: Some(UsageReporter::new(
                cache.clone(),
                node.clone(),
                UsageAccount::for_brokered(node_did, &account),
            )),
        }
    }

    async fn bootstrap_account(
        cache: &Arc<UsageCache>,
        node: &Arc<EmbeddedNode>,
        node_did: &str,
        account_ref: Option<&str>,
    ) -> Result<ClaudeAccount<RuntimeBearer>> {
        let (bearer, credential) = crate::auth::http::bootstrap_oauth_client(
            node.clone(),
            node_did,
            CLAUDE_OAUTH_PROVIDER,
            OAuthRefreshKind::Claude,
            CLAUDE_OAUTH_PRODUCT,
            crate::auth::credential::AccountPick::Reference(account_ref),
        )
        .await?;
        Ok(ClaudeAccount {
            credential_id: credential.credential_id.clone(),
            identity: AccountIdentity::of_credential(&credential),
            bearer: Arc::new(RuntimeBearer::Local(bearer)),
            usage: Some(UsageReporter::new(
                cache.clone(),
                node.clone(),
                UsageAccount::for_credential(&credential),
            )),
        })
    }
}

impl ClaudeSubscriptionClient<ApiKeyBearer> {
    pub fn with_api_key(node_did: &str, key: String, usage: Option<Arc<UsageReporter>>) -> Self {
        Self {
            accounts: Arc::from([ClaudeAccount {
                credential_id: String::new(),
                bearer: Arc::new(ApiKeyBearer::new(key)),
                usage,
                identity: AccountIdentity::of_api_key(node_did),
            }]),
            rotation: None,
            route: ClaudeRoute::first_party(MESSAGES_URI),
        }
    }

    /// A Claude platform backend sending `bearer` along `route`.
    pub(crate) fn with_platform(
        node_did: &str,
        backend_id: &str,
        bearer: ApiKeyBearer,
        route: ClaudeRoute,
    ) -> Self {
        Self {
            accounts: Arc::from([ClaudeAccount {
                credential_id: String::new(),
                bearer: Arc::new(bearer),
                usage: None,
                identity: AccountIdentity::of_platform(node_did, backend_id),
            }]),
            rotation: None,
            route,
        }
    }
}

impl<S> ClaudeSubscriptionClient<S>
where
    S: BearerSource,
{
    #[cfg(any(test, feature = "test-fixtures"))]
    pub fn with_bearer(bearer: Arc<S>) -> Self {
        Self {
            accounts: Arc::from([ClaudeAccount {
                credential_id: String::new(),
                bearer,
                usage: None,
                identity: AccountIdentity::of_credential(&test_credential()),
            }]),
            rotation: None,
            route: ClaudeRoute::first_party(MESSAGES_URI),
        }
    }
}

pub struct ClaudeSubscriptionModel<S = RuntimeBearer>
where
    S: BearerSource,
{
    model: String,
    /// Never empty; with rotation each reporter also feeds this model's family.
    accounts: Arc<[ClaudeAccount<S>]>,
    rotation: Option<Rotation>,
    route: ClaudeRoute,
}

impl<S> Clone for ClaudeSubscriptionModel<S>
where
    S: BearerSource,
{
    fn clone(&self) -> Self {
        Self {
            model: self.model.clone(),
            accounts: self.accounts.clone(),
            rotation: self.rotation.clone(),
            route: self.route.clone(),
        }
    }
}

impl<S> fmt::Debug for ClaudeSubscriptionModel<S>
where
    S: BearerSource,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClaudeSubscriptionModel")
            .field("model", &self.model)
            .finish_non_exhaustive()
    }
}

fn surface_of(request: &CompletionRequest) -> RapidHashSet<String> {
    request.tools.iter().map(|tool| tool.name.clone()).collect()
}

impl<S> ClaudeSubscriptionModel<S>
where
    S: BearerSource + 'static,
{
    /// Open the response stream: on the one account, or on the pool's pick with its rotation bookkeeping.
    async fn open(
        &self,
        request: &CompletionRequest,
        call: &ProviderCall,
    ) -> Result<ModelStream, CompletionError> {
        let surface = surface_of(request);
        match &self.rotation {
            Some(rotation) => open_rotated(
                call,
                &self.route,
                &self.model,
                request,
                surface,
                &self.accounts,
                rotation,
            )
            .await
            .map(StreamExt::boxed),
            None => {
                let account = self.accounts.first().ok_or_else(|| {
                    CompletionError::ProviderError("Claude client has no account".to_string())
                })?;
                open_messages_at(
                    call,
                    &self.route,
                    &self.model,
                    request,
                    MessagesAccount {
                        context: &account.identity.context(false),
                        bearer: account.bearer.as_ref(),
                        usage: account.usage.clone(),
                    },
                    surface,
                )
                .await
                .map(StreamExt::boxed)
                .map_err(|failure| failure.error)
            }
        }
    }
}

impl<S> ProviderClient for ClaudeSubscriptionClient<S>
where
    S: BearerSource + 'static,
{
    type CompletionModel = ClaudeSubscriptionModel<S>;

    fn completion_model(&self, model: &str) -> Self::CompletionModel {
        let client = self;
        let model = model.to_owned();
        let family = gents_claude::rotation::Family::of_model(&model);
        let accounts = match client.rotation {
            None => client.accounts.clone(),
            Some(_) => client
                .accounts
                .iter()
                .map(|account| ClaudeAccount {
                    credential_id: account.credential_id.clone(),
                    identity: account.identity.clone(),
                    bearer: account.bearer.clone(),
                    usage: account.usage.as_ref().map(|usage| {
                        usage.with_rotation(RotationFeed {
                            credential_id: account.credential_id.clone(),
                            family,
                        })
                    }),
                })
                .collect(),
        };
        ClaudeSubscriptionModel {
            model,
            accounts,
            rotation: client.rotation.clone(),
            route: client.route.clone(),
        }
    }
}

impl<S> ProviderModel for ClaudeSubscriptionModel<S>
where
    S: BearerSource + 'static,
{
    async fn stream(
        &self,
        request: &CompletionRequest,
        call: &ProviderCall,
    ) -> Result<ModelStream, CompletionError> {
        self.open(request, call).await
    }
}

// Per-call account choice for a pool backend. A failure is annotated
// `account-rotated` only when the pool now yields a different eligible account.

/// The session a request rotates under; requests without one share the empty key.
fn session_key(request: &CompletionRequest) -> &str {
    request
        .additional_params
        .as_ref()
        .and_then(|params| params.get(SESSION_KEY_PARAM))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
}

/// The failure when every account is exhausted for the family: a provider usage
/// limit, so the loop's usage-limit path reads its reset time.
fn pool_exhausted(reset_at: Option<u64>) -> CompletionError {
    let message = non_success_message(
        StatusCode::TOO_MANY_REQUESTS,
        None,
        "every Claude account on this node has reached its usage limit",
    );
    let limits = ProviderLimitHeaders {
        reset_at: reset_at
            .and_then(|at| i64::try_from(at).ok())
            .and_then(|at| DateTime::from_timestamp(at, 0)),
        usage_exhausted: true,
        ..Default::default()
    };
    CompletionError::ProviderError(limits.annotate(&message))
}

/// Outcome of re-selecting an account after a provider failure (Lean: `AccountRotation.Reselection`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(test, derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(test, serde(rename_all = "snake_case"))]
pub(crate) enum Reselection {
    Exhausted,
    SameAccount,
    DifferentAccount,
}

impl Reselection {
    fn of_choice(chosen_index: usize, next_index: Option<usize>) -> Self {
        match next_index {
            None => Self::Exhausted,
            Some(next) if next == chosen_index => Self::SameAccount,
            Some(_) => Self::DifferentAccount,
        }
    }
}

/// Whether a failed `open_rotated` call annotates the error `account-rotated`
/// (Lean: `AccountRotation.markRotatedOnFailure`).
pub(crate) fn mark_rotated_on_failure(rejected: bool, reselection: Reselection) -> bool {
    rejected && reselection == Reselection::DifferentAccount
}

async fn open_rotated<S>(
    call: &ProviderCall,
    route: &ClaudeRoute,
    model: &str,
    request: &CompletionRequest,
    surface: RapidHashSet<String>,
    accounts: &Arc<[ClaudeAccount<S>]>,
    rotation: &Rotation,
) -> Result<
    impl futures::Stream<Item = Result<RawStreamingChoice<StreamEnd>, CompletionError>>,
    CompletionError,
>
where
    S: BearerSource,
{
    let pool = rotation.cache.claude_accounts();
    let (ids, policy) = (&rotation.credential_ids[..], &rotation.policy);
    let (family, session) = (Family::of_model(model), session_key(request));
    let now = now_unix_secs();
    let Some(choice) = pool.choose(ids, session, family, now, policy) else {
        return Err(pool_exhausted(
            pool.earliest_reset(ids, family, now, policy),
        ));
    };
    let account = accounts
        .get(choice.index)
        .ok_or_else(|| CompletionError::ProviderError("Claude pool lost an account".to_string()))?;
    // Only an account the pool is currently serving through paid overage draws it.
    let using_overage = pool
        .account_state(&choice.key)
        .is_some_and(|state| tier(policy, now, family, &state) == Some(Tier::Overage));
    match open_messages_at(
        call,
        route,
        model,
        request,
        MessagesAccount {
            context: &account.identity.context(using_overage),
            bearer: account.bearer.as_ref(),
            usage: account.usage.clone(),
        },
        surface,
    )
    .await
    {
        Ok(stream) => Ok(stream),
        Err(failure) => {
            let reselection = if failure.rejected {
                // The rejected response was observed into the pool before this error returned.
                let next = pool.choose(ids, session, family, now_unix_secs(), policy);
                Reselection::of_choice(choice.index, next.map(|next| next.index))
            } else {
                Reselection::Exhausted
            };
            Err(match failure.error {
                CompletionError::ProviderError(text)
                    if mark_rotated_on_failure(failure.rejected, reselection) =>
                {
                    CompletionError::ProviderError(mark_account_rotated(&text))
                }
                error => error,
            })
        }
    }
}

/// A platform's credential as the bearer: an Anthropic API key or a
/// platform's key or token, the access tokens Google credentials mint, or a
/// gateway's node OAuth sign-in. No `Debug`, so the key cannot reach logs.
pub struct ApiKeyBearer(StaticCredential);

enum StaticCredential {
    Key(String),
    Google(crate::clients::claude_messages::GoogleTokenSource),
    /// A node OAuth sign-in (a Claude gateway's), refreshed by its credential owner.
    Account(Arc<RuntimeBearer>),
}

impl ApiKeyBearer {
    pub fn new(key: impl Into<String>) -> Self {
        Self(StaticCredential::Key(key.into()))
    }

    /// The access tokens of Google credentials, refreshed and replayed on a 401.
    pub(crate) fn google(source: crate::clients::claude_messages::GoogleTokenSource) -> Self {
        Self(StaticCredential::Google(source))
    }

    /// A node OAuth account's tokens, refreshed and replayed on a 401.
    pub(crate) fn account(bearer: Arc<RuntimeBearer>) -> Self {
        Self(StaticCredential::Account(bearer))
    }
}

impl BearerSource for ApiKeyBearer {
    async fn current_bearer(&self) -> Result<String> {
        match &self.0 {
            StaticCredential::Key(key) => Ok(key.clone()),
            // Boxed so a static key's bearer future stays small.
            StaticCredential::Google(source) => Box::pin(source.current_bearer()).await,
            StaticCredential::Account(bearer) => Box::pin(bearer.current_bearer()).await,
        }
    }

    async fn invalidate(&self) {
        match &self.0 {
            StaticCredential::Key(_) => {}
            StaticCredential::Google(source) => source.invalidate(),
            StaticCredential::Account(bearer) => bearer.invalidate().await,
        }
    }

    async fn invalidate_token(&self, rejected_token: &str) {
        match &self.0 {
            StaticCredential::Key(_) => {}
            StaticCredential::Google(source) => source.invalidate(),
            StaticCredential::Account(bearer) => bearer.invalidate_token(rejected_token).await,
        }
    }

    fn is_oauth(&self) -> bool {
        !matches!(self.0, StaticCredential::Key(_))
    }
}

#[cfg(any(test, feature = "test-fixtures"))]
fn test_credential() -> OAuthCredential {
    OAuthCredential {
        doc_id: None,
        credential_id: "test-credential".to_owned(),
        node_did: "did:key:z6MkTest".to_owned(),
        provider: crate::auth::claude::CLAUDE_OAUTH_PROVIDER.to_owned(),
        access_token: String::new(),
        refresh_token: String::new(),
        id_token: None,
        account_id: None,
        chatgpt_plan_type: None,
        is_fedramp: false,
        access_token_expires_at: chrono::DateTime::UNIX_EPOCH,
        last_refresh: None,
        enabled: true,
        account_ref: None,
        connected_at: None,
        provider_account_key: Some("org-test:account-test".to_owned()),
        label: None,
        dpop_key: None,
        dpop_nonce: None,
    }
}

#[cfg(any(test, feature = "test-fixtures"))]
pub use crate::test_support::StaticBearer;

#[cfg(test)]
#[path = "claude_subscription/tests.rs"]
mod tests;
