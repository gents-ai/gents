use std::sync::Arc;

use db::block::builder::{
    ClientCreateEvidence, ClientCreateSignatures, ClientDeleteSignatures, ClientMutationEvidence,
    ClientUpdateSignatures, ClientUpdateSnapshot, VerifiedClientCreate, VerifiedClientMutation,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::client_signed_agent::{signing_schema, trusted_delete_schema};
use super::{ClientSigningCapability, ConfigAccess, ConfigApplyTxn, ConfigClientError};

/// An exact mutation independently selected by the pack installation plan.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PackMutation {
    Create {
        collection: String,
        input: Value,
    },
    Update {
        collection: String,
        doc_id: String,
        input: Value,
    },
    Delete {
        collection: String,
        doc_id: String,
    },
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", content = "evidence", rename_all = "snake_case")]
enum PackGraphEvidence {
    Create(ClientCreateEvidence),
    Update(ClientMutationEvidence),
    Delete(ClientMutationEvidence),
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackEvidence {
    scope: PackApprovalScope,
    actor_did: String,
    mutation: PackMutation,
    graph: PackGraphEvidence,
    signature: Vec<u8>,
}

/// Identifies the runtime-hosted stage that a client has reviewed.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackApprovalScope {
    pub node_did: String,
    pub pack_digests: Vec<String>,
    pub nonce: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PackRelationshipTarget {
    Actor {
        did: String,
    },
    Resource {
        resource: String,
        doc_id: String,
    },
    EntitySet {
        resource: String,
        doc_id: String,
        relation: String,
    },
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackRelationship {
    pub collection: String,
    pub doc_id: String,
    pub relation: String,
    pub target: PackRelationshipTarget,
    pub delete: bool,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackRelationshipEvidence {
    scope: PackApprovalScope,
    actor_did: String,
    relationship: PackRelationship,
    signature: Vec<u8>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackSchemaEvidence {
    scope: PackApprovalScope,
    actor_did: String,
    signature: Vec<u8>,
}

fn schema_payload(scope: &PackApprovalScope, actor: &str) -> Result<Vec<u8>, PackEvidenceError> {
    validate_scope(scope)?;
    Ok(serde_json::to_vec(&(
        "gents.pack.schemas.v1",
        scope,
        actor,
    ))?)
}

/// Approves schema assets from the exact reviewed archive graph for this Node.
pub async fn prepare_pack_schema_approval(
    actor: &ClientSigningCapability,
    scope: &PackApprovalScope,
) -> Result<PackSchemaEvidence, PackEvidenceError> {
    let signature = sign_client_payload(actor, schema_payload(scope, actor.did())?).await?;
    Ok(PackSchemaEvidence {
        scope: scope.clone(),
        actor_did: actor.did().to_owned(),
        signature,
    })
}

pub fn verify_pack_schema_approval(
    actor: &str,
    scope: &PackApprovalScope,
    evidence: PackSchemaEvidence,
) -> Result<(), PackEvidenceError> {
    if evidence.actor_did != actor || evidence.scope != *scope {
        return Err(PackEvidenceError::Mismatch);
    }
    let payload = schema_payload(scope, actor)?;
    if !crate::identity::verify_did_signature(actor, &payload, &evidence.signature)? {
        return Err(PackEvidenceError::Mismatch);
    }
    Ok(())
}

pub(super) enum VerifiedPackEvidence {
    Create(Arc<VerifiedClientCreate>),
    Mutation(Arc<VerifiedClientMutation>),
}

#[derive(Debug, thiserror::Error)]
pub enum PackEvidenceError {
    #[error("{0}")]
    Config(#[source] Box<ConfigClientError>),
    #[error("pack mutation on {0} does not use a trusted configuration schema")]
    UnsupportedCollection(String),
    #[error("pack mutation evidence does not match its operation or actor")]
    Mismatch,
    #[error("building or verifying client create evidence")]
    Create(#[source] Box<db::Error>),
    #[error("building client update evidence")]
    Update(#[source] Box<db::Error>),
    #[error("building client deletion evidence")]
    Delete(#[source] Box<db::Error>),
    #[error("verifying client mutation evidence")]
    Verify(#[source] Box<db::Error>),
    #[error("joining client evidence work: {0}")]
    Join(String),
    #[error("encoding the approved pack relationship")]
    Encoding(#[from] serde_json::Error),
    #[error("signing or verifying the approved pack relationship")]
    Identity(#[source] Box<crate::identity::IdentityError>),
}

impl From<ConfigClientError> for PackEvidenceError {
    fn from(error: ConfigClientError) -> Self {
        Self::Config(Box::new(error))
    }
}

impl super::TransactionFailure for PackEvidenceError {
    fn config_client_error(&self) -> Option<&ConfigClientError> {
        match self {
            Self::Config(error) => Some(error),
            _ => None,
        }
    }
}

impl From<crate::identity::IdentityError> for PackEvidenceError {
    fn from(error: crate::identity::IdentityError) -> Self {
        Self::Identity(Box::new(error))
    }
}

fn relationship_payload(
    scope: &PackApprovalScope,
    actor_did: &str,
    relationship: &PackRelationship,
) -> Result<Vec<u8>, PackEvidenceError> {
    validate_scope(scope)?;
    Ok(serde_json::to_vec(&(
        "gents.pack.relationship.v1",
        scope,
        actor_did,
        relationship,
    ))?)
}

fn validate_scope(scope: &PackApprovalScope) -> Result<(), PackEvidenceError> {
    if scope.node_did.is_empty()
        || scope.pack_digests.is_empty()
        || scope.pack_digests.iter().any(String::is_empty)
        || scope.nonce.is_empty()
    {
        return Err(PackEvidenceError::Mismatch);
    }
    Ok(())
}

/// Binds the exact signed graph using SHA-256 collision resistance.
fn graph_payload(
    scope: &PackApprovalScope,
    actor_did: &str,
    mutation: &PackMutation,
    graph: &PackGraphEvidence,
) -> Result<Vec<u8>, PackEvidenceError> {
    validate_scope(scope)?;
    let bytes = serde_json::to_vec(&("gents.pack.graph.v1", scope, actor_did, mutation, graph))?;
    Ok(Sha256::digest(bytes).to_vec())
}

/// Approve one plan-selected relationship with the client's key.
pub async fn prepare_pack_relationship(
    actor: &ClientSigningCapability,
    scope: &PackApprovalScope,
    relationship: &PackRelationship,
) -> Result<PackRelationshipEvidence, PackEvidenceError> {
    let payload = relationship_payload(scope, actor.did(), relationship)?;
    let signature = sign_client_payload(actor, payload).await?;
    Ok(PackRelationshipEvidence {
        scope: scope.clone(),
        actor_did: actor.did().to_owned(),
        relationship: relationship.clone(),
        signature,
    })
}

async fn sign_client_payload(
    actor: &ClientSigningCapability,
    payload: Vec<u8>,
) -> Result<Vec<u8>, PackEvidenceError> {
    Ok(actor.sign(payload).await?)
}

pub(super) fn verify_pack_relationship(
    actor: &str,
    scope: &PackApprovalScope,
    evidence: PackRelationshipEvidence,
) -> Result<PackRelationship, PackEvidenceError> {
    if evidence.actor_did != actor || evidence.scope != *scope {
        return Err(PackEvidenceError::Mismatch);
    }
    let payload = relationship_payload(scope, actor, &evidence.relationship)?;
    if !crate::identity::verify_did_signature(actor, &payload, &evidence.signature)? {
        return Err(PackEvidenceError::Mismatch);
    }
    Ok(evidence.relationship)
}

async fn snapshot(
    txn: &ConfigApplyTxn<'_>,
    schema: &schema::CollectionVersion,
    doc_id: &str,
) -> Result<ClientUpdateSnapshot, ConfigClientError> {
    let request = db::stream::signing::update::history_request(doc_id);
    let value = txn
        .execute_with_variables(
            &request.query,
            &request.variables.unwrap_or_else(|| serde_json::json!({})),
        )
        .await?;
    let response: query::QueryResponse =
        serde_json::from_value(value).map_err(ConfigClientError::ClientSignedSnapshotDecode)?;
    db::stream::signing::update::snapshot_from_response(schema, doc_id, &response)
        .map_err(|source| ConfigClientError::ClientSignedSnapshotHistory(Box::new(source)))
}

fn collection(mutation: &PackMutation) -> &str {
    match mutation {
        PackMutation::Create { collection, .. }
        | PackMutation::Update { collection, .. }
        | PackMutation::Delete { collection, .. } => collection,
    }
}

fn trusted_schema(
    mutation: &PackMutation,
    ids: &gents_protocol::schemas::HomePolicyIds,
) -> Result<schema::CollectionVersion, PackEvidenceError> {
    let name = collection(mutation);
    let sdl = trusted_delete_schema(name)
        .ok_or_else(|| PackEvidenceError::UnsupportedCollection(name.to_owned()))?;
    Ok(signing_schema(sdl, name, ids)?)
}

/// Sign the caller's already validated pack plan with the held client key.
pub async fn prepare_pack_evidence(
    access: &ConfigAccess,
    actor: &ClientSigningCapability,
    scope: &PackApprovalScope,
    mutation: &PackMutation,
) -> Result<PackEvidence, PackEvidenceError> {
    if access.actor_did().as_deref() != Some(actor.did()) {
        return Err(PackEvidenceError::Mismatch);
    }
    let schema = trusted_schema(mutation, access.home_policy_ids().await?)?;
    let trusted = &schema;
    let observed = match mutation {
        PackMutation::Create { .. } => None,
        PackMutation::Update { doc_id, .. } | PackMutation::Delete { doc_id, .. } => Some(
            access
                .transact_readonly("pack.prepare_client_evidence", |txn| {
                    Box::pin(async move { snapshot(txn, trusted, doc_id).await })
                })
                .await?,
        ),
    };
    prepare_pack_evidence_observed(actor, scope, mutation, schema, observed).await
}

/// Use the caller's transaction snapshot, including its earlier staged writes.
pub async fn prepare_pack_evidence_in_txn(
    txn: &ConfigApplyTxn<'_>,
    actor: &ClientSigningCapability,
    scope: &PackApprovalScope,
    mutation: &PackMutation,
) -> Result<PackEvidence, PackEvidenceError> {
    if txn.actor_did() != Some(actor.did()) {
        return Err(PackEvidenceError::Mismatch);
    }
    let schema = trusted_schema(mutation, txn.home_policy_ids().await?)?;
    let observed = match mutation {
        PackMutation::Create { .. } => None,
        PackMutation::Update { doc_id, .. } | PackMutation::Delete { doc_id, .. } => {
            Some(snapshot(txn, &schema, doc_id).await?)
        }
    };
    prepare_pack_evidence_observed(actor, scope, mutation, schema, observed).await
}

/// Build from the transaction's history response, verifying its native blocks
/// before the held client key signs the exact operation, for a home whose
/// built-in policies have `ids`.
pub async fn prepare_pack_evidence_from_history(
    actor: &ClientSigningCapability,
    scope: &PackApprovalScope,
    mutation: &PackMutation,
    history: Option<Value>,
    ids: &gents_protocol::schemas::HomePolicyIds,
) -> Result<PackEvidence, PackEvidenceError> {
    let history = match (mutation, history) {
        (PackMutation::Create { .. }, None) => None,
        (
            PackMutation::Update { doc_id, .. } | PackMutation::Delete { doc_id, .. },
            Some(history),
        ) => Some((doc_id.clone(), history)),
        _ => return Err(PackEvidenceError::Mismatch),
    };
    let schema = trusted_schema(mutation, ids)?;
    let observed = match history {
        None => None,
        Some((doc_id, history)) => {
            let schema = schema.clone();
            Some(
                nuclei::task::spawn_blocking(move || {
                    let response: query::QueryResponse = serde_json::from_value(history)
                        .map_err(ConfigClientError::ClientSignedSnapshotDecode)?;
                    db::stream::signing::update::snapshot_from_response(&schema, &doc_id, &response)
                        .map_err(|source| {
                            ConfigClientError::ClientSignedSnapshotHistory(Box::new(source))
                        })
                })
                .join()
                .await
                .map_err(|error| PackEvidenceError::Join(error.to_string()))??,
            )
        }
    };
    prepare_pack_evidence_observed(actor, scope, mutation, schema, observed).await
}

async fn prepare_pack_evidence_observed(
    actor: &ClientSigningCapability,
    scope: &PackApprovalScope,
    mutation: &PackMutation,
    schema: schema::CollectionVersion,
    observed: Option<ClientUpdateSnapshot>,
) -> Result<PackEvidence, PackEvidenceError> {
    let requested = mutation.clone();
    let signing = (*actor.config).clone();
    let graph =
        nuclei::task::spawn_blocking(move || -> Result<PackGraphEvidence, PackEvidenceError> {
            let crdts = storage::Crdts::default();
            match requested {
                PackMutation::Create { input, .. } => Ok(PackGraphEvidence::Create(
                    ClientCreateSignatures::from_input(&crdts, &schema, &input, &signing)
                        .map_err(|source| PackEvidenceError::Create(Box::new(source)))?
                        .evidence(),
                )),
                PackMutation::Update { doc_id, input, .. } => Ok(PackGraphEvidence::Update(
                    ClientUpdateSignatures::from_input(
                        &crdts,
                        &schema,
                        &doc_id,
                        &input,
                        observed.as_ref().ok_or(PackEvidenceError::Mismatch)?,
                        &signing,
                    )
                    .map_err(|source| PackEvidenceError::Update(Box::new(source)))?
                    .evidence(),
                )),
                PackMutation::Delete { doc_id, .. } => Ok(PackGraphEvidence::Delete(
                    ClientDeleteSignatures::from_snapshot(
                        &schema,
                        &doc_id,
                        observed.as_ref().ok_or(PackEvidenceError::Mismatch)?,
                        &signing,
                    )
                    .map_err(|source| PackEvidenceError::Delete(Box::new(source)))?
                    .evidence(),
                )),
            }
        })
        .join()
        .await
        .map_err(|error| PackEvidenceError::Join(error.to_string()))??;
    let payload_scope = scope.clone();
    let payload_actor = actor.did().to_owned();
    let payload_mutation = mutation.clone();
    let (graph, payload) = nuclei::task::spawn_blocking(move || {
        let payload = graph_payload(&payload_scope, &payload_actor, &payload_mutation, &graph)?;
        Ok::<_, PackEvidenceError>((graph, payload))
    })
    .join()
    .await
    .map_err(|error| PackEvidenceError::Join(error.to_string()))??;
    let signature = sign_client_payload(actor, payload).await?;
    Ok(PackEvidence {
        scope: scope.clone(),
        actor_did: actor.did().to_owned(),
        mutation: mutation.clone(),
        graph,
        signature,
    })
}

/// Verify the plan's exact mutation against the transaction's native snapshot.
pub(super) async fn verify_pack_evidence(
    txn: &ConfigApplyTxn<'_>,
    actor: &str,
    scope: &PackApprovalScope,
    mutation: &PackMutation,
    evidence: PackEvidence,
) -> Result<VerifiedPackEvidence, PackEvidenceError> {
    if txn.actor_did() != Some(actor)
        || evidence.actor_did != actor
        || evidence.scope != *scope
        || evidence.mutation != *mutation
    {
        return Err(PackEvidenceError::Mismatch);
    }
    let checked_scope = scope.clone();
    let checked_actor = actor.to_owned();
    let checked_mutation = mutation.clone();
    let evidence = nuclei::task::spawn_blocking(move || {
        let payload = graph_payload(
            &checked_scope,
            &checked_actor,
            &checked_mutation,
            &evidence.graph,
        )?;
        if !crate::identity::verify_did_signature(&checked_actor, &payload, &evidence.signature)? {
            return Err(PackEvidenceError::Mismatch);
        }
        Ok::<_, PackEvidenceError>(evidence)
    })
    .join()
    .await
    .map_err(|error| PackEvidenceError::Join(error.to_string()))??;
    let schema = trusted_schema(mutation, txn.home_policy_ids().await?)?;
    let observed = match mutation {
        PackMutation::Create { .. } => None,
        PackMutation::Update { doc_id, .. } | PackMutation::Delete { doc_id, .. } => {
            Some(snapshot(txn, &schema, doc_id).await?)
        }
    };
    let mutation = mutation.clone();
    let actor = actor.to_owned();
    nuclei::task::spawn_blocking(move || {
        let crdts = storage::Crdts::default();
        match (mutation, evidence.graph) {
            (PackMutation::Create { input, .. }, PackGraphEvidence::Create(evidence)) => {
                let graph = VerifiedClientCreate::verify(&crdts, &schema, &input, evidence)
                    .map_err(|source| PackEvidenceError::Create(Box::new(source)))?;
                if graph.signer_did() != actor {
                    return Err(PackEvidenceError::Mismatch);
                }
                Ok(VerifiedPackEvidence::Create(Arc::new(graph)))
            }
            (PackMutation::Update { doc_id, input, .. }, PackGraphEvidence::Update(evidence)) => {
                let graph = VerifiedClientMutation::verify_update(
                    &crdts,
                    &schema,
                    &doc_id,
                    &input,
                    observed.as_ref().ok_or(PackEvidenceError::Mismatch)?,
                    evidence,
                )
                .map_err(|source| PackEvidenceError::Verify(Box::new(source)))?;
                if graph.signer_did() != actor {
                    return Err(PackEvidenceError::Mismatch);
                }
                Ok(VerifiedPackEvidence::Mutation(Arc::new(graph)))
            }
            (PackMutation::Delete { doc_id, .. }, PackGraphEvidence::Delete(evidence)) => {
                let graph = VerifiedClientMutation::verify_delete(
                    &schema,
                    &doc_id,
                    observed.as_ref().ok_or(PackEvidenceError::Mismatch)?,
                    evidence,
                )
                .map_err(|source| PackEvidenceError::Verify(Box::new(source)))?;
                if graph.signer_did() != actor {
                    return Err(PackEvidenceError::Mismatch);
                }
                Ok(VerifiedPackEvidence::Mutation(Arc::new(graph)))
            }
            _ => Err(PackEvidenceError::Mismatch),
        }
    })
    .join()
    .await
    .map_err(|error| PackEvidenceError::Join(error.to_string()))?
}

impl ConfigApplyTxn<'_> {
    /// An update or delete `signer`'s client signed over this transaction's
    /// snapshot of the document, made as a stored command makes it: by the
    /// working Agent's transaction for that User.
    #[cfg(any(test, feature = "test-fixtures"))]
    #[doc(hidden)]
    pub async fn apply_stored_user_mutation_for_native_fixture(
        &self,
        signer: &ClientSigningCapability,
        mutation: &PackMutation,
    ) -> Result<Value, PackEvidenceError> {
        let (PackMutation::Update { doc_id, .. } | PackMutation::Delete { doc_id, .. }) = mutation
        else {
            return Err(PackEvidenceError::Mismatch);
        };
        let scope = PackApprovalScope {
            node_did: "stored".into(),
            pack_digests: vec!["stored".into()],
            nonce: "stored".into(),
        };
        let schema = trusted_schema(mutation, self.home_policy_ids().await?)?;
        let evidence = prepare_pack_evidence_observed(
            signer,
            &scope,
            mutation,
            schema.clone(),
            Some(snapshot(self, &schema, doc_id).await?),
        )
        .await?;
        let observed = snapshot(self, &schema, doc_id).await?;
        let requested = mutation.clone();
        let graph = nuclei::task::spawn_blocking(move || match (requested, evidence.graph) {
            (PackMutation::Update { doc_id, input, .. }, PackGraphEvidence::Update(evidence)) => {
                VerifiedClientMutation::verify_update(
                    &storage::Crdts::default(),
                    &schema,
                    &doc_id,
                    &input,
                    &observed,
                    evidence,
                )
                .map_err(|source| PackEvidenceError::Verify(Box::new(source)))
            }
            (PackMutation::Delete { doc_id, .. }, PackGraphEvidence::Delete(evidence)) => {
                VerifiedClientMutation::verify_delete(&schema, &doc_id, &observed, evidence)
                    .map_err(|source| PackEvidenceError::Verify(Box::new(source)))
            }
            _ => Err(PackEvidenceError::Mismatch),
        })
        .join()
        .await
        .map_err(|error| PackEvidenceError::Join(error.to_string()))??;
        apply_pack_evidence(
            self,
            mutation,
            VerifiedPackEvidence::Mutation(Arc::new(graph)),
        )
        .await
    }
}

/// Apply only the graph verified for this exact plan operation and actor.
#[cfg(feature = "embedded-node")]
pub(super) async fn apply_pack_evidence(
    txn: &ConfigApplyTxn<'_>,
    mutation: &PackMutation,
    graph: VerifiedPackEvidence,
) -> Result<Value, PackEvidenceError> {
    let _ = trusted_schema(mutation, txn.home_policy_ids().await?)?;
    let result = match (mutation, graph) {
        (PackMutation::Create { collection, input }, VerifiedPackEvidence::Create(graph)) => {
            let document = format!("mutation($input: {collection}MutationInputArg!) {{ create_{collection}(input: $input) {{ _docID }} }}");
            txn.execute_verified_client_create(
                &document,
                &serde_json::json!({"input": input}),
                graph,
            )
            .await?
        }
        (
            PackMutation::Update {
                collection,
                doc_id,
                input,
            },
            VerifiedPackEvidence::Mutation(graph),
        ) => {
            let doc_id = crate::graphql::escape_graphql_string(doc_id);
            let document = format!("mutation($input: {collection}MutationInputArg!) {{ update_{collection}(docID: \"{doc_id}\", input: $input) {{ _docID }} }}");
            txn.execute_verified_client_mutation(
                &document,
                &serde_json::json!({"input": input}),
                graph,
                crate::config_client::user_write::WriteKind::Update,
            )
            .await?
        }
        (PackMutation::Delete { collection, doc_id }, VerifiedPackEvidence::Mutation(graph)) => {
            txn.delete_verified_configuration_document(collection, doc_id, graph)
                .await?;
            serde_json::json!({"data": {(format!("delete_{collection}")): [{"_docID": doc_id}]}})
        }
        _ => return Err(PackEvidenceError::Mismatch),
    };
    Ok(result)
}

#[cfg(all(test, feature = "embedded-node"))]
mod tests {
    use super::*;
    use crate::identity::{KeyIdentity, NodeIdentity};
    use serde_json::json;

    #[nuclei::test]
    async fn hosted_schema_approval_conforms_to_lean() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let user = KeyIdentity::load_or_create(dir.path().join("user"), None)?;
        let other = KeyIdentity::load_or_create(dir.path().join("other"), None)?;
        let runtime = KeyIdentity::load_or_create(dir.path().join("runtime"), None)?;
        let node = Arc::new(
            defra_node::Node::builder()
                .with_node_identity_did(runtime.did())
                .with_node_acp_owner(runtime.did().to_owned())
                .build()
                .await?,
        );
        crate::schema::ensure_runtime_schemas(&node).await?;
        let user_access = ConfigAccess::local_as(node.clone(), user.did().parse()?);
        let node_access = ConfigAccess::local_as(node, runtime.did().parse()?);
        let user_did = identity::Did::new(user.did())?;
        for permission in [
            acp::nac::NodePermission::CollectionGet,
            acp::nac::NodePermission::DocumentRead,
            acp::nac::NodePermission::DocumentUpdate,
            acp::nac::NodePermission::DocumentDelete,
            acp::nac::NodePermission::DacRelationAdd,
            acp::nac::NodePermission::DacRelationDelete,
        ] {
            node_access
                .grant_node_permission(&user_did, permission)
                .await?;
        }
        let other_did = identity::Did::new(other.did())?;
        for permission in [
            acp::nac::NodePermission::DocumentRead,
            acp::nac::NodePermission::DocumentUpdate,
            acp::nac::NodePermission::DacRelationAdd,
        ] {
            node_access
                .grant_node_permission(&other_did, permission)
                .await?;
        }
        let scope = PackApprovalScope {
            node_did: runtime.did().into(),
            pack_digests: vec!["sha256:fixture".into()],
            nonce: "session".into(),
        };
        let create = PackMutation::Create {
            collection: "Node".into(),
            input: json!({"node_did": runtime.did(), "enabled": true}),
        };
        let user_key = user.client_signing_capability()?;
        let create_evidence =
            prepare_pack_evidence(&user_access, &user_key, &scope, &create).await?;
        user_access
            .transact_verified_pack("test.hosted_schema.node", |txn| {
                let create_evidence = create_evidence.clone();
                let create = &create;
                let scope = &scope;
                let runtime = &runtime;
                let user_key = &user_key;
                Box::pin(async move {
                    let result = txn.apply(scope, create, create_evidence).await?;
                    let id = crate::graphql::created_doc_id(&result, "Node")?;
                    let relationship = PackRelationship {
                        collection: "Node".into(),
                        doc_id: id,
                        relation: "runtime_reader".into(),
                        target: PackRelationshipTarget::Actor {
                            did: runtime.did().into(),
                        },
                        delete: false,
                    };
                    let signed = prepare_pack_relationship(user_key, scope, &relationship).await?;
                    txn.apply_relationship(scope, &relationship, signed).await?;
                    Ok::<_, anyhow::Error>(())
                })
            })
            .await?;
        let signed = prepare_pack_schema_approval(&user_key, &scope).await?;
        for case in gents_lean_vocab::families::contracts_pack_installation_hosted_schema::cases() {
            let scope_matches = case.input.scope_matches;
            let signature_valid = case.input.signed;
            let native_update = case.input.native_update;
            let subject = if native_update { &user } else { &other };
            let mut evidence = signed.clone();
            if !signature_valid {
                evidence.signature.clear();
            }
            if !scope_matches {
                evidence.scope.nonce.push_str("-other");
            }
            // The actor binding remains valid when exercising native denial.
            if !native_update {
                evidence =
                    prepare_pack_schema_approval(&other.client_signing_capability()?, &scope)
                        .await?;
                if !signature_valid {
                    evidence.signature.clear();
                }
                if !scope_matches {
                    evidence.scope.nonce.push_str("-other");
                }
            }
            let valid = verify_pack_schema_approval(subject.did(), &scope, evidence).is_ok();
            let observed = node_access
                .transact_readonly("test.hosted_schema.authorize", |txn| {
                    let runtime = &runtime;
                    Box::pin(async move {
                        super::super::require_node_update_in_txn(
                            txn,
                            &identity::Did::new(runtime.did())?,
                            &identity::Did::new(subject.did())?,
                        )
                        .await
                        .map_err(anyhow::Error::from)
                    })
                })
                .await
                .is_ok();
            assert_eq!(observed, native_update);
            case.check(valid && observed);
        }
        Ok(())
    }

    #[nuclei::test]
    async fn verified_pack_evidence_binds_mutation_actor_and_snapshot() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let actor = KeyIdentity::load_or_create(directory.path().join("user.key"), None)?;
        let runtime = KeyIdentity::load_or_create(directory.path().join("node.key"), None)?;
        let other = KeyIdentity::load_or_create(directory.path().join("other.key"), None)?;
        let actor_key = actor.client_signing_capability()?;
        let other_key = other.client_signing_capability()?;
        let mut public_only = defra_core::signing::get_identity(actor.did()).unwrap();
        public_only.private_key_bytes.clear();
        defra_core::signing::store_identity(actor.did(), public_only)
            .expect("the signing identity registers");
        assert!(!defra_core::signing::get_identity(actor.did())
            .unwrap()
            .has_local_private_key());
        let node = Arc::new(
            defra_node::Node::builder()
                .with_node_identity_did(runtime.did())
                .with_node_acp_owner(actor.did().to_owned())
                .build()
                .await?,
        );
        crate::schema::ensure_runtime_schemas(&node).await?;
        let access = ConfigAccess::local_as(node.clone(), actor.did().parse()?);
        let scope = PackApprovalScope {
            node_did: runtime.did().to_owned(),
            pack_digests: vec!["sha256:fixture".into()],
            nonce: "test-session".into(),
        };
        let node_create = PackMutation::Create {
            collection: "Node".into(),
            input: json!({"node_did": runtime.did(), "enabled": true}),
        };
        let node_evidence =
            prepare_pack_evidence(&access, &actor_key, &scope, &node_create).await?;
        let node_doc = access
            .transact_verified_pack("test.pack_evidence.node", |txn| {
                let node_create = &node_create;
                let evidence = node_evidence.clone();
                let scope = &scope;
                Box::pin(async move {
                    let response = txn.apply(scope, node_create, evidence).await?;
                    Ok::<_, anyhow::Error>(crate::graphql::created_doc_id(&response, "Node")?)
                })
            })
            .await?;
        let create = PackMutation::Create {
            collection: "PackInstallation".into(),
            input: json!({"node_did": runtime.did(), "coordinate": "acme/fixture", "version": "1", "digest": "one"}),
        };
        let evidence = prepare_pack_evidence(&access, &actor_key, &scope, &create).await?;
        let other_access = ConfigAccess::local_as(node.clone(), other.did().parse()?);
        let other_evidence =
            prepare_pack_evidence(&other_access, &other_key, &scope, &create).await?;
        let cases =
            gents_lean_vocab::families::contracts_pack_installation_hosted_evidence::cases();
        let tampered = PackMutation::Create {
            collection: "PackInstallation".into(),
            input: json!({"node_did": runtime.did(), "coordinate": "acme/fixture", "version": "1", "digest": "other"}),
        };
        let (created, stale_expected) = access
            .transact_verified_pack("test.pack_evidence.create", |txn| {
                let evidence = evidence.clone();
                let other_evidence = other_evidence.clone();
                let create = &create;
                let tampered = &tampered;
                let cases = &cases;
                let actor = &actor_key;
                let other = &other_key;
                let node_doc = &node_doc;
                let scope = &scope;
                Box::pin(async move {
                    let mut response = None;
                    let mut admitted = Vec::new();
                    for case in cases {
                        let actor_matches = case.input.actor_matches;
                        let graph_verified = case.input.graph_verified;
                        let plan_approved = case.input.plan_approved;
                        let candidate = if graph_verified { create } else { tampered };
                        let signed = if actor_matches {
                            evidence.clone()
                        } else {
                            other_evidence.clone()
                        };
                        let mut wrong_scope = (*scope).clone();
                        wrong_scope.nonce.push_str("-other");
                        let actual = txn
                            .apply(
                                if plan_approved { scope } else { &wrong_scope },
                                candidate,
                                signed,
                            )
                            .await;
                        case.check(actual.is_ok());
                        admitted.push((
                            (actor_matches, graph_verified, plan_approved),
                            actual.is_ok(),
                        ));
                        if let Ok(value) = actual {
                            response = Some(value);
                        }
                    }
                    let admission = |actor: bool, graph: bool, plan: bool| {
                        admitted
                            .iter()
                            .find(|(key, _)| *key == (actor, graph, plan))
                            .expect("modeled case")
                            .1
                    };
                    let response = response.expect("modeled successful create");
                    let created = crate::graphql::created_doc_id(&response, "PackInstallation")?;
                    let parent = PackRelationship {
                        collection: "PackInstallation".into(),
                        doc_id: created.clone(),
                        relation: "parent".into(),
                        target: PackRelationshipTarget::Resource {
                            resource: "nodes".into(),
                            doc_id: node_doc.to_owned(),
                        },
                        delete: false,
                    };
                    let signed = prepare_pack_relationship(actor, scope, &parent).await?;
                    let mut altered = signed.clone();
                    altered.relationship.relation = "reader".into();
                    let expected = admission(true, false, true);
                    assert_eq!(
                        txn.apply_relationship(scope, &parent, altered)
                            .await
                            .is_ok(),
                        expected
                    );
                    let other_signed = prepare_pack_relationship(other, scope, &parent).await?;
                    let expected = admission(false, true, true);
                    assert_eq!(
                        txn.apply_relationship(scope, &parent, other_signed)
                            .await
                            .is_ok(),
                        expected
                    );
                    let mut wrong_scope = (*scope).clone();
                    wrong_scope.nonce.push_str("-other");
                    let expected = admission(true, true, false);
                    assert_eq!(
                        txn.apply_relationship(&wrong_scope, &parent, signed.clone())
                            .await
                            .is_ok(),
                        expected
                    );
                    txn.apply_relationship(scope, &parent, signed).await?;
                    Ok::<_, anyhow::Error>((created, admission(true, false, true)))
                })
            })
            .await?;
        let update = PackMutation::Update {
            collection: "PackInstallation".into(),
            doc_id: created,
            input: json!({"version": "2"}),
        };
        let evidence = access
            .transact_readonly("test.pack_evidence.prepare_in_txn", |txn| {
                let actor = &actor_key;
                let scope = &scope;
                let update = &update;
                Box::pin(
                    async move { prepare_pack_evidence_in_txn(txn, actor, scope, update).await },
                )
            })
            .await?;
        access
            .transact_verified_pack("test.pack_evidence.update", |txn| {
                let evidence = evidence.clone();
                let update = &update;
                let scope = &scope;
                Box::pin(async move {
                    txn.apply(scope, update, evidence).await?;
                    Ok::<_, anyhow::Error>(())
                })
            })
            .await?;
        let observed = access
            .execute("{ PackInstallation { coordinate version } }")
            .await?;
        assert_eq!(observed["data"]["PackInstallation"][0]["version"], "2");
        let stale = PackMutation::Update {
            collection: "PackInstallation".into(),
            doc_id: match &update {
                PackMutation::Update { doc_id, .. } => doc_id.clone(),
                _ => unreachable!(),
            },
            input: json!({"version": "stale"}),
        };
        let stale_evidence = prepare_pack_evidence(&access, &actor_key, &scope, &stale).await?;
        let replacement = PackMutation::Update {
            collection: "PackInstallation".into(),
            doc_id: match &update {
                PackMutation::Update { doc_id, .. } => doc_id.clone(),
                _ => unreachable!(),
            },
            input: json!({"version": "winner"}),
        };
        let replacement_evidence =
            prepare_pack_evidence(&access, &actor_key, &scope, &replacement).await?;
        access
            .transact_verified_pack("test.pack_evidence.winner", |txn| {
                let replacement_evidence = replacement_evidence.clone();
                let replacement = &replacement;
                let scope = &scope;
                Box::pin(async move {
                    txn.apply(scope, replacement, replacement_evidence).await?;
                    Ok::<_, anyhow::Error>(())
                })
            })
            .await?;
        let stale_result = access
            .transact_verified_pack("test.pack_evidence.stale", |txn| {
                let evidence = stale_evidence.clone();
                let stale = &stale;
                let scope = &scope;
                Box::pin(async move {
                    txn.apply(scope, stale, evidence).await?;
                    Ok::<_, anyhow::Error>(())
                })
            })
            .await;
        assert_eq!(stale_result.is_ok(), stale_expected);
        let observed = access
            .execute("{ PackInstallation { coordinate version } }")
            .await?;
        assert_eq!(observed["data"]["PackInstallation"][0]["version"], "winner");
        node.shutdown().await?;
        Ok(())
    }

    #[test]
    fn unsupported_collection_error_names_the_refused_collection() {
        let mutation = PackMutation::Create {
            collection: "AgentSession".into(),
            input: json!({}),
        };
        let error = trusted_schema(
            &mutation,
            gents_protocol::schemas::HomePolicyIds::node_store(),
        )
        .expect_err("untrusted collection must be refused");
        assert!(matches!(
            error,
            PackEvidenceError::UnsupportedCollection(ref name) if name == "AgentSession"
        ));
        assert_eq!(
            error.to_string(),
            "pack mutation on AgentSession does not use a trusted configuration schema"
        );
    }
}
