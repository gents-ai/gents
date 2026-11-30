use gents_host::usage_read::UsageReadCommand;
use std::io::{IsTerminal, Write};

use anyhow::{Context, Result};
use gents_documents::InferenceBackend;
use gents_documents::InferenceProfile;
use gents_inference::auth::credential::{backend_account, AccountSummary};
use gents_inference::backends::provider::BackendProviderKind;
use gents_inference::backends::provider::BackendProviderOauthExt;
use gents_inference::usage_observation::{
    usage_view, AccountUsageRead, UsageRead, UsageTrigger, UsageView,
};
use gents_inference::usage_refusal::{standing_refusals, UsageRefusal};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::cli::args::{AccountsCommand, AccountsTargetArgs};
use crate::cli::output_format::OutputFormat;
use crate::config_writes::ConfigAccess;
use crate::{print_json, resolve_config_access};
use gents_service::home_state::resolve_node_did;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct AccountRow {
    pub(crate) provider: String,
    pub(crate) label: String,
    pub(crate) identity: Option<String>,
    pub(crate) plan: Option<String>,
    pub(crate) status: String,
    pub(crate) default: bool,
    pub(crate) credential_id: Option<String>,
    pub(crate) account_ref: Option<String>,
    pub(crate) backend_id: Option<String>,
    pub(crate) profiles: Vec<String>,
    pub(crate) refusals: Vec<UsageRefusal>,
    pub(crate) usage: Option<UsageView>,
    pub(crate) read: Option<UsageRead>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct UsageReads {
    pub node_did: String,
    pub reads: Vec<AccountUsageRead>,
}

pub(crate) async fn dispatch(command: AccountsCommand) -> Result<()> {
    match command {
        AccountsCommand::List {
            target,
            output,
            refresh,
        } => {
            let (access, home_dir) =
                resolve_config_access(target.home.as_deref(), target.graphql.as_deref()).await?;
            let did = resolve_node_did(Some(&home_dir), target.node_did.as_deref())?;
            let now = chrono::Utc::now();
            let rows = list_with_usage(
                &access,
                &home_dir,
                &did,
                target.provider.as_deref(),
                refresh,
                now,
                &mut std::io::stderr(),
            )
            .await?;
            match output
                .ensure_supported("accounts list", &[OutputFormat::Table, OutputFormat::Json])?
            {
                OutputFormat::Json => print_json(&serde_json::to_value(rows)?),
                _ => {
                    print!("{}", render_table(&rows, now));
                    Ok(())
                }
            }
        }
        AccountsCommand::Label {
            target,
            account,
            label,
        } => {
            let (access, did) = target_access(&target).await?;
            print_json(
                &label_account(&access, &did, &account, target.provider.as_deref(), &label).await?,
            )
        }
        AccountsCommand::Disable { target, account } => {
            let (access, did) = target_access(&target).await?;
            let result = disable_account(
                &access,
                &did,
                &account,
                target.provider.as_deref(),
                &mut std::io::stderr(),
            )
            .await?;
            print_json(&result)
        }
        AccountsCommand::Remove {
            target,
            account,
            yes,
        } => {
            let (access, did) = target_access(&target).await?;
            warn_profiles(
                &access,
                &did,
                &account,
                target.provider.as_deref(),
                &mut std::io::stderr(),
            )
            .await?;
            let confirmed = yes
                || (std::io::stdin().is_terminal()
                    && std::io::stderr().is_terminal()
                    && crate::interactive_backend::confirm(
                        &format!("Remove account {account:?} from this node?"),
                        false,
                    )
                    .await);
            let result = remove_account(
                &access,
                &did,
                &account,
                target.provider.as_deref(),
                confirmed,
            )
            .await?;
            print_json(&result)
        }
    }
}

async fn target_access(
    target: &AccountsTargetArgs,
) -> Result<(gents_store::config_client::ConfigAccess, String)> {
    let (access, home_dir) =
        resolve_config_access(target.home.as_deref(), target.graphql.as_deref()).await?;
    let did = resolve_node_did(Some(&home_dir), target.node_did.as_deref())?;
    Ok((access, did))
}

pub(crate) struct Snapshot {
    pub(crate) accounts: Vec<AccountSummary>,
    pub(crate) backends: Vec<InferenceBackend>,
    pub(crate) profiles: Vec<InferenceProfile>,
}

pub(crate) async fn snapshot(access: &ConfigAccess, node_did: &str) -> Result<Snapshot> {
    let accounts = gents_inference::auth::credential::list_accounts(access, node_did).await?;
    let (backends, profiles) = access
        .transact_readonly("accounts.config", |txn| {
            Box::pin(async move {
                let backends = txn
                    .read_view(&gents_inference::views::backends::BackendList::new(
                        node_did,
                    ))
                    .await?
                    .into_iter()
                    .map(|row| row.metadata.into_backend().map_err(anyhow::Error::from))
                    .collect::<Result<Vec<_>>>()?;
                let profiles = txn
                    .read_view(&gents_inference::views::profiles::ProfileList::new(
                        node_did,
                    ))
                    .await?
                    .into_iter()
                    .map(|row| row.profile)
                    .collect();
                Ok::<_, anyhow::Error>((backends, profiles))
            })
        })
        .await?;
    Ok(Snapshot {
        accounts,
        backends,
        profiles,
    })
}

impl Snapshot {
    fn profiles_on(&self, backend_ids: &[&str]) -> Vec<String> {
        self.profiles
            .iter()
            .filter(|profile| backend_ids.contains(&profile.backend_id.as_str()))
            .map(|profile| profile.profile_id.clone())
            .collect()
    }

    fn account_backends(&self, account: &AccountSummary) -> Vec<&str> {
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

    fn account_profiles(&self, account: &AccountSummary) -> Vec<String> {
        self.profiles_on(&self.account_backends(account))
    }

    /// Each client version the node's enabled backends send with `account`'s
    /// sign-in, a pool sending it for every account of its provider; `None` is
    /// the built-in version, which an unset backend or no backend at all sends.
    fn client_versions_sent(&self, account: &AccountSummary) -> Vec<Option<String>> {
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

    pub(crate) fn pick(&self, needle: &str, provider: Option<&str>) -> Result<&AccountSummary> {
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

fn provider_kind_name(backend: &InferenceBackend) -> String {
    serde_json::to_value(backend.provider_kind)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default()
}

pub(crate) async fn account_rows(
    access: &ConfigAccess,
    node_did: &str,
    provider: Option<&str>,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Vec<AccountRow>> {
    let snapshot = snapshot(access, node_did).await?;
    let refusals = standing_refusals(access, node_did, &snapshot.profiles, now).await?;
    let refused_on = |backend_ids: &[&str]| {
        refusals
            .iter()
            .filter(|refusal| backend_ids.contains(&refusal.backend_id.as_str()))
            .cloned()
            .collect::<Vec<_>>()
    };
    let mut rows = Vec::new();
    for account in snapshot
        .accounts
        .iter()
        .filter(|account| provider.is_none_or(|provider| account.provider == provider))
    {
        let kind = BackendProviderKind::ALL
            .into_iter()
            .find(|kind| kind.oauth_provider() == Some(account.provider.as_str()));
        let usage = kind
            .filter(|_| account.enabled)
            .map(|kind| usage_view(None, kind, now));
        rows.push(AccountRow {
            provider: account.provider.clone(),
            label: account.label.clone(),
            identity: account.identity.clone(),
            plan: account.plan.clone(),
            status: if account.enabled {
                "enabled"
            } else {
                "disabled"
            }
            .to_owned(),
            default: account.default,
            credential_id: Some(account.credential_id.clone()),
            account_ref: account.account_ref.clone(),
            backend_id: None,
            profiles: snapshot.account_profiles(account),
            refusals: refused_on(&snapshot.account_backends(account)),
            usage,
            read: None,
        });
    }
    if provider.is_some() {
        return Ok(rows);
    }
    for backend in &snapshot.backends {
        let status = match backend_account(backend, &snapshot.accounts) {
            Some(Some(_)) => continue,
            Some(None) => gents_inference::auth::credential::AccountState::Missing.as_str(),
            None if backend.enabled => "enabled",
            None => "disabled",
        };
        let usage = if status == "enabled" {
            Some(usage_view(None, backend.provider_kind, now))
        } else {
            None
        };
        rows.push(AccountRow {
            provider: provider_kind_name(backend),
            label: backend.name.clone(),
            identity: None,
            plan: None,
            status: status.to_owned(),
            default: false,
            credential_id: None,
            account_ref: backend.auth.oauth_account_ref().map(str::to_owned),
            backend_id: Some(backend.backend_id.clone()),
            profiles: snapshot.profiles_on(&[backend.backend_id.as_str()]),
            refusals: refused_on(&[backend.backend_id.as_str()]),
            usage,
            read: None,
        });
    }
    Ok(rows)
}

/// An unresponsive runtime must not leave the interactive usage request pending
/// indefinitely after the signed command has been sent.
pub async fn request_usage_reads(
    identity: &dyn gents_store::identity::NodeIdentity,
    graphql: &gents_store::config_client::GraphqlEndpoint,
    trigger: UsageTrigger,
    provider: Option<&str>,
) -> Result<UsageReads> {
    let command = UsageReadCommand::signed(identity, trigger, provider).await?;
    let mut url = reqwest::Url::parse(graphql.url()).context("parsing runtime GraphQL endpoint")?;
    url.set_path("/accounts/usage/read");
    url.set_query(None);
    url.set_fragment(None);
    let access = gents_store::config_client::ConfigAccess::Graphql(graphql.clone());
    anyhow::ensure!(
        access.actor_did().as_deref() == Some(identity.did()),
        "usage request actor does not match its signer"
    );
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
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
            reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN
        ) {
            return Err(
                gents_store::config_client::ConfigClientError::HttpOperationStatus {
                    operation: "runtime usage request",
                    status,
                }
                .into(),
            );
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

pub(crate) fn attach_reads(rows: &mut [AccountRow], reads: &UsageReads, node_did: &str) {
    if reads.node_did != node_did {
        return;
    }
    for read in &reads.reads {
        let row = rows.iter_mut().find(|row| match &read.backend_id {
            Some(backend_id) => row.backend_id.as_ref() == Some(backend_id),
            None => {
                row.backend_id.is_none()
                    && row.provider == read.provider
                    && row.account_ref == read.account_ref
            }
        });
        if let Some(row) = row {
            row.read = Some(read.outcome.clone());
            row.usage = read.usage.clone();
        }
    }
}

pub(crate) async fn list_with_usage(
    access: &ConfigAccess,
    home: &std::path::Path,
    node_did: &str,
    provider: Option<&str>,
    refresh: bool,
    now: chrono::DateTime<chrono::Utc>,
    warnings: &mut impl Write,
) -> Result<Vec<AccountRow>> {
    let reads = match access {
        ConfigAccess::Graphql(graphql) => {
            let trigger = if refresh {
                UsageTrigger::Refresh
            } else {
                UsageTrigger::Open
            };
            let requested = async {
                let identity = gents_service::home_state::client_identity_for(home).await?;
                request_usage_reads(&identity, graphql, trigger, provider).await
            }
            .await;
            match requested {
                Ok(reads) => Some(reads),
                Err(error) if refresh => return Err(error),
                Err(error) => {
                    writeln!(warnings, "usage not read: {error:#}")?;
                    None
                }
            }
        }
        ConfigAccess::Local(_) => {
            anyhow::ensure!(
                !refresh,
                "usage refresh runs in the runtime; start it with `gents runtime server` or list without --refresh"
            );
            None
        }
    };
    let mut rows = account_rows(access, node_did, provider, now).await?;
    if let Some(reads) = reads {
        attach_reads(&mut rows, &reads, node_did);
    }
    Ok(rows)
}

pub(crate) fn short_duration(secs: i64) -> String {
    let secs = secs.max(0); // a replicated clock may run ahead
    let (days, hours, minutes) = (secs / 86_400, secs % 86_400 / 3_600, secs % 3_600 / 60);
    match (days, hours, minutes) {
        (0, 0, 0) => "<1m".to_owned(),
        (0, 0, minutes) => format!("{minutes}m"),
        (0, hours, 0) => format!("{hours}h"),
        (0, hours, minutes) => format!("{hours}h{minutes}m"),
        (days, 0, _) => format!("{days}d"),
        (days, hours, _) => format!("{days}d{hours}h"),
    }
}

fn usage_cells(row: &AccountRow) -> Vec<[String; 5]> {
    let dash = || "-".to_owned();
    let Some(usage) = &row.usage else {
        return vec![std::array::from_fn(|_| dash())];
    };
    let reason = match &row.read {
        Some(UsageRead::Unavailable(reason)) => Some(reason.as_str()),
        _ => usage.read_error.as_deref(),
    }
    .map(|reason| format!("(read: {reason})"));
    if usage.windows.is_empty() {
        return vec![[
            dash(),
            usage.note.as_deref().unwrap_or("unknown").to_owned(),
            dash(),
            reason.unwrap_or_else(dash),
            dash(),
        ]];
    }
    usage
        .windows
        .iter()
        .enumerate()
        .map(|(index, window)| {
            let label = match window
                .window_minutes
                .map(|minutes| short_duration(minutes * 60))
            {
                Some(short) if short != window.label => format!("{} ({short})", window.label),
                _ => window.label.clone(),
            };
            let resets = window.resets_at.map_or_else(dash, |at| {
                format!(
                    "{} (in {})",
                    at.format("%Y-%m-%d %H:%MZ"),
                    short_duration(window.resets_in_secs.unwrap_or_default())
                )
            });
            let source = match window.source {
                gents_inference::usage_observation::account_usage::UsageSource::Header => "headers",
                gents_inference::usage_observation::account_usage::UsageSource::Endpoint => "read",
                gents_inference::usage_observation::account_usage::UsageSource::Error => "rejected",
            };
            let source = match (&reason, index) {
                (Some(reason), 0) => format!("{source} {reason}"),
                _ => source.to_owned(),
            };
            let mut age = short_duration(window.age_secs);
            if window.last_known {
                age.push_str(", last known");
            }
            [
                label,
                format!("{}%", window.used_pct.round()),
                resets,
                source,
                age,
            ]
        })
        .collect()
}

/// A standing refusal first, in the usage columns: the refused model and the
/// window the provider stated, its counter, its reset, and how long ago it
/// refused.
fn refusal_cells(row: &AccountRow, now: chrono::DateTime<chrono::Utc>) -> Vec<[String; 5]> {
    row.refusals
        .iter()
        .map(|refusal| {
            let window = match refusal.statement.window_minutes {
                Some(minutes) => format!(
                    "{} ({})",
                    refusal.model,
                    short_duration(i64::try_from(minutes).unwrap_or(i64::MAX / 60) * 60)
                ),
                None => refusal.model.clone(),
            };
            let used = match (
                refusal.statement.tokens_used,
                refusal.statement.tokens_limit,
            ) {
                (Some(used), Some(limit)) => format!("{used}/{limit} tokens"),
                _ => "refused".to_owned(),
            };
            let resets = refusal.resets_at.map_or_else(
                || "not reported".to_owned(),
                |at| at.format("%Y-%m-%d %H:%MZ").to_string(),
            );
            [
                window,
                used,
                resets,
                "usage limit".to_owned(),
                short_duration((now - refusal.refused_at).num_seconds()),
            ]
        })
        .collect()
}

pub(crate) fn render_table(rows: &[AccountRow], now: chrono::DateTime<chrono::Utc>) -> String {
    let headers = [
        "PROVIDER", "LABEL", "IDENTITY", "PLAN", "STATUS", "DEFAULT", "PROFILES", "WINDOW", "USED",
        "RESETS", "SOURCE", "AGE",
    ];
    let cell = |value: Option<&str>| {
        value
            .filter(|value| !value.trim().is_empty())
            .unwrap_or("-")
            .to_owned()
    };
    let mut lines: Vec<Vec<String>> = vec![headers.map(str::to_owned).to_vec()];
    for row in rows {
        let account = [
            row.provider.clone(),
            row.label.clone(),
            cell(row.identity.as_deref()),
            cell(row.plan.as_deref()),
            row.status.clone(),
            if row.default { "yes" } else { "-" }.to_owned(),
            cell(Some(&row.profiles.join(","))),
        ];
        let cells = refusal_cells(row, now).into_iter().chain(usage_cells(row));
        for (index, usage) in cells.enumerate() {
            let lead = if index == 0 {
                account.clone()
            } else {
                Default::default()
            };
            lines.push(lead.into_iter().chain(usage).collect());
        }
    }
    let mut widths = vec![0; headers.len()];
    for line in &lines {
        for (width, value) in widths.iter_mut().zip(line) {
            *width = (*width).max(value.chars().count());
        }
    }
    lines
        .iter()
        .map(|cells| {
            let mut line = cells
                .iter()
                .zip(&widths)
                .map(|(value, &width)| format!("{value:<width$}"))
                .collect::<Vec<_>>()
                .join("  ");
            line.truncate(line.trim_end().len());
            line + "\n"
        })
        .collect()
}

pub(crate) async fn resolve_account(
    access: &ConfigAccess,
    node_did: &str,
    account: &str,
    provider: Option<&str>,
) -> Result<AccountSummary> {
    Ok(snapshot(access, node_did)
        .await?
        .pick(account, provider)?
        .clone())
}

pub(crate) async fn label_account(
    access: &ConfigAccess,
    node_did: &str,
    account: &str,
    provider: Option<&str>,
    label: &str,
) -> Result<Value> {
    let account = resolve_account(access, node_did, account, provider).await?;
    gents_inference::auth::credential::set_account_label(
        access,
        node_did,
        &account.credential_id,
        label,
    )
    .await?;
    Ok(json!({
        "credential_id": account.credential_id,
        "provider": account.provider,
        "label": gents_inference::auth::credential::validate_account_label(label)?,
    }))
}

async fn warn_profiles(
    access: &ConfigAccess,
    node_did: &str,
    account: &str,
    provider: Option<&str>,
    warnings: &mut impl Write,
) -> Result<()> {
    let snapshot = snapshot(access, node_did).await?;
    let profiles = snapshot.account_profiles(snapshot.pick(account, provider)?);
    if !profiles.is_empty() {
        writeln!(
            warnings,
            "These profiles use this account and fail their next turn until moved to another \
             backend: {}",
            profiles.join(", ")
        )?;
    }
    Ok(())
}

pub(crate) async fn disable_account(
    access: &ConfigAccess,
    node_did: &str,
    account: &str,
    provider: Option<&str>,
    warnings: &mut impl Write,
) -> Result<Value> {
    warn_profiles(access, node_did, account, provider, warnings).await?;
    let snapshot = snapshot(access, node_did).await?;
    let account = snapshot.pick(account, provider)?;
    gents_inference::auth::credential::set_account_enabled(
        access,
        node_did,
        &account.credential_id,
        false,
    )
    .await?;
    Ok(json!({
        "credential_id": account.credential_id,
        "provider": account.provider,
        "label": account.label,
        "enabled": false,
        "profiles": snapshot.account_profiles(account),
    }))
}

pub async fn remove_account(
    access: &ConfigAccess,
    node_did: &str,
    account: &str,
    provider: Option<&str>,
    confirmed: bool,
) -> Result<Value> {
    let snapshot = snapshot(access, node_did).await?;
    let account = snapshot.pick(account, provider)?.clone();
    anyhow::ensure!(
        confirmed,
        "removing an account asks for confirmation; pass --yes when not running in a terminal"
    );
    let removal = gents_inference::operations::remove_account(access, node_did, &account)
        .await
        .map_err(|error| {
            super::config::inference_failure::InferenceFailure::new(
                error,
                gents_protocol::operations::inference::InferenceDocument::Backend,
                "update",
            )
        })?;
    Ok(json!({
        "removed": account.credential_id,
        "provider": account.provider,
        "label": account.label,
        "profiles": snapshot.account_profiles(&account),
        "deleted_backends": removal.deleted_backends,
        "kept_backends": removal.kept_backends,
    }))
}

pub(crate) async fn probe_each_account<F, Fut>(
    access: &ConfigAccess,
    node_did: &str,
    provider: &str,
    probe: F,
) -> Result<Vec<String>>
where
    F: Fn(gents_inference::auth::credential::OAuthCredential, Option<String>) -> Fut,
    Fut: std::future::Future<Output = Result<String>>,
{
    let mut blocks = Vec::new();
    let mut failed = Vec::new();
    let snapshot = snapshot(access, node_did).await?;
    for account in snapshot
        .accounts
        .iter()
        .filter(|account| account.provider == provider)
    {
        if !account.enabled {
            blocks.push(format!("{}: disabled, not probed", account.label));
            continue;
        }
        let credential = gents_inference::auth::credential::resolve_oauth_credential(
            access,
            node_did,
            provider,
            gents_inference::auth::credential::AccountPick::Reference(
                account.account_ref.as_deref(),
            ),
        )
        .await?;
        for version in snapshot.client_versions_sent(account) {
            let label = match &version {
                Some(version) => format!("{} (client version {version})", account.label),
                None => account.label.clone(),
            };
            let probed = match &credential {
                Some(credential) => probe(credential.clone(), version).await,
                None => Err(anyhow::anyhow!("the account is no longer stored")),
            };
            match probed {
                Ok(text) => blocks.push(format!("{label}\n{text}")),
                Err(error) => {
                    blocks.push(format!("{label}: probe failed: {error:#}"));
                    failed.push(label);
                }
            }
        }
    }
    anyhow::ensure!(
        failed.is_empty(),
        "{}\n\nprobe failed for: {}",
        blocks.join("\n\n"),
        failed.join(", ")
    );
    Ok(blocks)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(account_ref: Option<&str>) -> AccountSummary {
        AccountSummary {
            credential_id: format!("xai-oauth:did:key:zNode:{account_ref:?}"),
            provider: gents_inference::clients::xai_grok::XAI_OAUTH_PROVIDER.into(),
            account_ref: account_ref.map(str::to_owned),
            label: account_ref.unwrap_or("original").into(),
            identity: None,
            plan: None,
            enabled: true,
            default: account_ref.is_none(),
            access_token_expires_at: chrono::Utc::now(),
            connected_at: None,
        }
    }

    fn backend(
        id: &str,
        auth: Value,
        client_version: Option<&str>,
        enabled: bool,
    ) -> InferenceBackend {
        serde_json::from_value(json!({
            "node_did": "did:key:zNode", "backend_id": id, "name": id,
            "provider_kind": "XaiGrokOAuth", "endpoint": "https://cli-chat-proxy.grok.com/v1",
            "auth": auth, "client_version": client_version, "enabled": enabled,
        }))
        .unwrap()
    }

    #[test]
    fn a_probe_sends_each_version_the_accounts_backends_send() {
        let snapshot = Snapshot {
            accounts: vec![account(None), account(Some("second"))],
            backends: vec![
                backend(
                    "original",
                    json!({"kind": "node_oauth"}),
                    Some("2.0.0"),
                    true,
                ),
                backend(
                    "second",
                    json!({"kind": "node_oauth", "account_ref": "second"}),
                    None,
                    true,
                ),
                backend(
                    "pool",
                    json!({"kind": "node_oauth_pool", "allow_overage": false}),
                    Some("3.0.0"),
                    true,
                ),
                backend("off", json!({"kind": "node_oauth"}), Some("4.0.0"), false),
            ],
            profiles: Vec::new(),
        };
        assert_eq!(
            snapshot.client_versions_sent(&snapshot.accounts[0]),
            [Some("2.0.0".to_owned()), Some("3.0.0".to_owned())]
        );
        assert_eq!(
            snapshot.client_versions_sent(&snapshot.accounts[1]),
            [None, Some("3.0.0".to_owned())]
        );
        let unserved = Snapshot {
            backends: Vec::new(),
            ..snapshot
        };
        assert_eq!(unserved.client_versions_sent(&unserved.accounts[0]), [None]);
    }
}
