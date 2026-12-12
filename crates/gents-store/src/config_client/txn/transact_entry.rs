use crate::config_client::WriteRoute;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use defra_node::Node as EmbeddedNode;
use futures::future::BoxFuture;
use identity::Did;

use super::apply_txn::EmbeddedTransactionPurpose;
use super::native::NativeOperationTracker;
use super::rollback::begin_http_detached;
use super::telemetry::backend_for_access;
use super::transact::TransactionFinalityError;
#[cfg(test)]
use super::transact::TransactionOutcome;
use super::transact::{
    expect_committed, transact_owned, transact_owned_with_finality, TransactionMode,
};
use super::{
    ConfigAccess, ConfigApplyTxn, ConfigClientError, IdempotentTransactionRetry, Result,
    TransactionFailure,
};
use crate::config_client::schema_management::{staged_locally, staged_over_http};
use crate::config_client::schema_view::SchemaChange;
use crate::config_client::write_telemetry::{WriteBackend, WriteOperation};

impl ConfigAccess {
    /// Bind durable client publication observations to this transaction's
    /// post-commit Agent relationships.
    pub async fn transact_write_with_agent_publication<'a, T, E, F>(
        &'a self,
        operation: &'static str,
        observer: Arc<dyn crate::config_client::AgentPublicationObserver>,
        callback: F,
    ) -> Result<T, E>
    where
        T: Send + 'a,
        E: TransactionFailure + From<ConfigClientError> + Send + 'a,
        F: for<'txn> Fn(&'txn ConfigApplyTxn<'a>) -> BoxFuture<'txn, Result<T, E>> + Send + 'a,
    {
        if !matches!(self.write_route(), WriteRoute::Http(_)) {
            return Err(E::from(ConfigClientError::ClientAgentTransportRequired));
        }
        transact_owned(
            operation,
            backend_for_access(self),
            TransactionMode::ConflictRetry,
            move |operation, rollback| {
                let observer = observer.clone();
                Box::pin(async move {
                    let mut txn = self.begin_apply_txn(operation, rollback).await?;
                    txn.publication_observer = Some(observer);
                    Ok(txn)
                })
            },
            callback,
        )
        .await
        .map(expect_committed)
    }

    async fn begin_apply_txn(
        &self,
        operation: WriteOperation,
        cancellation_rollback_scheduled: Arc<AtomicBool>,
    ) -> Result<ConfigApplyTxn<'_>> {
        match self.write_route() {
            WriteRoute::Http(endpoint) => {
                let mut txn =
                    ConfigApplyTxn::begin_http(endpoint, cancellation_rollback_scheduled, false)
                        .await?;
                txn.operation = Some(operation.as_str());
                if let Self::Local(local) = self {
                    txn.loopback_node = Some(Arc::clone(local.node()));
                }
                Ok(txn)
            }
            WriteRoute::Local(local) => {
                local.require_mutation_signer()?;
                let mut txn = ConfigApplyTxn::begin_local_owned_with_signer(
                    local.node(),
                    local.identity().cloned(),
                    local.agent_signer.clone(),
                    operation,
                    cancellation_rollback_scheduled,
                    EmbeddedTransactionPurpose::Mutation,
                )
                .await?;
                txn.agent_proof = local.agent_proof.clone();
                txn.client_authorization = local.client_authorization.clone();
                txn.presented_delegation = local.presented_delegation();
                Ok(txn)
            }
        }
    }

    pub async fn transact_write<'a, T, E, F>(
        &'a self,
        operation: &'static str,
        callback: F,
    ) -> Result<T, E>
    where
        T: Send + 'a,
        E: TransactionFailure + From<ConfigClientError> + Send + 'a,
        F: for<'txn> Fn(&'txn ConfigApplyTxn<'a>) -> BoxFuture<'txn, Result<T, E>> + Send + 'a,
    {
        let mode = match self.write_route() {
            WriteRoute::Http(endpoint) if endpoint.pack_replay.is_some() => {
                TransactionMode::SingleAttempt
            }
            _ => TransactionMode::ConflictRetry,
        };
        transact_owned(
            operation,
            backend_for_access(self),
            mode,
            move |operation, rollback| {
                Box::pin(async move { self.begin_apply_txn(operation, rollback).await })
            },
            callback,
        )
        .await
        .map(expect_committed)
    }

    /// Rebuild an explicitly authorized, transaction-only signed operation
    /// after a confirmed conflict. The callback must re-read its inputs and
    /// have no effects outside its transaction; every attempt signs afresh.
    pub async fn transact_signed_conflict_rebuild<'a, T, E, F>(
        &'a self,
        operation: &'static str,
        callback: F,
    ) -> Result<T, E>
    where
        T: Send + 'a,
        E: TransactionFailure + From<ConfigClientError> + Send + 'a,
        F: for<'txn> Fn(&'txn ConfigApplyTxn<'a>) -> BoxFuture<'txn, Result<T, E>> + Send + 'a,
    {
        transact_owned(
            operation,
            backend_for_access(self),
            self.signed_conflict_rebuild_mode(),
            move |operation, rollback| {
                Box::pin(async move { self.begin_apply_txn(operation, rollback).await })
            },
            callback,
        )
        .await
        .map(expect_committed)
    }

    fn signed_conflict_rebuild_mode(&self) -> TransactionMode {
        match self.write_route() {
            WriteRoute::Http(endpoint)
                if endpoint.pack_replay.is_none()
                    && endpoint.held_client_signing_capability().is_ok() =>
            {
                TransactionMode::SignedConflictRebuild
            }
            WriteRoute::Http(endpoint) if endpoint.pack_replay.is_some() => {
                TransactionMode::SingleAttempt
            }
            WriteRoute::Http(_) | WriteRoute::Local(_) => TransactionMode::ConflictRetry,
        }
    }

    pub async fn transact_write_with_finality<'a, T, E, F>(
        &'a self,
        operation: &'static str,
        callback: F,
    ) -> std::result::Result<T, TransactionFinalityError<E>>
    where
        T: Send + 'a,
        E: TransactionFailure + From<ConfigClientError> + Send + 'a,
        F: for<'txn> Fn(&'txn ConfigApplyTxn<'a>) -> BoxFuture<'txn, Result<T, E>> + Send + 'a,
    {
        let unconfirmed = Arc::new(AtomicBool::new(false));
        let result = transact_owned_with_finality(
            operation,
            backend_for_access(self),
            TransactionMode::ConflictRetry,
            move |operation, rollback| {
                Box::pin(async move { self.begin_apply_txn(operation, rollback).await })
            },
            callback,
            Some(unconfirmed.clone()),
        )
        .await;
        result
            .map(expect_committed)
            .map_err(|error| TransactionFinalityError {
                error,
                unconfirmed: unconfirmed.load(Ordering::Acquire),
            })
    }

    /// [`Self::transact_signed_conflict_rebuild`] that also reports whether a
    /// failed write's commit may have landed. Only a confirmed abort is
    /// rebuilt (ClientSubmissionContention.tla); an unconfirmed commit never
    /// signs a second graph.
    pub async fn transact_signed_conflict_rebuild_with_finality<'a, T, E, F>(
        &'a self,
        operation: &'static str,
        callback: F,
    ) -> std::result::Result<T, TransactionFinalityError<E>>
    where
        T: Send + 'a,
        E: TransactionFailure + From<ConfigClientError> + Send + 'a,
        F: for<'txn> Fn(&'txn ConfigApplyTxn<'a>) -> BoxFuture<'txn, Result<T, E>> + Send + 'a,
    {
        let unconfirmed = Arc::new(AtomicBool::new(false));
        let result = transact_owned_with_finality(
            operation,
            backend_for_access(self),
            self.signed_conflict_rebuild_mode(),
            move |operation, rollback| {
                Box::pin(async move { self.begin_apply_txn(operation, rollback).await })
            },
            callback,
            Some(unconfirmed.clone()),
        )
        .await;
        result
            .map(expect_committed)
            .map_err(|error| TransactionFinalityError {
                error,
                unconfirmed: unconfirmed.load(Ordering::Acquire),
            })
    }

    /// Query-only transaction; DefraDB enforces read-only mode on both transports
    /// and embedded access avoids the mutation gate.
    pub async fn transact_readonly<'a, T, E, F>(
        &'a self,
        operation: &'static str,
        callback: F,
    ) -> Result<T, E>
    where
        T: Send + 'a,
        E: TransactionFailure + From<ConfigClientError> + Send + 'a,
        F: for<'txn> Fn(&'txn ConfigApplyTxn<'a>) -> BoxFuture<'txn, Result<T, E>> + Send + 'a,
    {
        match self {
            Self::Local(local) => transact_owned(
                operation,
                WriteBackend::Embedded,
                TransactionMode::ConflictRetry,
                move |operation, rollback| {
                    Box::pin(async move {
                        ConfigApplyTxn::begin_local_owned_with_signer(
                            local.node(),
                            local.identity().cloned(),
                            local.agent_signer.clone(),
                            operation,
                            rollback,
                            EmbeddedTransactionPurpose::ReadOnly,
                        )
                        .await
                        .map(|txn| {
                            txn.with_client_authorization(local.client_authorization.clone())
                        })
                    })
                },
                callback,
            )
            .await
            .map(expect_committed),
            Self::Graphql(endpoint) => transact_owned(
                operation,
                WriteBackend::Http,
                TransactionMode::ConflictRetry,
                move |_operation, rollback| {
                    Box::pin(
                        async move { ConfigApplyTxn::begin_http(endpoint, rollback, true).await },
                    )
                },
                callback,
            )
            .await
            .map(expect_committed),
        }
    }

    /// Replay a stable-key transaction under its bounded retry policy.
    /// Full storage returns for recovery without replaying the mutation.
    /// Callers must make the callback idempotent across an ambiguous commit:
    /// creates need stable unique identities and retries must reconcile an
    /// already-durable winner before attempting another create.
    pub async fn transact_idempotent<'a, T, E, F>(
        &'a self,
        retry_policy: IdempotentTransactionRetry,
        operation: &'static str,
        callback: F,
    ) -> Result<T, E>
    where
        T: Send + 'a,
        E: TransactionFailure + From<ConfigClientError> + Send + 'a,
        F: for<'txn> Fn(&'txn ConfigApplyTxn<'a>) -> BoxFuture<'txn, Result<T, E>> + Send + 'a,
    {
        transact_owned(
            operation,
            backend_for_access(self),
            TransactionMode::Idempotent(retry_policy),
            move |operation, rollback| {
                Box::pin(async move { self.begin_apply_txn(operation, rollback).await })
            },
            callback,
        )
        .await
        .map(expect_committed)
    }

    #[cfg(test)]
    pub(crate) async fn transact_observing_conflict<'a, T, E, F>(
        &'a self,
        operation: &'static str,
        callback: F,
    ) -> Result<TransactionOutcome<T>, E>
    where
        T: Send + 'a,
        E: TransactionFailure + From<ConfigClientError> + Send + 'a,
        F: for<'txn> Fn(&'txn ConfigApplyTxn<'a>) -> BoxFuture<'txn, Result<T, E>> + Send + 'a,
    {
        transact_owned(
            operation,
            backend_for_access(self),
            TransactionMode::ObserveConflict,
            move |operation, rollback| {
                Box::pin(async move { self.begin_apply_txn(operation, rollback).await })
            },
            callback,
        )
        .await
    }

    pub async fn transact_local_write<'a, T, E, F>(
        node: &'a Arc<EmbeddedNode>,
        identity: Option<Did>,
        operation: &'static str,
        callback: F,
    ) -> Result<T, E>
    where
        T: Send + 'a,
        E: TransactionFailure + From<ConfigClientError> + Send + 'a,
        F: for<'txn> Fn(&'txn ConfigApplyTxn<'a>) -> BoxFuture<'txn, Result<T, E>> + Send + 'a,
    {
        transact_owned(
            operation,
            WriteBackend::Embedded,
            TransactionMode::ConflictRetry,
            move |operation, rollback| {
                let identity = identity.clone();
                Box::pin(async move {
                    ConfigApplyTxn::begin_local_owned(
                        node,
                        identity,
                        operation,
                        rollback,
                        EmbeddedTransactionPurpose::Mutation,
                    )
                    .await
                })
            },
            callback,
        )
        .await
        .map(expect_committed)
    }

    /// Native snapshot reads retain the supplied ACP DID without taking the mutation gate.
    pub async fn transact_local_readonly<'a, T, E, F>(
        node: &'a Arc<EmbeddedNode>,
        identity: Option<Did>,
        operation: &'static str,
        callback: F,
    ) -> Result<T, E>
    where
        T: Send + 'a,
        E: TransactionFailure + From<ConfigClientError> + Send + 'a,
        F: for<'txn> Fn(&'txn ConfigApplyTxn<'a>) -> BoxFuture<'txn, Result<T, E>> + Send + 'a,
    {
        transact_owned(
            operation,
            WriteBackend::Embedded,
            TransactionMode::ConflictRetry,
            move |operation, rollback| {
                let identity = identity.clone();
                Box::pin(async move {
                    ConfigApplyTxn::begin_local_owned(
                        node,
                        identity,
                        operation,
                        rollback,
                        EmbeddedTransactionPurpose::ReadOnly,
                    )
                    .await
                })
            },
            callback,
        )
        .await
        .map(expect_committed)
    }

    /// Renew an execution lease: generation/deadline CAS, native point-read OCC,
    /// ordinary writes under the mutation gate. Authorization is re-checked
    /// before commit admission; native commit does not atomically check wall
    /// clock, so this is not a durable-commit-before-expiry guarantee.
    pub async fn renew_execution_lease_with_signer<'a, T, E, F>(
        node: &'a Arc<EmbeddedNode>,
        identity: Option<Did>,
        signer: Option<crate::identity::ManagedAgentSigner>,
        renew: F,
    ) -> Result<T, E>
    where
        T: Send + 'a,
        E: TransactionFailure + From<ConfigClientError> + Send + 'a,
        F: for<'txn> Fn(&'txn ConfigApplyTxn<'a>) -> BoxFuture<'txn, Result<T, E>> + Send + 'a,
    {
        let native_operations = Arc::new(NativeOperationTracker::for_renewal());
        let operations_for_attempt = Arc::clone(&native_operations);
        let result = transact_owned(
            "lifecycle.renew_execution_lease",
            WriteBackend::Embedded,
            TransactionMode::Idempotent(IdempotentTransactionRetry::Standard),
            move |operation, rollback| {
                Box::pin(ConfigApplyTxn::begin_local_owned_with_signer(
                    node,
                    identity.clone(),
                    signer.clone(),
                    operation,
                    rollback,
                    EmbeddedTransactionPurpose::ExecutionRenewal(Arc::clone(
                        &operations_for_attempt,
                    )),
                ))
            },
            renew,
        )
        .await;
        if native_operations.is_abandoned() {
            native_operations.wait_idle().await;
        }
        result.map(expect_committed)
    }

    pub async fn transact_local_idempotent<'a, T, E, F>(
        node: &'a Arc<EmbeddedNode>,
        identity: Option<Did>,
        retry_policy: IdempotentTransactionRetry,
        operation: &'static str,
        callback: F,
    ) -> Result<T, E>
    where
        T: Send + 'a,
        E: TransactionFailure + From<ConfigClientError> + Send + 'a,
        F: for<'txn> Fn(&'txn ConfigApplyTxn<'a>) -> BoxFuture<'txn, Result<T, E>> + Send + 'a,
    {
        transact_owned(
            operation,
            WriteBackend::Embedded,
            TransactionMode::Idempotent(retry_policy),
            move |operation, rollback| {
                let identity = identity.clone();
                Box::pin(async move {
                    ConfigApplyTxn::begin_local_owned(
                        node,
                        identity,
                        operation,
                        rollback,
                        EmbeddedTransactionPurpose::Mutation,
                    )
                    .await
                })
            },
            callback,
        )
        .await
        .map(expect_committed)
    }

    /// The collection versions `change` would leave, from DefraDB applying it
    /// in a transaction that is then discarded.
    ///
    /// External premise (pinned DefraDB `patch_collection_in_txn_as`,
    /// `set_collection_active_in_txn_as`, `get_collections_in_txn_as`): a
    /// patch or an activation in a transaction runs the checks and writes it
    /// runs alone, its definitions are visible to that transaction's reads,
    /// and discarding the transaction leaves none of them.
    pub(in crate::config_client) async fn collection_versions_after(
        &self,
        change: SchemaChange,
    ) -> Result<Vec<serde_json::Value>> {
        match self {
            Self::Local(local) => {
                let context = local.request_context();
                local
                    .run_owned(move |node| async move {
                        let transaction = crate::node_scope::scoped(&node, &context)?
                            .new_txn(false)
                            .await?;
                        let staged = staged_locally(&node, &context, &transaction, &change).await;
                        let discarded = transaction.discard().await;
                        let staged = staged?;
                        discarded?;
                        Ok::<_, ConfigClientError>(staged)
                    })
                    .await
            }
            Self::Graphql(endpoint) => {
                let (client, transaction, _, mut rollback) =
                    begin_http_detached(endpoint, Arc::new(AtomicBool::new(false)), false).await?;
                let staged = staged_over_http(endpoint, &client, &transaction, change).await;
                let discarded =
                    crate::config_client::graphql::txn_discard(endpoint, &transaction, &client)
                        .await;
                if discarded.is_ok() {
                    rollback.disarm();
                }
                let staged = staged?;
                discarded?;
                Ok(staged)
            }
        }
    }
}
