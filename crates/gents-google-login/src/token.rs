//! Google AI Ultra OAuth token exchange, ID-token claim validation, and DPoP refresh.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use chrono::{DateTime, Utc};
use gents_protocol::google_ai_ultra_oauth::{GoogleAiUltraClient, QUOTA_SCOPE};
use serde::Deserialize;

use crate::dpop::{code_exchange_jti, create_dpop_proof, random_token, DpopError, EcPrivateJwk};

pub const SIGN_IN_AGAIN: &str =
    "Your Google AI Ultra plan sign-in is no longer valid. Run `gents accounts login google` to sign in again.";

#[derive(Debug, thiserror::Error)]
pub enum GoogleOAuthError {
    #[error(
        "Google AI Ultra sign-in is not configured in this build; configure Gents' approved Google Desktop OAuth client first"
    )]
    ClientNotConfigured,
    #[error("{0}")]
    InvalidGrant(String),
    #[error("Google sign-in returned no ID token")]
    MissingIdToken,
    #[error("Google sign-in returned an ID token that failed validation")]
    InvalidIdToken,
    #[error("Google did not grant access to the Google AI Ultra plan. Try signing in again.")]
    MissingQuotaScope,
    #[error("Sign-in state mismatch")]
    StateMismatch,
    #[error("Sign-in was canceled")]
    Cancelled,
    #[error("Missing authorization code")]
    MissingCode,
    #[error("Invalid callback URL")]
    InvalidCallbackUrl,
    #[error(transparent)]
    Dpop(#[from] DpopError),
    #[error("{0}")]
    Endpoint(String),
    #[error("Google token endpoint request failed: {0}")]
    Transport(String),
    #[error("Google sign-in callback server failed: {0}")]
    CallbackServer(String),
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct TokenResponse {
    #[serde(default)]
    pub(crate) access_token: Option<String>,
    #[serde(default)]
    pub(crate) refresh_token: Option<String>,
    #[serde(default)]
    pub(crate) expires_in: Option<i64>,
    #[serde(default)]
    pub(crate) scope: Option<String>,
    #[serde(default)]
    pub(crate) id_token: Option<String>,
    #[serde(default)]
    pub(crate) error: Option<String>,
    #[serde(default)]
    pub(crate) error_description: Option<String>,
}

pub(crate) struct TokenPostResult {
    pub(crate) status: u16,
    pub(crate) body: TokenResponse,
    pub(crate) nonce: Option<String>,
    pub(crate) server_time: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct IdTokenClaims {
    #[serde(default)]
    pub iss: Option<String>,
    #[serde(default)]
    pub aud: Option<String>,
    #[serde(default)]
    pub exp: Option<i64>,
    #[serde(default)]
    pub nonce: Option<String>,
    #[serde(default)]
    pub sub: Option<String>,
    #[serde(default)]
    pub email: Option<String>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct RefreshedGoogleTokens {
    pub access_token: String,
    pub refresh_token: String,
    pub id_token: Option<String>,
    pub expires_in: Option<i64>,
    pub dpop_nonce: Option<String>,
}

impl std::fmt::Debug for RefreshedGoogleTokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RefreshedGoogleTokens")
            .field("access_token", &"[redacted]")
            .field("refresh_token", &"[redacted]")
            .field("id_token", &self.id_token.as_ref().map(|_| "[redacted]"))
            .field("expires_in", &self.expires_in)
            .field("dpop_nonce", &self.dpop_nonce.as_ref().map(|_| "[present]"))
            .finish()
    }
}

/// What failed in a token request, without the URL or body: both can carry
/// codes and secrets that must not reach logs.
pub(crate) fn transport_kind(error: &net::Error) -> &'static str {
    if error.is_timeout() {
        "Google token request timed out"
    } else if error.is_connect() {
        "could not connect to Google's token endpoint"
    } else {
        "Google token request failed"
    }
}

pub(crate) async fn post_token(
    http: &net::http::Client,
    token_url: &str,
    client: &GoogleAiUltraClient,
    params: &[(&str, &str)],
    dpop_proof: &str,
) -> Result<TokenPostResult, GoogleOAuthError> {
    let mut form: Vec<(&str, &str)> = Vec::with_capacity(params.len() + 2);
    form.extend_from_slice(params);
    form.push(("client_id", client.client_id.as_str()));
    form.push(("client_secret", client.client_secret.as_str()));

    let response = http
        .post(token_url)
        .header("Accept", "application/json")
        .header("DPoP", dpop_proof)
        .form(&form)
        .send()
        .await
        .map_err(|error| GoogleOAuthError::Transport(transport_kind(&error).to_owned()))?;

    let status = response.status().as_u16();
    let nonce = response
        .headers()
        .get("dpop-nonce")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let server_time = response
        .headers()
        .get("date")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| DateTime::parse_from_rfc2822(value).ok())
        .map(|dt| dt.timestamp());
    let text = response
        .text()
        .await
        .map_err(|error| GoogleOAuthError::Transport(transport_kind(&error).to_owned()))?;
    let body = serde_json::from_str::<TokenResponse>(&text).map_err(|error| {
        GoogleOAuthError::Endpoint(format!(
            "Google token endpoint returned an unreadable response (HTTP {status}): {error}"
        ))
    })?;
    Ok(TokenPostResult {
        status,
        body,
        nonce,
        server_time,
    })
}

/// External premise: Google answers `invalid_dpop_proof` when a proof's `iat`
/// falls outside its window. A proof re-sent at Google's `Date` that is still
/// refused points at this device's clock.
pub const CHECK_CLOCK: &str = "Google rejected this device's sign-in proof, which usually means its clock is wrong. Check the date, time and time zone, then run `gents accounts login google` if it still fails.";

fn describe_token_error(prefix: &str, status: u16, body: &TokenResponse) -> GoogleOAuthError {
    if body.error.as_deref() == Some("invalid_dpop_proof") {
        return GoogleOAuthError::Endpoint(CHECK_CLOCK.to_owned());
    }
    let err = body.error.as_deref().unwrap_or("");
    let desc = body.error_description.as_deref().unwrap_or("");
    let detail = format!("{prefix}: {status} {err} {desc}").trim().to_owned();
    GoogleOAuthError::Endpoint(detail)
}

/// Revokes a refresh token, and the grant it carries, at Google.
///
/// External premise: Google's revoke endpoint takes the token as a form
/// parameter and answers 200 once it is revoked, or 400 with an error code
/// (developers.google.com/identity/protocols/oauth2/web-server, token
/// revocation). Whether it also wants a DPoP proof for a plan token is not
/// documented and not yet observed.
pub async fn revoke_token(
    http: &net::http::Client,
    revoke_url: &str,
    token: &str,
) -> Result<(), GoogleOAuthError> {
    let response = http
        .post(revoke_url)
        .header("Accept", "application/json")
        .form(&[("token", token)])
        .send()
        .await
        .map_err(|error| GoogleOAuthError::Transport(transport_kind(&error).to_owned()))?;
    let status = response.status().as_u16();
    if status == 200 {
        return Ok(());
    }
    let text = response.text().await.unwrap_or_default();
    let body = serde_json::from_str::<TokenResponse>(&text).unwrap_or_default();
    let err = body.error.as_deref().unwrap_or("");
    let desc = body.error_description.as_deref().unwrap_or("");
    Err(GoogleOAuthError::Endpoint(
        format!("Google revoke failed: {status} {err} {desc}")
            .trim()
            .to_owned(),
    ))
}

/// Validates the ID token returned directly from Google's token endpoint over
/// TLS (`OpenID Connect Core 3.1.3.7`).
pub fn check_id_token(
    id_token: Option<&str>,
    expected_nonce: &str,
    client_id: &str,
    now_secs: i64,
) -> Result<IdTokenClaims, GoogleOAuthError> {
    let Some(id_token) = id_token.filter(|token| !token.is_empty()) else {
        return Err(GoogleOAuthError::MissingIdToken);
    };
    let payload_segment = id_token
        .split('.')
        .nth(1)
        .ok_or(GoogleOAuthError::InvalidIdToken)?;
    let bytes = URL_SAFE_NO_PAD
        .decode(payload_segment)
        .map_err(|_| GoogleOAuthError::InvalidIdToken)?;
    let claims: IdTokenClaims =
        serde_json::from_slice(&bytes).map_err(|_| GoogleOAuthError::InvalidIdToken)?;
    let issuer_ok = matches!(
        claims.iss.as_deref(),
        Some("https://accounts.google.com") | Some("accounts.google.com")
    );
    let audience_ok = claims.aud.as_deref() == Some(client_id);
    let nonce_ok = claims.nonce.as_deref() == Some(expected_nonce);
    let not_expired = claims.exp.unwrap_or(0) > now_secs - 60;
    if !issuer_ok || !audience_ok || !nonce_ok || !not_expired {
        return Err(GoogleOAuthError::InvalidIdToken);
    }
    Ok(claims)
}

async fn post_code_exchange(
    http: &net::http::Client,
    session: &crate::PendingSession,
    code: &str,
    jti: &str,
    nonce: Option<&str>,
    iat: Option<i64>,
) -> Result<TokenPostResult, GoogleOAuthError> {
    let timestamp = iat.unwrap_or_else(|| Utc::now().timestamp());
    let dpop_proof =
        create_dpop_proof(&session.dpop_key, &session.token_url, jti, nonce, timestamp)?;
    post_token(
        http,
        &session.token_url,
        &session.client,
        &[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("code_verifier", &session.verifier),
            ("redirect_uri", &session.redirect_uri),
        ],
        &dpop_proof,
    )
    .await
}

pub(crate) async fn exchange_authorization_code(
    http: &net::http::Client,
    session: &crate::PendingSession,
    code: &str,
) -> Result<crate::LoginTokens, GoogleOAuthError> {
    let jti = code_exchange_jti(code);
    let mut proof_nonce: Option<String> = None;
    let mut proof_iat: Option<i64> = None;

    let mut result =
        post_code_exchange(http, session, code, &jti, proof_nonce.as_deref(), proof_iat).await?;
    for _ in 0..2 {
        let err = result.body.error.as_deref();
        if err == Some("use_dpop_nonce") && result.nonce.is_some() && proof_nonce != result.nonce {
            proof_nonce = result.nonce.clone();
        } else if err == Some("invalid_dpop_proof")
            && proof_iat.is_none()
            && result.server_time.is_some()
        {
            proof_iat = result.server_time;
        } else {
            break;
        }
        result = post_code_exchange(http, session, code, &jti, proof_nonce.as_deref(), proof_iat)
            .await?;
    }

    let (Some(access_token), Some(refresh_token)) = (
        result.body.access_token.clone(),
        result.body.refresh_token.clone(),
    ) else {
        return Err(describe_token_error(
            "Google sign-in failed",
            result.status,
            &result.body,
        ));
    };
    if result.status != 200 {
        return Err(describe_token_error(
            "Google sign-in failed",
            result.status,
            &result.body,
        ));
    }
    let has_scope = result
        .body
        .scope
        .as_deref()
        .unwrap_or("")
        .split_whitespace()
        .any(|scope| scope == QUOTA_SCOPE);
    if !has_scope {
        return Err(GoogleOAuthError::MissingQuotaScope);
    }
    let claims = check_id_token(
        result.body.id_token.as_deref(),
        &session.nonce,
        &session.client.client_id,
        Utc::now().timestamp(),
    )?;
    Ok(crate::LoginTokens {
        access_token,
        refresh_token,
        id_token: result.body.id_token,
        expires_in: result.body.expires_in,
        account_key: claims.sub.filter(|s| !s.trim().is_empty()),
        account_email: claims.email.filter(|s| !s.trim().is_empty()),
        dpop_key: session.dpop_key.clone(),
        dpop_nonce: result.nonce.or(proof_nonce),
    })
}

async fn post_refresh(
    http: &net::http::Client,
    token_url: &str,
    client: &GoogleAiUltraClient,
    refresh_token: &str,
    dpop_key: &EcPrivateJwk,
    nonce: Option<&str>,
    iat: Option<i64>,
) -> Result<TokenPostResult, GoogleOAuthError> {
    let jti = random_token(24);
    let timestamp = iat.unwrap_or_else(|| Utc::now().timestamp());
    let proof = create_dpop_proof(dpop_key, token_url, &jti, nonce, timestamp)?;
    post_token(
        http,
        token_url,
        client,
        &[
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
        ],
        &proof,
    )
    .await
}

/// Refreshes a Google AI Ultra access token with DPoP proof binding.
///
/// Handles both `use_dpop_nonce` (retrying with the fresh `DPoP-Nonce` header)
/// and `invalid_dpop_proof` (retrying once with Google's `Date` header clock),
/// in either order.
pub async fn refresh_tokens(
    http: &net::http::Client,
    token_url: &str,
    client: &GoogleAiUltraClient,
    refresh_token: &str,
    dpop_key: &EcPrivateJwk,
    initial_nonce: Option<&str>,
) -> Result<RefreshedGoogleTokens, GoogleOAuthError> {
    let mut proof_nonce = initial_nonce
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    let mut proof_iat: Option<i64> = None;

    let mut result = post_refresh(
        http,
        token_url,
        client,
        refresh_token,
        dpop_key,
        proof_nonce.as_deref(),
        proof_iat,
    )
    .await?;
    for _ in 0..2 {
        let err = result.body.error.as_deref();
        if err == Some("use_dpop_nonce") && result.nonce.is_some() && proof_nonce != result.nonce {
            proof_nonce = result.nonce.clone();
        } else if err == Some("invalid_dpop_proof")
            && proof_iat.is_none()
            && result.server_time.is_some()
        {
            proof_iat = result.server_time;
        } else {
            break;
        }
        result = post_refresh(
            http,
            token_url,
            client,
            refresh_token,
            dpop_key,
            proof_nonce.as_deref(),
            proof_iat,
        )
        .await?;
    }

    let status = result.status;
    let body = result.body;
    if status != 200 || body.access_token.is_none() {
        if body.error.as_deref() == Some("invalid_grant") {
            return Err(GoogleOAuthError::InvalidGrant(SIGN_IN_AGAIN.to_owned()));
        }
        if body.error.as_deref() == Some("unauthorized_client") {
            return Err(GoogleOAuthError::Endpoint(
                "Google AI Ultra OAuth client is not authorized for this account or scope."
                    .to_owned(),
            ));
        }
        return Err(describe_token_error(
            "Google token refresh failed",
            status,
            &body,
        ));
    }

    let access_token = body.access_token.expect("checked above");
    let new_refresh = body
        .refresh_token
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| refresh_token.to_owned());
    let next_nonce = result.nonce.or(proof_nonce);
    Ok(RefreshedGoogleTokens {
        access_token,
        refresh_token: new_refresh,
        id_token: body.id_token,
        expires_in: body.expires_in,
        dpop_nonce: next_nonce,
    })
}
