use std::sync::Arc;

use acp::{ReplicaGrant, ReplicaGroup, Subject};
use defra_node::{ReplicaOwnership, ReplicaRegistration};
use gents_protocol::schemas::{
    identity_policy_resource, BuiltInPolicy, REPLICATED_PROTOCOL_COLLECTION_NAMES,
};
use identity::Did;

use super::{ConfigAccess, DeviceGroupReadError};
use crate::acp_telemetry::AcpOpTimer;

#[derive(Clone)]
pub(crate) struct TransportReplica(ReplicaGroup);

impl TransportReplica {
    pub(crate) async fn check_receiver(&self, node: &defra_node::Node) -> acp::Result<bool> {
        let provider = node.document_acp();
        let receiver = provider
            .own_actor()
            .ok_or(acp::Error::UnsupportedReplicaMembership)?;
        let timer = AcpOpTimer::start("replica_group_member");
        let result = provider.replica_group_member(&self.0, &receiver).await;
        timer.finish_result_for_node(node, &self.0.resource, &self.0.relation, &result);
        result
    }

    pub(crate) fn reader_manager(&self) -> Subject {
        Subject::entity_set(&self.0.resource, &self.0.object, &self.0.relation)
    }

    pub(crate) fn registration(self) -> ReplicaRegistration {
        ReplicaRegistration::new(
            REPLICATED_PROTOCOL_COLLECTION_NAMES.iter().copied(),
            Arc::new(self),
        )
    }
}

#[async_trait::async_trait]
impl ReplicaOwnership for TransportReplica {
    fn is_own_actor(&self, _collection: &str, actor: &Did) -> bool {
        actor == &self.0.owner
    }

    async fn allows_foreign_registration(
        &self,
        collection: &schema::CollectionVersion,
        creator: &Did,
        provider: &dyn acp::DocumentACP,
    ) -> db::Result<bool> {
        // A gated genesis must be registered by its publisher. Registering it
        // as the receiver would lend the receiver's parent permission to the signer.
        if collection.policy_bindings().next().is_some() {
            return Ok(false);
        }
        let expected_resource = identity_policy_resource(&collection.name);
        if !collection.is_branchable
            || !collection.policy.as_ref().is_some_and(|policy| {
                policy.id == self.0.policy
                    && Some(policy.resource_name.as_str()) == expected_resource
            })
        {
            return Ok(false);
        }
        let timer = AcpOpTimer::start("replica_group_member");
        let result = provider.replica_group_member(&self.0, creator).await;
        timer.finish_for_provider(provider, &self.0.resource, &self.0.relation, result.is_ok());
        let member = result.map_err(db::Error::DocumentAcp)?;
        Ok(!member)
    }

    fn creator_grants(&self, _collection: &str, creator: &Did, _doc: &str) -> Vec<ReplicaGrant> {
        vec![
            ReplicaGrant::new("reader_manager", self.reader_manager()),
            ReplicaGrant::new("writer", Subject::entity(creator.clone())),
        ]
    }
}

impl ConfigAccess {
    /// Build the receiving node's registration rules from its account's certified
    /// group. Defra rechecks membership before each foreign registration.
    pub(crate) async fn transport_replica(
        &self,
        account: &Did,
    ) -> Result<Option<TransportReplica>, DeviceGroupReadError> {
        let Some(object) = self.assigned_device_group(account).await? else {
            return Ok(None);
        };
        let node = self
            .local_node()
            .ok_or(super::assignments::AssignmentReadError::Unsupported)?;
        let group = ReplicaGroup {
            owner: account.clone(),
            policy: crate::local::document_acp::node_policy_ids(node)
                .id(BuiltInPolicy::Household)
                .to_owned(),
            resource: "device_groups".into(),
            relation: "member".into(),
            object,
        };
        Ok(Some(TransportReplica(group)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn shared_home_never_registers_transport_rows_for_a_foreign_publisher() {
        use gents_protocol::schemas::{HomePolicyIds, ALL};

        let ids = HomePolicyIds::embedded_vera_transport_v2();
        let policy = ids.id(BuiltInPolicy::Household);
        let collections = query::parse_sdl(&ids.render(&ALL.join("\n"))).unwrap();
        let receiver = TransportReplica(ReplicaGroup {
            owner: Did::new(crate::test_support::config_signer().did()).unwrap(),
            policy: policy.into(),
            resource: "device_groups".into(),
            relation: "member".into(),
            object: "group".into(),
        });
        let provider = acp::LocalDocumentACP::new(Arc::new(acp::MemoryAcpStore::new()));
        let foreign = Did::new(crate::test_support::PIN_FIXED_DID).unwrap();

        for &name in REPLICATED_PROTOCOL_COLLECTION_NAMES {
            let collection = collections
                .iter()
                .find(|collection| collection.name == name)
                .unwrap_or_else(|| panic!("{name} must be bundled"));
            assert!(collection.policy_bindings().next().is_some(), "{name}");
            assert!(!receiver.is_own_actor(name, &foreign), "{name}");
            assert!(
                !receiver
                    .allows_foreign_registration(collection, &foreign, &provider)
                    .await
                    .unwrap(),
                "{name} must be registered by its publisher on the shared home"
            );
        }
    }
}
