//! First-party inference onboarding commands for the desktop app. OAuth
//! credentials remain node-scoped documents and never cross this bridge
//! unredacted.

#[cfg(test)]
use crate::accounts::usage::account_usage_views;
use crate::accounts::usage::{AccountUsageView, ProviderUsageReadRequest};
use crate::accounts::{observe_provider_accounts, retry_pending_credential};
#[cfg(test)]
use crate::accounts::{require_reachable_configuration, save_issued_credential};
use std::time::Duration;

use crate::client_runtime::ClientRuntime;
#[cfg(test)]
use gents_inference::auth::credential::list_oauth_credentials_on;
#[cfg(test)]
use gents_inference::auth::credential::OAuthCredential;
use gents_inference::auth::credential::SignIn;
use gents_inference::backends::setup::{
    InferenceAuthMethod, InferenceModelRecommendation, InferenceSetupCatalog,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::{AppHandle, Emitter, Runtime, State};

#[cfg(test)]
use crate::accounts::{CredentialSave, PendingOAuthCredentials};
pub use crate::inference_setup::{
    discover_inference_models_for_core, inference_backend_recommendation,
    inference_model_recommendation, InferenceBackendRecommendationRequest,
    InferenceDiscoveryFailure, InferenceDiscoveryRequest, InferenceDiscoveryResult,
    InferenceRecommendationRequest,
};
use crate::state::{current_core, DesktopAppState};
use crate::types::ClientUpdateEvent;
use gents_store::client_error::BridgeError;
use gents_store::client_error::BridgeErrorCode;

const PROBE_TIMEOUT: Duration = Duration::from_millis(1500);

const LOG_TARGET: &str = "crate::inference_setup";

mod sign_in;
mod sign_in_platform;

async fn notify_config_changed<R>(app: &AppHandle<R>, core: &ClientRuntime, node_did: &str)
where
    R: Runtime,
{
    if let Err(error) = core.refresh_node(node_did).await {
        tracing::warn!(
            target: LOG_TARGET,
            error = %format!("{error:#}"),
            "refreshing the client store after a configuration write failed"
        );
    }
    let _ = app.emit(
        "desktop://client-updated",
        ClientUpdateEvent::coarse("config"),
    );
}

#[tauri::command]
pub(crate) fn desktop_inference_setup_catalog() -> InferenceSetupCatalog {
    sign_in_platform::setup_catalog(cfg!(any(target_os = "ios", target_os = "android")))
}

#[tauri::command]
pub(crate) fn desktop_inference_model_recommendation(
    request: InferenceRecommendationRequest,
) -> Result<InferenceModelRecommendation, BridgeError> {
    inference_model_recommendation(request)
}

#[tauri::command]
pub(crate) fn desktop_inference_backend_recommendation(
    request: InferenceBackendRecommendationRequest,
) -> Result<InferenceModelRecommendation, BridgeError> {
    inference_backend_recommendation(request)
}

#[tauri::command]
pub(crate) async fn desktop_inference_models_discover(
    request: InferenceDiscoveryRequest,
    state: State<'_, DesktopAppState>,
) -> Result<InferenceDiscoveryResult, BridgeError> {
    let core = current_core(&state);
    crate::runtime_setup::run_bridge_on_edge(async move {
        discover_inference_models_for_core(request, core.as_deref()).await
    })
    .await
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub(crate) struct InferenceProbeRequest {
    pub endpoint: String,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub(crate) struct InferenceProbeResult {
    pub reachable: bool,
    pub models: Vec<String>,
}

#[tauri::command]
pub(crate) async fn desktop_probe_inference_endpoint(
    request: InferenceProbeRequest,
) -> Result<InferenceProbeResult, BridgeError> {
    crate::runtime_setup::on_edge(async move { probe_inference_models(&request.endpoint).await })
        .await
        .map_err(|error| BridgeError::untyped(error.to_string()))
}

async fn probe_inference_models(base: &str) -> InferenceProbeResult {
    let base = base.trim().trim_end_matches('/');
    if base.is_empty() {
        return InferenceProbeResult {
            reachable: false,
            models: Vec::new(),
        };
    }
    let models = async {
        let response = net::http::Client::new(crate::runtime_setup::desktop_edge().clone())
            .get(format!("{base}/models"))
            .timeout(PROBE_TIMEOUT)
            .send()
            .await
            .ok()?;
        if !response.status().is_success() {
            return None;
        }
        let body: Value = response.json().await.ok()?;
        let models = body
            .get("data")?
            .as_array()?
            .iter()
            .filter_map(|entry| entry.get("id").and_then(Value::as_str).map(str::to_string))
            .collect::<Vec<_>>();
        Some(models)
    }
    .await;

    match models {
        Some(models) => InferenceProbeResult {
            reachable: true,
            models,
        },
        None => InferenceProbeResult {
            reachable: false,
            models: Vec::new(),
        },
    }
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub(crate) struct CodexLoginRequest {
    pub node_did: String,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub(crate) struct CodexLoginResult {
    pub doc_id: String,
    pub credential_id: String,
    pub node_did: String,
    pub provider: String,
    pub account_id: Option<String>,
    pub chatgpt_plan_type: Option<String>,
    pub is_fedramp: bool,
    pub access_token_expires_at: String,
    pub enabled: bool,
    pub sign_in: SignInView,
}

impl CodexLoginResult {
    fn redacted(signed: &SignIn) -> Self {
        let credential = &signed.credential;
        Self {
            doc_id: signed.doc_id.clone(),
            credential_id: credential.credential_id.clone(),
            node_did: credential.node_did.clone(),
            provider: credential.provider.clone(),
            account_id: credential.account_id.clone(),
            chatgpt_plan_type: credential.chatgpt_plan_type.clone(),
            is_fedramp: credential.is_fedramp,
            access_token_expires_at: credential.access_token_expires_at.to_rfc3339(),
            enabled: credential.enabled,
            sign_in: SignInView::from(signed),
        }
    }
}

#[tauri::command]
pub(crate) async fn desktop_codex_login<R>(
    app: AppHandle<R>,
    window: tauri::WebviewWindow<R>,
    request: CodexLoginRequest,
    state: State<'_, DesktopAppState>,
) -> Result<CodexLoginResult, BridgeError>
where
    R: Runtime,
{
    let provider = gents_inference::clients::chatgpt_codex::normalize_provider(
        request.provider.as_deref().unwrap_or_default(),
    );
    let signed = sign_in::run(
        &app,
        &state,
        window.label(),
        request.node_did.trim(),
        InferenceAuthMethod::ChatGptOauth,
        &provider,
        request.label.as_deref(),
    )
    .await?;
    Ok(CodexLoginResult::redacted(&signed))
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub(crate) struct CodexLoginUrl {
    pub url: String,
}

#[tauri::command]
pub(crate) fn desktop_codex_login_cancel<R>(
    window: tauri::WebviewWindow<R>,
    state: State<'_, DesktopAppState>,
) -> Result<(), BridgeError>
where
    R: Runtime,
{
    sign_in::cancel(&state, window.label(), InferenceAuthMethod::ChatGptOauth)
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub(crate) struct GrokLoginRequest {
    pub node_did: String,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub(crate) struct GrokLoginResult {
    pub doc_id: String,
    pub credential_id: String,
    pub node_did: String,
    pub provider: String,
    pub access_token_expires_at: String,
    pub enabled: bool,
    pub sign_in: SignInView,
}

impl GrokLoginResult {
    fn redacted(signed: &SignIn) -> Self {
        let credential = &signed.credential;
        Self {
            doc_id: signed.doc_id.clone(),
            credential_id: credential.credential_id.clone(),
            node_did: credential.node_did.clone(),
            provider: credential.provider.clone(),
            access_token_expires_at: credential.access_token_expires_at.to_rfc3339(),
            enabled: credential.enabled,
            sign_in: SignInView::from(signed),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub(crate) struct GrokLoginUrl {
    pub url: String,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub(crate) struct GoogleLoginRequest {
    pub node_did: String,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub(crate) struct GoogleLoginResult {
    pub doc_id: String,
    pub credential_id: String,
    pub node_did: String,
    pub provider: String,
    pub access_token_expires_at: String,
    pub enabled: bool,
    pub sign_in: SignInView,
}

impl GoogleLoginResult {
    fn redacted(signed: &SignIn) -> Self {
        let credential = &signed.credential;
        Self {
            doc_id: signed.doc_id.clone(),
            credential_id: credential.credential_id.clone(),
            node_did: credential.node_did.clone(),
            provider: credential.provider.clone(),
            access_token_expires_at: credential.access_token_expires_at.to_rfc3339(),
            enabled: credential.enabled,
            sign_in: SignInView::from(signed),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub(crate) struct GoogleLoginUrl {
    pub url: String,
}

pub(crate) use crate::accounts::{
    ProviderAccountDisconnectRequest, ProviderAccountRemoveRequest, ProviderAccountRenameRequest,
    ProviderAccountRetrySaveRequest, ProviderAccountView, ProviderAccountsRequest, SignInView,
};

#[tauri::command]
pub(crate) async fn desktop_provider_accounts_list(
    request: ProviderAccountsRequest,
    state: State<'_, DesktopAppState>,
) -> Result<Vec<ProviderAccountView>, BridgeError> {
    let core = current_core(&state)
        .ok_or_else(|| BridgeError::untyped("desktop client is not running"))?;
    let pending = std::sync::Arc::clone(&state.pending_oauth_credentials);
    crate::runtime_setup::run_bridge_on_edge(async move {
        let node_did = request.node_did.trim();
        observe_provider_accounts(&pending, core.operator_access(node_did), node_did).await
    })
    .await
}

#[tauri::command]
pub(crate) async fn desktop_provider_account_disconnect<R>(
    app: AppHandle<R>,
    request: ProviderAccountDisconnectRequest,
    state: State<'_, DesktopAppState>,
) -> Result<(), BridgeError>
where
    R: Runtime,
{
    let core = current_core(&state)
        .ok_or_else(|| BridgeError::untyped("desktop client is not running"))?;
    let run_core = std::sync::Arc::clone(&core);
    let node_did = request.node_did.trim().to_owned();
    let credential_id = request.credential_id;
    let run_node_did = node_did.clone();
    crate::runtime_setup::run_bridge_on_edge(async move {
        let access = run_core
            .operator_access(&run_node_did)
            .map_err(|error| BridgeError::untyped(error.to_string()))?;
        gents_inference::auth::credential::set_account_enabled(
            &access,
            &run_node_did,
            &credential_id,
            false,
        )
        .await
        .map_err(|error| BridgeError::untyped(error.to_string()))
    })
    .await?;
    notify_config_changed(&app, &core, &node_did).await;
    Ok(())
}

#[tauri::command]
pub(crate) async fn desktop_provider_account_rename<R>(
    app: AppHandle<R>,
    request: ProviderAccountRenameRequest,
    state: State<'_, DesktopAppState>,
) -> Result<(), BridgeError>
where
    R: Runtime,
{
    let core = current_core(&state)
        .ok_or_else(|| BridgeError::untyped("desktop client is not running"))?;
    let run_core = std::sync::Arc::clone(&core);
    let node_did = request.node_did.trim().to_owned();
    let credential_id = request.credential_id;
    let label = request.label;
    let run_node_did = node_did.clone();
    crate::runtime_setup::run_bridge_on_edge(async move {
        let access = run_core
            .operator_access(&run_node_did)
            .map_err(|error| BridgeError::untyped(error.to_string()))?;
        gents_inference::auth::credential::set_account_label(
            &access,
            &run_node_did,
            &credential_id,
            &label,
        )
        .await
        .map_err(|error| BridgeError::untyped(error.to_string()))
    })
    .await?;
    notify_config_changed(&app, &core, &node_did).await;
    Ok(())
}

#[tauri::command]
pub(crate) async fn desktop_provider_account_remove<R>(
    app: AppHandle<R>,
    request: ProviderAccountRemoveRequest,
    state: State<'_, DesktopAppState>,
) -> Result<Option<String>, BridgeError>
where
    R: Runtime,
{
    let core = current_core(&state)
        .ok_or_else(|| BridgeError::untyped("desktop client is not running"))?;
    let run_core = std::sync::Arc::clone(&core);
    let node_did = request.node_did.trim().to_owned();
    let run_node_did = node_did.clone();
    let revoke_failure = crate::runtime_setup::run_bridge_on_edge(async move {
        let access = run_core
            .operator_access(&run_node_did)
            .map_err(|error| BridgeError::untyped(error.to_string()))?;
        request
            .run(&access, &run_node_did)
            .await
            .map_err(|error| BridgeError::untyped(error.to_string()))
    })
    .await?;
    notify_config_changed(&app, &core, &node_did).await;
    Ok(revoke_failure)
}

#[tauri::command]
pub(crate) async fn desktop_provider_usage_read(
    request: ProviderUsageReadRequest,
    state: State<'_, DesktopAppState>,
) -> Result<Vec<AccountUsageView>, BridgeError> {
    let core = current_core(&state)
        .ok_or_else(|| BridgeError::untyped("desktop client is not running"))?;
    crate::runtime_setup::run_bridge_on_edge(async move {
        crate::accounts::usage::read(&core, request).await
    })
    .await
}

#[tauri::command]
pub(crate) async fn desktop_provider_account_retry_save<R>(
    app: AppHandle<R>,
    request: ProviderAccountRetrySaveRequest,
    state: State<'_, DesktopAppState>,
) -> Result<ProviderAccountView, BridgeError>
where
    R: Runtime,
{
    let core = current_core(&state).ok_or_else(|| {
        BridgeError::new(
            BridgeErrorCode::ClientNotRunning,
            "desktop client is not running",
        )
    })?;
    let run_core = std::sync::Arc::clone(&core);
    let pending = std::sync::Arc::clone(&state.pending_oauth_credentials);
    let node_did = request.node_did.trim().to_owned();
    let provider = request.provider.trim().to_owned();
    let run_node_did = node_did.clone();
    let credential = crate::runtime_setup::run_bridge_on_edge(async move {
        retry_pending_credential(
            &pending,
            run_core.operator_access(&run_node_did),
            &run_node_did,
            &provider,
        )
        .await
    })
    .await?;
    notify_config_changed(&app, &core, &node_did).await;
    Ok(ProviderAccountView::from(&credential))
}

#[tauri::command]
pub(crate) async fn desktop_grok_login<R>(
    app: AppHandle<R>,
    window: tauri::WebviewWindow<R>,
    request: GrokLoginRequest,
    state: State<'_, DesktopAppState>,
) -> Result<GrokLoginResult, BridgeError>
where
    R: Runtime,
{
    let provider = gents_inference::clients::xai_grok::normalize_provider(
        request.provider.as_deref().unwrap_or_default(),
    );
    let signed = sign_in::run(
        &app,
        &state,
        window.label(),
        request.node_did.trim(),
        InferenceAuthMethod::GrokOauth,
        &provider,
        request.label.as_deref(),
    )
    .await?;
    Ok(GrokLoginResult::redacted(&signed))
}

#[tauri::command]
pub(crate) async fn desktop_google_login<R>(
    app: AppHandle<R>,
    window: tauri::WebviewWindow<R>,
    request: GoogleLoginRequest,
    state: State<'_, DesktopAppState>,
) -> Result<GoogleLoginResult, BridgeError>
where
    R: Runtime,
{
    let requested_provider = request.provider.as_deref().map(str::trim).unwrap_or("");
    let canonical = gents_inference::auth::google_refresh::GOOGLE_AI_ULTRA_PROVIDER;
    if !requested_provider.is_empty() && requested_provider != canonical {
        return Err(BridgeError::new(
            BridgeErrorCode::InvalidArgument,
            format!(
                "Google AI Ultra sign-in only accepts provider {canonical:?}, got {requested_provider:?}"
            ),
        ));
    }
    let provider = canonical.to_owned();
    let signed = sign_in::run(
        &app,
        &state,
        window.label(),
        request.node_did.trim(),
        InferenceAuthMethod::GoogleAiUltraOauth,
        &provider,
        request.label.as_deref(),
    )
    .await?;
    Ok(GoogleLoginResult::redacted(&signed))
}

#[cfg(test)]
mod provider_account_tests {
    use std::sync::Arc;

    use super::*;
    use gents::client_test_support::ServedRuntimeHome;

    #[test]
    fn provider_account_view_never_serializes_tokens() {
        let credential = OAuthCredential {
            doc_id: Some("doc-1".to_string()),
            credential_id: "chatgpt-codex:did:key:zAgent".to_string(),
            node_did: "did:key:zAgent".to_string(),
            provider: "chatgpt-codex".to_string(),
            access_token: "secret-access".to_string(),
            refresh_token: "secret-refresh".to_string(),
            id_token: Some("secret-id".to_string()),
            account_id: Some("acct-1".to_string()),
            chatgpt_plan_type: Some("plus".to_string()),
            is_fedramp: false,
            access_token_expires_at: chrono::DateTime::parse_from_rfc3339("2099-01-01T00:00:00Z")
                .unwrap()
                .with_timezone(&chrono::Utc),
            last_refresh: None,
            enabled: true,
            account_ref: None,
            connected_at: None,
            provider_account_key: None,
            label: None,
            dpop_key: None,
            dpop_nonce: None,
        };
        let json = serde_json::to_string(&ProviderAccountView::from(&credential)).unwrap();
        assert!(!json.contains("secret-access"));
        assert!(!json.contains("secret-refresh"));
        assert!(!json.contains("secret-id"));
        assert!(json.contains("acct-1"));
    }

    fn issued_credential(node_did: &str) -> OAuthCredential {
        OAuthCredential {
            doc_id: None,
            credential_id: format!("claude-subscription:{node_did}"),
            node_did: node_did.to_string(),
            provider: gents_inference::auth::claude::CLAUDE_OAUTH_PROVIDER.to_string(),
            access_token: "issued-access".to_string(),
            refresh_token: "issued-refresh".to_string(),
            id_token: None,
            account_id: Some("acct-1".to_string()),
            chatgpt_plan_type: None,
            is_fedramp: false,
            access_token_expires_at: chrono::DateTime::parse_from_rfc3339("2099-01-01T00:00:00Z")
                .unwrap()
                .with_timezone(&chrono::Utc),
            last_refresh: None,
            enabled: true,
            account_ref: None,
            connected_at: None,
            provider_account_key: None,
            label: None,
            dpop_key: None,
            dpop_nonce: None,
        }
    }

    fn unreachable_operator() -> gents_store::config_client::ConfigAccess {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind temporary port");
        let address = listener.local_addr().expect("local address");
        drop(listener);
        gents_store::config_client::ConfigAccess::graphql(format!(
            "http://{address}/api/v0/graphql"
        ))
    }

    /// A runtime whose User saves sign-ins through the client-signed
    /// endpoint `ClientRuntime::operator_access` builds; credentials are scoped
    /// to its published Node.
    async fn served() -> ServedRuntimeHome {
        ServedRuntimeHome::start().await
    }

    fn assert_user_facing(error: &BridgeError) {
        let message = error.message.to_ascii_lowercase();
        for internal in ["127.0.0.1", "http://", "graphql", "/api/v0"] {
            assert!(
                !message.contains(internal),
                "setup error leaks {internal:?}: {}",
                error.message
            );
        }
        assert!(error.endpoint.is_none());
    }

    #[tokio::test]
    async fn sign_in_is_refused_before_oauth_when_the_runtime_is_not_serving() {
        let error = require_reachable_configuration(
            Ok(unreachable_operator()),
            "did:key:zAgent",
            gents_inference::auth::claude::CLAUDE_OAUTH_PROVIDER,
        )
        .await
        .expect_err("an unreachable runtime must refuse to start sign-in");
        assert_eq!(error.code, BridgeErrorCode::EndpointUnreachable);
        assert!(error.message.contains("Claude sign-in was not started"));
        assert_user_facing(&error);

        let missing_endpoint = require_reachable_configuration(
            Err(anyhow::anyhow!(
                "managed node did:key:zAgent has no operator GraphQL endpoint"
            )),
            "did:key:zAgent",
            gents_inference::clients::chatgpt_codex::CHATGPT_CODEX_PROVIDER,
        )
        .await
        .expect_err("unresolvable configuration access must refuse sign-in");
        assert_eq!(missing_endpoint.code, BridgeErrorCode::EndpointUnreachable);
        assert_user_facing(&missing_endpoint);

        let runtime = served().await;
        let node_did = runtime.node_did();
        let claude = gents_inference::auth::claude::CLAUDE_OAUTH_PROVIDER;
        require_reachable_configuration(Ok(runtime.user_access()), node_did, claude)
            .await
            .expect("a serving runtime admits sign-in");

        let missing_node =
            require_reachable_configuration(Ok(runtime.user_access()), "did:key:zOther", claude)
                .await
                .unwrap_err();
        assert_eq!(missing_node.code, BridgeErrorCode::PermissionDenied);
        assert_user_facing(&missing_node);

        // Retry only consumes a credential held for the matching (node, provider).
        let wrong_key_pending = PendingOAuthCredentials::default();
        let _ = save_issued_credential(
            &wrong_key_pending,
            Ok(unreachable_operator()),
            wrong_key_pending.issue(issued_credential("did:key:zAgent")),
        )
        .await;
        for (target_node, target_provider) in [
            ("did:key:zOther", claude),
            (
                "did:key:zAgent",
                gents_inference::clients::chatgpt_codex::CHATGPT_CODEX_PROVIDER,
            ),
        ] {
            let error = retry_pending_credential(
                &wrong_key_pending,
                Ok(runtime.user_access()),
                target_node,
                target_provider,
            )
            .await
            .expect_err("no credential is held for this key");
            assert_eq!(error.code, BridgeErrorCode::NotFound);
        }
        assert_eq!(
            held_tokens(&wrong_key_pending, "did:key:zAgent"),
            ["issued-access"]
        );

        // Failed save holds the credential, observation redacts tokens, and retry persists it.
        let pending = PendingOAuthCredentials::default();
        let unobserved = observe_provider_accounts(&pending, Ok(unreachable_operator()), node_did)
            .await
            .expect_err("an unreadable store with nothing held stays an error");
        assert_eq!(unobserved.code, BridgeErrorCode::Unknown);

        let error = save_issued_credential(
            &pending,
            Ok(unreachable_operator()),
            pending.issue(issued_credential(node_did)),
        )
        .await
        .expect_err("a runtime that is not serving cannot store the credential");
        assert_eq!(error.code, BridgeErrorCode::CredentialNotSaved);
        assert!(error.retryable);
        assert!(error.message.contains("signed in to Claude"));
        assert_user_facing(&error);
        let serialized = serde_json::to_string(&error).unwrap();
        assert!(!serialized.contains("issued-access"));
        assert!(!serialized.contains("issued-refresh"));
        assert_eq!(held_tokens(&pending, node_did), ["issued-access"]);

        let held = observe_provider_accounts(&pending, Ok(unreachable_operator()), node_did)
            .await
            .expect("held sign-ins are observable while the store is unreachable");
        assert_eq!(held.len(), 1);
        assert!(held[0].pending_save);
        assert_eq!(held[0].provider, claude);
        let json = serde_json::to_string(&held).unwrap();
        assert!(!json.contains("issued-access"));
        assert!(!json.contains("issued-refresh"));
        assert!(
            observe_provider_accounts(&pending, Ok(unreachable_operator()), "did:key:zOther")
                .await
                .is_err()
        );

        let with_store = observe_provider_accounts(&pending, Ok(runtime.user_access()), node_did)
            .await
            .expect("serving store");
        assert_eq!(with_store.len(), 1);
        assert!(with_store[0].pending_save);

        let still_down = retry_pending_credential(
            &pending,
            Err(anyhow::anyhow!("no operator GraphQL endpoint")),
            node_did,
            claude,
        )
        .await
        .expect_err("retry against an unavailable runtime fails");
        assert_eq!(still_down.code, BridgeErrorCode::CredentialNotSaved);
        assert_user_facing(&still_down);
        assert_eq!(held_tokens(&pending, node_did), ["issued-access"]);

        let saved = retry_pending_credential(&pending, Ok(runtime.user_access()), node_did, claude)
            .await
            .expect("retry stores the held credential");
        assert_eq!(saved.access_token, "issued-access");
        assert!(held_tokens(&pending, node_did).is_empty());
        let stored = list_oauth_credentials_on(&runtime.user_access(), node_did)
            .await
            .expect("list stored credentials");
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].provider, claude);
        assert_eq!(stored[0].access_token, "issued-access");
        assert_eq!(stored[0].refresh_token, "issued-refresh");
        let observed = observe_provider_accounts(&pending, Ok(runtime.user_access()), node_did)
            .await
            .expect("serving store");
        assert_eq!(observed.len(), 1);
        assert!(!observed[0].pending_save);
        assert_eq!(observed[0].provider, claude);

        // A desktop sign-in for a disjoint provider writes its own key.
        let xai = gents_inference::clients::xai_grok::XAI_OAUTH_PROVIDER;
        let keyed = OAuthCredential {
            credential_id: format!("{xai}:{node_did}"),
            provider: xai.to_string(),
            provider_account_key: Some("user:key-1".to_string()),
            account_id: None,
            label: None,
            ..issued_credential(node_did)
        };
        gents_inference::auth::credential::upsert_oauth_credential_on(
            &runtime.user_access(),
            &keyed,
        )
        .await
        .expect("seed a keyed row");
        let keyless = gents_inference::auth::xai_login::credential_from_login_tokens(
            node_did,
            xai,
            &gents_inference::auth::xai_login::XaiLoginTokens {
                access_token: "not-a-jwt".to_string(),
                refresh_token: "keyless-refresh".to_string(),
                id_token: None,
                expires_in: Some(900),
            },
            chrono::Utc::now(),
        );
        save_issued_credential(&pending, Ok(runtime.user_access()), pending.issue(keyless))
            .await
            .expect("save the sign-in");
        let xai_stored: Vec<_> = list_oauth_credentials_on(&runtime.user_access(), node_did)
            .await
            .expect("list stored credentials")
            .into_iter()
            .filter(|row| row.provider == xai)
            .collect();
        assert_eq!(xai_stored.len(), 1);
        assert_eq!(xai_stored[0].refresh_token, "keyless-refresh");
        assert_eq!(xai_stored[0].provider_account_key, None);
    }

    fn held_tokens(pending: &PendingOAuthCredentials, node_did: &str) -> Vec<String> {
        pending
            .held_for(node_did)
            .into_iter()
            .map(|credential| credential.access_token)
            .collect()
    }

    fn credential_with_token(node_did: &str, token: &str) -> OAuthCredential {
        OAuthCredential {
            access_token: token.to_string(),
            ..issued_credential(node_did)
        }
    }

    type Writes = std::sync::Arc<std::sync::Mutex<Vec<String>>>;

    fn failed_write(_: OAuthCredential) -> std::future::Ready<anyhow::Result<()>> {
        std::future::ready(Err(anyhow::anyhow!("configuration owner unavailable")))
    }

    #[tokio::test]
    async fn an_in_flight_retry_of_an_older_sign_in_cannot_discard_a_newer_held_one() {
        let pending = std::sync::Arc::new(PendingOAuthCredentials::default());
        let writes = Writes::default();
        let node_did = "did:key:zAgent";
        let provider = gents_inference::auth::claude::CLAUDE_OAUTH_PROVIDER;

        let older = pending.issue(credential_with_token(node_did, "token-a"));
        assert!(matches!(
            pending.save(older, failed_write).await,
            CredentialSave::Failed(_)
        ));

        let (older_started, older_writing) = tokio::sync::oneshot::channel::<()>();
        let (release_older, older_released) = tokio::sync::oneshot::channel::<()>();
        let retry_older = tokio::spawn({
            let pending = pending.clone();
            let writes = writes.clone();
            async move {
                pending
                    .retry(node_did, provider, move |credential| async move {
                        let _ = older_started.send(());
                        let _ = older_released.await;
                        writes.lock().unwrap().push(credential.access_token);
                        anyhow::Ok(())
                    })
                    .await
                    .map(|(_, saved)| saved.is_ok())
            }
        });
        older_writing.await.expect("older retry is writing");

        let newer = pending.issue(credential_with_token(node_did, "token-b"));
        let (newer_started, mut newer_writing) = tokio::sync::oneshot::channel::<()>();
        let save_newer = tokio::spawn({
            let pending = pending.clone();
            async move {
                matches!(
                    pending
                        .save(newer, move |credential| {
                            let _ = newer_started.send(());
                            failed_write(credential)
                        })
                        .await,
                    CredentialSave::Failed(_)
                )
            }
        });
        assert!(
            tokio::time::timeout(Duration::from_millis(50), &mut newer_writing)
                .await
                .is_err(),
            "the newer save must wait for the older write"
        );

        release_older.send(()).expect("release older write");
        assert_eq!(retry_older.await.unwrap(), Some(true));
        assert!(save_newer.await.unwrap());
        assert_eq!(held_tokens(&pending, node_did), ["token-b"]);
        assert_eq!(*writes.lock().unwrap(), ["token-a"]);

        let retried = pending
            .retry(node_did, provider, {
                let writes = writes.clone();
                move |credential| async move {
                    writes.lock().unwrap().push(credential.access_token);
                    anyhow::Ok(())
                }
            })
            .await
            .map(|(credential, saved)| (credential.access_token, saved.is_ok()));
        assert_eq!(retried, Some(("token-b".to_string(), true)));
        assert!(held_tokens(&pending, node_did).is_empty());
        assert_eq!(*writes.lock().unwrap(), ["token-a", "token-b"]);
    }

    #[tokio::test]
    async fn an_older_sign_in_saved_after_a_newer_one_never_overwrites_it() {
        let pending = std::sync::Arc::new(PendingOAuthCredentials::default());
        let writes = Writes::default();
        let node_did = "did:key:zAgent";
        let provider = gents_inference::auth::claude::CLAUDE_OAUTH_PROVIDER;

        let older = pending.issue(credential_with_token(node_did, "token-a"));
        let newer = pending.issue(credential_with_token(node_did, "token-b"));

        let (newer_started, newer_writing) = tokio::sync::oneshot::channel::<()>();
        let (release_newer, newer_released) = tokio::sync::oneshot::channel::<()>();
        let save_newer = tokio::spawn({
            let pending = pending.clone();
            let writes = writes.clone();
            async move {
                matches!(
                    pending
                        .save(newer, move |credential| async move {
                            let _ = newer_started.send(());
                            let _ = newer_released.await;
                            writes.lock().unwrap().push(credential.access_token);
                            anyhow::Ok(())
                        })
                        .await,
                    CredentialSave::Saved(())
                )
            }
        });
        newer_writing.await.expect("newer save is writing");

        let mut save_older = tokio::spawn({
            let pending = pending.clone();
            let writes = writes.clone();
            async move {
                matches!(
                    pending
                        .save(older, move |credential| async move {
                            writes.lock().unwrap().push(credential.access_token);
                            anyhow::Ok(())
                        })
                        .await,
                    CredentialSave::Superseded
                )
            }
        });
        assert!(
            tokio::time::timeout(Duration::from_millis(50), &mut save_older)
                .await
                .is_err(),
            "the older save must wait for the newer write"
        );
        release_newer.send(()).expect("release newer write");
        assert!(save_newer.await.unwrap());
        assert!(save_older.await.unwrap(), "the older save is superseded");
        assert_eq!(*writes.lock().unwrap(), ["token-b"]);

        let failed_older = pending.issue(credential_with_token(node_did, "token-c"));
        let saved_newer = pending.issue(credential_with_token(node_did, "token-d"));
        assert!(matches!(
            pending.save(failed_older, failed_write).await,
            CredentialSave::Failed(_)
        ));
        assert!(matches!(
            pending
                .save(saved_newer, {
                    let writes = writes.clone();
                    move |credential| async move {
                        writes.lock().unwrap().push(credential.access_token);
                        anyhow::Ok(())
                    }
                })
                .await,
            CredentialSave::Saved(())
        ));
        assert!(held_tokens(&pending, node_did).is_empty());
        assert!(pending
            .retry(node_did, provider, failed_write)
            .await
            .is_none());
        assert_eq!(*writes.lock().unwrap(), ["token-b", "token-d"]);
    }

    fn claude_sign_in(
        node_did: &str,
        account: Option<&str>,
        account_id: &str,
        token: &str,
    ) -> OAuthCredential {
        gents_inference::auth::claude::credential_from_login_tokens(
            node_did,
            gents_inference::auth::claude::CLAUDE_OAUTH_PROVIDER,
            &gents_inference::auth::claude::ClaudeLoginTokens {
                access_token: token.into(),
                refresh_token: format!("refresh-{token}"),
                expires_in: Some(3600),
                scope: None,
                account_id: Some(account_id.into()),
                organization_uuid: account.map(|_| "org-1".into()),
                account_uuid: account.map(str::to_owned),
            },
            chrono::Utc::now(),
        )
    }

    fn two_accounts(node_did: &str, keyed: bool) -> (OAuthCredential, OAuthCredential) {
        (
            claude_sign_in(node_did, keyed.then_some("account-a"), "acct-a", "token-a"),
            claude_sign_in(node_did, keyed.then_some("account-b"), "acct-b", "token-b"),
        )
    }

    fn saved_write(_: OAuthCredential) -> std::future::Ready<anyhow::Result<()>> {
        std::future::ready(Ok(()))
    }

    #[tokio::test]
    async fn a_held_sign_in_of_one_account_survives_a_saved_sign_in_of_another() {
        for keyed in [true, false] {
            let pending = PendingOAuthCredentials::default();
            let node_did = "did:key:zAgent";
            let (a, b) = two_accounts(node_did, keyed);
            assert!(matches!(
                pending.save(pending.issue(a), failed_write).await,
                CredentialSave::Failed(_)
            ));
            assert!(matches!(
                pending.save(pending.issue(b), saved_write).await,
                CredentialSave::Saved(())
            ));
            assert_eq!(
                held_tokens(&pending, node_did),
                ["token-a"],
                "keyed: {keyed}"
            );
        }
    }

    #[tokio::test]
    async fn an_older_sign_in_of_one_account_is_not_superseded_by_another() {
        for keyed in [true, false] {
            let pending = PendingOAuthCredentials::default();
            let node_did = "did:key:zAgent";
            let (a, b) = two_accounts(node_did, keyed);
            let older = pending.issue(a);
            let newer = pending.issue(b);
            assert!(matches!(
                pending.save(newer, saved_write).await,
                CredentialSave::Saved(())
            ));
            assert!(
                matches!(
                    pending.save(older, saved_write).await,
                    CredentialSave::Saved(())
                ),
                "keyed: {keyed}"
            );
        }
        let pending = PendingOAuthCredentials::default();
        let node_did = "did:key:zAgent";
        let older = pending.issue(claude_sign_in(
            node_did,
            Some("account-a"),
            "acct-a",
            "token-1",
        ));
        let newer = pending.issue(claude_sign_in(
            node_did,
            Some("account-a"),
            "acct-a",
            "token-2",
        ));
        assert!(matches!(
            pending.save(newer, saved_write).await,
            CredentialSave::Saved(())
        ));
        assert!(matches!(
            pending.save(older, saved_write).await,
            CredentialSave::Superseded
        ));
    }

    #[tokio::test]
    async fn multi_account_sign_in_labels_refresh_retry_and_discovery() {
        use gents_documents::BackendAuth;
        use gents_observe::client_inference::discovery_account;

        let runtime = served().await;
        let access = || Ok(runtime.user_access());
        let node_did = runtime.node_did();
        let provider = gents_inference::auth::claude::CLAUDE_OAUTH_PROVIDER;
        let pending = PendingOAuthCredentials::default();
        let labelled =
            |label: Option<&str>, account: &str, key: Option<&str>, token: &str| OAuthCredential {
                label: label.map(str::to_string),
                provider_account_key: key.map(str::to_string).or_else(|| {
                    claude_sign_in(node_did, Some(account), account, token).provider_account_key
                }),
                ..claude_sign_in(node_did, Some(account), account, token)
            };

        let first_signed = save_issued_credential(
            &pending,
            access(),
            pending.issue(labelled(None, "acct-a", None, "SECRET-a")),
        )
        .await
        .expect("save the first account");
        let first = list_oauth_credentials_on(&runtime.user_access(), node_did)
            .await
            .unwrap();
        let signed = save_issued_credential(
            &pending,
            access(),
            pending.issue(labelled(
                Some("Work"),
                "acct-b",
                Some("KEY-SENTINEL"),
                "SECRET-b",
            )),
        )
        .await
        .expect("save the second labelled account");
        let added = SignInView::from(&signed);
        assert_eq!(added.result, "added");
        assert_eq!(added.label, "Work");
        assert!(added.account_ref.is_some());
        assert_eq!(added.hint, None);

        let stored = list_oauth_credentials_on(&runtime.user_access(), node_did)
            .await
            .unwrap();
        assert_eq!(stored.len(), 2);
        assert!(stored.contains(&first[0]), "the first account is untouched");
        let second = stored
            .iter()
            .find(|row| row.doc_id != first[0].doc_id)
            .unwrap()
            .clone();
        assert_eq!(signed.credential.credential_id, second.credential_id);
        assert_ne!(signed.credential.credential_id, first[0].credential_id);
        assert!(second.account_ref.is_some());

        let views = observe_provider_accounts(&pending, access(), node_did)
            .await
            .unwrap();
        let view_ref = |credential_id: &str| {
            views
                .iter()
                .find(|view| view.credential_id == credential_id)
                .unwrap()
                .account_ref
                .clone()
        };
        assert_eq!(view_ref(&first[0].credential_id), None);
        assert_eq!(view_ref(&second.credential_id), second.account_ref);
        let labels: Vec<&str> = views.iter().map(|view| view.label.as_str()).collect();
        assert_eq!(labels, ["Claude", "Work"]);
        let views_json = serde_json::to_string(&views).unwrap();
        assert!(!views_json.contains("SECRET"));
        assert!(!views_json.contains("KEY-SENTINEL"));

        // Refreshing keeps the existing label even when a new label is passed.
        let refreshed = SignInView::from(
            &save_issued_credential(
                &pending,
                access(),
                pending.issue(labelled(None, "acct-b", Some("KEY-SENTINEL"), "SECRET-c")),
            )
            .await
            .expect("refresh the labelled account"),
        );
        assert_eq!(refreshed.result, "refreshed");
        assert_eq!(refreshed.label, "Work");
        assert_eq!(refreshed.account_ref, added.account_ref);
        assert!(refreshed
            .hint
            .as_deref()
            .is_some_and(|hint| hint.contains("Work")));
        let sign_in_json = serde_json::to_string(&[&added, &refreshed]).unwrap();
        assert!(!sign_in_json.contains("SECRET"));

        for (account, key, kept) in [
            ("acct-b", Some("KEY-SENTINEL"), "Work"),
            ("acct-a", None, "Claude"),
        ] {
            let refreshed = SignInView::from(
                &save_issued_credential(
                    &pending,
                    access(),
                    pending.issue(labelled(Some("Spare"), account, key, "SECRET-r")),
                )
                .await
                .expect("refresh the stored account"),
            );
            assert_eq!(refreshed.result, "refreshed");
            assert_eq!(refreshed.label, kept);
        }
        let stored_after_refresh = list_oauth_credentials_on(&runtime.user_access(), node_did)
            .await
            .unwrap();
        let effective_labels: Vec<String> = stored_after_refresh
            .iter()
            .map(gents_inference::auth::credential::effective_account_label)
            .collect();
        assert_eq!(effective_labels, ["Claude", "Work"]);

        // An added account whose requested label is taken falls back to its default label.
        let taken = save_issued_credential(
            &pending,
            access(),
            pending.issue(labelled(Some("Work"), "acct-c", None, "SECRET-taken")),
        )
        .await;
        assert!(
            taken.is_ok(),
            "a stored account is never reported unsaved: {:?}",
            taken.as_ref().err()
        );
        let taken_view = SignInView::from(&taken.unwrap());
        assert_eq!(taken_view.result, "added");
        assert_eq!(taken_view.label, "Claude 2");

        // A failed labelled sign-in keeps its label when retried.
        save_issued_credential(
            &pending,
            Ok(unreachable_operator()),
            pending.issue(labelled(Some("Spare"), "acct-d", None, "SECRET-d")),
        )
        .await
        .expect_err("a runtime that is not serving cannot store the sign-in");
        retry_pending_credential(&pending, access(), node_did, provider)
            .await
            .expect("retry stores the held sign-in");
        let stored_after_retry = list_oauth_credentials_on(&runtime.user_access(), node_did)
            .await
            .unwrap();
        let spare = stored_after_retry
            .iter()
            .find(|row| row.account_id.as_deref() == Some("acct-d"))
            .expect("the retried account is stored");
        assert_eq!(spare.label.as_deref(), Some("Spare"));

        // Discovery resolves each account by its backend ref and hides disabled accounts.
        let user_access = runtime.user_access();
        let (credential, auth) = discovery_account(
            &user_access,
            node_did,
            provider,
            second.account_ref.as_deref(),
        )
        .await
        .expect("added account");
        assert_eq!(
            credential.map(|row| row.credential_id),
            Some(second.credential_id.clone())
        );
        assert_eq!(
            auth,
            BackendAuth::NodeOAuth {
                account_ref: second.account_ref.clone()
            }
        );
        let (credential, auth) = discovery_account(&user_access, node_did, provider, None)
            .await
            .expect("original account");
        assert_eq!(
            credential.map(|row| row.credential_id),
            Some(first_signed.credential.credential_id)
        );
        assert_eq!(auth, BackendAuth::NodeOAuth { account_ref: None });
        gents_inference::auth::credential::set_account_enabled(
            &user_access,
            node_did,
            &second.credential_id,
            false,
        )
        .await
        .expect("disable the added account");
        let (credential, _) = discovery_account(
            &user_access,
            node_did,
            provider,
            second.account_ref.as_deref(),
        )
        .await
        .expect("disabled account");
        assert_eq!(credential, None);
    }

    #[tokio::test]
    async fn approved_remote_desktop_configures_the_agent_and_signs_in_until_revoked() {
        use gents_documents::views::agents::AgentList;
        use gents_protocol::client_access::{ClientAccessDecision, DecideClientAccess};

        let runtime = served().await;
        let node = runtime.node_did();
        let binding = runtime.publish_chat_agent().await;
        let (core, _home) = crate::tests::support::boot_core().await;
        assert_ne!(core.node_identity().did(), runtime.user().did());
        let request_id = crate::tests::support::approve_desktop(&runtime, &core, None).await;
        let access = || core.operator_access(node);
        let selection = AgentList::new(node).agent_did(&binding.agent_did);
        let mut agent = access()
            .unwrap()
            .read_view(&selection)
            .await
            .unwrap()
            .remove(0)
            .agent;
        agent.display_name = Some("Remote agent".into());
        core.save_agent(&agent, None).await.unwrap();
        let saved = runtime.user_access().read_view(&selection).await.unwrap();
        assert_eq!(saved[0].agent.display_name, agent.display_name);

        let pending = PendingOAuthCredentials::default();
        let credential = issued_credential(node);
        let provider = credential.provider.clone();
        require_reachable_configuration(access(), node, &provider)
            .await
            .unwrap();
        let signed = save_issued_credential(&pending, access(), pending.issue(credential))
            .await
            .unwrap();
        let accounts =
            gents_inference::auth::credential::list_stored_accounts(&runtime.user_access(), node)
                .await
                .unwrap();
        assert!(accounts
            .iter()
            .any(|account| account.credential_id == signed.credential.credential_id));

        runtime
            .user_endpoint()
            .decide_runtime_access(&DecideClientAccess {
                node_did: node.to_owned(),
                request_id,
                decision: ClientAccessDecision::Revoke,
            })
            .await
            .unwrap();
        let error = require_reachable_configuration(access(), node, &provider)
            .await
            .unwrap_err();
        assert_eq!(error.code, BridgeErrorCode::PermissionDenied);
        assert_user_facing(&error);
        core.shutdown().await.unwrap();
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn an_added_accounts_backend_is_in_the_client_snapshot_after_sign_in() {
        use gents_store::client_journal::paths::DesktopPaths;

        let temp = tempfile::TempDir::new().expect("tmpdir");
        let core = ClientRuntime::start_with_paths_and_options(
            DesktopPaths::from_root(temp.path().join("client")),
            crate::client_test_support::file_journal_options(),
        )
        .await
        .expect("client core");
        let runtime =
            ServedRuntimeHome::start_unpublished_for(Arc::new(core.node_identity().clone())).await;
        runtime.publish_node(serde_json::json!({})).await;
        crate::client_test_support::connect_runtime(&runtime, &core).await;
        let node_did = runtime.node_did();
        assert!(matches!(
            core.operator_access(node_did),
            Ok(gents_store::config_client::ConfigAccess::Graphql(_))
        ));

        let mut publications = core.stores().subscribe();
        let pending = PendingOAuthCredentials::default();
        let (a, b) = two_accounts(node_did, true);
        for account in [a, b] {
            save_issued_credential(
                &pending,
                core.operator_access(node_did),
                pending.issue(account),
            )
            .await
            .expect("save the account");
        }
        let app = tauri::test::mock_builder()
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .expect("mock app");
        notify_config_changed(app.handle(), &core, node_did).await;

        loop {
            let snapshot = core.stores().snapshot(node_did);
            if snapshot.inference_backends.iter().any(|backend| {
                backend.node_did == node_did
                    && backend.backend_id.starts_with("claude-subscription-")
            }) {
                break;
            }
            publications.changed().await.expect("observer alive");
        }
        let snapshot = core.stores().snapshot(node_did);
        let backends: Vec<_> = snapshot
            .inference_backends
            .iter()
            .filter(|backend| backend.node_did == node_did)
            .map(|backend| backend.backend_id.as_str())
            .collect();
        assert!(
            backends
                .iter()
                .any(|id| id.starts_with("claude-subscription-")),
            "the added account's backend is in the client snapshot: {backends:?}"
        );
        Arc::new(core).shutdown().await.expect("shutdown");
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn accounts_list_in_resolver_order() {
        let runtime = served().await;
        let access = runtime.user_access();
        let node_did = runtime.node_did();
        let at = |secs| chrono::DateTime::from_timestamp(secs, 0);
        for (id, connected_at, enabled) in [
            ("a", at(2_000), true),
            ("b", at(1_000), true),
            ("c", None, false),
        ] {
            let credential = OAuthCredential {
                credential_id: format!("claude-subscription:{node_did}:{id}"),
                account_ref: Some(id.to_string()),
                connected_at,
                enabled,
                ..issued_credential(node_did)
            };
            gents_inference::auth::credential::upsert_oauth_credential_on(&access, &credential)
                .await
                .expect("store account");
        }

        let accounts = observe_provider_accounts(
            &PendingOAuthCredentials::default(),
            Ok(runtime.user_access()),
            node_did,
        )
        .await
        .expect("observe accounts");
        let ids: Vec<&str> = accounts
            .iter()
            .map(|account| account.credential_id.rsplit(':').next().unwrap())
            .collect();
        assert_eq!(ids, ["c", "b", "a"]);

        let provider = gents_inference::auth::claude::CLAUDE_OAUTH_PROVIDER;
        let first_match = accounts
            .iter()
            .find(|account| {
                account.provider == provider && account.enabled && !account.pending_save
            })
            .map(|account| account.credential_id.clone());
        let resolved = gents_inference::auth::credential::resolve_oauth_credential(
            &access,
            node_did,
            provider,
            gents_inference::auth::credential::AccountPick::ProviderDefault,
        )
        .await
        .expect("resolve")
        .map(|credential| credential.credential_id);
        assert_eq!(first_match, resolved);
    }

    fn serve_once(body: &'static str) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind temporary port");
        let address = listener.local_addr().expect("local address");
        std::thread::spawn(move || {
            use std::io::{Read, Write};
            let (mut stream, _) = listener.accept().expect("accept");
            let _ = stream.read(&mut [0u8; 4096]);
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
        });
        format!("http://{address}")
    }

    fn stored_backend(
        node_did: &str,
        backend: serde_json::Value,
    ) -> gents_documents::InferenceBackend {
        let mut backend = backend;
        backend["node_did"] = node_did.into();
        serde_json::from_value(backend).expect("backend")
    }

    #[tokio::test]
    async fn usage_views_follow_each_backend_with_source_age_and_honest_unknowns() {
        use gents_inference::usage_observation::account_usage::{
            UsageReport, UsageSource, UsageWindow,
        };
        use gents_inference::usage_observation::{
            read_account_usage, read_node_usage, record_usage, UsageAccount, UsageEndpoints,
            UsageRead, UsageTrigger,
        };

        let cache = gents_inference::usage_observation::UsageCache::default();
        let runtime = served().await;
        let node = runtime.node().clone();
        let access = runtime.user_access();
        let node_did = runtime.node_did();
        let now = chrono::DateTime::from_timestamp(chrono::Utc::now().timestamp(), 0).unwrap();
        let minutes = chrono::Duration::minutes;
        let window = |label: &str, used_pct, source, observed_at, resets_at| UsageWindow {
            label: label.to_string(),
            window_minutes: None,
            used_pct,
            resets_at: Some(resets_at),
            source,
            observed_at,
        };
        let report = |windows| UsageReport {
            windows,
            ..UsageReport::default()
        };

        let a = gents_inference::auth::credential::store_sign_in(
            &access,
            claude_sign_in(node_did, Some("account-a"), "acct-a", "SECRET-a"),
            None,
        )
        .await
        .expect("store the original account")
        .credential;
        let b = gents_inference::auth::credential::store_sign_in(
            &access,
            OAuthCredential {
                provider_account_key: Some("KEY-SENTINEL".to_string()),
                ..claude_sign_in(node_did, Some("account-b"), "IDENTITY", "SECRET-b")
            },
            Some("Work"),
        )
        .await
        .expect("store the added account")
        .credential;
        let b_backend = format!("claude-subscription-{}", b.account_ref.clone().unwrap());
        let openrouter_origin = serve_once(r#"{"data":{"limit":null}}"#);
        let openrouter = stored_backend(
            node_did,
            serde_json::json!({
                "backend_id": "openrouter",
                "name": "OpenRouter",
                "provider_kind": "OpenRouter",
                "endpoint": format!("{openrouter_origin}/api/v1"),
                "auth": { "kind": "api_key", "key": "SECRET-or" },
            }),
        );
        for backend in [
            stored_backend(
                node_did,
                serde_json::json!({
                    "backend_id": "claude",
                    "name": "Claude",
                    "provider_kind": "ClaudeCliSubscription",
                    "endpoint": "claude-cli://subscription",
                    "auth": { "kind": "node_oauth" },
                }),
            ),
            openrouter.clone(),
            stored_backend(
                node_did,
                serde_json::json!({
                    "backend_id": "local",
                    "name": "Local",
                    "provider_kind": "OpenAiCompatible",
                    "endpoint": "http://127.0.0.1:9/v1",
                    "auth": { "kind": "unauthenticated" },
                }),
            ),
        ] {
            gents_documents::write_inference_backend_document(
                &access,
                &backend,
                &gents_inference::resolved::ProviderProfilePolicy,
            )
            .await
            .expect("store backend");
        }
        // The runtime reads the stored connection, whose key the save moved
        // into a node credential.
        let openrouter: gents_documents::InferenceBackend = access
            .transact_readonly("test.read_openrouter", |txn| {
                Box::pin(async move {
                    gents_documents::read_desired_state_record_in_txn(
                        txn,
                        gents_store::collection::Collection::InferenceBackend,
                        node_did,
                        "openrouter",
                    )
                    .await
                })
            })
            .await
            .unwrap()
            .map(|(_, stored)| serde_json::from_value(stored).unwrap())
            .expect("stored OpenRouter backend");

        record_usage(
            &cache,
            &node,
            &UsageAccount::for_credential(&b),
            report(vec![
                window(
                    "5h",
                    40.0,
                    UsageSource::Header,
                    now - minutes(3),
                    now + minutes(133),
                ),
                window(
                    "7d",
                    90.0,
                    UsageSource::Header,
                    now - minutes(70),
                    now + minutes(600),
                ),
                window(
                    "1d",
                    55.0,
                    UsageSource::Header,
                    now - minutes(20),
                    now + minutes(300),
                ),
            ]),
        )
        .await
        .expect("record B");
        record_usage(
            &cache,
            &node,
            &UsageAccount::for_credential(&a),
            report(vec![
                window(
                    "5h",
                    70.0,
                    UsageSource::Header,
                    now - minutes(5),
                    now - minutes(1),
                ),
                window(
                    "7d",
                    20.0,
                    UsageSource::Endpoint,
                    now - minutes(2),
                    now + minutes(600),
                ),
            ]),
        )
        .await
        .expect("record A");
        assert_eq!(
            read_account_usage(
                &cache,
                node.clone(),
                node_did,
                &openrouter,
                UsageTrigger::Refresh,
                &UsageEndpoints::default(),
                now,
            )
            .await
            .expect("read OpenRouter"),
            UsageRead::Read
        );

        let unbound = gents_inference::auth::credential::store_sign_in(
            &access,
            claude_sign_in(
                node_did,
                Some("account-unbound"),
                "unbound",
                "SECRET-unbound",
            ),
            Some("Unbound"),
        )
        .await
        .unwrap()
        .credential;
        let unbound_backend = format!("{}-{}", unbound.provider, unbound.account_ref.unwrap());
        let removal = gents_documents::DesiredStateApplyPlan::new(Vec::new())
            .unwrap()
            .with_removals(vec![(
                gents_store::collection::Collection::InferenceBackend,
                node_did.to_owned(),
                unbound_backend,
            )])
            .unwrap();
        access
            .transact_write("test.remove_unbound_backend", |txn| {
                let removal = &removal;
                Box::pin(async move {
                    gents_documents::apply_desired_state_plan(
                        txn,
                        removal,
                        &gents_inference::resolved::ProviderProfilePolicy,
                    )
                    .await
                    .map(|_| ())
                })
            })
            .await
            .unwrap();
        let mut live = read_node_usage(
            &cache,
            node.clone(),
            node_did,
            UsageTrigger::Cached,
            None,
            &UsageEndpoints::default(),
            now,
        )
        .await
        .unwrap();
        live.iter_mut()
            .find(|read| read.backend_id.as_deref() == Some("openrouter"))
            .unwrap()
            .outcome = UsageRead::Unavailable("throttled".into());
        let reads = gents_inference::accounts::UsageReads {
            node_did: node_did.into(),
            reads: live,
        };
        let views = account_usage_views(&access, node_did, Some(&reads))
            .await
            .expect("usage views");
        let view = |backend_id: &str| {
            views
                .iter()
                .find(|view| view.backend_ids.iter().any(|id| id == backend_id))
                .unwrap_or_else(|| panic!("no usage view for {backend_id}: {views:?}"))
        };

        let unbound = views
            .iter()
            .find(|view| view.label == "Unbound")
            .expect("unconfigured account remains visible");
        assert!(unbound.backend_ids.is_empty());
        assert!(unbound.windows.is_empty());
        assert_eq!(unbound.note.as_deref(), Some("unknown"));
        let work = view(&b_backend);
        assert_eq!(work.windows.len(), 2, "{work:?}");
        let window = |label: &str| {
            work.windows
                .iter()
                .find(|window| window.label == label)
                .unwrap_or_else(|| panic!("no {label} window: {work:?}"))
        };
        let five_hours = window("5h");
        assert_eq!(five_hours.label, "5h");
        assert_eq!(five_hours.used_pct, 40.0);
        assert_eq!(five_hours.source, "header");
        assert_eq!(five_hours.observed_at, (now - minutes(3)).to_rfc3339());
        assert_eq!(
            five_hours.resets_at.as_deref(),
            Some((now + minutes(133)).to_rfc3339().as_str())
        );
        assert!(!five_hours.last_known);
        assert!(
            window("1d").last_known,
            "a window seen 20 minutes ago is last known"
        );
        assert_eq!(work.note, None);
        assert_eq!(work.read.as_deref(), Some("skipped_recent"));

        let original = view("claude");
        assert_eq!(original.windows.len(), 1, "{original:?}");
        assert_eq!(original.windows[0].label, "7d");
        assert_eq!(original.windows[0].used_pct, 20.0);
        assert_eq!(original.windows[0].source, "endpoint");
        assert_eq!(original.note, None);
        assert_eq!(original.read.as_deref(), Some("skipped_recent"));

        let key = view("openrouter");
        assert!(key.windows.is_empty(), "{key:?}");
        assert_eq!(key.note.as_deref(), Some("no cap on this key"));
        assert!(key.read_at.is_some());
        assert_eq!(key.read.as_deref(), Some("unavailable: throttled"));

        let local = view("local");
        assert!(local.windows.is_empty());
        assert_eq!(local.note.as_deref(), Some("not reported"));
        assert_eq!(local.read.as_deref(), Some("not_reported"));

        let json = serde_json::to_string(&views).unwrap();
        for secret in ["SECRET", "KEY-SENTINEL", "IDENTITY"] {
            assert!(!json.contains(secret), "usage views leak {secret}: {json}");
        }
    }
}

#[tauri::command]
pub(crate) fn desktop_grok_login_cancel<R>(
    window: tauri::WebviewWindow<R>,
    state: State<'_, DesktopAppState>,
) -> Result<(), BridgeError>
where
    R: Runtime,
{
    sign_in::cancel(&state, window.label(), InferenceAuthMethod::GrokOauth)
}

#[tauri::command]
pub(crate) fn desktop_google_login_cancel<R>(
    window: tauri::WebviewWindow<R>,
    state: State<'_, DesktopAppState>,
) -> Result<(), BridgeError>
where
    R: Runtime,
{
    sign_in::cancel(
        &state,
        window.label(),
        InferenceAuthMethod::GoogleAiUltraOauth,
    )
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub(crate) struct ClaudeLoginRequest {
    pub node_did: String,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub(crate) struct ClaudeLoginResult {
    pub doc_id: String,
    pub credential_id: String,
    pub node_did: String,
    pub provider: String,
    pub access_token_expires_at: String,
    pub enabled: bool,
    pub sign_in: SignInView,
}

impl ClaudeLoginResult {
    fn redacted(signed: &SignIn) -> Self {
        let credential = &signed.credential;
        Self {
            doc_id: signed.doc_id.clone(),
            credential_id: credential.credential_id.clone(),
            node_did: credential.node_did.clone(),
            provider: credential.provider.clone(),
            access_token_expires_at: credential.access_token_expires_at.to_rfc3339(),
            enabled: credential.enabled,
            sign_in: SignInView::from(signed),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub(crate) struct ClaudeLoginUrl {
    pub url: String,
}

#[tauri::command]
pub(crate) async fn desktop_claude_login<R>(
    app: AppHandle<R>,
    window: tauri::WebviewWindow<R>,
    request: ClaudeLoginRequest,
    state: State<'_, DesktopAppState>,
) -> Result<ClaudeLoginResult, BridgeError>
where
    R: Runtime,
{
    let provider = gents_inference::auth::claude::normalize_provider(
        request.provider.as_deref().unwrap_or_default(),
    );
    let signed = sign_in::run(
        &app,
        &state,
        window.label(),
        request.node_did.trim(),
        InferenceAuthMethod::ClaudeOauth,
        &provider,
        request.label.as_deref(),
    )
    .await?;
    Ok(ClaudeLoginResult::redacted(&signed))
}

#[tauri::command]
pub(crate) fn desktop_claude_login_cancel<R>(
    window: tauri::WebviewWindow<R>,
    state: State<'_, DesktopAppState>,
) -> Result<(), BridgeError>
where
    R: Runtime,
{
    sign_in::cancel(&state, window.label(), InferenceAuthMethod::ClaudeOauth)
}

#[tauri::command]
pub(crate) async fn desktop_provider_recovery_plan(
    request: crate::provider_recovery::ProviderRecoveryRequest,
    state: State<'_, DesktopAppState>,
) -> Result<Option<crate::provider_recovery::ProviderRecoveryPlan>, BridgeError> {
    let core = current_core(&state)
        .ok_or_else(|| BridgeError::untyped("desktop client is not running"))?;
    let access = core
        .operator_access(&request.node_did)
        .map_err(|error| BridgeError::untyped(error.to_string()))?;
    crate::provider_recovery::plan(&access, &request)
        .await
        .map_err(|error| BridgeError::untyped(error.to_string()))
}

#[tauri::command]
pub(crate) async fn desktop_provider_recovery_apply<R>(
    app: AppHandle<R>,
    request: crate::provider_recovery::ProviderRecoveryApply,
    state: State<'_, DesktopAppState>,
) -> Result<crate::provider_recovery::ProviderRecoveryResult, BridgeError>
where
    R: Runtime,
{
    let core = current_core(&state)
        .ok_or_else(|| BridgeError::untyped("desktop client is not running"))?;
    let access = core
        .operator_access(&request.scope.node_did)
        .map_err(|error| BridgeError::untyped(error.to_string()))?;
    let identity = core
        .operator_signer(&request.scope.node_did)
        .map_err(|error| BridgeError::untyped(error.to_string()))?;
    let result = crate::provider_recovery::apply(&access, identity.as_ref(), &request)
        .await
        .map_err(|error| BridgeError::untyped(error.to_string()))?;
    if matches!(
        &result,
        crate::provider_recovery::ProviderRecoveryResult::Applied { .. }
    ) {
        notify_config_changed(&app, &core, &request.scope.node_did).await;
    }
    Ok(result)
}
