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

fn json_error(status: StatusCode, message: impl Into<String>) -> Response {
    private((status, Json(json!({"error": message.into()}))).into_response())
}

struct LockedHostRelease {
    runtime_access: ConfigAccess,
    guard: gents_pack::plugin::store::StoreGuard,
    home: std::path::PathBuf,
    pack_removed: bool,
    plugins_unselected: bool,
    refusal: Option<Response>,
}

async fn check_host_release_preconditions(
    runtime_access: ConfigAccess,
    store: gents_pack::plugin::store::StoreWriter,
    node_did: &str,
    spec: &ReleasedPackSpec,
) -> std::result::Result<LockedHostRelease, Box<Response>> {
    let home = store.home().to_owned();
    let guard = store
        .lock_until(tokio::time::Instant::now() + gents_pack::plugin::store::LEASE_WAIT)
        .await
        .map_err(|error| {
            Box::new(json_error(
                StatusCode::SERVICE_UNAVAILABLE,
                format!("{error:#}"),
            ))
        })?;
    let inspect_home = home.clone();
    let inspect_spec = spec.clone();
    let (guard, inspection) = tokio::task::spawn_blocking(move || {
        let inspection = gents_pack::pack::home_removal::inspect_documents_release_locked(
            &guard,
            &inspect_home,
            &inspect_spec,
        )?;
        Ok::<_, anyhow::Error>((guard, inspection))
    })
    .await
    .map_err(|error| {
        Box::new(json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            error.to_string(),
        ))
    })?
    .map_err(|error| {
        Box::new(json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("{error:#}"),
        ))
    })?;

    let mut refusal = None;
    let mut pack_removed = false;
    if !inspection.non_documents.is_empty() {
        refusal = Some(json_error(
            StatusCode::CONFLICT,
            format!(
                "cannot release non-documents pack(s) through /packs/release: {}",
                inspection.non_documents.join(", ")
            ),
        ));
    } else {
        pack_removed = true;
        for coordinate in spec.coordinates() {
            match gents_pack::pack::read_installed_pack(&runtime_access, node_did, coordinate).await
            {
                Ok(None) => {}
                Ok(Some(_)) => {
                    pack_removed = false;
                    refusal = Some(json_error(
                        StatusCode::CONFLICT,
                        "pack installation is still present on this node",
                    ));
                    break;
                }
                Err(error) => {
                    return Err(Box::new(json_error(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        format!("{error:#}"),
                    )));
                }
            }
        }
    }

    let mut plugins_unselected = false;
    if pack_removed {
        match gents_pack::pack::ensure_plugins_unreferenced(
            &runtime_access,
            node_did,
            &inspection.plugins,
        )
        .await
        {
            Ok(()) => plugins_unselected = true,
            Err(error) => {
                refusal = Some(json_error(StatusCode::CONFLICT, format!("{error:#}")));
            }
        }
    }

    Ok(LockedHostRelease {
        runtime_access,
        guard,
        home,
        pack_removed,
        plugins_unselected,
        refusal,
    })
}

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
    if let Err(error) = spec.validate() {
        return json_error(StatusCode::BAD_REQUEST, format!("{error:#}"));
    }
    let auth = authorize_private_reader(&state, &identity, &headers).await;
    let authorized = auth.is_ok();
    let mut refusal = auth.err().map(|response| *response);

    let context = if authorized {
        host_release_context(&state)
    } else {
        None
    };
    let store_available = context.is_some();
    if authorized && !store_available {
        refusal = Some(json_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "runtime plugin store unavailable",
        ));
    }

    let checked = match context {
        Some((runtime_access, store)) => {
            match check_host_release_preconditions(runtime_access, store, &state.node_did, &spec)
                .await
            {
                Ok(checked) => Some(checked),
                Err(response) => return *response,
            }
        }
        None => None,
    };

    let pack_removed = checked.as_ref().is_some_and(|checked| checked.pack_removed);
    let plugins_unselected = checked
        .as_ref()
        .is_some_and(|checked| checked.plugins_unselected);
    if !gents_pack::pack::hosted_documents_release_allowed(
        authorized,
        pack_removed,
        plugins_unselected,
        store_available,
    ) {
        return refusal
            .or_else(|| checked.and_then(|checked| checked.refusal))
            .unwrap_or_else(|| {
                json_error(
                    StatusCode::CONFLICT,
                    "pack release precondition not satisfied",
                )
            });
    }

    let Some(checked) = checked else {
        return json_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "runtime plugin store unavailable",
        );
    };
    let release = tokio::spawn(async move {
        gents_pack::pack::home_removal::release_documents_pack_spec_with_guard(
            checked.guard,
            &checked.home,
            Some(&checked.runtime_access),
            &spec,
        )
        .await
    })
    .await;
    match release {
        Ok(Ok(released)) => private(Json(released).into_response()),
        Ok(Err(error)) => json_error(StatusCode::INTERNAL_SERVER_ERROR, format!("{error:#}")),
        Err(error) => json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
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
