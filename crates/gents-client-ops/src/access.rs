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
    resolve_config_access_for(home, explicit_graphql, None).await
}

pub async fn resolve_config_access_for(
    home: Option<&Path>,
    explicit_graphql: Option<&str>,
    command: Option<&str>,
) -> Result<(ConfigAccess, PathBuf)> {
    let resolved =
        resolve_config_access_inner(home, explicit_graphql, false, None, command, None).await?;
    Ok((resolved.access, resolved.home))
}

/// [`resolve_config_access`] for a caller holding the home's exclusive plugin
/// store lock across the access, so an offline open reads installed plugins
/// under that guard instead of contending with it.
pub async fn resolve_config_access_under_plugin_store(
    home: &Path,
    guard: &gents_pack::plugin::store::StoreGuard,
) -> Result<(ConfigAccess, PathBuf)> {
    let resolved =
        resolve_config_access_inner(Some(home), None, false, Some(guard), None, None).await?;
    Ok((resolved.access, resolved.home))
}

pub async fn resolve_pack_config_access(
    home: Option<&Path>,
    explicit_graphql: Option<&str>,
) -> Result<(ConfigAccess, PathBuf, Option<GraphqlEndpoint>)> {
    let resolved =
        resolve_config_access_inner(home, explicit_graphql, true, None, None, None).await?;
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
    let resolved = resolve_config_access_inner(home, None, true, None, None, channel).await?;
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

/// What an offline CLI command does after `recorded_access` found no live
/// runtime endpoint (Lean `StoreHandoff.cliOfflineAction`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CliOfflineAction {
    WaitForStartup,
    YieldToStartup,
    FailFastForStartup,
    ProceedOffline,
}

fn cli_offline_action(
    startup_reserved: bool,
    holding_store_lock: bool,
    holding_plugin_guard: bool,
) -> CliOfflineAction {
    match (startup_reserved, holding_store_lock, holding_plugin_guard) {
        (true, _, true) => CliOfflineAction::FailFastForStartup,
        (true, false, false) => CliOfflineAction::WaitForStartup,
        (true, true, false) => CliOfflineAction::YieldToStartup,
        (false, _, _) => CliOfflineAction::ProceedOffline,
    }
}

#[test]
fn cli_offline_action_matches_lean() {
    gents_lean_vocab::families::store_handoff_cli_offline_action::replay(|i| {
        match cli_offline_action(
            i.startup_reserved,
            i.holding_store_lock,
            i.holding_plugin_guard,
        ) {
            CliOfflineAction::WaitForStartup => "wait_for_startup".to_owned(),
            CliOfflineAction::YieldToStartup => "yield_to_startup".to_owned(),
            CliOfflineAction::FailFastForStartup => "fail_fast_for_startup".to_owned(),
            CliOfflineAction::ProceedOffline => "proceed_offline".to_owned(),
        }
    });
}

/// Closes an offline local store access and waits for its OS lock release
/// before callers perform potentially blocking output (stdout, pipes, files).
/// GraphQL accesses hold no store lock and return immediately.
pub async fn close_offline_access(access: ConfigAccess) {
    let ConfigAccess::Local(local) = access else {
        return;
    };
    let released = local.begin_store_release();
    if let Err(error) = local.node().shutdown().await {
        tracing::debug!(%error, "shutting down offline CLI node failed");
    }
    local.release_store();
    drop(local);
    if let Some(released) = released {
        released.released().await;
    }
}

enum CliStoreOrRuntime {
    Runtime(ConfigAccess),
    Claim(gents_store::local::home::StoreLock),
}

async fn wait_for_starting_runtime(
    home_dir: &Path,
    deadline: std::time::Instant,
) -> Result<Option<ConfigAccess>> {
    // A runtime writes `runtime.json` before releasing `runtime-startup.lock`;
    // route immediately if the endpoint already answers.
    if let Some(access) = recorded_access(home_dir, false).await? {
        return Ok(Some(access));
    }
    let remaining = deadline.saturating_duration_since(std::time::Instant::now());
    let timed_out = if remaining.is_zero() {
        true
    } else {
        match nuclei::time::timeout(
            remaining,
            gents_store::local::home::wait_for_runtime_startup(home_dir),
        )
        .await
        {
            Ok(waited) => {
                waited?;
                false
            }
            Err(_) => true,
        }
    };
    if let Some(access) = recorded_access(home_dir, false).await? {
        return Ok(Some(access));
    }
    if timed_out {
        return Err(gents_store::local::home::HomeError::RuntimeStarting {
            home: home_dir.to_path_buf(),
        }
        .into());
    }
    Ok(None)
}

async fn acquire_cli_store_or_route(
    home_dir: &Path,
    data_dir: &Path,
    command: Option<&str>,
    holding_plugin_guard: bool,
) -> Result<CliStoreOrRuntime> {
    acquire_cli_store_or_route_within(
        home_dir,
        data_dir,
        command,
        holding_plugin_guard,
        gents_store::local::home::STORE_RELEASE_WAIT,
    )
    .await
}

async fn acquire_cli_store_or_route_within(
    home_dir: &Path,
    data_dir: &Path,
    command: Option<&str>,
    holding_plugin_guard: bool,
    wait_budget: std::time::Duration,
) -> Result<CliStoreOrRuntime> {
    let holder = gents_store::local::home::StoreHolder::cli(command.map(ToOwned::to_owned));
    let deadline = std::time::Instant::now() + wait_budget;
    let mut attempt = 0usize;
    loop {
        if attempt > 0 && std::time::Instant::now() >= deadline {
            if let Some(access) = recorded_access(home_dir, false).await? {
                return Ok(CliStoreOrRuntime::Runtime(access));
            }
            return Err(gents_store::local::home::HomeError::RuntimeStarting {
                home: home_dir.to_path_buf(),
            }
            .into());
        }
        attempt += 1;

        let startup_reserved = gents_store::local::home::is_runtime_startup_reserved(home_dir)?;
        match cli_offline_action(startup_reserved, false, holding_plugin_guard) {
            CliOfflineAction::FailFastForStartup => {
                return Err(gents_store::local::home::HomeError::RuntimeStarting {
                    home: home_dir.to_path_buf(),
                }
                .into());
            }
            CliOfflineAction::WaitForStartup => {
                if let Some(access) = wait_for_starting_runtime(home_dir, deadline).await? {
                    return Ok(CliStoreOrRuntime::Runtime(access));
                }
                continue;
            }
            CliOfflineAction::ProceedOffline | CliOfflineAction::YieldToStartup => {}
        }

        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        let claim = match gents_store::local::home::acquire_store_as(
            home_dir,
            data_dir,
            holder.clone(),
            remaining,
        )
        .await
        {
            Ok(claim) => claim,
            Err(error) => {
                if error
                    .lock_held()
                    .is_some_and(|lock| lock.is_serving_runtime())
                {
                    // 1. Live runtime probe first (`ServiceCliLockPriority.tla`: `runtimeReady`).
                    if let Some(access) = recorded_access(home_dir, false).await? {
                        return Ok(CliStoreOrRuntime::Runtime(access));
                    }
                    // 2. If startup is still reserved, never trust a stale `runtime.json`
                    //    from before the restart; follow `cli_offline_action`.
                    let startup_reserved =
                        gents_store::local::home::is_runtime_startup_reserved(home_dir)?;
                    match cli_offline_action(startup_reserved, false, holding_plugin_guard) {
                        CliOfflineAction::FailFastForStartup => {
                            return Err(gents_store::local::home::HomeError::RuntimeStarting {
                                home: home_dir.to_path_buf(),
                            }
                            .into());
                        }
                        CliOfflineAction::WaitForStartup => continue,
                        CliOfflineAction::ProceedOffline | CliOfflineAction::YieldToStartup => {}
                    }
                    // 3. No startup reserved: preserve `RuntimeAccess.useRecorded(held = true)`
                    //    for an already-serving runtime whose readiness probe missed.
                    if let Some(access) = recorded_access(home_dir, true).await? {
                        return Ok(CliStoreOrRuntime::Runtime(access));
                    }
                    return Err(anyhow::Error::from(error).context(
                        "the store holder has not published a runtime endpoint. If it is serving, pass its URL with --graphql",
                    ));
                }
                return Err(error.into());
            }
        };

        let startup_reserved = gents_store::local::home::is_runtime_startup_reserved(home_dir)?;
        match cli_offline_action(startup_reserved, true, holding_plugin_guard) {
            CliOfflineAction::FailFastForStartup => {
                drop(claim);
                return Err(gents_store::local::home::HomeError::RuntimeStarting {
                    home: home_dir.to_path_buf(),
                }
                .into());
            }
            CliOfflineAction::YieldToStartup => {
                drop(claim);
                continue;
            }
            CliOfflineAction::ProceedOffline | CliOfflineAction::WaitForStartup => {
                return Ok(CliStoreOrRuntime::Claim(claim));
            }
        }
    }
}

#[cfg(test)]
mod cli_lock_priority_tests {
    use super::*;
    use std::future::Future as _;
    use std::task::{Context, Poll};

    #[nuclei::test]
    async fn cli_waits_on_startup_without_taking_store_lock() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let data = default_data_dir(&home);
        fs::create_dir_all(&data).unwrap();

        let reservation = gents_store::local::home::reserve_runtime_startup(&home)
            .await
            .unwrap();
        // With no `runtime.json`, the first poll reaches `wait_for_runtime_startup`
        // directly (spawning the startup observer thread) and suspends.
        let mut cli_open = Box::pin(acquire_cli_store_or_route(
            &home,
            &data,
            Some("gents utils debug request show"),
            false,
        ));
        let mut cx = Context::from_waker(std::task::Waker::noop());
        assert!(
            matches!(cli_open.as_mut().poll(&mut cx), Poll::Pending),
            "CLI must park on runtime-startup.lock"
        );

        // `data.lock` stays completely free for the starting runtime.
        let runtime_lock = gents_store::local::home::lock_store(&home, &data)
            .expect("CLI waiting on runtime-startup.lock must not touch data.lock");
        drop(runtime_lock);

        drop(reservation);
        let outcome = cli_open
            .await
            .expect("CLI proceeds once reservation releases without a live runtime");
        assert!(matches!(outcome, CliStoreOrRuntime::Claim(_)));
    }

    #[nuclei::test]
    async fn cli_yields_store_lock_when_startup_reserves_while_queued() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let data = default_data_dir(&home);
        fs::create_dir_all(&data).unwrap();

        let cli_one = gents_store::local::home::lock_store_as(
            &home,
            &data,
            &gents_store::local::home::StoreHolder::cli(Some("gents sessions list".to_owned())),
        )
        .unwrap();

        // First poll sees `runtime-startup.lock` free and synchronously spawns
        // the `data.lock` waiter thread behind `cli_one`.
        let mut cli_two = Box::pin(acquire_cli_store_or_route(
            &home,
            &data,
            Some("gents utils debug request show"),
            false,
        ));
        let mut cx = Context::from_waker(std::task::Waker::noop());
        assert!(
            matches!(cli_two.as_mut().poll(&mut cx), Poll::Pending),
            "CLI #2 must queue behind CLI #1 on data.lock"
        );

        // Runtime reserves startup while CLI #2 is queued, then CLI #1 finishes.
        let reservation = gents_store::local::home::reserve_runtime_startup(&home)
            .await
            .unwrap();
        drop(cli_one);

        // CLI #2 wakes holding `data.lock`, executes `YieldToStartup`, drops
        // `data.lock` immediately, and moves to wait on `runtime-startup.lock`,
        // allowing the runtime to acquire `data.lock` while `reservation` is held.
        let mut runtime_lock = Box::pin(gents_store::local::home::acquire_store(
            &home,
            &data,
            gents_store::test_support::UNREACHED_DEADLINE,
        ));
        let acquired = nuclei::select! {
            lock = &mut runtime_lock => lock.expect("runtime must win data.lock after CLI #2 yields"),
            res = &mut cli_two => panic!(
                "CLI #2 must yield data.lock while startup is reserved, not return {:?}",
                res.map(|_| ())
            ),
        };
        drop(acquired);
        drop(reservation);

        let outcome = cli_two
            .await
            .expect("CLI #2 settles once reservation releases");
        assert!(matches!(outcome, CliStoreOrRuntime::Claim(_)));
    }

    #[nuclei::test]
    async fn stale_runtime_json_does_not_bypass_startup_reservation_or_plugin_fail_fast() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let data = default_data_dir(&home);
        fs::create_dir_all(&data).unwrap();

        // Write a stale `runtime.json` pointing at a closed loopback port.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let dead_port = listener.local_addr().unwrap().port();
        drop(listener);
        gents_service::home_state::write_runtime_state(
            &home,
            &gents_service::state::StoredRuntimeState {
                home: home.to_string_lossy().into_owned(),
                graphql: format!("http://127.0.0.1:{dead_port}/api/v0/graphql"),
                node_name: "test".to_owned(),
                node_did: "did:key:z6Mktest".to_owned(),
                default_agent_did: "did:key:z6Mkagent".to_owned(),
                p2p_transport: "pinc".to_owned(),
                p2p_peer_id: None,
                p2p_listen_addresses: Vec::new(),
                p2p_admission: None,
                p2p_hub_count: 0,
            },
        )
        .unwrap();

        let _reservation = gents_store::local::home::reserve_runtime_startup(&home)
            .await
            .unwrap();
        let _runtime_lock = gents_store::local::home::lock_store(&home, &data).unwrap();

        // Plugin-guarded caller fails fast with `RuntimeStarting`, never routing to the dead URL.
        let guarded_err = match acquire_cli_store_or_route_within(
            &home,
            &data,
            Some("gents config pack remove"),
            true,
            gents_store::test_support::UNREACHED_DEADLINE,
        )
        .await
        {
            Ok(_) => panic!("plugin-guarded caller must not route to stale runtime.json"),
            Err(error) => error,
        };
        assert!(
            matches!(
                guarded_err.downcast_ref::<gents_store::local::home::HomeError>(),
                Some(gents_store::local::home::HomeError::RuntimeStarting { .. })
            ),
            "expected HomeError::RuntimeStarting, got: {guarded_err:#}"
        );

        // Non-guarded caller with zero budget fails with `RuntimeStarting`, never routing to the dead URL.
        let unguarded_err = match acquire_cli_store_or_route_within(
            &home,
            &data,
            Some("gents utils debug request show"),
            false,
            std::time::Duration::ZERO,
        )
        .await
        {
            Ok(_) => panic!("CLI must not route to stale runtime.json while startup is reserved"),
            Err(error) => error,
        };
        assert!(
            matches!(
                unguarded_err.downcast_ref::<gents_store::local::home::HomeError>(),
                Some(gents_store::local::home::HomeError::RuntimeStarting { .. })
            ),
            "expected HomeError::RuntimeStarting, got: {unguarded_err:#}"
        );
    }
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
    command: Option<&str>,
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
    let claim =
        match acquire_cli_store_or_route(&home_dir, &data_dir, command, plugin_guard.is_some())
            .await?
        {
            CliStoreOrRuntime::Runtime(access) => {
                return Ok(remote_config_access(access, home_dir))
            }
            CliStoreOrRuntime::Claim(claim) => claim,
        };
    let store_key =
        gents_store::local::store_key::open_home_store_key(&home_dir, &data_dir).await?;
    let protected = gents_store::local::backend_protection::ProtectedBackendStore::open(
        &data_dir, &store_key, &claim,
    )
    .await?
    .with_shared_home(gents_shared_home::lifecycle())
    .check_compatibility(&store_key, None)
    .await?;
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
