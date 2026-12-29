use crate::config_client::WriteRoute;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[cfg(feature = "embedded-node")]
use defra_node::Node as EmbeddedNode;
use futures::future::BoxFuture;
#[cfg(feature = "embedded-node")]
use identity::Did;

#[cfg(feature = "embedded-node")]
use super::apply_txn::EmbeddedTransactionPurpose;
#[cfg(feature = "embedded-node")]
use super::native::NativeOperationTracker;
#[cfg(feature = "embedded-node")]
use super::rollback::begin_http_detached;
use super::telemetry::backend_for_access;
#[cfg(test)]
use super::transact::transact_with_starter;
use super::transact::TransactionFinalityError;
#[cfg(test)]
use super::transact::TransactionOutcome;
use super::transact::{
    expect_committed, transact_starter_erased, CallbackAdapter, TransactionMode,
};
#[cfg(feature = "embedded-node")]
use super::LocalConfigAccess;
use super::{
    ConfigAccess, ConfigApplyTxn, ConfigClientError, GraphqlEndpoint, IdempotentTransactionRetry,
    Result, TransactionFailure,
};
#[cfg(feature = "embedded-node")]
use crate::config_client::schema_management::{staged_locally, staged_over_http};
#[cfg(feature = "embedded-node")]
use crate::config_client::schema_view::SchemaChange;
use crate::config_client::write_telemetry::{WriteBackend, WriteOperation};

pub(super) enum TransactionStarter<'a> {
    Apply {
        access: &'a ConfigAccess,
        publication_observer: Option<Arc<dyn crate::config_client::AgentPublicationObserver>>,
    },
    #[cfg(feature = "embedded-node")]
    ReadOnlyLocal(&'a LocalConfigAccess),
    ReadOnlyHttp(&'a GraphqlEndpoint),
    #[cfg(feature = "embedded-node")]
    LocalOwned {
        node: &'a Arc<EmbeddedNode>,
        identity: Option<Did>,
        signer: Option<Box<crate::identity::ManagedAgentSigner>>,
        purpose: EmbeddedTransactionPurpose,
    },
    #[cfg(feature = "embedded-node")]
    VerifiedPack {
        node: &'a Arc<EmbeddedNode>,
        actor: Did,
        proof: Option<crate::identity::RuntimeAgentProof>,
        approval: Option<Arc<super::super::pack_effect::PackInterpreterApproval>>,
        presented: Option<crate::config_client::user_write::PresentedDelegation>,
    },
    #[cfg(feature = "http-server")]
    VerifiedClientOwnerStaged {
        node: &'a Arc<EmbeddedNode>,
        actor: Did,
        proof: Option<crate::identity::RuntimeAgentProof>,
        presented: Option<crate::config_client::user_write::PresentedDelegation>,
    },
    #[cfg(feature = "embedded-node")]
    VerifiedClientDelegated {
        node: &'a Arc<EmbeddedNode>,
        actor: Did,
        authorization: crate::config_client::client_authentication::ClientAuthorization,
        presented: Option<crate::config_client::user_write::PresentedDelegation>,
    },
}

impl<'a> TransactionStarter<'a> {
    #[inline(never)]
    pub(super) fn begin(
        &mut self,
        operation: WriteOperation,
        rollback: Arc<AtomicBool>,
    ) -> BoxFuture<'a, Result<ConfigApplyTxn<'a>>> {
        match self {
            Self::Apply {
                access,
                publication_observer,
            } => {
                let access = *access;
                let observer = publication_observer.clone();
                Box::pin(async move {
                    let mut txn = access.begin_apply_txn(operation, rollback).await?;
                    if let Some(observer) = observer {
                        txn.publication_observer = Some(observer);
                    }
                    Ok(txn)
                })
            }
            #[cfg(feature = "embedded-node")]
            Self::ReadOnlyLocal(local) => {
                let local = *local;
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
                    .map(|txn| txn.with_client_authorization(local.client_authorization.clone()))
                })
            }
            Self::ReadOnlyHttp(endpoint) => {
                let endpoint = *endpoint;
                Box::pin(async move {
                    ConfigApplyTxn::begin_http(endpoint, operation, rollback, true).await
                })
            }
            #[cfg(feature = "embedded-node")]
            Self::LocalOwned {
                node,
                identity,
                signer,
                purpose,
            } => {
                let node = *node;
                let identity = identity.clone();
                let signer = signer.as_deref().cloned();
                let purpose = purpose.clone();
                Box::pin(async move {
                    match signer {
                        Some(signer) => {
                            ConfigApplyTxn::begin_local_owned_with_signer(
                                node,
                                identity,
                                Some(signer),
                                operation,
                                rollback,
                                purpose,
                            )
                            .await
                        }
                        None => {
                            ConfigApplyTxn::begin_local_owned(
                                node, identity, operation, rollback, purpose,
                            )
                            .await
                        }
                    }
                })
            }
            #[cfg(feature = "embedded-node")]
            Self::VerifiedPack {
                node,
                actor,
                proof,
                approval,
                presented,
            } => {
                let node = *node;
                let actor = actor.clone();
                let proof = proof.clone();
                let approval = approval.clone();
                let presented = presented.clone();
                Box::pin(async move {
                    let mut txn = ConfigApplyTxn::begin_local_owned(
                        node,
                        Some(actor),
                        operation,
                        rollback,
                        EmbeddedTransactionPurpose::VerifiedClient,
                    )
                    .await?;
                    txn.agent_proof = proof;
                    txn.pack_approval = approval;
                    txn.presented_delegation = presented;
                    Ok(txn)
                })
            }
            #[cfg(feature = "http-server")]
            Self::VerifiedClientOwnerStaged {
                node,
                actor,
                proof,
                presented,
            } => {
                let node = *node;
                let actor = actor.clone();
                let proof = proof.clone();
                let presented = presented.clone();
                Box::pin(async move {
                    let mut txn = ConfigApplyTxn::begin_local_owned(
                        node,
                        Some(actor),
                        operation,
                        rollback,
                        EmbeddedTransactionPurpose::VerifiedClient,
                    )
                    .await?;
                    txn.agent_proof = proof;
                    txn.presented_delegation = presented;
                    Ok(txn)
                })
            }
            #[cfg(feature = "embedded-node")]
            Self::VerifiedClientDelegated {
                node,
                actor,
                authorization,
                presented,
            } => {
                let node = *node;
                let actor = actor.clone();
                let authorization = authorization.clone();
                let presented = presented.clone();
                Box::pin(async move {
                    let mut txn = ConfigApplyTxn::begin_local_owned(
                        node,
                        Some(actor),
                        operation,
                        rollback,
                        EmbeddedTransactionPurpose::VerifiedClient,
                    )
                    .await?;
                    txn.client_authorization = Some(authorization);
                    txn.presented_delegation = presented;
                    Ok(txn)
                })
            }
        }
    }
}

async fn transact_committed<'a, T, E, F>(
    operation: &'static str,
    backend: WriteBackend,
    mode: TransactionMode,
    mut starter: TransactionStarter<'a>,
    callback: F,
) -> Result<T, E>
where
    T: Send + 'a,
    E: TransactionFailure + From<ConfigClientError> + Send + 'a,
    F: for<'txn> Fn(&'txn ConfigApplyTxn<'a>) -> BoxFuture<'txn, Result<T, E>> + Send + 'a,
{
    let mut adapter = CallbackAdapter::new(callback);
    let result =
        transact_starter_erased(operation, backend, mode, &mut starter, &mut adapter, None).await;
    adapter.finish(result).map(expect_committed)
}

async fn transact_finality<'a, T, E, F>(
    operation: &'static str,
    backend: WriteBackend,
    mode: TransactionMode,
    mut starter: TransactionStarter<'a>,
    callback: F,
) -> std::result::Result<T, TransactionFinalityError<E>>
where
    T: Send + 'a,
    E: TransactionFailure + From<ConfigClientError> + Send + 'a,
    F: for<'txn> Fn(&'txn ConfigApplyTxn<'a>) -> BoxFuture<'txn, Result<T, E>> + Send + 'a,
{
    let unconfirmed = Arc::new(AtomicBool::new(false));
    let mut adapter = CallbackAdapter::new(callback);
    let result = transact_starter_erased(
        operation,
        backend,
        mode,
        &mut starter,
        &mut adapter,
        Some(Arc::clone(&unconfirmed)),
    )
    .await;
    adapter
        .finish(result)
        .map(expect_committed)
        .map_err(|error| TransactionFinalityError {
            error,
            unconfirmed: unconfirmed.load(Ordering::Acquire),
        })
}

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
        transact_committed(
            operation,
            backend_for_access(self),
            TransactionMode::ConflictRetry,
            TransactionStarter::Apply {
                access: self,
                publication_observer: Some(observer),
            },
            callback,
        )
        .await
    }

    async fn begin_apply_txn(
        &self,
        operation: WriteOperation,
        cancellation_rollback_scheduled: Arc<AtomicBool>,
    ) -> Result<ConfigApplyTxn<'_>> {
        match self.write_route() {
            WriteRoute::Http(endpoint) => {
                let txn = ConfigApplyTxn::begin_http(
                    endpoint,
                    operation,
                    cancellation_rollback_scheduled,
                    false,
                )
                .await?;
                #[cfg(feature = "embedded-node")]
                let txn = {
                    let mut txn = txn;
                    if let Self::Local(local) = self {
                        txn.loopback_node = Some(Arc::clone(local.node()));
                    }
                    txn
                };
                Ok(txn)
            }
            #[cfg(feature = "embedded-node")]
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

    fn write_mode(&self) -> TransactionMode {
        match self.write_route() {
            WriteRoute::Http(endpoint) if endpoint.pack_replay.is_some() => {
                TransactionMode::SingleAttempt
            }
            _ => TransactionMode::ConflictRetry,
        }
    }

    fn readonly_starter(&self) -> (WriteBackend, TransactionStarter<'_>) {
        match self {
            #[cfg(feature = "embedded-node")]
            Self::Local(local) => (
                WriteBackend::Embedded,
                TransactionStarter::ReadOnlyLocal(local),
            ),
            Self::Graphql(endpoint) => (
                WriteBackend::Http,
                TransactionStarter::ReadOnlyHttp(endpoint),
            ),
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
        transact_committed(
            operation,
            backend_for_access(self),
            self.write_mode(),
            TransactionStarter::Apply {
                access: self,
                publication_observer: None,
            },
            callback,
        )
        .await
    }

    /// A runtime-authenticated client authorization runs as that client
    /// without a local signing key. Routed clients use the runtime endpoint.
    #[cfg(feature = "embedded-node")]
    pub async fn transact_embedded_client<'a, T, E, F>(
        &'a self,
        operation: &'static str,
        callback: F,
    ) -> Result<T, E>
    where
        T: Send + 'a,
        E: TransactionFailure + From<ConfigClientError> + Send + 'a,
        F: for<'txn> Fn(&'txn ConfigApplyTxn<'a>) -> BoxFuture<'txn, Result<T, E>> + Send + 'a,
    {
        let WriteRoute::Local(local) = self.write_route() else {
            return Err(ConfigClientError::EmbeddedAccessRequired.into());
        };
        let Some(actor) = local.identity().cloned() else {
            return Err(ConfigClientError::RelationshipActorRequired.into());
        };
        let Some(authorization) = local.client_authorization.clone() else {
            return Err(ConfigClientError::TransactionAuthorizationUnsupported.into());
        };
        if authorization.actor() != &actor {
            return Err(ConfigClientError::TransactionActorMismatch.into());
        }
        let starter = TransactionStarter::VerifiedClientDelegated {
            node: local.node(),
            actor,
            authorization,
            presented: local.presented_delegation(),
        };
        transact_committed(
            operation,
            WriteBackend::Embedded,
            TransactionMode::ConflictRetry,
            starter,
            callback,
        )
        .await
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
        transact_committed(
            operation,
            backend_for_access(self),
            self.signed_conflict_rebuild_mode(),
            TransactionStarter::Apply {
                access: self,
                publication_observer: None,
            },
            callback,
        )
        .await
    }

    /// [`Self::transact_signed_conflict_rebuild`] for a unit of writes the
    /// caller can repeat without effect: stable identities, and a callback
    /// that skips what already exists. When an attempt is lost before it can
    /// commit ([`ConfigClientError::is_lost_before_commit`]: the signing
    /// connection reset, or the transaction's authorization expired before a
    /// turn), the unit runs again on a fresh transaction, up to four attempts.
    /// Any other failure, and any failure of the commit itself, is returned
    /// unrepeated.
    pub async fn transact_signed_replayable_unit<'a, T, E, F>(
        &'a self,
        operation: &'static str,
        callback: F,
    ) -> Result<T, E>
    where
        T: Send + 'a,
        E: TransactionFailure + From<ConfigClientError> + Send + 'a,
        F: for<'txn> Fn(&'txn ConfigApplyTxn<'a>) -> BoxFuture<'txn, Result<T, E>>
            + Send
            + Clone
            + 'a,
    {
        const ATTEMPTS: u32 = 4;
        const BACKOFF: std::time::Duration = std::time::Duration::from_millis(250);
        let mut attempt = 1;
        loop {
            let result = self
                .transact_signed_conflict_rebuild(operation, callback.clone())
                .await;
            match &result {
                Err(error)
                    if attempt < ATTEMPTS
                        && error
                            .config_client_error()
                            .is_some_and(ConfigClientError::is_lost_before_commit) =>
                {
                    nuclei::time::sleep(BACKOFF * attempt).await;
                    attempt += 1;
                }
                _ => return result,
            }
        }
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
            WriteRoute::Http(_) => TransactionMode::ConflictRetry,
            #[cfg(feature = "embedded-node")]
            WriteRoute::Local(_) => TransactionMode::ConflictRetry,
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
        transact_finality(
            operation,
            backend_for_access(self),
            TransactionMode::ConflictRetry,
            TransactionStarter::Apply {
                access: self,
                publication_observer: None,
            },
            callback,
        )
        .await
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
        transact_finality(
            operation,
            backend_for_access(self),
            self.signed_conflict_rebuild_mode(),
            TransactionStarter::Apply {
                access: self,
                publication_observer: None,
            },
            callback,
        )
        .await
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
        let (backend, starter) = self.readonly_starter();
        transact_committed(
            operation,
            backend,
            TransactionMode::ConflictRetry,
            starter,
            callback,
        )
        .await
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
        transact_committed(
            operation,
            backend_for_access(self),
            TransactionMode::Idempotent(retry_policy),
            TransactionStarter::Apply {
                access: self,
                publication_observer: None,
            },
            callback,
        )
        .await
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
        let mut starter = TransactionStarter::Apply {
            access: self,
            publication_observer: None,
        };
        transact_with_starter(
            operation,
            backend_for_access(self),
            TransactionMode::ObserveConflict,
            &mut starter,
            callback,
            None,
        )
        .await
    }

    #[cfg(feature = "embedded-node")]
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
        transact_committed(
            operation,
            WriteBackend::Embedded,
            TransactionMode::ConflictRetry,
            TransactionStarter::LocalOwned {
                node,
                identity,
                signer: None,
                purpose: EmbeddedTransactionPurpose::Mutation,
            },
            callback,
        )
        .await
    }

    /// Native snapshot reads retain the supplied ACP DID without taking the mutation gate.
    #[cfg(feature = "embedded-node")]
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
        transact_committed(
            operation,
            WriteBackend::Embedded,
            TransactionMode::ConflictRetry,
            TransactionStarter::LocalOwned {
                node,
                identity,
                signer: None,
                purpose: EmbeddedTransactionPurpose::ReadOnly,
            },
            callback,
        )
        .await
    }

    /// Renew an execution lease: generation/deadline CAS, native point-read OCC,
    /// ordinary writes under the mutation gate. Authorization is re-checked
    /// before commit admission; native commit does not atomically check wall
    /// clock, so this is not a durable-commit-before-expiry guarantee.
    #[cfg(feature = "embedded-node")]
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
        let native_operations = Arc::new(NativeOperationTracker::for_renewal(node));
        let result = transact_committed(
            "lifecycle.renew_execution_lease",
            WriteBackend::Embedded,
            TransactionMode::Idempotent(IdempotentTransactionRetry::Standard),
            TransactionStarter::LocalOwned {
                node,
                identity,
                signer: signer.map(Box::new),
                purpose: EmbeddedTransactionPurpose::ExecutionRenewal(Arc::clone(
                    &native_operations,
                )),
            },
            renew,
        )
        .await;
        if native_operations.is_abandoned() {
            native_operations.wait_idle().await;
        }
        result
    }

    #[cfg(feature = "embedded-node")]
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
        transact_committed(
            operation,
            WriteBackend::Embedded,
            TransactionMode::Idempotent(retry_policy),
            TransactionStarter::LocalOwned {
                node,
                identity,
                signer: None,
                purpose: EmbeddedTransactionPurpose::Mutation,
            },
            callback,
        )
        .await
    }

    /// The collection versions `change` would leave, from DefraDB applying it
    /// in a transaction that is then discarded.
    ///
    /// External premise (pinned DefraDB `patch_collection_in_txn_as`,
    /// `set_collection_active_in_txn_as`, `get_collections_in_txn_as`): a
    /// patch or an activation in a transaction runs the checks and writes it
    /// runs alone, its definitions are visible to that transaction's reads,
    /// and discarding the transaction leaves none of them.
    #[cfg(feature = "embedded-node")]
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
                let (client, transaction, _, mut rollback) = begin_http_detached(
                    endpoint,
                    WriteOperation::new("schema.collection_versions_after")?,
                    Arc::new(AtomicBool::new(false)),
                    false,
                )
                .await?;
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
