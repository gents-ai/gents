use serde_json::Value;
use std::time::Duration;

use super::{graphql, ConfigClientError, GraphqlEndpoint, Result};

async fn goal_delete_snapshot(
    txn: &super::ConfigApplyTxn<'_>,
    doc_id: &str,
) -> Result<db::block::builder::ClientUpdateSnapshot> {
    let history = defra_http::client_signed_update::history_request(doc_id);
    let response = txn
        .execute_with_variables(
            &history.query,
            &history.variables.unwrap_or_else(|| serde_json::json!({})),
        )
        .await?;
    let response: query::QueryResponse =
        serde_json::from_value(response).map_err(ConfigClientError::ClientSignedSnapshotDecode)?;
    defra_http::client_signed_update::snapshot_from_response(doc_id, &response)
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
    tokio::task::spawn_blocking(move || {
        let schema = signing_schema(gents_protocol::schemas::GOAL, "Goal", ids)?;
        let graph = db::block::builder::ClientDeleteSignatures::from_snapshot(
            &schema, &doc_id, &snapshot, &signing,
        )
        .map_err(|source| ConfigClientError::ClientConfigurationDeleteGraph(Box::new(source)))?;
        Ok(serde_json::to_value(graph.evidence())?)
    })
    .await
    .map_err(ConfigClientError::ClientAgentGraphJoin)?
}

pub async fn verify_goal_delete_evidence(
    txn: &super::ConfigApplyTxn<'_>,
    doc_id: &str,
    evidence: Value,
) -> Result<db::block::builder::VerifiedClientMutation> {
    let snapshot = goal_delete_snapshot(txn, doc_id).await?;
    let doc_id = doc_id.to_owned();
    let ids = txn.home_policy_ids().await?;
    tokio::task::spawn_blocking(move || {
        let schema = signing_schema(gents_protocol::schemas::GOAL, "Goal", ids)?;
        let evidence = serde_json::from_value(evidence)?;
        db::block::builder::VerifiedClientMutation::verify_delete(
            &schema, &doc_id, &snapshot, evidence,
        )
        .map_err(|source| ConfigClientError::ClientVerifiedMutationGraph(Box::new(source)))
    })
    .await
    .map_err(ConfigClientError::ClientAgentGraphJoin)?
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
        tokio::task::spawn_blocking(move || {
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
        .await
        .map_err(crate::identity::IdentityError::JoinRemoteSigning)?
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
    defra_http::client_signed_update::single_document_target(&mutations[0])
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
    tokio::task::spawn_blocking(move || {
        let schemas = signing_schema_arc(&schema, &collection, ids)?;
        db::block::builder::ClientCreateSignatures::from_input(
            &storage::Crdts::default(),
            &schemas[0],
            &input,
            &signer,
        )
        .map_err(|source| ConfigClientError::ClientAgentGraph(Box::new(source)))
    })
    .await
    .map_err(ConfigClientError::ClientAgentGraphJoin)?
}

fn client_sign_ws_url(endpoint: &GraphqlEndpoint) -> Result<String> {
    let mut url =
        reqwest::Url::parse(endpoint.url()).map_err(|source| ConfigClientError::ParseEndpoint {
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
) -> Result<
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
> {
    let request = defra_http::client_signed_create::websocket_request(url, authorization)
        .map_err(|source| ConfigClientError::ClientAgentSigning(Box::new(source)))?;
    let (socket, _) = tokio_tungstenite::connect_async_with_config(
        request,
        Some(defra_http::client_signed_create::websocket_config()),
        false,
    )
    .await
    .map_err(|error| ConfigClientError::ClientAgentConnection(Box::new(error)))?;
    Ok(socket)
}

/// Execute a batch of client-signed creates within `txn_id`. Signs all block
/// graphs in a single blocking pass with one cached schema lookup and one
/// authorization resolution, then executes statements sequentially on `txn_id`
/// while pre-connecting the next WebSocket handshake concurrently.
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
    let ws_url = client_sign_ws_url(endpoint)?;
    let authorization = endpoint
        .runtime_authorization()
        .await?
        .ok_or(ConfigClientError::ClientAgentSignerRequired)?;

    let signed_items = tokio::task::spawn_blocking(move || {
        let schemas = signing_schema_arc(&schema, &collection, ids)?;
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
    .await
    .map_err(ConfigClientError::ClientAgentGraphJoin)??;

    let mut responses = Vec::with_capacity(signed_items.len());
    let mut prefetched_socket: Option<
        Result<
            tokio_tungstenite::WebSocketStream<
                tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
            >,
        >,
    > = None;

    let total = signed_items.len();
    for (idx, (input, mut graph)) in signed_items.into_iter().enumerate() {
        let socket = match prefetched_socket.take() {
            Some(Ok(socket)) => socket,
            Some(Err(_)) | None => tokio::time::timeout(
                Duration::from_secs(90),
                connect_client_sign_socket(&ws_url, &authorization),
            )
            .await
            .map_err(ConfigClientError::ClientAgentTimeout)??,
        };

        let query = query::QueryRequest::new(single_mutation)
            .with_variables(serde_json::json!({ "input": input }));
        let exec_fut = tokio::time::timeout(Duration::from_secs(90), async {
            defra_http::client_signed_create::execute_with_socket(
                socket,
                query,
                Some(txn_id),
                &mut graph,
            )
            .await
            .map_err(|source| ConfigClientError::ClientAgentSigning(Box::new(source)))
        });

        let response = if idx + 1 < total {
            let next_connect_fut = connect_client_sign_socket(&ws_url, &authorization);
            let (exec_res, next_res) = tokio::join!(exec_fut, next_connect_fut);
            prefetched_socket = Some(next_res);
            exec_res.map_err(ConfigClientError::ClientAgentTimeout)??
        } else {
            exec_fut
                .await
                .map_err(ConfigClientError::ClientAgentTimeout)??
        };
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

pub(super) async fn execute(
    endpoint: &GraphqlEndpoint,
    txn_id: &str,
    mutation: &str,
    variables: &Value,
    schema: String,
    collection: String,
) -> Result<Value> {
    let input = variables
        .get("input")
        .cloned()
        .ok_or(ConfigClientError::VariablesNotObject)?;
    let mut graph = client_create_graph(endpoint, input, schema, collection).await?;
    let mut url =
        reqwest::Url::parse(endpoint.url()).map_err(|source| ConfigClientError::ParseEndpoint {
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
    let request = defra_http::client_signed_create::websocket_request(url.as_str(), &authorization)
        .map_err(|source| ConfigClientError::ClientAgentSigning(Box::new(source)))?;
    let query = query::QueryRequest::new(mutation).with_variables(variables.clone());
    let response = tokio::time::timeout(Duration::from_secs(90), async {
        let (socket, _) = tokio_tungstenite::connect_async_with_config(
            request,
            Some(defra_http::client_signed_create::websocket_config()),
            false,
        )
        .await
        .map_err(|error| ConfigClientError::ClientAgentConnection(Box::new(error)))?;
        defra_http::client_signed_create::execute_with_socket(
            socket,
            query,
            Some(txn_id),
            &mut graph,
        )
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
    let input = variables
        .get("input")
        .cloned()
        .ok_or(ConfigClientError::VariablesNotObject)?;
    let mut graph = tokio::task::spawn_blocking(move || {
        let SignedUpdateTarget {
            schema,
            collection,
            doc_id,
            snapshot,
        } = target;
        let schema = signing_schema(&schema, &collection, ids)?;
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
    .await
    .map_err(ConfigClientError::ClientAgentGraphJoin)??;
    let mut url =
        reqwest::Url::parse(endpoint.url()).map_err(|source| ConfigClientError::ParseEndpoint {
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
    let request = defra_http::client_signed_create::websocket_request(url.as_str(), &authorization)
        .map_err(|source| ConfigClientError::ClientAgentSigning(Box::new(source)))?;
    let query = query::QueryRequest::new(mutation).with_variables(variables.clone());
    let response = tokio::time::timeout(Duration::from_secs(90), async {
        let (socket, _) = tokio_tungstenite::connect_async_with_config(
            request,
            Some(defra_http::client_signed_create::websocket_config()),
            false,
        )
        .await
        .map_err(|error| ConfigClientError::ClientAgentConnection(Box::new(error)))?;
        defra_http::client_signed_update::execute_with_socket(
            socket,
            query,
            Some(txn_id),
            &mut graph,
        )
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
    let mut graph = tokio::task::spawn_blocking(move || {
        let schema = signing_schema(&schema, &collection, ids)?;
        db::block::builder::ClientDeleteSignatures::from_snapshot(
            &schema, &doc_id, &snapshot, &signer,
        )
        .map_err(|source| ConfigClientError::ClientConfigurationDeleteGraph(Box::new(source)))
    })
    .await
    .map_err(ConfigClientError::ClientAgentGraphJoin)??;
    let mut url =
        reqwest::Url::parse(endpoint.url()).map_err(|source| ConfigClientError::ParseEndpoint {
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
    let request = defra_http::client_signed_create::websocket_request(url.as_str(), &authorization)
        .map_err(|source| ConfigClientError::ClientAgentSigning(Box::new(source)))?;
    let query = query::QueryRequest::new(mutation);
    let response = tokio::time::timeout(Duration::from_secs(90), async {
        let (socket, _) = tokio_tungstenite::connect_async_with_config(
            request,
            Some(defra_http::client_signed_create::websocket_config()),
            false,
        )
        .await
        .map_err(|error| ConfigClientError::ClientAgentConnection(Box::new(error)))?;
        defra_http::client_signed_delete::execute_with_socket(
            socket,
            query,
            Some(txn_id),
            &mut graph,
        )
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
    tokio::task::spawn_blocking(move || {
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
    .await
    .map_err(ConfigClientError::ClientAgentGraphJoin)?
}

pub async fn verify_request_evidence(
    input: Value,
    evidence: Value,
    ids: &'static gents_protocol::schemas::HomePolicyIds,
) -> Result<db::block::builder::VerifiedClientCreate> {
    tokio::task::spawn_blocking(move || {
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
    .await
    .map_err(ConfigClientError::ClientAgentGraphJoin)?
}

#[cfg(test)]
mod conformance {
    use super::ordinary_mutation_allowed;

    #[test]
    fn ordinary_mutation_routes_match_the_lean_model() {
        gents_lean_vocab::families::identity_configuration_ordinary_mutation_allowed::replay(|i| {
            ordinary_mutation_allowed(i.client_intent, i.mutation)
        });
    }
}
