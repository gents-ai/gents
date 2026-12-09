use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use defra_node::Node as EmbeddedNode;
use identity::Did;
use query::TransactionHandle;

use super::gate::mutation_write_gate;
use super::native::NativeOperationTracker;
#[cfg(test)]
use super::rollback::RollbackDropCleanupPause;
use super::rollback::{
    begin_embedded_owned, begin_http_owned, EmbeddedBegin, EmbeddedOwnerHandles, RollbackOnDrop,
};
use super::{ConfigClientError, GraphqlEndpoint, Result};
use crate::config_client::write_telemetry::WriteOperation;
use crate::config_client::AgentPublicationObserver;
use crate::config_client::ConfigRelationshipGrant;

pub(super) enum TxnBackend<'a> {
    Http {
        endpoint: &'a GraphqlEndpoint,
        id: String,
        client: net::http::Client,
    },
    Embedded {
        node: Arc<EmbeddedNode>,
        handle: TransactionHandle,
        identity: Option<Did>,
        agent_signer: Option<Box<crate::identity::ManagedAgentSigner>>,
        native_operations: Arc<NativeOperationTracker>,
    },
}

/// An open explicit transaction, handed to [`ConfigAccess::transact_write`] callbacks.
/// Raw begin/commit/discard transport lives in the crate-private `graphql`
/// submodule; external callers must use the owned entry points.
pub struct ConfigApplyTxn<'a> {
    pub(super) backend: TxnBackend<'a>,
    pub(super) rollback_on_drop: Option<RollbackOnDrop>,
    pub(super) affected_documents: AtomicU64,
    pub(super) operation: Option<&'static str>,
    pub(super) contends_with_request_siblings: AtomicBool,
    pub(super) client_signed_write_dispatched: AtomicBool,
    pub(super) relationship_fence_epoch: u64,
    pub(super) relationship_grant_seq: u64,
    pub(super) relationship_grants: Mutex<Vec<ConfigRelationshipGrant>>,
    pub(super) revoked_relationships:
        Mutex<Vec<crate::config_client::relationship_fence::StagedRevocation>>,
    pub(super) owed_deliveries: Mutex<Vec<gents_protocol::owed_delivery::OwedDeliveryRow>>,
    pub(super) rerun_notes: Vec<super::super::RerunNote>,
    pub(super) owner_staged_revocations: Mutex<super::OwnerStagedRevocations>,
    /// The runtime key's derivation proof this transaction's access carried.
    pub(super) agent_proof: Option<crate::identity::RuntimeAgentProof>,
    pub(super) client_authorization:
        Option<crate::config_client::client_authentication::ClientAuthorization>,
    /// The apply's owner authorized rerunning its callback after PLAN
    /// (`Identity.OwnerStaged.applyOverHttp`).
    pub(super) planned_replay_authorized: AtomicBool,
    pub(super) publication_observer: Option<Arc<dyn AgentPublicationObserver>>,
    pub(super) pack_approval: Option<Arc<super::super::pack_effect::PackInterpreterApproval>>,
    /// The node whose own loopback endpoint carries this HTTP transaction,
    /// when an embedded access routed its client-signed writes through it.
    pub(super) loopback_node: Option<Arc<EmbeddedNode>>,
    /// The Vera delegation of the direct request this embedded transaction
    /// serves for its User actor.
    pub(super) presented_delegation: Option<crate::config_client::user_write::PresentedDelegation>,
    /// The request-bound credentials a stored command carries for each
    /// document it creates for its User, by that document, once admitted.
    pub(super) stored_creates:
        Mutex<rapidhash::RapidHashMap<String, Arc<crate::config_client::user_write::StoredCreate>>>,
}

pub(super) struct RevocationCommitGuard {
    node: Arc<EmbeddedNode>,
    fence: Arc<crate::config_client::relationship_fence::RelationshipRevocationFence>,
    _gate: nuclei::sync::OwnedMutexGuard<()>,
    tx_begin_grant_seq: u64,
    staged: Vec<crate::config_client::relationship_fence::StagedRevocation>,
}

impl RevocationCommitGuard {
    pub(super) async fn committed(self) {
        self.fence
            .reconcile_committed_revocations(&self.node, self.tx_begin_grant_seq, self.staged)
            .await;
    }
}

pub(super) enum EmbeddedTransactionPurpose {
    Mutation,
    VerifiedClient,
    ExecutionRenewal(Arc<NativeOperationTracker>),
    ReadOnly,
}

impl<'a> ConfigApplyTxn<'a> {
    /// What lets the caller wait, once this transaction committed, for the
    /// access changes it owes (`Identity.OwedRegistration.dependentStep`).
    pub fn owed_access_ticket(&self) -> Result<crate::config_client::owed::OwedAccessTicket> {
        use crate::config_client::owed::OwedAccessTicket;
        match &self.backend {
            TxnBackend::Embedded {
                node,
                handle,
                identity,
                ..
            } => Ok(OwedAccessTicket::Embedded {
                node: node.clone(),
                handle: handle.clone(),
                actor: identity.as_ref().map(ToString::to_string),
            }),
            TxnBackend::Http { endpoint, id, .. } => match &self.loopback_node {
                Some(node) => Ok(OwedAccessTicket::Embedded {
                    node: node.clone(),
                    handle: id
                        .parse()
                        .map_err(|_| ConfigClientError::OwedAwaitTransaction)?,
                    actor: endpoint.principal_did().map(str::to_owned),
                }),
                None if !endpoint.reports_external_provider() => Ok(OwedAccessTicket::NothingOwed),
                None => Ok(OwedAccessTicket::Http {
                    endpoint: (*endpoint).clone(),
                    node_did: endpoint
                        .runtime_node_did()
                        .ok_or(ConfigClientError::OwedAwaitTransaction)?
                        .to_owned(),
                    transaction: id.clone(),
                }),
            },
        }
    }

    /// The node's handle of this embedded transaction, which names what it
    /// owes the document ACP provider once it commits.
    #[cfg(any(test, feature = "test-fixtures"))]
    #[doc(hidden)]
    pub fn embedded_handle_for_test(&self) -> Option<TransactionHandle> {
        match &self.backend {
            TxnBackend::Embedded { handle, .. } => Some(handle.clone()),
            TxnBackend::Http { .. } => None,
        }
    }

    pub(crate) fn local_node(&self) -> Option<&Arc<EmbeddedNode>> {
        match &self.backend {
            TxnBackend::Embedded { node, .. } => Some(node),
            TxnBackend::Http { .. } => self.loopback_node.as_ref(),
        }
    }

    pub(super) fn request_context(
        &self,
        actor: Option<identity::Did>,
    ) -> defra_core::RequestContext {
        crate::config_client::client_authentication::ClientAuthorization::request_context(
            self.client_authorization.as_ref(),
            actor,
        )
    }

    pub(super) fn with_client_authorization(
        mut self,
        authorization: Option<crate::config_client::client_authentication::ClientAuthorization>,
    ) -> Self {
        self.client_authorization = authorization;
        self
    }

    pub fn has_local_node(&self) -> bool {
        self.local_node().is_some()
    }

    pub fn extension<T>(&self) -> Option<Arc<T>>
    where
        T: std::any::Any + Send + Sync,
    {
        match (&self.backend, self.local_node()) {
            (_, Some(node)) => crate::node_extension::attached(node),
            (TxnBackend::Http { endpoint, .. }, None) => endpoint.extension::<T>(),
            (TxnBackend::Embedded { .. }, None) => None,
        }
    }

    /// An unbound local collection cannot hide individual rows through DAC.
    /// HTTP collection metadata and metadata failures do not prove completeness.
    pub fn collection_has_no_document_policy(&self, name: &str) -> bool {
        match &self.backend {
            TxnBackend::Embedded { node, .. } => node
                .get_collection(name)
                .ok()
                .flatten()
                .is_some_and(|collection| collection.policy.is_none()),
            TxnBackend::Http { .. } => false,
        }
    }

    pub fn managed_agent_signer(&self) -> Option<crate::identity::ManagedAgentSigner> {
        match &self.backend {
            TxnBackend::Embedded { agent_signer, .. } => agent_signer.as_deref().cloned(),
            TxnBackend::Http { .. } => None,
        }
    }
    /// The DID whose signing key the client of this transaction holds, when
    /// the transaction travels over an endpoint bound to that key. An embedded
    /// transaction holds no client key.
    pub fn client_held_signer_did(&self) -> Option<&str> {
        match &self.backend {
            TxnBackend::Http { endpoint, .. } => endpoint
                .held_client_signing_capability()
                .ok()
                .map(|capability| capability.did()),
            TxnBackend::Embedded { .. } => None,
        }
    }

    /// The explicitly selected transaction actor, never an implicit runtime DID.
    pub fn actor_did(&self) -> Option<&str> {
        match &self.backend {
            TxnBackend::Embedded { identity, .. } => identity.as_ref().map(identity::Did::as_str),
            TxnBackend::Http { endpoint, .. } => endpoint.principal_did.as_deref(),
        }
    }

    pub fn client_signed_configuration(&self) -> bool {
        self.pack_approval.is_some()
            || matches!(&self.backend, TxnBackend::Http { endpoint, .. } if endpoint.client_signed_agent_creates)
    }

    pub async fn pack_timestamp(&self, kind: &'static str) -> Result<String> {
        let value = if let Some(approval) = &self.pack_approval {
            approval.approver.next_timestamp(self, kind).await?
        } else if let TxnBackend::Http { endpoint, .. } = &self.backend {
            match &endpoint.pack_replay {
                Some(replay) => replay.0.next_timestamp(kind).await?,
                None => return Ok(super::super::mint_recreate_identity_timestamp()),
            }
        } else {
            return Ok(super::super::mint_recreate_identity_timestamp());
        };
        chrono::DateTime::parse_from_rfc3339(&value)
            .map_err(|_| ConfigClientError::ClientConfigurationUpdateInvalid)?;
        Ok(value)
    }

    /// Read through the currently approved hosted pack transaction.
    pub async fn pack_session_read(
        &self,
        document: &str,
        variables: &serde_json::Value,
    ) -> Result<serde_json::Value> {
        if self.pack_approval.is_none() {
            return Err(ConfigClientError::EmbeddedAccessRequired);
        }
        super::graphql::ensure_query_document(document)?;
        self.execute_with_variables(document, variables).await
    }

    /// Verify a local operation uses this transaction's configured runtime actor.
    pub fn validate_runtime_actor(&self, actor: &identity::Did) -> Result<()> {
        match &self.backend {
            TxnBackend::Embedded { node, identity, .. }
                if identity.as_ref() == Some(actor)
                    && node.node_identity_did() == Some(actor.as_str()) =>
            {
                Ok(())
            }
            _ => Err(ConfigClientError::TransactionActorMismatch),
        }
    }

    pub(super) fn embedded_poisoned(&self) -> bool {
        matches!(
            &self.backend,
            TxnBackend::Embedded { native_operations, .. } if native_operations.is_abandoned()
        )
    }

    pub(super) async fn begin_local_owned<'txn>(
        node: &Arc<EmbeddedNode>,
        identity: Option<Did>,
        operation: WriteOperation,
        cancellation_rollback_scheduled: Arc<AtomicBool>,
        purpose: EmbeddedTransactionPurpose,
    ) -> Result<ConfigApplyTxn<'txn>> {
        Self::begin_local_owned_with_signer(
            node,
            identity,
            None,
            operation,
            cancellation_rollback_scheduled,
            purpose,
        )
        .await
    }

    pub(super) async fn begin_local_owned_with_signer<'txn>(
        node: &Arc<EmbeddedNode>,
        identity: Option<Did>,
        agent_signer: Option<crate::identity::ManagedAgentSigner>,
        operation: WriteOperation,
        cancellation_rollback_scheduled: Arc<AtomicBool>,
        purpose: EmbeddedTransactionPurpose,
    ) -> Result<ConfigApplyTxn<'txn>> {
        let read_only = matches!(&purpose, EmbeddedTransactionPurpose::ReadOnly);
        super::gate::validate_managed_signer(node, identity.as_ref(), agent_signer.as_ref())?;
        if !read_only && !matches!(&purpose, EmbeddedTransactionPurpose::VerifiedClient) {
            super::gate::require_mutation_signer(node, identity.as_ref(), agent_signer.as_ref())?;
        }
        let native_gate = mutation_write_gate(node);
        let write_guard = match &purpose {
            EmbeddedTransactionPurpose::Mutation | EmbeddedTransactionPurpose::VerifiedClient => {
                Some(Arc::clone(&native_gate).acquire(operation).await?)
            }
            EmbeddedTransactionPurpose::ExecutionRenewal(_)
            | EmbeddedTransactionPurpose::ReadOnly => None,
        };
        let native_operations = match purpose {
            EmbeddedTransactionPurpose::ExecutionRenewal(native_operations) => native_operations,
            EmbeddedTransactionPurpose::Mutation
            | EmbeddedTransactionPurpose::VerifiedClient
            | EmbeddedTransactionPurpose::ReadOnly => Arc::new(NativeOperationTracker::default()),
        };
        let fence =
            crate::config_client::relationship_fence::RelationshipRevocationFence::for_node(node);
        let relationship_fence_epoch = fence.current_epoch();
        let relationship_grant_seq = fence.detached_grant_seq();
        let (rollback_on_drop, handle) = begin_embedded_owned(
            EmbeddedOwnerHandles {
                node: Arc::clone(node),
                native_gate,
                native_operations: Arc::clone(&native_operations),
                cancellation_rollback_scheduled,
            },
            EmbeddedBegin {
                read_only,
                operation,
                write_guard,
            },
            |_| std::future::ready(()),
        )
        .await?;
        Ok(ConfigApplyTxn {
            backend: TxnBackend::Embedded {
                node: Arc::clone(node),
                handle: handle.clone(),
                identity,
                agent_signer: agent_signer.map(Box::new),
                native_operations,
            },
            rollback_on_drop: Some(rollback_on_drop),
            affected_documents: AtomicU64::new(0),
            contends_with_request_siblings: AtomicBool::new(false),
            client_signed_write_dispatched: AtomicBool::new(false),
            relationship_fence_epoch,
            relationship_grant_seq,
            relationship_grants: Mutex::new(Vec::new()),
            revoked_relationships: Mutex::new(Vec::new()),
            owed_deliveries: Mutex::new(Vec::new()),
            rerun_notes: Vec::new(),
            owner_staged_revocations: Mutex::new(super::OwnerStagedRevocations::Send),
            agent_proof: None,
            client_authorization: None,
            planned_replay_authorized: AtomicBool::new(false),
            publication_observer: None,
            pack_approval: None,
            loopback_node: None,
            presented_delegation: None,
            stored_creates: Default::default(),
            operation: Some(operation.as_str()),
        })
    }

    #[cfg(test)]
    pub(crate) async fn begin_execution_renewal_for_test(
        node: &Arc<EmbeddedNode>,
    ) -> Result<ConfigApplyTxn<'static>> {
        Self::begin_local_owned(
            node,
            None,
            WriteOperation::new("test.execution_renewal")?,
            Arc::new(AtomicBool::new(false)),
            EmbeddedTransactionPurpose::ExecutionRenewal(Arc::new(
                NativeOperationTracker::default(),
            )),
        )
        .await
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    #[doc(hidden)]
    pub async fn begin_execution_renewal_for_test_with_signer(
        node: &Arc<EmbeddedNode>,
        identity: Did,
        signer: crate::identity::ManagedAgentSigner,
    ) -> Result<ConfigApplyTxn<'static>> {
        Self::begin_local_owned_with_signer(
            node,
            Some(identity),
            Some(signer),
            WriteOperation::new("test.execution_renewal")?,
            Arc::new(AtomicBool::new(false)),
            EmbeddedTransactionPurpose::ExecutionRenewal(Arc::new(
                NativeOperationTracker::default(),
            )),
        )
        .await
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    #[doc(hidden)]
    pub async fn begin_local(
        node: &Arc<EmbeddedNode>,
        identity: Option<Did>,
    ) -> Result<ConfigApplyTxn<'static>> {
        Self::begin_local_owned(
            node,
            identity,
            WriteOperation::new("test.begin_local")?,
            Arc::new(AtomicBool::new(false)),
            EmbeddedTransactionPurpose::Mutation,
        )
        .await
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    #[doc(hidden)]
    pub async fn begin_local_with_signer(
        node: &Arc<EmbeddedNode>,
        actor: Did,
        signer: crate::identity::ManagedAgentSigner,
    ) -> Result<ConfigApplyTxn<'static>> {
        Self::begin_local_owned_with_signer(
            node,
            Some(actor),
            Some(signer),
            WriteOperation::new("test.begin_local_with_signer")?,
            Arc::new(AtomicBool::new(false)),
            EmbeddedTransactionPurpose::Mutation,
        )
        .await
    }

    #[cfg(test)]
    pub(crate) fn pause_drop_rollback_for_test(&mut self, pause: Arc<RollbackDropCleanupPause>) {
        let rollback = self
            .rollback_on_drop
            .as_mut()
            .expect("new transaction owns its rollback guard");
        let RollbackOnDrop::Embedded {
            drop_cleanup_pause, ..
        } = rollback
        else {
            panic!("test cleanup pause requires an embedded transaction");
        };
        *drop_cleanup_pause = Some(pause);
    }

    pub(super) async fn begin_http(
        endpoint: &'a GraphqlEndpoint,
        cancellation_rollback_scheduled: Arc<AtomicBool>,
        read_only: bool,
    ) -> Result<Self> {
        if let Some(replay) = &endpoint.pack_replay {
            if read_only {
                return Err(ConfigClientError::ClientAgentTransportRequired);
            }
            let client = nuclei::task::spawn_blocking(|| {
                gents_protocol::graphql::http_client_builder()
                    .and_then(net::http::ClientBuilder::build)
                    .map_err(|source| ConfigClientError::HttpClientBuild(Box::new(source)))
            })
            .join()
            .await
            .map_err(|error| ConfigClientError::BeginTask(error.to_string()))??;
            let rollback_on_drop = RollbackOnDrop::PackReplay {
                runtime: crate::drop_cleanup::DropCleanup::for_endpoint(endpoint),
                replay: replay.clone(),
                armed: true,
            };
            cancellation_rollback_scheduled.store(true, std::sync::atomic::Ordering::Release);
            return Ok(Self {
                backend: TxnBackend::Http {
                    endpoint,
                    id: String::new(),
                    client,
                },
                rollback_on_drop: Some(rollback_on_drop),
                affected_documents: AtomicU64::new(0),
                contends_with_request_siblings: AtomicBool::new(false),
                client_signed_write_dispatched: AtomicBool::new(false),
                relationship_fence_epoch: 0,
                relationship_grant_seq: 0,
                relationship_grants: Mutex::new(Vec::new()),
                revoked_relationships: Mutex::new(Vec::new()),
                owed_deliveries: Mutex::new(Vec::new()),
                rerun_notes: Vec::new(),
                owner_staged_revocations: Mutex::new(super::OwnerStagedRevocations::Send),
                agent_proof: None,
                client_authorization: None,
                planned_replay_authorized: AtomicBool::new(false),
                publication_observer: None,
                pack_approval: None,
                loopback_node: None,
                presented_delegation: None,
                stored_creates: Default::default(),
                operation: None,
            });
        }
        let (done_tx, done_rx) = nuclei::sync::oneshot::channel();
        let begin_endpoint = endpoint.clone();
        nuclei::spawn(async move {
            let outcome =
                begin_http_owned(begin_endpoint, cancellation_rollback_scheduled, read_only).await;
            // If the caller dropped before receiving the handle, `send` drops
            // `RollbackOnDrop` immediately so the server-side transaction rolls back.
            let _ = done_tx.send(outcome);
        })
        .detach();
        let (client, id, relationship_fence_epoch, rollback_on_drop) =
            done_rx.await.map_err(|_| {
                ConfigClientError::BeginTask("transaction begin task did not complete".to_owned())
            })??;
        let txn = Self {
            backend: TxnBackend::Http {
                endpoint,
                id: id.clone(),
                client: client.clone(),
            },
            rollback_on_drop: Some(rollback_on_drop),
            affected_documents: AtomicU64::new(0),
            contends_with_request_siblings: AtomicBool::new(false),
            client_signed_write_dispatched: AtomicBool::new(false),
            relationship_fence_epoch,
            relationship_grant_seq: 0,
            relationship_grants: Mutex::new(Vec::new()),
            revoked_relationships: Mutex::new(Vec::new()),
            owed_deliveries: Mutex::new(Vec::new()),
            rerun_notes: Vec::new(),
            owner_staged_revocations: Mutex::new(super::OwnerStagedRevocations::Send),
            agent_proof: None,
            client_authorization: None,
            planned_replay_authorized: AtomicBool::new(false),
            publication_observer: None,
            pack_approval: None,
            loopback_node: None,
            presented_delegation: None,
            stored_creates: Default::default(),
            operation: None,
        };
        Ok(txn)
    }

    /// The notes earlier attempts of this transaction asked to be run again
    /// with ([`super::ConfigClientError::RerunRequested`]), oldest first.
    pub fn rerun_notes(&self) -> &[super::super::RerunNote] {
        &self.rerun_notes
    }

    pub fn affected_documents(&self) -> u64 {
        self.affected_documents.load(Ordering::Relaxed)
    }

    pub fn queue_relationship_grant(&self, grant: ConfigRelationshipGrant) -> Result<()> {
        if self.actor_did().is_none() {
            return Err(ConfigClientError::RelationshipActorRequired);
        }
        self.relationship_grants
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(grant);
        Ok(())
    }

    /// Records a delivery this transaction owes; the runtime publishes it after
    /// this transaction commits (Lean `Hooks.OwedDelivery.publish`).
    ///
    /// The record is node-owned while this transaction runs as its own actor.
    /// Every statement of an embedded transaction carries that one identity,
    /// and a runtime transaction cannot be opened inside it (a re-entrant
    /// embedded write is refused), so the record cannot share the owing commit:
    /// a process that stops between that commit and the publication loses it.
    pub fn owe_delivery(&self, row: gents_protocol::owed_delivery::OwedDeliveryRow) {
        self.owed_deliveries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(row);
    }

    pub(super) async fn publish_owed_deliveries(&self) {
        let rows = std::mem::take(
            &mut *self
                .owed_deliveries
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
        );
        if rows.is_empty() {
            return;
        }
        let node = match &self.backend {
            TxnBackend::Embedded { node, .. } => Some(node),
            TxnBackend::Http { .. } => None,
        };
        super::super::owed_delivery::publish_owed(node, rows).await;
    }

    pub(super) fn record_staged_revocation(
        &self,
        revocation: crate::config_client::relationship_fence::StagedRevocation,
    ) {
        self.revoked_relationships
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(revocation);
    }

    pub(super) async fn begin_revocation_commit(&self) -> Option<RevocationCommitGuard> {
        let staged = std::mem::take(
            &mut *self
                .revoked_relationships
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
        );
        if staged.is_empty() {
            return None;
        }
        let node = match &self.backend {
            TxnBackend::Embedded { node, .. } => Arc::clone(node),
            TxnBackend::Http { .. } => return None,
        };
        let fence =
            crate::config_client::relationship_fence::RelationshipRevocationFence::for_node(&node);
        let gate = fence.lock_gate().await;
        Some(RevocationCommitGuard {
            node,
            fence,
            _gate: gate,
            tx_begin_grant_seq: self.relationship_grant_seq,
            staged,
        })
    }

    pub(super) async fn complete_relationship_grants(&self) -> Result<()> {
        let grants = std::mem::take(
            &mut *self
                .relationship_grants
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
        );
        if grants.is_empty() {
            return Ok(());
        }
        let creator = self
            .actor_did()
            .ok_or(ConfigClientError::RelationshipActorRequired)?;
        let access = self.grant_access()?;
        if let Some(observer) = &self.publication_observer {
            for grant in &grants {
                observer.before_grant(grant).await.map_err(|error| {
                    ConfigClientError::ClientAgentPublicationUnconfirmed(Box::new(error))
                })?;
                let sent = match (grant, observer.host_credential(grant).await) {
                    (ConfigRelationshipGrant::Actor { doc_id, target, .. }, Some(credential)) => {
                        access.grant_host_bound(doc_id, target, &credential).await
                    }
                    _ => {
                        access
                            .complete_relationship_grants_since(
                                creator,
                                std::slice::from_ref(grant),
                                self.relationship_fence_epoch,
                            )
                            .await
                    }
                };
                if let Err(error) = sent {
                    return Err(ConfigClientError::ClientAgentPublicationUnconfirmed(
                        Box::new(error),
                    ));
                }
                if let Err(error) = observer.granted(grant).await {
                    return Err(ConfigClientError::ClientAgentPublicationUnconfirmed(
                        Box::new(error),
                    ));
                }
            }
            Ok(())
        } else {
            access
                .complete_relationship_grants_since(creator, &grants, self.relationship_fence_epoch)
                .await
        }
    }

    fn grant_access(&self) -> Result<super::ConfigAccess> {
        Ok(match &self.backend {
            TxnBackend::Http { endpoint, .. } => super::ConfigAccess::Graphql((*endpoint).clone()),
            TxnBackend::Embedded {
                node,
                identity: Some(actor),
                agent_signer,
                ..
            } => super::ConfigAccess::local_with_optional_agent_signer(
                Arc::clone(node),
                actor.clone(),
                agent_signer.as_deref().cloned(),
            )?,
            TxnBackend::Embedded { identity: None, .. } => {
                return Err(ConfigClientError::RelationshipActorRequired)
            }
        })
    }

    pub(super) async fn observe_before_commit(&self) -> Result<()> {
        #[cfg(any(test, feature = "test-fixtures"))]
        if let Some(name) = self.operation {
            use crate::test_support::paused_transaction::{observe, TransactionCheckpoint};
            observe(TransactionCheckpoint::Commit(name)).await;
        }
        if let Some(observer) = &self.publication_observer {
            let grants = self
                .relationship_grants
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if !grants.is_empty() {
                let creator = self
                    .actor_did()
                    .ok_or(ConfigClientError::RelationshipActorRequired)?;
                let access = self.grant_access()?;
                let mut host_credentials = Vec::new();
                for grant in &grants {
                    if let ConfigRelationshipGrant::Actor {
                        collection,
                        doc_id,
                        relation,
                        target,
                    } = grant
                    {
                        if collection == "Agent" && relation == "host" {
                            if let Some(credential) = access.host_credential(doc_id, target).await?
                            {
                                host_credentials.push((grant.clone(), credential));
                            }
                        }
                    }
                }
                observer
                    .before_commit(creator, &grants, &host_credentials)
                    .await?;
            }
        }
        Ok(())
    }

    pub(super) async fn observe_committed(&self) -> Result<()> {
        if self.has_relationship_grants() {
            if let Some(observer) = &self.publication_observer {
                observer.committed().await?;
            }
        }
        Ok(())
    }

    pub(super) async fn observe_commit_failed(&self, definitely_not_committed: bool) -> Result<()> {
        if self.has_relationship_grants() {
            if let Some(observer) = &self.publication_observer {
                observer.commit_failed(definitely_not_committed).await?;
            }
        }
        Ok(())
    }

    pub(super) fn unconfirmed_relationships(&self, source: ConfigClientError) -> ConfigClientError {
        ConfigClientError::UnconfirmedRelationships {
            creator: self
                .actor_did()
                .expect("queued grants require an actor")
                .to_owned(),
            pending: self
                .relationship_grants
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
            source: Box::new(source),
        }
    }

    pub(super) fn has_relationship_grants(&self) -> bool {
        !self
            .relationship_grants
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    }

    /// Marks this attempt as writing a key that every concurrent sibling of
    /// its request also writes: the background admission sequence, or the
    /// session activity each published tool terminal refreshes. A conflict
    /// then retries within the sibling budget, since such siblings conflict
    /// until one commits.
    pub fn contend_with_request_siblings(&self) {
        self.contends_with_request_siblings
            .store(true, Ordering::Relaxed);
    }
}
