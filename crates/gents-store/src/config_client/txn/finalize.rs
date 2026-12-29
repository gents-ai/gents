#[cfg(feature = "embedded-node")]
use crate::node_scope::ContextCalls as _;
#[cfg(feature = "embedded-node")]
use std::time::Instant;

use super::apply_txn::TxnBackend;
#[cfg(any(test, feature = "test-fixtures"))]
use super::fault_injection::{fail_rollback_for_test, post_commit_receipt_loss_for_test};
#[cfg(all(feature = "embedded-node", any(test, feature = "test-fixtures")))]
use super::fault_injection::{
    pause_embedded_finalization_for_test, take_node_operation_commit_timeout_for_test,
    EmbeddedFinalizationBoundary, EmbeddedRollbackDropObserver,
};
use super::native::native_operation_abandoned;
#[cfg(any(feature = "embedded-node", test, feature = "test-fixtures"))]
use super::retry;
#[cfg(feature = "embedded-node")]
use super::{
    embedded_phase_timeout, EMBEDDED_TRANSACTION_ROLLBACK_TIMEOUT,
    EMBEDDED_TRANSACTION_STORAGE_STEP_TIMEOUT,
};
use super::{graphql, ConfigApplyTxn, ConfigClientError, Result};
#[cfg(feature = "embedded-node")]
use crate::config_client::write_telemetry::{record_slow_native_phase, ConflictSource};

#[derive(Clone, Copy)]
pub(super) enum CommitCleanup {
    NotNeeded,
    Required,
}

pub(super) struct CommitFailure {
    pub(super) error: ConfigClientError,
    pub(super) cleanup: CommitCleanup,
    pub(super) definitely_not_committed: bool,
}

impl ConfigApplyTxn<'_> {
    #[cfg(feature = "embedded-node")]
    pub(super) fn record_access_change<'c>(&self, collections: impl IntoIterator<Item = &'c str>) {
        let mut change = self
            .access_change
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for collection in collections {
            change.record(collection);
        }
    }

    #[cfg(feature = "embedded-node")]
    fn publish_access_change(&self, node: &std::sync::Arc<defra_node::Node>) {
        let change = std::mem::take(
            &mut *self
                .access_change
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        crate::subscription_source::publish_access_change(node, &change);
    }

    pub(super) async fn commit_inner(&mut self) -> std::result::Result<(), CommitFailure> {
        match &self.backend {
            TxnBackend::Http { endpoint, .. } if endpoint.pack_replay.is_some() => endpoint
                .pack_replay
                .as_ref()
                .expect("checked replay")
                .0
                .commit()
                .await
                .map_err(|error| CommitFailure {
                    error: ConfigClientError::from(error),
                    cleanup: CommitCleanup::NotNeeded,
                    definitely_not_committed: false,
                }),
            TxnBackend::Http {
                endpoint,
                id,
                client,
            } => {
                let result = graphql::txn_commit(endpoint, id, client)
                    .await
                    .map_err(|failure| match failure {
                        graphql::TxnCommitError::CleanupRequired(error) => CommitFailure {
                            error,
                            cleanup: CommitCleanup::Required,
                            definitely_not_committed: false,
                        },
                        graphql::TxnCommitError::TransactionConsumed(error) => CommitFailure {
                            error,
                            cleanup: CommitCleanup::NotNeeded,
                            definitely_not_committed: false,
                        },
                        graphql::TxnCommitError::ConfirmedConflict(error) => CommitFailure {
                            error,
                            cleanup: CommitCleanup::NotNeeded,
                            definitely_not_committed: true,
                        },
                    });
                #[cfg(any(test, feature = "test-fixtures"))]
                if result.is_ok() && post_commit_receipt_loss_for_test(self.operation) {
                    return Err(CommitFailure {
                        error: retry::transaction_storage_failure(
                            ConfigClientError::InjectedReceiptLoss,
                        ),
                        cleanup: CommitCleanup::NotNeeded,
                        definitely_not_committed: false,
                    });
                }
                result
            }
            #[cfg(feature = "embedded-node")]
            TxnBackend::Embedded { node, handle, .. } => {
                if self.embedded_poisoned() {
                    return Err(CommitFailure {
                        error: native_operation_abandoned(
                            ConfigClientError::CommitAfterAbandonedOperation,
                        ),
                        cleanup: CommitCleanup::Required,
                        definitely_not_committed: true,
                    });
                }
                if let TxnBackend::Embedded {
                    native_operations, ..
                } = &self.backend
                {
                    let started = Instant::now();
                    native_operations.wait_idle().await;
                    record_slow_native_phase(
                        self.operation,
                        "commit-inflight-drain",
                        started.elapsed(),
                    );
                }
                #[cfg(any(test, feature = "test-fixtures"))]
                if take_node_operation_commit_timeout_for_test(node, self.operation) {
                    return Err(CommitFailure {
                        error: embedded_phase_timeout(
                            "commit",
                            EMBEDDED_TRANSACTION_STORAGE_STEP_TIMEOUT,
                        ),
                        cleanup: CommitCleanup::Required,
                        definitely_not_committed: false,
                    });
                }
                let started = Instant::now();
                let result =
                    nuclei::time::timeout(EMBEDDED_TRANSACTION_STORAGE_STEP_TIMEOUT, async {
                        #[cfg(any(test, feature = "test-fixtures"))]
                        pause_embedded_finalization_for_test(
                            EmbeddedFinalizationBoundary::BeforeCommit,
                        )
                        .await;
                        let result = node.commit_transaction(handle).await;
                        #[cfg(any(test, feature = "test-fixtures"))]
                        if result.is_ok() {
                            pause_embedded_finalization_for_test(
                                EmbeddedFinalizationBoundary::AfterCommit,
                            )
                            .await;
                        }
                        result
                    })
                    .await;
                let elapsed = started.elapsed();
                crate::database_timing::DatabaseTiming::record_for_node(node, elapsed);
                record_slow_native_phase(self.operation, "commit", elapsed);
                match result {
                    Err(_) => {
                        self.publish_access_change(node);
                        Err(CommitFailure {
                            error: embedded_phase_timeout(
                                "commit",
                                EMBEDDED_TRANSACTION_STORAGE_STEP_TIMEOUT,
                            ),
                            cleanup: CommitCleanup::Required,
                            definitely_not_committed: false,
                        })
                    }
                    Ok(Ok(())) => {
                        self.publish_access_change(node);
                        #[cfg(any(test, feature = "test-fixtures"))]
                        if post_commit_receipt_loss_for_test(self.operation) {
                            return Err(CommitFailure {
                                error: retry::transaction_storage_failure(
                                    ConfigClientError::InjectedReceiptLoss,
                                ),
                                cleanup: CommitCleanup::NotNeeded,
                                definitely_not_committed: false,
                            });
                        }
                        Ok(())
                    }
                    Ok(Err(error)) => {
                        let conflict = matches!(&error, query::TransactionError::Conflict(_));
                        if conflict {
                            Err(CommitFailure {
                                error: retry::transaction_conflict_with_detail(
                                    ConflictSource::TypedError,
                                    error.to_string(),
                                ),
                                cleanup: CommitCleanup::NotNeeded,
                                definitely_not_committed: true,
                            })
                        } else {
                            Err(CommitFailure {
                                error: ConfigClientError::CommitTransaction { source: error },
                                cleanup: CommitCleanup::NotNeeded,
                                definitely_not_committed: false,
                            })
                        }
                    }
                }
            }
        }
    }

    pub(super) async fn rollback_inner(&mut self) -> Result<()> {
        if self.embedded_poisoned() {
            return Err(native_operation_abandoned(
                ConfigClientError::RollbackDeferred,
            ));
        }
        #[cfg(feature = "embedded-node")]
        if let TxnBackend::Embedded {
            native_operations, ..
        } = &self.backend
        {
            native_operations.wait_idle().await;
        }
        #[cfg(any(test, feature = "test-fixtures"))]
        if fail_rollback_for_test() {
            return Err(ConfigClientError::InjectedRollbackFailure);
        }
        let result = match &self.backend {
            TxnBackend::Http { endpoint, .. } if endpoint.pack_replay.is_some() => endpoint
                .pack_replay
                .as_ref()
                .expect("checked replay")
                .0
                .abort()
                .await
                .map_err(ConfigClientError::from),
            TxnBackend::Http {
                endpoint,
                id,
                client,
            } => graphql::txn_discard(endpoint, id, client).await,
            #[cfg(feature = "embedded-node")]
            TxnBackend::Embedded { node, handle, .. } => {
                match nuclei::time::timeout(EMBEDDED_TRANSACTION_ROLLBACK_TIMEOUT, async {
                    #[cfg(any(test, feature = "test-fixtures"))]
                    let mut drop_observer = EmbeddedRollbackDropObserver::for_test();
                    #[cfg(any(test, feature = "test-fixtures"))]
                    pause_embedded_finalization_for_test(
                        EmbeddedFinalizationBoundary::BeforeRollback,
                    )
                    .await;
                    let result = node.discard_transaction(handle).await;
                    #[cfg(any(test, feature = "test-fixtures"))]
                    drop_observer.disarm();
                    #[cfg(any(test, feature = "test-fixtures"))]
                    if result.is_ok() {
                        pause_embedded_finalization_for_test(
                            EmbeddedFinalizationBoundary::AfterRollback,
                        )
                        .await;
                    }
                    result
                })
                .await
                {
                    Ok(result) => result
                        .map_err(|error| ConfigClientError::RollbackTransaction { source: error }),
                    Err(_) => {
                        let error = embedded_phase_timeout(
                            "rollback",
                            EMBEDDED_TRANSACTION_ROLLBACK_TIMEOUT,
                        );
                        tracing::warn!(
                            "embedded rollback timed out; releasing mutation gate with transaction outcome ambiguous"
                        );
                        #[cfg(any(test, feature = "test-fixtures"))]
                        pause_embedded_finalization_for_test(
                            EmbeddedFinalizationBoundary::BeforeRollbackTimeoutRelease,
                        )
                        .await;
                        self.disarm_rollback();
                        return Err(error);
                    }
                }
            }
        };
        if result.is_ok() {
            self.disarm_rollback();
        }
        result
    }

    pub(super) fn disarm_rollback(&mut self) {
        if let Some(rollback) = self.rollback_on_drop.as_mut() {
            rollback.disarm();
        }
        self.rollback_on_drop = None;
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    #[doc(hidden)]
    pub async fn commit(mut self) -> Result<()> {
        let result = self.commit_inner().await;
        match &result {
            Ok(())
            | Err(CommitFailure {
                cleanup: CommitCleanup::NotNeeded,
                ..
            }) => self.disarm_rollback(),
            Err(CommitFailure {
                cleanup: CommitCleanup::Required,
                ..
            }) => {
                if let Err(error) = self.rollback_inner().await {
                    tracing::debug!(%error, "rolling back ambiguous failed transaction");
                }
            }
        }
        result.map_err(|failure| failure.error)
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    #[doc(hidden)]
    pub async fn discard(mut self) -> Result<()> {
        self.rollback_inner().await
    }
}
