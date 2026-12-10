use anyhow::{bail, Context, Result};
use serde::Deserialize;

use crate::cli::args::CodexAuthProbeArgs;
use crate::resolve_config_access;
use gents_service::home_state::resolve_node_did;

#[derive(Deserialize)]
struct ModelsResponse {
    #[serde(default)]
    models: Vec<ModelSummary>,
    #[serde(default)]
    data: Vec<OpenAiModelSummary>,
}

#[derive(Deserialize)]
struct ModelSummary {
    slug: String,
    #[serde(default)]
    display_name: String,
}

#[derive(Deserialize)]
struct OpenAiModelSummary {
    id: String,
}

pub(crate) async fn codex_auth_probe(args: CodexAuthProbeArgs, edge: edge::Edge) -> Result<()> {
    let (access, home_dir) =
        resolve_config_access(args.home.as_deref(), args.graphql.as_deref()).await?;
    let node_did = resolve_node_did(Some(&home_dir), args.node_did.as_deref())?;
    let provider = gents_inference::clients::chatgpt_codex::normalize_provider(&args.provider);
    let blocks = crate::commands::accounts::probe_each_account(
        &access,
        &node_did,
        &provider,
        |credential, client_version| {
            probe_account(
                credential,
                client_version,
                &node_did,
                &provider,
                args.max_models,
                edge.clone(),
            )
        },
    )
    .await?;
    if blocks.is_empty() {
        bail!(
            "{}",
            gents_inference::auth::credential::classify_chatgpt_auth_error(
                &node_did,
                &provider,
                &gents_inference::auth::credential::OAuthAuthProblem::Missing,
            )
        );
    }
    println!("Node DID: {node_did}");
    for block in blocks {
        println!("\n{block}");
    }
    Ok(())
}

async fn probe_account(
    credential: gents_inference::auth::credential::OAuthCredential,
    client_version: Option<String>,
    node_did: &str,
    provider: &str,
    max_models: usize,
    edge: edge::Edge,
) -> Result<String> {
    use std::fmt::Write;
    let mut out = String::new();
    let backend_url = gents_inference::clients::chatgpt_codex::default_backend_endpoint();
    let models_url = format!("{}/models", backend_url.trim_end_matches('/'));
    let mut request = net::http::Client::new(edge)
        .get(&models_url)
        .query(&[(
            "client_version",
            gents_inference::clients::chatgpt_codex::chatgpt_codex_client_version(
                client_version.as_deref(),
            ),
        )])
        .bearer_auth(&credential.access_token);
    for (name, value) in gents_inference::clients::chatgpt_codex::build_chatgpt_codex_headers(
        credential.account_id.as_deref(),
        credential.is_fedramp,
        client_version.as_deref(),
    )? {
        if let Some(name) = name {
            request = request.header(name, value);
        }
    }

    let response = request
        .send()
        .await
        .context("failed to send models request to ChatGPT Codex backend")?;
    let status = response.status();
    let etag = response
        .headers()
        .get("etag")
        .and_then(|value| value.to_str().ok())
        .map(ToString::to_string);
    let body = response
        .bytes()
        .await
        .context("failed to read models response from ChatGPT Codex backend")?;
    if !status.is_success() {
        let body = String::from_utf8_lossy(&body);
        if status.as_u16() == 401 || status.as_u16() == 403 {
            let guidance = gents_inference::auth::credential::classify_chatgpt_auth_error(
                node_did,
                provider,
                &gents_inference::auth::credential::OAuthAuthProblem::Expired,
            );
            bail!("models request failed with HTTP {status}: {body}\n{guidance}");
        }
        bail!("models request failed with HTTP {status}: {body}");
    }
    let ModelsResponse { models, data } =
        serde_json::from_slice(&body).context("failed to decode models response")?;

    writeln!(out, "Credential: {}", credential.credential_id)?;
    writeln!(
        out,
        "Auth: ChatGPT (account: {}, plan: {})",
        credential
            .account_id
            .as_deref()
            .unwrap_or("<unknown-account>"),
        credential.chatgpt_plan_type.as_deref().unwrap_or("Unknown")
    )?;
    writeln!(out, "Backend: {backend_url}")?;
    writeln!(
        out,
        "Access token expires: {}",
        credential.access_token_expires_at
    )?;
    if let Some(etag) = etag {
        writeln!(out, "Models etag: {etag}")?;
    }
    let mut rendered = models
        .into_iter()
        .map(|model| {
            let display_name = model.display_name.trim();
            if display_name.is_empty() || display_name == model.slug {
                model.slug
            } else {
                format!("{} ({display_name})", model.slug)
            }
        })
        .chain(data.into_iter().map(|model| model.id))
        .collect::<Vec<_>>();
    rendered.sort();
    writeln!(out, "Models returned: {}", rendered.len())?;

    let max_models = max_models.min(rendered.len());
    for model in rendered.iter().take(max_models) {
        writeln!(out, "- {model}")?;
    }

    if max_models < rendered.len() {
        writeln!(out, "- ... {} more", rendered.len() - max_models)?;
    }

    Ok(out)
}
