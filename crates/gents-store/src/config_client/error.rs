use gents_protocol::error_chain::ErrorChain;

use super::txn::{
    NativeOperationAbandoned, ReentrantEmbeddedWrite, EMBEDDED_TRANSACTION_STORAGE_STEP_TIMEOUT,
};
use super::write_telemetry::{ConflictSource, WriteTelemetryError};

/// Lean `AccessClassification.StoreTransientClass`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoreTransientClass {
    NotTransient,
    TransientUncommitted,
    TransientUnknownOutcome,
}

impl StoreTransientClass {
    pub const fn is_transient(self) -> bool {
        !matches!(self, Self::NotTransient)
    }

    pub const fn outcome_unknown(self) -> bool {
        matches!(self, Self::TransientUnknownOutcome)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigClientError {
    #[error("shared device enrollment requires the account that owns the group and device Node")]
    SharedDeviceAdmission,
    #[cfg(feature = "embedded-node")]
    #[error("reading the runtime's client authentication audience")]
    RuntimeAuthenticationRead(#[source] Box<defra_node::Error>),
    #[error("runtime endpoint cache is unavailable")]
    RuntimeEndpointCache,
    #[error("reading the selected runtime's authentication metadata")]
    RuntimeAuthenticationHttp(#[source] Box<net::Error>),
    #[error("runtime authentication metadata returned HTTP {0}")]
    RuntimeAuthenticationStatus(net::http::StatusCode),
    #[error("runtime authentication metadata does not identify the selected Node")]
    RuntimeAuthenticationIdentity,
    #[error("the runtime has not advertised usable client authentication; reconnect the runtime")]
    RuntimeAuthenticationUnavailable,
    #[error("the home's status could not be authenticated: {0}")]
    HomeStatusUnauthenticated(gents_protocol::home_attestation::HomeStatusRefusal),
    #[error("this read adapter does not support GraphQL variables")]
    ReadVariablesUnsupported,
    #[error("the configuration reader does not admit rows by their owner")]
    ConfigurationReadUnsupported,
    #[error(transparent)]
    PackApproval(#[from] super::PackApprovalError),
    #[error(transparent)]
    Delegation(#[from] super::DelegationError),
    #[error("a write for a User was refused")]
    UserWrite(#[from] super::user_write::UserWriteRefusal),
    #[error("verified pack effect failed")]
    PackEvidence(#[source] Box<super::PackEvidenceError>),
    #[error("client Agent publication journal could not be recorded")]
    ClientAgentJournal(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("client Agent publication is interrupted or unconfirmed; inspect the retained publication journal before repair")]
    ClientAgentPublicationUnconfirmed(#[source] Box<ConfigClientError>),
    #[error("HTTP authentication and client signing require a locally held actor key")]
    ClientAgentSignerRequired,
    #[error("held client signing key does not match the authenticated actor or bearer")]
    ClientSignerMismatch,
    #[error("client-signed Agent creation is unavailable for this transaction")]
    ClientAgentTransportRequired,
    #[error("client-signed writes require a running HTTP endpoint; start the runtime and retry")]
    EmbeddedClientSigningUnavailable,
    #[error("client-signed updates are unavailable for this collection or transaction")]
    ClientConfigurationUpdateUnsupported,
    #[error("client-authorized HTTP mutations require the client-signed transaction owner")]
    ClientUnsignedMutationUnsupported,
    #[error("client-signed update requires one explicit document and matching collection")]
    ClientConfigurationUpdateInvalid,
    #[error("configuration removal was not confirmed")]
    DesiredStateRemovalUnconfirmed,
    #[error("client-signed delete requires one exact document and a trusted configuration schema")]
    ClientConfigurationDeleteInvalid,
    #[error("client-signed deletion did not confirm the requested document")]
    ClientConfigurationDeleteNotApplied,
    #[error("immutable configuration field {field} cannot be changed")]
    ClientConfigurationImmutableField { field: String },
    #[error("configuration mutation did not update {collection} {node_did}/{id}; the document may be unavailable or the actor may lack update permission")]
    ConfigurationMutationNotApplied {
        collection: &'static str,
        node_did: String,
        id: String,
    },
    #[error("building the client-signed configuration update graph")]
    ClientConfigurationGraph(#[source] Box<db::Error>),
    #[error("validating the client-signed mutation history response")]
    ClientSignedSnapshotHistory(#[source] Box<db::Error>),
    #[error("decoding the client-signed mutation history response")]
    ClientSignedSnapshotDecode(#[source] serde_json::Error),
    #[error("building the client-signed configuration delete graph")]
    ClientConfigurationDeleteGraph(#[source] Box<db::Error>),
    #[error("verifying the client-signed configuration mutation graph")]
    ClientVerifiedMutationGraph(#[source] Box<db::Error>),
    #[error("building the client-signed Agent graph")]
    ClientAgentGraph(#[source] Box<db::Error>),
    #[error("joining client-signed Agent graph preparation: {0}")]
    ClientAgentGraphJoin(String),
    #[error("client-signed Agent conversation failed")]
    ClientAgentSigning(#[source] Box<super::client_signed_socket::ClientSignedTransportError>),
    #[error("client-signed Agent connection failed")]
    ClientAgentConnection(#[source] Box<crate::ws::WsConnectError>),
    #[error("client-signed Agent conversation timed out")]
    ClientAgentTimeout(#[source] nuclei::time::error::Elapsed),
    #[error("a DefraDB Bearer authorization is required")]
    BearerRequired,
    #[error("GraphQL subscriptions require an authenticated remote endpoint")]
    RemoteSubscriptionRequired,
    #[error("GraphQL subscription response is not an event stream: {0:?}")]
    SubscriptionContentType(Option<String>),
    #[error("GraphQL subscription handshake timed out")]
    SubscriptionHandshake(#[source] nuclei::time::error::Elapsed),
    #[error("reading GraphQL subscription events")]
    SubscriptionStream(#[source] Box<crate::sse::EventStreamError<net::Error>>),
    #[error("unexpected GraphQL subscription event: {0}")]
    SubscriptionEvent(String),
    /// The runtime ended the stream because its subscriber no longer holds
    /// node read permission (`gents-end: revoked`): a refusal, not a
    /// transport failure to renew past.
    #[error("the runtime ended this subscription: its subscriber lost node read permission")]
    SubscriptionRevoked,
    #[error("invalid authorization header")]
    AuthorizationHeader(#[source] net::http::header::InvalidHeaderValue),
    #[error("expected GraphQL endpoint ending in /graphql, got {graphql}")]
    GraphqlApiBase { graphql: String },
    #[error("ConfigAccess::write requires a GraphQL mutation document")]
    MutationDocumentRequired,
    #[error("ConfigAccess::execute requires a GraphQL query document")]
    QueryDocumentRequired,
    #[error(transparent)]
    LensConfig(#[from] lens::Error),
    #[error(transparent)]
    TransactionConflict(TransactionConflict),
    /// The callback asks to be run again from the start with `note`
    /// recorded. The transaction owner runs it again once per distinct note
    /// while it can discard the attempt; otherwise this is the failure.
    #[error("the transaction could not run again without part of its work")]
    RerunRequested(#[source] RerunRequest),
    /// Displays the whole wrapped chain and also exposes it as the source.
    #[error("{}", ErrorChain(.0.as_ref()))]
    StorageFailure(#[source] Box<ConfigClientError>),
    #[error(transparent)]
    WriteTelemetry(#[from] WriteTelemetryError),
    #[error(transparent)]
    Reentrant(#[from] ReentrantEmbeddedWrite),
    #[error(fmt = gents_protocol::error_chain::held)]
    Protocol(#[from] gents_protocol::graphql::GraphqlError),
    #[error(transparent)]
    Identity(Box<crate::identity::IdentityError>),
    #[cfg(feature = "embedded-node")]
    #[error(transparent)]
    Node(Box<defra_node::Error>),
    #[error(transparent)]
    Query(Box<query::error::QueryError>),
    #[error(transparent)]
    Http(Box<net::Error>),
    #[error(transparent)]
    AuthorizationValue(#[from] net::http::header::ToStrError),
    #[error(transparent)]
    Response(#[from] crate::graphql::GraphqlResponseError),
    #[error("parsing GraphQL endpoint {url}")]
    ParseEndpoint {
        url: String,
        #[source]
        source: <url::Url as std::str::FromStr>::Err,
    },
    #[error("GraphQL endpoint {url} has no host")]
    EndpointHost { url: String },
    #[error("encoding DefraDB bearer header")]
    BearerHeader(#[source] net::http::header::InvalidHeaderValue),
    #[error("owned native operation requires local access")]
    LocalAccessRequired,
    #[error("plugin data actor does not match the transaction actor")]
    TransactionActorMismatch,
    #[error("validated managed Agent signing capability is required")]
    ManagedAgentSignerRequired,
    #[error("node access control has no owner to issue this change as")]
    NodeAcpOwnerUnknown,
    #[error(
        "{member}'s Node administration is still to be removed, so no node permission is \
         granted to it; the removal completes when a client of the Node owner or a Node \
         administrator connects"
    )]
    AdministrationRemovalPending { member: String },
    #[error("the owed Node administration removal was not closed")]
    OwedRemovalUnconfirmed,
    #[error("the runtime did not answer how this write's access changes stand")]
    OwedAwait(#[source] Box<crate::identity::RemoteAgentProvisionError>),
    #[error("the transaction to wait for is not one this node opened")]
    OwedAwaitTransaction,
    #[error(
        "this home's access control did not answer who may read what this decision reads; \
         nothing was decided, try again in a moment"
    )]
    DecisionReadUnanswered,
    #[error("an access check of what this decision reads failed; nothing was decided")]
    DecisionReadFailed,
    #[error("a document relationship requires an authenticated actor")]
    RelationshipActorRequired,
    #[error("invalid transaction owner observation response")]
    InvalidOwnerObservation,
    #[error("invalid document relationship actor")]
    RelationshipTargetIdentity(#[source] identity::Error),
    #[error("transaction committed, but document relationships remain incomplete for creator {creator}: {pending:?}")]
    CommittedRelationshipsIncomplete {
        creator: String,
        pending: Vec<super::ConfigRelationshipGrant>,
        #[source]
        source: Box<ConfigClientError>,
    },
    #[error("transaction outcome is unconfirmed; document relationships may be incomplete for creator {creator}: {pending:?}")]
    UnconfirmedRelationships {
        creator: String,
        pending: Vec<super::ConfigRelationshipGrant>,
        #[source]
        source: Box<ConfigClientError>,
    },
    #[error("node operation requires an authenticated runtime identity")]
    NodePermissionActorRequired,
    #[error("invalid node operation identity")]
    NodePermissionIdentity(#[source] identity::Error),
    #[error("native admin status could not be observed")]
    NativeAdminObservation(#[source] Box<db::Error>),
    /// `Identity.Configuration.repairUsersetSelection`: the explicit repair
    /// is a destructive admin decision, refused for `refusal`.
    #[error("selected {selection} is unavailable, and its dangling selection repair is refused: {refusal}")]
    DanglingSelectionRepairRefused {
        selection: String,
        refusal: super::DestructiveRefusal,
    },
    #[error("native node permission could not be observed")]
    NativePermissionObservation(#[source] Box<db::Error>),
    #[error("reconciling native tool permission projections")]
    ToolPermissionReconciliation(#[source] Box<db::Error>),
    #[error("node permission grant failed ({status}): {body}")]
    NodePermissionStatus {
        status: net::http::StatusCode,
        body: String,
    },
    #[error("{operation} returned HTTP {status}")]
    HttpOperationStatus {
        operation: &'static str,
        status: net::http::StatusCode,
    },
    #[error(transparent)]
    PolicyId(#[from] crate::identity::PolicyIdError),
    #[error(
        "policy {policy_id} is not registered on this local-ACP home; deterministic pack policy \
         creation over HTTP requires Vera ACP or local node access"
    )]
    DeterministicPolicyUnsupportedOverHttp { policy_id: String },
    #[error(
        "Vera policy {policy_id} is not registered yet and nonce-scoped Vera policies must be \
         created by home node {node_did}; register it as the node actor first"
    )]
    DeterministicVeraPolicyRequiresNodeActor { policy_id: String, node_did: String },
    #[error("transactional relationship request failed ({status}): {body}")]
    RelationshipStatus {
        status: net::http::StatusCode,
        body: String,
    },
    #[error(
        "this backend does not support transaction-bound relationship or permission operations"
    )]
    TransactionAuthorizationUnsupported,
    #[error("a read whose rows the runtime uses must select each row's _docID")]
    RuntimeUseRowWithoutDocId,
    #[error("invalid resource relationship target")]
    InvalidResourceRelationshipTarget,
    #[error("arrival cursor {cursor_key} resolved to multiple documents")]
    DuplicateEventCursor { cursor_key: String },
    #[error("{collection} {doc_id} is not owned by this runtime or one of its Agents")]
    OwnerStagedRelationshipUnmanaged { collection: String, doc_id: String },
    /// A relationship change by an actor that neither owns the document nor
    /// holds a relation managing the changed one (`Identity.Household.mayManage`).
    #[cfg(feature = "embedded-node")]
    #[error(
        "only the identity that created this document, or one that manages this kind of access \
         to it, can change who it is shared with; make this change as one of those identities"
    )]
    RelationshipNotManaged(#[source] Box<defra_node::Error>),
    #[error("the requesting actor may not change relationships of {collection} {doc_id}")]
    OwnerStagedRelationshipDenied { collection: String, doc_id: String },
    /// The grant names a target its operation does not admit
    /// (`Identity.OwnerStaged.out_of_kind_grant_is_refused`).
    #[error("{collection} {doc_id} may not grant that target through the runtime")]
    OwnerStagedTargetRefused { collection: String, doc_id: String },
    /// An HTTP apply revoked its planned owner-staged relations, but the
    /// transaction that then wrote its documents derived different
    /// revocations (`Identity.OwnerStaged.changed_plan_is_refused_and_no_wider`).
    /// Nothing was committed; the completed revocations stay.
    #[error(
        "the configuration changed while it was applied: {revoked} owner-staged \
         revocation(s) were completed, but the apply now needs different ones; \
         nothing was committed, apply it again"
    )]
    OwnerStagedPlanChanged { revoked: usize },
    /// The planning transaction of an HTTP apply could not be confirmed
    /// discarded, so none of its owner-staged revocations was sent and the
    /// apply was not run again.
    #[error(
        "the configuration was not applied: its planning transaction could not be \
         confirmed discarded, so no relationship was changed; apply it again"
    )]
    OwnerStagedPlanUnconfirmed,
    /// The planning pass of an HTTP apply dispatched a client-signed graph and
    /// its caller did not authorize rerunning it, so nothing was revoked.
    #[error(
        "the configuration was not applied: it needs owner-staged revocations, \
         and its caller does not allow its signed writes to be rebuilt; nothing was changed"
    )]
    OwnerStagedPlanReplayUnauthorized,
    #[error("owner-staged route refused the command ({status}): {body}")]
    OwnerStagedRouteStatus {
        status: net::http::StatusCode,
        body: String,
    },
    #[error("the runtime refused the Agent's host grant ({status}): {body}")]
    HostGrantStatus {
        status: net::http::StatusCode,
        body: String,
    },
    #[error("document relationship request failed ({status}): {body}")]
    DocumentRelationshipStatus {
        status: net::http::StatusCode,
        body: String,
    },
    #[error("transactional permission observation returned no decision")]
    PermissionObservationMissing,
    #[error("runtime identity cannot act for agent document work")]
    RuntimeDocumentActor,
    #[error("{}", super::graphql_query_failure(endpoint, source))]
    HttpQuery {
        endpoint: String,
        #[source]
        source: Box<ConfigClientError>,
    },
    #[error("posting schema SDL to {url}")]
    PostSchema {
        url: String,
        #[source]
        source: Box<net::Error>,
    },
    #[error("reading schema SDL response from {url}")]
    ReadSchemaResponse {
        url: String,
        #[source]
        source: Box<net::Error>,
    },
    #[error("schema SDL request to {url} failed with {status}: {body}")]
    SchemaStatus {
        url: String,
        status: net::http::StatusCode,
        body: String,
    },
    #[cfg(feature = "embedded-node")]
    #[error("adding schema SDL")]
    AddSchema(#[source] Box<defra_node::Error>),
    #[error("fetching collection versions from {url}")]
    FetchCollectionVersions {
        url: String,
        #[source]
        source: Box<net::Error>,
    },
    #[error("decoding collection versions from {url}")]
    DecodeCollectionVersions {
        url: String,
        #[source]
        source: Box<net::Error>,
    },
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(
        "the pinned DefraDB HTTP API does not expose collection materialization; use the schema tool on the runtime node"
    )]
    MaterializeUnsupported,
    #[error("the pinned DefraDB HTTP API does not purge documents; run this on the node itself")]
    PurgeUnsupported,
    #[error("schema HTTP request requires an HTTP endpoint")]
    SchemaEndpointRequired,
    #[error("schema operation at {url}")]
    SchemaOperation {
        url: String,
        #[source]
        source: Box<net::Error>,
    },
    #[error("schema operation failed ({status}): {body}")]
    SchemaOperationStatus {
        status: net::http::StatusCode,
        body: String,
    },
    #[error("serializing active collection version")]
    SerializeCollectionVersion(#[source] serde_json::Error),
    #[error("building DefraDB configuration HTTP client")]
    HttpClientBuild(#[source] Box<net::Error>),
    #[error("joining DefraDB configuration HTTP client initialization: {0}")]
    HttpClientJoin(String),
    #[error("posting GraphQL mutation to {endpoint}")]
    PostMutation {
        endpoint: String,
        #[source]
        source: Box<net::Error>,
    },
    #[error("reading GraphQL mutation response from {endpoint}")]
    ReadMutationResponse {
        endpoint: String,
        #[source]
        source: Box<net::Error>,
    },
    #[error("decoding GraphQL mutation response from {endpoint}")]
    DecodeMutationResponse {
        endpoint: String,
        #[source]
        source: Box<net::Error>,
    },
    /// Error list returned by DefraDB; its source exposes storage exhaustion.
    #[error(fmt = gents_protocol::error_chain::held)]
    Database(#[from] gents_protocol::database_error::GraphqlFailure),
    /// Error list returned by the embedded DefraDB node.
    #[error("graphql returned errors: {}", format_embedded_graphql_errors(.errors))]
    EmbeddedGraphqlErrors {
        errors: Vec<query::QueryResponseError>,
    },
    #[error("posting tx begin to {endpoint}")]
    PostTxBegin {
        endpoint: String,
        #[source]
        source: Box<net::Error>,
    },
    #[error("reading tx begin body")]
    ReadTxBegin(#[source] Box<net::Error>),
    #[error("tx begin returned HTTP {status} from {endpoint}: {body}")]
    TxBeginStatus {
        status: net::http::StatusCode,
        endpoint: String,
        body: String,
    },
    #[error("tx begin returned HTTP {status} from {endpoint}")]
    TxBeginStorageFull {
        status: net::http::StatusCode,
        endpoint: String,
        #[source]
        source: gents_protocol::database_error::StorageFull,
    },
    #[error("decoding tx begin body")]
    DecodeTxBegin(#[source] serde_json::Error),
    #[error("tx begin missing id")]
    TxBeginMissingId,
    #[error("posting transactional GraphQL to {endpoint}")]
    PostTxGraphql {
        endpoint: String,
        #[source]
        source: Box<net::Error>,
    },
    #[error("reading transactional GraphQL from {endpoint}")]
    ReadTxGraphql {
        endpoint: String,
        #[source]
        source: Box<net::Error>,
    },
    #[error("decoding transactional GraphQL from {endpoint}")]
    DecodeTxGraphql {
        endpoint: String,
        #[source]
        source: Box<net::Error>,
    },
    #[error("posting tx commit to {endpoint}")]
    PostTxCommit {
        endpoint: String,
        #[source]
        source: Box<net::Error>,
    },
    #[error("reading tx commit body")]
    ReadTxCommit(#[source] Box<net::Error>),
    #[error("tx commit returned HTTP {status} from {endpoint}: {body}")]
    TxCommitStatus {
        status: net::http::StatusCode,
        endpoint: String,
        body: String,
    },
    #[error("tx commit returned HTTP {status} from {endpoint}: {body}")]
    TxCommitStorageFull {
        status: net::http::StatusCode,
        endpoint: String,
        body: String,
        #[source]
        source: gents_protocol::database_error::StorageFull,
    },
    #[error("posting tx discard to {endpoint}")]
    PostTxDiscard {
        endpoint: String,
        #[source]
        source: Box<net::Error>,
    },
    #[error("reading tx discard body")]
    ReadTxDiscard(#[source] Box<net::Error>),
    #[error("tx discard returned HTTP {status} from {endpoint}: {body}")]
    TxDiscardStatus {
        status: net::http::StatusCode,
        endpoint: String,
        body: String,
    },
    #[error("owned embedded operation ended without a result")]
    OwnedOperationEnded(#[source] nuclei::sync::oneshot::error::RecvError),
    #[error("embedded node already has a live store claim")]
    StoreClaimHeld,
    #[error("embedded write gate is closed: {error}")]
    WriteGateClosed { error: nuclei::sync::AcquireError },
    #[error(
        "embedded transaction write admission for {operation} timed out after {timeout:?}; {active_owner_count} active owners, longest-held owner {owner_operation} held for {owner_held_ms}ms"
    )]
    WriteAdmissionTimeout {
        operation: &'static str,
        timeout: std::time::Duration,
        active_owner_count: usize,
        owner_operation: &'static str,
        owner_held_ms: u64,
    },
    #[error("embedded transaction is poisoned by an abandoned native operation")]
    PoisonedByAbandonedOperation(#[source] NativeOperationAbandoned),
    #[error(
        "embedded execute caller timed out after {:?}; native operation remains owned",
        EMBEDDED_TRANSACTION_STORAGE_STEP_TIMEOUT
    )]
    ExecuteCallerTimeout(#[source] NativeOperationAbandoned),
    #[error("native signed execution task ended without a response")]
    ExecutionTaskEnded(#[source] NativeOperationAbandoned),
    #[error("commit rejected after an abandoned native transaction operation")]
    CommitAfterAbandonedOperation(#[source] NativeOperationAbandoned),
    #[error("rollback deferred until abandoned native transaction operations return")]
    RollbackDeferred(#[source] NativeOperationAbandoned),
    #[error(
        "embedded auto-commit caller timed out after {:?}; native operation and write gate remain owned",
        EMBEDDED_TRANSACTION_STORAGE_STEP_TIMEOUT
    )]
    AutoCommitCallerTimeout(#[source] NativeOperationAbandoned),
    #[error("native auto-commit task ended without a response")]
    AutoCommitTaskEnded(#[source] NativeOperationAbandoned),
    #[error("embedded transaction {phase} timed out after {timeout:?}")]
    PhaseTimeout {
        phase: &'static str,
        timeout: std::time::Duration,
    },
    #[error("begin_txn")]
    BeginTransaction {
        #[source]
        source: query::TransactionError,
    },
    #[error("native transaction owner ended before registration")]
    OwnerEndedBeforeRegistration,
    #[error("native transaction registration")]
    Registration(#[source] nuclei::sync::oneshot::error::RecvError),
    #[error("begin HTTP transaction task: {0}")]
    BeginTask(String),
    #[error("GraphQL variables must be an object")]
    VariablesNotObject,
    #[error("native transaction responses require embedded access")]
    EmbeddedAccessRequired,
    #[error("authenticated transaction owner observations require embedded access")]
    OwnerObservationRequiresEmbedded,
    #[error("commit_txn")]
    CommitTransaction {
        #[source]
        source: query::TransactionError,
    },
    #[error("rollback_txn")]
    RollbackTransaction {
        #[source]
        source: query::TransactionError,
    },
    #[error("injected transaction read storage failure")]
    InjectedReadStorageFailure,
    #[error("injected failure after successful transaction mutation {count}")]
    InjectedMutationFailure { count: usize },
    #[error("injected failure of the {relation} relationship change on {collection}")]
    InjectedRelationshipFailure {
        collection: String,
        relation: String,
    },
    #[error("injected failure of auto-commit write {operation}")]
    InjectedAutoCommitFailure { operation: &'static str },
    #[error("injected receipt loss after committed transaction")]
    InjectedReceiptLoss,
    #[error("injected rollback failure")]
    InjectedRollbackFailure,
}

impl From<crate::identity::IdentityError> for ConfigClientError {
    fn from(error: crate::identity::IdentityError) -> Self {
        Self::Identity(Box::new(error))
    }
}

impl ConfigClientError {
    /// DefraDB's explicit structured refusal or an HTTP authentication/ACP
    /// rejection. A missing or hidden document is not evidence of either.
    pub fn is_permission_denied(&self) -> bool {
        let denied = |status: net::http::StatusCode| {
            matches!(
                status,
                net::http::StatusCode::UNAUTHORIZED | net::http::StatusCode::FORBIDDEN
            )
        };
        match self {
            Self::Query(error) => matches!(
                error.as_ref(),
                query::error::QueryError::PermissionDenied(_)
            ),
            // A local relationship change the actor may not manage is the
            // native counterpart of the HTTP relationship endpoint's 401/403.
            #[cfg(feature = "embedded-node")]
            Self::Node(error) => native_permission_denied(error),
            #[cfg(feature = "embedded-node")]
            Self::RelationshipNotManaged(_) => true,
            Self::SubscriptionRevoked => true,
            Self::EmbeddedGraphqlErrors { errors } => errors.iter().any(|error| {
                error.code() == Some(gents_protocol::database_error::PERMISSION_DENIED_CODE)
                    || gents_protocol::database_error::is_node_access_refusal_message(
                        &error.message,
                    )
            }),
            Self::RelationshipStatus { status, body }
            | Self::DocumentRelationshipStatus { status, body } => {
                denied(*status)
                    || (matches!(
                        *status,
                        net::http::StatusCode::BAD_REQUEST
                            | net::http::StatusCode::UNPROCESSABLE_ENTITY
                    ) && gents_protocol::database_error::is_relationship_access_refusal_message(
                        body,
                    ))
            }
            Self::NodePermissionStatus { status, .. }
            | Self::HttpOperationStatus { status, .. }
            | Self::SchemaStatus { status, .. }
            | Self::SchemaOperationStatus { status, .. }
            | Self::TxBeginStatus { status, .. }
            | Self::TxCommitStatus { status, .. }
            | Self::TxDiscardStatus { status, .. } => denied(*status),
            Self::Response(crate::graphql::GraphqlResponseError::Access(error))
            | Self::StorageFailure(error)
            | Self::HttpQuery { source: error, .. } => error.is_permission_denied(),
            _ => {
                self.database_failure().is_some_and(
                    gents_protocol::database_error::GraphqlFailure::is_permission_denied,
                ) || self.refused_by_runtime()
            }
        }
    }

    /// DefraDB refused the source projection the acting client tried to apply.
    pub fn is_source_projection_denied(&self) -> bool {
        match self {
            Self::Query(error) => matches!(
                error.as_ref(),
                query::error::QueryError::PermissionDenied(message)
                    if gents_protocol::database_error::is_source_projection_refusal_message(message)
            ),
            #[cfg(feature = "embedded-node")]
            Self::Node(error) => native_source_projection_denied(error),
            Self::EmbeddedGraphqlErrors { errors } => errors.iter().any(|error| {
                error.code().is_none_or(|code| {
                    code == gents_protocol::database_error::PERMISSION_DENIED_CODE
                }) && gents_protocol::database_error::is_source_projection_refusal_message(
                    &error.message,
                )
            }),
            Self::Response(crate::graphql::GraphqlResponseError::Access(error))
            | Self::StorageFailure(error)
            | Self::HttpQuery { source: error, .. } => error.is_source_projection_denied(),
            _ => self.database_failure().is_some_and(
                gents_protocol::database_error::GraphqlFailure::is_source_projection_refusal,
            ),
        }
    }

    /// The runtime answered with an HTTP authentication or node ACP refusal,
    /// so it is serving and refused this caller before reading a document.
    pub fn refused_by_runtime(&self) -> bool {
        self.transport_error()
            .and_then(net::Error::status)
            .is_some_and(|status| {
                matches!(
                    status,
                    net::http::StatusCode::UNAUTHORIZED | net::http::StatusCode::FORBIDDEN
                )
            })
            || self
                .database_failure()
                .is_some_and(gents_protocol::database_error::GraphqlFailure::is_node_access_refusal)
    }

    /// Whether the edge of a Vera home refused this request's identity token
    /// and asked for a delegation, which is told as an update of Gents
    /// (`Identity.HeldAudience.told`). External premise: only that edge
    /// answers 401 with `DELEGATION_REQUIRED_CODE`.
    pub fn edge_requires_delegation(&self) -> bool {
        use gents_protocol::delegation_audience::DELEGATION_REQUIRED_CODE;
        let named = |status: &net::http::StatusCode, body: &str| {
            *status == net::http::StatusCode::UNAUTHORIZED
                && serde_json::from_str::<serde_json::Value>(body).is_ok_and(|body| {
                    body.get("code").and_then(serde_json::Value::as_str)
                        == Some(DELEGATION_REQUIRED_CODE)
                })
        };
        match self.access() {
            Self::Protocol(error) => error.refusal_code().is_some_and(|(status, code)| {
                status == net::http::StatusCode::UNAUTHORIZED && code == DELEGATION_REQUIRED_CODE
            }),
            Self::StorageFailure(error) | Self::HttpQuery { source: error, .. } => {
                error.edge_requires_delegation()
            }
            Self::NodePermissionStatus { status, body }
            | Self::RelationshipStatus { status, body }
            | Self::OwnerStagedRouteStatus { status, body }
            | Self::HostGrantStatus { status, body }
            | Self::DocumentRelationshipStatus { status, body }
            | Self::SchemaStatus { status, body, .. }
            | Self::SchemaOperationStatus { status, body }
            | Self::TxBeginStatus { status, body, .. }
            | Self::TxCommitStatus { status, body, .. } => named(status, body),
            _ => false,
        }
    }

    pub fn is_query_timeout(&self) -> bool {
        match self.access() {
            Self::HttpQuery { source, .. } | Self::StorageFailure(source) => {
                source.is_query_timeout()
            }
            Self::EmbeddedGraphqlErrors { errors } => matches!(
                errors.as_slice(),
                [error]
                    if error.code().is_none()
                        && gents_protocol::database_error::is_query_timeout_message(&error.message)
            ),
            error => error
                .database_failure()
                .is_some_and(gents_protocol::database_error::GraphqlFailure::is_query_timeout),
        }
    }

    /// Lean `AccessClassification.StoreFailure.transientClass`: whether this
    /// store error is a transient contention or timeout failure, and whether
    /// its write outcome may have landed despite returning an error.
    pub fn transient_store_class(&self) -> StoreTransientClass {
        if gents_protocol::database_error::is_storage_full(self) {
            return StoreTransientClass::NotTransient;
        }
        if self.lost_before_commit() {
            return StoreTransientClass::TransientUncommitted;
        }
        if self.is_permission_denied() {
            return StoreTransientClass::NotTransient;
        }
        match self.access() {
            Self::StorageFailure(source) | Self::HttpQuery { source, .. } => {
                source.transient_store_class()
            }
            Self::TransactionConflict(_)
            | Self::WriteAdmissionTimeout { .. }
            | Self::PoisonedByAbandonedOperation(_)
            | Self::RollbackDeferred(_) => StoreTransientClass::TransientUncommitted,
            Self::PhaseTimeout { .. }
            | Self::ExecuteCallerTimeout(_)
            | Self::AutoCommitCallerTimeout(_)
            | Self::CommitAfterAbandonedOperation(_)
            | Self::ExecutionTaskEnded(_)
            | Self::AutoCommitTaskEnded(_)
            | Self::OwnedOperationEnded(_) => StoreTransientClass::TransientUnknownOutcome,
            error if error.is_query_timeout() => StoreTransientClass::TransientUnknownOutcome,
            error if error.is_retryable_database_conflict() => {
                StoreTransientClass::TransientUncommitted
            }
            _ => StoreTransientClass::NotTransient,
        }
    }

    /// Whether this store error is a transient contention or timeout failure
    /// (Lean `AccessClassification.StoreTransientClass.isTransient`).
    pub fn is_transient_store_failure(&self) -> bool {
        self.transient_store_class().is_transient()
    }

    /// What a node answered this request with that may refuse the
    /// credential it presented (`Identity.HeldAudience.refusalOf`): a 401 or
    /// 403, a bearer expired before dispatch, or a delegation outside its window.
    pub(crate) fn credential_answer(
        &self,
    ) -> Option<gents_protocol::delegation_audience::CredentialAnswer> {
        use gents_protocol::delegation_audience::CredentialAnswer;
        if self
            .database_failure()
            .is_some_and(gents_protocol::database_error::GraphqlFailure::expired_before_dispatch)
        {
            return Some(CredentialAnswer::ExpiredBeforeDispatch);
        }
        if self.delegation_outside_window() {
            return Some(CredentialAnswer::OutsideWindow);
        }
        self.credential_refusal_status()
            .map(|status| CredentialAnswer::of_status(status.as_u16()))
    }

    fn delegation_outside_window(&self) -> bool {
        match self {
            Self::Response(crate::graphql::GraphqlResponseError::Access(error))
            | Self::StorageFailure(error)
            | Self::HttpQuery { source: error, .. } => error.delegation_outside_window(),
            _ => self.database_failure().is_some_and(
                gents_protocol::database_error::GraphqlFailure::is_delegation_outside_window,
            ),
        }
    }

    /// The 401 or 403 a node answered this request with, which may refuse
    /// the credential it presented (`Identity.HeldAudience.refusalOf`).
    pub(crate) fn credential_refusal_status(&self) -> Option<net::http::StatusCode> {
        let status = match self.access() {
            Self::NodePermissionStatus { status, .. }
            | Self::HttpOperationStatus { status, .. }
            | Self::RelationshipStatus { status, .. }
            | Self::DocumentRelationshipStatus { status, .. }
            | Self::OwnerStagedRouteStatus { status, .. }
            | Self::SchemaStatus { status, .. }
            | Self::SchemaOperationStatus { status, .. }
            | Self::TxBeginStatus { status, .. }
            | Self::TxCommitStatus { status, .. }
            | Self::TxDiscardStatus { status, .. } => Some(*status),
            access => access.transport_error().and_then(net::Error::status),
        }?;
        matches!(
            status,
            net::http::StatusCode::UNAUTHORIZED | net::http::StatusCode::FORBIDDEN
        )
        .then_some(status)
    }

    /// The HTTP transport source held by this typed access error, if any.
    pub fn transport_error(&self) -> Option<&net::Error> {
        match self {
            Self::Http(source)
            | Self::RuntimeAuthenticationHttp(source)
            | Self::HttpClientBuild(source)
            | Self::ReadTxBegin(source)
            | Self::ReadTxCommit(source)
            | Self::ReadTxDiscard(source)
            | Self::PostSchema { source, .. }
            | Self::ReadSchemaResponse { source, .. }
            | Self::FetchCollectionVersions { source, .. }
            | Self::DecodeCollectionVersions { source, .. }
            | Self::SchemaOperation { source, .. }
            | Self::PostMutation { source, .. }
            | Self::ReadMutationResponse { source, .. }
            | Self::DecodeMutationResponse { source, .. }
            | Self::PostTxBegin { source, .. }
            | Self::PostTxGraphql { source, .. }
            | Self::ReadTxGraphql { source, .. }
            | Self::DecodeTxGraphql { source, .. }
            | Self::PostTxCommit { source, .. }
            | Self::PostTxDiscard { source, .. } => Some(source.as_ref()),
            Self::Protocol(error) => error.transport_error(),
            Self::StorageFailure(source) | Self::HttpQuery { source, .. } => {
                source.transport_error()
            }
            Self::Response(crate::graphql::GraphqlResponseError::Access(source)) => {
                source.transport_error()
            }
            _ => None,
        }
    }
    /// The access error this one carries: a GraphQL response owner forwarding
    /// an access failure adds no meaning of its own, so classification looks
    /// through it.
    fn access(&self) -> &ConfigClientError {
        match self {
            Self::Response(crate::graphql::GraphqlResponseError::Access(error)) => error.access(),
            _ => self,
        }
    }

    /// Whether the transaction owner classified this failure as a replayable conflict.
    pub fn is_transaction_conflict(&self) -> bool {
        self.transaction_conflict().is_some()
    }

    /// For a conflict, whether a client may repeat the failed operation (Lean
    /// `TransactionReplay.clientMayRepeat`): the attempt that met it did not
    /// commit. `None` for any other failure.
    pub fn conflict_repeatable(&self) -> Option<bool> {
        match self.access() {
            Self::TransactionConflict(conflict) => Some(conflict.repeatable),
            _ => None,
        }
    }

    /// The store's account of the race a conflict lost, for diagnostics.
    pub fn conflict_detail(&self) -> Option<&str> {
        match self.access() {
            Self::TransactionConflict(conflict) => conflict.detail.as_deref(),
            _ => None,
        }
    }

    /// Marks a conflict as met at a commit the store did not confirm aborted.
    pub(super) fn mark_unconfirmed_commit(&mut self) {
        match self {
            Self::TransactionConflict(conflict) => conflict.repeatable = false,
            Self::Response(crate::graphql::GraphqlResponseError::Access(error)) => {
                error.mark_unconfirmed_commit()
            }
            _ => {}
        }
    }

    /// The conflict origin when the transaction owner may replay this failure.
    pub(crate) fn transaction_conflict(&self) -> Option<ConflictSource> {
        match self.access() {
            Self::TransactionConflict(conflict) => Some(conflict.origin),
            _ => None,
        }
    }

    /// The note of a callback's request to run the transaction again.
    pub(crate) fn rerun_note(&self) -> Option<&RerunNote> {
        match self.access() {
            Self::RerunRequested(request) => Some(&request.note),
            _ => None,
        }
    }

    /// A storage failure the transaction owner classified while running an
    /// attempt, as opposed to an error the callback returned.
    pub(crate) fn is_storage_failure(&self) -> bool {
        matches!(self.access(), Self::StorageFailure(_))
    }

    /// A relationship request the node refused. When its request authorization
    /// had expired, the endpoint's cached bearer is the stale one, so the next
    /// request mints a fresh bearer.
    pub(crate) fn refused_relationship(
        endpoint: &super::GraphqlEndpoint,
        status: net::http::StatusCode,
        body: String,
    ) -> Self {
        let refused = Self::RelationshipStatus { status, body };
        if refused.lost_before_commit() {
            endpoint.memory.forget_bearer();
        }
        refused
    }

    /// Whether the attempt ended before it could commit, on the transaction's
    /// own carrier: the signing connection reset (while connecting or while
    /// signing), or the request's authorization expired before its
    /// transaction's turn or before dispatch.
    fn lost_before_commit(&self) -> bool {
        use async_tungstenite::tungstenite::error::ProtocolError;
        use gents_protocol::database_error::is_authorization_expired_message;

        match self.access() {
            Self::StorageFailure(source) | Self::HttpQuery { source, .. } => {
                source.lost_before_commit()
            }
            Self::ClientAgentSigning(source) => matches!(
                source.as_ref(),
                super::client_signed_socket::ClientSignedTransportError::Session(
                    db::stream::signing::ClientSigningError::Connection(_)
                )
            ),
            Self::ClientAgentConnection(source) => matches!(
                source.as_ref(),
                crate::ws::WsConnectError::Handshake(
                    crate::ws::WsError::Io(_)
                        | crate::ws::WsError::Protocol(ProtocolError::ResetWithoutClosingHandshake)
                )
            ),
            Self::RelationshipStatus { status, body }
            | Self::DocumentRelationshipStatus { status, body } => {
                *status == net::http::StatusCode::FORBIDDEN
                    && is_authorization_expired_message(body)
            }
            other => other.database_failure().is_some_and(|failure| {
                failure.is_authorization_expired() || failure.expired_before_dispatch()
            }),
        }
    }

    /// A caller stopped waiting while the native operation stays owned by its
    /// worker, so the outcome of that operation is not yet known.
    pub(crate) fn native_operation_abandoned(&self) -> bool {
        match self {
            Self::PoisonedByAbandonedOperation(_)
            | Self::ExecuteCallerTimeout(_)
            | Self::ExecutionTaskEnded(_)
            | Self::CommitAfterAbandonedOperation(_)
            | Self::RollbackDeferred(_)
            | Self::AutoCommitCallerTimeout(_)
            | Self::AutoCommitTaskEnded(_) => true,
            Self::Response(crate::graphql::GraphqlResponseError::Access(error))
            | Self::StorageFailure(error)
            | Self::HttpQuery { source: error, .. } => error.native_operation_abandoned(),
            _ => false,
        }
    }

    /// An identity key refused for its permissions, through the transparent
    /// identity variant and the access wrappers.
    pub fn insecure_key(&self) -> Option<&crate::identity::InsecureKeyPermissions> {
        match self {
            Self::Identity(error) => error.insecure_key(),
            Self::Response(crate::graphql::GraphqlResponseError::Access(error))
            | Self::StorageFailure(error)
            | Self::HttpQuery { source: error, .. } => error.insecure_key(),
            _ => None,
        }
    }

    /// The GraphQL errors DefraDB answered over HTTP, whichever owner carried
    /// them; each wraps them transparently, so `source()` cannot reach them.
    pub(super) fn database_failure(
        &self,
    ) -> Option<&gents_protocol::database_error::GraphqlFailure> {
        match self {
            Self::Database(failure)
            | Self::Response(crate::graphql::GraphqlResponseError::Database(failure)) => {
                Some(failure)
            }
            Self::Protocol(error) => error.database_failure(),
            _ => None,
        }
    }

    /// The access check a strict read failed on, whichever owner carried
    /// DefraDB's answer.
    pub fn access_check(&self) -> Option<super::decision_read::AccessCheck> {
        match self {
            Self::EmbeddedGraphqlErrors { errors } => errors
                .iter()
                .filter_map(|error| error.code())
                .find_map(super::decision_read::AccessCheck::from_code),
            Self::Response(crate::graphql::GraphqlResponseError::Access(error))
            | Self::StorageFailure(error)
            | Self::HttpQuery { source: error, .. } => error.access_check(),
            _ => self
                .database_failure()
                .and_then(gents_protocol::database_error::GraphqlFailure::access_check),
        }
    }

    /// DefraDB answered the operation with a store conflict its GraphQL
    /// errors code as retryable.
    pub fn is_retryable_database_conflict(&self) -> bool {
        match self {
            Self::EmbeddedGraphqlErrors { errors } => {
                !self.is_permission_denied()
                    && errors
                        .iter()
                        .any(|error| error.code() == Some(query::executor::TXN_CONFLICT_ERROR_CODE))
            }
            Self::Response(crate::graphql::GraphqlResponseError::Access(error))
            | Self::StorageFailure(error)
            | Self::HttpQuery { source: error, .. } => error.is_retryable_database_conflict(),
            _ => self
                .database_failure()
                .is_some_and(gents_protocol::database_error::GraphqlFailure::is_retryable_conflict),
        }
    }

    /// The database processed the operation and answered with GraphQL errors,
    /// as opposed to a transport, storage or local failure.
    pub fn is_graphql_rejection(&self) -> bool {
        match self {
            Self::EmbeddedGraphqlErrors { .. } => true,
            Self::Response(crate::graphql::GraphqlResponseError::Access(error))
            | Self::StorageFailure(error)
            | Self::HttpQuery { source: error, .. } => error.is_graphql_rejection(),
            _ => self.database_failure().is_some(),
        }
    }

    /// DefraDB rejected the GraphQL query itself (for example invalid filter
    /// syntax or an unknown field), as opposed to a transport, storage-full,
    /// permission, credential, conflict, or transient failure.
    pub fn is_graphql_query_rejection(&self) -> bool {
        self.is_graphql_rejection()
            && !self.is_transaction_conflict()
            && !self.is_retryable_database_conflict()
            && !self.is_permission_denied()
            && !self.is_transient_store_failure()
            && !gents_protocol::database_error::is_storage_full(self)
            && self.credential_answer().is_none()
            && self.access_check().is_none()
    }
}

fn format_embedded_graphql_errors(errors: &[query::QueryResponseError]) -> String {
    errors
        .iter()
        .map(|error| {
            let mut details = Vec::new();
            if let Some(code) = error.code().filter(|code| !code.is_empty()) {
                details.push(format!("code={code}"));
            }
            if let Some(path) = error.path.as_deref().filter(|path| !path.is_empty()) {
                details.push(format!("path={}", path.join(".")));
            }
            if details.is_empty() {
                error.message.clone()
            } else {
                format!("{} ({})", error.message, details.join(", "))
            }
        })
        .collect::<Vec<_>>()
        .join("; ")
}

impl From<query::error::QueryError> for ConfigClientError {
    fn from(error: query::error::QueryError) -> Self {
        Self::Query(Box::new(error))
    }
}

#[cfg(feature = "embedded-node")]
impl From<defra_node::Error> for ConfigClientError {
    fn from(error: defra_node::Error) -> Self {
        Self::Node(Box::new(error))
    }
}

impl From<net::Error> for ConfigClientError {
    fn from(error: net::Error) -> Self {
        Self::Http(Box::new(error))
    }
}

/// An opaque cause a transaction callback names when it asks to be run again
/// ([`ConfigClientError::RerunRequested`]). Later attempts of the same
/// transaction read it back through [`super::ConfigApplyTxn::rerun_notes`];
/// its meaning belongs to the callback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RerunNote(String);

impl RerunNote {
    pub fn new(note: impl Into<String>) -> Self {
        Self(note.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A callback's request to run its transaction again, carried as the source
/// of [`ConfigClientError::RerunRequested`]. An owner enum that wraps the store
/// error transparently forwards `source()` past it, so the transaction owner
/// finds the request one level below, where no wrapper can hide it.
#[derive(Debug, thiserror::Error)]
#[error("a transaction callback asked to run again without part of its work")]
pub struct RerunRequest {
    note: RerunNote,
    #[source]
    cause: Box<dyn std::error::Error + Send + Sync>,
}

impl RerunRequest {
    pub(super) fn note_in<'a>(
        error: &'a (dyn std::error::Error + 'static),
    ) -> Option<&'a RerunNote> {
        gents_protocol::error_chain::find_map_source(error, |cause| {
            gents_protocol::error_chain::as_owner::<Self>(cause).map(|request| &request.note)
        })
    }
}

impl ConfigClientError {
    pub fn rerun(note: RerunNote, cause: Box<dyn std::error::Error + Send + Sync>) -> Self {
        Self::RerunRequested(RerunRequest { note, cause })
    }
}

/// A conflict the transaction owner may replay; its origin is telemetry only.
/// `repeatable` is Lean `TransactionReplay.clientMayRepeat` for the attempt
/// that met it: false only for a commit the store did not confirm aborted.
#[derive(Debug, thiserror::Error)]
#[error("DefraDB transaction conflict")]
pub struct TransactionConflict {
    pub(super) origin: ConflictSource,
    pub(super) repeatable: bool,
    /// The store's account of the lost race, when it gave one; it names no key.
    pub(super) detail: Option<String>,
}

/// External premise: DefraDB can wrap a policy refusal in the document
/// relationship operation that failed.
#[cfg(feature = "embedded-node")]
fn document_acp_cause(error: &defra_node::Error) -> Option<&db::DocAcpError> {
    let mut cause = match error {
        defra_node::Error::DocAcp(cause) => cause,
        _ => return None,
    };
    while let db::DocAcpError::RelationshipAcp { source, .. } = cause {
        cause = source;
    }
    Some(cause)
}

#[cfg(feature = "embedded-node")]
pub(super) fn native_relationship_denied(error: &defra_node::Error) -> bool {
    let cause = match (error, document_acp_cause(error)) {
        (defra_node::Error::Acp(cause), _) | (_, Some(db::DocAcpError::Acp(cause))) => cause,
        _ => return false,
    };
    matches!(
        cause,
        acp::Error::NotManager { .. }
            | acp::Error::NotOwner { .. }
            | acp::Error::LinkNotAuthorized(_)
    )
}

#[cfg(feature = "embedded-node")]
fn native_source_projection_denied(error: &defra_node::Error) -> bool {
    match (error, document_acp_cause(error)) {
        (defra_node::Error::Transaction(txn), _) | (_, Some(db::DocAcpError::Transaction(txn))) => {
            matches!(
                txn,
                query::TransactionError::Storage(
                    storage::corekv::Error::ProjectionPermissionDenied
                )
            )
        }
        _ => false,
    }
}

#[cfg(feature = "embedded-node")]
fn native_nac_denied(error: &defra_node::Error) -> bool {
    matches!(
        (error, document_acp_cause(error)),
        (defra_node::Error::Db(db::Error::NotAuthorized { .. }), _)
            | (
                _,
                Some(db::DocAcpError::Db(db::Error::NotAuthorized { .. }))
            )
    )
}

#[cfg(feature = "embedded-node")]
fn native_permission_denied(error: &defra_node::Error) -> bool {
    native_source_projection_denied(error)
        || native_relationship_denied(error)
        || native_nac_denied(error)
}

#[cfg(all(test, feature = "embedded-node"))]
mod tests {
    use super::ConfigClientError;

    #[test]
    fn native_owner_tools_source_projection_denial_is_not_a_retryable_conflict() {
        let denied = ConfigClientError::Node(Box::new(defra_node::Error::Transaction(
            query::TransactionError::Storage(storage::corekv::Error::ProjectionPermissionDenied),
        )));
        assert!(denied.is_permission_denied());
        assert!(denied.is_source_projection_denied());
        assert!(!denied.is_retryable_database_conflict());
        let wrapped = ConfigClientError::StorageFailure(Box::new(denied));
        assert!(wrapped.is_permission_denied());
        assert!(wrapped.is_source_projection_denied());
        assert!(!wrapped.is_retryable_database_conflict());

        let other = ConfigClientError::Node(Box::new(defra_node::Error::Transaction(
            query::TransactionError::Storage(storage::corekv::Error::Other(
                "unrelated storage failure".into(),
            )),
        )));
        assert!(!other.is_permission_denied());
        assert!(!other.is_source_projection_denied());
        assert!(!other.is_retryable_database_conflict());
    }

    #[test]
    fn embedded_owner_tools_refusal_respects_the_code_on_the_same_error() {
        use gents_protocol::database_error::{PERMISSION_DENIED_CODE, TXN_CONFLICT_CODE};

        let message = "source projection requires an authorized actor";
        let mixed = ConfigClientError::EmbeddedGraphqlErrors {
            errors: vec![
                query::QueryResponseError::new(message).with_code(TXN_CONFLICT_CODE),
                query::QueryResponseError::new("opaque").with_code(PERMISSION_DENIED_CODE),
            ],
        };
        assert!(!mixed.is_source_projection_denied());
        for error in [
            query::QueryResponseError::new(message),
            query::QueryResponseError::new(message).with_code(PERMISSION_DENIED_CODE),
        ] {
            let refused = ConfigClientError::EmbeddedGraphqlErrors {
                errors: vec![error],
            };
            assert!(refused.is_source_projection_denied());
        }
    }

    #[test]
    fn graphql_owner_tools_source_projection_refusal_is_distinct_from_other_permission_denials() {
        let projection = ConfigClientError::Database(
            gents_protocol::database_error::GraphqlFailure::new(
                "write",
                serde_json::json!([{
                    "message": "source projection requires an authorized actor; use an explicit owner-authorized repair",
                    "extensions": {"code": gents_protocol::database_error::PERMISSION_DENIED_CODE}
                }]),
            ),
        );
        assert!(projection.is_source_projection_denied());
        assert!(projection.is_permission_denied());
        let plain =
            ConfigClientError::Database(gents_protocol::database_error::GraphqlFailure::new(
                "write",
                serde_json::json!([{
                    "message": "not authorized to update document",
                    "extensions": {"code": gents_protocol::database_error::PERMISSION_DENIED_CODE}
                }]),
            ));
        assert!(!plain.is_source_projection_denied());
        assert!(plain.is_permission_denied());
    }

    #[test]
    fn native_relationship_refusals_are_permission_denials() {
        for refused in [
            acp::Error::NotManager {
                operation: "create relationship".into(),
            },
            acp::Error::NotOwner {
                operation: "delete relationship".into(),
            },
        ] {
            let denied = ConfigClientError::Node(Box::new(defra_node::Error::Acp(refused)));
            assert!(denied.is_permission_denied(), "{denied}");
            assert!(!denied.is_source_projection_denied());
            assert!(!denied.is_retryable_database_conflict());
        }
        let wrapped = db::DocAcpError::RelationshipAcp {
            verb: "delete",
            source: Box::new(db::DocAcpError::Acp(acp::Error::NotOwner {
                operation: "delete relationship".into(),
            })),
        };
        let denied = ConfigClientError::Node(Box::new(wrapped.into()));
        assert!(denied.is_permission_denied());
        assert!(!denied.is_source_projection_denied());
        assert!(!denied.is_retryable_database_conflict());
        let invalid = ConfigClientError::Node(Box::new(defra_node::Error::Acp(
            acp::Error::InvalidRelation("unknown".into()),
        )));
        assert!(!invalid.is_permission_denied());
        assert!(!invalid.is_source_projection_denied());
    }

    #[nuclei::test]
    async fn store_transient_classification_follows_the_lean_model() {
        use super::super::{transient_store_class_in, StoreTransientClass};
        use super::NativeOperationAbandoned;

        let (tx, rx) = nuclei::sync::oneshot::channel::<()>();
        drop(tx);
        let recv_error = rx.await.unwrap_err();

        let make_error = |failure: &str| -> ConfigClientError {
            match failure {
                "storage_full" => ConfigClientError::Database(
                    gents_protocol::database_error::GraphqlFailure::new(
                        "create",
                        serde_json::json!([{
                            "message": "disk full",
                            "extensions": { "code": gents_protocol::database_error::STORAGE_FULL_CODE }
                        }]),
                    ),
                ),
                "permission_denied" => ConfigClientError::Database(
                    gents_protocol::database_error::GraphqlFailure::new(
                        "create",
                        serde_json::json!([{
                            "message": "denied",
                            "extensions": { "code": gents_protocol::database_error::PERMISSION_DENIED_CODE }
                        }]),
                    ),
                ),
                "transaction_conflict" => super::super::retry::transaction_conflict(
                    super::super::write_telemetry::ConflictSource::StructuredCode,
                ),
                "retryable_database_conflict" => ConfigClientError::Database(
                    gents_protocol::database_error::GraphqlFailure::new(
                        "update",
                        serde_json::json!([{
                            "message": "conflict",
                            "extensions": { "code": gents_protocol::database_error::TXN_CONFLICT_CODE }
                        }]),
                    ),
                ),
                "query_timeout" => ConfigClientError::Database(
                    gents_protocol::database_error::GraphqlFailure::new(
                        "query",
                        serde_json::json!([{
                            "message": "query execution timed out after 30 seconds; raise or turn off the node's query timeout: api.query_timeout"
                        }]),
                    ),
                ),
                "embedded_query_timeout" => ConfigClientError::EmbeddedGraphqlErrors {
                    errors: vec![query::QueryResponseError::new(
                        "query execution timed out after 30 seconds; raise or turn off the node's query timeout: api.query_timeout",
                    )],
                },
                "write_admission_timeout" => ConfigClientError::WriteAdmissionTimeout {
                    operation: "rendered_request.capture",
                    timeout: std::time::Duration::from_secs(30),
                    active_owner_count: 1,
                    owner_operation: "other",
                    owner_held_ms: 30_000,
                },
                "phase_timeout" => ConfigClientError::PhaseTimeout {
                    phase: "commit",
                    timeout: std::time::Duration::from_secs(30),
                },
                "execute_caller_timeout" => {
                    ConfigClientError::ExecuteCallerTimeout(NativeOperationAbandoned)
                }
                "auto_commit_caller_timeout" => {
                    ConfigClientError::AutoCommitCallerTimeout(NativeOperationAbandoned)
                }
                "poisoned_by_abandoned_operation" => {
                    ConfigClientError::PoisonedByAbandonedOperation(NativeOperationAbandoned)
                }
                "commit_after_abandoned_operation" => {
                    ConfigClientError::CommitAfterAbandonedOperation(NativeOperationAbandoned)
                }
                "rollback_deferred" => {
                    ConfigClientError::RollbackDeferred(NativeOperationAbandoned)
                }
                "execution_task_ended" => {
                    ConfigClientError::ExecutionTaskEnded(NativeOperationAbandoned)
                }
                "auto_commit_task_ended" => {
                    ConfigClientError::AutoCommitTaskEnded(NativeOperationAbandoned)
                }
                "owned_operation_ended" => {
                    ConfigClientError::OwnedOperationEnded(recv_error.clone())
                }
                "signing_connection_lost" => ConfigClientError::ClientAgentSigning(Box::new(
                    super::super::client_signed_socket::ClientSignedTransportError::Session(
                        db::stream::signing::ClientSigningError::Connection(
                            "WebSocket protocol error: Connection reset without closing handshake"
                                .to_owned(),
                        ),
                    ),
                )),
                "authorization_expired" => ConfigClientError::Database(
                    gents_protocol::database_error::GraphqlFailure::new(
                        "update",
                        serde_json::json!([{
                            "message": format!(
                                "permission denied: {}",
                                gents_protocol::database_error::AUTHORIZATION_EXPIRED_BEFORE_TURN
                            ),
                            "extensions": { "code": gents_protocol::database_error::PERMISSION_DENIED_CODE }
                        }]),
                    ),
                ),
                "other" => ConfigClientError::VariablesNotObject,
                other => panic!("unmapped StoreFailure {other}"),
            }
        };

        gents_lean_vocab::families::access_classification_store_transient_classified::replay::<
            String,
            String,
            String,
        >(|input| {
            let error = make_error(&input.failure);
            let class = match input.erasure.as_str() {
                "typed" => error.transient_store_class(),
                "anyhow" => {
                    transient_store_class_in(anyhow::Error::new(error).context("store op").as_ref())
                }
                "boxed" => transient_store_class_in(
                    (Box::new(error) as Box<dyn std::error::Error + Send + Sync>).as_ref(),
                ),
                other => panic!("unmapped Erasure {other}"),
            };
            match class {
                StoreTransientClass::NotTransient => "not_transient",
                StoreTransientClass::TransientUncommitted => "transient_uncommitted",
                StoreTransientClass::TransientUnknownOutcome => "transient_unknown_outcome",
            }
            .to_owned()
        });
    }

    #[test]
    fn embedded_graphql_errors_display_messages_without_debug_structs() {
        let single = ConfigClientError::EmbeddedGraphqlErrors {
            errors: vec![query::QueryResponseError::new(
                "a document with the given ID has been deleted. DocID: bae-123",
            )],
        }
        .to_string();
        assert_eq!(
            single,
            "graphql returned errors: a document with the given ID has been deleted. DocID: bae-123"
        );
        assert!(!single.contains("QueryResponseError"), "{single}");

        let rich = ConfigClientError::EmbeddedGraphqlErrors {
            errors: vec![
                query::QueryResponseError::new("permission denied").with_code("PERMISSION_DENIED"),
                query::QueryResponseError::new("invalid input")
                    .with_code("INVALID_INPUT")
                    .with_path(vec!["update_Shipment".into(), "status".into()]),
            ],
        }
        .to_string();
        assert_eq!(
            rich,
            "graphql returned errors: permission denied (code=PERMISSION_DENIED); invalid input (code=INVALID_INPUT, path=update_Shipment.status)"
        );
    }
}

#[cfg(test)]
mod lost_before_commit_tests {
    use super::{ConfigClientError, StoreTransientClass};
    use gents_protocol::database_error::{
        GraphqlFailure, AUTHORIZATION_EXPIRED_BEFORE_TURN, PERMISSION_DENIED_CODE,
    };

    fn relationship(status: net::http::StatusCode, body: &str) -> ConfigClientError {
        ConfigClientError::RelationshipStatus {
            status,
            body: body.to_owned(),
        }
    }

    fn class(error: ConfigClientError) -> StoreTransientClass {
        error.transient_store_class()
    }

    #[test]
    fn only_attempts_that_never_reached_a_commit_are_transient_and_uncommitted() {
        let reset = ConfigClientError::ClientAgentSigning(Box::new(
            super::super::client_signed_socket::ClientSignedTransportError::Session(
                db::stream::signing::ClientSigningError::Connection(
                    "WebSocket protocol error: Connection reset without closing handshake"
                        .to_owned(),
                ),
            ),
        ));
        assert_eq!(
            class(ConfigClientError::StorageFailure(Box::new(reset))),
            StoreTransientClass::TransientUncommitted
        );
        let expired = format!("permission denied: {AUTHORIZATION_EXPIRED_BEFORE_TURN}");
        assert_eq!(
            class(relationship(net::http::StatusCode::FORBIDDEN, &expired)),
            StoreTransientClass::TransientUncommitted
        );
        let graphql = GraphqlFailure::new(
            "update",
            serde_json::json!([{
                "message": expired,
                "extensions": { "code": PERMISSION_DENIED_CODE }
            }]),
        );
        assert_eq!(
            class(ConfigClientError::StorageFailure(Box::new(
                ConfigClientError::Database(graphql)
            ))),
            StoreTransientClass::TransientUncommitted
        );
        let handshake = |error: crate::ws::WsError| {
            ConfigClientError::ClientAgentConnection(Box::new(
                crate::ws::WsConnectError::Handshake(error),
            ))
        };
        assert_eq!(
            class(handshake(crate::ws::WsError::Protocol(
                async_tungstenite::tungstenite::error::ProtocolError::ResetWithoutClosingHandshake
            ))),
            StoreTransientClass::TransientUncommitted
        );
        let dispatch = GraphqlFailure::new(
            "update",
            serde_json::json!([{
                "message": "permission denied: request authorization expired before dispatch",
                "extensions": { "code": PERMISSION_DENIED_CODE }
            }]),
        );
        assert_eq!(
            class(ConfigClientError::Database(dispatch)),
            StoreTransientClass::TransientUncommitted
        );
        let mixed = |refusal: serde_json::Value| {
            ConfigClientError::Database(GraphqlFailure::new(
                "update",
                serde_json::json!([
                    refusal,
                    {
                        "message": expired,
                        "extensions": { "code": PERMISSION_DENIED_CODE }
                    }
                ]),
            ))
        };
        for refused in [
            relationship(
                net::http::StatusCode::FORBIDDEN,
                "permission denied: no access",
            ),
            relationship(net::http::StatusCode::INTERNAL_SERVER_ERROR, &expired),
            handshake(crate::ws::WsError::AlreadyClosed),
            mixed(serde_json::json!({
                "message": "permission denied: no access",
                "extensions": { "code": PERMISSION_DENIED_CODE }
            })),
            mixed(serde_json::json!({
                "message": "storage full",
                "extensions": { "code": "STORAGE_FULL" }
            })),
        ] {
            assert_eq!(class(refused), StoreTransientClass::NotTransient);
        }
    }
}
