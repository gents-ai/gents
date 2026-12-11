//! The node calls Gents makes under a request context, each scoped as
//! [`scoped`](super::scoped) scopes it.

use std::future::Future;

use defra_core::{RequestContext, TxnId};
use defra_node::{Node, TransactionHandle, TxnNode};
use identity::Did;

use super::{acting_for, caller, handle, node_transaction, scoped, transaction, transaction_error};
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
    /// Patches a collection without a migration: a patch that carries one is
    /// made only through `schema_gate::SchemaChange`, which reads both of the
    /// permissions it needs.
    fn patch_collection_as(
        &self,
        context: &RequestContext,
        patch: &str,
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
    ) -> impl Future<Output = defra_node::Result<Vec<query::owners::DocumentAccessDecision>>> + Send;
    fn observe_document_owners_in_txn(
        &self,
        handle: &TransactionHandle,
        collection: &str,
        doc_ids: &[String],
        identity: Option<Did>,
    ) -> impl Future<Output = defra_node::Result<Vec<query::owners::DocumentOwnerObservation>>> + Send;
    /// The block `cid` names and its signature, read as `reader`, for tests
    /// and conformance checks that verify who signed a document. DefraDB
    /// requires `verify-signature` of every signature read and Gents grants
    /// it to no identity, so the node's ACP owner grants it to `reader` first.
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

/// A transaction the context's caller began and owns, for schema calls and
/// the document reads that fence them. Only `schema_gate::SchemaChange`
/// reaches it, so a migration is never patched in without its gate.
///
/// External premise (the pinned defradb.rs, `txn/registry` `in_txn`): a lens,
/// view, patch or node access call in a transaction runs only for the
/// transaction's owner, so these calls cannot join a transaction the node
/// owns on another caller's behalf. A query in it runs as that owner, under
/// its document access, on the transaction's snapshot (`Self::query`). Dropping the
/// transaction unfinished abandons its writes (`TxnNode`).
pub(crate) struct SchemaTxn<'n> {
    node: &'n Node,
    context: RequestContext,
    txn: TxnNode<'n>,
}

impl<'n> SchemaTxn<'n> {
    /// Begins a transaction the context's caller owns.
    pub(crate) async fn begin(
        node: &'n Node,
        context: &RequestContext,
    ) -> defra_node::Result<Self> {
        Ok(Self {
            node,
            context: context.clone(),
            txn: scoped(node, context)?.new_txn(false).await?,
        })
    }

    /// DefraDB's node access decision for `permission`, read in this
    /// transaction (`TransactionRegistry::check_node_access_as`).
    pub(crate) async fn check_node_access(
        &self,
        permission: acp::nac::NodePermission,
    ) -> query::error::Result<()> {
        let context = self.context.clone().with_txn(Some(self.txn.id()));
        self.node
            .runner()
            .check_node_access_as(&context, permission)
            .await
    }

    /// Runs the GraphQL query `document` in this transaction as its owner,
    /// under its document access.
    ///
    /// External premise (the pinned defradb.rs, `RequestPath::execute`): a
    /// request on a signing node runs in a transaction as the node's
    /// principal, which does not own this one, so the query goes to the
    /// runner with the owner's context, as the node access check does.
    pub(crate) async fn query(
        &self,
        document: &str,
        variables: &serde_json::Value,
    ) -> defra_node::QueryResponse {
        let actor = match caller(&self.context) {
            Ok(actor) => actor,
            Err(error) => return refusal(error),
        };
        let request = defra_node::QueryRequest::new(document)
            .with_variables(variables.clone())
            .with_context(self.context.clone().with_txn(Some(self.txn.id())))
            .with_identity(actor);
        self.node
            .runner()
            .execute_in_txn(request, &handle(self.txn.id()))
            .await
    }

    pub(crate) async fn patch_collection_with_migration(
        &self,
        patch: &str,
        migration: &serde_json::Value,
    ) -> defra_node::Result<()> {
        self.txn.patch_collection(patch, Some(migration)).await
    }

    /// Registers `lens` in this transaction; it is visible to this
    /// transaction now and to the node once it commits.
    pub(crate) async fn add_lens(&self, lens: &serde_json::Value) -> defra_node::Result<String> {
        self.txn.add_lens(lens).await
    }

    pub(crate) async fn add_view(
        &self,
        source_query: &str,
        target_sdl: &str,
        transform: Option<&str>,
    ) -> defra_node::Result<Vec<schema::CollectionVersion>> {
        self.txn.add_view(source_query, target_sdl, transform).await
    }

    pub(crate) async fn commit(self) -> defra_node::Result<()> {
        self.txn.commit().await
    }

    pub(crate) async fn discard(self) -> defra_node::Result<()> {
        self.txn.discard().await
    }
}

impl ContextCalls for Node {
    async fn add_dac_policy_as(
        &self,
        context: &RequestContext,
        policy: &str,
    ) -> defra_node::Result<String> {
        let scope = scoped(self, context)?;
        let timer = AcpOpTimer::start("add_dac_policy");
        let result = scope.add_dac_policy(policy, None).await;
        timer.finish_result_for_node(self, "", "", &result);
        result
    }
    async fn add_dac_policy_with_nonce_as(
        &self,
        context: &RequestContext,
        policy: &str,
        nonce: acp::PolicyNonce,
    ) -> defra_node::Result<String> {
        let scope = scoped(self, context)?;
        let timer = AcpOpTimer::start("add_dac_policy");
        let result = scope.add_dac_policy(policy, Some(nonce)).await;
        timer.finish_result_for_node(self, "", "", &result);
        result
    }
    async fn add_dac_policy_with_counter_as(
        &self,
        context: &RequestContext,
        policy: &str,
        counter: u64,
    ) -> defra_node::Result<String> {
        let scope = scoped(self, context)?;
        let timer = AcpOpTimer::start("add_dac_policy");
        let result = scope.add_dac_policy_with_counter(policy, counter).await;
        timer.finish_result_for_node(self, "", "", &result);
        result
    }
    async fn get_dac_policy_as(
        &self,
        context: &RequestContext,
        policy_id: &str,
    ) -> defra_node::Result<Option<acp::Policy>> {
        let scope = scoped(self, context)?;
        let timer = AcpOpTimer::start("get_dac_policy");
        let result = scope.get_dac_policy(policy_id).await;
        timer.finish_result_for_node(self, "", "", &result);
        result
    }
    async fn add_nac_actor_relationship_as(
        &self,
        context: &RequestContext,
        relation: &str,
        target_actor: &str,
    ) -> defra_node::Result<bool> {
        let scope = scoped(self, context)?;
        let timer = AcpOpTimer::start("add_nac_relationship");
        let result = scope
            .add_nac_actor_relationship(relation, target_actor)
            .await;
        timer.finish_result_for_node(self, "", relation, &result);
        result
    }
    async fn delete_nac_actor_relationship_as(
        &self,
        context: &RequestContext,
        relation: &str,
        target_actor: &str,
    ) -> defra_node::Result<bool> {
        let scope = scoped(self, context)?;
        let timer = AcpOpTimer::start("delete_nac_relationship");
        let result = scope
            .delete_nac_actor_relationship(relation, target_actor)
            .await;
        timer.finish_result_for_node(self, "", relation, &result);
        result
    }
    async fn explain_nac_subject_as(
        &self,
        context: &RequestContext,
        subject: &str,
    ) -> defra_node::Result<Vec<acp::nac::PermissionProvenance>> {
        let scope = scoped(self, context)?;
        let timer = AcpOpTimer::start("explain_nac_subject");
        let result = scope.explain_nac_subject(subject).await;
        timer.finish_result_for_node(self, "", "", &result);
        result
    }
    async fn disable_nac_as(&self, context: &RequestContext) -> defra_node::Result<()> {
        let scope = scoped(self, context)?;
        let timer = AcpOpTimer::start("disable_nac");
        let result = scope.disable_nac().await;
        timer.finish_result_for_node(self, "", "", &result);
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
        let scope = scoped(self, context)?;
        let timer = AcpOpTimer::start("add_relationship");
        let result = scope
            .add_dac_actor_relationship(collection, doc_id, relation, target)
            .await;
        timer.finish_result_for_node(self, collection, relation, &result);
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
        let scope = scoped(self, context)?;
        let timer = AcpOpTimer::start("delete_relationship");
        let result = scope
            .delete_dac_actor_relationship(collection, doc_id, relation, target)
            .await;
        timer.finish_result_for_node(self, collection, relation, &result);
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
        let scope = scoped(self, context)?;
        let timer = AcpOpTimer::start("observe_relationship");
        let result = scope
            .observe_dac_actor_relationship(collection, doc_id, relation, target)
            .await;
        timer.finish_result_for_node(self, collection, relation, &result);
        result
    }
    async fn list_dac_relationships_as(
        &self,
        context: &RequestContext,
        collection: &str,
        doc_id: &str,
    ) -> defra_node::Result<Vec<acp::DocumentRelationship>> {
        let scope = scoped(self, context)?;
        let timer = AcpOpTimer::start("list_relationships");
        let result = scope.list_dac_relationships(collection, doc_id).await;
        timer.finish_result_for_node(self, collection, "", &result);
        result
    }
    async fn owed_acp_as(
        &self,
        context: &RequestContext,
        actor: &str,
    ) -> defra_node::Result<Vec<acp::OwedEntry>> {
        let scope = scoped(self, context)?;
        let timer = AcpOpTimer::start("owed_acp");
        let result = scope.owed_acp(actor).await;
        timer.finish_result_for_node(self, "", "", &result);
        result
    }
    async fn await_owed_acp_as(
        &self,
        context: &RequestContext,
        handle: &TransactionHandle,
        deadline: std::time::Duration,
    ) -> defra_node::Result<acp::OwedWait> {
        let scope = scoped(self, context)?;
        let txn_id = transaction(handle)?;
        let timer = AcpOpTimer::start("await_owed_acp");
        let result = scope.await_owed_acp(txn_id, deadline).await;
        timer.finish_result_for_node(self, "", "", &result);
        result
    }
    async fn reauthorize_owed_acp_as(
        &self,
        context: &RequestContext,
        entry: &acp::OwedRef,
        credential: defra_node::SignerCredential,
    ) -> defra_node::Result<acp::OwedOutcome> {
        let scope = scoped(self, context)?;
        let timer = AcpOpTimer::start("reauthorize_owed_acp");
        let result = scope.reauthorize_owed_acp(entry, credential).await;
        timer.finish_result_for_node(self, "", "", &result);
        result
    }
    async fn certified_assignments_as(
        &self,
        context: &RequestContext,
        query: acp::AssignmentQuery,
    ) -> defra_node::Result<acp::CertifiedAssignments> {
        let scope = scoped(self, context)?;
        let timer = AcpOpTimer::start("certified_assignments");
        let (resource, relation) = if timer.is_active() {
            (query.resource.clone(), query.relation.clone())
        } else {
            (String::new(), String::new())
        };
        let result = scope.certified_assignments(query).await;
        timer.finish_result_for_node(self, &resource, &relation, &result);
        result
    }
    async fn acp_light_client_status_as(
        &self,
        context: &RequestContext,
    ) -> defra_node::Result<acp::LightClientStatus> {
        let scope = scoped(self, context)?;
        let timer = AcpOpTimer::start("light_client_status");
        let result = scope.acp_light_client_status().await;
        timer.finish_result_for_node(self, "", "", &result);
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
    ) -> defra_node::Result<()> {
        scoped(self, context)?.patch_collection(patch, None).await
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
        let scope = scoped(self, context)?;
        let timer = AcpOpTimer::start("restore_shared_transport");
        let resource = if timer.is_active() {
            selection.resource.clone()
        } else {
            String::new()
        };
        let result = scope
            .restore_shared_transport_collection(sdl, selection)
            .await;
        timer.finish_result_for_node(self, &resource, "parent", &result);
        result
    }
    async fn execute_as(&self, context: &RequestContext, query: &str) -> defra_node::QueryResponse {
        let (timer, collection) = AcpOpTimer::start_graphql(query);
        let response = match scoped(self, context) {
            Ok(scope) => scope.execute(query).await,
            Err(error) => refusal(error),
        };
        timer.finish_for_node(self, collection, "", response.errors.is_empty());
        response
    }
    async fn execute_request_as(
        &self,
        context: &RequestContext,
        request: defra_node::QueryRequest,
    ) -> defra_node::Result<defra_node::QueryResponse> {
        let scope = scoped(self, context)?;
        let (timer, collection) = AcpOpTimer::start_graphql(&request.query);
        let collection = collection.to_owned();
        let response = scope.execute_request(request).await;
        timer.finish_for_node(self, &collection, "", response.errors.is_empty());
        Ok(response)
    }
    async fn execute_request_in_txn(
        &self,
        request: defra_node::QueryRequest,
        handle: &TransactionHandle,
    ) -> defra_node::QueryResponse {
        let (timer, collection) = AcpOpTimer::start_graphql(&request.query);
        let collection = collection.to_owned();
        let response = match transaction(handle) {
            Ok(id) => self.with_transaction(id).execute_request(request).await,
            Err(error) => refusal(error),
        };
        timer.finish_for_node(self, &collection, "", response.errors.is_empty());
        response
    }
    async fn execute_verified_create_in_txn(
        &self,
        request: defra_node::QueryRequest,
        handle: &TransactionHandle,
        graph: &db::block::builder::VerifiedClientCreate,
        credential: defra_node::SignerCredential,
    ) -> defra_node::QueryResponse {
        let timer = AcpOpTimer::start("verified_create_in_txn");
        let collection = if timer.is_active() {
            graphql_op_summary(&request.query).1.to_owned()
        } else {
            String::new()
        };
        let response = match transaction(handle) {
            Ok(id) => {
                self.with_transaction(id)
                    .execute_verified_create(request, graph, credential)
                    .await
            }
            Err(error) => refusal(error),
        };
        timer.finish_for_node(self, &collection, "", response.errors.is_empty());
        response
    }
    async fn execute_verified_mutation_in_txn(
        &self,
        request: defra_node::QueryRequest,
        handle: &TransactionHandle,
        graph: &db::block::builder::VerifiedClientMutation,
        credential: defra_node::SignerCredential,
    ) -> defra_node::QueryResponse {
        let timer = AcpOpTimer::start("verified_mutation_in_txn");
        let collection = if timer.is_active() {
            graphql_op_summary(&request.query).1.to_owned()
        } else {
            String::new()
        };
        let response = match transaction(handle) {
            Ok(id) => {
                self.with_transaction(id)
                    .execute_verified_mutation(request, graph, credential)
                    .await
            }
            Err(error) => refusal(error),
        };
        timer.finish_for_node(self, &collection, "", response.errors.is_empty());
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
        let acting = acting_for(self, actor_context, handle)?;
        let timer = AcpOpTimer::start("add_relationship_in_txn");
        let result = acting
            .add_dac_actor_relationship(collection, doc_id, relation, target)
            .await;
        timer.finish_result_for_node(self, collection, relation, &result);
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
        let acting = acting_for(self, actor_context, handle)?;
        let timer = AcpOpTimer::start("delete_relationship_in_txn");
        let result = acting
            .delete_dac_actor_relationship(collection, doc_id, relation, target)
            .await;
        timer.finish_result_for_node(self, collection, relation, &result);
        result
    }
    async fn change_nac_source_permission_for_in_txn(
        &self,
        handle: &TransactionHandle,
        actor_context: &RequestContext,
        edge: &query::txn::SourcePermission,
    ) -> defra_node::Result<bool> {
        let acting = acting_for(self, actor_context, handle)?;
        let timer = AcpOpTimer::start("change_nac_source_permission_in_txn");
        let result = acting.change_nac_source_permission(edge).await;
        timer.finish_result_for_node(self, "", &edge.permission, &result);
        result
    }
    async fn observe_document_access_in_txn(
        &self,
        handle: &TransactionHandle,
        collection: &str,
        doc_ids: &[String],
        actor: Did,
        mode: query::owners::DocumentAccessMode,
    ) -> defra_node::Result<Vec<query::owners::DocumentAccessDecision>> {
        let txn_id = query_transaction(handle)?;
        let timer = AcpOpTimer::start("observe_document_access");
        let relation = if timer.is_active() {
            access_mode_relation(&mode).to_owned()
        } else {
            String::new()
        };
        let result = self
            .with_transaction(txn_id)
            .observe_document_access(collection, doc_ids, actor, mode)
            .await;
        timer.finish_result_for_node(self, collection, &relation, &result);
        result
    }
    async fn observe_document_owners_in_txn(
        &self,
        handle: &TransactionHandle,
        collection: &str,
        doc_ids: &[String],
        identity: Option<Did>,
    ) -> defra_node::Result<Vec<query::owners::DocumentOwnerObservation>> {
        let txn_id = query_transaction(handle)?;
        let timer = AcpOpTimer::start("observe_document_owners");
        let result = self
            .with_transaction(txn_id)
            .observe_document_owners(collection, doc_ids, identity)
            .await;
        timer.finish_result_for_node(self, collection, "", &result);
        result
    }
    async fn authorized_signed_block_bytes_by(
        &self,
        cid: &str,
        reader: &str,
    ) -> defra_node::Result<(Vec<u8>, Vec<u8>)> {
        let reader = Did::new(reader)?;
        let nac = std::sync::Arc::clone(self.nac_manager());
        if let Some(owner) = super::on_pool(self, move || async move { nac.owner().await }).await? {
            let owner = RequestContext::default().with_identity(Some(owner.to_string()));
            self.add_nac_actor_relationship_as(
                &owner,
                acp::nac::NodePermission::SignatureVerify.as_str(),
                reader.as_str(),
            )
            .await?;
        }
        self.with_identity(reader)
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
        let actor_did = Did::new(actor)?;
        let timer = AcpOpTimer::start("add_relationship");
        let result = self
            .with_identity(actor_did)
            .add_dac_actor_relationship(collection, doc_id, relation, target)
            .await;
        timer.finish_result_for_node(self, collection, relation, &result);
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
        let actor_did = Did::new(actor)?;
        let timer = AcpOpTimer::start("delete_relationship");
        let result = self
            .with_identity(actor_did)
            .delete_dac_actor_relationship(collection, doc_id, relation, target)
            .await;
        timer.finish_result_for_node(self, collection, relation, &result);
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
        let pending = node_transaction(self, handle).map_err(transaction_error)?;
        let timer = AcpOpTimer::start("commit_transaction");
        let result = pending
            .commit()
            .await
            .map_err(|error| finish_transaction_error(handle, error));
        timer.finish_result_for_node(self, "", "", &result);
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
        defra_node::Error::TransactionNotFound(outcome) => {
            query::TransactionError::NotFound(query::error::Missing {
                message: handle.as_str().to_owned(),
                outcome,
            })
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
