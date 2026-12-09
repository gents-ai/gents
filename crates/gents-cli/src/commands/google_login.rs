use std::io::{self, BufRead, Write};

use anyhow::{Context, Result};
use gents_google_login::{run_loopback_login, LoginOptions};
use gents_protocol::google_ai_ultra_oauth::SIGN_IN_TERMS_NOTICE;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use crate::cli::args::GoogleLoginArgs;
use crate::commands::login_wait::{connect_first_sign_in, print_sign_in_notes, until_cancelled};
use crate::config_writes::ConfigAccess;
use crate::{print_json, resolve_config_access};
use gents_service::home_state::resolve_node_did;

pub(crate) struct GoogleLoginOptions {
    pub(crate) provider: String,
    pub(crate) label: Option<String>,
    pub(crate) manual: bool,
    pub(crate) open_browser: bool,
}

pub(crate) struct GoogleLoginOutcome {
    pub(crate) sign_in: gents_inference::auth::credential::SignIn,
}

pub(crate) async fn google_login(args: GoogleLoginArgs) -> Result<()> {
    let (access, home_dir) =
        resolve_config_access(args.home.as_deref(), args.graphql.as_deref()).await?;
    let node_did = resolve_node_did(Some(&home_dir), args.node_did.as_deref())?;
    let mut outcome = run_google_login(
        &access,
        &node_did,
        &GoogleLoginOptions {
            provider: args.provider,
            label: args.label,
            manual: args.manual,
            open_browser: !args.no_browser,
        },
        |url| {
            eprintln!("Open this URL to sign in with Google (AI Ultra):\n{url}");
            eprintln!("\n{SIGN_IN_TERMS_NOTICE}");
        },
        &CancellationToken::new(),
    )
    .await?;
    print_sign_in_notes(&outcome.sign_in);
    connect_first_sign_in(&access, &node_did, &mut outcome.sign_in).await;
    print_json(&google_login_result_json(&outcome))?;
    Ok(())
}

pub(crate) async fn run_google_login<O>(
    access: &ConfigAccess,
    node_did: &str,
    opts: &GoogleLoginOptions,
    on_url: O,
    cancel: &CancellationToken,
) -> Result<GoogleLoginOutcome>
where
    O: FnOnce(&str),
{
    let provider = gents_inference::auth::google_refresh::normalize_provider(&opts.provider);
    let mut login_options = LoginOptions::from_configured()?;
    login_options.open_browser = opts.open_browser && !opts.manual;

    let server = run_loopback_login(login_options)
        .context("starting Google AI Ultra login callback server")?;
    let stop = server.cancel_handle();
    let tokens = if opts.manual {
        let paste = server.paste_handle();
        eprintln!(
            "Open this URL to sign in with Google (AI Ultra):\n{}\n\n{SIGN_IN_TERMS_NOTICE}\n\nPaste the final callback URL ({}...) from the browser address bar and press Enter:",
            server.auth_url, server.redirect_uri
        );
        io::stderr().flush()?;
        let paste_task = tokio::spawn(async move {
            let line = tokio::task::spawn_blocking(|| {
                let mut line = String::new();
                io::stdin().lock().read_line(&mut line)?;
                Ok::<String, io::Error>(line)
            })
            .await
            .context("reading pasted callback URL")??;
            if line.trim().is_empty() {
                anyhow::bail!("no callback URL was provided");
            }
            paste
                .submit_pasted_url(&line)
                .await
                .context("Google AI Ultra manual login failed")
        });
        let stop_for_paste = stop.clone();
        let outcome = until_cancelled(
            async {
                let mut done = Box::pin(server.block_until_done());
                let mut pasted = paste_task;
                tokio::select! {
                    result = &mut done => {
                        pasted.abort();
                        result.context("Google AI Ultra login failed")
                    }
                    paste_res = &mut pasted => {
                        match paste_res {
                            Ok(Ok(())) => done.await.context("Google AI Ultra manual login failed"),
                            Ok(Err(error)) => {
                                stop_for_paste.shutdown();
                                Err(error)
                            }
                            Err(join_err) => {
                                stop_for_paste.shutdown();
                                Err(anyhow::anyhow!("reading pasted callback URL failed: {join_err}"))
                            }
                        }
                    }
                }
            },
            cancel,
            || stop.shutdown(),
        )
        .await;
        outcome?
    } else {
        on_url(&server.auth_url);
        until_cancelled(
            async {
                server
                    .block_until_done()
                    .await
                    .context("Google AI Ultra browser login failed")
            },
            cancel,
            || stop.shutdown(),
        )
        .await?
    };

    let credential = gents_inference::auth::google_refresh::credential_from_login_tokens(
        node_did,
        &provider,
        &tokens,
        chrono::Utc::now(),
    )?;
    let sign_in =
        gents_inference::auth::credential::store_sign_in(access, credential, opts.label.as_deref())
            .await?;
    Ok(GoogleLoginOutcome { sign_in })
}

pub(crate) fn google_login_result_json(outcome: &GoogleLoginOutcome) -> Value {
    let credential = &outcome.sign_in.credential;
    json!({
        "doc_id": outcome.sign_in.doc_id,
        "label": gents_inference::auth::credential::effective_account_label(credential),
        "result": outcome.sign_in.result,
        "profiles": outcome.sign_in.profiles,
        "credential_id": credential.credential_id,
        "node_did": credential.node_did,
        "provider": credential.provider,
        "account_id": credential.account_id,
        "chatgpt_plan_type": credential.chatgpt_plan_type,
        "is_fedramp": credential.is_fedramp,
        "access_token_expires_at": credential.access_token_expires_at,
        "last_refresh": credential.last_refresh,
        "enabled": credential.enabled,
        "access_token": "<redacted>",
        "refresh_token": "<redacted>",
        "id_token": credential.id_token.as_ref().map(|_| "<redacted>"),
    })
}
