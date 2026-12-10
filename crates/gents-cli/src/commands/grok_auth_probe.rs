use anyhow::{bail, Context, Result};
use serde::Deserialize;

use crate::cli::args::GrokAuthProbeArgs;
use crate::resolve_config_access;
use gents_service::home_state::resolve_node_did;

#[derive(Deserialize)]
struct ModelsResponse {
    #[serde(default)]
    models: Vec<ModelSummary>,
    #[serde(default)]
    data: Vec<ModelSummary>,
}

/// One catalog entry, tolerant of every shape the proxy is known to serve:
/// official `/models-v2` entries (`model` / `modelId` / `name`; `id` is a row
/// id), plus OpenAI-style (`id`) and slug-style (`slug` / `display_name`).
#[derive(Deserialize)]
struct ModelSummary {
    #[serde(default)]
    model: String,
    #[serde(default, rename = "modelId")]
    model_id: String,
    #[serde(default)]
    slug: String,
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    display_name: String,
}

impl ModelSummary {
    fn rendered(self) -> Option<String> {
        let id = [self.model, self.model_id, self.slug, self.id]
            .into_iter()
            .find(|value| !value.trim().is_empty())?;
        let display_name = if !self.display_name.trim().is_empty() {
            self.display_name
        } else {
            self.name
        };
        let display_name = display_name.trim();
        if display_name.is_empty() || display_name == id {
            Some(id)
        } else {
            Some(format!("{id} ({display_name})"))
        }
    }
}

fn rendered_model_names(body: &[u8]) -> Result<Vec<String>> {
    let ModelsResponse { models, data } =
        serde_json::from_slice(body).context("failed to decode models response")?;
    let mut rendered = models
        .into_iter()
        .chain(data)
        .filter_map(ModelSummary::rendered)
        .collect::<Vec<_>>();
    rendered.sort();
    Ok(rendered)
}

pub(crate) async fn grok_auth_probe(args: GrokAuthProbeArgs, edge: edge::Edge) -> Result<()> {
    let (access, home_dir) =
        resolve_config_access(args.home.as_deref(), args.graphql.as_deref()).await?;
    let node_did = resolve_node_did(Some(&home_dir), args.node_did.as_deref())?;
    let provider = gents_inference::clients::xai_grok::normalize_provider(&args.provider);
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
            gents_inference::clients::xai_grok::classify_xai_auth_error(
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
    let backend_url = gents_inference::clients::xai_grok::default_backend_endpoint();
    let models_url = format!("{}/models-v2", backend_url.trim_end_matches('/'));
    let mut request = net::http::Client::new(edge)
        .get(&models_url)
        .bearer_auth(&credential.access_token);
    for (name, value) in
        gents_inference::clients::xai_grok::build_xai_grok_oauth_headers(client_version.as_deref())?
    {
        if let Some(name) = name {
            request = request.header(name, value);
        }
    }

    let response = request
        .send()
        .await
        .context("failed to send models request to Grok OAuth backend")?;
    let status = response.status();
    let body = response
        .bytes()
        .await
        .context("failed to read models response from Grok OAuth backend")?;
    if !status.is_success() {
        let body = String::from_utf8_lossy(&body);
        if status.as_u16() == 401 {
            let guidance = gents_inference::clients::xai_grok::classify_xai_auth_error(
                node_did,
                provider,
                &gents_inference::auth::credential::OAuthAuthProblem::Expired,
            );
            bail!("models request failed with HTTP {status}: {body}\n{guidance}");
        }
        if status.as_u16() == 403 {
            let guidance = gents_inference::clients::xai_grok::classify_xai_auth_error(
                node_did,
                provider,
                &gents_inference::auth::credential::OAuthAuthProblem::NotEntitled,
            );
            bail!("models request failed with HTTP {status}: {body}\n{guidance}");
        }
        if status.as_u16() == 426 {
            bail!(
                "models request failed with HTTP {status}: {body}\n{}",
                gents_inference::clients::xai_grok::grok_client_version_gate_guidance(
                    client_version.as_deref()
                )
            );
        }
        bail!("models request failed with HTTP {status}: {body}");
    }
    let rendered = rendered_model_names(&body)?;

    writeln!(out, "Credential: {}", credential.credential_id)?;
    writeln!(out, "Auth: Grok / xAI OAuth (subscription proxy)")?;
    writeln!(out, "Backend: {backend_url}")?;
    writeln!(
        out,
        "Access token expires: {}",
        credential.access_token_expires_at
    )?;
    if !gents_inference::auth::credential::token_is_fresh(credential.access_token_expires_at) {
        writeln!(
            out,
            "Note: access token is within the refresh skew window; the owner runtime will refresh on next use."
        )?;
    }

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
