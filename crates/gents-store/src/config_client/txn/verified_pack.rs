use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use futures::future::BoxFuture;
use serde_json::Value;

#[cfg(feature = "embedded-node")]
use super::apply_txn::TxnBackend;
use super::transact::{
    expect_committed, transact_starter_erased, CallbackFailureInfo, ErasedTransactionError,
    ErasedTxnCallback, TransactionMode, TransactionOutcome,
};
use super::transact_entry::TransactionStarter;
use super::{ConfigAccess, ConfigApplyTxn, ConfigClientError, Result, TransactionFailure};
#[cfg(feature = "embedded-node")]
use crate::config_client::client_pack_evidence::{apply_pack_evidence, verify_pack_evidence};
use crate::config_client::client_pack_evidence::{
    verify_pack_relationship, PackApprovalScope, PackEvidence, PackEvidenceError, PackMutation,
    PackRelationshipEvidence, PackRelationshipTarget,
};
use crate::config_client::write_telemetry::WriteBackend;

/// A User transaction exposes reads and client-approved effects only.
pub struct VerifiedPackTxn<'txn, 'access> {
    pub(super) inner: &'txn ConfigApplyTxn<'access>,
}

#[derive(Debug, thiserror::Error)]
#[error("verified client transaction failed: {error}")]
pub struct VerifiedPackTransactionError<E> {
    pub error: E,
    pub unconfirmed: bool,
}

impl<E> TransactionFailure for VerifiedPackTransactionError<E>
where
    E: TransactionFailure,
{
    fn config_client_error(&self) -> Option<&ConfigClientError> {
        self.error.config_client_error()
    }
}

impl VerifiedPackTxn<'_, '_> {
    pub fn interpreter(&self) -> &ConfigApplyTxn<'_> {
        self.inner
    }

    /// Use the desired-state interpreter only while its effects require the
    /// client approver bound to this native transaction.
    pub fn approved_interpreter(&self) -> Result<&ConfigApplyTxn<'_>> {
        if !self.inner.has_pack_interpreter() {
            return Err(ConfigClientError::TransactionAuthorizationUnsupported);
        }
        Ok(self.inner)
    }
    pub async fn read(&self, document: &str) -> Result<Value> {
        self.read_with_variables(document, &serde_json::json!({}))
            .await
    }

    pub async fn read_with_variables(&self, document: &str, variables: &Value) -> Result<Value> {
        super::graphql::ensure_query_document(document)?;
        self.inner.execute_with_variables(document, variables).await
    }

    pub async fn apply(
        &self,
        scope: &PackApprovalScope,
        mutation: &PackMutation,
        evidence: PackEvidence,
    ) -> std::result::Result<Value, PackEvidenceError> {
        #[cfg(feature = "embedded-node")]
        {
            self.require_scope_node(scope)?;
            let actor = self.inner.actor_did().ok_or(PackEvidenceError::Mismatch)?;
            let graph = verify_pack_evidence(self.inner, actor, scope, mutation, evidence).await?;
            apply_pack_evidence(self.inner, mutation, graph).await
        }
        #[cfg(not(feature = "embedded-node"))]
        {
            let _ = (scope, mutation, evidence);
            Err(PackEvidenceError::Mismatch)
        }
    }

    /// Apply one User-approved relationship under the native User ACP check.
    pub async fn apply_relationship(
        &self,
        scope: &PackApprovalScope,
        expected: &crate::config_client::PackRelationship,
        evidence: PackRelationshipEvidence,
    ) -> std::result::Result<(), PackEvidenceError> {
        self.require_scope_node(scope)?;
        let actor = self
            .inner
            .actor_did()
            .ok_or(PackEvidenceError::Mismatch)?
            .to_owned();
        let scope = scope.clone();
        let relationship = nuclei::task::spawn_blocking(move || {
            verify_pack_relationship(&actor, &scope, evidence)
        })
        .join()
        .await
        .map_err(|error| PackEvidenceError::Join(error.to_string()))??;
        if &relationship != expected {
            return Err(PackEvidenceError::Mismatch);
        }
        if super::super::client_signed_agent::trusted_delete_schema(&relationship.collection)
            .is_none()
        {
            return Err(PackEvidenceError::UnsupportedCollection(
                relationship.collection.clone(),
            ));
        }
        let target = match &relationship.target {
            PackRelationshipTarget::Actor { did } => identity::Did::new(did)
                .map_err(ConfigClientError::RelationshipTargetIdentity)?
                .to_string(),
            PackRelationshipTarget::Resource { resource, doc_id } => {
                super::super::relationships::resource_target(resource, doc_id)?
            }
            PackRelationshipTarget::EntitySet {
                resource,
                doc_id,
                relation,
            } => super::super::relationships::entity_set_target(resource, doc_id, relation)?,
        };
        self.inner
            .change_document_relationship_unchecked(
                &relationship.collection,
                &relationship.doc_id,
                &relationship.relation,
                &target,
                relationship.delete,
            )
            .await?;
        Ok(())
    }

    fn require_scope_node(
        &self,
        scope: &PackApprovalScope,
    ) -> std::result::Result<(), PackEvidenceError> {
        #[cfg(feature = "embedded-node")]
        if let TxnBackend::Embedded { node, .. } = &self.inner.backend {
            if node.node_identity_did() == Some(scope.node_did.as_str()) {
                return Ok(());
            }
        }
        let _ = scope;
        Err(PackEvidenceError::Mismatch)
    }
}

struct VerifiedPackCallbackAdapter<T, E, F> {
    callback: F,
    committed: Option<T>,
    failed: Option<E>,
}

impl<T, E, F> VerifiedPackCallbackAdapter<T, E, F> {
    fn new(callback: F) -> Self {
        Self {
            callback,
            committed: None,
            failed: None,
        }
    }

    fn finish(
        self,
        result: Result<TransactionOutcome<()>, ErasedTransactionError>,
    ) -> Result<TransactionOutcome<T>, E>
    where
        E: From<ConfigClientError>,
    {
        match result {
            Ok(TransactionOutcome::Committed(())) => Ok(TransactionOutcome::Committed(
                self.committed
                    .expect("committed verified pack transaction stores callback output"),
            )),
            Ok(TransactionOutcome::ConflictObserved) => Ok(TransactionOutcome::ConflictObserved),
            Err(ErasedTransactionError::Access(error)) => Err(E::from(error)),
            Err(ErasedTransactionError::Callback) => Err(self
                .failed
                .expect("callback verified pack failure stores callback error")),
        }
    }
}

impl<'a, T, E, F> ErasedTxnCallback<'a> for VerifiedPackCallbackAdapter<T, E, F>
where
    T: Send + 'a,
    E: TransactionFailure + From<ConfigClientError> + Send + 'a,
    F: for<'txn> Fn(&'txn VerifiedPackTxn<'txn, 'a>) -> BoxFuture<'txn, Result<T, E>>
        + Send
        + Sync
        + 'a,
{
    fn call<'txn>(
        &'txn mut self,
        txn: &'txn ConfigApplyTxn<'a>,
    ) -> BoxFuture<'txn, Result<(), CallbackFailureInfo>> {
        Box::pin(async move {
            self.committed = None;
            self.failed = None;
            let verified = VerifiedPackTxn { inner: txn };
            match (self.callback)(&verified).await {
                Ok(value) => {
                    self.committed = Some(value);
                    Ok(())
                }
                Err(error) => {
                    let info = CallbackFailureInfo::from_error(&error);
                    self.failed = Some(error);
                    Err(info)
                }
            }
        })
    }
}

impl ConfigAccess {
    /// Run only verified client graphs under the selected non-Node actor.
    /// The unconfirmed flag reports native commit finality, not a client receipt.
    pub async fn transact_verified_pack<'a, T, E, F>(
        &'a self,
        operation: &'static str,
        callback: F,
    ) -> std::result::Result<T, VerifiedPackTransactionError<E>>
    where
        T: Send + 'a,
        E: TransactionFailure + From<ConfigClientError> + Send + 'a,
        F: for<'txn> Fn(&'txn VerifiedPackTxn<'txn, 'a>) -> BoxFuture<'txn, Result<T, E>>
            + Send
            + Sync
            + 'a,
    {
        self.transact_verified_pack_inner(operation, None, callback)
            .await
    }

    pub async fn transact_verified_pack_with_approver<'a, T, E, F>(
        &'a self,
        operation: &'static str,
        scope: PackApprovalScope,
        approver: Arc<dyn super::super::PackEffectApprover>,
        callback: F,
    ) -> std::result::Result<T, VerifiedPackTransactionError<E>>
    where
        T: Send + 'a,
        E: TransactionFailure + From<ConfigClientError> + Send + 'a,
        F: for<'txn> Fn(&'txn VerifiedPackTxn<'txn, 'a>) -> BoxFuture<'txn, Result<T, E>>
            + Send
            + Sync
            + 'a,
    {
        let approval = super::super::pack_effect::PackInterpreterApproval { scope, approver };
        self.transact_verified_pack_inner(operation, Some(Arc::new(approval)), callback)
            .await
    }

    fn verified_pack_starter(
        &self,
        approval: Option<Arc<super::super::pack_effect::PackInterpreterApproval>>,
    ) -> Result<(TransactionMode, TransactionStarter<'_>)> {
        #[cfg(feature = "embedded-node")]
        {
            let Self::Local(local) = self else {
                return Err(ConfigClientError::EmbeddedAccessRequired);
            };
            let Some(actor) = local.identity().cloned() else {
                return Err(ConfigClientError::RelationshipActorRequired);
            };
            if local.node().node_identity_did() == Some(actor.as_str()) {
                return Err(ConfigClientError::TransactionActorMismatch);
            }
            let mode = if approval.is_some() {
                TransactionMode::SingleAttempt
            } else {
                TransactionMode::ConflictRetry
            };
            let presented = match (local.presented_delegation(), local.client_endpoint()) {
                (Some(presented), _) => Some(presented),
                (None, Some(endpoint)) => endpoint.authorization()?.and_then(|authorization| {
                    crate::config_client::user_write::PresentedDelegation::of_authorization(
                        local.node(),
                        actor.as_str(),
                        &authorization,
                    )
                }),
                (None, None) => None,
            };
            Ok((
                mode,
                TransactionStarter::VerifiedPack {
                    node: local.node(),
                    actor,
                    proof: local.agent_proof.clone(),
                    approval,
                    presented,
                },
            ))
        }
        #[cfg(not(feature = "embedded-node"))]
        {
            let _ = approval;
            Err(ConfigClientError::EmbeddedAccessRequired)
        }
    }

    async fn transact_verified_pack_inner<'a, T, E, F>(
        &'a self,
        operation: &'static str,
        approval: Option<Arc<super::super::pack_effect::PackInterpreterApproval>>,
        callback: F,
    ) -> std::result::Result<T, VerifiedPackTransactionError<E>>
    where
        T: Send + 'a,
        E: TransactionFailure + From<ConfigClientError> + Send + 'a,
        F: for<'txn> Fn(&'txn VerifiedPackTxn<'txn, 'a>) -> BoxFuture<'txn, Result<T, E>>
            + Send
            + Sync
            + 'a,
    {
        let (mode, mut starter) = match self.verified_pack_starter(approval) {
            Ok(started) => started,
            Err(error) => {
                return Err(VerifiedPackTransactionError {
                    error: E::from(error),
                    unconfirmed: false,
                });
            }
        };
        let unconfirmed = Arc::new(AtomicBool::new(false));
        let mut adapter = VerifiedPackCallbackAdapter::new(callback);
        let result = transact_starter_erased(
            operation,
            WriteBackend::Embedded,
            mode,
            &mut starter,
            &mut adapter,
            Some(Arc::clone(&unconfirmed)),
        )
        .await;
        adapter
            .finish(result)
            .map(expect_committed)
            .map_err(|error| VerifiedPackTransactionError {
                error,
                unconfirmed: unconfirmed.load(Ordering::Acquire),
            })
    }
}
