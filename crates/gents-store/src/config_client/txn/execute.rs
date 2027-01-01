#[cfg(feature = "embedded-node")]
use crate::node_scope::ContextCalls as _;
use std::sync::atomic::Ordering;
#[cfg(feature = "embedded-node")]
use std::sync::Arc;
#[cfg(feature = "embedded-node")]
use std::time::Instant;

#[cfg(feature = "embedded-node")]
use defra_node::QueryRequest;
use futures::future::BoxFuture;
use serde_json::{json, Value};

use super::apply_txn::TxnBackend;
#[cfg(all(feature = "embedded-node", any(test, feature = "test-fixtures")))]
use super::fault_injection::operation_execute_caller_timeout_once_for_test;
#[cfg(any(test, feature = "test-fixtures"))]
use super::fault_injection::{
    after_successful_mutation_for_test, operation_query_timeout_once_for_test,
    SUCCESSFUL_MUTATION_FAULT,
};
#[cfg(feature = "embedded-node")]
use super::native::execute_owned_native;

#[derive(Debug, Clone, Copy)]
pub struct ResourceRelationship<'a> {
    pub collection: &'a str,
    pub doc_id: &'a str,
    pub relation: &'a str,
    pub target_resource: &'a str,
    pub target_doc_id: &'a str,
}

#[derive(Debug, Clone, Copy)]
pub struct ActorRelationship<'a> {
    pub collection: &'a str,
    pub doc_id: &'a str,
    pub relation: &'a str,
    pub actor: &'a identity::Did,
}
use super::{graphql, graphql_api_base, retry, ConfigApplyTxn, ConfigClientError, Result};
#[cfg(feature = "embedded-node")]
use crate::config_client::write_telemetry::{record_slow_native_statement, ConflictSource};

type IdentifiedRows<'a> = (&'a mut Vec<Value>, Vec<String>);

/// The `collection` rows of `response` with the document each one is, or
/// nothing when it has none.
fn identified_rows<'a>(
    response: &'a mut Value,
    collection: &str,
) -> Result<Option<IdentifiedRows<'a>>> {
    let Some(rows) = response
        .get_mut("data")
        .and_then(|data| data.get_mut(collection))
        .and_then(Value::as_array_mut)
        .filter(|rows| !rows.is_empty())
    else {
        return Ok(None);
    };
    let doc_ids = rows
        .iter()
        .map(|row| {
            row["_docID"]
                .as_str()
                .map(str::to_owned)
                .ok_or(ConfigClientError::InvalidOwnerObservation)
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(Some((rows, doc_ids)))
}

impl ConfigApplyTxn<'_> {
    #[cfg(feature = "embedded-node")]
    pub async fn delete_verified_configuration_document(
        &self,
        collection: &str,
        doc_id: &str,
        graph: std::sync::Arc<db::block::builder::VerifiedClientMutation>,
    ) -> Result<()> {
        super::super::client_signed_agent::trusted_delete_schema(collection)
            .ok_or(ConfigClientError::ClientConfigurationDeleteInvalid)?;
        if graph.doc_id() != doc_id {
            return Err(ConfigClientError::ClientConfigurationDeleteInvalid);
        }
        let mutation = format!(
            r#"mutation {{ delete_{collection}(filter: {{ _docID: {{ _eq: "{}" }} }}) {{ _docID }} }}"#,
            crate::graphql::escape_graphql_string(doc_id),
        );
        let response = self
            .execute_verified_client_mutation(
                &mutation,
                &json!({}),
                graph,
                crate::config_client::user_write::WriteKind::Delete,
            )
            .await?;
        super::delete_confirmation::confirm_configuration_delete(&response, collection, doc_id)
    }

    pub(crate) async fn delete_application_pairing(&self, doc_id: &str) -> Result<()> {
        self.delete_document_with_schema(
            gents_protocol::schemas::DATA_PLANE_PAIRING_DESIRED_NAME,
            doc_id,
            gents_protocol::schemas::DATA_PLANE_PAIRING_DESIRED,
        )
        .await
    }

    /// Delete an explicitly supported bundled document and require native confirmation.
    pub async fn delete_configuration_document(
        &self,
        collection: &str,
        doc_id: &str,
    ) -> Result<()> {
        let schema = super::super::client_signed_agent::trusted_delete_schema(collection)
            .ok_or(ConfigClientError::ClientConfigurationDeleteInvalid)?;
        self.delete_document_with_schema(collection, doc_id, schema)
            .await
    }

    /// External native deletion can invalidate physical session targets while
    /// product session deletion remains deferred.
    #[cfg(any(test, feature = "test-fixtures"))]
    #[doc(hidden)]
    pub async fn delete_session_for_native_fixture(&self, doc_id: &str) -> Result<()> {
        let TxnBackend::Http { endpoint, .. } = &self.backend else {
            return Err(ConfigClientError::ClientConfigurationDeleteInvalid);
        };
        if !endpoint.client_signed_agent_creates || endpoint.pack_replay.is_some() {
            return Err(ConfigClientError::ClientConfigurationDeleteInvalid);
        }
        endpoint.held_client_signing_capability()?;
        self.delete_document_with_schema(
            gents_protocol::schemas::AGENT_SESSION_NAME,
            doc_id,
            gents_protocol::schemas::AGENT_SESSION,
        )
        .await
    }

    /// A session administrator's signed deletion of an Agent-written session
    /// child, for fixtures that remove receipts beneath a delivered session.
    #[cfg(any(test, feature = "test-fixtures"))]
    #[doc(hidden)]
    pub async fn delete_session_child_for_native_fixture(
        &self,
        collection: &str,
        doc_id: &str,
    ) -> Result<()> {
        use gents_protocol::schemas;
        let schema = match collection {
            schemas::TRIGGER_FIRE_NAME => schemas::TRIGGER_FIRE,
            schemas::GOAL_NAME => schemas::GOAL,
            schemas::GOAL_CREATION_CLAIM_NAME => schemas::GOAL_CREATION_CLAIM,
            _ => return Err(ConfigClientError::ClientConfigurationDeleteInvalid),
        };
        let TxnBackend::Http { endpoint, .. } = &self.backend else {
            return Err(ConfigClientError::ClientConfigurationDeleteInvalid);
        };
        if !endpoint.client_signed_agent_creates || endpoint.pack_replay.is_some() {
            return Err(ConfigClientError::ClientConfigurationDeleteInvalid);
        }
        endpoint.held_client_signing_capability()?;
        self.delete_document_with_schema(collection, doc_id, schema)
            .await
    }

    /// A requester's own signed deletion of its AgentRequest, for fixtures that
    /// observe a request removed beneath its working Agent.
    #[cfg(any(test, feature = "test-fixtures"))]
    #[doc(hidden)]
    pub async fn delete_request_for_native_fixture(&self, doc_id: &str) -> Result<()> {
        let TxnBackend::Http { endpoint, .. } = &self.backend else {
            return Err(ConfigClientError::ClientConfigurationDeleteInvalid);
        };
        if !endpoint.client_signed_agent_creates || endpoint.pack_replay.is_some() {
            return Err(ConfigClientError::ClientConfigurationDeleteInvalid);
        }
        endpoint.held_client_signing_capability()?;
        self.delete_document_with_schema(
            gents_protocol::schemas::AGENT_REQUEST_NAME,
            doc_id,
            gents_protocol::schemas::AGENT_REQUEST,
        )
        .await
    }

    /// Delete one document, signing it on a client-signed transaction against
    /// the caller's trusted `schema` for `collection`.
    pub async fn delete_document_with_schema(
        &self,
        collection: &str,
        doc_id: &str,
        schema: &str,
    ) -> Result<()> {
        let mutation = format!(
            r#"mutation {{ delete_{collection}(filter: {{ _docID: {{ _eq: "{}" }} }}) {{ _docID }} }}"#,
            crate::graphql::escape_graphql_string(doc_id),
        );
        if self.has_pack_interpreter() {
            let response = self
                .apply_pack_interpreter_effect(crate::config_client::PackMutation::Delete {
                    collection: collection.to_owned(),
                    doc_id: doc_id.to_owned(),
                })
                .await?;
            return super::delete_confirmation::confirm_configuration_delete(
                &response, collection, doc_id,
            );
        }
        let response = match &self.backend {
            TxnBackend::Http { endpoint, id, .. } if endpoint.client_signed_agent_creates => {
                super::super::client_signed_agent::client_signer(endpoint)?;
                let schema = super::super::client_signed_agent::signing_schema(
                    schema,
                    collection,
                    endpoint.home_policy_ids().await?,
                )?;
                let history = db::stream::signing::update::history_request(doc_id);
                let variables = history.variables.unwrap_or_else(|| json!({}));
                let observed = self
                    .execute_with_variables(&history.query, &variables)
                    .await?;
                let observed: query::QueryResponse = serde_json::from_value(observed)?;
                let snapshot =
                    db::stream::signing::update::snapshot_from_response(&schema, doc_id, &observed)
                        .map_err(|source| {
                            ConfigClientError::ClientSignedSnapshotHistory(Box::new(source))
                        })?;
                self.client_signed_write_dispatched
                    .store(true, Ordering::Release);
                let result = super::super::client_signed_agent::execute_delete(
                    endpoint,
                    id,
                    &mutation,
                    schema,
                    doc_id.to_owned(),
                    snapshot,
                )
                .await?;
                self.affected_documents
                    .fetch_add(graphql::affected_documents(&result), Ordering::Relaxed);
                #[cfg(any(test, feature = "test-fixtures"))]
                after_successful_mutation_for_test(self.operation).await?;
                result
            }
            _ => self.execute(&mutation).await?,
        };
        super::delete_confirmation::confirm_configuration_delete(&response, collection, doc_id)
    }

    pub async fn execute_desired_state_mutation(
        &self,
        document: &str,
        variables: &Value,
        collection: crate::collection::Collection,
        create: bool,
    ) -> Result<Value> {
        use super::super::client_signed_agent::{
            create_route, trusted_create_schema, update_route, CreateRoute,
        };
        let (intent, http) = match &self.backend {
            TxnBackend::Http { endpoint, .. } => (endpoint.client_signed_agent_creates, true),
            #[cfg(feature = "embedded-node")]
            TxnBackend::Embedded { .. } => {
                (self.pack_approval.is_some(), self.pack_approval.is_some())
            }
        };
        if intent && trusted_create_schema(collection).is_none() {
            return Err(ConfigClientError::ClientConfigurationUpdateUnsupported);
        }
        let route = if create {
            create_route(
                intent,
                trusted_create_schema(collection).is_some(),
                true,
                http,
            )
        } else {
            update_route(intent, collection, http)
        };
        if !create && route == CreateRoute::Refuse {
            return Err(ConfigClientError::ClientConfigurationUpdateUnsupported);
        }
        match route {
            CreateRoute::Native => self.execute_with_variables(document, variables).await,
            CreateRoute::Refuse => Err(ConfigClientError::ClientAgentTransportRequired),
            CreateRoute::Signed => {
                let schema = trusted_create_schema(collection)
                    .ok_or(ConfigClientError::ClientConfigurationUpdateUnsupported)?;
                if create {
                    self.execute_client_signed_create(document, variables, schema)
                        .await
                } else {
                    self.execute_client_signed_update(document, variables, schema)
                        .await
                }
            }
        }
    }

    /// Whether this transaction executes directly against an embedded node
    /// without client-signed HTTP or pack-interpreter mediation, so GraphQL
    /// array `create_*(input: [...])` batch mutations can run directly.
    pub fn supports_batch_create(&self) -> bool {
        #[cfg(feature = "embedded-node")]
        {
            !self.has_pack_interpreter() && matches!(self.backend, TxnBackend::Embedded { .. })
        }
        #[cfg(not(feature = "embedded-node"))]
        {
            false
        }
    }

    /// Create a batch of documents using the authenticated client's key and an
    /// application-owned bundled SDL, returning their created `_docID`s in
    /// input order. Runs one GraphQL array mutation: directly when embedded,
    /// as one signed statement on one signing connection over HTTP. The
    /// caller bounds the batch by records and bytes.
    pub async fn execute_client_signed_create_batch(
        &self,
        batch_mutation: &str,
        inputs: Vec<Value>,
        trusted_schema: &str,
    ) -> Result<Vec<String>> {
        if inputs.is_empty() {
            return Ok(Vec::new());
        }
        let schemas = super::super::client_signed_agent::parse_signing_sdl_arc(
            trusted_schema,
            gents_protocol::schemas::HomePolicyIds::node_store(),
        )?;
        if schemas.len() != 1 {
            return Err(ConfigClientError::ClientConfigurationUpdateInvalid);
        }
        let collection = schemas[0].name.clone();
        let expected = inputs.len();

        if self.has_pack_interpreter() {
            let mut ids = Vec::with_capacity(inputs.len());
            for input in inputs {
                let response = self
                    .apply_pack_interpreter_effect(crate::config_client::PackMutation::Create {
                        collection: collection.clone(),
                        input,
                    })
                    .await?;
                ids.push(crate::graphql::created_doc_id(&response, &collection)?);
            }
            return Ok(ids);
        }

        #[cfg(feature = "embedded-node")]
        let TxnBackend::Http { endpoint, id, .. } = &self.backend
        else {
            let response = self
                .execute_with_variables(batch_mutation, &json!({ "input": inputs }))
                .await?;
            return Self::created_batch_ids(&response, &collection, expected);
        };
        #[cfg(not(feature = "embedded-node"))]
        let TxnBackend::Http { endpoint, id, .. } = &self.backend;

        super::super::client_signed_agent::client_signer(endpoint)?;
        #[cfg(any(test, feature = "test-fixtures"))]
        super::fault_injection::record_statement(self.operation, batch_mutation);
        self.client_signed_write_dispatched
            .store(true, Ordering::Release);
        let response = super::super::client_signed_agent::execute_batch(
            endpoint,
            id,
            batch_mutation,
            inputs,
            trusted_schema.to_owned(),
            collection.clone(),
        )
        .await?;
        self.affected_documents
            .fetch_add(graphql::affected_documents(&response), Ordering::Relaxed);
        #[cfg(any(test, feature = "test-fixtures"))]
        after_successful_mutation_for_test(self.operation).await?;
        Self::created_batch_ids(&response, &collection, expected)
    }

    fn created_batch_ids(
        response: &Value,
        collection: &str,
        expected: usize,
    ) -> Result<Vec<String>> {
        let ids = crate::graphql::created_doc_ids(response, collection)?;
        if ids.len() != expected {
            return Err(
                crate::graphql::GraphqlResponseError::MissingCreatedIdentity {
                    collection: collection.to_owned(),
                }
                .into(),
            );
        }
        Ok(ids)
    }

    /// Create using the authenticated client's key and an application-owned bundled SDL.
    pub async fn execute_client_signed_create(
        &self,
        document: &str,
        variables: &Value,
        trusted_schema: &str,
    ) -> Result<Value> {
        self.execute_client_signed_create_boxed(document, variables, trusted_schema)
            .await
    }

    #[inline(never)]
    fn execute_client_signed_create_boxed<'a>(
        &'a self,
        document: &'a str,
        variables: &'a Value,
        trusted_schema: &'a str,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            if self.has_pack_interpreter() {
                let schemas = super::super::client_signed_agent::parse_signing_sdl(
                    trusted_schema,
                    gents_protocol::schemas::HomePolicyIds::node_store(),
                )?;
                if schemas.len() != 1 {
                    return Err(ConfigClientError::ClientConfigurationUpdateInvalid);
                }
                let input = variables
                    .get("input")
                    .cloned()
                    .ok_or(ConfigClientError::VariablesNotObject)?;
                return self
                    .apply_pack_interpreter_effect(crate::config_client::PackMutation::Create {
                        collection: schemas[0].name.clone(),
                        input,
                    })
                    .await;
            }
            #[cfg(feature = "embedded-node")]
            let TxnBackend::Http { endpoint, id, .. } = &self.backend
            else {
                return self.execute_with_variables(document, variables).await;
            };
            #[cfg(not(feature = "embedded-node"))]
            let TxnBackend::Http { endpoint, id, .. } = &self.backend;
            super::super::client_signed_agent::client_signer(endpoint)?;
            let schemas = super::super::client_signed_agent::parse_signing_sdl(
                trusted_schema,
                gents_protocol::schemas::HomePolicyIds::node_store(),
            )?;
            if schemas.len() != 1 {
                return Err(ConfigClientError::ClientConfigurationUpdateInvalid);
            }
            self.client_signed_write_dispatched
                .store(true, Ordering::Release);
            let response = super::super::client_signed_agent::execute(
                endpoint,
                id,
                document,
                variables,
                trusted_schema.to_owned(),
                schemas[0].name.clone(),
            )
            .await?;
            self.record_client_signed_create(response).await
        })
    }

    /// Create using the authenticated client's key and a store-validated live
    /// [`super::super::ValidatedSigningVersion`], preserving the active
    /// `VersionID`, `PreviousVersion`, and field identities across additive
    /// schema patches (Lean `ClientAgentCreation.authoredEvolutionRoute`).
    pub async fn execute_client_signed_create_for_version(
        &self,
        document: &str,
        variables: &Value,
        schema: &super::super::ValidatedSigningVersion,
    ) -> Result<Value> {
        if self.has_pack_interpreter() {
            return Err(ConfigClientError::ClientConfigurationUpdateInvalid);
        }
        if variables.get("input") != Some(schema.input()) {
            return Err(ConfigClientError::ClientConfigurationUpdateInvalid);
        }
        #[cfg(feature = "embedded-node")]
        let TxnBackend::Http { endpoint, id, .. } = &self.backend
        else {
            return Err(ConfigClientError::ClientAgentTransportRequired);
        };
        #[cfg(not(feature = "embedded-node"))]
        let TxnBackend::Http { endpoint, id, .. } = &self.backend;
        super::super::client_signed_agent::client_signer(endpoint)?;
        self.client_signed_write_dispatched
            .store(true, Ordering::Release);
        let response = super::super::client_signed_agent::execute_for_version(
            endpoint,
            id,
            document,
            variables,
            schema.version().clone(),
        )
        .await?;
        self.record_client_signed_create(response).await
    }

    async fn record_client_signed_create(&self, response: Value) -> Result<Value> {
        self.affected_documents
            .fetch_add(graphql::affected_documents(&response), Ordering::Relaxed);
        #[cfg(any(test, feature = "test-fixtures"))]
        after_successful_mutation_for_test(self.operation).await?;
        Ok(response)
    }

    /// Execute a client-approved update using an application-owned bundled SDL.
    /// The existing transaction evaluates the complete mutation predicate.
    pub async fn execute_client_signed_update(
        &self,
        document: &str,
        variables: &Value,
        trusted_schema: &str,
    ) -> Result<Value> {
        if self.has_pack_interpreter() {
            let schemas = super::super::client_signed_agent::parse_signing_sdl(
                trusted_schema,
                gents_protocol::schemas::HomePolicyIds::node_store(),
            )?;
            if schemas.len() != 1 {
                return Err(ConfigClientError::ClientConfigurationUpdateInvalid);
            }
            let collection = schemas[0].name.clone();
            let doc_id =
                super::super::client_signed_agent::update_target(document, variables, &collection)?;
            let input = variables
                .get("input")
                .cloned()
                .ok_or(ConfigClientError::VariablesNotObject)?;
            return self
                .apply_pack_interpreter_effect(crate::config_client::PackMutation::Update {
                    collection,
                    doc_id,
                    input,
                })
                .await;
        }
        #[cfg(feature = "embedded-node")]
        let TxnBackend::Http { endpoint, id, .. } = &self.backend
        else {
            return self.execute_with_variables(document, variables).await;
        };
        #[cfg(not(feature = "embedded-node"))]
        let TxnBackend::Http { endpoint, id, .. } = &self.backend;
        super::super::client_signed_agent::client_signer(endpoint)?;
        let schemas = super::super::client_signed_agent::parse_signing_sdl(
            trusted_schema,
            gents_protocol::schemas::HomePolicyIds::node_store(),
        )?;
        if schemas.len() != 1 {
            return Err(ConfigClientError::ClientConfigurationUpdateInvalid);
        }
        let collection = schemas[0].name.clone();
        let doc_id =
            super::super::client_signed_agent::update_target(document, variables, &collection)?;
        let schema = super::super::client_signed_agent::signing_schema(
            trusted_schema,
            &collection,
            endpoint.home_policy_ids().await?,
        )?;
        let history = db::stream::signing::update::history_request(&doc_id);
        let history_variables = history.variables.unwrap_or_else(|| json!({}));
        let observed = self
            .execute_with_variables(&history.query, &history_variables)
            .await?;
        let observed: query::QueryResponse = serde_json::from_value(observed)?;
        let snapshot =
            db::stream::signing::update::snapshot_from_response(&schema, &doc_id, &observed)
                .map_err(|source| {
                    ConfigClientError::ClientSignedSnapshotHistory(Box::new(source))
                })?;
        self.client_signed_write_dispatched
            .store(true, Ordering::Release);
        let response = super::super::client_signed_agent::execute_update(
            endpoint,
            id,
            document,
            variables,
            super::super::client_signed_agent::SignedUpdateTarget {
                schema,
                doc_id,
                snapshot,
            },
        )
        .await?;
        self.affected_documents
            .fetch_add(graphql::affected_documents(&response), Ordering::Relaxed);
        #[cfg(any(test, feature = "test-fixtures"))]
        after_successful_mutation_for_test(self.operation).await?;
        Ok(response)
    }

    /// Stage a resource relationship in this transaction.
    pub async fn add_resource_relationship(
        &self,
        collection: &str,
        doc_id: &str,
        relation: &str,
        target_resource: &str,
        target_doc_id: &str,
    ) -> Result<()> {
        let target = super::super::relationships::resource_target(target_resource, target_doc_id)?;
        self.change_document_relationship(collection, doc_id, relation, &target, false)
            .await
    }

    /// Stage multiple resource relationships in this transaction in one batch
    /// (`POST /api/v0/acp/document/relationships` over HTTP; single credential
    /// setup when embedded).
    pub async fn add_resource_relationships(
        &self,
        links: &[ResourceRelationship<'_>],
    ) -> Result<()> {
        let mut encoded = Vec::with_capacity(links.len());
        for link in links {
            crate::graphql::validate_collection_identifier(link.collection)?;
            let target = super::super::relationships::resource_target(
                link.target_resource,
                link.target_doc_id,
            )?;
            encoded.push((
                link.collection.to_owned(),
                link.doc_id.to_owned(),
                link.relation.to_owned(),
                target,
            ));
        }
        self.stage_relationships(encoded).await
    }

    /// Stage multiple actor relationships in this transaction in one batch,
    /// through the same request as [`Self::add_resource_relationships`].
    pub async fn add_actor_relationships(&self, links: &[ActorRelationship<'_>]) -> Result<()> {
        let mut encoded = Vec::with_capacity(links.len());
        for link in links {
            crate::graphql::validate_collection_identifier(link.collection)?;
            encoded.push((
                link.collection.to_owned(),
                link.doc_id.to_owned(),
                link.relation.to_owned(),
                link.actor.as_str().to_owned(),
            ));
        }
        self.stage_relationships(encoded).await
    }

    async fn stage_relationships(
        &self,
        encoded: Vec<(String, String, String, String)>,
    ) -> Result<()> {
        if encoded.is_empty() {
            return Ok(());
        }
        #[cfg(any(test, feature = "test-fixtures"))]
        super::fault_injection::record_statement(self.operation, "acp relationships");
        #[cfg(feature = "embedded-node")]
        let collections: Vec<String> = encoded
            .iter()
            .map(|(collection, ..)| collection.clone())
            .collect();
        if self.has_pack_interpreter() {
            for (collection, doc_id, relation, target) in &encoded {
                let relationship = super::pack_interpreter::relationship(
                    collection, doc_id, relation, target, false,
                )?;
                self.apply_pack_interpreter_relationship(relationship)
                    .await?;
            }
            return Ok(());
        }
        #[cfg(any(test, feature = "test-fixtures"))]
        for (collection, _, relation, _) in &encoded {
            super::change_fault::before_relationship_change_for_test(
                self.operation,
                collection,
                relation,
                false,
            )?;
        }
        match &self.backend {
            #[cfg(feature = "embedded-node")]
            TxnBackend::Embedded {
                node,
                handle,
                identity,
                native_operations,
                ..
            } => {
                let actor = identity
                    .as_ref()
                    .ok_or(ConfigClientError::RelationshipActorRequired)?;
                let credential = crate::config_client::user_write::signer_credential(
                    node,
                    crate::config_client::user_write::author_of(
                        node,
                        actor.as_str(),
                        self.managed_agent_signer().is_some(),
                    ),
                    crate::config_client::user_write::Carrier::Direct,
                    crate::config_client::user_write::WriteKind::Update,
                    actor.as_str(),
                    self.presented_delegation.as_ref(),
                )?;
                let context = match credential {
                    defra_node::SignerCredential::Delegation(token) => self
                        .request_context(Some(actor.clone()))
                        .with_bearer(Some(actor.to_string()), Some(token)),
                    defra_node::SignerCredential::None
                    | defra_node::SignerCredential::RequestBound(_) => {
                        self.request_context(Some(actor.clone()))
                    }
                };
                let node = Arc::clone(node);
                let handle = handle.clone();
                execute_owned_native(
                    async move {
                        for (collection, doc_id, relation, target) in encoded {
                            node.add_dac_actor_relationship_for_in_txn(
                                &handle,
                                &context,
                                &collection,
                                &doc_id,
                                &relation,
                                &target,
                            )
                            .await?;
                        }
                        Ok::<_, defra_node::Error>(())
                    },
                    Arc::clone(native_operations),
                    self.operation,
                )
                .await?
                .map_err(native_relationship_error)?;
                self.record_access_change(collections.iter().map(String::as_str));
                Ok(())
            }
            TxnBackend::Http {
                endpoint,
                id,
                client,
            } => {
                if endpoint.is_anonymous() || endpoint.principal_did.is_none() {
                    return Err(ConfigClientError::RelationshipActorRequired);
                }
                let url = format!(
                    "{}/acp/document/relationships",
                    graphql_api_base(endpoint.url())?
                );
                let bodies: Vec<Value> = encoded
                    .into_iter()
                    .map(|(collection, doc_id, relation, target)| {
                        json!({
                            "collection": collection,
                            "doc_id": doc_id,
                            "relation": relation,
                            "target_actor": target,
                        })
                    })
                    .collect();
                let response = endpoint
                    .authorize_in_transaction(
                        client.request(net::http::Method::POST, url).json(&bodies),
                        id,
                    )?
                    .send()
                    .await?;
                let status = response.status();
                if !status.is_success() {
                    return Err(ConfigClientError::refused_relationship(
                        endpoint,
                        status,
                        response.text().await?,
                    ));
                }
                Ok(())
            }
        }
    }

    /// Remove a resource relationship in this transaction.
    pub async fn delete_resource_relationship(
        &self,
        collection: &str,
        doc_id: &str,
        relation: &str,
        target_resource: &str,
        target_doc_id: &str,
    ) -> Result<()> {
        let target = super::super::relationships::resource_target(target_resource, target_doc_id)?;
        self.change_document_relationship(collection, doc_id, relation, &target, true)
            .await
    }

    /// Stage a relationship to a named native entity set in this transaction.
    pub async fn add_entity_set_relationship(
        &self,
        collection: &str,
        doc_id: &str,
        relation: &str,
        target_resource: &str,
        target_doc_id: &str,
        target_relation: &str,
    ) -> Result<()> {
        let target = super::super::relationships::entity_set_target(
            target_resource,
            target_doc_id,
            target_relation,
        )?;
        self.change_document_relationship(collection, doc_id, relation, &target, false)
            .await
    }

    /// Remove a relationship to a named native entity set in this transaction.
    pub async fn delete_entity_set_relationship(
        &self,
        collection: &str,
        doc_id: &str,
        relation: &str,
        target_resource: &str,
        target_doc_id: &str,
        target_relation: &str,
    ) -> Result<()> {
        let target = super::super::relationships::entity_set_target(
            target_resource,
            target_doc_id,
            target_relation,
        )?;
        self.change_document_relationship(collection, doc_id, relation, &target, true)
            .await
    }

    /// The staged records are supplied by the trusted host while its plugin
    /// store lease is held; the request actor remains the transaction owner.
    #[cfg(feature = "embedded-node")]
    pub async fn stage_plugin_delete_roots(
        &self,
        previous: &[crate::local::ProjectedPlugin],
        installed: &[crate::local::ProjectedPlugin],
    ) -> Result<()> {
        use crate::local::plugin_delete_source as source;
        if !previous
            .iter()
            .chain(installed)
            .any(|record| record.deletes)
        {
            return Ok(());
        }
        let node_did = match &self.backend {
            TxnBackend::Embedded { node, .. } => node.node_identity_did().map(str::to_owned),
            // A client-signed transaction on the node's own loopback endpoint
            // or on a runtime that names its Node.
            TxnBackend::Http { endpoint, .. } => self
                .loopback_node
                .as_ref()
                .and_then(|node| node.node_identity_did())
                .or_else(|| endpoint.runtime_node_did())
                .map(str::to_owned),
        }
        .ok_or(ConfigClientError::LocalAccessRequired)?;
        let node_did = node_did.as_str();
        let roots = |records: &[crate::local::ProjectedPlugin]| {
            let mut roots = std::collections::BTreeSet::new();
            for record in records {
                if !record.deletes {
                    continue;
                }
                for pin in [None, Some(record.digest.as_str())] {
                    roots.insert(source::root(node_did, &record.coordinate, pin));
                }
            }
            roots
        };
        let before = roots(previous);
        let after = roots(installed);
        let mut edges = Vec::new();
        for root in before.difference(&after) {
            edges.push(query::txn::SourcePermission {
                permission: acp::NodePermission::DocumentDelete.as_str().to_owned(),
                parent_source: None,
                subject_kind: "source".into(),
                subject: root.clone(),
                delete: true,
            });
        }
        for root in after {
            edges.push(query::txn::SourcePermission {
                permission: acp::NodePermission::DocumentDelete.as_str().to_owned(),
                parent_source: Some(source::index(node_did)),
                subject_kind: "source".into(),
                subject: root.clone(),
                delete: false,
            });
            edges.push(query::txn::SourcePermission {
                permission: acp::NodePermission::DocumentDelete.as_str().to_owned(),
                parent_source: None,
                subject_kind: "source".into(),
                subject: root,
                delete: false,
            });
        }
        match &self.backend {
            TxnBackend::Embedded {
                node,
                handle,
                identity,
                native_operations,
                ..
            } => {
                let actor = identity
                    .as_ref()
                    .ok_or(ConfigClientError::RelationshipActorRequired)?;
                // The node owns the transaction; native NAC judges each changing
                // edge against the explicit actor and admits an unchanged one without
                // authority (Lean `Configuration.sourceChangeAllowed`).
                let context = self.request_context(Some(actor.clone()));
                let node = std::sync::Arc::clone(node);
                let handle = handle.clone();
                execute_owned_native(
                    async move {
                        for edge in edges {
                            node.change_nac_source_permission_for_in_txn(&handle, &context, &edge)
                                .await?;
                        }
                        Ok::<_, defra_node::Error>(())
                    },
                    std::sync::Arc::clone(native_operations),
                    self.operation,
                )
                .await?
                .map_err(|error| ConfigClientError::Node(Box::new(error)))
            }
            // The node's own source-permission route stages each edge in this
            // transaction and judges it against the signed caller, as above.
            TxnBackend::Http {
                endpoint,
                id,
                client,
            } => {
                if endpoint.is_anonymous() || endpoint.principal_did.is_none() {
                    return Err(ConfigClientError::RelationshipActorRequired);
                }
                let url = format!(
                    "{}/acp/node/source-permission",
                    graphql_api_base(endpoint.url())?
                );
                for edge in edges {
                    let response = endpoint
                        .authorize_in_transaction(
                            client
                                .request(net::http::Method::POST, url.clone())
                                .json(&edge),
                            id,
                        )?
                        .send()
                        .await?;
                    let status = response.status();
                    if !status.is_success() {
                        return Err(ConfigClientError::refused_relationship(
                            endpoint,
                            status,
                            response.text().await?,
                        ));
                    }
                }
                Ok(())
            }
        }
    }

    /// Stage an actor relationship in this transaction.
    pub async fn add_actor_relationship(
        &self,
        collection: &str,
        doc_id: &str,
        relation: &str,
        target: &identity::Did,
    ) -> Result<()> {
        self.change_document_relationship(collection, doc_id, relation, target.as_str(), false)
            .await
    }

    /// A delegated client can withdraw a session share through native ACP.
    pub async fn delete_session_grant(
        &self,
        doc_id: &str,
        role: gents_protocol::operations::session::SessionAccessRole,
        subject: &identity::Did,
    ) -> Result<()> {
        if !session_grant_removal(self.client_authorization.is_some(), role.as_str()) {
            return Err(ConfigClientError::TransactionAuthorizationUnsupported);
        }
        self.delete_actor_relationship("AgentSession", doc_id, role.as_str(), subject)
            .await
    }

    /// Stage an actor relationship removal in this transaction.
    pub async fn delete_actor_relationship(
        &self,
        collection: &str,
        doc_id: &str,
        relation: &str,
        target: &identity::Did,
    ) -> Result<()> {
        self.change_document_relationship(collection, doc_id, relation, target.as_str(), true)
            .await
    }

    pub(super) async fn change_document_relationship(
        &self,
        collection: &str,
        doc_id: &str,
        relation: &str,
        target: &str,
        delete: bool,
    ) -> Result<()> {
        crate::graphql::validate_collection_identifier(collection)?;
        if self.has_pack_interpreter() {
            let relationship = super::pack_interpreter::relationship(
                collection, doc_id, relation, target, delete,
            )?;
            return self.apply_pack_interpreter_relationship(relationship).await;
        }
        self.change_document_relationship_unchecked(collection, doc_id, relation, target, delete)
            .await
    }

    #[inline(never)]
    pub(super) fn change_document_relationship_unchecked<'a>(
        &'a self,
        collection: &'a str,
        doc_id: &'a str,
        relation: &'a str,
        target: &'a str,
        delete: bool,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            #[cfg(any(test, feature = "test-fixtures"))]
            super::change_fault::before_relationship_change_for_test(
                self.operation,
                collection,
                relation,
                delete,
            )?;
            match &self.backend {
                #[cfg(feature = "embedded-node")]
                TxnBackend::Embedded {
                    node,
                    handle,
                    identity,
                    native_operations,
                    ..
                } => {
                    let actor = identity
                        .as_ref()
                        .ok_or(ConfigClientError::RelationshipActorRequired)?;
                    let credential = crate::config_client::user_write::signer_credential(
                        node,
                        crate::config_client::user_write::author_of(
                            node,
                            actor.as_str(),
                            self.managed_agent_signer().is_some(),
                        ),
                        crate::config_client::user_write::Carrier::Direct,
                        if delete {
                            crate::config_client::user_write::WriteKind::Delete
                        } else {
                            crate::config_client::user_write::WriteKind::Update
                        },
                        actor.as_str(),
                        self.presented_delegation.as_ref(),
                    )?;
                    let context = match credential {
                        defra_node::SignerCredential::Delegation(token) => self
                            .request_context(Some(actor.clone()))
                            .with_bearer(Some(actor.to_string()), Some(token)),
                        defra_node::SignerCredential::None
                        | defra_node::SignerCredential::RequestBound(_) => {
                            self.request_context(Some(actor.clone()))
                        }
                    };
                    let node = Arc::clone(node);
                    let handle = handle.clone();
                    let (collection_owned, doc_id_owned, relation_owned, target_owned) = (
                        collection.to_owned(),
                        doc_id.to_owned(),
                        relation.to_owned(),
                        target.to_owned(),
                    );
                    let (c, d, r, t) = (
                        collection_owned.clone(),
                        doc_id_owned.clone(),
                        relation_owned.clone(),
                        target_owned.clone(),
                    );
                    let native_context = context.clone();
                    execute_owned_native(
                        async move {
                            if delete {
                                node.delete_dac_actor_relationship_for_in_txn(
                                    &handle,
                                    &native_context,
                                    &c,
                                    &d,
                                    &r,
                                    &t,
                                )
                                .await
                            } else {
                                node.add_dac_actor_relationship_for_in_txn(
                                    &handle,
                                    &native_context,
                                    &c,
                                    &d,
                                    &r,
                                    &t,
                                )
                                .await
                            }
                        },
                        Arc::clone(native_operations),
                        self.operation,
                    )
                    .await?
                    .map_err(native_relationship_error)?;
                    self.record_access_change([collection]);
                    if delete {
                        self.record_staged_revocation(
                            crate::config_client::relationship_fence::StagedRevocation {
                                tuple:
                                    crate::config_client::relationship_fence::RelationshipTuple {
                                        collection: collection_owned,
                                        doc_id: doc_id_owned,
                                        relation: relation_owned,
                                        target: target_owned,
                                    },
                                context,
                            },
                        );
                    }
                }
                TxnBackend::Http {
                    endpoint,
                    id,
                    client,
                } => {
                    if endpoint.is_anonymous() || endpoint.principal_did.is_none() {
                        return Err(ConfigClientError::RelationshipActorRequired);
                    }
                    let url = format!(
                        "{}/acp/document/relationship",
                        graphql_api_base(endpoint.url())?
                    );
                    let method = if delete {
                        net::http::Method::DELETE
                    } else {
                        net::http::Method::POST
                    };
                    let response = endpoint.authorize_in_transaction(client.request(method, url).json(&json!({
                    "collection": collection, "doc_id": doc_id, "relation": relation, "target_actor": target,
                })), id)?.send().await?;
                    let status = response.status();
                    if !status.is_success() {
                        return Err(ConfigClientError::refused_relationship(
                            endpoint,
                            status,
                            response.text().await?,
                        ));
                    }
                }
            }
            Ok(())
        })
    }

    #[cfg(feature = "embedded-node")]
    pub async fn actor_holds_document_permission(
        &self,
        actor: &identity::Did,
        collection: &str,
        doc_ids: &[String],
        mode: defra_node::DocumentAccessMode,
    ) -> Result<bool> {
        let observed = self
            .observe_document_access(actor, collection, doc_ids, mode)
            .await?;
        if observed.len() != doc_ids.len() {
            return Err(ConfigClientError::PermissionObservationMissing);
        }
        Ok(observed.into_iter().all(document_permission_granted))
    }

    /// Whether this transaction's actor holds ACP `nodes#update` on `node_did`.
    /// On embedded nodes this checks the pure named ACP `nodes#update` capability;
    /// over HTTP it checks the `nodes#administrator` relation via DefraDB's
    /// `GET /api/v0/acp/document/relationship` (the sole non-owner relation
    /// granting `nodes#update` in `agent_ownership_policy_v2.yaml`) and falls
    /// back to cryptographic `Node` ownership via `POST /api/v0/acp/document/is-owner`.
    pub async fn caller_holds_node_update(&self, node_did: &str) -> Result<bool> {
        let Some(actor_did) = self.actor_did() else {
            return Ok(false);
        };
        #[cfg(feature = "embedded-node")]
        let Ok(actor) = identity::Did::new(actor_did) else {
            return Ok(false);
        };
        #[cfg(not(feature = "embedded-node"))]
        if identity::Did::new(actor_did).is_err() {
            return Ok(false);
        }
        let query = format!(
            r#"{{ Node(filter: {{ node_did: {{ _eq: "{}" }} }}, limit: 1) {{ _docID }} }}"#,
            crate::graphql::escape_graphql_string(node_did)
        );
        let response = match self.execute(&query).await {
            Ok(resp) => resp,
            Err(error) if crate::config_client::TransactionFailure::permission_denied(&error) => {
                return Ok(false);
            }
            Err(error) => return Err(error),
        };
        let Some(node_doc_id) =
            gents_protocol::graphql::graphql_rows_from_response(&response, "Node")
                .first()
                .and_then(|row| row.get("_docID"))
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        else {
            return Ok(false);
        };
        #[cfg(feature = "embedded-node")]
        if matches!(self.backend, TxnBackend::Embedded { .. }) {
            return self
                .actor_holds_document_permission(
                    &actor,
                    "Node",
                    std::slice::from_ref(&node_doc_id),
                    defra_node::DocumentAccessMode::Named {
                        permission: "update".to_owned(),
                        node_permission: acp::nac::NodePermission::DocumentUpdate,
                    },
                )
                .await;
        }
        #[cfg(feature = "embedded-node")]
        let TxnBackend::Http {
            endpoint,
            id,
            client,
        } = &self.backend
        else {
            return Ok(false);
        };
        #[cfg(not(feature = "embedded-node"))]
        let TxnBackend::Http {
            endpoint,
            id,
            client,
        } = &self.backend;
        {
            if !id.is_empty() {
                let owners = self
                    .document_owners("Node", std::slice::from_ref(&node_doc_id))
                    .await?;
                if owners.into_iter().any(|obs| {
                    obs.visible
                        && obs
                            .owner
                            .as_ref()
                            .is_some_and(|did| did.as_str() == actor_did)
                }) {
                    return Ok(true);
                }
            }
            let url = format!(
                "{}/acp/document/relationship",
                graphql_api_base(endpoint.url())?
            );
            let relations: &[&str] = if id.is_empty() {
                &["owner", "administrator"]
            } else {
                &["administrator"]
            };
            for &relation in relations {
                let rel_response = endpoint
                    .send_resolving(|endpoint| {
                        endpoint.authorize(client.get(&url).query(&[
                            ("collection", "Node"),
                            ("docID", node_doc_id.as_str()),
                            ("relation", relation),
                            ("targetActor", actor_did),
                        ]))
                    })
                    .await??;
                if rel_response.status().is_success() {
                    if rel_response.json::<bool>().await.unwrap_or(false) {
                        return Ok(true);
                    }
                    continue;
                }
                if matches!(
                    rel_response.status(),
                    net::http::StatusCode::BAD_REQUEST
                        | net::http::StatusCode::FORBIDDEN
                        | net::http::StatusCode::UNAUTHORIZED
                ) {
                    continue;
                }
                rel_response.error_for_status()?;
            }
            Ok(false)
        }
    }

    /// Returns the non-empty `tenant_id` of the calling managed Agent when this
    /// transaction is running as a tenant-bounded Agent, or `None` for node-tier
    /// actors (`AdminUser`, `AdminEngineer`, node-tier Agents).
    pub async fn caller_agent_tenant_id(&self, node_did: &str) -> Result<Option<String>> {
        let Some(actor_did) = self.actor_did() else {
            return Ok(None);
        };
        #[cfg(feature = "embedded-node")]
        if let Some(node) = self.local_node() {
            let tier = crate::identity::resolve_agent_tier(node, node_did, actor_did)
                .await
                .map_err(|error| match error {
                    crate::identity::TenantError::Store(store_err) => store_err,
                    other => ConfigClientError::Node(Box::new(defra_node::Error::Io(
                        std::io::Error::other(other.to_string()),
                    ))),
                })?;
            return Ok(tier.tenant_id.filter(|tid| !tid.is_empty()));
        }
        let query = format!(
            r#"{{ Agent(filter: {{ node_did: {{ _eq: "{}" }}, agent_did: {{ _eq: "{}" }} }}, limit: 1) {{ tenant_id }} }}"#,
            crate::graphql::escape_graphql_string(node_did),
            crate::graphql::escape_graphql_string(actor_did),
        );
        let response = match self.execute(&query).await {
            Ok(resp) => resp,
            Err(error) if crate::config_client::TransactionFailure::permission_denied(&error) => {
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        Ok(
            gents_protocol::graphql::graphql_rows_from_response(&response, "Agent")
                .first()
                .and_then(|row| row.get("tenant_id"))
                .and_then(serde_json::Value::as_str)
                .filter(|tid| !tid.is_empty())
                .map(str::to_owned),
        )
    }

    /// Whether this transaction's actor may create a node-tier (`tenant_id == ""`)
    /// document in a tenant-scoped collection. Requires ACP `nodes#update` on
    /// NAC-enabled homes, except that a verified node-tier Agent (whose `Agent`
    /// doc has `tenant_id == ""` and is owned by a `nodes#update` actor) may
    /// create non-`Agent` self-config documents when `allow_node_tier_agent` is
    /// `true`.
    pub async fn caller_may_create_node_tier_config(
        &self,
        node_did: &str,
        allow_node_tier_agent: bool,
    ) -> Result<bool> {
        let Some(actor_did) = self.actor_did() else {
            return Ok(true);
        };
        if actor_did == node_did {
            return Ok(true);
        }
        #[cfg(feature = "embedded-node")]
        if let Some(node) = self.local_node() {
            if node.nac_manager().owner().await.is_none() {
                return Ok(true);
            }
        }
        if self.caller_holds_node_update(node_did).await? {
            return Ok(true);
        }
        if allow_node_tier_agent {
            #[cfg(feature = "embedded-node")]
            if let Some(node) = self.local_node() {
                return Ok(
                    crate::identity::resolve_agent_tier(node, node_did, actor_did)
                        .await
                        .is_ok_and(|tier| !tier.is_tenant_bounded()),
                );
            }
            let query = format!(
                r#"{{ Agent(filter: {{ node_did: {{ _eq: "{}" }}, agent_did: {{ _eq: "{}" }} }}, limit: 1) {{ _docID tenant_id }} }}"#,
                crate::graphql::escape_graphql_string(node_did),
                crate::graphql::escape_graphql_string(actor_did),
            );
            let response = match self.execute(&query).await {
                Ok(resp) => resp,
                Err(error)
                    if crate::config_client::TransactionFailure::permission_denied(&error) =>
                {
                    return Ok(false);
                }
                Err(error) => return Err(error),
            };
            let rows = gents_protocol::graphql::graphql_rows_from_response(&response, "Agent");
            if let Some(row) = rows.first() {
                let tid = row
                    .get("tenant_id")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("");
                if tid.is_empty() {
                    if let Some(agent_doc_id) =
                        row.get("_docID").and_then(serde_json::Value::as_str)
                    {
                        let owners = self
                            .document_owners(
                                "Agent",
                                std::slice::from_ref(&agent_doc_id.to_owned()),
                            )
                            .await?;
                        let self_owned = owners.iter().any(|obs| {
                            obs.owner
                                .as_ref()
                                .is_some_and(|did| did.as_str() == actor_did)
                        });
                        return Ok(!self_owned);
                    }
                }
            }
        }
        Ok(false)
    }

    /// Privileged access observation in this transaction's snapshot.
    /// The caller authenticates `subject` and restricts access to this method;
    /// observing access does not authenticate the subject or change the actor.
    #[cfg(feature = "embedded-node")]
    pub async fn observe_document_access(
        &self,
        subject: &identity::Did,
        collection: &str,
        doc_ids: &[String],
        mode: defra_node::DocumentAccessMode,
    ) -> Result<Vec<defra_node::DocumentAccessDecision>> {
        crate::graphql::validate_collection_identifier(collection)?;
        let TxnBackend::Embedded {
            node,
            handle,
            native_operations,
            ..
        } = &self.backend
        else {
            return Err(ConfigClientError::TransactionAuthorizationUnsupported);
        };
        let node = Arc::clone(node);
        let handle = handle.clone();
        let subject = subject.clone();
        let collection = collection.to_owned();
        let doc_ids = doc_ids.to_vec();
        execute_owned_native(
            async move {
                if doc_ids.is_empty() {
                    return node
                        .observe_document_access_in_txn(
                            &handle,
                            &collection,
                            &doc_ids,
                            subject,
                            mode,
                        )
                        .await;
                }
                let mut decisions = Vec::with_capacity(doc_ids.len());
                for batch in doc_ids.chunks(query::owners::MAX_OWNER_OBSERVATIONS) {
                    decisions.extend(
                        node.observe_document_access_in_txn(
                            &handle,
                            &collection,
                            batch,
                            subject.clone(),
                            mode.clone(),
                        )
                        .await?,
                    );
                }
                Ok(decisions)
            },
            Arc::clone(native_operations),
            self.operation,
        )
        .await?
        .map_err(native_observation_error)
    }

    /// The native observations for a destructive admin decision
    /// (`Identity.Configuration.destructiveAdminDecision`): whether native NAC
    /// is enabled and whether it reports this transaction's actor as admin.
    /// Every available read is ACP-filtered. It confers no authority, and
    /// every write it gates is still checked natively. Over HTTP, NAC status
    /// and the admin relation are read as the caller; a caller native refuses
    /// either observation is refused.
    pub async fn destructive_authority(&self) -> Result<super::super::DestructiveAuthority> {
        #[cfg(feature = "embedded-node")]
        let (node, native_operations) = match &self.backend {
            TxnBackend::Embedded {
                node,
                native_operations,
                ..
            } => (node, native_operations),
            TxnBackend::Http { endpoint, .. } => {
                let access = super::super::ConfigAccess::Graphql((*endpoint).clone());
                return Ok(super::super::DestructiveAuthority {
                    nac_enabled: access.nac_enabled().await?,
                    admin: access.actor_is_native_admin().await?,
                    inventory: super::super::InventoryRead::AcpFiltered,
                });
            }
        };
        #[cfg(not(feature = "embedded-node"))]
        {
            let TxnBackend::Http { endpoint, .. } = &self.backend;
            let access = super::super::ConfigAccess::Graphql((*endpoint).clone());
            return Ok(super::super::DestructiveAuthority {
                nac_enabled: access.nac_enabled().await?,
                admin: access.actor_is_native_admin().await?,
                inventory: super::super::InventoryRead::AcpFiltered,
            });
        }
        #[cfg(feature = "embedded-node")]
        {
            let actor = identity::Did::new(
                self.actor_did()
                    .ok_or(ConfigClientError::NodePermissionActorRequired)?,
            )
            .map_err(ConfigClientError::NodePermissionIdentity)?;
            let node = Arc::clone(node);
            let (nac_enabled, admin) = execute_owned_native(
                async move {
                    let nac = Arc::clone(node.nac_manager());
                    crate::node_scope::on_pool(&node, move || async move {
                        let enabled = nac.is_enabled().await;
                        nac.is_admin(&actor).await.map(|admin| (enabled, admin))
                    })
                    .await
                },
                Arc::clone(native_operations),
                self.operation,
            )
            .await?
            .map_err(|error| ConfigClientError::Node(Box::new(error)))?
            .map_err(|source| ConfigClientError::NativeAdminObservation(Box::new(source)))?;
            Ok(super::super::DestructiveAuthority {
                nac_enabled,
                admin,
                inventory: super::super::InventoryRead::AcpFiltered,
            })
        }
    }

    /// Whether this transaction's actor holds `permission` natively, as NAC
    /// reports it. NAC not enabled violates the runtime invariant
    /// (`Identity.NodeProvisioning.runtimeMayStart`), so it holds nothing then
    /// rather than everything. An observation only: every operation it gates
    /// is still checked natively.
    pub async fn actor_holds_node_permission(
        &self,
        permission: super::super::NodePermission,
    ) -> Result<bool> {
        #[cfg(feature = "embedded-node")]
        {
            let TxnBackend::Embedded {
                node,
                native_operations,
                ..
            } = &self.backend
            else {
                return Err(ConfigClientError::TransactionAuthorizationUnsupported);
            };
            let actor = identity::Did::new(
                self.actor_did()
                    .ok_or(ConfigClientError::NodePermissionActorRequired)?,
            )
            .map_err(ConfigClientError::NodePermissionIdentity)?;
            let node = Arc::clone(node);
            execute_owned_native(
                async move {
                    let nac = Arc::clone(node.nac_manager());
                    crate::node_scope::on_pool(&node, move || async move {
                        if !nac.is_enabled().await {
                            return Ok(false);
                        }
                        nac.check_permission(&actor, permission).await
                    })
                    .await
                },
                Arc::clone(native_operations),
                self.operation,
            )
            .await?
            .map_err(|error| ConfigClientError::Node(Box::new(error)))?
            .map_err(|source| ConfigClientError::NativePermissionObservation(Box::new(source)))
        }
        #[cfg(not(feature = "embedded-node"))]
        {
            let _ = permission;
            Err(ConfigClientError::TransactionAuthorizationUnsupported)
        }
    }

    /// Execute exactly once inside this snapshot; conflict replay is the outer `transact` owner's job.
    pub async fn execute(&self, document: &str) -> Result<Value> {
        self.execute_with_variables(document, &json!({})).await
    }

    /// The invocation actor must be the transaction actor. This checks context
    /// integrity only; native DefraDB policies decide document authorization.
    pub fn validate_effect_actor(&self, actor: &identity::Did) -> Result<()> {
        let matches = match &self.backend {
            #[cfg(feature = "embedded-node")]
            TxnBackend::Embedded { node, identity, .. } => {
                if node.node_identity_did() == Some(actor.as_str()) {
                    return Err(ConfigClientError::RuntimeDocumentActor);
                }
                identity.as_ref() == Some(actor)
            }
            TxnBackend::Http { endpoint, .. } => {
                endpoint.principal_did.as_deref() == Some(actor.as_str())
            }
        };
        if !matches {
            return Err(ConfigClientError::TransactionActorMismatch);
        }
        Ok(())
    }

    /// Execute a rendered read or write inside this snapshot.
    pub async fn run(&self, rendered: &gents_protocol::document_query::Rendered) -> Result<Value> {
        self.execute_with_variables(&rendered.document, &rendered.variables)
            .await
    }

    /// Reads what is committed now, as the transaction's actor but outside its
    /// snapshot, so nothing the read returned is validated at commit. Only a
    /// fact no later write changes may be read here, such as the document an
    /// immutable unique key names; a document this transaction staged is not
    /// seen.
    ///
    /// External premise (the pinned DefraDB): a filtered read inside the
    /// transaction validates the fields it read, and the first write of a field
    /// its document did not hold yet counts as a change of them.
    pub async fn run_committed(
        &self,
        rendered: &gents_protocol::document_query::Rendered,
    ) -> Result<Value> {
        graphql::ensure_query_document(&rendered.document)?;
        #[cfg(any(test, feature = "test-fixtures"))]
        super::fault_injection::record_statement(self.operation, &rendered.document);
        match &self.backend {
            TxnBackend::Http { endpoint, .. } => {
                super::super::post_graphql_with_variables(
                    endpoint,
                    &rendered.document,
                    &rendered.variables,
                )
                .await
            }
            #[cfg(feature = "embedded-node")]
            TxnBackend::Embedded {
                node,
                identity,
                agent_signer,
                native_operations,
                ..
            } => {
                let node = Arc::clone(node);
                let rendered = rendered.clone();
                let context = self.request_context(identity.clone());
                let managed_agent = agent_signer.is_some();
                let operation = self.operation.unwrap_or_default();
                let response = execute_owned_native(
                    async move {
                        super::super::ConfigAccess::execute_local_read(
                            &node,
                            &rendered.document,
                            Some(rendered.variables),
                            operation,
                            context,
                            managed_agent,
                        )
                        .await
                    },
                    Arc::clone(native_operations),
                    self.operation,
                )
                .await??;
                if response.has_errors() {
                    return Err(retry::transaction_storage_failure(
                        ConfigClientError::EmbeddedGraphqlErrors {
                            errors: response.errors,
                        },
                    ));
                }
                Ok(crate::graphql::into_data_envelope(response.data))
            }
        }
    }

    /// Execute with typed GraphQL variables. JSON scalar payloads retain
    /// arbitrary keys and nested empty arrays; ordinary nillable list fields
    /// remain the caller's responsibility.
    pub async fn execute_with_variables(&self, document: &str, variables: &Value) -> Result<Value> {
        self.execute_with_access(document, variables, false).await
    }

    pub async fn execute_for_decision(&self, document: &str, variables: &Value) -> Result<Value> {
        graphql::ensure_query_document(document)?;
        #[cfg(feature = "embedded-node")]
        {
            if !matches!(self.backend, TxnBackend::Embedded { .. }) {
                return Err(ConfigClientError::EmbeddedAccessRequired);
            }
            super::super::decision_read::decided(
                self.execute_with_access(document, variables, true).await,
            )
        }
        #[cfg(not(feature = "embedded-node"))]
        {
            let _ = variables;
            Err(ConfigClientError::EmbeddedAccessRequired)
        }
    }

    #[inline(never)]
    fn execute_with_access<'a>(
        &'a self,
        document: &'a str,
        variables: &'a Value,
        strict: bool,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            if !variables.is_object() {
                return Err(ConfigClientError::VariablesNotObject);
            }
            #[cfg(any(test, feature = "test-fixtures"))]
            super::fault_injection::record_statement(self.operation, document);
            if self.has_pack_interpreter() {
                graphql::ensure_query_document(document)?;
                if let TxnBackend::Http { endpoint, .. } = &self.backend {
                    if let Some(replay) = &endpoint.pack_replay {
                        return Ok(replay.0.read(document, variables).await?);
                    }
                }
            }
            #[cfg(any(test, feature = "test-fixtures"))]
            if document.trim_start().starts_with("mutation")
                && operation_query_timeout_once_for_test(self.operation)
            {
                return Err(ConfigClientError::EmbeddedGraphqlErrors {
                    errors: vec![query::QueryResponseError::new(
                        "query execution timed out after 30 seconds; raise or turn off the node's query timeout: api.query_timeout",
                    )],
                });
            }
            #[cfg(all(feature = "embedded-node", any(test, feature = "test-fixtures")))]
            if operation_execute_caller_timeout_once_for_test(self.operation) {
                if let TxnBackend::Embedded {
                    native_operations, ..
                } = &self.backend
                {
                    native_operations.abandon_for_test();
                }
                return Err(super::native::native_operation_abandoned(
                    ConfigClientError::ExecuteCallerTimeout,
                ));
            }
            #[cfg(any(test, feature = "test-fixtures"))]
            if !document.trim_start().starts_with("mutation")
                && SUCCESSFUL_MUTATION_FAULT
                    .try_with(|fault| {
                        fault
                            .read_storage_failure
                            .is_some_and(|m| document.contains(m))
                    })
                    .unwrap_or(false)
            {
                return Err(retry::transaction_storage_failure(
                    ConfigClientError::InjectedReadStorageFailure,
                ));
            }
            if matches!(&self.backend, TxnBackend::Http { endpoint, .. } if endpoint.client_signed_agent_creates)
                && !super::super::client_signed_agent::ordinary_mutation_allowed(
                    true,
                    is_mutation(document, Some(variables))?,
                )
            {
                return Err(ConfigClientError::ClientUnsignedMutationUnsupported);
            }
            let response = match &self.backend {
                TxnBackend::Http {
                    endpoint,
                    id,
                    client,
                } => {
                    let _ = strict;
                    graphql::txn_execute(endpoint, id, client, document, variables)
                        .await
                        .map_err(retry::transaction_storage_failure)?
                }
                #[cfg(feature = "embedded-node")]
                TxnBackend::Embedded {
                    identity,
                    agent_signer,
                    ..
                } => {
                    let started = Instant::now();
                    let context = self.request_context(identity.clone());
                    let context = if is_mutation(document, Some(variables))? {
                        context.with_dac_bypass_denied()
                    } else if strict {
                        context.with_strict_access_reads()
                    } else {
                        context
                    };
                    let result = self
                        .request_in_txn(
                            document,
                            Some(variables.clone()),
                            identity.clone(),
                            context,
                            agent_signer.as_deref().cloned(),
                        )
                        .await;
                    record_slow_native_statement(
                        self.operation,
                        "execute",
                        document,
                        started.elapsed(),
                    );
                    let response = result?;
                    if response.is_transaction_conflict() {
                        return Err(retry::transaction_conflict(ConflictSource::StructuredCode));
                    }
                    if response.has_errors() {
                        return Err(retry::transaction_storage_failure(
                            ConfigClientError::EmbeddedGraphqlErrors {
                                errors: response.errors,
                            },
                        ));
                    }
                    crate::graphql::into_data_envelope(response.data)
                }
            };
            if document.trim_start().starts_with("mutation") {
                self.affected_documents
                    .fetch_add(graphql::affected_documents(&response), Ordering::Relaxed);
                #[cfg(any(test, feature = "test-fixtures"))]
                after_successful_mutation_for_test(self.operation).await?;
            }
            Ok(response)
        })
    }

    /// The relationships committed on a document, read as this transaction's
    /// actor, which must own the document or manage its relations. The read
    /// is outside this transaction's snapshot: relationships it staged are not
    /// listed. Embedded only.
    #[cfg(feature = "embedded-node")]
    pub async fn committed_document_relationships(
        &self,
        collection: &str,
        doc_id: &str,
    ) -> Result<Vec<acp::DocumentRelationship>> {
        crate::graphql::validate_collection_identifier(collection)?;
        let TxnBackend::Embedded { node, identity, .. } = &self.backend else {
            return Err(ConfigClientError::OwnerObservationRequiresEmbedded);
        };
        let actor = identity
            .clone()
            .ok_or(ConfigClientError::RelationshipActorRequired)?;
        node.list_dac_relationships_as(&self.request_context(Some(actor)), collection, doc_id)
            .await
            .map_err(|error| ConfigClientError::Node(Box::new(error)))
    }

    /// Runs one document in this embedded transaction, reading the sessions its
    /// rows are filed under in the same transaction.
    #[cfg(feature = "embedded-node")]
    async fn request_in_txn(
        &self,
        document: &str,
        variables: Option<Value>,
        identity: Option<identity::Did>,
        context: defra_core::RequestContext,
        agent_signer: Option<crate::identity::ManagedAgentSigner>,
    ) -> Result<defra_node::QueryResponse> {
        let TxnBackend::Embedded {
            node,
            handle,
            native_operations,
            ..
        } = &self.backend
        else {
            return Err(ConfigClientError::EmbeddedAccessRequired);
        };
        let send = |document: &str, variables: Option<Value>| {
            let mut request = QueryRequest::new(document)
                .with_identity(identity.clone())
                .with_context(context.clone());
            if let Some(variables) = variables {
                request = request.with_variables(variables);
            }
            let node = Arc::clone(node);
            let handle = handle.clone();
            let agent_signer = agent_signer.clone();
            execute_owned_native(
                async move {
                    match agent_signer {
                        Some(signer) => {
                            node.execute_request_in_txn(signer.attach(request), &handle)
                                .await
                        }
                        None => node.execute_request_in_txn(request, &handle).await,
                    }
                },
                Arc::clone(native_operations),
                self.operation,
            )
        };
        let mut response = send(document, variables).await?;
        if let (false, Some(data)) = (response.has_errors(), response.data.as_mut()) {
            let sessions = |variables| {
                let read = send(crate::filed_session::SESSIONS, Some(variables));
                async move {
                    let answer = read.await.map_err(Err)?;
                    if answer.has_errors() {
                        Err(Ok(answer.errors))
                    } else {
                        Ok(answer.data)
                    }
                }
            };
            match crate::filed_session::attach(document, data, sessions).await {
                Ok(()) => {}
                Err(Ok(errors)) => response.errors = errors,
                Err(Err(error)) => return Err(error),
            }
        }
        Ok(response)
    }

    /// Observes authenticated owners for known live documents in this exact
    /// transaction. Unknown owners cannot certify absence or completeness.
    pub async fn document_owners(
        &self,
        collection: &str,
        doc_ids: &[String],
    ) -> Result<Vec<query::owners::DocumentOwnerObservation>> {
        let actor = match &self.backend {
            #[cfg(feature = "embedded-node")]
            TxnBackend::Embedded { identity, .. } => identity
                .clone()
                .ok_or(ConfigClientError::RelationshipActorRequired)?,
            TxnBackend::Http { endpoint, .. } => identity::Did::new(
                endpoint
                    .principal_did
                    .as_deref()
                    .ok_or(ConfigClientError::RelationshipActorRequired)?,
            )
            .map_err(ConfigClientError::RelationshipTargetIdentity)?,
        };
        self.observe_document_owners(collection, doc_ids, Some(actor))
            .await
    }

    /// The documents among `doc_ids` this transaction's actor created. A
    /// transaction without an actor reads only documents nobody owns, so all
    /// of them count as its own.
    pub async fn documents_owned_by_actor(
        &self,
        collection: &str,
        doc_ids: &[String],
    ) -> Result<rapidhash::RapidHashSet<String>> {
        let Some(actor) = self.actor_did() else {
            return Ok(doc_ids.iter().cloned().collect());
        };
        let mut owned = rapidhash::RapidHashSet::default();
        for batch in doc_ids.chunks(query::owners::MAX_OWNER_OBSERVATIONS) {
            owned.extend(
                self.document_owners(collection, batch)
                    .await?
                    .into_iter()
                    .filter(|observed| {
                        observed.owner.as_ref().map(identity::Did::as_str) == Some(actor)
                    })
                    .map(|observed| observed.doc_id),
            );
        }
        Ok(owned)
    }

    /// Drops from `response`'s `collection` rows, before any of them is
    /// decoded, those [`Self::documents_owned_by_actor`] does not count as this
    /// transaction's own: another creator's row only names the identifiers it
    /// carries. Each row must select `_docID`.
    pub async fn retain_rows_owned_by_actor(
        &self,
        response: &mut Value,
        collection: &str,
    ) -> Result<()> {
        let Some((rows, doc_ids)) = identified_rows(response, collection)? else {
            return Ok(());
        };
        let owned = self.documents_owned_by_actor(collection, &doc_ids).await?;
        rows.retain(|row| row["_docID"].as_str().is_some_and(|id| owned.contains(id)));
        Ok(())
    }

    /// Who created each of `doc_ids` this transaction reads: the owner it
    /// observes or, where it observes none, the signer of the document's
    /// creation. DefraDB tells a client only whether it owns a document
    /// itself, so a client learns another creator from that signature. A
    /// document whose creator is unknown is absent.
    pub async fn document_creators(
        &self,
        collection: &str,
        doc_ids: &[String],
    ) -> Result<rapidhash::RapidHashMap<String, String>> {
        let mut creators = rapidhash::RapidHashMap::default();
        let mut unobserved = Vec::new();
        if self.actor_did().is_some() {
            for batch in doc_ids.chunks(query::owners::MAX_OWNER_OBSERVATIONS) {
                for observed in self.document_owners(collection, batch).await? {
                    match observed.owner {
                        _ if !observed.visible => {}
                        Some(owner) => {
                            creators.insert(observed.doc_id, owner.as_str().to_owned());
                        }
                        None => unobserved.push(observed.doc_id),
                    }
                }
            }
        } else {
            unobserved.extend_from_slice(doc_ids);
        }
        creators.extend(crate::provenance::document_creators(self, &unobserved).await?);
        Ok(creators)
    }

    /// Drops from `response`'s `collection` rows, before any of them is
    /// decoded, those [`Self::document_creators`] does not attribute to one of
    /// `creators`. Each row must select `_docID`.
    pub async fn retain_rows_created_by(
        &self,
        response: &mut Value,
        collection: &str,
        creators: &[&str],
    ) -> Result<()> {
        let Some((rows, doc_ids)) = identified_rows(response, collection)? else {
            return Ok(());
        };
        let created = self.document_creators(collection, &doc_ids).await?;
        rows.retain(|row| {
            row["_docID"]
                .as_str()
                .and_then(|id| created.get(id))
                .is_some_and(|creator| creators.contains(&creator.as_str()))
        });
        Ok(())
    }

    /// Checks a separately authenticated reader against known documents in this
    /// transaction's snapshot without replacing its actor or signing identity.
    /// The caller binds `reader` to its verified request, not an authored owner
    /// field. An unknown result establishes neither absence nor completeness;
    /// this read creates no document grant.
    pub async fn document_owners_as(
        &self,
        reader: &identity::Did,
        collection: &str,
        doc_ids: &[String],
    ) -> Result<Vec<query::owners::DocumentOwnerObservation>> {
        self.observe_document_owners(collection, doc_ids, Some(reader.clone()))
            .await
    }

    async fn observe_document_owners(
        &self,
        collection: &str,
        doc_ids: &[String],
        reader: Option<identity::Did>,
    ) -> Result<Vec<query::owners::DocumentOwnerObservation>> {
        crate::graphql::validate_collection_identifier(collection)?;
        if matches!(&self.backend, TxnBackend::Http { .. }) {
            let actor = reader.ok_or(ConfigClientError::RelationshipActorRequired)?;
            let rows = self
                .http_owner_observations(collection, doc_ids, &actor)
                .await?;
            return Ok(rows
                .into_iter()
                .map(|row| query::owners::DocumentOwnerObservation {
                    doc_id: row.doc_id,
                    visible: row.visible,
                    owner: row.is_owner.then(|| actor.clone()),
                })
                .collect());
        }
        #[cfg(feature = "embedded-node")]
        {
            let TxnBackend::Embedded {
                node,
                handle,
                native_operations,
                ..
            } = &self.backend
            else {
                return Err(ConfigClientError::OwnerObservationRequiresEmbedded);
            };
            let node = Arc::clone(node);
            let handle = handle.clone();
            let collection = collection.to_owned();
            let doc_ids = doc_ids.to_vec();
            execute_owned_native(
                async move {
                    node.observe_document_owners_in_txn(&handle, &collection, &doc_ids, reader)
                        .await
                },
                Arc::clone(native_operations),
                self.operation,
            )
            .await?
            .map_err(native_observation_error)
        }
        #[cfg(not(feature = "embedded-node"))]
        {
            Err(ConfigClientError::OwnerObservationRequiresEmbedded)
        }
    }

    /// Observe only whether a normally readable document has a registered
    /// native owner, without substituting the caller for that owner. An older
    /// HTTP endpoint proves registration only when the caller is that owner.
    pub async fn document_owner_registration(
        &self,
        collection: &str,
        doc_ids: &[String],
    ) -> Result<Vec<OwnerRegistrationObservation>> {
        crate::graphql::validate_collection_identifier(collection)?;
        match &self.backend {
            TxnBackend::Http { endpoint, .. } => {
                let actor = identity::Did::new(
                    endpoint
                        .principal_did
                        .as_deref()
                        .ok_or(ConfigClientError::RelationshipActorRequired)?,
                )
                .map_err(ConfigClientError::RelationshipTargetIdentity)?;
                let rows = self
                    .http_owner_observations(collection, doc_ids, &actor)
                    .await?;
                rows.into_iter()
                    .map(|row| {
                        let registered = row.registered()?;
                        Ok(OwnerRegistrationObservation {
                            doc_id: row.doc_id,
                            visible: row.visible,
                            registered,
                        })
                    })
                    .collect()
            }
            #[cfg(feature = "embedded-node")]
            TxnBackend::Embedded { .. } => Ok(self
                .document_owners(collection, doc_ids)
                .await?
                .into_iter()
                .map(|row| OwnerRegistrationObservation {
                    doc_id: row.doc_id,
                    visible: row.visible,
                    registered: row.visible && row.owner.is_some(),
                })
                .collect()),
        }
    }

    async fn http_owner_observations(
        &self,
        collection: &str,
        doc_ids: &[String],
        actor: &identity::Did,
    ) -> Result<Vec<HttpOwnerObservation>> {
        #[cfg(feature = "embedded-node")]
        let TxnBackend::Http {
            endpoint,
            id,
            client,
        } = &self.backend
        else {
            return Err(ConfigClientError::OwnerObservationRequiresEmbedded);
        };
        #[cfg(not(feature = "embedded-node"))]
        let TxnBackend::Http {
            endpoint,
            id,
            client,
        } = &self.backend;
        if endpoint.is_anonymous() || endpoint.principal_did.as_deref() != Some(actor.as_str()) {
            return Err(ConfigClientError::OwnerObservationRequiresEmbedded);
        }
        let url = format!(
            "{}/acp/document/is-owner",
            graphql_api_base(endpoint.url())?
        );
        let response = endpoint
            .authorize_in_transaction(
                client.post(url).json(&json!({
                    "collection": collection, "doc_ids": doc_ids,
                })),
                id,
            )?
            .send()
            .await?
            .error_for_status()?;
        let response: HttpOwnerObservations = response.json().await?;
        if response.documents.len() != doc_ids.len()
            || response
                .documents
                .iter()
                .zip(doc_ids)
                .any(|(row, id)| row.doc_id != *id || row.registered().is_err())
        {
            return Err(ConfigClientError::InvalidOwnerObservation);
        }
        Ok(response.documents)
    }

    /// Transaction-bound delegated visibility is unavailable on this backend.
    pub async fn document_visibility_as(
        &self,
        _actor: identity::Did,
        _collection: &str,
        _doc_ids: &[String],
    ) -> Result<Vec<query::owners::DocumentOwnerObservation>> {
        Err(ConfigClientError::TransactionAuthorizationUnsupported)
    }

    pub async fn collection_version(&self, collection: &str) -> Result<Option<Value>> {
        crate::graphql::validate_collection_identifier(collection)?;
        match &self.backend {
            #[cfg(feature = "embedded-node")]
            TxnBackend::Embedded { node, .. } => node
                .get_collection(collection)?
                .map(serde_json::to_value)
                .transpose()
                .map_err(ConfigClientError::SerializeCollectionVersion),
            TxnBackend::Http {
                endpoint,
                client,
                id,
                ..
            } => {
                let url = format!(
                    "{}/collections?get_inactive=true",
                    graphql_api_base(endpoint.url())?
                );
                let versions: Value = endpoint
                    .authorize_in_transaction(client.get(&url), id)?
                    .send()
                    .await?
                    .error_for_status()?
                    .json()
                    .await?;
                Ok(versions.as_array().and_then(|versions| {
                    versions
                        .iter()
                        .find(|version| {
                            version.get("Name").and_then(Value::as_str) == Some(collection)
                                && version
                                    .get("IsActive")
                                    .and_then(Value::as_bool)
                                    .unwrap_or(true)
                        })
                        .cloned()
                }))
            }
        }
    }

    #[cfg(feature = "embedded-node")]
    pub async fn execute_local_response(
        &self,
        document: &str,
    ) -> Result<defra_node::QueryResponse> {
        let TxnBackend::Embedded {
            identity,
            agent_signer,
            ..
        } = &self.backend
        else {
            return Err(ConfigClientError::EmbeddedAccessRequired);
        };
        self.execute_local_response_with_actor(
            document,
            None,
            identity.clone(),
            agent_signer.as_deref().cloned(),
        )
        .await
    }

    /// [`Self::execute_local_response`] for a rendered read or write.
    #[cfg(feature = "embedded-node")]
    pub async fn run_local_response(
        &self,
        rendered: &gents_protocol::document_query::Rendered,
    ) -> Result<defra_node::QueryResponse> {
        let TxnBackend::Embedded {
            identity,
            agent_signer,
            ..
        } = &self.backend
        else {
            return Err(ConfigClientError::EmbeddedAccessRequired);
        };
        self.execute_local_response_with_actor(
            &rendered.document,
            Some(rendered.variables.clone()),
            identity.clone(),
            agent_signer.as_deref().cloned(),
        )
        .await
    }

    #[cfg(feature = "embedded-node")]
    pub(super) async fn execute_local_response_with_actor(
        &self,
        document: &str,
        variables: Option<Value>,
        identity: Option<identity::Did>,
        agent_signer: Option<crate::identity::ManagedAgentSigner>,
    ) -> Result<defra_node::QueryResponse> {
        let started = Instant::now();
        let mut context = self.request_context(identity.clone());
        if is_mutation(document, variables.as_ref())? {
            context = context.with_dac_bypass_denied();
        }
        let result = self
            .request_in_txn(document, variables, identity, context, agent_signer)
            .await;
        record_slow_native_statement(self.operation, "execute", document, started.elapsed());
        let response = result?;
        if response.is_transaction_conflict() {
            return Err(retry::transaction_conflict(ConflictSource::StructuredCode));
        }
        if response.has_errors() {
            return Err(retry::transaction_storage_failure(
                ConfigClientError::EmbeddedGraphqlErrors {
                    errors: response.errors,
                },
            ));
        }
        if document.trim_start().starts_with("mutation") {
            self.affected_documents.fetch_add(
                crate::graphql::mutation_affected_documents(&response) as u64,
                Ordering::Relaxed,
            );
            #[cfg(any(test, feature = "test-fixtures"))]
            after_successful_mutation_for_test(self.operation).await?;
        }
        Ok(response)
    }

    /// Reconcile durably deferred tenant tool projections inside this
    /// runtime-owned embedded transaction via DefraDB's trusted host source
    /// change hook (no-op edge -> `project_host_source_change`).
    #[cfg(feature = "embedded-node")]
    pub(crate) async fn reconcile_deferred_tool_permissions(&self) -> Result<()> {
        let TxnBackend::Embedded {
            node,
            handle,
            identity,
            native_operations,
            ..
        } = &self.backend
        else {
            return Err(ConfigClientError::EmbeddedAccessRequired);
        };
        let actor = identity
            .as_ref()
            .ok_or(ConfigClientError::RelationshipActorRequired)?;
        let node_did = node
            .node_identity_did()
            .ok_or(ConfigClientError::LocalAccessRequired)?;
        if actor.as_str() != node_did {
            return Err(ConfigClientError::LocalAccessRequired);
        }
        let context = self.request_context(Some(actor.clone()));
        let noop_edge = query::txn::SourcePermission {
            permission: acp::NodePermission::DocumentDelete.as_str().to_owned(),
            parent_source: None,
            subject_kind: "source".into(),
            subject: format!("gents:tool-permission:{node_did}:reconcile-noop"),
            delete: true,
        };
        let node = std::sync::Arc::clone(node);
        let handle = handle.clone();
        execute_owned_native(
            async move {
                node.change_nac_source_permission_for_in_txn(&handle, &context, &noop_edge)
                    .await?;
                Ok::<_, defra_node::Error>(())
            },
            std::sync::Arc::clone(native_operations),
            self.operation,
        )
        .await?
        .map_err(|error| ConfigClientError::Node(Box::new(error)))
    }
}

fn is_mutation(document: &str, variables: Option<&Value>) -> Result<bool> {
    // GraphQL mutation operations require this literal keyword, including in
    // documents with comments, fragments or more than one operation.
    if !document.contains("mutation") {
        return Ok(false);
    }
    let variables = variables
        .map(|value| {
            value
                .as_object()
                .ok_or(ConfigClientError::VariablesNotObject)
                .map(|map| {
                    map.iter()
                        .map(|(key, value)| (key.clone(), value.clone()))
                        .collect()
                })
        })
        .transpose()?;
    let operation =
        query::query_parse::parse_request_with_variables(document, variables.as_ref(), None)?;
    Ok(matches!(
        operation,
        query::query_parse::ParsedOperation::Mutation { .. }
    ))
}

#[cfg(feature = "embedded-node")]
pub(super) fn native_observation_error(error: defra_node::Error) -> ConfigClientError {
    if retry::is_native_conflict(&error) {
        return retry::transaction_conflict(ConflictSource::TypedError);
    }
    match error {
        defra_node::Error::Query(error)
        | defra_node::Error::Db(db::Error::QueryBoundary(error) | db::Error::Transaction(error)) => {
            retry::transaction_storage_failure(error.into())
        }
        error => retry::transaction_storage_failure(error.into()),
    }
}

/// External premise: DefraDB refuses a relationship change or gated link create
/// by an actor without authority with `acp::Error::NotOwner`,
/// `acp::Error::NotManager`, or `acp::Error::LinkNotAuthorized`, on the node's
/// own store and when staging for an external provider alike.
#[cfg(feature = "embedded-node")]
pub(super) fn native_relationship_error(error: defra_node::Error) -> ConfigClientError {
    match error {
        error if crate::config_client::error::native_relationship_denied(&error) => {
            ConfigClientError::RelationshipNotManaged(Box::new(error))
        }
        error if retry::is_native_conflict(&error) => {
            retry::transaction_conflict(ConflictSource::TypedError)
        }
        error => retry::transaction_storage_failure(error.into()),
    }
}

#[derive(serde::Deserialize)]
struct HttpOwnerObservations {
    documents: Vec<HttpOwnerObservation>,
}

#[derive(Debug)]
pub struct OwnerRegistrationObservation {
    pub doc_id: String,
    pub visible: bool,
    pub registered: bool,
}

#[derive(serde::Deserialize)]
struct HttpOwnerObservation {
    doc_id: String,
    visible: bool,
    is_owner: bool,
    #[serde(default)]
    owner_registered: Option<bool>,
}

impl HttpOwnerObservation {
    fn registered(&self) -> Result<bool> {
        if (self.is_owner && !self.visible)
            || (self.owner_registered == Some(true) && !self.visible)
            || (self.owner_registered == Some(false) && self.is_owner)
        {
            return Err(ConfigClientError::InvalidOwnerObservation);
        }
        Ok(self.visible && (self.is_owner || self.owner_registered.unwrap_or(false)))
    }
}

#[cfg(feature = "embedded-node")]
fn document_permission_granted(observation: defra_node::DocumentAccessDecision) -> bool {
    matches!(observation, defra_node::DocumentAccessDecision::Visible)
}

/// Reconcile durably deferred tenant tool permission projections under the
/// hosting runtime node's own identity (`Identity.KeyedProjection.agentProjectionDispatch`).
///
/// Fast-paths in O(1) when `Systemstore` has no deferred tenant projection
/// markers. When work is pending, runs through [`ConfigAccess::transact_write`]
/// so the single canonical transaction, gate, conflict-retry, and
/// `TransactionConflict` error owner applies.
#[cfg(feature = "embedded-node")]
pub async fn reconcile_tool_permissions_as_node(
    node: &std::sync::Arc<defra_node::Node>,
    runtime: &dyn crate::identity::NodeIdentity,
) -> Result<()> {
    if node.node_identity_did() != Some(runtime.did()) {
        return Err(ConfigClientError::LocalAccessRequired);
    }
    let index = crate::local::tool_projection_index::ToolProjectionIndex::new(runtime.did());
    let ro_txn = node
        .database()
        .new_txn(true)
        .await
        .map_err(|error| ConfigClientError::ToolPermissionReconciliation(Box::new(error)))?;
    let pending = async {
        let system = ro_txn
            .datastore()?
            .sibling(storage::namespace::Namespace::Systemstore);
        index.has_any_deferred(&system).await
    }
    .await;
    let _ = ro_txn.discard();
    let pending = pending
        .map_err(|error| ConfigClientError::ToolPermissionReconciliation(Box::new(error)))?;
    if !pending {
        return Ok(());
    }
    let runtime_did =
        identity::Did::new(runtime.did()).map_err(ConfigClientError::NodePermissionIdentity)?;
    let access =
        crate::config_client::ConfigAccess::local_as(std::sync::Arc::clone(node), runtime_did);
    access
        .transact_write("runtime.reconcile_tool_permissions", |txn| {
            Box::pin(async move { txn.reconcile_deferred_tool_permissions().await })
        })
        .await
}

#[cfg(test)]
mod owner_registration_model_tests {
    use super::HttpOwnerObservation;

    #[cfg(feature = "embedded-node")]
    #[test]
    fn permission_requires_positive_native_evidence() {
        use defra_node::DocumentAccessDecision;
        gents_lean_vocab::families::conformance_identity_operations_document_permission_granted::replay::<String>(|input| {
            let decision = match input.observed.as_str() {
                "visible" => DocumentAccessDecision::Visible,
                "denied" => DocumentAccessDecision::Denied,
                "not_found" => DocumentAccessDecision::NotFound,
                "unknown" => DocumentAccessDecision::Unknown,
                other => panic!("unknown modeled permission observation {other}"),
            };
            super::document_permission_granted(decision)
        });
    }

    #[test]
    fn http_registration_observations_match_executed_model() {
        gents_lean_vocab::families::owner_registration_cases::replay(|input| {
            HttpOwnerObservation {
                doc_id: "document".into(),
                visible: input.visible,
                is_owner: input.is_owner,
                owner_registered: input.owner_registered,
            }
            .registered()
            .ok()
        });
    }
}

fn session_grant_removal(delegated_user: bool, relation: &str) -> bool {
    delegated_user
        && gents_protocol::operations::session::SessionAccessRole::parse(relation).is_some()
}

#[test]
fn generated_session_grant_removal_matches_custody_policy() {
    gents_lean_vocab::families::session_custody_session_grant::replay(|case| {
        session_grant_removal(case.delegated_user, &case.relation)
    });
}
