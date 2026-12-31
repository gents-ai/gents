use crate::config_client::WriteRoute;
use std::future::Future;
#[cfg(feature = "embedded-node")]
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
#[cfg(feature = "embedded-node")]
use std::time::Duration;
use std::time::Instant;

#[cfg(feature = "embedded-node")]
use defra_node::Node as EmbeddedNode;
use futures::future::BoxFuture;
use serde_json::Value;
#[cfg(feature = "embedded-node")]
use tracing::{instrument::WithSubscriber, Instrument};

#[cfg(all(feature = "embedded-node", any(test, feature = "test-fixtures")))]
use super::fault_injection::SUCCESSFUL_MUTATION_FAULT;
#[cfg(feature = "embedded-node")]
use super::gate::{existing_mutation_write_gate, mutation_write_gate};
#[cfg(feature = "embedded-node")]
use super::native::native_operation_abandoned;
use super::telemetry::{
    auto_commit_telemetry, finish_auto_commit, AttemptReport, AttemptTelemetry,
    AttemptTelemetryState,
};
#[cfg(feature = "embedded-node")]
use super::telemetry::{AutoCommitCallerObservation, AutoCommitNativeCompletion};
use super::{graphql, retry, ConfigAccess, ConfigClientError, ReceiptWriteError, Result};
#[cfg(feature = "embedded-node")]
use super::{LocalConfigAccess, EMBEDDED_TRANSACTION_STORAGE_STEP_TIMEOUT};
#[cfg(feature = "embedded-node")]
use crate::config_client::write_telemetry::record_slow_native_phase;
use crate::config_client::write_telemetry::{
    ConflictSource, ReceiptRecovery, RetryOwner, RollbackStatus, WriteAttemptOrdinal, WriteBackend,
    WriteMode, WriteOperation, WriteOutcome,
};

type ReceiptCheck<'r> = dyn Fn() -> BoxFuture<'r, Result<bool, Box<dyn std::error::Error + Send + Sync>>>
    + Send
    + Sync
    + 'r;

#[inline(never)]
async fn receipt_with_retry<'r>(
    receipt: &'r ReceiptCheck<'r>,
) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
    for retry_index in 0..=retry::RECEIPT_WRITE_MAX_RETRIES {
        match receipt().await {
            Ok(present) => return Ok(present),
            Err(error)
                if retry::is_retryable_ambiguous_write(error.as_ref())
                    && retry_index < retry::RECEIPT_WRITE_MAX_RETRIES =>
            {
                nuclei::time::sleep(retry::receipt_write_backoff(retry_index)).await;
            }
            Err(error) => return Err(error),
        }
    }
    unreachable!("bounded receipt loop returns on its final attempt")
}

/// Whether a read is one a decision is taken on (`DecisionRead`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReadAccess {
    /// A row whose access check had no answer is left out.
    Partial,
    /// A row whose access check had no answer fails the read.
    Strict,
}

impl ReadAccess {
    #[cfg(feature = "embedded-node")]
    fn context(self, context: defra_core::RequestContext) -> defra_core::RequestContext {
        match self {
            Self::Partial => context,
            Self::Strict => context.with_strict_access_reads(),
        }
    }
}

impl ConfigAccess {
    #[cfg(feature = "embedded-node")]
    pub(crate) fn claimed_for_node(node: &EmbeddedNode) -> Option<Self> {
        let gate = existing_mutation_write_gate(node)?;
        let claim = gate.store_claim()?;
        Some(Self::Local(Box::new(LocalConfigAccess {
            node: Arc::clone(&claim.node),
            gate,
            identity: None,
            agent_signer: None,
            client_signed_writes: false,
            client_endpoint: None,
            agent_proof: None,
            client_authorization: None,
            presented_delegation: None,
        })))
    }

    /// Restricted to isolated offline migration nodes (unclaimed by any live runtime gate).
    #[cfg(feature = "embedded-node")]
    pub(crate) async fn read_local_as_nac_owner(
        node: &EmbeddedNode,
        nac_owner: &identity::Did,
        document: &str,
        operation: &str,
    ) -> Result<Value> {
        Self::read_local_as_nac_owner_with_variables(node, nac_owner, document, None, operation)
            .await
    }

    /// Restricted to isolated offline migration nodes (unclaimed by any live runtime gate).
    #[cfg(feature = "embedded-node")]
    pub(crate) async fn read_local_as_nac_owner_with_variables(
        node: &EmbeddedNode,
        nac_owner: &identity::Did,
        document: &str,
        variables: Option<&Value>,
        operation: &str,
    ) -> Result<Value> {
        if Self::claimed_for_node(node).is_some() {
            return Err(ConfigClientError::TransactionActorMismatch);
        }
        graphql::ensure_query_document(document)?;
        let actual_owner = node.nac_manager().owner().await;
        if actual_owner.as_ref() != Some(nac_owner) {
            return Err(ConfigClientError::TransactionActorMismatch);
        }
        let context = defra_core::RequestContext::default()
            .with_identity(Some(nac_owner.to_string()))
            .with_dac_bypass(true);
        let mut request = query::QueryRequest::new(document)
            .with_identity(Some(nac_owner.clone()))
            .with_context(context);
        if let Some(vars) = variables {
            request = request.with_variables(vars.clone());
        }
        let response = node.execute_request(request).await;
        crate::graphql::ensure_no_errors(&response, operation)?;
        Ok(serde_json::json!({ "data": response.data }))
    }

    /// Restricted to isolated offline Local-ACP staged migration nodes via capability token.
    #[cfg(feature = "http-server")]
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn execute_staged_migration_write_as_actor(
        _cap: crate::local::store_migration::replay::StagedMigrationWriteCap,
        node: &EmbeddedNode,
        nac_owner: &identity::Did,
        actor: &identity::Did,
        document: &str,
        variables: &Value,
        operation: &str,
    ) -> Result<Value> {
        if Self::claimed_for_node(node).is_some() {
            return Err(ConfigClientError::TransactionActorMismatch);
        }
        if crate::local::document_acp::provider_of(node)
            != crate::local::document_acp::DocumentAcp::Local
        {
            return Err(ConfigClientError::TransactionActorMismatch);
        }
        graphql::ensure_mutation_document(document)?;
        let actual_owner = node.nac_manager().owner().await;
        if actual_owner.as_ref() != Some(nac_owner) {
            return Err(ConfigClientError::TransactionActorMismatch);
        }
        let context = defra_core::RequestContext::default()
            .with_identity(Some(actor.to_string()))
            .with_dac_bypass_denied();
        let request = query::QueryRequest::new(document)
            .with_identity(Some(actor.clone()))
            .with_context(context)
            .with_variables(variables.clone());
        let response = node.execute_request(request).await;
        crate::graphql::ensure_no_errors(&response, operation)?;
        Ok(serde_json::json!({ "data": response.data }))
    }

    #[cfg(feature = "embedded-node")]
    pub(crate) async fn read_local_response_owned(
        local: &LocalConfigAccess,
        document: &str,
        variables: Option<&Value>,
        operation: &str,
        access: ReadAccess,
    ) -> Result<defra_node::QueryResponse> {
        graphql::ensure_query_document(document)?;
        Self::read_local_response_owned_validated(local, document, variables, operation, access)
            .await
    }

    #[cfg(feature = "embedded-node")]
    async fn read_local_response_owned_validated(
        local: &LocalConfigAccess,
        document: &str,
        variables: Option<&Value>,
        operation: &str,
        access: ReadAccess,
    ) -> Result<defra_node::QueryResponse> {
        #[cfg(any(test, feature = "test-fixtures"))]
        if let Some(reached) = SUCCESSFUL_MUTATION_FAULT
            .try_with(|fault| {
                fault
                    .read_pause
                    .as_ref()
                    .filter(|(marker, _)| document.contains(marker))
                    .map(|(_, reached)| Arc::clone(reached))
            })
            .ok()
            .flatten()
        {
            reached.notify_one();
            std::future::pending::<()>().await;
        }
        let document = document.to_owned();
        let variables = variables.cloned();
        let operation = operation.to_owned();
        let context = access.context(local.request_context());
        let managed_agent = local.agent_signer().is_some();
        local
            .run_owned(move |node| async move {
                Self::execute_local_read(
                    &node,
                    &document,
                    variables,
                    &operation,
                    context,
                    managed_agent,
                )
                .await
            })
            .await
    }

    #[cfg(feature = "embedded-node")]
    pub(crate) async fn read_local_response(
        node: &EmbeddedNode,
        document: &str,
        operation: &str,
        access: ReadAccess,
    ) -> Result<defra_node::QueryResponse> {
        Self::read_local_response_with_variables(node, document, None, operation, access).await
    }

    #[cfg(feature = "embedded-node")]
    pub(crate) async fn read_local_response_with_variables(
        node: &EmbeddedNode,
        document: &str,
        variables: Option<&Value>,
        operation: &str,
        access: ReadAccess,
    ) -> Result<defra_node::QueryResponse> {
        graphql::ensure_query_document(document)?;
        if let Some(Self::Local(local)) = Self::claimed_for_node(node) {
            return Self::read_local_response_owned_validated(
                &local, document, variables, operation, access,
            )
            .await;
        }
        #[cfg(any(test, feature = "test-fixtures"))]
        if let Some(reached) = SUCCESSFUL_MUTATION_FAULT
            .try_with(|fault| {
                fault
                    .read_pause
                    .as_ref()
                    .filter(|(marker, _)| document.contains(marker))
                    .map(|(_, reached)| Arc::clone(reached))
            })
            .ok()
            .flatten()
        {
            reached.notify_one();
            std::future::pending::<()>().await;
        }
        Self::execute_local_read(
            node,
            document,
            variables.cloned(),
            operation,
            access.context(defra_core::RequestContext::default().with_bearer(None, None)),
            false,
        )
        .await
    }

    #[cfg(feature = "embedded-node")]
    #[inline(never)]
    pub(super) fn execute_local_read<'a>(
        node: &'a EmbeddedNode,
        document: &'a str,
        variables: Option<Value>,
        operation: &'a str,
        context: defra_core::RequestContext,
        managed_agent: bool,
    ) -> BoxFuture<'a, Result<defra_node::QueryResponse>> {
        Box::pin(async move {
            let started = Instant::now();
            let actor = context
                .identity()
                .map(identity::Did::new)
                .transpose()
                .map_err(ConfigClientError::RelationshipTargetIdentity)?;
            let mut request = query::QueryRequest::new(document)
                .with_identity(actor.clone())
                .with_context(context.clone());
            if let Some(variables) = variables {
                request = request.with_variables(variables);
            }
            if managed_agent {
                request = crate::identity::ManagedAgentSigner::deny_dac_bypass(request);
            }
            let (acp_timer, acp_collection) =
                crate::acp_telemetry::AcpOpTimer::start_graphql(&request.query);
            let acp_collection = acp_collection.to_owned();
            let mut response = node.execute_request(request).await;
            if let (false, Some(data)) = (response.has_errors(), response.data.as_mut()) {
                let sessions = |variables| async move {
                    let mut request = query::QueryRequest::new(crate::filed_session::SESSIONS)
                        .with_identity(actor)
                        .with_context(context)
                        .with_variables(variables);
                    if managed_agent {
                        request = crate::identity::ManagedAgentSigner::deny_dac_bypass(request);
                    }
                    let answer = node.execute_request(request).await;
                    if answer.has_errors() {
                        Err(answer.errors)
                    } else {
                        Ok(answer.data)
                    }
                };
                if let Err(errors) = crate::filed_session::attach(document, data, sessions).await {
                    response.errors = errors;
                }
            }
            acp_timer.finish_for_node(node, &acp_collection, "", !response.has_errors());
            let elapsed = started.elapsed();
            crate::database_timing::DatabaseTiming::record_for_node(node, elapsed);
            let slow = elapsed > Duration::from_secs(1);
            if slow || tracing::enabled!(target: super::TRACING_TARGET, tracing::Level::DEBUG) {
                let derived;
                let label = if operation.is_empty() {
                    derived = crate::acp_telemetry::graphql_operation_label(document);
                    derived.as_str()
                } else {
                    operation
                };
                if slow {
                    tracing::warn!(
                        target: super::TRACING_TARGET,
                        operation = label,
                        elapsed_ms = elapsed.as_millis() as u64,
                        "DefraDB GraphQL completed"
                    );
                } else {
                    tracing::debug!(
                        target: super::TRACING_TARGET,
                        operation = label,
                        elapsed_ms = elapsed.as_millis() as u64,
                        "DefraDB GraphQL completed"
                    );
                }
            }
            Ok(response)
        })
    }

    pub async fn write(&self, operation: &'static str, mutation: &str) -> Result<Value> {
        self.write_document(operation, mutation, None).await
    }

    /// [`Self::write`] with GraphQL variables for the mutation.
    pub async fn write_with_variables(
        &self,
        operation: &'static str,
        mutation: &str,
        variables: &Value,
    ) -> Result<Value> {
        self.write_document(operation, mutation, Some(variables))
            .await
    }

    /// Execute a rendered write and return its envelope.
    pub async fn write_rendered(
        &self,
        operation: &'static str,
        rendered: &gents_protocol::document_query::Rendered,
    ) -> Result<Value> {
        self.write_document(operation, &rendered.document, Some(&rendered.variables))
            .await
    }

    async fn write_document(
        &self,
        operation: &'static str,
        mutation: &str,
        variables: Option<&Value>,
    ) -> Result<Value> {
        graphql::ensure_mutation_document(mutation)?;
        #[cfg(any(test, feature = "test-fixtures"))]
        super::change_fault::before_auto_commit_for_test(operation)?;
        let operation = WriteOperation::new(operation)?;
        match self.write_route() {
            WriteRoute::Http(endpoint) => {
                let telemetry = auto_commit_telemetry(operation, WriteBackend::Http)?;
                let result = graphql::auto_commit(endpoint, mutation, variables).await;
                finish_auto_commit(&telemetry, result, graphql::affected_documents)
            }
            #[cfg(feature = "embedded-node")]
            WriteRoute::Local(local) => {
                local.require_mutation_signer()?;
                let telemetry = Arc::new(auto_commit_telemetry(operation, WriteBackend::Embedded)?);
                let response = Self::execute_local_mutation(
                    local.node(),
                    operation,
                    mutation,
                    variables.cloned(),
                    telemetry,
                    local.request_context(),
                    local.agent_signer.clone(),
                )
                .await?;
                Ok(crate::graphql::into_data_envelope(response.data))
            }
        }
    }

    /// Committed stable-id HTTP mutation with bounded ambiguous-result recovery:
    /// each mutation is posted exactly once; a retryable response or transport
    /// failure is ambiguous, so the owner checks the caller's stable receipt
    /// before it may repost, and replays only after a successful receipt read
    /// confirms absence. Embedded access uses [`Self::write`].
    pub async fn write_with_receipt<F, Fut, E>(
        &self,
        operation: &'static str,
        mutation: &str,
        receipt: F,
    ) -> Result<(), ReceiptWriteError>
    where
        F: Fn() -> Fut + Send + Sync,
        Fut: Future<Output = Result<bool, E>> + Send,
        E: Into<Box<dyn std::error::Error + Send + Sync>>,
    {
        let check = || -> BoxFuture<'_, Result<bool, Box<dyn std::error::Error + Send + Sync>>> {
            let future = receipt();
            Box::pin(async move { future.await.map_err(Into::into) })
        };
        self.write_with_receipt_erased(operation, mutation, &check)
            .await
    }

    #[inline(never)]
    async fn write_with_receipt_erased<'r>(
        &self,
        operation: &'static str,
        mutation: &str,
        receipt: &'r ReceiptCheck<'r>,
    ) -> Result<(), ReceiptWriteError> {
        graphql::ensure_mutation_document(mutation)?;
        #[cfg(feature = "embedded-node")]
        let Self::Graphql(endpoint) = self
        else {
            self.write(operation, mutation).await?;
            return Ok(());
        };
        #[cfg(not(feature = "embedded-node"))]
        let Self::Graphql(endpoint) = self;
        let operation = WriteOperation::new(operation).map_err(ConfigClientError::from)?;
        let max_attempts = retry::RECEIPT_WRITE_MAX_RETRIES + 1;

        for attempt in 1..=max_attempts {
            let telemetry = AttemptTelemetry {
                operation,
                backend: WriteBackend::Http,
                mode: WriteMode::AutoCommit,
                retry_owner: RetryOwner::GentsReceipt,
                ordinal: WriteAttemptOrdinal::new(attempt, max_attempts)
                    .map_err(ConfigClientError::from)?,
                started: Instant::now(),
                state: StdMutex::new(AttemptTelemetryState::default()),
                cancelled_rollback: RollbackStatus::NotNeeded,
                cancellation_rollback_scheduled: None,
                dispatch: tracing::dispatcher::get_default(Clone::clone),
            };
            let error = match graphql::auto_commit(endpoint, mutation, None).await {
                Ok(response) => {
                    telemetry.record(AttemptReport {
                        outcome: WriteOutcome::Committed,
                        conflict_source: ConflictSource::None,
                        backoff: None,
                        affected_documents: Some(graphql::affected_documents(&response)),
                        rollback: RollbackStatus::NotNeeded,
                    });
                    return Ok(());
                }
                Err(error) if retry::is_retryable_ambiguous_write(&error) => error,
                Err(error) => {
                    telemetry.record(AttemptReport {
                        outcome: WriteOutcome::Failed,
                        conflict_source: ConflictSource::None,
                        backoff: None,
                        affected_documents: Some(0),
                        rollback: RollbackStatus::NotNeeded,
                    });
                    return Err(error.into());
                }
            };

            let receipt_status = receipt_with_retry(receipt).await;
            match receipt_status {
                Ok(true) => {
                    telemetry.record_with_receipt(
                        AttemptReport {
                            outcome: WriteOutcome::Recovered,
                            conflict_source: ConflictSource::None,
                            backoff: None,
                            affected_documents: None,
                            rollback: RollbackStatus::NotNeeded,
                        },
                        ReceiptRecovery::StableIdConfirmed,
                    );
                    return Ok(());
                }
                Ok(false) if attempt < max_attempts => {
                    let backoff = retry::receipt_write_backoff(attempt - 1);
                    telemetry.record_with_receipt(
                        AttemptReport {
                            outcome: WriteOutcome::Retrying,
                            conflict_source: ConflictSource::None,
                            backoff: Some(backoff),
                            affected_documents: Some(0),
                            rollback: RollbackStatus::NotNeeded,
                        },
                        ReceiptRecovery::StableIdAbsent,
                    );
                    nuclei::time::sleep(backoff).await;
                }
                Ok(false) => {
                    telemetry.record_with_receipt(
                        AttemptReport {
                            outcome: WriteOutcome::Failed,
                            conflict_source: ConflictSource::None,
                            backoff: None,
                            affected_documents: Some(0),
                            rollback: RollbackStatus::NotNeeded,
                        },
                        ReceiptRecovery::StableIdAbsent,
                    );
                    return Err(error.into());
                }
                Err(receipt_error) => {
                    telemetry.record_with_receipt(
                        AttemptReport {
                            outcome: WriteOutcome::Failed,
                            conflict_source: ConflictSource::None,
                            backoff: None,
                            affected_documents: Some(0),
                            rollback: RollbackStatus::NotNeeded,
                        },
                        ReceiptRecovery::StableIdReadFailed,
                    );
                    return Err(ReceiptWriteError::Receipt(receipt_error));
                }
            }
        }
        unreachable!("bounded receipt write loop returns on its final attempt")
    }

    #[cfg(feature = "embedded-node")]
    pub async fn write_local(
        node: &Arc<EmbeddedNode>,
        operation: &'static str,
        mutation: &str,
    ) -> Result<Value> {
        graphql::ensure_mutation_document(mutation)?;
        let operation = WriteOperation::new(operation)?;
        let telemetry = Arc::new(auto_commit_telemetry(operation, WriteBackend::Embedded)?);
        let response = Self::execute_local_mutation(
            node,
            operation,
            mutation,
            None,
            telemetry,
            defra_core::RequestContext::default().with_bearer(None, None),
            None,
        )
        .await?;
        Ok(crate::graphql::into_data_envelope(response.data))
    }

    /// [`Self::write_local`] for a rendered write.
    #[cfg(feature = "embedded-node")]
    pub async fn write_local_rendered(
        node: &Arc<EmbeddedNode>,
        operation: &'static str,
        rendered: &gents_protocol::document_query::Rendered,
    ) -> Result<Value> {
        graphql::ensure_mutation_document(&rendered.document)?;
        let operation = WriteOperation::new(operation)?;
        let telemetry = Arc::new(auto_commit_telemetry(operation, WriteBackend::Embedded)?);
        let response = Self::execute_local_mutation(
            node,
            operation,
            &rendered.document,
            Some(rendered.variables.clone()),
            telemetry,
            defra_core::RequestContext::default().with_bearer(None, None),
            None,
        )
        .await?;
        Ok(crate::graphql::into_data_envelope(response.data))
    }

    #[cfg(feature = "embedded-node")]
    pub async fn write_local_response(
        node: &Arc<EmbeddedNode>,
        operation: &'static str,
        mutation: &str,
    ) -> Result<defra_node::QueryResponse> {
        graphql::ensure_mutation_document(mutation)?;
        let operation = WriteOperation::new(operation)?;
        let telemetry = Arc::new(auto_commit_telemetry(operation, WriteBackend::Embedded)?);
        Self::execute_local_mutation(
            node,
            operation,
            mutation,
            None,
            telemetry,
            defra_core::RequestContext::default().with_bearer(None, None),
            None,
        )
        .await
    }

    #[cfg(feature = "embedded-node")]
    async fn execute_local_mutation(
        node: &Arc<EmbeddedNode>,
        operation: WriteOperation,
        mutation: &str,
        variables: Option<Value>,
        telemetry: Arc<AttemptTelemetry>,
        context: defra_core::RequestContext,
        signer: Option<crate::identity::ManagedAgentSigner>,
    ) -> Result<defra_node::QueryResponse> {
        let actor = context
            .identity()
            .map(identity::Did::new)
            .transpose()
            .map_err(ConfigClientError::RelationshipTargetIdentity)?;
        let write_guard = match mutation_write_gate(node).acquire(operation).await {
            Ok(guard) => guard,
            Err(error) => {
                telemetry.record(AttemptReport {
                    outcome: WriteOutcome::Failed,
                    conflict_source: ConflictSource::None,
                    backoff: None,
                    affected_documents: Some(0),
                    rollback: RollbackStatus::NotNeeded,
                });
                return Err(error);
            }
        };
        let mut caller_observation = AutoCommitCallerObservation {
            telemetry: Arc::clone(&telemetry),
            completed: false,
        };
        let (send, receive) = nuclei::sync::oneshot::channel();
        let node = Arc::clone(node);
        let mutation = mutation.to_owned();
        let dispatcher = tracing::dispatcher::get_default(Clone::clone);
        let span = tracing::Span::current();
        #[cfg(any(test, feature = "test-fixtures"))]
        let native_pause = SUCCESSFUL_MUTATION_FAULT
            .try_with(|fault| fault.native_pause.clone())
            .ok()
            .flatten();
        nuclei::spawn(
            async move {
                let mut native_completion = AutoCommitNativeCompletion {
                    telemetry: Arc::clone(&telemetry),
                    started: false,
                    completed: false,
                };
                #[cfg(any(test, feature = "test-fixtures"))]
                if let Some(pause) = native_pause {
                    pause.reached.notify_one();
                    pause.release.notified().await;
                }
                let started = Instant::now();
                native_completion.started = true;
                let mut request = query::QueryRequest::new(&mutation)
                    .with_identity(actor)
                    .with_context(context.with_dac_bypass_denied());
                if let Some(variables) = variables {
                    request = request.with_variables(variables);
                }
                let (acp_timer, acp_collection) =
                    crate::acp_telemetry::AcpOpTimer::start_graphql(&mutation);
                let result = match signer {
                    Some(signer) => node.execute_request(signer.attach(request)).await,
                    None => node.execute_request(request).await,
                };
                acp_timer.finish_for_node(&node, acp_collection, "", !result.has_errors());
                let elapsed = started.elapsed();
                crate::database_timing::DatabaseTiming::record_for_node(&node, elapsed);
                record_slow_native_phase(Some(operation.as_str()), "auto-commit", elapsed);
                let successful = !result.has_errors();
                let affected = if successful {
                    Some(crate::graphql::mutation_affected_documents(&result) as u64)
                } else {
                    Some(0)
                };
                telemetry.record(AttemptReport {
                    outcome: if successful {
                        WriteOutcome::Committed
                    } else {
                        WriteOutcome::Failed
                    },
                    conflict_source: ConflictSource::None,
                    backoff: None,
                    affected_documents: affected,
                    rollback: RollbackStatus::NotNeeded,
                });
                native_completion.completed = true;
                let result = crate::graphql::ensure_no_errors(&result, operation.as_str())
                    .map(|()| result)
                    .map_err(ConfigClientError::from);
                drop(write_guard);
                let _ = send.send(result);
            }
            .with_subscriber(dispatcher)
            .instrument(span),
        )
        .detach();
        let result = nuclei::time::timeout(EMBEDDED_TRANSACTION_STORAGE_STEP_TIMEOUT, receive)
            .await
            .map_err(|_| native_operation_abandoned(ConfigClientError::AutoCommitCallerTimeout))?;
        caller_observation.complete();
        result.map_err(|_| native_operation_abandoned(ConfigClientError::AutoCommitTaskEnded))?
    }
}
