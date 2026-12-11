use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use gents::defra_node::Node as EmbeddedNode;
use gents::DocumentRuntimeOptions;
use gents_automation::triggers::snapshot_observer::RuntimeSnapshotObserver;
use nuclei::sync::watch;

use super::{ClusterError, NodeControl};
use crate::runner::embedded::home::{boot_runtime, EmbeddedHome, RunningRuntime};

pub type Reconciled = Option<Result<(), String>>;

pub struct EventSourcesReadyObserver(pub watch::Sender<Reconciled>);

impl RuntimeSnapshotObserver for EventSourcesReadyObserver {
    fn on_generation_published(&self, _: u64, _: &str, _: &[String]) {}

    fn on_event_sources_reconciled(&self, generation: u64, _: &str, result: Result<(), &str>) {
        if generation >= 1 && self.0.borrow().is_none() {
            let _ = self.0.send(Some(result.map_err(str::to_owned)));
        }
    }
}

/// Parameters needed to restart an in-process node on its retained home.
pub struct InProcessNodeSpec {
    pub home_dir: PathBuf,
    pub runtime_options: DocumentRuntimeOptions,
}

struct SharedState {
    graphql_url: String,
    local_node: Option<Arc<EmbeddedNode>>,
    exited_rx: watch::Receiver<bool>,
    ready_rx: watch::Receiver<Reconciled>,
}

struct LiveRuntime {
    home: EmbeddedHome,
    shutdown_tx: watch::Sender<bool>,
    supervisor: nuclei::Task<()>,
}

/// In-process [`NodeControl`] wrapping an [`EmbeddedHome`] and [`RunningRuntime`].
/// Intended for fast conformance tests (`K <= EMBEDDED_TRIAL_CEILING`).
pub struct InProcessNodeControl {
    node_did: String,
    spec: Option<InProcessNodeSpec>,
    running: Arc<AtomicBool>,
    shared: Mutex<SharedState>,
    live: nuclei::sync::Mutex<Option<LiveRuntime>>,
}

impl InProcessNodeControl {
    /// Wraps an already-booted in-process home + runtime, monitoring runtime
    /// exit through an event-driven watch channel (no polling).
    pub fn from_booted(
        home: EmbeddedHome,
        runtime: RunningRuntime,
        ready_rx: watch::Receiver<Reconciled>,
        spec: Option<InProcessNodeSpec>,
    ) -> Self {
        let node_did = home.did().to_owned();
        let graphql_url = home.graphql_endpoint().to_owned();
        let local_node = Some(home.node.clone());
        let running = Arc::new(AtomicBool::new(!runtime.handle.is_finished()));
        let (exited_tx, exited_rx) = watch::channel(runtime.handle.is_finished());
        let running_flag = running.clone();
        let RunningRuntime {
            shutdown: shutdown_tx,
            handle,
            ..
        } = runtime;
        let supervisor = nuclei::spawn(async move {
            let _ = handle.await;
            running_flag.store(false, Ordering::Release);
            let _ = exited_tx.send(true);
        });
        Self {
            node_did,
            spec,
            running,
            shared: Mutex::new(SharedState {
                graphql_url,
                local_node,
                exited_rx,
                ready_rx,
            }),
            live: nuclei::sync::Mutex::new(Some(LiveRuntime {
                home,
                shutdown_tx,
                supervisor,
            })),
        }
    }

    /// Wraps a home paired with an already-exited runtime (for cancellation/crash tests).
    pub fn from_exited(home: EmbeddedHome, ready_rx: watch::Receiver<Reconciled>) -> Self {
        let node_did = home.did().to_owned();
        let graphql_url = home.graphql_endpoint().to_owned();
        let local_node = Some(home.node.clone());
        let (shutdown_tx, _) = watch::channel(true);
        let (_, exited_rx) = watch::channel(true);
        let supervisor = nuclei::spawn(async {});
        Self {
            node_did,
            spec: None,
            running: Arc::new(AtomicBool::new(false)),
            shared: Mutex::new(SharedState {
                graphql_url,
                local_node,
                exited_rx,
                ready_rx,
            }),
            live: nuclei::sync::Mutex::new(Some(LiveRuntime {
                home,
                shutdown_tx,
                supervisor,
            })),
        }
    }

    fn shared(&self) -> std::sync::MutexGuard<'_, SharedState> {
        self.shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Consumes the control, shutting down the runtime (if still live) and closing the store.
    pub async fn close(self) {
        let _ = self.shutdown().await;
    }
}

#[async_trait]
impl NodeControl for InProcessNodeControl {
    fn graphql_url(&self) -> String {
        self.shared().graphql_url.clone()
    }

    fn node_did(&self) -> &str {
        &self.node_did
    }

    fn is_running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }

    async fn wait_exited(&self) {
        let mut rx = self.shared().exited_rx.clone();
        let _ = rx.wait_for(|exited| *exited).await;
    }

    async fn wait_event_sources_ready(&self, timeout: Duration) -> Result<(), ClusterError> {
        let mut rx = self.shared().ready_rx.clone();
        let reconciled = nuclei::time::timeout(timeout, rx.wait_for(Option::is_some))
            .await
            .map_err(|_| ClusterError::EventSources {
                node_did: self.node_did.clone(),
                detail: format!("timed out after {timeout:?}"),
            })?
            .map_err(|_| ClusterError::EventSources {
                node_did: self.node_did.clone(),
                detail: "runtime stopped before event sources reconciled".to_owned(),
            })?
            .clone();
        if let Some(Err(error)) = reconciled {
            return Err(ClusterError::EventSources {
                node_did: self.node_did.clone(),
                detail: error,
            });
        }
        Ok(())
    }

    async fn kill(&self) -> Result<(), ClusterError> {
        let live = self.live.lock().await.take();
        if let Some(live) = live {
            let _ = live.shutdown_tx.send(true);
            live.supervisor.abort();
            let _ = live.supervisor.join().await;
            self.running.store(false, Ordering::Release);
            {
                let mut shared = self.shared();
                shared.local_node = None;
                let (_, exited_rx) = watch::channel(true);
                shared.exited_rx = exited_rx;
            }
            if let Err(error) = live.home.node.shutdown().await {
                tracing::warn!(
                    node_did = %self.node_did,
                    error = %gents_protocol::error_chain::ErrorChain(&error),
                    "in-process node close after kill reported an error"
                );
            }
        }
        Ok(())
    }

    async fn restart(&self) -> Result<String, ClusterError> {
        let Some(spec) = &self.spec else {
            return Err(ClusterError::Control {
                node_did: self.node_did.clone(),
                detail: "in-process node has no restart spec".to_owned(),
            });
        };
        self.kill().await?;
        let home = EmbeddedHome::open_retained(&spec.home_dir)
            .await
            .map_err(|error| ClusterError::Control {
                node_did: self.node_did.clone(),
                detail: format!("reopening retained home: {error:#}"),
            })?;
        let (ready_tx, ready_rx) = watch::channel(None);
        let mut options = spec.runtime_options.clone();
        options.plugin_home = Some(home.path().to_path_buf());
        options.runtime_snapshot_observer = Some(Arc::new(EventSourcesReadyObserver(ready_tx)));
        let (runtime, _) = boot_runtime(&home, home.node_identity.clone(), options)
            .await
            .map_err(|error| ClusterError::Readiness {
                home: spec.home_dir.clone(),
                detail: format!("{error:#}"),
            })?;
        let graphql_url = home.graphql_endpoint().to_owned();
        let local_node = Some(home.node.clone());
        let (exited_tx, exited_rx) = watch::channel(false);
        self.running.store(true, Ordering::Release);
        let running_flag = self.running.clone();
        let RunningRuntime {
            shutdown: shutdown_tx,
            handle,
            ..
        } = runtime;
        let supervisor = nuclei::spawn(async move {
            let _ = handle.await;
            running_flag.store(false, Ordering::Release);
            let _ = exited_tx.send(true);
        });
        {
            let mut shared = self.shared();
            shared.graphql_url.clone_from(&graphql_url);
            shared.local_node = local_node;
            shared.exited_rx = exited_rx;
            shared.ready_rx = ready_rx;
        }
        *self.live.lock().await = Some(LiveRuntime {
            home,
            shutdown_tx,
            supervisor,
        });
        Ok(graphql_url)
    }

    async fn shutdown(&self) -> Result<(), ClusterError> {
        let live = self.live.lock().await.take();
        if let Some(live) = live {
            let _ = live.shutdown_tx.send(true);
            let _ = live.supervisor.join().await;
            self.running.store(false, Ordering::Release);
            {
                let mut shared = self.shared();
                shared.local_node = None;
                let (_, exited_rx) = watch::channel(true);
                shared.exited_rx = exited_rx;
            }
            if let Err(error) = live.home.node.shutdown().await {
                tracing::warn!(
                    node_did = %self.node_did,
                    error = %gents_protocol::error_chain::ErrorChain(&error),
                    "in-process node shutdown reported an error"
                );
            }
        }
        Ok(())
    }

    fn local_node(&self) -> Option<Arc<EmbeddedNode>> {
        self.shared().local_node.clone()
    }
}
