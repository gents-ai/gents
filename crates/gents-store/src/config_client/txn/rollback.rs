#[cfg(feature = "embedded-node")]
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
#[cfg(feature = "embedded-node")]
use std::sync::Mutex as StdMutex;
#[cfg(feature = "embedded-node")]
use std::time::Instant;

#[cfg(feature = "embedded-node")]
use defra_node::Node as EmbeddedNode;
#[cfg(feature = "embedded-node")]
use futures::future::BoxFuture;
#[cfg(feature = "embedded-node")]
use query::TransactionHandle;
#[cfg(feature = "embedded-node")]
use tracing::{instrument::WithSubscriber, Instrument};

#[cfg(all(feature = "embedded-node", any(test, feature = "test-fixtures")))]
use super::fault_injection::mark_cleanup_scheduled_for_test;
#[cfg(feature = "embedded-node")]
use super::gate::{MutationWriteGate, MutationWriteGuard};
#[cfg(feature = "embedded-node")]
use super::native::NativeOperationTracker;
#[cfg(feature = "embedded-node")]
use super::{
    embedded_phase_timeout, EMBEDDED_TRANSACTION_ROLLBACK_TIMEOUT,
    EMBEDDED_TRANSACTION_STORAGE_STEP_TIMEOUT,
};
use super::{graphql, retry, ConfigClientError, GraphqlEndpoint, Result};
#[cfg(feature = "embedded-node")]
use crate::config_client::write_telemetry::record_slow_native_phase;
use crate::config_client::write_telemetry::WriteOperation;
use crate::drop_cleanup::DropCleanup;

#[cfg(feature = "embedded-node")]
pub(super) async fn cleanup_while_holding_write_gate<G, F, T>(
    write_guard: Option<G>,
    cleanup: F,
) -> std::result::Result<T, nuclei::time::error::Elapsed>
where
    F: Future<Output = T>,
{
    let _write_guard = write_guard;
    nuclei::time::timeout(EMBEDDED_TRANSACTION_ROLLBACK_TIMEOUT, cleanup).await
}

// Cleanup owners may drop on threads without a Tokio context, so each retains
// the runtime that created it.
#[cfg_attr(not(feature = "embedded-node"), allow(clippy::large_enum_variant))]
pub(super) enum RollbackOnDrop {
    PackReplay {
        runtime: DropCleanup,
        replay: super::super::pack_effect::PackReplayHandle,
        armed: bool,
    },
    Http {
        runtime: DropCleanup,
        endpoint: GraphqlEndpoint,
        id: String,
        client: net::http::Client,
        armed: bool,
    },
    #[cfg(feature = "embedded-node")]
    Embedded {
        runtime: DropCleanup,
        node: Arc<EmbeddedNode>,
        native_gate: Arc<MutationWriteGate>,
        native_owner: StdMutex<Option<BoxFuture<'static, Result<()>>>>,
        write_guard: Option<MutationWriteGuard>,
        #[cfg(any(test, feature = "test-fixtures"))]
        drop_cleanup_pause: Option<Arc<RollbackDropCleanupPause>>,
        native_operations: Arc<NativeOperationTracker>,
        armed: bool,
    },
}

#[cfg(all(feature = "embedded-node", any(test, feature = "test-fixtures")))]
pub(crate) struct RollbackDropCleanupPause {
    pub(crate) started: Arc<nuclei::sync::Notify>,
    pub(crate) release: Arc<nuclei::sync::Notify>,
}

impl RollbackOnDrop {
    pub(super) fn disarm(&mut self) {
        match self {
            Self::Http { armed, .. } | Self::PackReplay { armed, .. } => *armed = false,
            #[cfg(feature = "embedded-node")]
            Self::Embedded { armed, .. } => *armed = false,
        }
    }
}

impl Drop for RollbackOnDrop {
    fn drop(&mut self) {
        match self {
            Self::PackReplay {
                runtime,
                replay,
                armed,
            } => {
                if *armed {
                    let replay = replay.clone();
                    runtime.spawn(async move {
                        if let Err(error) = replay.0.abort().await {
                            tracing::debug!(%error, "aborting cancelled pack replay");
                        }
                    });
                }
            }
            Self::Http {
                runtime,
                endpoint,
                id,
                client,
                armed,
            } => {
                if !*armed {
                    return;
                }
                let endpoint = endpoint.clone();
                let id = id.clone();
                let client = client.clone();
                runtime.spawn(async move {
                    if let Err(error) = graphql::txn_discard(&endpoint, &id, &client).await {
                        tracing::debug!(%error, "discarding cancelled HTTP transaction");
                    }
                });
            }
            #[cfg(feature = "embedded-node")]
            Self::Embedded {
                runtime,
                node,
                native_gate,
                native_owner,
                write_guard,
                #[cfg(any(test, feature = "test-fixtures"))]
                drop_cleanup_pause,
                native_operations,
                armed,
            } => {
                drop(
                    native_owner
                        .get_mut()
                        .unwrap_or_else(|e| e.into_inner())
                        .take(),
                );
                if !*armed {
                    return;
                }
                #[cfg(any(test, feature = "test-fixtures"))]
                let pause_cleanup = drop_cleanup_pause.is_some();
                #[cfg(not(any(test, feature = "test-fixtures")))]
                let pause_cleanup = false;
                let in_flight = native_operations
                    .state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .in_flight;
                if in_flight == 0 && !pause_cleanup {
                    return;
                }
                let node = Arc::clone(node);
                let native_gate = Arc::clone(native_gate);
                let native_operations = Arc::clone(native_operations);
                let write_guard = write_guard.take();
                #[cfg(any(test, feature = "test-fixtures"))]
                let drop_cleanup_pause = drop_cleanup_pause.take();
                let dispatcher = tracing::dispatcher::get_default(Clone::clone);
                let span = tracing::Span::current();
                runtime.spawn(async move {
                    let _native_gate = native_gate;
                    native_operations.wait_idle().await;
                    let cleanup = async move {
                        #[cfg(any(test, feature = "test-fixtures"))]
                        if let Some(pause) = drop_cleanup_pause {
                            pause.started.notify_one();
                            pause.release.notified().await;
                        }
                        drop(node);
                        Ok::<(), ConfigClientError>(())
                    };
                    match cleanup_while_holding_write_gate(
                        write_guard,
                        cleanup,
                    )
                    .await {
                        Ok(Ok(())) => {}
                        Ok(Err(error)) => {
                            tracing::debug!(%error, "releasing cancelled embedded transaction ownership");
                        }
                        Err(_) => {
                            tracing::warn!(
                                timeout_ms = EMBEDDED_TRANSACTION_ROLLBACK_TIMEOUT.as_millis(),
                                "cancelled embedded transaction gate-release pause timed out"
                            );
                        }
                    }
                }
                .with_subscriber(dispatcher)
                .instrument(span));
                #[cfg(any(test, feature = "test-fixtures"))]
                mark_cleanup_scheduled_for_test();
            }
        }
    }
}

#[cfg(feature = "embedded-node")]
pub(super) struct EmbeddedOwnerHandles {
    pub(super) node: Arc<EmbeddedNode>,
    pub(super) native_gate: Arc<MutationWriteGate>,
    pub(super) native_operations: Arc<NativeOperationTracker>,
    pub(super) cancellation_rollback_scheduled: Arc<AtomicBool>,
}

#[cfg(feature = "embedded-node")]
pub(super) struct EmbeddedBegin {
    pub(super) read_only: bool,
    pub(super) operation: WriteOperation,
    pub(super) write_guard: Option<MutationWriteGuard>,
}

#[cfg(feature = "embedded-node")]
pub(super) async fn begin_embedded_owned<F, Fut>(
    handles: EmbeddedOwnerHandles,
    begin: EmbeddedBegin,
    after_begin: F,
) -> Result<(RollbackOnDrop, TransactionHandle)>
where
    F: FnOnce(TransactionHandle) -> Fut,
    Fut: Future<Output = ()>,
{
    let EmbeddedOwnerHandles {
        node,
        native_gate,
        native_operations,
        cancellation_rollback_scheduled,
    } = handles;
    let EmbeddedBegin {
        read_only,
        operation,
        write_guard,
    } = begin;
    let (registered, registration) = nuclei::sync::oneshot::channel();
    let owner_node = Arc::clone(&node);
    let mut native_owner: BoxFuture<'static, Result<()>> = Box::pin(async move {
        let transaction = owner_node.new_txn(read_only).await.map_err(|error| {
            retry::transaction_storage_failure(ConfigClientError::BeginTransaction {
                source: crate::node_scope::transaction_error(error),
            })
        })?;
        let _ = registered.send(crate::node_scope::handle(transaction.id()));
        std::future::pending::<()>().await;
        drop(transaction);
        Ok(())
    });
    let started = Instant::now();
    let result = nuclei::time::timeout(EMBEDDED_TRANSACTION_STORAGE_STEP_TIMEOUT, async {
        nuclei::select! {
            result = &mut native_owner => {
                result?;
                Err(ConfigClientError::OwnerEndedBeforeRegistration)
            }
            result = registration => result.map_err(ConfigClientError::Registration),
        }
    })
    .await;
    let elapsed = started.elapsed();
    crate::database_timing::DatabaseTiming::record_for_node(&node, elapsed);
    record_slow_native_phase(Some(operation.as_str()), "begin", elapsed);
    let handle = result.map_err(|_| {
        embedded_phase_timeout("begin", EMBEDDED_TRANSACTION_STORAGE_STEP_TIMEOUT)
    })??;
    let rollback = RollbackOnDrop::Embedded {
        runtime: DropCleanup::for_node(&node),
        node: Arc::clone(&node),
        native_gate,
        native_owner: StdMutex::new(Some(native_owner)),
        write_guard,
        #[cfg(any(test, feature = "test-fixtures"))]
        drop_cleanup_pause: None,
        native_operations,
        armed: true,
    };
    let _ = cancellation_rollback_scheduled;
    after_begin(handle.clone()).await;
    Ok((rollback, handle))
}

async fn begin_http_owned(
    endpoint: GraphqlEndpoint,
    cancellation_rollback_scheduled: Arc<AtomicBool>,
    read_only: bool,
) -> Result<(net::http::Client, String, u64, RollbackOnDrop)> {
    let (client, id, fence_epoch) = graphql::txn_begin(&endpoint, read_only)
        .await
        .map_err(retry::transaction_storage_failure)?;
    let rollback = RollbackOnDrop::Http {
        runtime: DropCleanup::for_endpoint(&endpoint),
        endpoint: endpoint.clone(),
        id: id.clone(),
        client: client.clone(),
        armed: true,
    };
    cancellation_rollback_scheduled.store(true, Ordering::Release);
    Ok((client, id, fence_epoch, rollback))
}

/// [`begin_http_owned`] on its own task: a caller dropped before it receives
/// the handle leaves `RollbackOnDrop` to that task, which drops it and so
/// discards the server transaction.
pub(super) async fn begin_http_detached(
    endpoint: &GraphqlEndpoint,
    operation: WriteOperation,
    cancellation_rollback_scheduled: Arc<AtomicBool>,
    read_only: bool,
) -> Result<(net::http::Client, String, u64, RollbackOnDrop)> {
    let (done_tx, done_rx) = nuclei::sync::oneshot::channel();
    let endpoint = endpoint.clone();
    nuclei::spawn(async move {
        let outcome = begin_http_owned(endpoint, cancellation_rollback_scheduled, read_only).await;
        let _ = done_tx.send(outcome);
    })
    .detach();
    done_rx.await.map_err(|_| {
        ConfigClientError::BeginTask(format!(
            "transaction begin task did not complete ({})",
            operation.as_str()
        ))
    })?
}
