use serde_json::Value;
use std::time::Duration;

use super::signing_lineage::SigningLineage;
use super::{graphql, ConfigClientError, GraphqlEndpoint, Result};

async fn goal_delete_snapshot(
    txn: &super::ConfigApplyTxn<'_>,
    doc_id: &str,
) -> Result<db::block::builder::ClientUpdateSnapshot> {
    let history = db::stream::signing::update::history_request(doc_id);
    let response = txn
        .execute_with_variables(
            &history.query,
            &history.variables.unwrap_or_else(|| serde_json::json!({})),
        )
        .await?;
    let response: query::QueryResponse =
        serde_json::from_value(response).map_err(ConfigClientError::ClientSignedSnapshotDecode)?;
    db::stream::signing::update::snapshot_from_response(doc_id, &response)
        .map_err(|source| ConfigClientError::ClientSignedSnapshotHistory(Box::new(source)))
}

pub async fn prepare_goal_delete_evidence(
    access: &super::ConfigAccess,
    signer: &dyn crate::identity::NodeIdentity,
    doc_id: &str,
) -> Result<Value> {
    let capability = signer.client_signing_capability()?;
    if capability.did() != signer.did() || access.actor_did().as_deref() != Some(signer.did()) {
        return Err(ConfigClientError::ClientSignerMismatch);
    }
    let snapshot = access
        .transact_readonly("goal.prepare_delete_graph", |txn| {
            Box::pin(async move { goal_delete_snapshot(txn, doc_id).await })
        })
        .await?;
    let doc_id = doc_id.to_owned();
    let signing = (*capability.config).clone();
    let ids = access.home_policy_ids().await?;
    nuclei::task::spawn_blocking(move || {
        let schema = signing_schema(gents_protocol::schemas::GOAL, "Goal", ids)?;
        let graph = db::block::builder::ClientDeleteSignatures::from_snapshot(
            &schema, &doc_id, &snapshot, &signing,
        )
        .map_err(|source| ConfigClientError::ClientConfigurationDeleteGraph(Box::new(source)))?;
        Ok(serde_json::to_value(graph.evidence())?)
    })
    .join()
    .await
    .map_err(|error| ConfigClientError::ClientAgentGraphJoin(error.to_string()))?
}

pub async fn verify_goal_delete_evidence(
    txn: &super::ConfigApplyTxn<'_>,
    doc_id: &str,
    evidence: Value,
) -> Result<db::block::builder::VerifiedClientMutation> {
    let snapshot = goal_delete_snapshot(txn, doc_id).await?;
    let doc_id = doc_id.to_owned();
    let ids = txn.home_policy_ids().await?;
    nuclei::task::spawn_blocking(move || {
        let schema = signing_schema(gents_protocol::schemas::GOAL, "Goal", ids)?;
        let evidence = serde_json::from_value(evidence)?;
        db::block::builder::VerifiedClientMutation::verify_delete(
            &schema, &doc_id, &snapshot, evidence,
        )
        .map_err(|source| ConfigClientError::ClientVerifiedMutationGraph(Box::new(source)))
    })
    .join()
    .await
    .map_err(|error| ConfigClientError::ClientAgentGraphJoin(error.to_string()))?
}

/// An explicitly held client key for HTTP bearer and native block signing.
/// The secret is shared only within this process and is redacted from Debug.
#[derive(Clone)]
pub struct ClientSigningCapability {
    did: String,
    pub(super) config: std::sync::Arc<defra_core::signing::SigningConfig>,
}

impl ClientSigningCapability {
    pub fn from_ed25519_key(private_key: &[u8]) -> Result<Self> {
        use identity::Identity as _;
        let raw = identity::RawIdentity::from_bytes(crypto::KeyType::Ed25519, private_key)
            .map_err(crate::identity::IdentityError::LoadNodeSigning)?;
        let did = raw
            .did()
            .map_err(crate::identity::IdentityError::from)?
            .to_string();
        let public_key_bytes = raw.public_key_bytes();
        let config = defra_core::signing::SigningConfig {
            key_type: defra_core::signing::SigningKeyType::Ed25519,
            private_key_bytes: defra_core::signing::SigningConfig::private_key_bytes_from_slice(
                private_key,
            ),
            public_key_hex: crate::identity::commit_signer_identity_for_did(&did)?,
            public_key_bytes,
            remote_signer: None,
            signing_authorization: None,
        };
        Ok(Self {
            did,
            config: std::sync::Arc::new(config),
        })
    }

    pub fn did(&self) -> &str {
        &self.did
    }

    pub(crate) async fn sign(&self, payload: Vec<u8>) -> Result<Vec<u8>> {
        crate::identity::NodeIdentity::sign(self, &payload)
            .await
            .map_err(Into::into)
    }
}

#[async_trait::async_trait]
impl crate::identity::NodeIdentity for ClientSigningCapability {
    fn did(&self) -> &str {
        &self.did
    }

    async fn sign(
        &self,
        payload: &[u8],
    ) -> std::result::Result<Vec<u8>, crate::identity::IdentityError> {
        use identity::FullIdentity as _;
        let actor = self.clone();
        let payload = payload.to_vec();
        nuclei::task::spawn_blocking(move || {
            let identity = identity::RawIdentity::from_bytes(
                crypto::KeyType::Ed25519,
                &actor.config.private_key_bytes,
            )
            .map_err(crate::identity::IdentityError::LoadNodeSigning)?;
            identity
                .sign(&payload)
                .map_err(|source| crate::identity::IdentityError::SignPayload {
                    did: actor.did().to_owned(),
                    source,
                })
        })
        .join()
        .await
        .map_err(|error| crate::identity::IdentityError::JoinRemoteSigning(error.to_string()))?
    }

    async fn verify(
        &self,
        did: &str,
        payload: &[u8],
        signature: &[u8],
    ) -> std::result::Result<bool, crate::identity::IdentityError> {
        crate::identity::verify_did_signature(did, payload, signature)
    }

    fn service_account(&self) -> Option<&crate::identity::ServiceAccount> {
        None
    }

    fn client_signing_capability(&self) -> Result<ClientSigningCapability> {
        Ok(self.clone())
    }
}

impl std::fmt::Debug for ClientSigningCapability {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ClientSigningCapability")
            .field("did", &self.did)
            .finish_non_exhaustive()
    }
}

impl PartialEq for ClientSigningCapability {
    fn eq(&self, other: &Self) -> bool {
        self.did == other.did
    }
}
impl Eq for ClientSigningCapability {}

#[derive(Debug, PartialEq, Eq)]
#[cfg_attr(test, derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(test, serde(rename_all = "snake_case"))]
pub enum CreateRoute {
    Native,
    Signed,
    Refuse,
}

pub fn create_route(intent: bool, agent: bool, create: bool, http: bool) -> CreateRoute {
    if !intent || !agent || !create {
        CreateRoute::Native
    } else if http {
        CreateRoute::Signed
    } else {
        CreateRoute::Refuse
    }
}

pub(super) fn trusted_create_schema(
    collection: crate::collection::Collection,
) -> Option<&'static str> {
    gents_protocol::schemas::RUNTIME_COLLECTION_NAMES
        .iter()
        .zip(gents_protocol::schemas::RUNTIME_ALL)
        .chain(
            gents_protocol::schemas::ALL_COLLECTION_NAMES
                .iter()
                .zip(gents_protocol::schemas::ALL),
        )
        .find_map(|(name, schema)| (*name == collection.graphql_type()).then_some(*schema))
}

pub(super) fn trusted_delete_schema(collection: &str) -> Option<&'static str> {
    if ![
        gents_protocol::schemas::WORKSPACE_ROOT_NAME,
        gents_protocol::schemas::PACK_INSTALLATION_NAME,
        gents_protocol::schemas::BACKEND_CREDENTIAL_NAME,
        gents_protocol::schemas::OAUTH_CREDENTIAL_NAME,
        gents_protocol::schemas::INFERENCE_BACKEND_OBSERVATION_NAME,
        gents_protocol::schemas::GOAL_NAME,
        gents_protocol::schemas::GOAL_CREATION_CLAIM_NAME,
        gents_protocol::schemas::EVENT_SOURCE_CURSOR_NAME,
    ]
    .contains(&collection)
        && !crate::collection::Collection::ALL
            .iter()
            .any(|item| item.graphql_type() == collection)
    {
        return None;
    }
    gents_protocol::schemas::RUNTIME_COLLECTION_NAMES
        .iter()
        .zip(gents_protocol::schemas::RUNTIME_ALL)
        .chain(
            gents_protocol::schemas::ALL_COLLECTION_NAMES
                .iter()
                .zip(gents_protocol::schemas::ALL),
        )
        .find_map(|(name, schema)| (*name == collection).then_some(*schema))
}

pub(crate) fn parse_signing_sdl(
    sdl: &str,
    ids: &gents_protocol::schemas::HomePolicyIds,
) -> query::error::Result<Vec<::schema::CollectionVersion>> {
    Ok(parse_signing_sdl_arc(sdl, ids)?.to_vec())
}

pub(crate) fn parse_signing_sdl_arc(
    sdl: &str,
    ids: &gents_protocol::schemas::HomePolicyIds,
) -> query::error::Result<std::sync::Arc<[::schema::CollectionVersion]>> {
    use std::sync::{Arc, Mutex, OnceLock};
    const MAX_CACHED_BUNDLED_SCHEMAS: usize = 512;
    type CacheKey = (String, gents_protocol::schemas::HomePolicyIds);
    type CacheMap = rapidhash::RapidHashMap<CacheKey, Arc<[::schema::CollectionVersion]>>;
    static CACHE: OnceLock<Mutex<CacheMap>> = OnceLock::new();

    let key = (sdl.to_owned(), ids.clone());
    let cache = CACHE.get_or_init(|| Mutex::new(rapidhash::RapidHashMap::default()));
    if let Ok(guard) = cache.lock() {
        if let Some(hit) = guard.get(&key) {
            return Ok(Arc::clone(hit));
        }
    }

    let parsed: Arc<[::schema::CollectionVersion]> = parse_signing_sdl_uncached(sdl, ids)?.into();
    if let Ok(mut guard) = cache.lock() {
        if guard.len() < MAX_CACHED_BUNDLED_SCHEMAS {
            guard.insert(key, Arc::clone(&parsed));
        }
    }
    Ok(parsed)
}

fn parse_signing_sdl_uncached(
    sdl: &str,
    ids: &gents_protocol::schemas::HomePolicyIds,
) -> query::error::Result<Vec<::schema::CollectionVersion>> {
    match query::parse_sdl(sdl) {
        Ok(schemas) => Ok(schemas),
        Err(_) => {
            let known_collections =
                query::parse_sdl(&ids.render(&gents_protocol::schemas::ALL.join("\n")))?
                    .into_iter()
                    .map(|schema| (schema.name.to_string(), schema.collection_id))
                    .collect();
            query::parse_sdl_with_known_collections(sdl, known_collections)
        }
    }
}

/// The signing graph uses the version the exact SDL registers in a home whose
/// built-in policies have `ids`, which is the canonical version: every
/// collection's fresh store registers its current SDL directly.
pub(super) fn signing_schema(
    sdl: &str,
    collection: &str,
    ids: &gents_protocol::schemas::HomePolicyIds,
) -> Result<::schema::CollectionVersion> {
    one_signing_schema(parse_signing_sdl(&ids.render(sdl), ids)?, collection)
}

fn signing_schema_arc(
    sdl: &str,
    collection: &str,
    ids: &gents_protocol::schemas::HomePolicyIds,
) -> Result<std::sync::Arc<[::schema::CollectionVersion]>> {
    let schemas = parse_signing_sdl_arc(&ids.render(sdl), ids)?;
    if schemas.len() != 1 || schemas[0].name != collection {
        return Err(ConfigClientError::ClientAgentTransportRequired);
    }
    Ok(schemas)
}

/// [`signing_schema`] of SDL that names its policies by their IDs, as a
/// user's own schema does: only the bundled SDL names built-in policies by
/// placeholder.
pub(super) fn written_signing_schema(
    sdl: &str,
    collection: &str,
) -> Result<::schema::CollectionVersion> {
    one_signing_schema(
        parse_signing_sdl_uncached(sdl, gents_protocol::schemas::HomePolicyIds::node_store())?,
        collection,
    )
}

fn one_signing_schema(
    mut schemas: Vec<::schema::CollectionVersion>,
    collection: &str,
) -> Result<::schema::CollectionVersion> {
    if schemas.len() != 1 || schemas[0].name != collection {
        return Err(ConfigClientError::ClientAgentTransportRequired);
    }
    Ok(schemas.remove(0))
}

pub(super) fn update_route(
    intent: bool,
    collection: crate::collection::Collection,
    http: bool,
) -> CreateRoute {
    if !intent {
        CreateRoute::Native
    } else if http && trusted_create_schema(collection).is_some() {
        CreateRoute::Signed
    } else {
        CreateRoute::Refuse
    }
}

pub(super) fn ordinary_mutation_allowed(intent: bool, mutation: bool) -> bool {
    !intent || !mutation
}

pub fn configuration_replacement_patch(
    collection: crate::collection::Collection,
    current: &Value,
    proposed: &Value,
) -> Result<Value> {
    let schema =
        trusted_create_schema(collection).ok_or(ConfigClientError::ClientAgentTransportRequired)?;
    let schemas = parse_signing_sdl(schema, gents_protocol::schemas::HomePolicyIds::node_store())?;
    let schema = schemas
        .first()
        .ok_or(ConfigClientError::ClientAgentTransportRequired)?;
    let mut patch = proposed.clone();
    let object = patch
        .as_object_mut()
        .ok_or(ConfigClientError::ClientConfigurationUpdateInvalid)?;
    for field in schema.fields.iter().filter(|field| field.immutable) {
        if let Some(value) = object.get(&field.name) {
            if current.get(&field.name) != Some(value) {
                return Err(ConfigClientError::ClientConfigurationImmutableField {
                    field: field.name.clone(),
                });
            }
            object.remove(&field.name);
        }
    }
    object.retain(|name, value| current.get(name) != Some(value));
    Ok(patch)
}

pub(super) fn update_target(mutation: &str, variables: &Value, collection: &str) -> Result<String> {
    let variables = variables
        .as_object()
        .ok_or(ConfigClientError::VariablesNotObject)?;
    let variables = variables
        .iter()
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    let parsed = query::query_parse::parse_request_with_limits(
        mutation,
        Some(&variables),
        None,
        query::QueryLimits::default(),
    )?;
    let query::query_parse::ParsedOperation::Mutation {
        mutations,
        excluded,
        explain: None,
    } = parsed
    else {
        return Err(ConfigClientError::ClientConfigurationUpdateInvalid);
    };
    if mutations.len() != 1
        || !excluded.is_empty()
        || mutations[0].mutation_type != query::MutationType::Update
        || mutations[0].collection_name != collection
        || mutations[0].encryption().is_some()
    {
        return Err(ConfigClientError::ClientConfigurationUpdateInvalid);
    }
    db::stream::signing::update::single_document_target(&mutations[0])
        .map(str::to_owned)
        .ok_or(ConfigClientError::ClientConfigurationUpdateInvalid)
}

pub(super) fn client_signer(
    endpoint: &GraphqlEndpoint,
) -> Result<defra_core::signing::SigningConfig> {
    let capability = endpoint
        .client_signing_capability
        .as_ref()
        .ok_or(ConfigClientError::ClientAgentSignerRequired)?;
    if endpoint.delegated_authorization.is_some()
        || endpoint.principal_did.as_deref() != Some(capability.did())
    {
        return Err(ConfigClientError::ClientSignerMismatch);
    }
    Ok((*capability.config).clone())
}

/// The signed create graph of `input` under the endpoint's held client key.
/// Signing is deterministic in the key and the input, so the same input
/// always yields the same first block and so the same document id.
async fn client_create_graph(
    endpoint: &GraphqlEndpoint,
    input: Value,
    schema: String,
    collection: String,
) -> Result<db::block::builder::ClientCreateSignatures> {
    let signer = client_signer(endpoint)?;
    let ids = endpoint.home_policy_ids().await?;
    let lineage = SigningLineage::resolve(endpoint, &collection, ids).await?;
    nuclei::task::spawn_blocking(move || {
        let mut schemas = signing_schema_arc(&schema, &collection, ids)?;
        if let Some(pin) = lineage {
            pin.apply(&mut std::sync::Arc::make_mut(&mut schemas)[0])?;
        }
        db::block::builder::ClientCreateSignatures::from_input(
            &storage::Crdts::default(),
            &schemas[0],
            &input,
            &signer,
        )
        .map_err(|source| ConfigClientError::ClientAgentGraph(Box::new(source)))
    })
    .join()
    .await
    .map_err(|error| ConfigClientError::ClientAgentGraphJoin(error.to_string()))?
}

/// Why a live DefraDB [`schema::CollectionVersion`] cannot be signed under a
/// caller's authored baseline SDL (Lean `ClientAgentCreation.authoredEvolutionRoute`).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AuthoredSchemaIncompatibility {
    #[error("authored baseline SDL could not be parsed: {0}")]
    InvalidBaseline(String),
    #[error("authored baseline SDL must declare a single collection")]
    NotSingleCollection,
    #[error("runtime collection {0} does not admit evolved client-signed versions")]
    RuntimeCollection(String),
    #[error("live collection {0} is inactive")]
    InactiveCollection(String),
    #[error("live collection {0} is a derived view or downsample")]
    DerivedCollection(String),
    #[error("collection name changed from {expected} to {actual}")]
    NameChanged { expected: String, actual: String },
    #[error("collection policy changed")]
    PolicyChanged,
    #[error("collection governance root changed")]
    GovernanceRootChanged,
    #[error("collection branchability changed")]
    BranchabilityChanged,
    #[error("collection vector embeddings changed")]
    EmbeddingsChanged,
    #[error("required field {0} is missing")]
    MissingField(String),
    #[error("field {field} changed type from {expected} to {actual}")]
    FieldTypeChanged {
        field: String,
        expected: String,
        actual: String,
    },
    #[error("field {0} changed CRDT or mutability semantics")]
    FieldSemanticsChanged(String),
    #[error("document input violates authored baseline field {0}")]
    BaselineInputInvalid(String),
    #[error("field {0} has a schema default and is omitted from the document input")]
    OmittedDefaultedField(String),
    #[error("non-null field {0} is missing or null in the document input")]
    MissingNonNullField(String),
}

impl AuthoredSchemaIncompatibility {
    /// Whether the failure originates in the caller's own baseline schema or
    /// fixture input rather than a live schema divergence.
    pub fn is_baseline_defect(&self) -> bool {
        matches!(
            self,
            Self::InvalidBaseline(_)
                | Self::NotSingleCollection
                | Self::RuntimeCollection(_)
                | Self::BaselineInputInvalid(_)
        )
    }
}

/// An active live [`schema::CollectionVersion`] validated against a caller's
/// authored baseline SDL and bound to the exact target document input (Lean
/// `ClientAgentCreation.authoredEvolutionRoute`). Only this validated wrapper
/// is accepted by [`super::ConfigApplyTxn::execute_client_signed_create_for_version`],
/// preventing arbitrary unvalidated remote schemas or mismatched inputs from
/// reaching the held User key.
#[derive(Debug, Clone)]
pub struct ValidatedSigningVersion {
    schema: ::schema::CollectionVersion,
    input: Value,
}

impl ValidatedSigningVersion {
    pub fn validate_authored_evolution(
        trusted_sdl: &str,
        live: &::schema::CollectionVersion,
        input: &Value,
        ids: &gents_protocol::schemas::HomePolicyIds,
    ) -> std::result::Result<Self, AuthoredSchemaIncompatibility> {
        let rendered = ids.render(trusted_sdl);
        let trusted_schemas = parse_signing_sdl(&rendered, ids)
            .map_err(|error| AuthoredSchemaIncompatibility::InvalidBaseline(error.to_string()))?;
        let [trusted] = trusted_schemas.as_slice() else {
            return Err(AuthoredSchemaIncompatibility::NotSingleCollection);
        };
        if crate::schema::catalog::is_runtime_collection(&trusted.name) {
            return Err(AuthoredSchemaIncompatibility::RuntimeCollection(
                trusted.name.clone(),
            ));
        }
        if crate::schema::catalog::is_runtime_collection(&live.name) {
            return Err(AuthoredSchemaIncompatibility::RuntimeCollection(
                live.name.clone(),
            ));
        }
        if !live.is_active {
            return Err(AuthoredSchemaIncompatibility::InactiveCollection(
                live.name.clone(),
            ));
        }
        if live.name != trusted.name {
            return Err(AuthoredSchemaIncompatibility::NameChanged {
                expected: trusted.name.clone(),
                actual: live.name.clone(),
            });
        }
        if live.query.is_some()
            || live.downsample_source.is_some()
            || live.is_generated()
            || live.is_embedded_only
            || live.is_placeholder
        {
            return Err(AuthoredSchemaIncompatibility::DerivedCollection(
                live.name.clone(),
            ));
        }
        if !policy_matches(trusted, live) {
            return Err(AuthoredSchemaIncompatibility::PolicyChanged);
        }
        if live.governance_root != trusted.governance_root {
            return Err(AuthoredSchemaIncompatibility::GovernanceRootChanged);
        }
        if live.is_branchable != trusted.is_branchable {
            return Err(AuthoredSchemaIncompatibility::BranchabilityChanged);
        }
        if live.vector_embeddings != trusted.vector_embeddings {
            return Err(AuthoredSchemaIncompatibility::EmbeddingsChanged);
        }
        for expected in trusted.fields.iter().filter(|f| !is_system_field(f)) {
            let Some(actual) = live.fields.iter().find(|f| f.name == expected.name) else {
                return Err(AuthoredSchemaIncompatibility::MissingField(
                    expected.name.clone(),
                ));
            };
            if !field_kind_compatible(&expected.kind, &actual.kind) {
                return Err(AuthoredSchemaIncompatibility::FieldTypeChanged {
                    field: expected.name.clone(),
                    expected: expected.kind.graphql_type_name().to_owned(),
                    actual: actual.kind.graphql_type_name().to_owned(),
                });
            }
            if actual.policy_relation != expected.policy_relation {
                return Err(AuthoredSchemaIncompatibility::PolicyChanged);
            }
            if actual.crdt_type != expected.crdt_type
                || actual.immutable != expected.immutable
                || actual.relation_name != expected.relation_name
                || actual.is_primary != expected.is_primary
                || actual.size != expected.size
            {
                return Err(AuthoredSchemaIncompatibility::FieldSemanticsChanged(
                    expected.name.clone(),
                ));
            }
        }
        for field in live.fields.iter().filter(|f| !is_system_field(f)) {
            if field.policy_relation.is_some()
                && !trusted.fields.iter().any(|base| base.name == field.name)
            {
                return Err(AuthoredSchemaIncompatibility::PolicyChanged);
            }
        }
        let supplied = input.as_object();
        for field in trusted.fields.iter().filter(|f| !is_system_field(f)) {
            if field_input_missing_default_or_non_null(field, supplied).is_some() {
                return Err(AuthoredSchemaIncompatibility::BaselineInputInvalid(
                    field.name.clone(),
                ));
            }
        }
        for field in live.fields.iter().filter(|f| !is_system_field(f)) {
            if let Some(error) = field_input_missing_default_or_non_null(field, supplied) {
                return Err(error);
            }
        }
        Ok(Self {
            schema: live.clone(),
            input: input.clone(),
        })
    }

    pub fn version(&self) -> &::schema::CollectionVersion {
        &self.schema
    }

    pub fn input(&self) -> &Value {
        &self.input
    }
}

fn is_system_field(field: &::schema::FieldDescription) -> bool {
    field.name == "_docID"
}

fn field_input_missing_default_or_non_null(
    field: &::schema::FieldDescription,
    supplied: Option<&serde_json::Map<String, Value>>,
) -> Option<AuthoredSchemaIncompatibility> {
    let value = supplied.and_then(|object| object.get(&field.name));
    if field
        .default_value
        .as_ref()
        .is_some_and(|default| !default.is_null())
        && value.is_none()
    {
        return Some(AuthoredSchemaIncompatibility::OmittedDefaultedField(
            field.name.clone(),
        ));
    }
    if let ::schema::FieldKind::Scalar(scalar) = field.kind {
        if scalar != scalar.base_kind() && value.is_none_or(Value::is_null) {
            return Some(AuthoredSchemaIncompatibility::MissingNonNullField(
                field.name.clone(),
            ));
        }
    }
    None
}

/// DefraDB's SDL parser leaves `policy_cid` unset while persisted versions may
/// carry the CID of `policy`. Match the policy description and verify any
/// persisted `policy_cid` commits to that exact policy (refusing unresolved
/// `policy_cid` values when `policy` is absent).
fn policy_matches(
    trusted: &::schema::CollectionVersion,
    live: &::schema::CollectionVersion,
) -> bool {
    if live.policy != trusted.policy {
        return false;
    }
    match (&live.policy, &live.policy_cid) {
        (None, Some(_)) => false,
        (Some(policy), Some(cid)) => {
            ::schema::generate_policy_cid(policy).is_ok_and(|expected| expected.to_string() == *cid)
        }
        _ => true,
    }
}

/// Scalar fields allow non-null tightening (`T` -> `T!`) when the supplied
/// input provides a non-null value; array element nullability and relation
/// targets must match exactly.
fn field_kind_compatible(expected: &::schema::FieldKind, actual: &::schema::FieldKind) -> bool {
    match (expected, actual) {
        (::schema::FieldKind::Scalar(expected), ::schema::FieldKind::Scalar(actual)) => {
            expected.base_kind() == actual.base_kind()
        }
        _ => expected == actual,
    }
}

async fn client_create_graph_for_version(
    endpoint: &GraphqlEndpoint,
    input: Value,
    schema: ::schema::CollectionVersion,
) -> Result<db::block::builder::ClientCreateSignatures> {
    let signer = client_signer(endpoint)?;
    nuclei::task::spawn_blocking(move || {
        db::block::builder::ClientCreateSignatures::from_input(
            &storage::Crdts::default(),
            &schema,
            &input,
            &signer,
        )
        .map_err(|source| ConfigClientError::ClientAgentGraph(Box::new(source)))
    })
    .join()
    .await
    .map_err(|error| ConfigClientError::ClientAgentGraphJoin(error.to_string()))?
}

fn client_sign_ws_url(endpoint: &GraphqlEndpoint) -> Result<String> {
    let mut url =
        url::Url::parse(endpoint.url()).map_err(|source| ConfigClientError::ParseEndpoint {
            url: endpoint.url().to_owned(),
            source,
        })?;
    let scheme = match url.scheme() {
        "http" => "ws",
        "https" => "wss",
        _ => return Err(ConfigClientError::ClientAgentTransportRequired),
    };
    if !url.path().ends_with("/graphql") || url.set_scheme(scheme).is_err() {
        return Err(ConfigClientError::ClientAgentTransportRequired);
    }
    url.set_path(&format!("{}/client-sign", url.path()));
    Ok(url.into())
}

async fn connect_client_sign_socket(
    url: &str,
    authorization: &str,
) -> Result<crate::ws::ClientWebSocket> {
    let request = super::client_signed_socket::websocket_request(url, authorization)
        .map_err(|source| ConfigClientError::ClientAgentSigning(Box::new(source)))?;
    let (socket, _) = crate::ws::connect_with_config(
        request,
        Some(super::client_signed_socket::websocket_config()),
    )
    .await
    .map_err(|error| ConfigClientError::ClientAgentConnection(Box::new(error)))?;
    Ok(socket)
}

/// Execute a batch of client-signed creates within `txn_id`. Signs all block
/// graphs in a single blocking pass with one cached schema lookup and one
/// authorization resolution. Defra admits each statement again on the same
/// connection. Only a clean response permits another start on that socket.
pub(super) async fn execute_batch(
    endpoint: &GraphqlEndpoint,
    txn_id: &str,
    single_mutation: &str,
    inputs: Vec<Value>,
    schema: String,
    collection: String,
) -> Result<Vec<Value>> {
    if inputs.is_empty() {
        return Ok(Vec::new());
    }
    let signer = client_signer(endpoint)?;
    let ids = endpoint.home_policy_ids().await?;
    let lineage = SigningLineage::resolve(endpoint, &collection, ids).await?;
    let ws_url = client_sign_ws_url(endpoint)?;
    let authorization = endpoint
        .runtime_authorization()
        .await?
        .ok_or(ConfigClientError::ClientAgentSignerRequired)?;

    let signed_items = nuclei::task::spawn_blocking(move || {
        let mut schemas = signing_schema_arc(&schema, &collection, ids)?;
        if let Some(pin) = lineage {
            pin.apply(&mut std::sync::Arc::make_mut(&mut schemas)[0])?;
        }
        let crdts = storage::Crdts::default();
        let mut items = Vec::with_capacity(inputs.len());
        for input in inputs {
            let graph = db::block::builder::ClientCreateSignatures::from_input(
                &crdts,
                &schemas[0],
                &input,
                &signer,
            )
            .map_err(|source| ConfigClientError::ClientAgentGraph(Box::new(source)))?;
            items.push((input, graph));
        }
        Ok::<_, ConfigClientError>(items)
    })
    .join()
    .await
    .map_err(|error| ConfigClientError::ClientAgentGraphJoin(error.to_string()))??;

    let mut socket = nuclei::time::timeout(
        Duration::from_secs(90),
        connect_client_sign_socket(&ws_url, &authorization),
    )
    .await
    .map_err(ConfigClientError::ClientAgentTimeout)??;
    let mut responses = Vec::with_capacity(signed_items.len());
    for (input, mut graph) in signed_items {
        let query = query::QueryRequest::new(single_mutation)
            .with_variables(serde_json::json!({ "input": input }));
        let response = nuclei::time::timeout(
            Duration::from_secs(90),
            super::client_signed_socket::execute_with_socket(
                &mut socket,
                query,
                Some(txn_id),
                &mut graph,
            ),
        )
        .await
        .map_err(ConfigClientError::ClientAgentTimeout)?
        .map_err(|source| ConfigClientError::ClientAgentSigning(Box::new(source)))?;
        responses.push(graphql::validate_txn_response(serde_json::to_value(
            response,
        )?)?);
    }

    Ok(responses)
}

impl super::ConfigAccess {
    /// The document id a client-signed create of `input` under the bundled
    /// `trusted_schema` stores, derived from its signed first block before
    /// anything is written. Only an endpoint holding the client key signs.
    pub async fn client_signed_create_doc_id(
        &self,
        input: &Value,
        trusted_schema: &str,
    ) -> Result<String> {
        let Self::Graphql(endpoint) = self else {
            return Err(ConfigClientError::ClientAgentSignerRequired);
        };
        let schemas = parse_signing_sdl(
            trusted_schema,
            gents_protocol::schemas::HomePolicyIds::node_store(),
        )?;
        let [schema] = schemas.as_slice() else {
            return Err(ConfigClientError::ClientConfigurationUpdateInvalid);
        };
        let graph = client_create_graph(
            endpoint,
            input.clone(),
            trusted_schema.to_owned(),
            schema.name.clone(),
        )
        .await?;
        Ok(graph.doc_id().to_owned())
    }
}

fn extract_input_variable(variables: &Value) -> Result<Value> {
    variables
        .get("input")
        .cloned()
        .ok_or(ConfigClientError::VariablesNotObject)
}

pub(super) async fn execute(
    endpoint: &GraphqlEndpoint,
    txn_id: &str,
    mutation: &str,
    variables: &Value,
    schema: String,
    collection: String,
) -> Result<Value> {
    let input = extract_input_variable(variables)?;
    let graph = client_create_graph(endpoint, input, schema, collection).await?;
    execute_graph(endpoint, txn_id, mutation, variables, graph).await
}

pub(super) async fn execute_for_version(
    endpoint: &GraphqlEndpoint,
    txn_id: &str,
    mutation: &str,
    variables: &Value,
    schema: ::schema::CollectionVersion,
) -> Result<Value> {
    let input = extract_input_variable(variables)?;
    let graph = client_create_graph_for_version(endpoint, input, schema).await?;
    execute_graph(endpoint, txn_id, mutation, variables, graph).await
}

async fn execute_graph(
    endpoint: &GraphqlEndpoint,
    txn_id: &str,
    mutation: &str,
    variables: &Value,
    mut graph: db::block::builder::ClientCreateSignatures,
) -> Result<Value> {
    let mut url =
        url::Url::parse(endpoint.url()).map_err(|source| ConfigClientError::ParseEndpoint {
            url: endpoint.url().to_owned(),
            source,
        })?;
    let scheme = match url.scheme() {
        "http" => "ws",
        "https" => "wss",
        _ => return Err(ConfigClientError::ClientAgentTransportRequired),
    };
    if !url.path().ends_with("/graphql") || url.set_scheme(scheme).is_err() {
        return Err(ConfigClientError::ClientAgentTransportRequired);
    }
    url.set_path(&format!("{}/client-sign", url.path()));
    let authorization = endpoint
        .runtime_authorization()
        .await?
        .ok_or(ConfigClientError::ClientAgentSignerRequired)?;
    let request = super::client_signed_socket::websocket_request(url.as_str(), &authorization)
        .map_err(|source| ConfigClientError::ClientAgentSigning(Box::new(source)))?;
    let query = query::QueryRequest::new(mutation).with_variables(variables.clone());
    let response = nuclei::time::timeout(Duration::from_secs(90), async {
        let (socket, _) = crate::ws::connect_with_config(
            request,
            Some(super::client_signed_socket::websocket_config()),
        )
        .await
        .map_err(|error| ConfigClientError::ClientAgentConnection(Box::new(error)))?;
        super::client_signed_socket::execute_with_socket(socket, query, Some(txn_id), &mut graph)
            .await
            .map_err(|source| ConfigClientError::ClientAgentSigning(Box::new(source)))
    })
    .await
    .map_err(ConfigClientError::ClientAgentTimeout)??;
    graphql::validate_txn_response(serde_json::to_value(response)?)
}

pub(super) struct SignedUpdateTarget {
    pub schema: String,
    pub collection: String,
    pub doc_id: String,
    pub snapshot: db::block::builder::ClientUpdateSnapshot,
}

/// Execute one client-approved update in the caller's existing transaction.
pub(super) async fn execute_update(
    endpoint: &GraphqlEndpoint,
    txn_id: &str,
    mutation: &str,
    variables: &Value,
    target: SignedUpdateTarget,
) -> Result<Value> {
    let signer = client_signer(endpoint)?;
    let ids = endpoint.home_policy_ids().await?;
    let lineage = SigningLineage::resolve(endpoint, &target.collection, ids).await?;
    let input = variables
        .get("input")
        .cloned()
        .ok_or(ConfigClientError::VariablesNotObject)?;
    let mut graph = nuclei::task::spawn_blocking(move || {
        let SignedUpdateTarget {
            schema,
            collection,
            doc_id,
            snapshot,
        } = target;
        let mut schema = signing_schema(&schema, &collection, ids)?;
        if let Some(pin) = lineage {
            pin.apply(&mut schema)?;
        }
        db::block::builder::ClientUpdateSignatures::from_input(
            &storage::Crdts::default(),
            &schema,
            &doc_id,
            &input,
            &snapshot,
            &signer,
        )
        .map_err(|source| ConfigClientError::ClientConfigurationGraph(Box::new(source)))
    })
    .join()
    .await
    .map_err(|error| ConfigClientError::ClientAgentGraphJoin(error.to_string()))??;
    let mut url =
        url::Url::parse(endpoint.url()).map_err(|source| ConfigClientError::ParseEndpoint {
            url: endpoint.url().to_owned(),
            source,
        })?;
    let scheme = match url.scheme() {
        "http" => "ws",
        "https" => "wss",
        _ => return Err(ConfigClientError::ClientAgentTransportRequired),
    };
    if !url.path().ends_with("/graphql") || url.set_scheme(scheme).is_err() {
        return Err(ConfigClientError::ClientAgentTransportRequired);
    }
    url.set_path(&format!("{}/client-sign", url.path()));
    let authorization = endpoint
        .runtime_authorization()
        .await?
        .ok_or(ConfigClientError::ClientAgentSignerRequired)?;
    let request = super::client_signed_socket::websocket_request(url.as_str(), &authorization)
        .map_err(|source| ConfigClientError::ClientAgentSigning(Box::new(source)))?;
    let query = query::QueryRequest::new(mutation).with_variables(variables.clone());
    let response = nuclei::time::timeout(Duration::from_secs(90), async {
        let (socket, _) = crate::ws::connect_with_config(
            request,
            Some(super::client_signed_socket::websocket_config()),
        )
        .await
        .map_err(|error| ConfigClientError::ClientAgentConnection(Box::new(error)))?;
        super::client_signed_socket::execute_with_socket(socket, query, Some(txn_id), &mut graph)
            .await
            .map_err(|source| ConfigClientError::ClientAgentSigning(Box::new(source)))
    })
    .await
    .map_err(ConfigClientError::ClientAgentTimeout)??;
    graphql::validate_txn_response(serde_json::to_value(response)?)
}

/// Execute one client-approved physical deletion in the caller's transaction.
pub(super) async fn execute_delete(
    endpoint: &GraphqlEndpoint,
    txn_id: &str,
    mutation: &str,
    schema: String,
    collection: String,
    doc_id: String,
    snapshot: db::block::builder::ClientUpdateSnapshot,
) -> Result<Value> {
    let signer = client_signer(endpoint)?;
    let ids = endpoint.home_policy_ids().await?;
    let lineage = SigningLineage::resolve(endpoint, &collection, ids).await?;
    let mut graph = nuclei::task::spawn_blocking(move || {
        let mut schema = signing_schema(&schema, &collection, ids)?;
        if let Some(pin) = lineage {
            pin.apply(&mut schema)?;
        }
        db::block::builder::ClientDeleteSignatures::from_snapshot(
            &schema, &doc_id, &snapshot, &signer,
        )
        .map_err(|source| ConfigClientError::ClientConfigurationDeleteGraph(Box::new(source)))
    })
    .join()
    .await
    .map_err(|error| ConfigClientError::ClientAgentGraphJoin(error.to_string()))??;
    let mut url =
        url::Url::parse(endpoint.url()).map_err(|source| ConfigClientError::ParseEndpoint {
            url: endpoint.url().to_owned(),
            source,
        })?;
    let scheme = match url.scheme() {
        "http" => "ws",
        "https" => "wss",
        _ => return Err(ConfigClientError::ClientAgentTransportRequired),
    };
    if !url.path().ends_with("/graphql") || url.set_scheme(scheme).is_err() {
        return Err(ConfigClientError::ClientAgentTransportRequired);
    }
    url.set_path(&format!("{}/client-sign", url.path()));
    let authorization = endpoint
        .runtime_authorization()
        .await?
        .ok_or(ConfigClientError::ClientAgentSignerRequired)?;
    let request = super::client_signed_socket::websocket_request(url.as_str(), &authorization)
        .map_err(|source| ConfigClientError::ClientAgentSigning(Box::new(source)))?;
    let query = query::QueryRequest::new(mutation);
    let response = nuclei::time::timeout(Duration::from_secs(90), async {
        let (socket, _) = crate::ws::connect_with_config(
            request,
            Some(super::client_signed_socket::websocket_config()),
        )
        .await
        .map_err(|error| ConfigClientError::ClientAgentConnection(Box::new(error)))?;
        super::client_signed_socket::execute_with_socket(socket, query, Some(txn_id), &mut graph)
            .await
            .map_err(|source| ConfigClientError::ClientAgentSigning(Box::new(source)))
    })
    .await
    .map_err(ConfigClientError::ClientAgentTimeout)??;
    graphql::validate_txn_response(serde_json::to_value(response)?)
}
/// Prepare the public native graph for one exact AgentRequest input using the held client key.
pub async fn prepare_request_evidence(
    signer: &dyn crate::identity::NodeIdentity,
    input: Value,
    ids: &'static gents_protocol::schemas::HomePolicyIds,
) -> Result<Value> {
    let capability = signer.client_signing_capability()?;
    if capability.did() != signer.did() {
        return Err(ConfigClientError::ClientSignerMismatch);
    }
    let signing = (*capability.config).clone();
    nuclei::task::spawn_blocking(move || {
        let schema = signing_schema(gents_protocol::schemas::AGENT_REQUEST, "AgentRequest", ids)?;
        let graph = db::block::builder::ClientCreateSignatures::from_input(
            &storage::Crdts::default(),
            &schema,
            &input,
            &signing,
        )
        .map_err(|source| ConfigClientError::ClientAgentGraph(Box::new(source)))?;
        Ok(serde_json::to_value(graph.evidence())?)
    })
    .join()
    .await
    .map_err(|error| ConfigClientError::ClientAgentGraphJoin(error.to_string()))?
}

pub async fn verify_request_evidence(
    input: Value,
    evidence: Value,
    ids: &'static gents_protocol::schemas::HomePolicyIds,
) -> Result<db::block::builder::VerifiedClientCreate> {
    nuclei::task::spawn_blocking(move || {
        let schema = signing_schema(gents_protocol::schemas::AGENT_REQUEST, "AgentRequest", ids)?;
        let evidence = serde_json::from_value(evidence)?;
        db::block::builder::VerifiedClientCreate::verify(
            &storage::Crdts::default(),
            &schema,
            &input,
            evidence,
        )
        .map_err(|source| ConfigClientError::ClientAgentGraph(Box::new(source)))
    })
    .join()
    .await
    .map_err(|error| ConfigClientError::ClientAgentGraphJoin(error.to_string()))?
}

#[cfg(test)]
mod conformance {
    use super::{
        ordinary_mutation_allowed, parse_signing_sdl, AuthoredSchemaIncompatibility, CreateRoute,
        ValidatedSigningVersion,
    };
    use crate::config_client::{ConfigClientError, GraphqlEndpoint};
    use gents_lean_vocab::families::client_agent_creation_authored_evolution::cases as authored_evolution_cases;
    use serde_json::json;

    #[test]
    fn ordinary_mutation_routes_match_the_lean_model() {
        gents_lean_vocab::families::identity_configuration_ordinary_mutation_allowed::replay(|i| {
            ordinary_mutation_allowed(i.client_intent, i.mutation)
        });
    }

    #[nuclei::test]
    async fn authored_evolution_routes_match_the_lean_model() -> anyhow::Result<()> {
        use super::super::ConfigAccess;
        use crate::identity::NodeIdentity;

        let ids = gents_protocol::schemas::HomePolicyIds::node_store();
        let parse = |sdl: &str| parse_signing_sdl(sdl, ids).unwrap().remove(0);
        let valid_baseline = "type FleetOrder { order_id: String status: String }";
        let valid_input = json!({"order_id": "ord-1", "status": "open"});
        let mutation =
            "mutation($input: FleetOrderMutationInputArg!) { create_FleetOrder(input: $input) { _docID } }";

        let directory = tempfile::tempdir()?;
        let root =
            crate::identity::KeyIdentity::load_or_create(directory.path().join("node"), None)?;
        let user =
            crate::identity::KeyIdentity::load_or_create(directory.path().join("user"), None)?;
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let url = format!("http://{}/api/v0/graphql", listener.local_addr()?);
        let node = std::sync::Arc::new(
            defra_node::Node::builder()
                .with_node_identity_did(root.did())
                .with_http(defra_node::HttpConfig::with_listener(listener)?)
                .build()
                .await?,
        );
        node.add_collection(&ids.render(valid_baseline)).await?;
        let local = ConfigAccess::local(node.clone());
        let routed = ConfigAccess::local_as(node.clone(), ::identity::Did::new(user.did())?)
            .with_client_signed_writes_through(
                GraphqlEndpoint::as_principal(&url, user.did())
                    .with_client_signing_capability(user.client_signing_capability()?)?,
            )?;
        let unsigned = ConfigAccess::Graphql(GraphqlEndpoint::as_principal(&url, user.did()));
        let pack_replayed = ConfigAccess::Graphql(
            GraphqlEndpoint::as_principal(&url, user.did())
                .with_client_signing_capability(user.client_signing_capability()?)?
                .with_pack_replay(std::sync::Arc::new(
                    crate::test_support::doubles::UnusedPackReplay,
                ))?,
        );

        let patch_json = serde_json::json!([{
            "op": "add",
            "path": "/FleetOrder/Fields/-",
            "value": {"Name": "notes", "Kind": "String"}
        }])
        .to_string();
        node.patch_collection(&patch_json, None).await?;
        let live_patched: ::schema::CollectionVersion = serde_json::from_value(
            routed
                .collection_version("FleetOrder")
                .await?
                .expect("patched FleetOrder active version"),
        )?;
        assert!(
            live_patched.previous_version.is_some(),
            "patched live version must advance PreviousVersion"
        );

        for case in authored_evolution_cases::<CreateRoute>() {
            let input = &case.input;
            let baseline = if !input.authored_baseline {
                ""
            } else if !input.single_collection {
                "type FleetOrder { order_id: String }\ntype Extra { id: String }"
            } else if !input.application_collection {
                gents_protocol::schemas::AGENT_REQUEST
            } else {
                valid_baseline
            };
            let mut live = if !input.application_collection {
                parse(&ids.render(gents_protocol::schemas::AGENT_REQUEST))
            } else if !input.live_fields_compatible {
                parse("type FleetOrder { order_id: String status: Int }")
            } else if !input.live_input_compatible {
                parse("type FleetOrder { order_id: String! status: String }")
            } else {
                live_patched.clone()
            };
            live.is_active = input.live_active;
            if !input.live_matches_name {
                live.name = "OtherOrder".into();
            }
            if !input.live_not_derived {
                live.query = Some(::schema::QuerySource::new(json!({})));
            }
            if !input.live_policy_matches {
                live.policy_cid = Some("bafy-policy".into());
            }
            let doc_input = if input.live_input_compatible {
                valid_input.clone()
            } else {
                json!({"status": "open"})
            };
            let variables = if input.input_matches_variables {
                json!({"input": doc_input})
            } else {
                json!({"input": {"order_id": "tampered", "status": "open"}})
            };

            let route = match ValidatedSigningVersion::validate_authored_evolution(
                baseline, &live, &doc_input, ids,
            ) {
                Err(_) => CreateRoute::Refuse,
                Ok(validated) => {
                    let access = if !input.not_pack_interpreter {
                        &pack_replayed
                    } else if !input.http {
                        &local
                    } else if input.held_signer {
                        &routed
                    } else {
                        &unsigned
                    };
                    let outcome = access
                        .transact_write("test.authored_evolution", |txn| {
                            let (variables, validated) = (&variables, &validated);
                            Box::pin(async move {
                                txn.execute_client_signed_create_for_version(
                                    mutation, variables, validated,
                                )
                                .await
                            })
                        })
                        .await;
                    match outcome {
                        Ok(_) => CreateRoute::Signed,
                        Err(error) => {
                            if !input.not_pack_interpreter || !input.input_matches_variables {
                                assert!(
                                    matches!(
                                        error,
                                        ConfigClientError::ClientConfigurationUpdateInvalid
                                    ),
                                    "expected ClientConfigurationUpdateInvalid, got {error:?}"
                                );
                            } else if !input.http {
                                assert!(
                                    matches!(
                                        error,
                                        ConfigClientError::ClientAgentTransportRequired
                                    ),
                                    "expected ClientAgentTransportRequired, got {error:?}"
                                );
                            } else if !input.held_signer {
                                assert!(
                                    matches!(error, ConfigClientError::ClientAgentSignerRequired),
                                    "expected ClientAgentSignerRequired, got {error:?}"
                                );
                            }
                            CreateRoute::Refuse
                        }
                    }
                }
            };
            case.check(route);
        }

        let mut downsample = live_patched.clone();
        downsample.downsample_source = Some(::schema::QuerySource::new(json!({})));
        assert!(matches!(
            ValidatedSigningVersion::validate_authored_evolution(
                valid_baseline,
                &downsample,
                &valid_input,
                ids
            ),
            Err(AuthoredSchemaIncompatibility::DerivedCollection(_))
        ));

        let mut chunk_collection = live_patched.clone();
        chunk_collection.chunk_of = Some(::schema::ChunkSource {
            collection: "Parent".into(),
            field_name: "body".into(),
        });
        assert!(matches!(
            ValidatedSigningVersion::validate_authored_evolution(
                valid_baseline,
                &chunk_collection,
                &valid_input,
                ids
            ),
            Err(AuthoredSchemaIncompatibility::DerivedCollection(_))
        ));

        let mut governed = live_patched.clone();
        governed.governance_root = Some("gov-root-1".into());
        assert!(matches!(
            ValidatedSigningVersion::validate_authored_evolution(
                valid_baseline,
                &governed,
                &valid_input,
                ids
            ),
            Err(AuthoredSchemaIncompatibility::GovernanceRootChanged)
        ));

        let underscore_baseline = "type FleetMeta { _tag: String status: String }";
        let underscore_broken = parse("type FleetMeta { _tag: Int status: String }");
        assert!(matches!(
            ValidatedSigningVersion::validate_authored_evolution(
                underscore_baseline,
                &underscore_broken,
                &json!({"_tag": "a", "status": "open"}),
                ids
            ),
            Err(AuthoredSchemaIncompatibility::FieldTypeChanged { ref field, .. }) if field == "_tag"
        ));

        let strict_baseline = "type FleetStrict { order_id: String! status: String }";
        let strict_live =
            parse("type FleetStrict { order_id: String! status: String notes: String }");
        let err = ValidatedSigningVersion::validate_authored_evolution(
            strict_baseline,
            &strict_live,
            &json!({"status": "open"}),
            ids,
        )
        .expect_err("omitting a baseline non-null field must be a baseline defect");
        assert!(matches!(
            err,
            AuthoredSchemaIncompatibility::BaselineInputInvalid(ref f) if f == "order_id"
        ));
        assert!(err.is_baseline_defect());

        let defaulted = parse(
            r#"type FleetOrder { order_id: String status: String tier: String @default(value: "std") }"#,
        );
        let err = ValidatedSigningVersion::validate_authored_evolution(
            valid_baseline,
            &defaulted,
            &valid_input,
            ids,
        )
        .expect_err("live-introduced defaulted field must be incompatible");
        assert!(matches!(
            err,
            AuthoredSchemaIncompatibility::OmittedDefaultedField(ref f) if f == "tier"
        ));
        assert!(!err.is_baseline_defect());

        let arr_baseline = "type FleetTags { tags: [String] }";
        let arr_tight = parse("type FleetTags { tags: [String!] }");
        assert!(matches!(
            ValidatedSigningVersion::validate_authored_evolution(
                arr_baseline,
                &arr_tight,
                &json!({"tags": ["a"]}),
                ids
            ),
            Err(AuthoredSchemaIncompatibility::FieldTypeChanged { ref field, .. }) if field == "tags"
        ));

        let policied_baseline =
            r#"type ScopedOrder @policy(id: "policy-1", resource: "orders") { order_id: String }"#;
        let mut policied_live = parse(
            r#"type ScopedOrder @policy(id: "policy-1", resource: "orders") { order_id: String notes: String }"#,
        );
        let expected_cid = ::schema::generate_policy_cid(policied_live.policy.as_ref().unwrap())
            .unwrap()
            .to_string();
        policied_live.policy_cid = Some(expected_cid);
        assert!(ValidatedSigningVersion::validate_authored_evolution(
            policied_baseline,
            &policied_live,
            &json!({"order_id": "ord-1"}),
            ids
        )
        .is_ok());

        policied_live.policy_cid = Some("bafy-wrong-cid".into());
        assert!(matches!(
            ValidatedSigningVersion::validate_authored_evolution(
                policied_baseline,
                &policied_live,
                &json!({"order_id": "ord-1"}),
                ids
            ),
            Err(AuthoredSchemaIncompatibility::PolicyChanged)
        ));

        let mut changed_field_policy = live_patched.clone();
        changed_field_policy
            .fields
            .iter_mut()
            .find(|field| field.name == "order_id")
            .unwrap()
            .policy_relation = Some("parent".into());
        assert!(matches!(
            ValidatedSigningVersion::validate_authored_evolution(
                valid_baseline,
                &changed_field_policy,
                &valid_input,
                ids
            ),
            Err(AuthoredSchemaIncompatibility::PolicyChanged)
        ));

        let mut added_field_policy = live_patched.clone();
        added_field_policy
            .fields
            .iter_mut()
            .find(|field| field.name == "notes")
            .unwrap()
            .policy_relation = Some("reader".into());
        assert!(matches!(
            ValidatedSigningVersion::validate_authored_evolution(
                valid_baseline,
                &added_field_policy,
                &valid_input,
                ids
            ),
            Err(AuthoredSchemaIncompatibility::PolicyChanged)
        ));

        node.shutdown().await?;
        Ok(())
    }
}
