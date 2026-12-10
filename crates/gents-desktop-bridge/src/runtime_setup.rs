use std::future::Future;
use std::sync::OnceLock;
use std::time::Duration;

use crate::config::TracingConfig;
use crate::logging;

const DESKTOP_EDGE_STACK_SIZE: usize = 32 * 1024 * 1024;
const TAURI_IPC_THREADS: usize = 2;

static TAURI_RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
static DESKTOP_EDGE: OnceLock<edge::EdgeRuntime> = OnceLock::new();

/// Install the desktop runtimes before `tauri::Builder`: a small 2-thread Tokio
/// runtime for Tauri IPC and the 32 MiB-stack `EdgeRuntime` that owns DefraDB
/// and network work (iOS history replay requires the 32 MiB stack).
pub fn install_runtime() {
    let runtime = TAURI_RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(TAURI_IPC_THREADS)
            .enable_all()
            .build()
            .expect("failed to build Tauri Tokio runtime")
    });
    tauri::async_runtime::set(runtime.handle().clone());
    let _ = desktop_edge();
}

/// The desktop process's shared `edge::Edge`, backed by `DESKTOP_EDGE`.
pub fn desktop_edge() -> &'static edge::Edge {
    DESKTOP_EDGE
        .get_or_init(|| {
            let runtime = edge::EdgeRuntime::start(gents_store::edge_runtime::gents_edge_config(
                "gents-desktop",
                DESKTOP_EDGE_STACK_SIZE,
            ))
            .expect("failed to build desktop EdgeRuntime");
            gents_protocol::graphql::install_process_edge(runtime.edge().clone());
            runtime
        })
        .edge()
}

/// Runs a `Send` future on `DESKTOP_EDGE` with no 300s default deadline.
pub async fn on_edge<F, T>(future: F) -> Result<T, edge::EdgeError>
where
    F: Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    desktop_edge().spawn(future).within(Duration::MAX).await
}

/// Runs a `Send` bridge command future on `DESKTOP_EDGE` with no 300s default
/// deadline, surfacing edge failures as `BridgeError`.
pub async fn run_bridge_on_edge<F, T>(
    future: F,
) -> Result<T, gents_store::client_error::BridgeError>
where
    F: Future<Output = Result<T, gents_store::client_error::BridgeError>> + Send + 'static,
    T: Send + 'static,
{
    on_edge(future)
        .await
        .map_err(|error| gents_store::client_error::BridgeError::untyped(error.to_string()))?
}

/// Runs a `!Send` future on a pinned worker of `DESKTOP_EDGE` with no 300s
/// default deadline.
pub async fn on_edge_pinned<F, Fut, T>(make: F) -> Result<T, edge::EdgeError>
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future<Output = T> + 'static,
    T: Send + 'static,
{
    desktop_edge()
        .spawn_pinned(make)
        .within(Duration::MAX)
        .await
}

pub fn init_tracing(config: TracingConfig) {
    logging::init_tracing_with_config(config);
}
