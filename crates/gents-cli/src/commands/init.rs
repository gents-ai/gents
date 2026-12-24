use std::io::IsTerminal;

use anyhow::Result;
use gents_client_ops::args::{InitArgs, InitSummary, ModelChoice, PickedConnection};
use gents_client_ops::init::{added_account_note, InitHooks, InlineLoginOutcomes};
use gents_pack::pack::core_packs::StarterBundle;
use gents_store::config_client::ConfigAccess;
use serde_json::Value;

pub(crate) use gents_client_ops::init::{
    lock_init_store, write_identity_only_home_metadata, IdentityOnlyHomeOptions,
    IdentityOnlyHomeSummary,
};

pub(crate) mod default_packs {
    pub(crate) use gents_client_ops::init::default_packs::*;
    #[cfg(test)]
    pub(crate) mod tests;
}

mod model_choice;

pub(crate) struct CliInitHooks;

#[async_trait::async_trait(?Send)]
impl InitHooks for CliInitHooks {
    async fn resolve_backend_interactively(&self, args: &mut InitArgs) -> Result<()> {
        crate::interactive_backend::resolve_backend_interactively(args, || {}).await
    }

    async fn run_inline_logins(
        &self,
        access: &ConfigAccess,
        node_did: &str,
        summary: &InitSummary,
    ) -> InlineLoginOutcomes {
        let codex = maybe_inline_codex_login(access, node_did, summary).await;
        let grok = maybe_inline_grok_login(access, node_did, summary).await;
        let claude = maybe_inline_claude_login(access, node_did, summary).await;
        let google = maybe_inline_google_login(access, node_did, summary).await;
        InlineLoginOutcomes {
            codex_login: codex
                .outcome()
                .map(crate::commands::codex_login::codex_login_result_json),
            codex_authenticated: codex.is_authenticated(),
            grok_login: grok
                .outcome()
                .map(crate::commands::grok_login::grok_login_result_json),
            grok_authenticated: grok.is_authenticated(),
            claude_login: claude
                .outcome()
                .map(crate::commands::claude_login::claude_login_result_json),
            claude_authenticated: claude.is_authenticated(),
            google_login: google
                .as_ref()
                .map(crate::commands::google_login::google_login_result_json),
        }
    }

    async fn choose_model(
        &self,
        access: &ConfigAccess,
        node_did: &str,
        connection: &PickedConnection,
    ) -> Result<ModelChoice> {
        model_choice::choose(access, node_did, connection).await
    }
}

pub(crate) async fn init(args: InitArgs) -> Result<()> {
    gents_client_ops::init::init(args, &CliInitHooks).await
}

#[cfg(test)]
pub(crate) async fn init_home(args: InitArgs) -> Result<Value> {
    gents_client_ops::init::init_home(args, &CliInitHooks).await
}

pub(crate) async fn init_home_with_core_packs(
    args: InitArgs,
    bundle: StarterBundle,
    core_packs: gents::core_packs::Archives<'_>,
    entry: default_packs::InitEntryPoint,
) -> Result<Value> {
    gents_client_ops::init::init_home_with_core_packs(
        args,
        bundle,
        core_packs,
        entry,
        &CliInitHooks,
    )
    .await
}

enum InlineCodexLoginState {
    Unauthenticated,
    ExistingCredential,
    Completed(Box<crate::commands::codex_login::CodexLoginOutcome>),
}

impl InlineCodexLoginState {
    fn is_authenticated(&self) -> bool {
        matches!(self, Self::ExistingCredential | Self::Completed(_))
    }

    fn outcome(&self) -> Option<&crate::commands::codex_login::CodexLoginOutcome> {
        match self {
            Self::Completed(outcome) => Some(outcome.as_ref()),
            Self::Unauthenticated | Self::ExistingCredential => None,
        }
    }
}

enum InlineGrokLoginState {
    Unauthenticated,
    ExistingCredential,
    Completed(Box<crate::commands::grok_login::GrokLoginOutcome>),
}

impl InlineGrokLoginState {
    fn is_authenticated(&self) -> bool {
        matches!(self, Self::ExistingCredential | Self::Completed(_))
    }

    fn outcome(&self) -> Option<&crate::commands::grok_login::GrokLoginOutcome> {
        match self {
            Self::Completed(outcome) => Some(outcome.as_ref()),
            Self::Unauthenticated | Self::ExistingCredential => None,
        }
    }
}

async fn maybe_inline_grok_login(
    access: &ConfigAccess,
    node_did: &str,
    summary: &InitSummary,
) -> InlineGrokLoginState {
    if summary.provider_kind
        != gents_inference::backends::provider::BackendProviderKind::XaiGrokOAuth
    {
        return InlineGrokLoginState::Unauthenticated;
    }
    if !std::io::stdin().is_terminal() || !std::io::stderr().is_terminal() {
        return InlineGrokLoginState::Unauthenticated;
    }
    let provider = gents_inference::clients::xai_grok::normalize_provider("xai-oauth");
    match gents_inference::auth::credential::resolve_oauth_credential(
        access,
        node_did,
        &provider,
        gents_inference::auth::credential::AccountPick::Reference(None),
    )
    .await
    {
        Ok(Some(_)) => return InlineGrokLoginState::ExistingCredential,
        Ok(None) => {}
        Err(error) => {
            eprintln!("Could not check for an existing Grok credential: {error:#}");
        }
    }
    if !crate::interactive_backend::confirm("Log in to Grok / xAI now to finish setup?", true).await
    {
        return InlineGrokLoginState::Unauthenticated;
    }
    match crate::commands::grok_login::run_grok_login(
        access,
        node_did,
        &crate::commands::grok_login::GrokLoginOptions {
            provider,
            label: None,
        },
        crate::commands::grok_login::print_grok_sign_in_url,
        &nuclei::sync::CancellationToken::new(),
    )
    .await
    {
        Ok(outcome) => {
            crate::commands::login_wait::print_sign_in_notes(&outcome.sign_in);
            if let Some(note) = added_account_note(&outcome.sign_in) {
                eprintln!("{note}");
            }
            InlineGrokLoginState::Completed(Box::new(outcome))
        }
        Err(error) => {
            eprintln!("Grok login failed: {error:#}");
            InlineGrokLoginState::Unauthenticated
        }
    }
}

/// The Google sign-in `gents init` ran for a Google AI Ultra backend; none
/// when it was not asked for, an account is stored, or the sign-in failed.
async fn maybe_inline_google_login(
    access: &ConfigAccess,
    node_did: &str,
    summary: &InitSummary,
) -> Option<crate::commands::google_login::GoogleLoginOutcome> {
    use crate::commands::google_login::{
        print_google_sign_in_url, run_google_login, GoogleLoginOptions,
    };
    use gents_inference::auth::google_refresh::GOOGLE_AI_ULTRA_PROVIDER;
    if summary.provider_kind
        != gents_inference::backends::provider::BackendProviderKind::GoogleAiUltra
        || !std::io::stdin().is_terminal()
        || !std::io::stderr().is_terminal()
    {
        return None;
    }
    match gents_inference::auth::credential::resolve_oauth_credential(
        access,
        node_did,
        GOOGLE_AI_ULTRA_PROVIDER,
        gents_inference::auth::credential::AccountPick::Reference(None),
    )
    .await
    {
        Ok(Some(_)) => return None,
        Ok(None) => {}
        Err(error) => {
            eprintln!("Could not check for an existing Google AI Ultra credential: {error:#}");
        }
    }
    if !crate::interactive_backend::confirm("Sign in to Google AI Ultra now to finish setup?", true)
        .await
    {
        return None;
    }
    let options = GoogleLoginOptions {
        provider: GOOGLE_AI_ULTRA_PROVIDER.to_owned(),
        label: None,
        manual: false,
        open_browser: true,
    };
    let cancel = nuclei::sync::CancellationToken::new();
    match run_google_login(
        access,
        node_did,
        &options,
        print_google_sign_in_url,
        &cancel,
    )
    .await
    {
        Ok(outcome) => {
            crate::commands::login_wait::print_sign_in_notes(&outcome.sign_in);
            if let Some(note) = added_account_note(&outcome.sign_in) {
                eprintln!("{note}");
            }
            Some(outcome)
        }
        Err(error) => {
            eprintln!("Google AI Ultra login failed: {error:#}");
            None
        }
    }
}

enum InlineClaudeLoginState {
    Unauthenticated,
    ExistingCredential,
    Completed(Box<crate::commands::claude_login::ClaudeLoginOutcome>),
}

impl InlineClaudeLoginState {
    fn is_authenticated(&self) -> bool {
        matches!(self, Self::ExistingCredential | Self::Completed(_))
    }

    fn outcome(&self) -> Option<&crate::commands::claude_login::ClaudeLoginOutcome> {
        match self {
            Self::Completed(outcome) => Some(outcome.as_ref()),
            Self::Unauthenticated | Self::ExistingCredential => None,
        }
    }
}

async fn maybe_inline_claude_login(
    access: &ConfigAccess,
    node_did: &str,
    summary: &InitSummary,
) -> InlineClaudeLoginState {
    if summary.provider_kind
        != gents_inference::backends::provider::BackendProviderKind::ClaudeCliSubscription
    {
        return InlineClaudeLoginState::Unauthenticated;
    }
    if !std::io::stdin().is_terminal() || !std::io::stderr().is_terminal() {
        return InlineClaudeLoginState::Unauthenticated;
    }
    let provider = gents_inference::auth::claude::normalize_provider(
        gents_inference::auth::claude::CLAUDE_OAUTH_PROVIDER,
    );
    match gents_inference::auth::credential::resolve_oauth_credential(
        access,
        node_did,
        &provider,
        gents_inference::auth::credential::AccountPick::Reference(None),
    )
    .await
    {
        Ok(Some(_)) => return InlineClaudeLoginState::ExistingCredential,
        Ok(None) => {}
        Err(error) => {
            eprintln!("Could not check for an existing Claude credential: {error:#}");
        }
    }
    if !crate::interactive_backend::confirm("Log in to Claude now to finish setup?", true).await {
        return InlineClaudeLoginState::Unauthenticated;
    }
    match crate::commands::claude_login::run_claude_login(
        access,
        node_did,
        &crate::commands::claude_login::ClaudeLoginOptions {
            provider,
            label: None,
            manual: false,
            open_browser: true,
            client_id: None,
            token_url: None,
        },
        |url| eprintln!("Open this URL to sign in with Claude:\n{url}"),
        &nuclei::sync::CancellationToken::new(),
    )
    .await
    {
        Ok(outcome) => {
            crate::commands::login_wait::print_sign_in_notes(&outcome.sign_in);
            if let Some(note) = added_account_note(&outcome.sign_in) {
                eprintln!("{note}");
            }
            InlineClaudeLoginState::Completed(Box::new(outcome))
        }
        Err(error) => {
            eprintln!("Claude login failed: {error:#}");
            InlineClaudeLoginState::Unauthenticated
        }
    }
}

async fn maybe_inline_codex_login(
    access: &ConfigAccess,
    node_did: &str,
    summary: &InitSummary,
) -> InlineCodexLoginState {
    if summary.provider_kind
        != gents_inference::backends::provider::BackendProviderKind::ChatGptCodex
    {
        return InlineCodexLoginState::Unauthenticated;
    }
    if !std::io::stdin().is_terminal() || !std::io::stderr().is_terminal() {
        return InlineCodexLoginState::Unauthenticated;
    }
    let provider = gents_inference::clients::chatgpt_codex::normalize_provider("chatgpt-codex");
    match gents_inference::auth::credential::resolve_oauth_credential(
        access,
        node_did,
        &provider,
        gents_inference::auth::credential::AccountPick::Reference(None),
    )
    .await
    {
        Ok(Some(_)) => return InlineCodexLoginState::ExistingCredential,
        Ok(None) => {}
        Err(error) => {
            eprintln!("Could not check for an existing ChatGPT credential: {error:#}");
        }
    }
    if !crate::interactive_backend::confirm("Log in to ChatGPT now to finish setup?", true).await {
        return InlineCodexLoginState::Unauthenticated;
    }
    match crate::commands::codex_login::run_codex_login(
        access,
        node_did,
        &crate::commands::codex_login::CodexLoginOptions {
            provider,
            label: None,
            client_id: None,
            issuer: None,
            device_auth: false,
        },
        |url| eprintln!("Open this URL to sign in with ChatGPT:\n{url}"),
        &nuclei::sync::CancellationToken::new(),
    )
    .await
    {
        Ok(outcome) => {
            crate::commands::login_wait::print_sign_in_notes(&outcome.sign_in);
            if let Some(note) = added_account_note(&outcome.sign_in) {
                eprintln!("{note}");
            }
            InlineCodexLoginState::Completed(Box::new(outcome))
        }
        Err(error) => {
            eprintln!(
                "ChatGPT login did not complete: {error:#}\n\
                 The backend is configured; finish later with `gents accounts login codex` \
                 (add --device-auth on a headless machine)."
            );
            InlineCodexLoginState::Unauthenticated
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;

    use anyhow::{Context, Result};
    use clap::Parser as _;
    use gents_service::home_state::{default_data_dir, read_init_config};
    use gents_store::config_client::ConfigAccess;

    use super::*;

    #[nuclei::test]
    async fn fresh_init_writes_backend_metadata_with_the_installed_schema() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let home = temp.path().join("home");
        let cli = crate::cli::Cli::try_parse_from([
            "gents",
            "init",
            "--home",
            home.to_str().unwrap(),
            "--node-name",
            "metadata-test",
            "--store-key-custody",
            "file",
            "--inference-url",
            "http://127.0.0.1:8080/v1",
            "--api-key",
            "unused-init-test-key",
        ])?;
        let Some(crate::cli::Command::Init(args)) = cli.command else {
            panic!("expected init");
        };
        init_home(args).await?;

        let stored = read_init_config(&home)?.context("initialized home missing configuration")?;
        let identity = gents_service::home_state::load_initialized_home_identity(&home, &stored)?;
        let data = default_data_dir(&home);
        let _claim = lock_init_store(&home, &data, false).await?;
        let node = Arc::new(
            crate::persistent_node_builder(&home, &data)
                .await?
                .with_node_identity_did(identity.did())
                .with_node_acp_enabled()
                .build()
                .await?,
        );
        let access = ConfigAccess::local(node.clone());
        let response = access
            .execute(
                "{ InferenceBackendMetadata { node_did backend_id auth_kind credential_id credential_version endpoint } }",
            )
            .await?;
        let rows = gents_protocol::graphql::graphql_rows_from_response(
            &response,
            "InferenceBackendMetadata",
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["auth_kind"], "credential");
        assert!(!rows[0].to_string().contains("unused-init-test-key"));
        let bundle = crate::build_config_export_bundle(&access, identity.did()).await?;
        assert_eq!(bundle.config.inference_backends.len(), 1);
        assert!(matches!(
            &bundle.config.inference_backends[0].auth,
            gents_documents::BackendAuth::Credential { .. }
        ));
        assert!(!serde_json::to_string(&bundle)?.contains("unused-init-test-key"));
        let desired = crate::desired_state::manifest_from_export_bundle(&bundle)?;
        assert!(crate::build_desired_state_live_bundle(&access, &desired)
            .await?
            .is_some());
        for field in ["auth", "catalogs", "probe_status", "last_probe"] {
            assert!(
                access
                    .execute(&format!("{{ InferenceBackendMetadata {{ {field} }} }}"))
                    .await
                    .is_err(),
                "legacy field {field} is not metadata"
            );
        }
        node.shutdown().await?;
        let _: &Path = home.as_path();
        Ok(())
    }
}
