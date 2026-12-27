use db::{Error, Result};

use super::tool_permission_projection::ToolPermissionProjection;
use crate::config_client::transport_publication::{
    project_transport_document, reconcile_transport_documents,
};

pub struct RuntimeDocumentProjector {
    ids: &'static gents_protocol::schemas::HomePolicyIds,
    tools: ToolPermissionProjection,
    startup_plugins: Option<Vec<super::ProjectedPlugin>>,
    transport: Option<crate::config_client::transport_replica::TransportGate>,
    projection_rules: Vec<acp::projection::Rule>,
    /// The rules once the device group manages the transport's readers.
    managed_rules: Vec<acp::projection::Rule>,
}

impl RuntimeDocumentProjector {
    /// The projector of a home whose built-in policies have `ids`.
    pub fn new(
        node: std::sync::Arc<dyn crate::identity::NodeIdentity>,
        policy: std::sync::Arc<dyn super::ToolSourcePolicy>,
        ids: &'static gents_protocol::schemas::HomePolicyIds,
    ) -> std::result::Result<Self, identity::Error> {
        let mut projection_rules = Vec::new();
        for collection in gents_protocol::schemas::BRANCHABLE_AGENT_COLLECTION_NAMES {
            if !gents_protocol::schemas::is_replicated_protocol_collection(collection) {
                continue;
            }
            if let Some(resource) = gents_protocol::schemas::identity_policy_resource(collection) {
                use acp::projection::TargetKind::{Entity, EntitySet, Wildcard};
                for (relation, target_kind) in [
                    ("reader", Entity),
                    ("reader_manager", Entity),
                    ("parent", EntitySet),
                ] {
                    projection_rules.push(acp::projection::Rule {
                        collection: (*collection).to_owned(),
                        resource: resource.to_owned(),
                        relation: relation.to_owned(),
                        target_kind,
                    });
                }
                if collection == &gents_protocol::schemas::PEER_REGISTRY_NAME {
                    for (relation, target_kind) in [("reader", Wildcard), ("writer", Entity)] {
                        projection_rules.push(acp::projection::Rule {
                            collection: (*collection).to_owned(),
                            resource: resource.to_owned(),
                            relation: relation.to_owned(),
                            target_kind,
                        });
                    }
                }
            }
        }
        let managed_rules = projection_rules
            .iter()
            .cloned()
            .map(|mut rule| {
                if rule.relation == "reader_manager" {
                    rule.target_kind = acp::projection::TargetKind::EntitySet;
                }
                rule
            })
            .collect();
        Ok(Self {
            ids,
            tools: ToolPermissionProjection::new(node, policy)?,
            startup_plugins: None,
            transport: None,
            projection_rules,
            managed_rules,
        })
    }

    /// Project the device group as the transport's reader manager from the
    /// moment `transport` opens; a closed gate projects none.
    pub(super) fn with_transport_gate(
        mut self,
        transport: Option<crate::config_client::transport_replica::TransportGate>,
    ) -> Self {
        self.transport = transport;
        self
    }

    fn transport_manager(&self) -> Option<acp::Subject> {
        self.transport
            .as_ref()
            .and_then(|transport| transport.reader_manager())
    }

    pub(super) fn with_startup_plugins(mut self, plugins: Vec<super::ProjectedPlugin>) -> Self {
        self.startup_plugins = Some(plugins);
        self
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    pub fn zanzibar_read_counts(&self) -> (usize, usize) {
        self.tools.zanzibar_read_counts()
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    pub fn reset_zanzibar_read_counts(&self) {
        self.tools.reset_zanzibar_read_counts();
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    pub fn agent_evaluation_count(&self) -> usize {
        self.tools.agent_evaluation_count()
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    pub fn reset_agent_evaluation_count(&self) {
        self.tools.reset_agent_evaluation_count();
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    pub fn touched_agent_docs(&self) -> std::collections::BTreeSet<String> {
        self.tools.touched_agent_docs()
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    pub fn reset_touched_agent_docs(&self) {
        self.tools.reset_touched_agent_docs();
    }

    async fn reconcile_runtime(&self, ctx: &db::DocumentMutationContext<'_>) -> Result<()> {
        self.require_node(ctx)?;
        if let Some(installed) = &self.startup_plugins {
            self.tools.reconcile_installed(ctx, installed).await?;
        }
        self.tools.update(ctx).await?;
        self.reconcile_transport(ctx).await
    }

    async fn project_runtime(
        &self,
        ctx: &db::DocumentMutationContext<'_>,
        collection: &str,
        doc_id: &str,
    ) -> Result<()> {
        self.require_node(ctx)?;
        self.tools.project(ctx, collection, doc_id).await?;
        if project_transport_document(
            ctx,
            self.ids,
            collection,
            doc_id,
            self.transport_manager().as_ref(),
        )
        .await?
        {
            ctx.notify_access_changed(collection, doc_id).await?;
        }
        Ok(())
    }

    async fn reconcile_transport(&self, ctx: &db::DocumentMutationContext<'_>) -> Result<()> {
        for (collection, doc_id) in
            reconcile_transport_documents(ctx, self.ids, self.transport_manager().as_ref()).await?
        {
            ctx.notify_access_changed(&collection, &doc_id).await?;
        }
        Ok(())
    }

    fn require_node(&self, ctx: &db::DocumentMutationContext<'_>) -> Result<()> {
        if self.tools.node() != ctx.node_did {
            return Err(Error::Other(
                "runtime projector Node identity mismatch".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum GenesisReadAccessError {
    #[error("{collection} is bound to policy {bound}, not this home's Household policy")]
    PolicyMismatch { collection: String, bound: String },
}

/// What a node receiving a genesis of `collection` may read of it, from the
/// receiving collection's own `policy` binding and `resource` (Lean
/// `Identity.GenesisReadAccess.receiverAccess`).
pub fn receiver_genesis_access(
    ids: &gents_protocol::schemas::HomePolicyIds,
    collection: &str,
    policy: &str,
    resource: &str,
) -> std::result::Result<Option<db::GenesisReadAccess>, GenesisReadAccessError> {
    let Some(access) = household_genesis_access(collection, resource) else {
        return Ok(None);
    };
    if policy != ids.id(gents_protocol::schemas::BuiltInPolicy::Household) {
        return Err(GenesisReadAccessError::PolicyMismatch {
            collection: collection.to_owned(),
            bound: policy.to_owned(),
        });
    }
    Ok(Some(access))
}

fn household_genesis_access(collection: &str, resource: &str) -> Option<db::GenesisReadAccess> {
    if collection == gents_protocol::schemas::PEER_REGISTRY_NAME && resource == "discovery" {
        return Some(db::GenesisReadAccess::Public);
    }
    ((collection == "SessionAccessGrant" && resource == "session_access_grants")
        || (resource == "enrollment_records"
            && matches!(
                collection,
                "NetworkEnrollmentRequest"
                    | "NetworkEnrollmentDecision"
                    | "NetworkAuthorizationRevision"
                    | "NetworkEnrollmentRouteReceipt"
                    | "EnrollmentRenewalIntent"
                    | "EnrollmentRenewalOffer"
            )))
    .then(|| db::GenesisReadAccess::AddressedBy("initial_reader_did".into()))
}

#[async_trait::async_trait]
impl db::DocumentMutationProjector for RuntimeDocumentProjector {
    fn genesis_read_access(
        &self,
        collection: &str,
        policy: &str,
        resource: &str,
    ) -> Option<db::GenesisReadAccess> {
        receiver_genesis_access(self.ids, collection, policy, resource).unwrap_or_else(|error| {
            tracing::error!(
                error = %gents_protocol::error_chain::ErrorChain(&error),
                "a replicated genesis is left unread"
            );
            None
        })
    }

    fn projection_rules(&self) -> &[acp::projection::Rule] {
        if self.transport_manager().is_some() {
            &self.managed_rules
        } else {
            &self.projection_rules
        }
    }
    async fn source_changed(&self, ctx: &db::DocumentMutationContext<'_>) -> Result<()> {
        self.require_node(ctx)?;
        self.tools.reconcile_source_change(ctx).await
    }

    async fn reconcile(&self, ctx: &db::DocumentMutationContext<'_>) -> Result<()> {
        self.reconcile_runtime(ctx).await
    }

    async fn project_related(
        &self,
        ctx: &db::DocumentMutationContext<'_>,
        collection: &str,
        _doc_id: &str,
    ) -> Result<()> {
        if collection == gents_protocol::schemas::NODE_NAME {
            self.require_node(ctx)?;
            self.reconcile_transport(ctx).await?;
        }
        Ok(())
    }

    async fn project(
        &self,
        ctx: &db::DocumentMutationContext<'_>,
        collection: &str,
        doc_id: &str,
    ) -> Result<()> {
        self.project_runtime(ctx, collection, doc_id).await
    }
}

#[cfg(test)]
#[path = "runtime_document_projection_tests.rs"]
mod tests;
