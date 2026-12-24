//! Google AI Ultra plan OAuth constants and pluggable `Desktop app` client identity.
//!
//! Google approves each app's `Desktop app` OAuth client separately for the
//! `generative-language.peruserquota` scope and does not allow apps to share one.
//! Once Gents' client is approved, set `BUILT_IN_CLIENT_ID` / `BUILT_IN_CLIENT_SECRET`
//! (or pass `GENTS_GOOGLE_AI_ULTRA_CLIENT_ID` / `GENTS_GOOGLE_AI_ULTRA_CLIENT_SECRET`
//! at build time) to activate the sign-in option across CLI, runtime and desktop.

pub const AUTHORIZE_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
pub const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
pub const REVOKE_URL: &str = "https://oauth2.googleapis.com/revoke";
pub const QUOTA_SCOPE: &str = "https://www.googleapis.com/auth/generative-language.peruserquota";
pub const SCOPES: &str =
    "openid email profile https://www.googleapis.com/auth/generative-language.peruserquota";
pub const CALLBACK_PATH: &str = "/oauth2callback";
pub const BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta";
pub const INTERACTIONS_PER_USER_QUOTA_PATH: &str = "/interactions:createPerUserQuota";
pub const UNPAID_SERVICES_TERMS_URL: &str =
    "https://ai.google.dev/gemini-api/terms#unpaid-services";
pub const UPGRADE_URL: &str = "https://ai.dev/ultra";
pub const GUIDE_URL: &str = "https://ai.dev/connect";
pub const SIGN_IN_TERMS_NOTICE: &str = "Requests on the Google AI Ultra plan follow Google's Unpaid Services terms: Google may log and review prompts and responses. https://ai.google.dev/gemini-api/terms#unpaid-services";

const BUILT_IN_CLIENT_ID: Option<&str> = None;
const BUILT_IN_CLIENT_SECRET: Option<&str> = None;

#[derive(Clone, PartialEq, Eq)]
pub struct GoogleAiUltraClient {
    pub client_id: String,
    pub client_secret: String,
}

impl std::fmt::Debug for GoogleAiUltraClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GoogleAiUltraClient")
            .field("client_id", &self.client_id)
            .field("client_secret", &"[redacted]")
            .finish()
    }
}

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

/// The Google AI Ultra OAuth client configured for this build, if any.
pub fn configured_client() -> Option<GoogleAiUltraClient> {
    let client_id = non_empty(BUILT_IN_CLIENT_ID)
        .or_else(|| non_empty(option_env!("GENTS_GOOGLE_AI_ULTRA_CLIENT_ID")))?;
    let client_secret = non_empty(BUILT_IN_CLIENT_SECRET)
        .or_else(|| non_empty(option_env!("GENTS_GOOGLE_AI_ULTRA_CLIENT_SECRET")))?;
    Some(GoogleAiUltraClient {
        client_id: client_id.to_owned(),
        client_secret: client_secret.to_owned(),
    })
}

pub fn is_configured() -> bool {
    configured_client().is_some()
}
