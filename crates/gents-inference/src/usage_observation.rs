//! Runtime-owned observations of provider limits. No usage observation is persisted.

#[cfg(feature = "embedded-node")]
use std::sync::Arc;

use crate::backends::registry::backend_fields;
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
#[cfg(feature = "embedded-node")]
use defra_node::Node as EmbeddedNode;
pub use gents_loop::account_usage;
#[cfg(feature = "embedded-node")]
use gents_loop::account_usage::usage_from_headers;
use gents_loop::account_usage::{UsagePlan, UsageReport, UsageSource, READ_SKIP_WINDOW};
#[cfg(feature = "embedded-node")]
use net::http::header::HeaderMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[cfg(feature = "embedded-node")]
use crate::auth::credential::BearerSource;
use crate::auth::credential::{resolve_oauth_credential, AccountPick, OAuthCredential};
use crate::backends::provider::BackendProviderOauthExt;
use crate::resolved::ResolvedAgent;
use gents_documents::{BackendAuth, InferenceBackend};
use gents_store::config_client::ConfigAccess;

/// Provider clients bind a physical credential row or a keyed backend
/// connection identity. Inventory reads resolve the currently configured
/// account, so a late response cannot populate a replacement's observation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UsageAccount {
    Credential {
        doc_id: Option<String>,
        node_did: String,
        provider: String,
        account_ref: Option<String>,
    },
    Brokered {
        node_did: String,
        provider: String,
        credential_id: String,
    },
    Backend {
        node_did: String,
        provider: String,
        backend_id: String,
        connection: String,
    },
}

impl UsageAccount {
    pub fn for_credential(row: &OAuthCredential) -> Self {
        Self::Credential {
            doc_id: row.doc_id.clone(),
            node_did: row.node_did.clone(),
            provider: row.provider.clone(),
            account_ref: row.account_ref.clone(),
        }
    }

    pub fn for_brokered(
        node_did: impl Into<String>,
        account: &crate::auth::credential::BrokeredAccount,
    ) -> Self {
        Self::Brokered {
            node_did: node_did.into(),
            provider: account.provider.clone(),
            credential_id: account.credential_id.clone(),
        }
    }

    pub fn for_agent(agent: &ResolvedAgent) -> Option<Self> {
        Some(Self::Backend {
            node_did: agent.node_did().to_string(),
            provider: agent.backend_provider_kind.as_str().to_string(),
            backend_id: agent.backend_id.clone()?,
            connection: crate::connection_fingerprint::agent_connection_fingerprint(agent),
        })
    }

    pub fn for_backend(node_did: &str, backend: &InferenceBackend) -> Self {
        match (backend.provider_kind.oauth_provider(), &backend.auth) {
            (Some(provider), BackendAuth::NodeOAuth { account_ref }) => Self::Credential {
                doc_id: None,
                node_did: node_did.to_string(),
                provider: provider.to_string(),
                account_ref: account_ref.clone(),
            },
            _ => Self::Backend {
                node_did: node_did.to_string(),
                provider: backend.provider_kind.as_str().to_string(),
                backend_id: backend.backend_id.clone(),
                connection: crate::admission::backend_connection_fingerprint(&backend_fields(
                    backend,
                )),
            },
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct UsageObservation {
    pub report: UsageReport,
    pub observed_at: Option<DateTime<Utc>>,
    pub read_at: Option<DateTime<Utc>>,
    pub read_error: Option<String>,
}

impl UsageObservation {
    fn merge(self, other: UsageObservation) -> UsageObservation {
        let (read_at, read_error) = if other.read_at > self.read_at {
            (other.read_at, other.read_error)
        } else {
            (self.read_at, self.read_error)
        };
        let report = self.report.merge(other.report);
        UsageObservation {
            observed_at: report.observed_at(),
            report,
            read_at,
            read_error,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageView {
    pub windows: Vec<WindowView>,
    pub plan: Option<String>,
    pub note: Option<String>,
    pub read_at: Option<DateTime<Utc>>,
    pub read_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowView {
    pub label: String,
    pub window_minutes: Option<i64>,
    pub used_pct: f64,
    pub resets_at: Option<DateTime<Utc>>,
    pub resets_in_secs: Option<i64>,
    pub source: UsageSource,
    pub observed_at: DateTime<Utc>,
    pub age_secs: i64,
    pub last_known: bool,
}

pub fn usage_view(
    stored: Option<&UsageObservation>,
    kind: crate::backends::provider::BackendProviderKind,
    now: DateTime<Utc>,
) -> UsageView {
    use crate::backends::provider::BackendProviderKind as Kind;
    let empty = UsageObservation::default();
    let stored = stored.unwrap_or(&empty);
    let visible = account_usage::visible_windows(&stored.report, now);
    let windows: Vec<_> = visible
        .iter()
        .map(|(window, freshness)| WindowView {
            label: window.label.clone(),
            window_minutes: window.window_minutes,
            used_pct: window.used_pct,
            resets_at: window.resets_at,
            resets_in_secs: window.resets_at.map(|at| (at - now).num_seconds()),
            source: window.source,
            observed_at: window.observed_at,
            age_secs: (now - window.observed_at).num_seconds(),
            last_known: *freshness == account_usage::Freshness::Stale,
        })
        .collect();
    let read_ok = stored.read_at.is_some() && stored.read_error.is_none();
    let note = match kind {
        _ if !windows.is_empty() => None,
        Kind::OpenAiCompatible | Kind::Vllm | Kind::AnthropicCompatible | Kind::GoogleAiUltra
            if stored.report.is_empty() && stored.read_at.is_none() =>
        {
            Some("not reported")
        }
        Kind::OpenRouter if read_ok && stored.report.windows.is_empty() => {
            Some("no cap on this key")
        }
        _ => Some("unknown"),
    };
    UsageView {
        windows,
        plan: stored.report.plan.as_ref().map(|plan| plan.name.clone()),
        note: note.map(str::to_owned),
        read_at: stored.read_at,
        read_error: stored.read_error.clone(),
    }
}

/// One cache belongs to one runtime and is shared with its clients and local views.
/// Keys include the physical credential or the existing keyed connection fingerprint;
/// a late response from a replaced sign-in or edited backend cannot populate its successor.
#[derive(Debug, Default)]
pub struct UsageCache {
    endpoints: UsageEndpoints,
    entries: nuclei::sync::Mutex<rapidhash::RapidHashMap<CacheKey, UsageObservation>>,
    recorded: nuclei::sync::watch::Sender<u64>,
    claude_accounts: gents_claude::pool::AccountPool<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CacheKey {
    node_did: String,
    provider: String,
    binding: String,
}

impl UsageCache {
    pub fn with_endpoints(endpoints: UsageEndpoints) -> Self {
        Self {
            endpoints,
            ..Default::default()
        }
    }

    pub fn endpoints(&self) -> &UsageEndpoints {
        &self.endpoints
    }

    /// Rotation state of this runtime's Claude accounts, keyed by `credential_id`.
    #[cfg(feature = "provider-clients")]
    pub(crate) fn claude_accounts(&self) -> &gents_claude::pool::AccountPool<String> {
        &self.claude_accounts
    }

    /// Counts the observations recorded so far and changes after each one.
    /// A reporter records off the response path (`UsageReporter::observe`),
    /// so a reader that expects an observation subscribes before it reads
    /// (TLA+ `UsageRecordObservation`).
    pub fn subscribe_records(&self) -> nuclei::sync::watch::Receiver<u64> {
        self.recorded.subscribe()
    }

    async fn load(&self, target: &Target) -> Option<UsageObservation> {
        self.entries.lock().await.get(&target.key).cloned()
    }

    async fn record(
        &self,
        target: &Target,
        report: UsageReport,
        read: Option<(DateTime<Utc>, Option<String>)>,
    ) {
        if report.is_empty() && read.is_none() {
            return;
        }
        let observation = UsageObservation {
            observed_at: report.observed_at(),
            report,
            read_at: read.as_ref().map(|(at, _)| *at),
            read_error: read.and_then(|(_, error)| error),
        };
        let mut entries = self.entries.lock().await;
        let previous = entries.remove(&target.key).unwrap_or_default();
        entries.insert(target.key.clone(), previous.merge(observation));
        drop(entries);
        self.recorded.send_modify(|count| *count += 1);
    }
}

struct Target {
    credential_doc_id: Option<String>,
    key: CacheKey,
    plan: Option<UsagePlan>,
}

fn brokered_target(node_did: &str, provider: &str, credential_id: &str) -> Target {
    Target {
        credential_doc_id: None,
        key: CacheKey {
            node_did: node_did.to_owned(),
            provider: provider.to_owned(),
            binding: format!("brokered:{credential_id}"),
        },
        plan: None,
    }
}

async fn target(access: &ConfigAccess, account: &UsageAccount) -> Result<Option<Target>> {
    match account {
        UsageAccount::Backend {
            node_did,
            provider,
            connection,
            ..
        } => Ok(Some(Target {
            credential_doc_id: None,
            key: CacheKey {
                node_did: node_did.clone(),
                provider: provider.clone(),
                binding: connection.clone(),
            },
            plan: None,
        })),
        UsageAccount::Brokered {
            node_did,
            provider,
            credential_id,
        } => Ok(Some(brokered_target(node_did, provider, credential_id))),
        UsageAccount::Credential {
            doc_id,
            node_did,
            provider,
            account_ref,
        } => {
            let pick = AccountPick::Reference(account_ref.as_deref());
            let Some(row) = resolve_oauth_credential(access, node_did, provider, pick).await?
            else {
                return Ok(None);
            };
            credential_target(node_did, provider, doc_id.as_deref(), row)
        }
    }
}

fn credential_target(
    node_did: &str,
    provider: &str,
    doc_id: Option<&str>,
    row: OAuthCredential,
) -> Result<Option<Target>> {
    if doc_id.is_some_and(|expected| row.doc_id.as_deref() != Some(expected)) {
        return Ok(None);
    }
    let binding = row.doc_id.clone().context("sign-in without _docID")?;
    Ok(Some(Target {
        credential_doc_id: row.doc_id.clone(),
        key: CacheKey {
            node_did: node_did.to_string(),
            provider: provider.to_string(),
            binding,
        },
        plan: row.chatgpt_plan_type.map(|name| UsagePlan {
            name,
            observed_at: row.last_refresh.unwrap_or_default(),
        }),
    }))
}

pub async fn load_usage(
    cache: &UsageCache,
    access: &ConfigAccess,
    account: &UsageAccount,
) -> Result<Option<UsageObservation>> {
    match target(access, account).await? {
        Some(target) => Ok(cache.load(&target).await),
        None => Ok(None),
    }
}

#[cfg(feature = "embedded-node")]
pub async fn record_usage(
    cache: &UsageCache,
    node: &Arc<EmbeddedNode>,
    account: &UsageAccount,
    report: UsageReport,
) -> Result<()> {
    write(cache, node, account, report, None).await
}

#[cfg(feature = "embedded-node")]
async fn write(
    cache: &UsageCache,
    node: &Arc<EmbeddedNode>,
    account: &UsageAccount,
    report: UsageReport,
    read: Option<(DateTime<Utc>, Option<String>)>,
) -> Result<()> {
    if let UsageAccount::Brokered {
        node_did,
        provider,
        credential_id,
    } = account
    {
        let target = brokered_target(node_did, provider, credential_id);
        cache.record(&target, report, read).await;
        return Ok(());
    }
    let node_did = match account {
        UsageAccount::Credential { node_did, .. }
        | UsageAccount::Brokered { node_did, .. }
        | UsageAccount::Backend { node_did, .. } => node_did,
    };
    let access = crate::auth::credential::runtime_credential_access(node, node_did)?;
    if let Some(target) = target(&access, account).await? {
        cache.record(&target, report, read).await;
    }
    Ok(())
}

/// Seconds since the Unix epoch, as the rotation pool counts time.
pub(crate) fn now_unix_secs() -> u64 {
    u64::try_from(Utc::now().timestamp()).unwrap_or(0)
}

/// Where a reporter also feeds account rotation: the account it belongs to and the model family it serves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RotationFeed {
    pub(crate) credential_id: String,
    pub(crate) family: gents_claude::rotation::Family,
}

#[cfg(feature = "embedded-node")]
pub struct UsageReporter {
    cache: Arc<UsageCache>,
    node: Arc<EmbeddedNode>,
    pub(crate) account: UsageAccount,
    rotation: Option<RotationFeed>,
}

#[cfg(feature = "embedded-node")]
impl std::fmt::Debug for UsageReporter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UsageReporter").finish_non_exhaustive()
    }
}

#[cfg(feature = "embedded-node")]
impl UsageReporter {
    pub(crate) fn new(
        cache: Arc<UsageCache>,
        node: Arc<EmbeddedNode>,
        account: UsageAccount,
    ) -> Arc<Self> {
        Arc::new(Self {
            cache,
            node,
            account,
            rotation: None,
        })
    }

    /// A reporter for the same account that also feeds rotation for one model family.
    #[cfg(feature = "provider-clients")]
    pub(crate) fn with_rotation(&self, feed: RotationFeed) -> Arc<Self> {
        Arc::new(Self {
            cache: self.cache.clone(),
            node: self.node.clone(),
            account: self.account.clone(),
            rotation: Some(feed),
        })
    }

    /// The response never waits on credential resolution; cache writes cannot affect admission.
    pub(crate) fn observe(self: &Arc<Self>, headers: &HeaderMap, source: UsageSource) {
        if let Some(feed) = &self.rotation {
            let now = now_unix_secs();
            self.cache.claude_accounts.observe_headers(
                &feed.credential_id,
                feed.family,
                |name| headers.get(name).and_then(|v| v.to_str().ok()),
                now,
            );
        }
        let headers = headers
            .iter()
            .filter_map(|(name, value)| Some((name.as_str(), value.to_str().ok()?)));
        let report = usage_from_headers(headers, source, Utc::now());
        if report.is_empty() {
            return;
        }
        let reporter = self.clone();
        nuclei::spawn(async move {
            if let Err(error) =
                record_usage(&reporter.cache, &reporter.node, &reporter.account, report).await
            {
                tracing::warn!(error = %error, "recording provider usage failed");
            }
        })
        .detach();
    }

    /// Records a structured usage window observed off a provider refusal body
    /// (such as Google AI Ultra's monthly allowance 429) without blocking the
    /// response path.
    #[cfg(feature = "provider-clients")]
    pub(crate) fn record_window(self: &Arc<Self>, window: account_usage::UsageWindow) {
        let report = UsageReport {
            windows: vec![window],
            ..UsageReport::default()
        };
        let reporter = self.clone();
        nuclei::spawn(async move {
            if let Err(error) =
                record_usage(&reporter.cache, &reporter.node, &reporter.account, report).await
            {
                tracing::warn!(error = %error, "recording provider usage window failed");
            }
        })
        .detach();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UsageTrigger {
    Cached,
    Open,
    Refresh,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", content = "reason", rename_all = "snake_case")]
pub enum UsageRead {
    Read,
    SkippedRecent,
    NotReported,
    Disabled,
    Unavailable(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageEndpoints {
    pub grok_billing: String,
    pub claude_usage: String,
}

impl Default for UsageEndpoints {
    fn default() -> Self {
        Self {
            grok_billing: format!(
                "{}/billing?format=credits",
                crate::clients::xai_grok::XAI_GROK_OAUTH_BASE_URL
            ),
            claude_usage: "https://api.anthropic.com/api/oauth/usage".to_string(),
        }
    }
}

const READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

type UsageParser = fn(&Value, DateTime<Utc>) -> Option<UsageReport>;

fn should_read(trigger: UsageTrigger, now: DateTime<Utc>, previous: Option<DateTime<Utc>>) -> bool {
    match trigger {
        UsageTrigger::Cached => false,
        UsageTrigger::Refresh => true,
        UsageTrigger::Open => previous.is_none_or(|previous| now - previous >= READ_SKIP_WINDOW),
    }
}

#[derive(Clone, Copy)]
pub struct UsageReadParams<'a> {
    pub trigger: UsageTrigger,
    pub provider: Option<&'a str>,
    pub endpoints: &'a UsageEndpoints,
    pub now: DateTime<Utc>,
}

#[cfg(feature = "embedded-node")]
pub async fn read_account_usage(
    cache: &UsageCache,
    node: Arc<EmbeddedNode>,
    node_did: &str,
    backend: &InferenceBackend,
    trigger: UsageTrigger,
    endpoints: &UsageEndpoints,
    now: DateTime<Utc>,
) -> Result<UsageRead> {
    let access = crate::auth::credential::runtime_credential_access(&node, node_did)?;
    read_account_usage_as(
        cache,
        node,
        &access,
        node_did,
        backend,
        UsageReadParams {
            trigger,
            provider: None,
            endpoints,
            now,
        },
    )
    .await
}

#[cfg(feature = "embedded-node")]
async fn read_account_usage_as(
    cache: &UsageCache,
    node: Arc<EmbeddedNode>,
    access: &ConfigAccess,
    node_did: &str,
    backend: &InferenceBackend,
    params: UsageReadParams<'_>,
) -> Result<UsageRead> {
    let UsageReadParams {
        trigger,
        endpoints,
        now,
        ..
    } = params;
    use crate::backends::provider::BackendProviderKind as Kind;
    let kind = backend.provider_kind;
    if !backend.enabled {
        return Ok(UsageRead::Disabled);
    }
    // A pool's usage is its accounts' usage, each read through its own account backend.
    if matches!(backend.auth, BackendAuth::NodeOAuthPool { .. }) {
        return Ok(UsageRead::NotReported);
    }
    if matches!(
        kind,
        Kind::OpenAiCompatible
            | Kind::Vllm
            | Kind::AnthropicApiKey
            | Kind::AnthropicCompatible
            | Kind::GoogleAiUltra
    ) {
        return Ok(UsageRead::NotReported);
    }
    let mut account = UsageAccount::for_backend(node_did, backend);
    let Some(target) = target(access, &account).await? else {
        return Ok(unavailable("no enabled account"));
    };
    let api_key = match kind {
        Kind::OpenRouter => {
            let resolved_auth = match &backend.auth {
                BackendAuth::Credential { id, version } => {
                    let Ok(secret) =
                        gents_documents::backend_credential::backend_credential_in_txn(access, id)
                            .await
                    else {
                        return Ok(unavailable("no key"));
                    };
                    if !secret.matches_binding(node_did, kind.as_str(), &backend.endpoint, version)
                    {
                        return Ok(unavailable("no key"));
                    }
                    let resolved = secret.secret.into_backend_auth();
                    if !resolved.suits_provider(kind) {
                        return Ok(unavailable("no key"));
                    }
                    resolved
                }
                other => other.clone(),
            };
            match resolved_auth.resolve_api_key() {
                Ok(Some(key)) => Some(key),
                _ => return Ok(unavailable("no key")),
            }
        }
        _ => None,
    };
    if let UsageAccount::Credential { doc_id, .. } = &mut account {
        *doc_id = target.credential_doc_id.clone();
    }
    let last_read = cache.load(&target).await.and_then(|stored| stored.read_at);
    if !should_read(trigger, now, last_read) {
        return Ok(UsageRead::SkippedRecent);
    }

    let http = gents_protocol::graphql::http_client_builder()?
        .no_redirect()
        .timeout(READ_TIMEOUT)
        .build()?;
    let (request, parse): (net::http::RequestBuilder, UsageParser) = match api_key {
        Some(key) => (
            http.get(format!("{}/key", backend.endpoint.trim_end_matches('/')))
                .bearer_auth(key),
            account_usage::openrouter_key,
        ),
        None => {
            let provider = kind.oauth_provider().context("backend has no usage read")?;
            let bootstrap = crate::auth::http::bootstrap_oauth_client(
                node.clone(),
                node_did,
                provider,
                crate::backends::health::oauth::oauth_refresh_kind(kind),
                crate::backends::health::oauth::oauth_product(kind),
                AccountPick::Reference(backend.auth.oauth_account_ref()),
            )
            .await;
            let Ok((bearer, credential)) = bootstrap else {
                return Ok(unavailable("sign-in expired"));
            };
            let Ok(token) = bearer.current_bearer().await else {
                return Ok(unavailable("sign-in expired"));
            };
            let (request, parse): (net::http::RequestBuilder, UsageParser) = match kind {
                Kind::ChatGptCodex => (
                    http.get(codex_usage_url(&backend.endpoint)).headers(
                        crate::clients::chatgpt_codex::build_chatgpt_codex_headers(
                            credential.account_id.as_deref(),
                            credential.is_fedramp,
                            backend.client_version.as_deref(),
                        )?,
                    ),
                    account_usage::codex_usage,
                ),
                Kind::XaiGrokOAuth => (
                    http.get(&endpoints.grok_billing).headers(
                        crate::clients::xai_grok::build_xai_grok_oauth_headers(
                            backend.client_version.as_deref(),
                        )?,
                    ),
                    account_usage::grok_billing,
                ),
                Kind::ClaudeCliSubscription => (
                    http.get(&endpoints.claude_usage)
                        .header("anthropic-beta", gents_claude::betas::OAUTH),
                    account_usage::claude_oauth_usage,
                ),
                // A new provider kind must fail to compile here rather than
                // send its bearer to another provider.
                Kind::OpenAiCompatible
                | Kind::Vllm
                | Kind::OpenRouter
                | Kind::GoogleAiUltra
                | Kind::AnthropicApiKey
                | Kind::AnthropicCompatible
                | Kind::ClaudeBedrock
                | Kind::ClaudeVertex
                | Kind::ClaudeFoundry
                | Kind::ClaudeAnthropicAws
                | Kind::ClaudeMantle
                | Kind::ClaudeGoogleCloud
                | Kind::ClaudeGateway => {
                    return Ok(UsageRead::NotReported);
                }
            };
            (request.bearer_auth(token), parse)
        }
    };

    let outcome = match request.send().await {
        Err(_) => Err("unreachable".to_string()),
        Ok(response) => match response.status().as_u16() {
            200..=299 => response
                .json::<Value>()
                .await
                .ok()
                .and_then(|body| parse(&body, now))
                .ok_or_else(|| "malformed".to_string()),
            401 | 403 => Err("unauthorized".to_string()),
            429 => Err("throttled".to_string()),
            status => Err(format!("http {status}")),
        },
    };
    match outcome {
        Ok(report) => {
            write(cache, &node, &account, report, Some((now, None))).await?;
            Ok(UsageRead::Read)
        }
        Err(error) => {
            write(
                cache,
                &node,
                &account,
                UsageReport::default(),
                Some((now, Some(error.clone()))),
            )
            .await?;
            Ok(UsageRead::Unavailable(error))
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AccountUsageRead {
    pub label: String,
    pub provider: String,
    pub account_ref: Option<String>,
    pub backend_id: Option<String>,
    pub outcome: UsageRead,
    pub usage: Option<UsageView>,
}

impl AccountUsageRead {
    pub fn matches_backend(&self, backend: &InferenceBackend) -> bool {
        match &self.backend_id {
            Some(id) => *id == backend.backend_id,
            None => backend
                .provider_kind
                .oauth_provider()
                .is_some_and(|provider| {
                    provider == self.provider
                        && backend.auth.oauth_account_ref() == self.account_ref.as_deref()
                }),
        }
    }
}

/// Uses the held Node identity for operational credential and metadata reads.
#[cfg(feature = "embedded-node")]
pub async fn read_node_usage(
    cache: &UsageCache,
    node: Arc<EmbeddedNode>,
    node_did: &str,
    trigger: UsageTrigger,
    provider: Option<&str>,
    endpoints: &UsageEndpoints,
    now: DateTime<Utc>,
) -> Result<Vec<AccountUsageRead>> {
    let access = crate::auth::credential::runtime_credential_access(&node, node_did)?;
    read_usage_as(
        cache,
        node,
        &access,
        node_did,
        UsageReadParams {
            trigger,
            provider,
            endpoints,
            now,
        },
    )
    .await
}

/// Reads usage strictly for the accounts and backends visible to `access` under DefraDB ACP,
/// without substituting the Node DID.
#[cfg(feature = "embedded-node")]
pub async fn read_usage_as(
    cache: &UsageCache,
    node: Arc<EmbeddedNode>,
    access: &ConfigAccess,
    node_did: &str,
    params: UsageReadParams<'_>,
) -> Result<Vec<AccountUsageRead>> {
    let UsageReadParams {
        trigger,
        provider,
        endpoints,
        now,
    } = params;
    let accounts = crate::auth::credential::list_accounts(access, node_did).await?;
    let backends = access
        .transact_readonly("usage_observation.read_as", |txn| {
            Box::pin(
                async move { gents_documents::list_inference_backends_in_txn(txn, node_did).await },
            )
        })
        .await?;
    let mut seen = rapidhash::RapidHashSet::default();
    let mut jobs = Vec::new();
    for backend in &backends {
        // A pool's accounts are read below through their own account backends.
        if matches!(backend.auth, BackendAuth::NodeOAuthPool { .. }) {
            continue;
        }
        let (entry, account_enabled) =
            match crate::auth::credential::backend_account(backend, &accounts) {
                Some(None) => continue,
                Some(Some(account)) => {
                    if !backend.enabled
                        || provider.is_some_and(|provider| provider != account.provider)
                        || !seen.insert(account.credential_id.as_str())
                    {
                        continue;
                    }
                    (account_entry(account), account.enabled)
                }
                None if provider.is_some_and(|provider| {
                    !provider.eq_ignore_ascii_case(backend.provider_kind.as_str())
                }) =>
                {
                    continue
                }
                None => {
                    let entry = AccountUsageRead {
                        label: backend.name.clone(),
                        provider: backend.provider_kind.as_str().to_string(),
                        account_ref: None,
                        backend_id: Some(backend.backend_id.clone()),
                        outcome: UsageRead::Disabled,
                        usage: None,
                    };
                    (entry, true)
                }
            };
        jobs.push((entry, account_enabled, backend.clone()));
    }
    for account in &accounts {
        if provider.is_some_and(|provider| provider != account.provider)
            || seen.contains(account.credential_id.as_str())
        {
            continue;
        }
        let backend = crate::auth::credential::preset_account_backend(
            node_did,
            &account.provider,
            account.account_ref.as_deref(),
            account.label.clone(),
        )?;
        jobs.push((account_entry(account), account.enabled, backend));
    }
    let reads = jobs.into_iter().map(|(entry, account_enabled, backend)| {
        let node = node.clone();
        let access = access.clone();
        async move {
            if !account_enabled {
                return entry;
            }
            let outcome = read_account_usage_as(
                cache,
                node.clone(),
                &access,
                node_did,
                &backend,
                UsageReadParams {
                    trigger,
                    provider: None,
                    endpoints,
                    now,
                },
            )
            .await
            .unwrap_or_else(|_| unavailable("account unavailable"));
            let stored = usage_for_backend(cache, &access, node_did, &backend)
                .await
                .ok()
                .flatten();
            AccountUsageRead {
                outcome,
                usage: Some(usage_view(stored.as_ref(), backend.provider_kind, now)),
                ..entry
            }
        }
    });
    Ok(futures::future::join_all(reads).await)
}

fn account_entry(account: &crate::auth::credential::AccountSummary) -> AccountUsageRead {
    AccountUsageRead {
        label: account.label.clone(),
        provider: account.provider.clone(),
        account_ref: account.account_ref.clone(),
        backend_id: None,
        outcome: UsageRead::Disabled,
        usage: None,
    }
}

fn unavailable(reason: &str) -> UsageRead {
    UsageRead::Unavailable(reason.to_string())
}

fn codex_usage_url(endpoint: &str) -> String {
    let base = crate::clients::chatgpt_codex::normalize_endpoint(endpoint);
    format!(
        "{}/wham/usage",
        base.strip_suffix("/codex").unwrap_or(&base)
    )
}

pub async fn usage_for_backend(
    cache: &UsageCache,
    access: &ConfigAccess,
    node_did: &str,
    backend: &InferenceBackend,
) -> Result<Option<UsageObservation>> {
    if matches!(backend.auth, BackendAuth::NodeOAuthPool { .. }) {
        return Ok(None);
    }
    let account = UsageAccount::for_backend(node_did, backend);
    let Some(target) = target(access, &account).await? else {
        return Ok(None);
    };
    let mut stored = cache.load(&target).await;
    if let Some(plan) = target.plan {
        let stored = stored.get_or_insert_with(UsageObservation::default);
        stored.report.plan.get_or_insert(plan);
    }
    Ok(stored)
}

#[cfg(test)]
#[path = "usage_observation/tests.rs"]
mod tests;
