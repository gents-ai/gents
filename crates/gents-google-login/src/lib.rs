//! Unlayered leaf: Google AI Ultra plan OAuth PKCE + DPoP login flow and local callback server.
//!
//! Renders callback pages via `gents-login-ui` without pulling in the core runtime.

pub mod dpop;
pub mod token;

#[cfg(test)]
mod tests;

use std::fmt;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use gents_login_ui::CallbackPage;
use gents_protocol::google_ai_ultra_oauth::{
    configured_client, GoogleAiUltraClient, AUTHORIZE_URL, CALLBACK_PATH, SCOPES, TOKEN_URL,
};
use nuclei::sync::{mpsc, Notify};
use rapidhash::RapidHashMap;
use sha2::{Digest as _, Sha256};
use tiny_http::Server;
use url::Url;

pub use dpop::{create_dpop_proof, DpopError, EcPrivateJwk};
pub use token::{
    check_id_token, refresh_tokens, revoke_token, GoogleOAuthError, IdTokenClaims,
    RefreshedGoogleTokens, SIGN_IN_AGAIN,
};

const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, PartialEq, Eq)]
pub struct LoginOptions {
    pub client: GoogleAiUltraClient,
    pub authorize_url: String,
    pub token_url: String,
    pub open_browser: bool,
    pub force_state: Option<String>,
    pub force_nonce: Option<String>,
}

impl fmt::Debug for LoginOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LoginOptions")
            .field("client", &self.client)
            .field("authorize_url", &self.authorize_url)
            .field("token_url", &self.token_url)
            .field("open_browser", &self.open_browser)
            .finish()
    }
}

impl LoginOptions {
    pub fn with_client(client: GoogleAiUltraClient) -> Self {
        Self {
            client,
            authorize_url: AUTHORIZE_URL.to_owned(),
            token_url: TOKEN_URL.to_owned(),
            open_browser: true,
            force_state: None,
            force_nonce: None,
        }
    }

    pub fn from_configured() -> Result<Self, GoogleOAuthError> {
        let client = configured_client().ok_or(GoogleOAuthError::ClientNotConfigured)?;
        Ok(Self::with_client(client))
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct LoginTokens {
    pub access_token: String,
    pub refresh_token: String,
    pub id_token: Option<String>,
    pub expires_in: Option<i64>,
    pub account_key: Option<String>,
    pub account_email: Option<String>,
    pub dpop_key: EcPrivateJwk,
    pub dpop_nonce: Option<String>,
}

impl fmt::Debug for LoginTokens {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LoginTokens")
            .field("access_token", &"[redacted]")
            .field("refresh_token", &"[redacted]")
            .field("id_token", &self.id_token.as_ref().map(|_| "[redacted]"))
            .field("expires_in", &self.expires_in)
            .field("account_key", &self.account_key)
            .field("account_email", &self.account_email)
            .field("dpop_key", &self.dpop_key)
            .field("dpop_nonce", &self.dpop_nonce.as_ref().map(|_| "[present]"))
            .finish()
    }
}

#[derive(Clone, Debug)]
pub struct ShutdownHandle {
    notify: Arc<Notify>,
}

impl ShutdownHandle {
    pub fn shutdown(&self) {
        self.notify.notify_one();
    }
}

#[derive(Clone)]
pub(crate) struct PendingSession {
    pub(crate) client: GoogleAiUltraClient,
    pub(crate) token_url: String,
    pub(crate) redirect_uri: String,
    pub(crate) verifier: String,
    pub(crate) state: String,
    pub(crate) nonce: String,
    pub(crate) dpop_key: EcPrivateJwk,
}

pub struct LoginServer {
    pub auth_url: String,
    pub actual_port: u16,
    pub redirect_uri: String,
    session: PendingSession,
    paste_tx: mpsc::Sender<String>,
    task: nuclei::Task<Result<LoginTokens, GoogleOAuthError>>,
    shutdown: ShutdownHandle,
}

impl LoginServer {
    pub async fn block_until_done(self) -> Result<LoginTokens, GoogleOAuthError> {
        self.task
            .join()
            .await
            .map_err(|error| GoogleOAuthError::CallbackServer(error.to_string()))?
    }

    pub fn cancel_handle(&self) -> ShutdownHandle {
        self.shutdown.clone()
    }

    /// Returns a sender for submitting a pasted callback URL into the single
    /// exchange owner so a browser redirect and a pasted URL can never redeem
    /// the one-use authorization code twice.
    pub fn paste_handle(&self) -> PasteHandle {
        PasteHandle {
            expected_state: self.session.state.clone(),
            tx: self.paste_tx.clone(),
        }
    }
}

#[derive(Clone)]
pub struct PasteHandle {
    expected_state: String,
    tx: mpsc::Sender<String>,
}

impl PasteHandle {
    /// Validates the pasted callback URL and delivers its authorization code to
    /// the single exchange owner. Returns `Ok(())` even if the loopback listener
    /// has already claimed the exchange.
    pub async fn submit_pasted_url(&self, pasted_url: &str) -> Result<(), GoogleOAuthError> {
        let code = parse_pasted_callback(pasted_url, &self.expected_state)?;
        let _ = self.tx.send(code).await;
        Ok(())
    }
}

pub fn parse_pasted_callback(
    pasted_url: &str,
    expected_state: &str,
) -> Result<String, GoogleOAuthError> {
    let url = Url::parse(pasted_url.trim()).map_err(|_| GoogleOAuthError::InvalidCallbackUrl)?;
    let params: RapidHashMap<String, String> = url.query_pairs().into_owned().collect();
    if params.get("state").map(String::as_str) != Some(expected_state) {
        return Err(GoogleOAuthError::StateMismatch);
    }
    if let Some(rejection) = params.get("error").map(String::as_str) {
        if rejection == "access_denied" {
            return Err(GoogleOAuthError::Cancelled);
        }
        return Err(GoogleOAuthError::Endpoint(format!(
            "Google sign-in failed: {rejection}"
        )));
    }
    let code = params
        .get("code")
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .ok_or(GoogleOAuthError::MissingCode)?;
    Ok(code.to_owned())
}

pub fn run_loopback_login(options: LoginOptions) -> Result<LoginServer, GoogleOAuthError> {
    let verifier = dpop::random_token(32);
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let state = options
        .force_state
        .clone()
        .unwrap_or_else(|| dpop::random_token(32));
    let nonce = options
        .force_nonce
        .clone()
        .unwrap_or_else(|| dpop::random_token(32));
    let dpop_key = EcPrivateJwk::generate();

    // Loopback only on a free ephemeral port: Desktop app clients accept any
    // 127.0.0.1 port, and 0.0.0.0 is not allowed.
    let server = Server::http("127.0.0.1:0")
        .map_err(|error| GoogleOAuthError::CallbackServer(error.to_string()))?;
    let actual_port = server
        .server_addr()
        .to_ip()
        .map(|addr| addr.port())
        .ok_or_else(|| {
            GoogleOAuthError::CallbackServer("callback server did not expose an IP port".into())
        })?;
    let redirect_uri = format!("http://127.0.0.1:{actual_port}{CALLBACK_PATH}");
    let auth_url = build_authorize_url(
        &options.authorize_url,
        &options.client.client_id,
        &redirect_uri,
        &challenge,
        &state,
        &nonce,
    )?;

    if options.open_browser {
        let _ = webbrowser::open(&auth_url);
    }

    let session = PendingSession {
        client: options.client,
        token_url: options.token_url,
        redirect_uri: redirect_uri.clone(),
        verifier,
        state,
        nonce,
        dpop_key,
    };

    let server = Arc::new(server);
    let shutdown_notify = Arc::new(Notify::new());
    let shutdown = ShutdownHandle {
        notify: shutdown_notify.clone(),
    };

    let (tx, mut rx) = mpsc::channel::<tiny_http::Request>(8);
    let (paste_tx, mut paste_rx) = mpsc::channel::<String>(2);
    let server_for_thread = server.clone();
    thread::spawn(move || {
        for request in server_for_thread.incoming_requests() {
            if tx.blocking_send(request).is_err() {
                break;
            }
        }
    });

    let task_session = session.clone();
    let task_server = server;
    let task = nuclei::spawn(async move {
        let result = loop {
            nuclei::select! {
                _ = shutdown_notify.notified() => {
                    break Err(GoogleOAuthError::Cancelled);
                }
                maybe_code = paste_rx.recv() => {
                    let Some(code) = maybe_code else {
                        continue;
                    };
                    break exchange_with_cancel(&task_session, &code, &shutdown_notify).await;
                }
                maybe_request = rx.recv() => {
                    let Some(request) = maybe_request else {
                        break Err(GoogleOAuthError::CallbackServer("callback server closed".into()));
                    };
                    let (page, outcome) =
                        handle_callback_request(request.url(), &task_session, &shutdown_notify).await;
                    let response = gents_login_ui::response(page);
                    let _ = nuclei::task::spawn_blocking(move || request.respond(response))
                        .join()
                        .await;
                    if let Some(outcome) = outcome {
                        break outcome;
                    }
                }
            }
        };
        task_server.unblock();
        result
    });

    Ok(LoginServer {
        auth_url,
        actual_port,
        redirect_uri,
        session,
        paste_tx,
        task,
        shutdown,
    })
}

async fn exchange_with_cancel(
    session: &PendingSession,
    code: &str,
    shutdown_notify: &Notify,
) -> Result<LoginTokens, GoogleOAuthError> {
    let http = login_http_client()?;
    nuclei::select! {
        _ = shutdown_notify.notified() => Err(GoogleOAuthError::Cancelled),
        result = token::exchange_authorization_code(&http, session, code) => result,
    }
}

async fn handle_callback_request(
    request_url: &str,
    session: &PendingSession,
    shutdown_notify: &Notify,
) -> (CallbackPage, Option<Result<LoginTokens, GoogleOAuthError>>) {
    let raw_url = format!("http://127.0.0.1{request_url}");
    let Ok(parsed) = Url::parse(&raw_url) else {
        return (CallbackPage::NotFound, None);
    };
    if parsed.path() != CALLBACK_PATH {
        return (CallbackPage::NotFound, None);
    }
    let params: RapidHashMap<String, String> = parsed.query_pairs().into_owned().collect();
    if params.get("state").map(String::as_str) != Some(session.state.as_str()) {
        return (CallbackPage::StaleLink, None);
    }
    if let Some(rejection) = params.get("error").map(String::as_str) {
        if rejection == "access_denied" {
            return (
                CallbackPage::Cancelled,
                Some(Err(GoogleOAuthError::Cancelled)),
            );
        }
        return (
            CallbackPage::NotCompleted,
            Some(Err(GoogleOAuthError::Endpoint(format!(
                "Google sign-in failed: {rejection}"
            )))),
        );
    }
    let Some(code) = params
        .get("code")
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
    else {
        return (
            CallbackPage::Incomplete,
            Some(Err(GoogleOAuthError::MissingCode)),
        );
    };

    match exchange_with_cancel(session, code, shutdown_notify).await {
        Ok(tokens) => (CallbackPage::SignedIn, Some(Ok(tokens))),
        Err(GoogleOAuthError::Cancelled) => (
            CallbackPage::Cancelled,
            Some(Err(GoogleOAuthError::Cancelled)),
        ),
        Err(error) => (CallbackPage::ExchangeFailed, Some(Err(error))),
    }
}

pub fn login_http_client() -> Result<net::http::Client, GoogleOAuthError> {
    let edge = gents_protocol::graphql::process_edge()
        .map_err(|error| GoogleOAuthError::Transport(error.to_string()))?;
    net::http::Client::builder(edge)
        .timeout(EXCHANGE_TIMEOUT)
        .no_redirect()
        .build()
        .map_err(|error| GoogleOAuthError::Transport(token::transport_kind(&error).to_owned()))
}

fn build_authorize_url(
    base: &str,
    client_id: &str,
    redirect_uri: &str,
    challenge: &str,
    state: &str,
    nonce: &str,
) -> Result<String, GoogleOAuthError> {
    let mut url =
        Url::parse(base).map_err(|error| GoogleOAuthError::CallbackServer(error.to_string()))?;
    url.query_pairs_mut()
        .append_pair("client_id", client_id)
        .append_pair("redirect_uri", redirect_uri)
        .append_pair("response_type", "code")
        .append_pair("scope", SCOPES)
        .append_pair("code_challenge", challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("state", state)
        .append_pair("nonce", nonce);
    Ok(url.into())
}
