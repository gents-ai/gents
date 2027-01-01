use std::sync::Arc;

use query::txn::{txn_job, TransactionRegistry};

use super::{
    apply_txn::TxnBackend, execute::native_observation_error, native::execute_owned_native,
    ConfigApplyTxn, ConfigClientError, Result,
};
use crate::node_scope::ContextCalls as _;

impl ConfigApplyTxn<'_> {
    /// Whether this transaction's document ACP supports transaction-bound
    /// relationship queries (`Local` Zanzibar). Remote providers (`Vera`) decide
    /// permissions against their own verified state instead.
    pub(crate) fn acp_supports_transactions(&self) -> bool {
        match &self.backend {
            TxnBackend::Embedded { node, .. } => node.document_acp().supports_transactions(),
            TxnBackend::Http { .. } => false,
        }
    }

    /// Whether the node's remote document ACP outbox still holds any unsettled
    /// registration or relationship change.
    pub(crate) async fn has_unsettled_acp_changes(&self) -> Result<bool> {
        let TxnBackend::Embedded {
            node,
            native_operations,
            ..
        } = &self.backend
        else {
            return Err(ConfigClientError::TransactionAuthorizationUnsupported);
        };
        let node = Arc::clone(node);
        execute_owned_native(
            async move {
                let count = node
                    .owed_acp_count()
                    .await
                    .map_err(native_observation_error)?;
                Ok(count.retryable_registrations
                    + count.parked_registrations
                    + count.retryable_changes
                    + count.parked_changes
                    > 0)
            },
            Arc::clone(native_operations),
            self.operation,
        )
        .await?
    }

    /// Whether `subject` holds the named document policy permission `permission`
    /// on `(collection, doc_id)` according to the node's document ACP provider.
    pub(crate) async fn check_named_permission(
        &self,
        subject: &identity::Did,
        permission: &str,
        collection: &str,
        doc_id: &str,
    ) -> Result<bool> {
        let TxnBackend::Embedded {
            node,
            native_operations,
            ..
        } = &self.backend
        else {
            return Err(ConfigClientError::TransactionAuthorizationUnsupported);
        };
        let policy = node
            .get_collection(collection)?
            .and_then(|schema| schema.policy)
            .ok_or(ConfigClientError::PermissionObservationMissing)?;
        let node = Arc::clone(node);
        let subject = subject.clone();
        let permission = permission.to_owned();
        let doc = doc_id.to_owned();
        execute_owned_native(
            async move {
                let provider = node.document_acp();
                crate::node_scope::on_pool(&node, move || async move {
                    provider
                        .check_named_permission(
                            &subject,
                            &permission,
                            &policy.id,
                            &policy.resource_name,
                            &doc,
                        )
                        .await
                })
                .await
                .and_then(|ok| ok.map_err(defra_node::Error::from))
                .map_err(native_observation_error)
            },
            Arc::clone(native_operations),
            self.operation,
        )
        .await?
    }

    /// The manager's view of a document in this transaction. The standalone
    /// relationship listing has its own snapshot and omits native ownership.
    pub(crate) async fn managed_relations(
        &self,
        manager: &identity::Did,
        collection: &str,
        doc_id: &str,
    ) -> Result<(identity::Did, Vec<acp::DocumentRelationship>)> {
        let TxnBackend::Embedded {
            node,
            handle,
            native_operations,
            ..
        } = &self.backend
        else {
            return Err(ConfigClientError::TransactionAuthorizationUnsupported);
        };
        // The embedded transaction belongs to the node. ACP checks the explicit manager.
        let context = defra_core::RequestContext::default()
            .with_identity(node.node_identity_did().map(str::to_owned));
        let node = Arc::clone(node);
        let handle = handle.clone();
        let manager = manager.clone();
        let collection = collection.to_owned();
        let doc_id = doc_id.to_owned();
        execute_owned_native(
            async move {
                let provider = node.document_acp();
                let job = txn_job(move |turn| {
                    Box::pin(async move {
                        let txn = turn.context()?;
                        let acp = txn
                            .doc_fetcher()
                            .transaction_acp(provider)
                            .await?
                            .ok_or(ConfigClientError::TransactionAuthorizationUnsupported)?;
                        let schema = txn
                            .collection_provider()
                            .ok_or(ConfigClientError::TransactionAuthorizationUnsupported)?
                            .get_collection(&collection)
                            .await?
                            .ok_or(ConfigClientError::PermissionObservationMissing)?;
                        let policy = schema
                            .policy
                            .as_ref()
                            .ok_or(ConfigClientError::PermissionObservationMissing)?;
                        let relations = acp
                            .list_relationships(
                                &manager,
                                &policy.id,
                                &policy.resource_name,
                                &doc_id,
                            )
                            .await
                            .map_err(defra_node::Error::from)?;
                        let owner = acp
                            .get_doc_owner(&policy.id, &policy.resource_name, &doc_id)
                            .await
                            .map_err(defra_node::Error::from)?
                            .ok_or(ConfigClientError::PermissionObservationMissing)?;
                        Ok::<_, ConfigClientError>((owner, relations))
                    })
                });
                node.txn_registry()
                    .run_as(&context, &handle, None, job)
                    .await
            },
            Arc::clone(native_operations),
            self.operation,
        )
        .await?
        .map_err(|err| native_observation_error(err.into()))?
    }

    /// Whether `subject_did` holds native NAC administration or policy-delegation
    /// permissions (`NacRelationAdd`, `NacRelationDelete`, `DacPolicyAdd`,
    /// `BypassDac`, or native `Owner`/`Admin`). Checked as the node principal
    /// (which holds `get-nac-status`).
    pub(crate) async fn nac_subject_administers_node(&self, subject_did: &str) -> Result<bool> {
        let TxnBackend::Embedded {
            node,
            native_operations,
            ..
        } = &self.backend
        else {
            return Err(ConfigClientError::TransactionAuthorizationUnsupported);
        };
        let context = defra_core::RequestContext::default()
            .with_identity(node.node_identity_did().map(str::to_owned));
        let node = Arc::clone(node);
        let subject = subject_did.to_owned();
        let grants = execute_owned_native(
            async move {
                node.explain_nac_subject_as(&context, &subject)
                    .await
                    .map_err(ConfigClientError::from)
            },
            Arc::clone(native_operations),
            self.operation,
        )
        .await??;
        Ok(grants.iter().any(|grant| {
            matches!(
                grant.via,
                acp::nac::PermissionVia::Owner | acp::nac::PermissionVia::Admin
            ) || grant.permission.is_admin_class()
                || grant.permission == acp::nac::NodePermission::DacPolicyAdd
        }))
    }

    /// Whether `doc_id` in `collection` is absent from native DAC registration.
    /// An ACP-hidden document is still registered in DAC (`Ok(false)`), so this
    /// never confuses an inaccessible document with a deleted one.
    pub(crate) async fn document_unregistered_in_dac(
        &self,
        collection: &str,
        doc_id: &str,
    ) -> Result<bool> {
        let TxnBackend::Embedded {
            node,
            native_operations,
            ..
        } = &self.backend
        else {
            return Ok(false);
        };
        let Some(policy) = node
            .get_collection(collection)?
            .and_then(|schema| schema.policy)
        else {
            return Ok(false);
        };
        let node = Arc::clone(node);
        let doc = doc_id.to_owned();
        let registered = execute_owned_native(
            async move {
                let provider = node.document_acp();
                crate::node_scope::on_pool(&node, move || async move {
                    provider
                        .is_doc_registered(&policy.id, &policy.resource_name, &doc)
                        .await
                })
                .await
                .and_then(|ok| ok.map_err(defra_node::Error::from))
                .map_err(|error| ConfigClientError::Node(Box::new(error)))
            },
            Arc::clone(native_operations),
            self.operation,
        )
        .await??;
        Ok(!registered)
    }
}
