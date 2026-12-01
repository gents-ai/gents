//! The node calls Gents makes under a request context, each scoped as
//! [`scoped`](super::scoped) scopes it.

use std::future::Future;

use defra_core::{RequestContext, TxnId};
use defra_node::{Node, TransactionHandle};
use identity::Did;

use super::{acting_for, handle, node_transaction, scoped, transaction, transaction_error};
use crate::acp_telemetry::{access_mode_relation, graphql_op_summary, AcpOpTimer};

/// The node calls Gents makes under a request context, each scoped as
/// [`scoped`] scopes it.
pub trait ContextCalls {
    fn add_dac_policy_as(
        &self,
        context: &RequestContext,
        policy: &str,
    ) -> impl Future<Output = defra_node::Result<String>> + Send;
    fn add_dac_policy_with_nonce_as(
        &self,
        context: &RequestContext,
        policy: &str,
        nonce: acp::PolicyNonce,
    ) -> impl Future<Output = defra_node::Result<String>> + Send;
    fn add_dac_policy_with_counter_as(
        &self,
        context: &RequestContext,
        policy: &str,
        counter: u64,
    ) -> impl Future<Output = defra_node::Result<String>> + Send;
    fn get_dac_policy_as(
        &self,
        context: &RequestContext,
        policy_id: &str,
    ) -> impl Future<Output = defra_node::Result<Option<acp::Policy>>> + Send;
    fn add_nac_actor_relationship_as(
        &self,
        context: &RequestContext,
        relation: &str,
        target_actor: &str,
    ) -> impl Future<Output = defra_node::Result<bool>> + Send;
    fn delete_nac_actor_relationship_as(
        &self,
        context: &RequestContext,
        relation: &str,
        target_actor: &str,
    ) -> impl Future<Output = defra_node::Result<bool>> + Send;
    fn explain_nac_subject_as(
        &self,
        context: &RequestContext,
        subject: &str,
    ) -> impl Future<Output = defra_node::Result<Vec<acp::nac::PermissionProvenance>>> + Send;
    fn disable_nac_as(
        &self,
        context: &RequestContext,
    ) -> impl Future<Output = defra_node::Result<()>> + Send;
    fn add_dac_actor_relationship_as(
        &self,
        context: &RequestContext,
        collection: &str,
        doc_id: &str,
        relation: &str,
        target: &str,
    ) -> impl Future<Output = defra_node::Result<bool>> + Send;
    fn delete_dac_actor_relationship_as(
        &self,
        context: &RequestContext,
        collection: &str,
        doc_id: &str,
        relation: &str,
        target: &str,
    ) -> impl Future<Output = defra_node::Result<bool>> + Send;
    fn observe_dac_actor_relationship_as(
        &self,
        context: &RequestContext,
        collection: &str,
        doc_id: &str,
        relation: &str,
        target: &str,
    ) -> impl Future<Output = defra_node::Result<bool>> + Send;
    fn list_dac_relationships_as(
        &self,
        context: &RequestContext,
        collection: &str,
        doc_id: &str,
    ) -> impl Future<Output = defra_node::Result<Vec<acp::DocumentRelationship>>> + Send;
    fn owed_acp_as(
        &self,
        context: &RequestContext,
        actor: &str,
    ) -> impl Future<Output = defra_node::Result<Vec<acp::OwedEntry>>> + Send;
    fn await_owed_acp_as(
        &self,
        context: &RequestContext,
        handle: &TransactionHandle,
        deadline: std::time::Duration,
    ) -> impl Future<Output = defra_node::Result<acp::OwedWait>> + Send;
    fn reauthorize_owed_acp_as(
        &self,
        context: &RequestContext,
        entry: &acp::OwedRef,
        credential: defra_node::SignerCredential,
    ) -> impl Future<Output = defra_node::Result<acp::OwedOutcome>> + Send;
    fn certified_assignments_as(
        &self,
        context: &RequestContext,
        query: acp::AssignmentQuery,
    ) -> impl Future<Output = defra_node::Result<acp::CertifiedAssignments>> + Send;
    fn acp_light_client_status_as(
        &self,
        context: &RequestContext,
    ) -> impl Future<Output = defra_node::Result<acp::LightClientStatus>> + Send;
    fn get_collections_as(
        &self,
        context: &RequestContext,
        selector: &schema::CollectionSelector,
    ) -> impl Future<Output = defra_node::Result<Vec<schema::CollectionVersion>>> + Send;
    fn add_collection_as(
        &self,
        context: &RequestContext,
        sdl: &str,
    ) -> impl Future<Output = defra_node::Result<Vec<schema::CollectionVersion>>> + Send;
    fn patch_collection_as(
        &self,
        context: &RequestContext,
        patch: &str,
        migration: Option<&serde_json::Value>,
    ) -> impl Future<Output = defra_node::Result<()>> + Send;
    fn set_active_collection_version_as(
        &self,
        context: &RequestContext,
        version_id: &str,
    ) -> impl Future<Output = defra_node::Result<()>> + Send;
    fn set_migration_as(
        &self,
        context: &RequestContext,
        config: &serde_json::Value,
    ) -> impl Future<Output = defra_node::Result<String>> + Send;
    fn add_view_as(
        &self,
        context: &RequestContext,
        source_query: &str,
        target_sdl: &str,
        transform: Option<&str>,
    ) -> impl Future<Output = defra_node::Result<Vec<schema::CollectionVersion>>> + Send;
    fn materialize_collection_as(
        &self,
        context: &RequestContext,
        collection_name: &str,
    ) -> impl Future<Output = defra_node::Result<usize>> + Send;
    fn truncate_collection_as(
        &self,
        context: &RequestContext,
        name: &str,
        filter: Option<&query::documents::Filter>,
    ) -> impl Future<Output = defra_node::Result<()>> + Send;
    fn restore_shared_transport_collection_as(
        &self,
        context: &RequestContext,
        sdl: &str,
        selection: acp::TransportSentinelQuery,
    ) -> impl Future<Output = defra_node::Result<Vec<schema::CollectionVersion>>> + Send;
    fn execute_as(
        &self,
        context: &RequestContext,
        query: &str,
    ) -> impl Future<Output = defra_node::QueryResponse> + Send;
    fn execute_request_as(
        &self,
        context: &RequestContext,
        request: defra_node::QueryRequest,
    ) -> impl Future<Output = defra_node::Result<defra_node::QueryResponse>> + Send;
    fn execute_request_in_txn(
        &self,
        request: defra_node::QueryRequest,
        handle: &TransactionHandle,
    ) -> impl Future<Output = defra_node::QueryResponse> + Send;
    fn execute_verified_create_in_txn(
        &self,
        request: defra_node::QueryRequest,
        handle: &TransactionHandle,
        graph: &db::block::builder::VerifiedClientCreate,
        credential: defra_node::SignerCredential,
    ) -> impl Future<Output = defra_node::QueryResponse> + Send;
    fn execute_verified_mutation_in_txn(
        &self,
        request: defra_node::QueryRequest,
        handle: &TransactionHandle,
        graph: &db::block::builder::VerifiedClientMutation,
        credential: defra_node::SignerCredential,
    ) -> impl Future<Output = defra_node::QueryResponse> + Send;
    fn add_dac_actor_relationship_for_in_txn(
        &self,
        handle: &TransactionHandle,
        actor_context: &RequestContext,
        collection: &str,
        doc_id: &str,
        relation: &str,
        target: &str,
    ) -> impl Future<Output = defra_node::Result<bool>> + Send;
    fn delete_dac_actor_relationship_for_in_txn(
        &self,
        handle: &TransactionHandle,
        actor_context: &RequestContext,
        collection: &str,
        doc_id: &str,
        relation: &str,
        target: &str,
    ) -> impl Future<Output = defra_node::Result<bool>> + Send;
    fn change_nac_source_permission_for_in_txn(
        &self,
        handle: &TransactionHandle,
        actor_context: &RequestContext,
        edge: &query::txn::SourcePermission,
    ) -> impl Future<Output = defra_node::Result<bool>> + Send;
    fn observe_document_access_in_txn(
        &self,
        handle: &TransactionHandle,
        collection: &str,
        doc_ids: &[String],
        actor: Did,
        mode: query::owners::DocumentAccessMode,
    ) -> impl Future<Output = query::error::Result<Vec<query::owners::DocumentAccessDecision>>> + Send;
    fn observe_document_owners_in_txn(
        &self,
        handle: &TransactionHandle,
        collection: &str,
        doc_ids: &[String],
        identity: Option<Did>,
    ) -> impl Future<Output = query::error::Result<Vec<query::owners::DocumentOwnerObservation>>> + Send;
    fn authorized_signed_block_bytes_by(
        &self,
        cid: &str,
        reader: &str,
    ) -> impl Future<Output = defra_node::Result<(Vec<u8>, Vec<u8>)>> + Send;
    fn add_dac_actor_relationship_by(
        &self,
        actor: &str,
        collection: &str,
        doc_id: &str,
        relation: &str,
        target: &str,
    ) -> impl Future<Output = defra_node::Result<bool>> + Send;
    fn delete_dac_actor_relationship_by(
        &self,
        actor: &str,
        collection: &str,
        doc_id: &str,
        relation: &str,
        target: &str,
    ) -> impl Future<Output = defra_node::Result<bool>> + Send;
    fn begin_transaction(
        &self,
        read_only: bool,
    ) -> impl Future<Output = Result<TransactionHandle, query::TransactionError>> + Send;
    fn commit_transaction(
        &self,
        handle: &TransactionHandle,
    ) -> impl Future<Output = Result<(), query::TransactionError>> + Send;
    fn discard_transaction(
        &self,
        handle: &TransactionHandle,
    ) -> impl Future<Output = Result<(), query::TransactionError>> + Send;
}

impl ContextCalls for Node {
    async fn add_dac_policy_as(
        &self,
        context: &RequestContext,
        policy: &str,
    ) -> defra_node::Result<String> {
        let timer = AcpOpTimer::for_node("add_dac_policy", self);
        let result = scoped(self, context)?.add_dac_policy(policy, None).await;
        timer.finish_result("", "", &result);
        result
    }
    async fn add_dac_policy_with_nonce_as(
        &self,
        context: &RequestContext,
        policy: &str,
        nonce: acp::PolicyNonce,
    ) -> defra_node::Result<String> {
        let timer = AcpOpTimer::for_node("add_dac_policy", self);
        let result = scoped(self, context)?
            .add_dac_policy(policy, Some(nonce))
            .await;
        timer.finish_result("", "", &result);
        result
    }
    async fn add_dac_policy_with_counter_as(
        &self,
        context: &RequestContext,
        policy: &str,
        counter: u64,
    ) -> defra_node::Result<String> {
        let timer = AcpOpTimer::for_node("add_dac_policy", self);
        let result = scoped(self, context)?
            .add_dac_policy_with_counter(policy, counter)
            .await;
        timer.finish_result("", "", &result);
        result
    }
    async fn get_dac_policy_as(
        &self,
        context: &RequestContext,
        policy_id: &str,
    ) -> defra_node::Result<Option<acp::Policy>> {
        let timer = AcpOpTimer::for_node("get_dac_policy", self);
        let result = scoped(self, context)?.get_dac_policy(policy_id).await;
        timer.finish_result("", "", &result);
        result
    }
    async fn add_nac_actor_relationship_as(
        &self,
        context: &RequestContext,
        relation: &str,
        target_actor: &str,
    ) -> defra_node::Result<bool> {
        let timer = AcpOpTimer::for_node("add_nac_relationship", self);
        let result = scoped(self, context)?
            .add_nac_actor_relationship(relation, target_actor)
            .await;
        timer.finish_result("", relation, &result);
        result
    }
    async fn delete_nac_actor_relationship_as(
        &self,
        context: &RequestContext,
        relation: &str,
        target_actor: &str,
    ) -> defra_node::Result<bool> {
        let timer = AcpOpTimer::for_node("delete_nac_relationship", self);
        let result = scoped(self, context)?
            .delete_nac_actor_relationship(relation, target_actor)
            .await;
        timer.finish_result("", relation, &result);
        result
    }
    async fn explain_nac_subject_as(
        &self,
        context: &RequestContext,
        subject: &str,
    ) -> defra_node::Result<Vec<acp::nac::PermissionProvenance>> {
        let timer = AcpOpTimer::for_node("explain_nac_subject", self);
        let result = scoped(self, context)?.explain_nac_subject(subject).await;
        timer.finish_result("", "", &result);
        result
    }
    async fn disable_nac_as(&self, context: &RequestContext) -> defra_node::Result<()> {
        let timer = AcpOpTimer::for_node("disable_nac", self);
        let result = scoped(self, context)?.disable_nac().await;
        timer.finish_result("", "", &result);
        result
    }
    async fn add_dac_actor_relationship_as(
        &self,
        context: &RequestContext,
        collection: &str,
        doc_id: &str,
        relation: &str,
        target: &str,
    ) -> defra_node::Result<bool> {
        let timer = AcpOpTimer::for_node("add_relationship", self);
        let result = scoped(self, context)?
            .add_dac_actor_relationship(collection, doc_id, relation, target)
            .await;
        timer.finish_result(collection, relation, &result);
        result
    }
    async fn delete_dac_actor_relationship_as(
        &self,
        context: &RequestContext,
        collection: &str,
        doc_id: &str,
        relation: &str,
        target: &str,
    ) -> defra_node::Result<bool> {
        let timer = AcpOpTimer::for_node("delete_relationship", self);
        let result = scoped(self, context)?
            .delete_dac_actor_relationship(collection, doc_id, relation, target)
            .await;
        timer.finish_result(collection, relation, &result);
        result
    }
    async fn observe_dac_actor_relationship_as(
        &self,
        context: &RequestContext,
        collection: &str,
        doc_id: &str,
        relation: &str,
        target: &str,
    ) -> defra_node::Result<bool> {
        let timer = AcpOpTimer::for_node("observe_relationship", self);
        let result = scoped(self, context)?
            .observe_dac_actor_relationship(collection, doc_id, relation, target)
            .await;
        timer.finish_result(collection, relation, &result);
        result
    }
    async fn list_dac_relationships_as(
        &self,
        context: &RequestContext,
        collection: &str,
        doc_id: &str,
    ) -> defra_node::Result<Vec<acp::DocumentRelationship>> {
        let timer = AcpOpTimer::for_node("list_relationships", self);
        let result = scoped(self, context)?
            .list_dac_relationships(collection, doc_id)
            .await;
        timer.finish_result(collection, "", &result);
        result
    }
    async fn owed_acp_as(
        &self,
        context: &RequestContext,
        actor: &str,
    ) -> defra_node::Result<Vec<acp::OwedEntry>> {
        let timer = AcpOpTimer::for_node("owed_acp", self);
        let result = scoped(self, context)?.owed_acp(actor).await;
        timer.finish_result("", "", &result);
        result
    }
    async fn await_owed_acp_as(
        &self,
        context: &RequestContext,
        handle: &TransactionHandle,
        deadline: std::time::Duration,
    ) -> defra_node::Result<acp::OwedWait> {
        let timer = AcpOpTimer::for_node("await_owed_acp", self);
        let result = scoped(self, context)?
            .await_owed_acp(transaction(handle)?, deadline)
            .await;
        timer.finish_result("", "", &result);
        result
    }
    async fn reauthorize_owed_acp_as(
        &self,
        context: &RequestContext,
        entry: &acp::OwedRef,
        credential: defra_node::SignerCredential,
    ) -> defra_node::Result<acp::OwedOutcome> {
        let timer = AcpOpTimer::for_node("reauthorize_owed_acp", self);
        let result = scoped(self, context)?
            .reauthorize_owed_acp(entry, credential)
            .await;
        timer.finish_result("", "", &result);
        result
    }
    async fn certified_assignments_as(
        &self,
        context: &RequestContext,
        query: acp::AssignmentQuery,
    ) -> defra_node::Result<acp::CertifiedAssignments> {
        let timer = AcpOpTimer::for_node("certified_assignments", self);
        let (resource, relation) = if timer.is_active() {
            (query.resource.clone(), query.relation.clone())
        } else {
            (String::new(), String::new())
        };
        let result = scoped(self, context)?.certified_assignments(query).await;
        timer.finish_result(&resource, &relation, &result);
        result
    }
    async fn acp_light_client_status_as(
        &self,
        context: &RequestContext,
    ) -> defra_node::Result<acp::LightClientStatus> {
        let timer = AcpOpTimer::for_node("light_client_status", self);
        let result = scoped(self, context)?.acp_light_client_status().await;
        timer.finish_result("", "", &result);
        result
    }
    async fn get_collections_as(
        &self,
        context: &RequestContext,
        selector: &schema::CollectionSelector,
    ) -> defra_node::Result<Vec<schema::CollectionVersion>> {
        scoped(self, context)?.get_collections(selector).await
    }
    async fn add_collection_as(
        &self,
        context: &RequestContext,
        sdl: &str,
    ) -> defra_node::Result<Vec<schema::CollectionVersion>> {
        scoped(self, context)?.add_collection(sdl).await
    }
    async fn patch_collection_as(
        &self,
        context: &RequestContext,
        patch: &str,
        migration: Option<&serde_json::Value>,
    ) -> defra_node::Result<()> {
        scoped(self, context)?
            .patch_collection(patch, migration)
            .await
    }
    async fn set_active_collection_version_as(
        &self,
        context: &RequestContext,
        version_id: &str,
    ) -> defra_node::Result<()> {
        scoped(self, context)?
            .set_active_collection_version(version_id)
            .await
    }
    async fn set_migration_as(
        &self,
        context: &RequestContext,
        config: &serde_json::Value,
    ) -> defra_node::Result<String> {
        scoped(self, context)?.set_migration(config).await
    }
    async fn add_view_as(
        &self,
        context: &RequestContext,
        source_query: &str,
        target_sdl: &str,
        transform: Option<&str>,
    ) -> defra_node::Result<Vec<schema::CollectionVersion>> {
        scoped(self, context)?
            .add_view(source_query, target_sdl, transform)
            .await
    }
    async fn materialize_collection_as(
        &self,
        context: &RequestContext,
        collection_name: &str,
    ) -> defra_node::Result<usize> {
        scoped(self, context)?
            .materialize_collection(collection_name)
            .await
    }
    async fn truncate_collection_as(
        &self,
        context: &RequestContext,
        name: &str,
        filter: Option<&query::documents::Filter>,
    ) -> defra_node::Result<()> {
        scoped(self, context)?
            .truncate_collection(name, filter)
            .await
    }
    async fn restore_shared_transport_collection_as(
        &self,
        context: &RequestContext,
        sdl: &str,
        selection: acp::TransportSentinelQuery,
    ) -> defra_node::Result<Vec<schema::CollectionVersion>> {
        let timer = AcpOpTimer::for_node("restore_shared_transport", self);
        let resource = if timer.is_active() {
            selection.resource.clone()
        } else {
            String::new()
        };
        let result = scoped(self, context)?
            .restore_shared_transport_collection(sdl, selection)
            .await;
        timer.finish_result(&resource, "parent", &result);
        result
    }
    async fn execute_as(&self, context: &RequestContext, query: &str) -> defra_node::QueryResponse {
        let (acp_op, collection) = if tracing::enabled!(target: crate::acp_telemetry::ACP_OP_EVENT_TARGET, tracing::Level::DEBUG)
        {
            graphql_op_summary(query)
        } else {
            ("", "")
        };
        let timer = AcpOpTimer::for_node(acp_op, self);
        let response = match scoped(self, context) {
            Ok(scope) => scope.execute(query).await,
            Err(error) => refusal(error),
        };
        timer.finish(collection, "", response.errors.is_empty());
        response
    }
    async fn execute_request_as(
        &self,
        context: &RequestContext,
        request: defra_node::QueryRequest,
    ) -> defra_node::Result<defra_node::QueryResponse> {
        let (acp_op, collection) = if tracing::enabled!(target: crate::acp_telemetry::ACP_OP_EVENT_TARGET, tracing::Level::DEBUG)
        {
            let (op, col) = graphql_op_summary(&request.query);
            (op, col.to_owned())
        } else {
            ("", String::new())
        };
        let timer = AcpOpTimer::for_node(acp_op, self);
        let result = match scoped(self, context) {
            Ok(scope) => Ok(scope.execute_request(request).await),
            Err(error) => Err(error),
        };
        let ok = result
            .as_ref()
            .is_ok_and(|response| response.errors.is_empty());
        timer.finish(&collection, "", ok);
        result
    }
    async fn execute_request_in_txn(
        &self,
        request: defra_node::QueryRequest,
        handle: &TransactionHandle,
    ) -> defra_node::QueryResponse {
        let (acp_op, collection) = if tracing::enabled!(target: crate::acp_telemetry::ACP_OP_EVENT_TARGET, tracing::Level::DEBUG)
        {
            let (op, col) = graphql_op_summary(&request.query);
            (op, col.to_owned())
        } else {
            ("", String::new())
        };
        let timer = AcpOpTimer::for_node(acp_op, self);
        let response = match transaction(handle) {
            Ok(id) => self.with_transaction(id).execute_request(request).await,
            Err(error) => refusal(error),
        };
        timer.finish(&collection, "", response.errors.is_empty());
        response
    }
    async fn execute_verified_create_in_txn(
        &self,
        request: defra_node::QueryRequest,
        handle: &TransactionHandle,
        graph: &db::block::builder::VerifiedClientCreate,
        credential: defra_node::SignerCredential,
    ) -> defra_node::QueryResponse {
        let collection = if tracing::enabled!(target: crate::acp_telemetry::ACP_OP_EVENT_TARGET, tracing::Level::DEBUG)
        {
            graphql_op_summary(&request.query).1.to_owned()
        } else {
            String::new()
        };
        let timer = AcpOpTimer::for_node("verified_create_in_txn", self);
        let response = match transaction(handle) {
            Ok(id) => {
                self.with_transaction(id)
                    .execute_verified_create(request, graph, credential)
                    .await
            }
            Err(error) => refusal(error),
        };
        timer.finish(&collection, "", response.errors.is_empty());
        response
    }
    async fn execute_verified_mutation_in_txn(
        &self,
        request: defra_node::QueryRequest,
        handle: &TransactionHandle,
        graph: &db::block::builder::VerifiedClientMutation,
        credential: defra_node::SignerCredential,
    ) -> defra_node::QueryResponse {
        let collection = if tracing::enabled!(target: crate::acp_telemetry::ACP_OP_EVENT_TARGET, tracing::Level::DEBUG)
        {
            graphql_op_summary(&request.query).1.to_owned()
        } else {
            String::new()
        };
        let timer = AcpOpTimer::for_node("verified_mutation_in_txn", self);
        let response = match transaction(handle) {
            Ok(id) => {
                self.with_transaction(id)
                    .execute_verified_mutation(request, graph, credential)
                    .await
            }
            Err(error) => refusal(error),
        };
        timer.finish(&collection, "", response.errors.is_empty());
        response
    }
    async fn add_dac_actor_relationship_for_in_txn(
        &self,
        handle: &TransactionHandle,
        actor_context: &RequestContext,
        collection: &str,
        doc_id: &str,
        relation: &str,
        target: &str,
    ) -> defra_node::Result<bool> {
        let timer = AcpOpTimer::for_node("add_relationship_in_txn", self);
        let result = acting_for(self, actor_context, handle)?
            .add_dac_actor_relationship(collection, doc_id, relation, target)
            .await;
        timer.finish_result(collection, relation, &result);
        result
    }
    async fn delete_dac_actor_relationship_for_in_txn(
        &self,
        handle: &TransactionHandle,
        actor_context: &RequestContext,
        collection: &str,
        doc_id: &str,
        relation: &str,
        target: &str,
    ) -> defra_node::Result<bool> {
        let timer = AcpOpTimer::for_node("delete_relationship_in_txn", self);
        let result = acting_for(self, actor_context, handle)?
            .delete_dac_actor_relationship(collection, doc_id, relation, target)
            .await;
        timer.finish_result(collection, relation, &result);
        result
    }
    async fn change_nac_source_permission_for_in_txn(
        &self,
        handle: &TransactionHandle,
        actor_context: &RequestContext,
        edge: &query::txn::SourcePermission,
    ) -> defra_node::Result<bool> {
        let timer = AcpOpTimer::for_node("change_nac_source_permission_in_txn", self);
        let result = acting_for(self, actor_context, handle)?
            .change_nac_source_permission(edge)
            .await;
        timer.finish_result("", &edge.permission, &result);
        result
    }
    async fn observe_document_access_in_txn(
        &self,
        handle: &TransactionHandle,
        collection: &str,
        doc_ids: &[String],
        actor: Did,
        mode: query::owners::DocumentAccessMode,
    ) -> query::error::Result<Vec<query::owners::DocumentAccessDecision>> {
        let timer = AcpOpTimer::for_node("observe_document_access", self);
        let relation = if timer.is_active() {
            access_mode_relation(&mode).to_owned()
        } else {
            String::new()
        };
        let result = self
            .with_transaction(query_transaction(handle)?)
            .observe_document_access(collection, doc_ids, actor, mode)
            .await;
        timer.finish_result(collection, &relation, &result);
        result
    }
    async fn observe_document_owners_in_txn(
        &self,
        handle: &TransactionHandle,
        collection: &str,
        doc_ids: &[String],
        identity: Option<Did>,
    ) -> query::error::Result<Vec<query::owners::DocumentOwnerObservation>> {
        let timer = AcpOpTimer::for_node("observe_document_owners", self);
        let result = self
            .with_transaction(query_transaction(handle)?)
            .observe_document_owners(collection, doc_ids, identity)
            .await;
        timer.finish_result(collection, "", &result);
        result
    }
    async fn authorized_signed_block_bytes_by(
        &self,
        cid: &str,
        reader: &str,
    ) -> defra_node::Result<(Vec<u8>, Vec<u8>)> {
        self.with_identity(Did::new(reader)?)
            .authorized_signed_block_bytes(cid)
            .await
    }
    async fn add_dac_actor_relationship_by(
        &self,
        actor: &str,
        collection: &str,
        doc_id: &str,
        relation: &str,
        target: &str,
    ) -> defra_node::Result<bool> {
        let timer = AcpOpTimer::for_node("add_relationship", self);
        let result = self
            .with_identity(Did::new(actor)?)
            .add_dac_actor_relationship(collection, doc_id, relation, target)
            .await;
        timer.finish_result(collection, relation, &result);
        result
    }
    async fn delete_dac_actor_relationship_by(
        &self,
        actor: &str,
        collection: &str,
        doc_id: &str,
        relation: &str,
        target: &str,
    ) -> defra_node::Result<bool> {
        let timer = AcpOpTimer::for_node("delete_relationship", self);
        let result = self
            .with_identity(Did::new(actor)?)
            .delete_dac_actor_relationship(collection, doc_id, relation, target)
            .await;
        timer.finish_result(collection, relation, &result);
        result
    }
    async fn begin_transaction(
        &self,
        read_only: bool,
    ) -> Result<TransactionHandle, query::TransactionError> {
        let transaction = self.new_txn(read_only).await.map_err(transaction_error)?;
        Ok(handle(transaction.detach()))
    }
    async fn commit_transaction(
        &self,
        handle: &TransactionHandle,
    ) -> Result<(), query::TransactionError> {
        let timer = AcpOpTimer::for_node("commit_transaction", self);
        let result = node_transaction(self, handle)
            .map_err(transaction_error)?
            .commit()
            .await
            .map_err(|error| finish_transaction_error(handle, error));
        timer.finish_result("", "", &result);
        result
    }
    async fn discard_transaction(
        &self,
        handle: &TransactionHandle,
    ) -> Result<(), query::TransactionError> {
        node_transaction(self, handle)
            .map_err(transaction_error)?
            .discard()
            .await
            .map_err(|error| finish_transaction_error(handle, error))
    }
}

fn finish_transaction_error(
    handle: &TransactionHandle,
    error: defra_node::Error,
) -> query::TransactionError {
    match error {
        defra_node::Error::TransactionNotFound => {
            query::TransactionError::NotFound(handle.as_str().to_owned())
        }
        error => transaction_error(error),
    }
}

fn query_transaction(handle: &TransactionHandle) -> query::error::Result<TxnId> {
    handle.as_str().parse().map_err(|_| {
        query::error::QueryError::internal(format!("transaction ID '{handle}' is not a number"))
    })
}

fn refusal(error: defra_node::Error) -> defra_node::QueryResponse {
    defra_node::QueryResponse::error(error.to_string())
}
