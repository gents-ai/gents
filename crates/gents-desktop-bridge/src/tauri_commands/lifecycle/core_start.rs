use std::sync::Arc;

use crate::client_runtime::ClientRuntime;
use gents_desktop_core::client::journal::CLIENT_START_STALL_TIMEOUT;
use nuclei::sync::watch;

use super::ClientLifecycleGuard;
use gents_store::client_error::BridgeError;
use gents_store::client_error::BridgeErrorCode;

const CLIENT_START_STACK_SIZE: usize = 16 * 1024 * 1024;
pub(super) const NO_STAGE_COMPLETED: &str = "none";

pub(super) const CLIENT_LIFECYCLE_WAIT: std::time::Duration = std::time::Duration::from_secs(15);

pub(super) async fn acquire_client_lifecycle(
    lifecycle: Arc<nuclei::sync::Mutex<()>>,
    wait: std::time::Duration,
) -> Result<ClientLifecycleGuard, BridgeError> {
    tokio::time::timeout(wait, lifecycle.lock_owned())
        .await
        .map_err(|_| {
            BridgeError::new(
                BridgeErrorCode::ClientStartFailed,
                "a previous desktop client start is still closing its store; try again shortly",
            )
        })
}
pub(super) type ClientStartDelivery<T> = (anyhow::Result<T>, ClientLifecycleGuard);

pub(super) type ClientStartFailure = (
    BridgeError,
    Option<Box<gents_protocol::operations::install_repair::IncompatibleStore>>,
);

/// Open the embedded node on a large-stack OS thread without blocking a Tokio
/// worker: the worker awaits a oneshot instead of `thread::join`. The thread
/// owns the lifecycle guard and hands it back with the core.
#[expect(
    clippy::disallowed_methods,
    reason = "dedicated large-stack OS thread outside the runtime workers; the caller awaits a oneshot"
)]
pub(super) async fn start_client_core_async(
    paths: gents_store::client_journal::paths::DesktopPaths,
    store_key_custody: gents_store::local::store_key::StoreKeyCustodyChoice,
    lifecycle: ClientLifecycleGuard,
) -> Result<(ClientRuntime, ClientLifecycleGuard), ClientStartFailure> {
    let node_data_dir = paths.node_data_dir().to_path_buf();
    let (tx, rx) = tokio::sync::oneshot::channel();
    let (stage_tx, stage_rx) = watch::channel(NO_STAGE_COMPLETED.to_string());
    std::thread::Builder::new()
        .name("desktop-client-start".to_string())
        .stack_size(CLIENT_START_STACK_SIZE)
        .spawn(move || {
            let _ = crate::runtime_setup::desktop_edge().block_on(async move {
                let options = crate::client_runtime::ClientRuntimeOptions {
                    store_key_custody,
                    edge: Some(crate::runtime_setup::desktop_edge().clone()),
                    ..Default::default()
                };
                let result =
                    ClientRuntime::start_with_paths_reporting_stages(paths, options, stage_tx)
                        .await;
                deliver_client_start(tx, result, lifecycle, |core: ClientRuntime| async move {
                    Arc::new(core).shutdown().await
                })
                .await;
            });
        })
        .map_err(|error| {
            (
                BridgeError::new(
                    BridgeErrorCode::ClientStartFailed,
                    format!("spawning desktop client startup thread: {error}"),
                ),
                None,
            )
        })?;
    bounded_client_start(rx, stage_rx, CLIENT_START_STALL_TIMEOUT, node_data_dir).await
}

/// Hands the started core and the lifecycle guard to the waiting starter. A
/// starter that gave up no longer owns them: the late core is closed first,
/// and only then is the guard released, so init and reset never remove a
/// store that is still open.
pub(super) async fn deliver_client_start<T, S, SF, E>(
    tx: tokio::sync::oneshot::Sender<ClientStartDelivery<T>>,
    result: anyhow::Result<T>,
    lifecycle: ClientLifecycleGuard,
    shutdown: S,
) where
    S: FnOnce(T) -> SF,
    SF: std::future::Future<Output = Result<(), E>>,
    E: std::fmt::Display,
{
    if let Err((Ok(late), lifecycle)) = tx.send((result, lifecycle)) {
        tracing::warn!(
            "desktop client start: closing a core that opened after its start timed out"
        );
        if let Err(error) = shutdown(late).await {
            tracing::warn!(error = %error, "desktop client start: failed to close the late core");
        }
        drop(lifecycle);
    }
}

type StageChangeResult = (Result<(), watch::error::RecvError>, watch::Receiver<String>);
type StageChangeFuture =
    std::pin::Pin<Box<dyn std::future::Future<Output = StageChangeResult> + Send>>;

fn wait_stage_change(mut rx: watch::Receiver<String>) -> StageChangeFuture {
    Box::pin(async move {
        let result = rx.changed().await;
        (result, rx)
    })
}

pub(super) async fn bounded_client_start<T>(
    mut delivered: tokio::sync::oneshot::Receiver<ClientStartDelivery<T>>,
    completed_stage: watch::Receiver<String>,
    stall: std::time::Duration,
    node_data_dir: std::path::PathBuf,
) -> Result<(T, ClientLifecycleGuard), ClientStartFailure> {
    let mut deadline = tokio::time::Instant::now() + stall;
    let stage_peek = completed_stage.clone();
    let mut stage_change = Some(wait_stage_change(completed_stage));
    loop {
        tokio::select! {
            delivered = &mut delivered => {
                return match delivered {
                    Ok((Ok(core), lifecycle)) => Ok((core, lifecycle)),
                    Ok((Err(error), _)) => Err(classify_client_start_error(&error, &node_data_dir)),
                    Err(_) => Err((
                        BridgeError::new(
                            BridgeErrorCode::ClientStartFailed,
                            "desktop client startup thread panicked or dropped its result",
                        ),
                        None,
                    )),
                };
            }
            (changed, rx) = async {
                stage_change
                    .as_mut()
                    .expect("guarded by stage_change.is_some()")
                    .await
            }, if stage_change.is_some() => match changed {
                Ok(()) => {
                    deadline = tokio::time::Instant::now() + stall;
                    stage_change = Some(wait_stage_change(rx));
                }
                Err(_) => stage_change = None,
            },
            () = tokio::time::sleep_until(deadline) => {
                let last_stage = stage_peek.borrow().clone();
                return Err((
                    BridgeError::new(
                        BridgeErrorCode::ClientStartFailed,
                        format!(
                            "the desktop client made no startup progress for {} seconds (last completed stage: {})",
                            stall.as_secs(),
                            last_stage
                        ),
                    ),
                    None,
                ));
            }
        }
    }
}

pub(super) fn classify_client_start_error(
    error: &anyhow::Error,
    node_data_dir: &std::path::Path,
) -> ClientStartFailure {
    match gents_store::local::storage_backend::incompatible_store(error.as_ref(), node_data_dir) {
        Some(store) => (
            BridgeError::new(
                BridgeErrorCode::IncompatibleLocalStore,
                store.client_store_report(),
            ),
            Some(Box::new(store)),
        ),
        None => (
            BridgeError::untyped(
                gents_protocol::error_chain::ErrorChain(error.as_ref()).to_string(),
            ),
            None,
        ),
    }
}
