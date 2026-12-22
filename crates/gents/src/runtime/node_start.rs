use std::path::Path;
use std::sync::Arc;

use gents_pack::plugin::store::{
    bootstrap_store, list_records, projected_plugins, try_lock_store_shared,
    PublishedPluginReadError, StoreGuard,
};
use gents_store::identity::NodeIdentity;
use gents_store::local::backend_protection::{
    BackendAdmission, BackendProtectionError, PreflightProtectedBackendStore,
};
use gents_store::local::store_key::StoreKey;
use gents_tools::surface::ToolCeiling;

type Result<T> = std::result::Result<T, BackendProtectionError>;

pub type HttpConfigFactory = Box<dyn Fn() -> defra_node::HttpConfig + Send>;

/// Starts the served node with the host's tool ceiling. The installed plugins
/// it projects are read under the plugin store's shared lock, which is held
/// until the node has started.
pub async fn start_node(
    preflight: PreflightProtectedBackendStore<'_>,
    key: &StoreKey,
    runtime: Arc<dyn NodeIdentity>,
    http: Option<HttpConfigFactory>,
    p2p: Option<defra_node::PincConfig>,
    ceiling: ToolCeiling,
    plugin_home: &Path,
) -> Result<(Arc<defra_node::Node>, BackendAdmission)> {
    let (plugins, _plugin_guard) = installed_plugins(plugin_home).await?;
    start_with_plugins(preflight, key, runtime, http, p2p, ceiling, plugins).await
}

/// The plugins installed in `plugin_home`, read under the plugin store's
/// shared lock, which the returned guard holds until the caller's node has
/// started.
pub async fn installed_plugins(
    plugin_home: &Path,
) -> Result<(Vec<gents_store::local::ProjectedPlugin>, StoreGuard)> {
    let plugin_home = plugin_home.to_owned();
    let (plugins, guard) = nuclei::task::spawn_blocking(move || {
        bootstrap_store(&plugin_home)?;
        let guard = try_lock_store_shared(&plugin_home)?;
        let plugins = list_records(&plugin_home).map_err(PublishedPluginReadError::Read)?;
        Ok::<_, PublishedPluginReadError>((plugins, guard))
    })
    .join()
    .await
    .map_err(|error| BackendProtectionError::Join(error.to_string()))?
    .map_err(|error| BackendProtectionError::Schema(error.into()))?;
    Ok((projected_plugins(&plugins), guard))
}

/// Starts the node for a caller that already holds the home's exclusive
/// plugin store lock: the installed plugins it projects are read under that
/// guard, because a shared lock taken here would refuse against the caller's
/// own exclusive one.
pub async fn start_node_under_plugin_store(
    preflight: PreflightProtectedBackendStore<'_>,
    key: &StoreKey,
    runtime: Arc<dyn NodeIdentity>,
    http: Option<HttpConfigFactory>,
    p2p: Option<defra_node::PincConfig>,
    ceiling: ToolCeiling,
    guard: &StoreGuard,
) -> Result<(Arc<defra_node::Node>, BackendAdmission)> {
    let plugin_home = guard.home().to_owned();
    let plugins = nuclei::task::spawn_blocking(move || list_records(&plugin_home))
        .join()
        .await
        .map_err(|error| BackendProtectionError::Join(error.to_string()))?
        .map_err(|error| {
            BackendProtectionError::Schema(PublishedPluginReadError::Read(error).into())
        })?;
    start_with_plugins(
        preflight,
        key,
        runtime,
        http,
        p2p,
        ceiling,
        projected_plugins(&plugins),
    )
    .await
}

async fn start_with_plugins(
    preflight: PreflightProtectedBackendStore<'_>,
    key: &StoreKey,
    runtime: Arc<dyn NodeIdentity>,
    http: Option<HttpConfigFactory>,
    p2p: Option<defra_node::PincConfig>,
    ceiling: ToolCeiling,
    plugins: Vec<gents_store::local::ProjectedPlugin>,
) -> Result<(Arc<defra_node::Node>, BackendAdmission)> {
    #[cfg(feature = "vera")]
    let desk = gents_shared_home::HomeDesk::open_preflight_async(&preflight, key)
        .await?
        .map(Arc::new);
    #[cfg(feature = "vera")]
    let handler = if p2p.is_some() {
        desk.as_ref().map(|desk| {
            Arc::new(gents_shared_home::device_channel::DeviceChannelHandler::new(desk.clone()))
        })
    } else {
        None
    };
    let mut composition = gents_observe::lifecycle_hooks::composition();
    composition.attach(gents_pack::actor::PackActorCallRouter::new())?;
    let pack_router = p2p.is_some().then(gents_pack::actor::PackStreamRouter::new);
    if let Some(router) = &pack_router {
        composition.attach(router.clone())?;
    }
    #[cfg(feature = "vera")]
    if let Some(desk) = &desk {
        composition.attach(desk.clone())?;
    }
    let hub_count = p2p.as_ref().map_or(0, |config| config.hubs.len());
    let started = preflight
        .start_node_with_projection(
            key,
            runtime,
            move |mut builder| {
                if let Some(make_http) = &http {
                    builder = builder.with_http(make_http());
                }
                if let Some(p2p) = p2p.clone() {
                    builder = builder.with_pinc(p2p);
                }
                if let Some(router) = &pack_router {
                    builder = router.clone().register_on(builder);
                }
                #[cfg(feature = "vera")]
                if let Some(handler) = handler.clone() {
                    builder = builder
                        .with_stream_protocol(gents_shared_home::device_channel::PROTOCOL, handler);
                }
                builder
            },
            Arc::new(ceiling),
            plugins,
            &composition,
        )
        .await?;
    gents_p2p::p2p::broadcast_gating::set_configured_hub_count(&started.0, hub_count);
    #[cfg(feature = "vera")]
    if let Some(desk) = desk {
        desk.attach(&started.0);
    }
    Ok(started)
}
