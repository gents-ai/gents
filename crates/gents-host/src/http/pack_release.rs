use anyhow::{Context, Result};
use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use gents_pack::pack::home_removal::{DocumentsRelease, ReleasedPackSpec};
use gents_store::config_client::{ConfigAccess, GraphqlEndpoint};
use serde_json::json;

use super::private_reader::{authorize_private_reader, private};
use super::router::RuntimeHttpState;

pub const PATH: &str = "/packs/release";

/// Releases home-side records, plugin records, unreferenced plugin bytes,
/// materialized asset caches and unreferenced archives on the host after a
/// documents pack was removed over GraphQL
/// (Lean `Configuration.hostedDocumentsReleaseAllowed`).
pub async fn release_handler(
    State(state): State<RuntimeHttpState>,
    identity: defra_http::ExtractIdentity,
    headers: HeaderMap,
    Json(spec): Json<ReleasedPackSpec>,
) -> Response {
    if let Err(refused) = authorize_private_reader(&state, &identity, &headers).await {
        return *refused;
    }
    let Some((runtime_access, store)) = host_release_context(&state) else {
        let _ = gents_pack::pack::hosted_documents_release_allowed(true, false, false, false);
        return private(
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"error": "runtime plugin store unavailable"})),
            )
                .into_response(),
        );
    };
    let mut pack_removed = true;
    for coordinate in spec.coordinates() {
        match gents_pack::pack::read_installed_pack(&runtime_access, &state.node_did, coordinate)
            .await
        {
            Ok(None) => {}
            Ok(Some(_)) => {
                pack_removed = false;
                break;
            }
            Err(error) => {
                return private(
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({"error": format!("{error:#}")})),
                    )
                        .into_response(),
                );
            }
        }
    }
    if !gents_pack::pack::hosted_documents_release_allowed(true, pack_removed, true, true) {
        return private(
            (
                StatusCode::CONFLICT,
                Json(json!({"error": "pack installation is still present on this node"})),
            )
                .into_response(),
        );
    }
    let plugins = spec.plugin_coordinates();
    let unselected = match gents_pack::pack::ensure_plugins_unreferenced(
        &runtime_access,
        &state.node_did,
        &plugins,
    )
    .await
    {
        Ok(()) => true,
        Err(error) => {
            if !gents_pack::pack::hosted_documents_release_allowed(true, true, false, true) {
                return private(
                    (
                        StatusCode::CONFLICT,
                        Json(json!({"error": format!("{error:#}")})),
                    )
                        .into_response(),
                );
            }
            false
        }
    };
    if !gents_pack::pack::hosted_documents_release_allowed(true, pack_removed, unselected, true) {
        return private(
            (
                StatusCode::CONFLICT,
                Json(json!({"error": "pack release precondition not satisfied"})),
            )
                .into_response(),
        );
    }
    let release = tokio::spawn(async move {
        gents_pack::pack::home_removal::release_documents_pack_spec(
            &store,
            Some(&runtime_access),
            &spec,
        )
        .await
    })
    .await;
    match release {
        Ok(Ok(released)) => private(Json(released).into_response()),
        Ok(Err(error)) => private(
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": format!("{error:#}")})),
            )
                .into_response(),
        ),
        Err(error) => private(
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": error.to_string()})),
            )
                .into_response(),
        ),
    }
}

fn host_release_context(
    state: &RuntimeHttpState,
) -> Option<(ConfigAccess, gents_pack::plugin::store::StoreWriter)> {
    state.home.as_ref()?;
    let runtime = state.activation_runtime.get()?;
    let store = runtime.plugin_store_writer()?;
    let node = runtime.observation_node().clone();
    let runtime_did = identity::Did::new(&state.node_did).ok()?;
    if node.node_identity_did() != Some(runtime_did.as_str()) {
        return None;
    }
    Some((ConfigAccess::local_as(node, runtime_did), store))
}

/// Calls the host runtime's `/packs/release` endpoint after `remove_pack`
/// succeeded over `endpoint`, releasing home-side install records, plugin
/// records, unreferenced plugin bytes, asset caches and stored archives.
pub async fn release_remote(
    endpoint: &GraphqlEndpoint,
    report: &gents_pack::pack::RemoveReport,
) -> Result<DocumentsRelease> {
    let mut url = reqwest::Url::parse(endpoint.url())?;
    let prefix = url
        .path()
        .strip_suffix("/api/v0/graphql")
        .context("hosted pack release requires a Gents runtime GraphQL endpoint")?
        .to_owned();
    url.set_path(&format!("{prefix}{PATH}"));
    let client = tokio::task::spawn_blocking(|| {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
    })
    .await??;
    let spec = ReleasedPackSpec::from(report);
    crate::http_client::endpoint_get_json(endpoint, |endpoint| {
        endpoint.authorize(client.post(url.clone()).json(&spec))
    })
    .await
    .with_context(|| format!("releasing {} on the host runtime", report.pack))
}
