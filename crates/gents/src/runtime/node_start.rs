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

/// Starts the served node with the host's tool ceiling. The installed plugins
/// it projects are read under the plugin store's shared lock, which is held
/// until the node has started.
pub async fn start_node(
    preflight: PreflightProtectedBackendStore<'_>,
    key: &StoreKey,
    runtime: Arc<dyn NodeIdentity>,
    http: Option<defra_node::HttpConfig>,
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
    let (plugins, guard) = tokio::task::spawn_blocking(move || {
        bootstrap_store(&plugin_home)?;
        let guard = try_lock_store_shared(&plugin_home)?;
        let plugins = list_records(&plugin_home).map_err(PublishedPluginReadError::Read)?;
        Ok::<_, PublishedPluginReadError>((plugins, guard))
    })
    .await?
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
    http: Option<defra_node::HttpConfig>,
    p2p: Option<defra_node::PincConfig>,
    ceiling: ToolCeiling,
    guard: &StoreGuard,
) -> Result<(Arc<defra_node::Node>, BackendAdmission)> {
    let plugin_home = guard.home().to_owned();
    let plugins = tokio::task::spawn_blocking(move || list_records(&plugin_home))
        .await?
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
    http: Option<defra_node::HttpConfig>,
    p2p: Option<defra_node::PincConfig>,
    ceiling: ToolCeiling,
    plugins: Vec<gents_store::local::ProjectedPlugin>,
) -> Result<(Arc<defra_node::Node>, BackendAdmission)> {
    #[cfg(feature = "vera")]
    let desk = preflight.device_desk(key)?.map(Arc::new);
    #[cfg(feature = "vera")]
    let handler = p2p.as_ref().and(desk.as_ref()).map(|desk| {
        Arc::new(gents_p2p::device_channel::DeviceChannelHandler::new(
            desk.clone(),
        ))
    });
    #[cfg(feature = "vera")]
    let pairing = desk.as_ref().map(|_| {
        Arc::new(
            gents_p2p::p2p_reconcile::pairing_stream::PairingStreamHandler::new(runtime.clone()),
        )
    });
    #[cfg(feature = "vera")]
    let pairing_handler = pairing.clone();
    #[cfg(feature = "vera")]
    let submission = p2p.as_ref().and(desk.as_ref()).map(|desk| {
        Arc::new(gents_p2p::device_channel::DeviceSubmissionRelay::new(
            desk.clone(),
        ))
    });
    #[cfg(feature = "vera")]
    let submission_handler = submission.clone();
    let composition = gents_automation::lifecycle_hooks::composition();
    #[cfg(feature = "vera")]
    let composition = {
        let mut composition = composition;
        if let Some(desk) = &desk {
            composition.attach(desk.clone())?;
        }
        composition
    };
    let started = preflight
        .start_node_with_projection(
            key,
            runtime,
            move |mut builder| {
                if let Some(http) = http {
                    builder = builder.with_http(http);
                }
                if let Some(p2p) = p2p {
                    builder = builder.with_pinc(p2p);
                }
                #[cfg(feature = "vera")]
                if let Some(handler) = handler {
                    builder =
                        builder.with_stream_protocol(gents_p2p::device_channel::PROTOCOL, handler);
                }
                #[cfg(feature = "vera")]
                if let Some(handler) = pairing_handler {
                    builder = builder.with_stream_protocol(
                        gents_p2p::p2p_reconcile::pairing_stream::PROTOCOL,
                        handler,
                    );
                }
                #[cfg(feature = "vera")]
                if let Some(handler) = submission_handler {
                    builder = builder.with_stream_protocol(
                        gents_p2p::device_channel::SUBMISSION_PROTOCOL,
                        handler,
                    );
                }
                builder
            },
            Arc::new(ceiling),
            plugins,
            &composition,
        )
        .await?;
    #[cfg(feature = "vera")]
    if let Some(desk) = desk {
        desk.attach(&started.0);
    }
    #[cfg(feature = "vera")]
    if let Some(pairing) = pairing {
        pairing.attach(&started.0);
    }
    #[cfg(feature = "vera")]
    if let Some(submission) = submission {
        submission.attach(&started.0);
        if let Some(hosted) = started.0.embedded_vera() {
            hosted.set_submission_forwarder(submission);
        }
    }
    Ok(started)
}
