use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use gents_protocol::row::{
    decode_node_readiness_snapshot, NodeReadinessProcessState, NodeReadinessRow,
};
use gents_service::home_state::{
    default_data_dir, home_graphql_endpoint, init_config_path, load_initialized_home_identity,
    read_init_config, read_runtime_state, resolve_graphql_endpoint, resolve_home_dir,
};
use gents_service::keychain_wait;
use gents_store::config_client::{ConfigAccess, GraphqlEndpoint};
use gents_store::identity::{KeyIdentity, NodeIdentity};
use serde_json::Value;

use crate::args::ManifestNodeDidBindingArg;
use crate::{DEFAULT_INIT_ENDPOINT, DEFAULT_INIT_MODEL_NAME};

/// Availability probing is a single bounded request so a stale endpoint does
/// not indefinitely delay the caller's choice of access path.
pub async fn graphql_endpoint_available(graphql: &str) -> bool {
    gents_service::repair::serving_status(graphql)
        .await
        .is_some()
}

pub fn current_keychain_wait(user_home: &Path) -> Option<String> {
    let now_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    let record = keychain_wait::read(&keychain_wait::wait_file(user_home))?;
    record
        .is_current(now_unix, gents_service::native_service::process_exists)
        .then(|| keychain_wait::message(&record))
}

pub fn absolutize(path: PathBuf) -> Result<PathBuf> {
    if path.is_absolute() {
        Ok(path)
    } else {
        Ok(std::env::current_dir()
            .context("resolving current directory")?
            .join(path))
    }
}

pub fn host_executable() -> Option<PathBuf> {
    std::env::current_exe().ok()
}

pub fn embedded_runtime_options() -> gents::DocumentRuntimeOptions {
    gents::DocumentRuntimeOptions {
        native_executables: gents_tools::native::NativeExecutables {
            host: host_executable(),
            ..Default::default()
        },
        ..Default::default()
    }
}

/// A path as one shell word, for a command printed for a person to paste. Only an
/// interior NUL cannot be quoted, and no path has one.
pub fn shell_word(path: &Path) -> String {
    let path = path.to_string_lossy();
    shlex::try_quote(&path).map_or_else(|_| path.to_string(), |quoted| quoted.into_owned())
}

pub fn server_start_failure_hint(home_dir: &Path) -> String {
    format!(
        "Next:\n  1. For the default local backend, run `llama-server -hf {DEFAULT_INIT_MODEL_NAME}` and make sure it is listening on {DEFAULT_INIT_ENDPOINT}\n  2. Point the backend elsewhere: save the output of `gents config backend show <ID> --home {home}` without its `_docID`, edit `endpoint`, and load it with `gents config backend set --file <backend.json> --home {home}` (`gents config backend list --home {home}` names the backend)\n  3. Inspect the initialized home at {}\n  4. If persisted runtime state is stale, run `gents runtime reset --home {}`",
        init_config_path(home_dir).display(),
        home_dir.display(),
        home = shell_word(home_dir),
    )
}

pub async fn resolve_config_access(
    home: Option<&Path>,
    explicit_graphql: Option<&str>,
) -> Result<(ConfigAccess, PathBuf)> {
    let resolved = resolve_config_access_inner(home, explicit_graphql, false, None, None).await?;
    Ok((resolved.access, resolved.home))
}

/// [`resolve_config_access`] for a caller holding the home's exclusive plugin
/// store lock across the access, so an offline open reads installed plugins
/// under that guard instead of contending with it.
pub async fn resolve_config_access_under_plugin_store(
    home: &Path,
    guard: &gents_pack::plugin::store::StoreGuard,
) -> Result<(ConfigAccess, PathBuf)> {
    let resolved = resolve_config_access_inner(Some(home), None, false, Some(guard), None).await?;
    Ok((resolved.access, resolved.home))
}

pub async fn resolve_pack_config_access(
    home: Option<&Path>,
    explicit_graphql: Option<&str>,
) -> Result<(ConfigAccess, PathBuf, Option<GraphqlEndpoint>)> {
    let resolved = resolve_config_access_inner(home, explicit_graphql, true, None, None).await?;
    Ok((resolved.access, resolved.home, resolved.endpoint))
}

struct ResolvedConfigAccess {
    access: ConfigAccess,
    home: PathBuf,
    endpoint: Option<GraphqlEndpoint>,
    #[cfg(feature = "vera")]
    operator: Option<LocalOperator>,
}

#[cfg(feature = "vera")]
struct LocalOperator {
    store_key: gents_store::local::store_key::StoreKey,
    identity: std::sync::Arc<dyn NodeIdentity>,
}

#[cfg(feature = "vera")]
pub struct LocalOperatorAccess {
    pub access: ConfigAccess,
    pub home: PathBuf,
    pub endpoint: GraphqlEndpoint,
    pub store_key: gents_store::local::store_key::StoreKey,
    pub identity: std::sync::Arc<dyn NodeIdentity>,
}

#[cfg_attr(not(feature = "vera"), allow(dead_code))]
enum OfflineChannel<'a> {
    Device(&'a str),
    Pairing(std::net::SocketAddr),
}

#[cfg(feature = "vera")]
pub async fn resolve_local_operator_access(
    home: Option<&Path>,
    remote_device: Option<&str>,
) -> Result<Option<LocalOperatorAccess>> {
    resolve_local_operator(home, remote_device.map(OfflineChannel::Device)).await
}

#[cfg(feature = "vera")]
pub async fn resolve_local_pairing_access(
    home: &Path,
    bind: std::net::SocketAddr,
) -> Result<Option<LocalOperatorAccess>> {
    resolve_local_operator(Some(home), Some(OfflineChannel::Pairing(bind))).await
}

#[cfg(feature = "vera")]
async fn resolve_local_operator(
    home: Option<&Path>,
    channel: Option<OfflineChannel<'_>>,
) -> Result<Option<LocalOperatorAccess>> {
    let resolved = resolve_config_access_inner(home, None, true, None, channel).await?;
    Ok(resolved
        .operator
        .zip(resolved.endpoint)
        .map(|(operator, endpoint)| LocalOperatorAccess {
            access: resolved.access,
            home: resolved.home,
            endpoint,
            store_key: operator.store_key,
            identity: operator.identity,
        }))
}

fn use_recorded(recorded: bool, ready: bool, held: bool) -> bool {
    recorded && (ready || held)
}

async fn recorded_access(home: &Path, held: bool) -> Result<Option<ConfigAccess>> {
    let state = read_runtime_state(home)?;
    let ready = match &state {
        Some(runtime) if !held => graphql_endpoint_available(&runtime.graphql).await,
        _ => false,
    };
    if !use_recorded(state.is_some(), ready, held) {
        return Ok(None);
    };
    let state = state.context("missing runtime state")?;
    let endpoint = home_graphql_endpoint(home, state.graphql).await?;
    if let Some(task) = gents_store::config_client::owed::spawn_settlement(
        endpoint.clone(),
        state.node_did,
        |failed| tracing::warn!("{failed}"),
    ) {
        task.detach();
    }
    Ok(Some(ConfigAccess::Graphql(
        endpoint.with_client_signed_agent_creates(),
    )))
}

#[test]
fn recorded_runtime_routing_matches_lean() {
    gents_lean_vocab::families::client_runtime_access_use_recorded::replay(|i| {
        use_recorded(i.recorded, i.ready, i.held)
    });
}

async fn resolve_config_access_inner(
    home: Option<&Path>,
    explicit_graphql: Option<&str>,
    local_http: bool,
    plugin_guard: Option<&gents_pack::plugin::store::StoreGuard>,
    channel: Option<OfflineChannel<'_>>,
) -> Result<ResolvedConfigAccess> {
    #[cfg(not(feature = "vera"))]
    let _ = channel;
    let home_dir = resolve_home_dir(home);
    if let Some(guard) = plugin_guard {
        guard.for_home(&home_dir)?;
    }
    let client_identity = gents_service::home_state::client_identity_for(&home_dir).await?;
    if let Some(graphql) = explicit_graphql
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        let endpoint = resolve_graphql_endpoint(Some(graphql), home).await?;
        return Ok(remote_config_access(
            ConfigAccess::Graphql(endpoint.with_client_signed_agent_creates()),
            home_dir,
        ));
    }
    if let Some(access) = recorded_access(&home_dir, false).await? {
        return Ok(remote_config_access(access, home_dir));
    }

    let config = read_init_config(&home_dir)?.context("home is not initialized")?;
    gents_store::local::document_acp::ensure_home_opens(&config)?;
    let data_dir = default_data_dir(&home_dir);
    anyhow::ensure!(
        nuclei::fs::metadata(&data_dir)
            .await
            .is_ok_and(|metadata| metadata.is_dir()),
        "the initialized data directory {} is unavailable",
        data_dir.display()
    );
    gents_store::local::backend_protection::refuse_other_lineage(&data_dir)?;
    let claim = match gents_store::local::home::acquire_store(
        &home_dir,
        &data_dir,
        gents_store::local::home::STORE_RELEASE_WAIT,
    )
    .await
    {
        Ok(claim) => claim,
        Err(error) => {
            if error.lock_held().is_some_and(|lock| !lock.releasing) {
                if let Some(access) = recorded_access(&home_dir, true).await? {
                    return Ok(remote_config_access(access, home_dir));
                }
                return Err(anyhow::Error::from(error).context(
                    "the store holder has not published a runtime endpoint. If it is serving, pass its URL with --graphql",
                ));
            }
            return Err(error.into());
        }
    };
    let store_key =
        gents_store::local::store_key::open_home_store_key(&home_dir, &data_dir).await?;
    let protected = gents_store::local::backend_protection::ProtectedBackendStore::open(
        &data_dir, &store_key, &claim,
    )
    .await?
    .with_shared_home(gents_shared_home::lifecycle());
    let runtime_identity = load_initialized_home_identity(&home_dir, &config)?;
    #[cfg(feature = "vera")]
    let p2p = match channel {
        Some(OfflineChannel::Device(device)) => {
            let home = home_dir.clone();
            let data = data_dir.clone();
            let own = runtime_identity.did().to_owned();
            let device = device.to_owned();
            nuclei::task::spawn_blocking(move || {
                gents_host::serve::offline_device_channel_config(&home, &data, &own, &device)
            })
            .await?
        }
        Some(OfflineChannel::Pairing(bind)) => {
            let home = home_dir.clone();
            let data = data_dir.clone();
            let own = runtime_identity.did().to_owned();
            let account = client_identity.did().to_owned();
            Some(nuclei::task::spawn_blocking(move || -> Result<_> {
                use gents_store::local::document_acp::{recorded_deployment, SharedDevice, VeraConnection};
                let record = recorded_deployment(&data)?.context("pair from a shared Vera home")?;
                anyhow::ensure!(matches!(record.connection, VeraConnection::Shared { account: ref owner, device: SharedDevice::Active } if owner.as_str() == account), "the pairing client must hold the active home's account key");
                let settings = gents_service::network_settings::NetworkSettings::read(&home)?;
                let config = gents_host::serve::offline_pairing_channel_config(&home, &data, bind)?;
                gents_shared_home::state_reach(&data, &own, gents_shared_home::StatedReach {
                    interface: (!bind.ip().is_loopback()).then_some(bind.ip()),
                    address: settings.reach_me_at,
                })?;
                Ok(config)
            }).await?)
        }
        None => None,
    };
    #[cfg(not(feature = "vera"))]
    let p2p = None;
    let protected = protected
        .preflight(&store_key, &runtime_identity, config.document_acp)
        .await?;
    // Offline client writes are signed by the client key and travel through
    // this owned node's loopback endpoint, as `gents init` publishes them.
    let (listener, address) = nuclei::task::spawn_blocking(|| -> std::io::Result<_> {
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?;
        Ok((listener, address))
    })
    .await?;
    let endpoint = gents_store::config_client::GraphqlEndpoint::as_principal(
        format!("http://{address}/api/v0/graphql"),
        client_identity.did(),
    )
    .with_client_signing_capability(client_identity.client_signing_capability()?)?
    .with_client_signed_agent_creates();
    // Owner-staged relationship changes of those writes are decided by this
    // node's own route, as the serving runtime decides them.
    let owner_staged = gents_store::config_client::OwnerStagedRoute::new();
    let owner_staged_router = owner_staged.router();
    let fence_route = owner_staged.clone();
    let router_transform: std::sync::Arc<dyn Fn(axum::Router) -> axum::Router + Send + Sync> =
        std::sync::Arc::new(move |router| fence_route.wrap_relationship_fence(router));
    let http: Option<gents::runtime::node_start::HttpConfigFactory> = Some(Box::new(move || {
        let cloned = listener
            .try_clone()
            .expect("cloning bound loopback listener");
        gents::defra_node::HttpConfig::with_listener(cloned)
            .expect("building HTTP config from bound listener")
            .with_extra_routes(owner_staged_router.clone())
            .with_router_transform(router_transform.clone())
    }));
    let (node, _admission) = match plugin_guard {
        Some(guard) => {
            gents::runtime::node_start::start_node_under_plugin_store(
                protected,
                &store_key,
                runtime_identity.clone(),
                http,
                p2p,
                gents_tools::surface::ToolCeiling::meta_only(),
                guard,
            )
            .await?
        }
        None => {
            gents::runtime::node_start::start_node(
                protected,
                &store_key,
                runtime_identity.clone(),
                http,
                p2p,
                gents_tools::surface::ToolCeiling::meta_only(),
                &home_dir,
            )
            .await?
        }
    };
    let endpoint = endpoint
        .with_local_home_schema(&node)?
        .with_reported_delegation_audience(gents_store::local::document_acp::status_reports(
            config.document_acp,
            gents_store::local::document_acp::node_delegation_audience(&node),
        ))?;
    let migration_node = node.clone();
    let access = ConfigAccess::claimed_local_as(
        node.clone(),
        claim,
        identity::Did::new(client_identity.did().to_owned())?,
    )?
    .with_client_signed_writes_through(endpoint.clone())?;
    let local_endpoint = local_http.then_some(endpoint);
    gents_store::schema::catalog::ensure_runtime_owned(migration_node)
        .await
        .map_err(|error| {
            gents_store::local::storage_backend::classify_store_error(error, &data_dir)
        })?;
    gents_store::local::store_key::upgrade::finish(&data_dir)?;
    owner_staged.serve(&node, runtime_identity.clone());
    Ok(ResolvedConfigAccess {
        access,
        home: home_dir,
        endpoint: local_endpoint,
        #[cfg(feature = "vera")]
        operator: Some(LocalOperator {
            store_key,
            identity: runtime_identity,
        }),
    })
}

fn remote_config_access(access: ConfigAccess, home: PathBuf) -> ResolvedConfigAccess {
    ResolvedConfigAccess {
        access,
        home,
        endpoint: None,
        #[cfg(feature = "vera")]
        operator: None,
    }
}

/// `home` must come from [`overwritable_home`]; the held store lock is kept so
/// a runtime cannot take the store while it is wiped.
pub fn dangerously_overwrite_home(home: &Path, keep: &Path) -> Result<()> {
    remove_tree_except(home, keep)
        .with_context(|| format!("dangerously overwriting {}", home.display()))
}

pub fn overwritable_home(home_dir: &Path, user_home: Option<&Path>) -> Result<Option<PathBuf>> {
    if home_dir.as_os_str().is_empty() {
        anyhow::bail!("refusing to dangerously overwrite an empty home path");
    }
    let home = match fs::canonicalize(home_dir) {
        Ok(home) => home,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| format!("resolving {}", home_dir.display()))
        }
    };
    if home.parent().is_none() {
        anyhow::bail!(
            "refusing to dangerously overwrite {} (the filesystem root)",
            home_dir.display()
        );
    }
    let Some(user_home) = user_home.filter(|path| !path.as_os_str().is_empty()) else {
        anyhow::bail!(
            "refusing to dangerously overwrite {}: the user home directory cannot be determined, so it cannot be shown not to be inside the home",
            home_dir.display()
        );
    };
    let user_home = fs::canonicalize(user_home).with_context(|| {
        format!(
            "refusing to dangerously overwrite {}: the user home directory {} cannot be resolved, so it cannot be shown not to be inside the home",
            home_dir.display(),
            user_home.display()
        )
    })?;
    if user_home.starts_with(&home) {
        anyhow::bail!(
            "refusing to dangerously overwrite {}: it resolves to {}, which is or contains the user home directory; pass a dedicated gents home instead",
            home_dir.display(),
            home.display()
        );
    }
    if !home.is_dir() {
        anyhow::bail!("{} is not a directory", home_dir.display());
    }
    Ok(Some(home))
}

fn remove_tree_except(dir: &Path, keep: &Path) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path == keep {
            continue;
        }
        let file_type = entry.file_type()?;
        if file_type.is_dir() && keep.starts_with(&path) {
            remove_tree_except(&path, keep)?;
        } else if file_type.is_dir() {
            fs::remove_dir_all(&path)?;
        } else {
            fs::remove_file(&path)?;
        }
    }
    Ok(())
}

pub async fn default_agent(access: &ConfigAccess, node_did: &str) -> Result<String> {
    access
        .read_view(
            &gents_documents::views::config::DefaultAgentSelectionList::new(node_did).limit(1),
        )
        .await?
        .into_iter()
        .next()
        .and_then(|row| row.document.default_agent_did)
        .map(|did| did.trim().to_owned())
        .filter(|did| !did.is_empty())
        .with_context(|| format!("node {node_did} names no default agent"))
}

pub async fn resolve_target_node_did(
    explicit_node_did: Option<&str>,
    bind_node_did: Option<ManifestNodeDidBindingArg>,
    home: Option<&Path>,
    graphql: Option<&str>,
    access: Option<&ConfigAccess>,
) -> Result<String> {
    if explicit_node_did
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .is_some()
        && bind_node_did.is_some()
    {
        anyhow::bail!("pass either --node-did or --bind-node-did, not both");
    }

    if let Some(node_did) = explicit_node_did
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return Ok(node_did.to_string());
    }

    let Some(bind_node_did) = bind_node_did else {
        return gents_service::home_state::resolve_node_did(home, None);
    };

    resolve_bound_node_did(bind_node_did, home, graphql, access).await
}

pub async fn resolve_bound_node_did(
    bind_node_did: ManifestNodeDidBindingArg,
    home: Option<&Path>,
    graphql: Option<&str>,
    access: Option<&ConfigAccess>,
) -> Result<String> {
    match bind_node_did {
        ManifestNodeDidBindingArg::Home => {
            resolve_home_binding_node_did(home).context("resolving node DID from initialized home")
        }
        ManifestNodeDidBindingArg::Live => {
            if let Some(access) = access {
                return resolve_live_node_did(access).await;
            }
            let (access, _) = resolve_config_access(home, graphql).await?;
            resolve_live_node_did(&access).await
        }
    }
}

fn resolve_home_binding_node_did(home: Option<&Path>) -> Result<String> {
    let home_dir = resolve_home_dir(home);
    let init_config = read_init_config(&home_dir)?.ok_or_else(|| {
        anyhow::anyhow!(
            "initialized home metadata is required for --bind-node-did home; run `gents init --identity-only --home {}` first",
            home_dir.display()
        )
    })?;

    let init_did = init_config.node_did.trim();
    if !init_did.is_empty() {
        if let Some(key_did) = load_init_key_did(init_config.key_path.as_deref(), &home_dir)? {
            if key_did != init_did {
                anyhow::bail!(
                    "initialized home {} has node DID {init_did}, but identity key resolves to {key_did}; rerun `gents init --identity-only` or repair the home identity metadata",
                    home_dir.display()
                );
            }
        }
        return Ok(init_did.to_string());
    }

    load_init_key_did(init_config.key_path.as_deref(), &home_dir)?.ok_or_else(|| {
        anyhow::anyhow!(
            "initialized home {} does not contain an node DID or identity key path; rerun `gents init --identity-only`",
            home_dir.display()
        )
    })
}

fn load_init_key_did(key_path: Option<&str>, home_dir: &Path) -> Result<Option<String>> {
    let Some(key_path) = key_path
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
    else {
        return Ok(None);
    };
    if !key_path.exists() {
        anyhow::bail!(
            "initialized home {} points to missing identity key {}; rerun `gents init --identity-only`",
            home_dir.display(),
            key_path.display()
        );
    }

    let identity = KeyIdentity::load_or_create(&key_path, None)
        .with_context(|| format!("loading identity key {}", key_path.display()))?;
    Ok(Some(identity.did().to_string()))
}

async fn resolve_live_node_did(access: &ConfigAccess) -> Result<String> {
    let response = access
        .execute(
            r#"{
                NodeReadiness(order: { updated_at: DESC }) {
                    node_did
                    snapshot_json
                    updated_at
                }
            }"#,
        )
        .await
        .context("querying live node readiness for node DID")?;
    let rows = response
        .pointer("/data/NodeReadiness")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    let selected = rows
        .iter()
        .copied()
        .find(|row| {
            serde_json::from_value::<NodeReadinessRow>((*row).clone())
                .ok()
                .and_then(|row| {
                    decode_node_readiness_snapshot(&row, &row.node_did)
                        .ok()
                        .map(|snapshot| snapshot.process_state)
                })
                .is_some_and(is_active_runtime_state)
        })
        .ok_or_else(|| anyhow::anyhow!("live runtime did not publish active node readiness"))?;
    let node_did = selected
        .get("node_did")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| anyhow::anyhow!("live node readiness row did not contain node_did"))?;
    Ok(node_did.to_string())
}

fn is_active_runtime_state(state: NodeReadinessProcessState) -> bool {
    !matches!(
        state,
        NodeReadinessProcessState::Shutdown | NodeReadinessProcessState::ShuttingDown
    )
}
