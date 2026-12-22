//! Google AI Ultra OAuth credential construction and DPoP-bound token refresh.

use anyhow::{Context, Result};
use chrono::{DateTime, Duration, Utc};
use gents_google_login::{EcPrivateJwk, GoogleOAuthError, LoginTokens};
use gents_protocol::google_ai_ultra_oauth::{configured_client, GoogleAiUltraClient};

use crate::auth::credential::{
    oauth_credential_id, OAuthAuthProblem, OAuthCredential, OAuthProduct, RefreshedTokens,
};

pub const GOOGLE_AI_ULTRA_PROVIDER: &str = "google-ai-ultra";

pub const GOOGLE_AI_ULTRA_OAUTH_PRODUCT: OAuthProduct = OAuthProduct {
    name: "Google AI Ultra",
    backend_label: "Google AI Ultra plan backend",
    login_command: "accounts login google",
    not_entitled_guidance:
        "Upgrade to a personal Google AI Ultra plan at https://ai.dev/ultra, or use a Gemini API key.",
};

pub fn classify_google_auth_error(
    node_did: &str,
    provider: &str,
    problem: &OAuthAuthProblem,
) -> String {
    crate::auth::credential::classify_oauth_auth_error(
        &GOOGLE_AI_ULTRA_OAUTH_PRODUCT,
        node_did,
        provider,
        problem,
    )
}

pub fn credential_from_login_tokens(
    node_did: &str,
    provider: &str,
    tokens: &LoginTokens,
    now: DateTime<Utc>,
) -> Result<OAuthCredential> {
    let provider = normalize_provider(provider);
    let expires_in = tokens.expires_in.filter(|secs| *secs > 0).unwrap_or(3599);
    let dpop_key = tokens
        .dpop_key
        .to_json()
        .context("serializing Google AI Ultra DPoP key")?;
    Ok(OAuthCredential {
        doc_id: None,
        credential_id: oauth_credential_id(node_did, &provider),
        node_did: node_did.to_owned(),
        provider,
        access_token: tokens.access_token.clone(),
        refresh_token: tokens.refresh_token.clone(),
        id_token: tokens.id_token.clone(),
        account_id: tokens.account_email.clone(),
        chatgpt_plan_type: Some("ultra".to_owned()),
        is_fedramp: false,
        access_token_expires_at: now + Duration::seconds(expires_in),
        last_refresh: Some(now),
        enabled: true,
        account_ref: None,
        connected_at: None,
        provider_account_key: tokens.account_key.clone(),
        label: None,
        dpop_key: Some(dpop_key),
        dpop_nonce: tokens.dpop_nonce.clone(),
    })
}

pub fn normalize_provider(provider: &str) -> String {
    let provider = provider.trim();
    if provider.is_empty() {
        GOOGLE_AI_ULTRA_PROVIDER.to_owned()
    } else {
        provider.to_owned()
    }
}

pub(crate) async fn refresh_google_token(
    endpoint: &str,
    client: Option<&GoogleAiUltraClient>,
    refresh_token: &str,
    dpop_key_json: Option<&str>,
    dpop_nonce: Option<&str>,
    http: &net::http::Client,
) -> Result<RefreshedTokens, OAuthAuthProblem> {
    let owned_client;
    let client = match client {
        Some(client) => client,
        None => {
            owned_client = configured_client().ok_or_else(|| {
                OAuthAuthProblem::Other(GoogleOAuthError::ClientNotConfigured.to_string())
            })?;
            &owned_client
        }
    };
    let Some(raw_key) = dpop_key_json.filter(|raw| !raw.trim().is_empty()) else {
        return Err(OAuthAuthProblem::Expired);
    };
    let dpop_key = EcPrivateJwk::from_json(raw_key).map_err(|_| OAuthAuthProblem::Expired)?;
    let refreshed = gents_google_login::refresh_tokens(
        http,
        endpoint,
        client,
        refresh_token,
        &dpop_key,
        dpop_nonce,
    )
    .await
    .map_err(|error| match error {
        GoogleOAuthError::InvalidGrant(_) => OAuthAuthProblem::Expired,
        other => OAuthAuthProblem::Other(other.to_string()),
    })?;

    let now = Utc::now();
    let expires_in = refreshed
        .expires_in
        .filter(|secs| *secs > 0)
        .unwrap_or(3599);
    Ok(RefreshedTokens {
        access_token: refreshed.access_token,
        refresh_token: refreshed.refresh_token,
        id_token: refreshed.id_token,
        account_id: None,
        is_fedramp: false,
        plan_type: None,
        access_token_expires_at: now + Duration::seconds(expires_in),
        dpop_nonce: refreshed.dpop_nonce,
    })
}
