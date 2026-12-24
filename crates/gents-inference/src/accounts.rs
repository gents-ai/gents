use anyhow::{Context, Result};
use gents_documents::{InferenceBackend, InferenceProfile};
use gents_protocol::operations::inference::InferenceOperationError;
use gents_store::config_client::{ConfigAccess, ConfigClientError, GraphqlEndpoint};
use gents_store::identity::NodeIdentity;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::auth::credential::{backend_account, AccountSummary};
use crate::backends::provider::BackendProviderOauthExt;
use crate::usage_observation::{AccountUsageRead, UsageTrigger};
use crate::usage_read::UsageReadCommand;

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct UsageReads {
    pub node_did: String,
    pub reads: Vec<AccountUsageRead>,
}

pub struct AccountSnapshot {
    pub accounts: Vec<AccountSummary>,
    pub backends: Vec<InferenceBackend>,
    pub profiles: Vec<InferenceProfile>,
}

pub async fn snapshot(access: &ConfigAccess, node_did: &str) -> Result<AccountSnapshot> {
    let accounts = crate::auth::credential::list_accounts(access, node_did).await?;
    let (backends, profiles) = access
        .transact_readonly("accounts.config", |txn| {
            Box::pin(async move {
                let backends = txn
                    .read_view(&crate::views::backends::BackendList::new(node_did))
                    .await?
                    .into_iter()
                    .map(|row| row.metadata.into_backend().map_err(anyhow::Error::from))
                    .collect::<Result<Vec<_>>>()?;
                let profiles = txn
                    .read_view(&crate::views::profiles::ProfileList::new(node_did))
                    .await?
                    .into_iter()
                    .map(|row| row.profile)
                    .collect();
                Ok::<_, anyhow::Error>((backends, profiles))
            })
        })
        .await?;
    Ok(AccountSnapshot {
        accounts,
        backends,
        profiles,
    })
}

impl AccountSnapshot {
    pub fn profiles_on(&self, backend_ids: &[&str]) -> Vec<String> {
        self.profiles
            .iter()
            .filter(|profile| backend_ids.contains(&profile.backend_id.as_str()))
            .map(|profile| profile.profile_id.clone())
            .collect()
    }

    pub fn account_backends(&self, account: &AccountSummary) -> Vec<&str> {
        self.backends
            .iter()
            .filter(|backend| {
                backend_account(backend, &self.accounts)
                    .flatten()
                    .is_some_and(|found| found.credential_id == account.credential_id)
            })
            .map(|backend| backend.backend_id.as_str())
            .collect()
    }

    pub fn account_profiles(&self, account: &AccountSummary) -> Vec<String> {
        self.profiles_on(&self.account_backends(account))
    }

    /// Each client version the node's enabled backends send with `account`'s
    /// sign-in, a pool sending it for every account of its provider; `None` is
    /// the built-in version, which an unset backend or no backend at all sends.
    pub fn client_versions_sent(&self, account: &AccountSummary) -> Vec<Option<String>> {
        let mut versions: Vec<_> = self
            .backends
            .iter()
            .filter(|backend| backend.enabled)
            .filter(|backend| match backend_account(backend, &self.accounts) {
                Some(found) => {
                    found.is_some_and(|found| found.credential_id == account.credential_id)
                }
                None => {
                    matches!(
                        backend.auth,
                        gents_documents::BackendAuth::NodeOAuthPool { .. }
                    ) && backend.provider_kind.oauth_provider() == Some(account.provider.as_str())
                }
            })
            .map(|backend| backend.client_version.clone())
            .collect();
        versions.sort();
        versions.dedup();
        if versions.is_empty() {
            versions.push(None);
        }
        versions
    }

    pub fn pick(&self, needle: &str, provider: Option<&str>) -> Result<&AccountSummary> {
        let candidates: Vec<_> = self
            .accounts
            .iter()
            .filter(|account| provider.is_none_or(|provider| account.provider == provider))
            .filter(|account| {
                account.label == needle
                    || account.credential_id == needle
                    || account.account_ref.as_deref() == Some(needle)
            })
            .collect();
        match candidates.as_slice() {
            [one] => Ok(one),
            [] if self
                .backends
                .iter()
                .any(|backend| backend.name == needle || backend.backend_id == needle) =>
            {
                anyhow::bail!(
                    "{needle:?} is a backend, not a signed-in account; manage it with `gents config backend`"
                )
            }
            [] => anyhow::bail!(
                "no account {needle:?} on this node; `gents accounts list` shows them"
            ),
            many => anyhow::bail!(
                "{needle:?} names several accounts: {}; pass --provider or one of these ids",
                many.iter()
                    .map(|account| account.credential_id.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }
}

/// An unresponsive runtime must not leave the interactive usage request pending
/// indefinitely after the signed command has been sent.
pub async fn request_usage_reads(
    identity: &dyn NodeIdentity,
    graphql: &GraphqlEndpoint,
    trigger: UsageTrigger,
    provider: Option<&str>,
) -> Result<UsageReads> {
    let command = UsageReadCommand::signed(identity, trigger, provider).await?;
    let mut url = url::Url::parse(graphql.url()).context("parsing runtime GraphQL endpoint")?;
    url.set_path("/accounts/usage/read");
    url.set_query(None);
    url.set_fragment(None);
    let access = ConfigAccess::Graphql(graphql.clone());
    anyhow::ensure!(
        access.actor_did().as_deref() == Some(identity.did()),
        "usage request actor does not match its signer"
    );
    let client = gents_protocol::graphql::http_client_builder()?
        .no_redirect()
        .timeout(std::time::Duration::from_secs(30))
        .build()?;
    let response = graphql
        .send_resolving(|graphql| Ok(graphql.authorize(client.post(url.clone()))?.json(&command)))
        .await?
        .context("asking the runtime to read usage")?;
    let status = response.status();
    if !status.is_success() {
        if matches!(
            status,
            net::http::StatusCode::UNAUTHORIZED | net::http::StatusCode::FORBIDDEN
        ) {
            return Err(ConfigClientError::HttpOperationStatus {
                operation: "runtime usage request",
                status,
            }
            .into());
        }
        let body: Value = response.json().await.unwrap_or_default();
        anyhow::bail!(
            "runtime refused the usage read ({status}): {}",
            body.get("error")
                .and_then(Value::as_str)
                .unwrap_or("unknown error")
        );
    }
    response
        .json()
        .await
        .context("decoding the runtime's usage reads")
}

#[derive(Debug, thiserror::Error)]
pub enum RemoveAccountError {
    #[error(transparent)]
    Operation(#[from] InferenceOperationError),
    #[error(fmt = gents_protocol::error_chain::held)]
    Other(#[from] anyhow::Error),
}

/// Signs an account out of this node: its tokens go, and the backends of it
/// no profile selects.
pub async fn remove_account(
    access: &ConfigAccess,
    node_did: &str,
    account: &str,
    provider: Option<&str>,
    confirmed: bool,
) -> std::result::Result<Value, RemoveAccountError> {
    leave_account(access, node_did, account, provider, confirmed, |_| None).await
}

/// Disconnects an account: revokes its grant at a provider the node can
/// revoke at (Google AI Ultra), then removes it like [`remove_account`]
/// whatever the provider answered, and reports the revoke under `revoke`.
pub async fn disconnect_account(
    access: &ConfigAccess,
    node_did: &str,
    account: &str,
    provider: Option<&str>,
    confirmed: bool,
) -> std::result::Result<Value, RemoveAccountError> {
    leave_account(access, node_did, account, provider, confirmed, |provider| {
        (provider == crate::auth::google_refresh::GOOGLE_AI_ULTRA_PROVIDER)
            .then(|| gents_protocol::google_ai_ultra_oauth::REVOKE_URL.to_owned())
    })
    .await
}

pub(crate) async fn leave_account<R>(
    access: &ConfigAccess,
    node_did: &str,
    account: &str,
    provider: Option<&str>,
    confirmed: bool,
    revoke_url: R,
) -> std::result::Result<Value, RemoveAccountError>
where
    R: FnOnce(&str) -> Option<String>,
{
    use gents_protocol::operations::inference::{AccountOperation, DisconnectStep};
    let snapshot = snapshot(access, node_did).await?;
    let account = snapshot.pick(account, provider)?.clone();
    if !confirmed {
        return Err(RemoveAccountError::Other(anyhow::anyhow!(
            "removing an account asks for confirmation; pass --yes when not running in a terminal"
        )));
    }
    let revoke_url = revoke_url(&account.provider);
    let mut revoke = None;
    let mut report = Value::Null;
    for step in crate::operations::disconnect_steps(revoke_url.is_some()) {
        match step {
            DisconnectStep::RevokeAtProvider => {
                crate::operations::admit_account_operation_on(
                    access,
                    node_did,
                    AccountOperation::Remove,
                )
                .await
                .map_err(InferenceOperationError::from)?;
                let revoked = crate::auth::credential::revoke_account_grant(
                    access,
                    &account.credential_id,
                    revoke_url.as_deref().unwrap_or_default(),
                )
                .await;
                revoke = Some(match revoked {
                    Ok(()) => json!({"revoked": true}),
                    Err(error) => json!({"revoked": false, "error": format!("{error:#}")}),
                });
            }
            DisconnectStep::RemoveLocally => {
                let removal = crate::operations::remove_account(access, node_did, &account).await?;
                report = json!({
                    "removed": account.credential_id,
                    "provider": account.provider,
                    "label": account.label,
                    "profiles": snapshot.account_profiles(&account),
                    "deleted_backends": removal.deleted_backends,
                    "kept_backends": removal.kept_backends,
                });
            }
        }
    }
    if let Some(revoke) = revoke {
        report["revoke"] = revoke;
    }
    Ok(report)
}
