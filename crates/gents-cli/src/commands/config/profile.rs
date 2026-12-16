use super::inference_failure::InferenceFailure;
use crate::cli::output_format::OutputFormat;
use crate::cli::{
    ConfigListArgs, ConfigShowArgs, InferenceProfileSetAccountArgs, InferenceProfileSetArgs,
};
use crate::commands::accounts::{snapshot, Snapshot};
use crate::config_writes::ConfigAccess;
use anyhow::{Context, Result};
use gents_documents::InferenceProfile;
use gents_inference::auth::credential::{
    backend_account, serving_account, AccountState, AccountSummary, ServingAccount,
};
use gents_protocol::operations::inference::{DocumentWrite, InferenceDocument, WriteMode};
use serde_json::{json, Value};

pub(super) async fn inference_profile_set(args: InferenceProfileSetArgs) -> Result<()> {
    let contents =
        std::fs::read(&args.file).with_context(|| format!("reading {}", args.file.display()))?;
    let (access, _) =
        crate::resolve_config_access(args.home.as_deref(), args.graphql.as_deref()).await?;
    let output = set_profile(
        &access,
        &contents,
        args.account.as_deref(),
        args.provider.as_deref(),
    )
    .await?;
    if let Some(warnings) = output.get("warnings").and_then(Value::as_array) {
        for warning in warnings.iter().filter_map(Value::as_str) {
            eprintln!("warning: {warning}");
        }
    }
    crate::print_json(&output)
}

pub(super) async fn profile_set_account(args: InferenceProfileSetAccountArgs) -> Result<()> {
    let (access, node_did) = target(args.home.as_deref(), args.graphql.as_deref()).await?;
    let slots = bound_slots(
        args.home.as_deref(),
        args.graphql.as_deref(),
        &node_did,
        &args.profile,
    )?;
    let output = match args.account.as_deref() {
        None => {
            list_candidates(
                &access,
                &gents_service::home_state::resolve_home_dir(args.home.as_deref()),
                &node_did,
                &args.profile,
                &slots,
            )
            .await?
        }
        Some(account) => {
            set_account(
                &access,
                &node_did,
                &args.profile,
                account,
                args.provider.as_deref(),
                args.with_compaction,
                &slots,
            )
            .await?
        }
    };
    crate::print_json(&output)
}

pub(crate) fn bound_slots(
    home: Option<&std::path::Path>,
    graphql: Option<&str>,
    node_did: &str,
    profile_id: &str,
) -> Result<Vec<String>> {
    if graphql.is_some() {
        return Ok(Vec::new());
    }
    gents_pack::plugin::store::bound_to_profile(
        &gents_service::home_state::resolve_home_dir(home),
        node_did,
        profile_id,
    )
}

async fn list_candidates(
    access: &ConfigAccess,
    home: &std::path::Path,
    node_did: &str,
    profile_id: &str,
    plugin_slots: &[String],
) -> Result<Value> {
    let observations = if let ConfigAccess::Graphql(graphql) = access {
        let identity = gents_service::home_state::client_identity_for(home).await?;
        crate::commands::accounts::request_usage_reads(
            &identity,
            graphql,
            gents_inference::usage_observation::UsageTrigger::Cached,
            None,
        )
        .await
        .ok()
        .filter(|read| read.node_did == node_did)
        .map(|read| read.reads)
        .unwrap_or_default()
    } else {
        Vec::new()
    };
    let plan = gents_inference::profile_switch::switch_candidates(
        access,
        node_did,
        profile_id,
        plugin_slots,
        chrono::Utc::now(),
        &observations,
    )
    .await?;
    Ok(serde_json::to_value(plan)?)
}

async fn set_profile(
    access: &ConfigAccess,
    contents: &[u8],
    account: Option<&str>,
    provider: Option<&str>,
) -> Result<Value> {
    let fail = |error| InferenceFailure::new(error, InferenceDocument::Profile, "update");
    let mut value: Value =
        serde_json::from_slice(contents).context("decoding canonical InferenceProfile document")?;
    let (node_did, _) =
        DocumentWrite::from_document(InferenceDocument::Profile, &value, WriteMode::Put)
            .map_err(fail)?;
    let before = snapshot(access, &node_did).await?;
    if account.is_some() || provider.is_some() {
        let summary = match (account, provider) {
            (Some(account), provider) => before.pick(account, provider)?,
            (None, Some(provider)) => before
                .accounts
                .iter()
                .find(|account| account.provider == provider && account.default)
                .with_context(|| {
                    gents_inference::auth::credential::enabled_accounts_note(
                        provider,
                        &before.accounts,
                    )
                })?,
            (None, None) => unreachable!("guarded above"),
        };
        let backend_id = account_backend(&before, summary)?;
        match value["backend_id"].as_str() {
            Some(named) if named != backend_id => anyhow::bail!(
                "the file names backend {named:?}, but account {:?} runs on {backend_id:?}; \
                 drop backend_id from the file or the account flags",
                summary.label
            ),
            _ => value["backend_id"] = json!(backend_id),
        }
    }
    let (_, write) =
        DocumentWrite::from_document(InferenceDocument::Profile, &value, WriteMode::Put)
            .map_err(fail)?;
    let effective_backend = value
        .get("backend_id")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| {
            before
                .profiles
                .iter()
                .find(|stored| stored.profile_id == write.id)
                .map(|stored| stored.backend_id.clone())
        });
    if let Some(backend_id) = effective_backend.as_deref() {
        let moved = !before
            .profiles
            .iter()
            .any(|stored| stored.profile_id == write.id && stored.backend_id == backend_id);
        if let Some(ServingAccount {
            label,
            state,
            provider: Some(provider),
        }) = before
            .backends
            .iter()
            .find(|backend| backend.backend_id == backend_id)
            .map(|backend| serving_account(backend, &before.accounts))
        {
            anyhow::ensure!(
                !moved || state == AccountState::Enabled,
                "account {label:?} is {}; {}",
                state.as_str(),
                gents_inference::auth::credential::enabled_accounts_note(
                    provider,
                    &before.accounts
                )
            );
        }
    }
    let receipt = gents_inference::operations::write(access, &node_did, &write)
        .await
        .map_err(fail)?;
    let after = snapshot(access, &node_did).await?;
    let profile = after
        .profiles
        .iter()
        .find(|stored| stored.profile_id == write.id)
        .context("written profile missing")?;
    let serving = after
        .backends
        .iter()
        .find(|backend| backend.backend_id == profile.backend_id)
        .map(|backend| serving_account(backend, &after.accounts));
    let mut output = json!({"doc_id":receipt.doc_id,"node_did":profile.node_did,"profile_id":profile.profile_id,"backend_id":profile.backend_id,"model_name":profile.model_name,"created":receipt.created,"changed":receipt.changed});
    if let Some(serving) = serving {
        output["account"] = serde_json::to_value(serving)?;
    }
    if account.is_none() && provider.is_some() {
        output["picked"] = json!("default");
    }
    if let Some(backend) = after
        .backends
        .iter()
        .find(|backend| backend.backend_id == profile.backend_id)
    {
        let observation =
            crate::shared::load_backend_observation(access, &node_did, &profile.backend_id)
                .await
                .ok();
        if let Some(warning) = gents_inference::resolved::profile_reasoning_effort_warning(
            backend,
            profile,
            observation.as_ref(),
        ) {
            output["warnings"] = json!([warning]);
        }
    }
    Ok(output)
}

async fn set_account(
    access: &ConfigAccess,
    node_did: &str,
    profile_id: &str,
    account: &str,
    provider: Option<&str>,
    with_compaction: bool,
    plugin_slots: &[String],
) -> Result<Value> {
    let backend_id = backend_for_account(access, node_did, account, provider).await?;
    let receipt = gents_inference::profile_switch::switch_profile_account(
        access,
        node_did,
        profile_id,
        &backend_id,
        with_compaction,
        plugin_slots,
    )
    .await?;
    Ok(serde_json::to_value(receipt)?)
}

pub(crate) async fn backend_for_account(
    access: &ConfigAccess,
    node_did: &str,
    account: &str,
    provider: Option<&str>,
) -> Result<String> {
    let snapshot = snapshot(access, node_did).await?;
    match snapshot.pick(account, provider) {
        Ok(summary) => account_backend(&snapshot, summary),
        Err(error) => snapshot
            .backends
            .iter()
            .find(|backend| {
                backend_account(backend, &snapshot.accounts).is_none()
                    && (backend.backend_id == account || backend.name == account)
            })
            .map(|backend| backend.backend_id.clone())
            .ok_or(error),
    }
}

fn account_backend(snapshot: &Snapshot, account: &AccountSummary) -> Result<String> {
    let backends: Vec<_> = snapshot
        .backends
        .iter()
        .filter(|backend| {
            matches!(
                backend_account(backend, std::slice::from_ref(account)),
                Some(Some(_))
            )
        })
        .map(|backend| backend.backend_id.clone())
        .collect();
    match backends.as_slice() {
        [one] => Ok(one.clone()),
        [] if account.account_ref.is_some() => anyhow::bail!(
            "account {:?} has no backend; signing in again does not restore it, so create one \
             with `gents config backend set`",
            account.label
        ),
        [] => anyhow::bail!(
            "account {:?} has no backend; create one with `gents config backend set`",
            account.label
        ),
        many => anyhow::bail!(
            "account {:?} runs several backends: {}; name one as backend_id in the profile file",
            account.label,
            many.join(", ")
        ),
    }
}

pub(super) async fn target(
    home: Option<&std::path::Path>,
    graphql: Option<&str>,
) -> Result<(gents_store::config_client::ConfigAccess, String)> {
    let (access, _) = crate::resolve_config_access(home, graphql).await?;
    let node_did =
        super::binding::resolve_target_node_did(None, None, home, graphql, Some(&access)).await?;
    Ok((access, node_did))
}

pub(super) async fn profile_list(args: ConfigListArgs) -> Result<()> {
    let (access, node_did) = target(args.home.as_deref(), args.graphql.as_deref()).await?;
    let rows = profile_rows(&access, &node_did, None).await?;
    match args.output.ensure_supported(
        "config profile list",
        &[OutputFormat::Table, OutputFormat::Json],
    )? {
        OutputFormat::Json => crate::print_json(&json!({
            "collection": gents_store::collection::Collection::InferenceProfile.graphql_type(),
            "count": rows.len(),
            "items": rows,
        })),
        _ => {
            print!("{}", render_profile_table(&rows));
            Ok(())
        }
    }
}

pub(super) async fn profile_show(args: ConfigShowArgs) -> Result<()> {
    let id = crate::request_helpers::resolve_dual_id(
        "profile",
        "--id",
        args.id.as_deref(),
        args.id_flag.as_deref(),
    )?;
    args.output
        .ensure_supported("config profile show", &[OutputFormat::Json])?;
    let (access, node_did) = target(args.home.as_deref(), args.graphql.as_deref()).await?;
    let row = profile_rows(&access, &node_did, Some(&id))
        .await?
        .into_iter()
        .next()
        .with_context(|| format!("not found: InferenceProfile {node_did:?}/{id:?}"))?;
    if let Some(warning) = profile_effort_warning(&access, &node_did, &row).await {
        eprintln!("warning: {warning}");
    }
    crate::print_json(&row)
}

async fn profile_rows(
    access: &ConfigAccess,
    node_did: &str,
    id: Option<&str>,
) -> Result<Vec<Value>> {
    let mut rows =
        super::crud::query_collection(access, super::crud::PROFILE_SPEC, node_did, id).await?;
    rows.sort_by(|a, b| a["profile_id"].as_str().cmp(&b["profile_id"].as_str()));
    let snapshot = snapshot(access, node_did).await?;
    for row in &mut rows {
        if let Some(backend) = snapshot
            .backends
            .iter()
            .find(|backend| row["backend_id"].as_str() == Some(backend.backend_id.as_str()))
        {
            row["account"] = serde_json::to_value(serving_account(backend, &snapshot.accounts))?;
        }
    }
    Ok(rows)
}

fn render_profile_table(rows: &[Value]) -> String {
    let headers = ["ID", "ENABLED", "NAME", "ACCOUNT"].map(str::to_owned);
    let text = |value: &Value| value.as_str().map(str::trim).unwrap_or_default().to_owned();
    let rendered: Vec<[String; 4]> = rows
        .iter()
        .map(|row| {
            [
                text(&row["profile_id"]),
                row["enabled"]
                    .as_bool()
                    .map(|on| on.to_string())
                    .unwrap_or_default(),
                Some(text(&row["display_name"]))
                    .filter(|name| !name.is_empty())
                    .unwrap_or_else(|| text(&row["name"])),
                match (
                    row["account"]["label"].as_str(),
                    row["account"]["state"].as_str(),
                ) {
                    (Some(label), Some(state)) => format!("{label} ({state})"),
                    _ => String::new(),
                },
            ]
        })
        .collect();
    let mut widths = headers.clone().map(|header| header.len());
    for row in &rendered {
        for (width, value) in widths.iter_mut().zip(row) {
            *width = (*width).max(value.chars().count());
        }
    }
    let line = |cells: &[String; 4]| {
        let line = cells
            .iter()
            .zip(widths)
            .map(|(value, width)| format!("{value:<width$}"))
            .collect::<Vec<_>>()
            .join("  ");
        line.trim_end().to_owned() + "\n"
    };
    std::iter::once(line(&headers))
        .chain(std::iter::once(line(
            &widths.map(|width| "-".repeat(width)),
        )))
        .chain(rendered.iter().map(line))
        .collect()
}

pub(super) async fn profile_effort_warning(
    access: &crate::config_writes::ConfigAccess,
    node_did: &str,
    row: &serde_json::Value,
) -> Option<String> {
    let mut row = row.clone();
    row.as_object_mut()?.remove("_docID");
    row.as_object_mut()?.remove("account");
    let profile: InferenceProfile = gents_documents::decode_desired_state_document(&row).ok()?;
    profile.reasoning_effort?;
    let backend = super::crud::load_one(
        access,
        super::crud::BACKEND_SPEC,
        node_did,
        &profile.backend_id,
    )
    .await
    .ok()?;
    let backend = gents_documents::InferenceBackend::from_value(&backend).ok()?;
    let observation =
        crate::shared::load_backend_observation(access, node_did, &profile.backend_id)
            .await
            .ok();
    gents_inference::resolved::profile_reasoning_effort_warning(
        &backend,
        &profile,
        observation.as_ref(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[nuclei::test]
    async fn profile_show_warns_when_an_xai_effort_will_not_be_sent() {
        let (access, owner) = gents_host::test_support::seed_unsent_xai_effort().await;
        let owner = owner.as_str();
        let mut row =
            super::super::crud::load_one(&access, super::super::crud::PROFILE_SPEC, owner, "grok")
                .await
                .unwrap();
        row["account"] = serde_json::json!({"label": "xAI key", "state": "enabled"});
        let warning = profile_effort_warning(&access, owner, &row)
            .await
            .expect("warning");
        assert!(warning.contains("profile grok"), "{warning}");
    }

    #[nuclei::test]
    async fn set_profile_warns_when_reasoning_effort_is_outside_discovered_set() {
        let (access, _, _) = seeded().await;
        let snapshot = crate::commands::accounts::snapshot(&access, DID)
            .await
            .unwrap();
        let backend = snapshot
            .backends
            .into_iter()
            .find(|b| b.backend_id == "openai")
            .unwrap();
        let catalog = gents_documents::BackendModelCatalog {
            node_did: None,
            observed_at: "2026-01-01T00:00:00Z".into(),
            models: vec![gents_documents::AdvertisedModel {
                model_name: "glm-5.4".into(),
                display_name: None,
                context_window: None,
                max_context_window: None,
                max_output_tokens: None,
                reasoning_efforts: Some(vec![
                    gents_documents::inference_defaults::ReasoningEffort::Low,
                    gents_documents::inference_defaults::ReasoningEffort::High,
                    gents_documents::inference_defaults::ReasoningEffort::Max,
                ]),
            }],
        };
        access
            .transact_write("test.profile.catalog", |txn| {
                let backend = &backend;
                let catalog = catalog.clone();
                Box::pin(async move {
                    gents_inference::backends::registry::record_model_catalog_in_txn(
                        txn, backend, catalog,
                    )
                    .await
                })
            })
            .await
            .unwrap();
        let body = serde_json::to_vec(&json!({
            "node_did": DID,
            "profile_id": "opencode-coder",
            "backend_id": "openai",
            "model_name": "glm-5.4",
            "reasoning_effort": "medium",
        }))
        .unwrap();
        let output = set_profile(&access, &body, None, None).await.unwrap();
        let warnings = output["warnings"]
            .as_array()
            .expect("save must emit a warning for an unsupported reasoning effort");
        assert_eq!(warnings.len(), 1);
        assert_eq!(
            warnings[0].as_str().unwrap(),
            "profile opencode-coder: reasoning_effort 'medium' isn't accepted by glm-5.4; it accepts low, high or max"
        );
    }
    const DID: &str = gents_session::test_support::lineage_fixtures::FIXTURE_DID;
    const CLAUDE: &str = "claude-subscription";

    fn agent(name: &str) -> gents_protocol::agent_identity::AgentIdentityBinding {
        gents_host::test_support::fixture_agent_named(name)
    }

    /// The named fixture Agents' DIDs in DID order.
    fn agent_dids<const N: usize>(names: [&str; N]) -> Vec<String> {
        let mut dids: Vec<String> = names.iter().map(|name| agent(name).agent_did).collect();
        dids.sort();
        dids
    }

    fn claude_sign_in(who: &str) -> gents_inference::auth::credential::OAuthCredential {
        gents_inference::auth::claude::credential_from_login_tokens(
            DID,
            CLAUDE,
            &gents_inference::auth::claude::ClaudeLoginTokens {
                access_token: "access-SECRET".into(),
                refresh_token: format!("refresh-SECRET-{who}"),
                expires_in: Some(3600),
                scope: None,
                account_id: Some(format!("IDENTITY-{who}")),
                organization_uuid: Some("org-1".into()),
                account_uuid: Some(format!("account-{who}")),
            },
            chrono::Utc::now(),
        )
    }

    fn backend(backend_id: &str, name: &str, provider_kind: &str, auth: Value) -> Value {
        let endpoint = if provider_kind == "ClaudeCliSubscription" {
            "claude-cli://subscription"
        } else {
            "http://127.0.0.1:1/v1"
        };
        json!({"node_did": DID, "backend_id": backend_id, "name": name,
            "provider_kind": provider_kind, "endpoint": endpoint, "auth": auth})
    }

    async fn write_profile(access: &ConfigAccess, profile_id: &str, backend_id: &str) {
        let profile = serde_json::from_value(json!({
            "node_did": DID, "profile_id": profile_id, "backend_id": backend_id,
            "model_name": "model-x",
        }))
        .unwrap();
        gents_documents::write_inference_profile_document(
            access,
            &profile,
            &gents_inference::resolved::ProviderProfilePolicy,
        )
        .await
        .unwrap();
    }

    async fn seeded() -> (ConfigAccess, String, String) {
        use gents_inference::auth::credential::{set_account_enabled, store_sign_in};
        let served = gents_host::test_support::served_config(json!({})).await;
        let user = served.user.held_client_signing_capability().unwrap().did();
        let access =
            ConfigAccess::local_as(served.node.clone(), ::identity::Did::new(user).unwrap())
                .with_client_signed_writes_through(served.user.clone())
                .unwrap();
        for value in [
            backend(
                "claude",
                "Claude",
                "ClaudeCliSubscription",
                json!({"kind": "node_oauth"}),
            ),
            backend(
                "gone",
                "Gone",
                "ClaudeCliSubscription",
                json!({"kind": "node_oauth", "account_ref": "acct-other"}),
            ),
            backend(
                "openai",
                "OpenAI",
                "OpenAiCompatible",
                json!({"kind": "api_key", "key": "key-SECRET"}),
            ),
        ] {
            gents_documents::write_inference_backend_document(
                &access,
                &serde_json::from_value(value).unwrap(),
                &gents_inference::resolved::ProviderProfilePolicy,
            )
            .await
            .unwrap();
        }
        gents_inference::auth::credential::upsert_oauth_credential_on(
            &access,
            &claude_sign_in("a"),
        )
        .await
        .unwrap();
        let b = store_sign_in(&access, claude_sign_in("b"), Some("label-b"))
            .await
            .unwrap();
        let c = store_sign_in(&access, claude_sign_in("c"), Some("label-c"))
            .await
            .unwrap();
        set_account_enabled(&access, DID, &c.credential.credential_id, false)
            .await
            .unwrap();
        let backend_of = |sign_in: &gents_inference::auth::credential::SignIn| {
            format!(
                "{CLAUDE}-{}",
                sign_in.credential.account_ref.as_deref().unwrap()
            )
        };
        let (b_backend, c_backend) = (backend_of(&b), backend_of(&c));
        for (profile_id, backend_id) in [
            ("p-original", "claude"),
            ("p-b", b_backend.as_str()),
            ("p-c", c_backend.as_str()),
            ("p-gone", "gone"),
            ("p-api", "openai"),
        ] {
            write_profile(&access, profile_id, backend_id).await;
        }
        (access, b_backend, c_backend)
    }

    fn assert_redacted(text: &str) {
        assert!(
            !text.contains("SECRET") && !text.contains("IDENTITY"),
            "{text}"
        );
    }

    #[nuclei::test]
    async fn list_and_show_name_each_profiles_account() {
        let (access, _, _) = seeded().await;
        let rows = profile_rows(&access, DID, None).await.unwrap();
        let accounts: Vec<_> = rows
            .iter()
            .map(|row| {
                (
                    row["profile_id"].as_str().unwrap(),
                    row["account"]["label"].as_str().unwrap_or("-"),
                    row["account"]["state"].as_str().unwrap_or("-"),
                )
            })
            .collect();
        assert_eq!(
            accounts,
            [
                ("p-api", "OpenAI", "enabled"),
                ("p-b", "label-b", "enabled"),
                ("p-c", "label-c", "disabled"),
                ("p-gone", "Gone", "account not on this node"),
                ("p-original", "Claude", "enabled"),
            ]
        );
        assert_redacted(&serde_json::to_string(&rows).unwrap());
        let shown = profile_rows(&access, DID, Some("p-b")).await.unwrap();
        assert_eq!(shown.len(), 1);
        assert_eq!(
            shown[0]["account"],
            json!({"label": "label-b", "state": "enabled"})
        );
    }

    #[nuclei::test]
    async fn the_missing_state_reads_the_same_in_accounts_and_profiles() {
        let (access, _, _) = seeded().await;
        let accounts =
            crate::commands::accounts::account_rows(&access, DID, None, chrono::Utc::now())
                .await
                .unwrap();
        let gone = accounts
            .iter()
            .find(|row| row.backend_id.as_deref() == Some("gone"))
            .expect("the missing-account backend row");
        let profile = profile_rows(&access, DID, Some("p-gone")).await.unwrap();
        assert_eq!(profile[0]["account"]["state"], json!(gone.status));
    }

    #[nuclei::test]
    async fn the_table_has_an_account_column() {
        let (access, _, _) = seeded().await;
        let table = render_profile_table(&profile_rows(&access, DID, None).await.unwrap());
        let mut lines = table.lines();
        assert!(lines.next().unwrap().ends_with("ACCOUNT"), "{table}");
        assert!(table.contains("label-c (disabled)"), "{table}");
        assert!(table.contains("Gone (account not on this node)"), "{table}");
        assert_redacted(&table);
    }

    async fn stored_profiles(access: &ConfigAccess) -> Vec<InferenceProfile> {
        crate::commands::accounts::snapshot(access, DID)
            .await
            .unwrap()
            .profiles
    }

    async fn stored(access: &ConfigAccess, profile_id: &str) -> Option<InferenceProfile> {
        stored_profiles(access)
            .await
            .into_iter()
            .find(|profile| profile.profile_id == profile_id)
    }

    fn file(profile_id: &str, backend_id: Option<&str>) -> Vec<u8> {
        let mut value = json!({"node_did": DID, "profile_id": profile_id, "model_name": "model-x"});
        if let Some(backend_id) = backend_id {
            value["backend_id"] = json!(backend_id);
        }
        serde_json::to_vec(&value).unwrap()
    }

    async fn disable(access: &ConfigAccess, credential_id: &str) {
        gents_inference::auth::credential::set_account_enabled(access, DID, credential_id, false)
            .await
            .unwrap();
    }

    fn original_id() -> String {
        gents_inference::auth::credential::oauth_credential_id(DID, CLAUDE)
    }

    #[nuclei::test]
    async fn set_with_an_account_uses_its_backend() {
        let (access, b_backend, _) = seeded().await;
        let mut grok = claude_sign_in("g");
        grok.provider = "xai-oauth".into();
        grok.credential_id = format!("xai-oauth:{DID}:acct-g");
        grok.account_ref = Some("acct-g".into());
        grok.label = Some("label-b".into());
        gents_inference::auth::credential::upsert_oauth_credential_on(&access, &grok)
            .await
            .unwrap();

        let output = set_profile(&access, &file("new-p", None), Some("label-b"), Some(CLAUDE))
            .await
            .unwrap();
        assert_eq!(output["backend_id"], json!(b_backend));
        assert_eq!(
            output["account"],
            json!({"label": "label-b", "state": "enabled"})
        );
        assert_eq!(
            stored(&access, "new-p").await.unwrap().backend_id,
            b_backend
        );

        let error = set_profile(&access, &file("new-q", None), Some("label-b"), None)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("pass --provider"), "{error}");
        assert!(stored(&access, "new-q").await.is_none());
    }

    #[nuclei::test]
    async fn set_with_a_provider_picks_the_default_account_and_says_so() {
        let (access, b_backend, _) = seeded().await;
        let output = set_profile(&access, &file("new-p", None), None, Some(CLAUDE))
            .await
            .unwrap();
        assert_eq!(output["backend_id"], json!("claude"));
        assert_eq!(output["picked"], json!("default"));
        disable(&access, &original_id()).await;
        let output = set_profile(&access, &file("new-q", None), None, Some(CLAUDE))
            .await
            .unwrap();
        assert_eq!(
            output["backend_id"],
            json!(b_backend),
            "never the disabled first account"
        );
        assert_eq!(
            output["account"],
            json!({"label": "label-b", "state": "enabled"})
        );
    }

    #[nuclei::test]
    async fn creating_on_an_unavailable_account_is_refused_with_the_enabled_list() {
        let (access, b_backend, _) = seeded().await;
        let error = set_profile(&access, &file("new-p", None), Some("label-c"), Some(CLAUDE))
            .await
            .unwrap_err()
            .to_string();
        for needle in ["\"label-c\"", "disabled", "\"Claude\"", "\"label-b\""] {
            assert!(error.contains(needle), "{needle}: {error}");
        }
        let error = set_profile(&access, &file("new-p", Some("gone")), None, None)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("\"Gone\" is account not on this node"),
            "{error}"
        );
        assert!(stored(&access, "new-p").await.is_none());

        disable(&access, &original_id()).await;
        let b = stored_profiles(&access).await;
        let b_id = crate::commands::accounts::snapshot(&access, DID)
            .await
            .unwrap()
            .accounts
            .into_iter()
            .find(|account| account.label == "label-b")
            .unwrap()
            .credential_id;
        disable(&access, &b_id).await;
        let error = set_profile(&access, &file("new-p", Some(&b_backend)), None, None)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("accounts login claude"), "{error}");
        assert_eq!(stored_profiles(&access).await, b, "nothing written");
    }

    #[nuclei::test]
    async fn other_edits_on_a_disabled_account_are_allowed() {
        let (access, _, c_backend) = seeded().await;
        let mut value: Value = serde_json::from_slice(&file("p-c", Some(&c_backend))).unwrap();
        value["max_output_tokens"] = json!(99);
        set_profile(&access, &serde_json::to_vec(&value).unwrap(), None, None)
            .await
            .unwrap();
        assert_eq!(
            stored(&access, "p-c").await.unwrap().max_output_tokens,
            Some(99)
        );
    }

    #[nuclei::test]
    async fn a_file_naming_another_backend_conflicts_with_account() {
        let (access, _, _) = seeded().await;
        let error = set_profile(
            &access,
            &file("new-p", Some("openai")),
            Some("label-b"),
            Some(CLAUDE),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(error.contains("openai"), "{error}");
        assert!(stored(&access, "new-p").await.is_none());
    }

    #[nuclei::test]
    async fn an_account_with_several_backends_is_ambiguous() {
        let (access, _, _) = seeded().await;
        gents_documents::write_inference_backend_document(
            &access,
            &serde_json::from_value(backend(
                "claude-2",
                "Claude 2",
                "ClaudeCliSubscription",
                json!({"kind": "node_oauth"}),
            ))
            .unwrap(),
            &gents_inference::resolved::ProviderProfilePolicy,
        )
        .await
        .unwrap();
        let error = set_profile(&access, &file("new-p", None), Some("Claude"), Some(CLAUDE))
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("claude") && error.contains("claude-2"),
            "{error}"
        );
        assert!(stored(&access, "new-p").await.is_none());
    }

    #[nuclei::test]
    async fn set_account_moves_only_the_backend() {
        let (access, b_backend, _) = seeded().await;
        let before = stored(&access, "p-original").await.unwrap();
        let output = set_account(
            &access,
            DID,
            "p-original",
            "label-b",
            Some(CLAUDE),
            false,
            &[],
        )
        .await
        .unwrap();
        assert_eq!(
            output["account"],
            json!({"label": "label-b", "state": "enabled"})
        );
        let after = stored(&access, "p-original").await.unwrap();
        assert_eq!(
            after,
            InferenceProfile {
                backend_id: b_backend,
                ..before.clone()
            }
        );
        let error = set_account(
            &access,
            DID,
            "p-original",
            "label-c",
            Some(CLAUDE),
            false,
            &[],
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(error.contains("disabled"), "{error}");
        let error = set_account(
            &access,
            DID,
            "p-original",
            "label-unknown",
            None,
            false,
            &[],
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(error.contains("no account"), "{error}");
        assert_eq!(stored(&access, "p-original").await.unwrap(), after);
    }
    async fn with_agents(access: &ConfigAccess) {
        write_profile(access, "summ", "claude").await;
        let documents = [
            (
                gents_store::collection::Collection::Compaction,
                json!({"node_did": DID, "compaction_id": "compaction-x", "inference_profile_id": "summ"}),
            ),
            (
                gents_store::collection::Collection::AgentContext,
                json!({"node_did": DID, "context_id": "context-x", "compaction_id": "compaction-x"}),
            ),
            (
                gents_store::collection::Collection::Agent,
                json!({"node_did": DID, "agent_did": agent("x").agent_did, "creation_nonce": agent("x").creation_nonce, "context_id": "context-x", "inference_profile_id": "p-original"}),
            ),
            (
                gents_store::collection::Collection::Agent,
                json!({"node_did": DID, "agent_did": agent("y").agent_did, "creation_nonce": agent("y").creation_nonce, "inference_profile_id": "p-original"}),
            ),
        ]
        .into_iter()
        .map(|(collection, value)| gents_documents::DesiredStateApplyDocument {
            collection,
            add: value.clone(),
            update: value,
        })
        .collect();
        let plan = gents_documents::DesiredStateApplyPlan::new(documents).unwrap();
        access
            .transact_write("test.profile.agents", |txn| {
                let plan = &plan;
                Box::pin(async move {
                    gents_documents::apply_desired_state_plan(
                        txn,
                        plan,
                        &gents_inference::resolved::ProviderProfilePolicy,
                    )
                    .await
                    .map(|_| ())
                })
            })
            .await
            .unwrap();
    }

    #[nuclei::test]
    async fn set_account_without_an_account_lists_the_candidates() {
        let (access, b_backend, _) = seeded().await;
        with_agents(&access).await;
        let output = list_candidates(
            &access,
            std::path::Path::new("/unused"),
            DID,
            "p-original",
            &[],
        )
        .await
        .unwrap();
        assert_eq!(output["profile"], json!("p-original"));
        assert_eq!(
            output["account"],
            json!({"label": "Claude", "state": "enabled"})
        );
        assert_eq!(output["agents"], json!(agent_dids(["x", "y"])));
        assert_eq!(output["companions"], json!(["summ"]));
        assert_eq!(
            output["cost"],
            json!(gents_inference::profile_switch::SWITCH_COST)
        );
        let candidates: Vec<_> = output["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|candidate| {
                (
                    candidate["label"].as_str().unwrap(),
                    candidate["backend_id"].as_str().unwrap(),
                    candidate["models"].as_str().unwrap(),
                    candidate["usage"]["note"].as_str(),
                )
            })
            .collect();
        assert_eq!(
            candidates,
            [(
                "label-b",
                b_backend.as_str(),
                "not read yet",
                Some("unknown")
            )],
            "label-c is disabled, Gone is not on this node, OpenAI is another provider"
        );
        assert_redacted(&output.to_string());
    }

    #[nuclei::test]
    async fn set_account_moves_the_profile_through_the_switch() {
        let (access, _, _) = seeded().await;
        with_agents(&access).await;
        let output = set_account(&access, DID, "p-original", "label-b", None, false, &[])
            .await
            .unwrap();
        assert_eq!(
            output["headline"],
            json!("Move profile p-original to label-b (used by 2 agents)")
        );
        assert_eq!(output["agents"], json!(agent_dids(["x", "y"])));
        assert_eq!(
            output["cost"],
            json!(gents_inference::profile_switch::SWITCH_COST)
        );
        assert_eq!(output["companions_offered"], json!(["summ"]));
        assert_eq!(output["companions_moved"], json!([]));
        assert_eq!(stored(&access, "summ").await.unwrap().backend_id, "claude");

        let (access, b_backend, _) = seeded().await;
        with_agents(&access).await;
        let output = set_account(&access, DID, "p-original", "label-b", None, true, &[])
            .await
            .unwrap();
        assert_eq!(output["companions_moved"], json!(["summ"]));
        assert_eq!(output["companions_offered"], json!([]));
        assert_eq!(stored(&access, "summ").await.unwrap().backend_id, b_backend);
        assert_redacted(&output.to_string());
    }

    #[nuclei::test]
    async fn set_account_refuses_another_providers_account() {
        let (access, _, _) = seeded().await;
        let mut grok = claude_sign_in("g");
        grok.provider = "xai-oauth".into();
        grok.credential_id = format!("xai-oauth:{DID}:acct-g");
        grok.account_ref = Some("acct-g".into());
        grok.label = Some("label-g".into());
        gents_inference::auth::credential::upsert_oauth_credential_on(&access, &grok)
            .await
            .unwrap();
        gents_documents::write_inference_backend_document(
            &access,
            &serde_json::from_value(backend(
                "xai-oauth-acct-g",
                "label-g",
                "XaiGrokOAuth",
                json!({"kind": "node_oauth", "account_ref": "acct-g"}),
            ))
            .unwrap(),
            &gents_inference::resolved::ProviderProfilePolicy,
        )
        .await
        .unwrap();
        let before = stored_profiles(&access).await;
        let error = set_account(&access, DID, "p-original", "label-g", None, false, &[])
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("belongs to another provider"), "{error}");
        assert_eq!(stored_profiles(&access).await, before, "nothing written");
    }

    #[nuclei::test]
    async fn set_account_moves_an_api_key_profile_and_counts_its_plugin_slots() {
        let (access, _, _) = seeded().await;
        gents_documents::write_inference_backend_document(
            &access,
            &serde_json::from_value(backend(
                "openai-2",
                "OpenAI 2",
                "OpenAiCompatible",
                json!({"kind": "api_key", "key": "key-SECRET"}),
            ))
            .unwrap(),
            &gents_inference::resolved::ProviderProfilePolicy,
        )
        .await
        .unwrap();
        let home = tempfile::tempdir().unwrap();
        let record: gents_pack::plugin::store::InstalledPlugin = serde_json::from_value(json!({
            "namespace": "team", "name": "ocr", "version": "1.0.0",
            "digest": format!("sha256:{}", "0".repeat(64)), "language": "rust",
            "declaration": {
                "name": "ocr", "description": "reads pages", "artifact": "plugins/ocr.afb",
                "language": "rust", "input_schema": {"type": "object"},
                "model_slot": "remote_ocr",
            },
            "model_binding": {"node_did": DID, "profile_id": "p-api"},
        }))
        .unwrap();
        gents_pack::plugin::store::write_record(home.path(), &record).unwrap();

        let slots = bound_slots(Some(home.path()), None, DID, "p-api").unwrap();
        assert_eq!(slots, ["team/ocr"]);
        assert!(
            bound_slots(Some(home.path()), Some("http://127.0.0.1:1"), DID, "p-api")
                .unwrap()
                .is_empty(),
            "bindings are read on the local host only"
        );
        let output = set_account(&access, DID, "p-api", "OpenAI 2", None, false, &slots)
            .await
            .unwrap();
        assert_eq!(output["backend_id"], json!("openai-2"));
        assert_eq!(
            output["headline"],
            json!("Move profile p-api to OpenAI 2 (used by 1 plugin slot)")
        );
        assert_eq!(output["plugin_slots"], json!(["team/ocr"]));
        assert_eq!(
            stored(&access, "p-api").await.unwrap().backend_id,
            "openai-2"
        );
        assert_redacted(&output.to_string());
    }
}
